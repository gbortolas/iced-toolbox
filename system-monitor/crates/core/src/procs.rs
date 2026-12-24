//! Processos: snapshot de /proc/<pid>, delta de cpu/io, lista com sort,
//! details e kill.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use serde::Serialize;

use crate::mem::MemInfo;
use crate::round1;

/// Clk TCK do kernel (100 no Linux de sempre).
#[cfg(unix)]
pub fn hz() -> u64 {
    // SAFETY: sysconf(_SC_CLK_TCK) é thread-safe e sem precondição.
    unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as u64
}

/// Clk TCK do kernel (100 no Linux; no Windows o backend sysinfo, S09).
#[cfg(not(unix))]
pub fn hz() -> u64 {
    100
}

/// `ProcInfo::starttime` em ticks desde o boot (Linux) ou epoch em
/// segundos (Windows — o sysinfo só dá epoch).
pub const START_EPOCH: bool = cfg!(windows);

/// IO acumulado de um processo (bytes lidos/escritos de /proc/<pid>/io).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct ProcIo {
    pub read: u64,
    pub write: u64,
}

/// Uma linha de /proc/<pid> já parseada.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcInfo {
    pub ppid: u32,
    pub name: String,
    pub cmd: String,
    pub state: String,
    pub utime: u64,
    pub stime: u64,
    pub starttime: u64,
    pub vsz: u64,
    pub rss: u64,
    pub uid: Option<u32>,
    /// Nome do usuário resolvido no backend (Windows: o Uid do
    /// sysinfo não é u32; o Linux deixa None e usa uid+getpwuid).
    pub user: Option<String>,
    pub threads: u32,
    pub io: ProcIo,
}

/// {pid: ProcInfo} de uma passada em /proc.
pub type ProcSnapshot = BTreeMap<u32, ProcInfo>;

/// Corta "pid (comm com ) parênteses) resto" — o comm pode ter espaço e
/// parênteses: corta pelo último ')' e pelo último '(' antes dele.
fn parse_stat(stat: &str) -> Option<(String, Vec<&str>)> {
    let close = stat.rfind(')')?;
    let head = &stat[..close];
    let open = head.rfind('(')?;
    let comm = &head[open + 1..];
    let fields: Vec<&str> = stat[close + 1..].split_whitespace().collect();
    Some((comm.to_string(), fields))
}

fn num(fields: &[&str], i: usize) -> u64 {
    fields.get(i).and_then(|s| s.parse().ok()).unwrap_or(0)
}

/// cmdline: NUL-separado vira espaço único; vazio cai no comm.
fn clean_cmd(raw: &[u8], comm: &str) -> String {
    let txt = String::from_utf8_lossy(raw);
    let joined: Vec<&str> = txt
        .split('\0')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if joined.is_empty() {
        comm.to_string()
    } else {
        joined.join(" ")
    }
}

fn status_fields(status: &str) -> (Option<u32>, u32) {
    let mut uid = None;
    let mut threads = 0;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("Uid:") {
            uid = rest.split_whitespace().next().and_then(|x| x.parse().ok());
        } else if let Some(rest) = line.strip_prefix("Threads:") {
            threads = rest
                .split_whitespace()
                .next()
                .and_then(|x| x.parse().ok())
                .unwrap_or(0);
        }
    }
    (uid, threads)
}

fn read_io(d: &Path) -> ProcIo {
    let mut io = ProcIo::default();
    if let Ok(txt) = std::fs::read_to_string(d.join("io")) {
        for line in txt.lines() {
            if let Some(rest) = line.strip_prefix("read_bytes:") {
                io.read = rest.trim().parse().unwrap_or(0);
            } else if let Some(rest) = line.strip_prefix("write_bytes:") {
                io.write = rest.trim().parse().unwrap_or(0);
            }
        }
    }
    io
}

/// Uma passada em /proc/<pid>/: {pid: ProcInfo}. Processos que somem no
/// meio da leitura são pulados (OSError).
pub fn proc_snapshot(root: &Path) -> std::io::Result<ProcSnapshot> {
    let mut out = ProcSnapshot::new();
    for entry in std::fs::read_dir(root)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.is_empty() || !name.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let d = entry.path();
        let Ok(stat) = std::fs::read_to_string(d.join("stat")) else {
            continue;
        };
        let Some((comm, fields)) = parse_stat(&stat) else {
            continue;
        };
        if fields.len() < 22 {
            continue;
        }
        let cmd = std::fs::read(d.join("cmdline")).unwrap_or_default();
        let status = std::fs::read_to_string(d.join("status")).unwrap_or_default();
        let (uid, threads) = status_fields(&status);
        let cmd_str = clean_cmd(&cmd, &comm);
        out.insert(
            name.parse().unwrap_or(0),
            ProcInfo {
                ppid: num(&fields, 1) as u32,
                name: comm,
                cmd: cmd_str,
                state: fields[0].to_string(),
                utime: num(&fields, 11),
                stime: num(&fields, 12),
                starttime: num(&fields, 19),
                vsz: num(&fields, 20),
                rss: num(&fields, 21) * 4096,
                uid,
                user: None,
                threads,
                io: read_io(&d),
            },
        );
    }
    Ok(out)
}

/// cpu % e io bytes/s por pid entre duas passadas de proc_snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct ProcRate {
    pub cpu: f64,
    pub io_read: f64,
    pub io_write: f64,
}

pub fn proc_delta(
    prev: &ProcSnapshot,
    cur: &ProcSnapshot,
    interval: f64,
) -> BTreeMap<u32, ProcRate> {
    let hz = hz() as f64;
    let mut out = BTreeMap::new();
    for (pid, c) in cur {
        let Some(p) = prev.get(pid) else { continue };
        let ticks = (c.utime.saturating_sub(p.utime) + c.stime.saturating_sub(p.stime)) as f64;
        out.insert(
            *pid,
            ProcRate {
                cpu: round1(ticks / hz / interval * 100.0),
                io_read: round1(c.io.read.saturating_sub(p.io.read) as f64 / interval),
                io_write: round1(c.io.write.saturating_sub(p.io.write) as f64 / interval),
            },
        );
    }
    out
}

/// Chave de ordenação da lista.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SortKey {
    #[default]
    Cpu,
    Mem,
    Name,
    Pid,
}

impl std::str::FromStr for SortKey {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s {
            "cpu" => Self::Cpu,
            "mem" => Self::Mem,
            "name" => Self::Name,
            "pid" => Self::Pid,
            other => return Err(format!("sort: {other}")),
        })
    }
}

/// Ordem de ordenação.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Order {
    Asc,
    #[default]
    Desc,
}

impl std::str::FromStr for Order {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s {
            "asc" => Self::Asc,
            "desc" => Self::Desc,
            other => return Err(format!("order: {other}")),
        })
    }
}

/// Uma linha da lista de processos (o contrato JSON do `processes --json`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProcRow {
    pub pid: u32,
    pub ppid: u32,
    pub user: String,
    pub name: String,
    pub cmd: String,
    pub state: String,
    pub cpu: f64,
    pub mem: f64,
    pub rss: u64,
    pub vsz: u64,
    pub threads: u32,
    pub io: ProcIoRate,
    pub elapsed: f64,
}

/// IO por segundo (o `io` da linha).
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct ProcIoRate {
    pub read: f64,
    pub write: f64,
}

/// Lista de processos: duas passadas com `interval` de meio, deltas,
/// usuário via getpwuid e sort.
pub fn list_processes(
    root: &Path,
    interval: f64,
    sort: SortKey,
    order: Order,
    mem: Option<&MemInfo>,
    uptime: Option<f64>,
) -> std::io::Result<Vec<ProcRow>> {
    let prev = proc_snapshot(root)?;
    std::thread::sleep(Duration::from_secs_f64(interval.max(0.0)));
    let cur = proc_snapshot(root)?;
    // Python: `mem = mem or read_meminfo(root)` — sem MemInfo, lê o real.
    let mem_total = match mem {
        Some(m) => m.total,
        None => crate::mem::read_meminfo(root).map(|m| m.total).unwrap_or(0),
    };
    let uptime = uptime.unwrap_or_else(|| crate::mem::read_uptime(root).unwrap_or(0.0));
    Ok(rows_from(
        &prev, &cur, interval, mem_total, uptime, sort, order,
    ))
}

/// Versão genérica (backend): duas passadas pelo trait — é o que a GUI
/// e o Windows usam; `list_processes` é a forma Linux com root.
pub fn list_processes_b<B: crate::backend::SystemBackend>(
    b: &B,
    interval: f64,
    sort: SortKey,
    order: Order,
) -> std::io::Result<Vec<ProcRow>> {
    let prev = b.proc_snapshot()?;
    std::thread::sleep(Duration::from_secs_f64(interval.max(0.0)));
    let cur = b.proc_snapshot()?;
    let mem_total = b.meminfo().map(|m| m.total).unwrap_or(0);
    let uptime = b.uptime().unwrap_or(0.0);
    Ok(rows_from(
        &prev, &cur, interval, mem_total, uptime, sort, order,
    ))
}

/// Monta as linhas a partir de duas passadas (deltas de CPU/I-O, % de
/// memória, elapsed) e ordena.
fn rows_from(
    prev: &ProcSnapshot,
    cur: &ProcSnapshot,
    interval: f64,
    mem_total: u64,
    uptime: f64,
    sort: SortKey,
    order: Order,
) -> Vec<ProcRow> {
    let rates = proc_delta(prev, cur, interval);
    let hz = hz() as f64;
    let mut rows: Vec<ProcRow> = cur
        .iter()
        .map(|(pid, c)| {
            let rate = rates.get(pid).copied().unwrap_or(ProcRate {
                cpu: 0.0,
                io_read: 0.0,
                io_write: 0.0,
            });
            ProcRow {
                pid: *pid,
                ppid: c.ppid,
                user: c
                    .user
                    .clone()
                    .or_else(|| c.uid.map(username))
                    .unwrap_or_else(|| "?".to_string()),
                name: c.name.clone(),
                cmd: c.cmd.clone(),
                state: c.state.clone(),
                cpu: rate.cpu,
                mem: if mem_total > 0 {
                    round1(c.rss as f64 / mem_total as f64 * 100.0)
                } else {
                    0.0
                },
                rss: c.rss,
                vsz: c.vsz,
                threads: c.threads,
                io: ProcIoRate {
                    read: rate.io_read,
                    write: rate.io_write,
                },
                elapsed: round1(if START_EPOCH {
                    uptime - c.starttime as f64
                } else {
                    uptime - c.starttime as f64 / hz
                }),
            }
        })
        .collect();
    // Estável nos dois sentidos (empate mantém a ordem original — o
    // reverse=True do Python também é estável).
    let ord = |a: &ProcRow, b: &ProcRow| match sort {
        SortKey::Cpu => a
            .cpu
            .partial_cmp(&b.cpu)
            .unwrap_or(std::cmp::Ordering::Equal),
        SortKey::Mem => a.rss.cmp(&b.rss),
        SortKey::Name => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
        SortKey::Pid => a.pid.cmp(&b.pid),
    };
    rows.sort_by(|a, b| match order {
        Order::Desc => ord(b, a),
        Order::Asc => ord(a, b),
    });

    rows
}

/// Nome do dono do uid (getpwuid_r); sem entrada, o uid cru.
pub fn username(uid: u32) -> String {
    #[cfg(unix)]
    {
        const BUF: usize = 1024;
        // Pattern canônico do C: `pwd` alinhado à parte (glibc nss
        // escreve o struct passwd em `pwd` e as strings em `buf`);
        // apontar os dois pro mesmo array dependia do alinhamento do
        // buffer e estourava com uids reais.
        let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
        let mut buf = [0u8; BUF];
        let mut result: *mut libc::passwd = std::ptr::null_mut();
        // SAFETY: pwd e buf válidos e grandes o bastante pro caso comum;
        // getpwuid_r devolve ERANGE e nada quando não cabe.
        let rc = unsafe {
            libc::getpwuid_r(
                uid,
                &mut pwd,
                buf.as_mut_ptr().cast::<libc::c_char>(),
                BUF,
                &mut result,
            )
        };
        if rc == 0 && !result.is_null() {
            // SAFETY: result aponta pro passwd preenchido pelo glibc.
            let name = unsafe { (*result).pw_name };
            if !name.is_null() {
                return unsafe { std::ffi::CStr::from_ptr(name) }
                    .to_string_lossy()
                    .into_owned();
            }
        }
        uid.to_string()
    }
    #[cfg(not(unix))]
    {
        let _ = uid;
        uid.to_string()
    }
}

/// Detalhes de um processo (o contrato JSON do `details --json`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProcDetails {
    pub pid: u32,
    pub ppid: u32,
    pub user: String,
    pub name: String,
    pub state: String,
    pub cmd: String,
    pub exe: String,
    pub cwd: String,
    pub elapsed: Option<f64>,
    pub threads: u32,
    pub rss: u64,
    pub vsz: u64,
    pub io: ProcIo,
}

fn read_link_str(path: &Path) -> String {
    std::fs::read_link(path)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Dict com tudo de /proc/<pid>/ ou None se o processo foi embora.
pub fn read_process_details(pid: u32, root: &Path) -> std::io::Result<Option<ProcDetails>> {
    let d = root.join(pid.to_string());
    let Ok(stat) = std::fs::read_to_string(d.join("stat")) else {
        return Ok(None);
    };
    let Some((comm, fields)) = parse_stat(&stat) else {
        return Ok(None);
    };
    if fields.len() < 22 {
        return Ok(None);
    }
    let cmd = std::fs::read(d.join("cmdline")).unwrap_or_default();
    let status = std::fs::read_to_string(d.join("status")).unwrap_or_default();
    let (uid, threads) = status_fields(&status);
    let user = uid.map(username).unwrap_or_else(|| "?".to_string());
    let elapsed = crate::mem::read_uptime(root)
        .ok()
        .map(|up| round1(up - num(&fields, 19) as f64 / hz() as f64));
    let cmd_str = clean_cmd(&cmd, &comm);
    Ok(Some(ProcDetails {
        pid,
        ppid: num(&fields, 1) as u32,
        user,
        name: comm,
        state: fields[0].to_string(),
        cmd: cmd_str,
        exe: read_link_str(&d.join("exe")),
        cwd: read_link_str(&d.join("cwd")),
        elapsed,
        threads,
        rss: num(&fields, 21) * 4096,
        vsz: num(&fields, 20),
        io: read_io(&d),
    }))
}

/// Sinais do `kill --signal`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Signal {
    #[default]
    Term,
    Kill,
    Int,
    Hup,
}

impl Signal {
    #[cfg(unix)]
    pub fn number(self) -> i32 {
        match self {
            Self::Term => libc::SIGTERM,
            Self::Kill => libc::SIGKILL,
            Self::Int => libc::SIGINT,
            Self::Hup => libc::SIGHUP,
        }
    }

    #[cfg(not(unix))]
    pub fn number(self) -> i32 {
        // Mesmos números do POSIX (o backend sysinfo, S09, converte).
        match self {
            Self::Term => 15,
            Self::Kill => 9,
            Self::Int => 2,
            Self::Hup => 1,
        }
    }
}

impl std::str::FromStr for Signal {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s.to_ascii_uppercase().as_str() {
            "TERM" => Self::Term,
            "KILL" => Self::Kill,
            "INT" => Self::Int,
            "HUP" => Self::Hup,
            other => return Err(format!("signal: {other}")),
        })
    }
}

/// Resultado do kill (o contrato JSON do `kill --json`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct KillResult {
    pub ok: bool,
    pub pid: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signal: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Envia sinal a um processo.
pub fn kill_process(pid: u32, sig: Signal) -> KillResult {
    #[cfg(unix)]
    {
        // SAFETY: kill(2) com pid válido e número de sinal válido.
        let rc = unsafe { libc::kill(pid as libc::pid_t, sig.number()) };
        if rc == 0 {
            return KillResult {
                ok: true,
                pid,
                signal: Some(sig.number()),
                error: None,
            };
        }
        let err = std::io::Error::last_os_error();
        let error = match err.raw_os_error() {
            Some(libc::ESRCH) => "no such process".to_string(),
            Some(libc::EPERM) => "permission".to_string(),
            _ => err.to_string(),
        };
        KillResult {
            ok: false,
            pid,
            signal: None,
            error: Some(error),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = sig;
        // O kill do Windows entra com o backend sysinfo (S09).
        KillResult {
            ok: false,
            pid,
            signal: None,
            error: Some("kill sem backend ainda (S09)".to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROC_STAT: &str = "100 (my proc 1) S 42 100 100 0 -1 0 10 0 0 0 500 200 0 0 20 0 1 0 \
                              12345 999000 77 18446744073709551615 100 100 0 0 0 0 0 0 0 0 0 0 0 0\n";
    const PROC_STATUS: &str =
        "Name:\tmy proc 1\nState:\tS\nTgid:\t100\nUid:\t1000\t1000\t1000\t1000\nThreads:\t3\n";

    fn make_proc(root: &Path, pid: u32, utime: u64, stime: u64, io_read: u64, io_write: u64) {
        let d = root.join(pid.to_string());
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(
            d.join("stat"),
            PROC_STAT.replacen(" 500 200 ", &format!(" {utime} {stime} "), 1),
        )
        .unwrap();
        std::fs::write(d.join("cmdline"), b"my proc 1\0--flag\0").unwrap();
        std::fs::write(d.join("status"), PROC_STATUS).unwrap();
        std::fs::write(
            d.join("io"),
            format!("rchar: 1\nsyscr: 2\nread_bytes: {io_read}\nwrite_bytes: {io_write}\n"),
        )
        .unwrap();
    }

    #[test]
    fn snapshot_fields() {
        let dir = tempfile::tempdir().unwrap();
        make_proc(dir.path(), 100, 500, 200, 4096, 8192);
        let snap = proc_snapshot(dir.path()).unwrap();
        let row = &snap[&100];
        assert_eq!(row.name, "my proc 1");
        assert_eq!(row.cmd, "my proc 1 --flag");
        assert_eq!(row.ppid, 42);
        assert_eq!(row.state, "S");
        assert_eq!(row.rss, 77 * 4096);
        assert_eq!(row.threads, 3);
        assert_eq!(row.uid, Some(1000));
        assert_eq!(
            row.io,
            ProcIo {
                read: 4096,
                write: 8192
            }
        );
    }

    #[test]
    fn delta_known() {
        let dir = tempfile::tempdir().unwrap();
        make_proc(dir.path(), 100, 500, 200, 4096, 8192);
        let prev = proc_snapshot(dir.path()).unwrap();
        make_proc(dir.path(), 100, 550, 250, 9216, 8192);
        let cur = proc_snapshot(dir.path()).unwrap();
        let rates = proc_delta(&prev, &cur, 0.5);
        // 100 ticks / 100 Hz / 0.5 s = 200%
        assert_eq!(rates[&100].cpu, 200.0);
        assert_eq!(rates[&100].io_read, (9216 - 4096) as f64 / 0.5);
    }

    #[cfg(unix)]
    #[test]
    fn details_own_pid() {
        let det = read_process_details(std::process::id(), Path::new("/proc"))
            .unwrap()
            .expect("o próprio pid existe");
        assert_eq!(det.pid, std::process::id());
        assert!(!det.name.is_empty());
        assert!(!det.cmd.is_empty());
        assert!(det.rss > 0);
        assert!("SDRZTItX".contains(&det.state));
    }

    #[cfg(unix)]
    #[test]
    fn details_gone() {
        let det = read_process_details(99999999, Path::new("/proc")).unwrap();
        assert!(det.is_none());
    }

    #[cfg(unix)]
    #[test]
    fn list_own_pid() {
        let rows = list_processes(
            Path::new("/proc"),
            0.1,
            SortKey::Cpu,
            Order::Desc,
            None,
            None,
        )
        .unwrap();
        let mine = rows.iter().find(|r| r.pid == std::process::id());
        assert!(mine.is_some(), "o próprio processo tem que aparecer");
        let row = mine.unwrap();
        assert!(!row.name.is_empty());
        assert!(row.cpu >= 0.0);
        assert!(row.rss > 0);
    }

    #[cfg(unix)]
    #[test]
    fn kill_child() {
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let pid = child.id();
        let res = kill_process(pid, Signal::Term);
        assert!(res.ok, "{:?}", res.error);
        // Morre por SIGTERM (ou já morreu).
        let _ = child.wait();
    }

    #[cfg(unix)]
    #[test]
    fn kill_pid1_permission() {
        if unsafe { libc::geteuid() } == 0 {
            return; // root mata o pid 1 também
        }
        let res = kill_process(1, Signal::Term);
        assert!(!res.ok);
        assert_eq!(res.error.as_deref(), Some("permission"));
    }

    #[test]
    fn username_known() {
        // uid 0 é root em qualquer linux.
        #[cfg(unix)]
        assert_eq!(username(0), "root");
    }
}
