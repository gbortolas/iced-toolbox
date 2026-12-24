//! Backend Windows (sysinfo): o mesmo contrato do LinuxBackend —
//! quem consome (Sampler, CLI, GUI) não sabe de qual lado está.
//!
//! Traduções que valem registrar:
//!
//! - **CPU**: o trait fala jiffies (`/proc/stat`), o sysinfo dá % de
//!   uso. Sintetizamos jiffies com span fixo (1000): busy = load%,
//!   idle = resto — `pct_jiffies` recompõe o % exato no delta.
//! - **Processos**: `accumulated_cpu_time` vem em CPU-ms; ticks =
//!   ms·hz/1000 (hz=100 → ms/10), e `proc_delta` faz o resto.
//! - **Usuário**: `Uid` do sysinfo não é u32 no Windows; o backend
//!   resolve o nome via `Users` e preenche `ProcInfo::user` direto
//!   (o Linux continua com uid+getpwuid).
//! - **I/O de processo e diskstats**: o sysinfo não expõe contadores
//!   por processo/disk no Windows — ficam zero (a página de discos
//!   mostra espaço; o I/O chega quando o sysinfo expor).
//! - **Kill**: Windows só tem TerminateProcess; `kill_with` do
//!   sysinfo faz isso para qualquer sinal (o número vai no
//!   KillResult só pra exibir/JSON, como no contrato POSIX).

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::{Arc, Mutex};

use sysinfo::{
    Components, Disks, Networks, ProcessStatus, ProcessesToUpdate, RefreshKind,
    Signal as SysSignal, System, Users,
};

use crate::backend::SystemBackend;
use crate::cpu::CpuJiffies;
use crate::disk::DiskStats;
use crate::freq::Freqs;
use crate::gpu::{GpuInfo, read_gpu_nvidia};
use crate::mem::MemInfo;
use crate::net::NetDev;
use crate::procs::{self, KillResult, ProcDetails, ProcInfo, ProcIo, ProcSnapshot, Signal};

/// Span "falso" dos jiffies sintetizados de CPU (a unidade cancela
/// no ratio de `pct_jiffies`).
const SPAN: u64 = 1000;

struct Win {
    sys: System,
    nets: Networks,
    disks: Disks,
    comps: Components,
    users: Users,
}

/// Backend Windows: um `Systems` + as listas auxiliares, tudo atrás
/// de um Mutex (o trait é Send+Sync; o clone do Arc mantém uma cópia
/// barata pra thread da GUI).
#[derive(Clone)]
pub struct WindowsBackend {
    inner: Arc<Mutex<Win>>,
}

impl Default for WindowsBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl WindowsBackend {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(Win {
                sys: System::new_with_specifics(RefreshKind::everything()),
                nets: Networks::new_with_refreshed_list(),
                disks: Disks::new_with_refreshed_list(),
                comps: Components::new_with_refreshed_list(),
                users: Users::new_with_refreshed_list(),
            })),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Win> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Jiffies sintetizados: busy em [0], idle em [3], zero no meio.
fn jvec(busy_pct: f64) -> Vec<u64> {
    let b = (busy_pct.clamp(0.0, 100.0) / 100.0 * SPAN as f64) as u64;
    vec![b, 0, 0, SPAN.saturating_sub(b), 0, 0, 0, 0]
}

/// ProcessStatus → a mesma letra que o ST de /proc mostra.
fn status_char(st: ProcessStatus) -> String {
    let c = match st {
        ProcessStatus::Run => 'R',
        ProcessStatus::Sleep
        | ProcessStatus::Idle
        | ProcessStatus::Parked
        | ProcessStatus::LockBlocked
        | ProcessStatus::Wakekill
        | ProcessStatus::Waking => 'S',
        ProcessStatus::Stop | ProcessStatus::Tracing => 'T',
        ProcessStatus::Zombie | ProcessStatus::Dead => 'Z',
        _ => 'S',
    };
    c.to_string()
}

impl SystemBackend for WindowsBackend {
    fn cpu(&self) -> std::io::Result<CpuJiffies> {
        let mut w = self.lock();
        w.sys.refresh_cpu_all();
        let mut cores = Vec::new();
        let mut busy_sum = 0.0;
        for (i, c) in w.sys.cpus().iter().enumerate() {
            let busy = c.cpu_usage() as f64;
            busy_sum += busy;
            cores.push((format!("cpu{i}"), jvec(busy)));
        }
        let total_busy = if cores.is_empty() {
            0.0
        } else {
            busy_sum / cores.len() as f64
        };
        Ok(CpuJiffies {
            total: jvec(total_busy),
            cores,
        })
    }

    fn meminfo(&self) -> std::io::Result<MemInfo> {
        let mut w = self.lock();
        w.sys.refresh_memory();
        Ok(MemInfo {
            total: w.sys.total_memory(),
            used: w.sys.used_memory(),
            available: w.sys.available_memory(),
            buffers: 0,
            cached: 0,
            swap_total: w.sys.total_swap(),
            swap_used: w.sys.used_swap(),
        })
    }

    fn loadavg(&self) -> std::io::Result<[f64; 3]> {
        let l = System::load_average();
        Ok([l.one, l.five, l.fifteen])
    }

    fn uptime(&self) -> std::io::Result<f64> {
        Ok(System::uptime() as f64)
    }

    fn netdev(&self) -> std::io::Result<NetDev> {
        let mut w = self.lock();
        w.nets.refresh(false);
        let mut out = NetDev::new();
        for (name, d) in w.nets.list() {
            out.insert(name.clone(), (d.received(), d.transmitted()));
        }
        Ok(out)
    }

    fn mounts(&self) -> std::io::Result<Vec<(String, String)>> {
        let mut w = self.lock();
        w.disks.refresh(false);
        let mut out = Vec::new();
        let mut seen = std::collections::BTreeSet::new();
        for d in w.disks.list() {
            let mount = d.mount_point().to_string_lossy().into_owned();
            if mount.is_empty() || !seen.insert(mount.clone()) {
                continue;
            }
            out.push((d.name().to_string_lossy().into_owned(), mount));
        }
        Ok(out)
    }

    fn diskstats(&self) -> std::io::Result<DiskStats> {
        // O sysinfo não expõe contadores de I/O por disk no Windows.
        Ok(DiskStats::new())
    }

    fn disk_usage(&self, mount: &Path) -> Option<(u64, u64)> {
        let w = self.lock();
        let want = mount.to_string_lossy().into_owned();
        w.disks.list().iter().find_map(|d| {
            (d.mount_point() == Path::new(&want)).then(|| {
                let total = d.total_space();
                (total, total.saturating_sub(d.available_space()))
            })
        })
    }

    fn temps(&self) -> BTreeMap<String, f64> {
        let mut w = self.lock();
        w.comps.refresh(true);
        let mut out = BTreeMap::new();
        for c in w.comps.list() {
            if let Some(t) = c.temperature() {
                out.insert(c.label().to_string(), t as f64);
            }
        }
        out
    }

    fn nvme_temps(&self) -> Vec<(String, f64)> {
        let mut w = self.lock();
        w.comps.refresh(true);
        w.comps
            .list()
            .iter()
            .filter(|c| c.label().to_uppercase().contains("NVME"))
            .filter_map(|c| c.temperature().map(|t| (c.label().to_string(), t as f64)))
            .collect()
    }

    fn freqs(&self) -> Freqs {
        let w = self.lock();
        let cur: Vec<f64> = w.sys.cpus().iter().map(|c| c.frequency() as f64).collect();
        // Sem fonte de freq máxima no Windows: o máximo visto é o
        // próprio atual (o chart escala por ele).
        Freqs {
            max: cur.clone(),
            cur,
        }
    }

    fn proc_snapshot(&self) -> std::io::Result<ProcSnapshot> {
        let mut w = self.lock();
        w.sys.refresh_processes(ProcessesToUpdate::All, true);
        w.users.refresh();
        let users: HashMap<_, String> = w
            .users
            .list()
            .iter()
            .map(|u| (u.id().clone(), u.name().to_string()))
            .collect();
        let hz = procs::hz() as f64;
        let mut out = ProcSnapshot::new();
        for (pid, p) in w.sys.processes() {
            let user = p
                .user_id()
                .and_then(|uid| users.get(uid))
                .cloned()
                .or_else(|| {
                    p.effective_user_id()
                        .and_then(|uid| users.get(uid))
                        .cloned()
                });
            out.insert(
                pid.as_u32(),
                ProcInfo {
                    ppid: p.parent().map(|x| x.as_u32()).unwrap_or(0),
                    name: p.name().to_string_lossy().into_owned(),
                    cmd: p
                        .cmd()
                        .iter()
                        .map(|s| s.to_string_lossy().into_owned())
                        .collect::<Vec<_>>()
                        .join(" "),
                    state: status_char(p.status()),
                    // CPU-ms → ticks @ hz (proc_delta divide de novo).
                    utime: (p.accumulated_cpu_time() as f64 * hz / 1000.0) as u64,
                    stime: 0,
                    starttime: p.start_time(),
                    vsz: p.virtual_memory(),
                    rss: p.memory(),
                    uid: None,
                    user,
                    threads: 0,
                    io: ProcIo { read: 0, write: 0 },
                },
            );
        }
        Ok(out)
    }

    fn gpus(&self) -> Vec<GpuInfo> {
        // nvidia-smi.exe existe nos sistemas com driver NVIDIA; sem
        // ele (ou sem AMD via sysfs) a página fica com o aviso.
        read_gpu_nvidia()
    }

    fn process_details(&self, pid: u32) -> std::io::Result<Option<ProcDetails>> {
        let mut w = self.lock();
        w.sys.refresh_processes(
            ProcessesToUpdate::Some(&[sysinfo::Pid::from_u32(pid)]),
            true,
        );
        let Some(p) = w.sys.process(sysinfo::Pid::from_u32(pid)) else {
            return Ok(None);
        };
        // p é & do borrow de w.sys; extrai tudo antes de mexer no
        // w.users (o refresh pega &mut — o borrow de p morreria aqui).
        let uid = p.user_id().cloned();
        let ppid = p.parent().map(|x| x.as_u32()).unwrap_or(0);
        let state = status_char(p.status());
        let cmd = p
            .cmd()
            .iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join(" ");
        let name = p.name().to_string_lossy().into_owned();
        let exe = p
            .exe()
            .map(|e| e.to_string_lossy().into_owned())
            .unwrap_or_default();
        let cwd = p
            .cwd()
            .map(|e| e.to_string_lossy().into_owned())
            .unwrap_or_default();
        let elapsed = (System::uptime() as f64 - p.start_time() as f64).max(0.0);
        let rss = p.memory();
        let vsz = p.virtual_memory();
        // (o borrow de p termina aqui — nada de drop(p), que só avisa)
        w.users.refresh();
        let user = uid
            .as_ref()
            .and_then(|uid| w.users.list().iter().find(|u| u.id() == uid))
            .map(|u| u.name().to_string())
            .unwrap_or_else(|| "?".to_string());
        Ok(Some(ProcDetails {
            pid,
            ppid,
            user,
            name,
            state,
            cmd,
            exe,
            cwd,
            elapsed: Some(crate::round1(elapsed)),
            threads: 0,
            rss,
            vsz,
            io: ProcIo { read: 0, write: 0 },
        }))
    }

    fn kill(&self, pid: u32, sig: Signal) -> KillResult {
        let mut w = self.lock();
        w.sys.refresh_processes(
            ProcessesToUpdate::Some(&[sysinfo::Pid::from_u32(pid)]),
            true,
        );
        let Some(p) = w.sys.process(sysinfo::Pid::from_u32(pid)) else {
            return KillResult {
                ok: false,
                pid,
                signal: None,
                error: Some("no such process".to_string()),
            };
        };
        let sys_sig = match sig {
            Signal::Term => SysSignal::Term,
            Signal::Kill => SysSignal::Kill,
            Signal::Int => SysSignal::Interrupt,
            Signal::Hup => SysSignal::Hangup,
        };
        // No Windows tudo vira TerminateProcess; o número vai só pro
        // display/JSON (mesmo contrato do POSIX).
        let ok = p.kill_with(sys_sig).unwrap_or(false);
        KillResult {
            ok,
            pid,
            signal: Some(sig.number()),
            error: (!ok).then(|| "kill failed".to_string()),
        }
    }
}
