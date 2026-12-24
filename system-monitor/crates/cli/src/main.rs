//! system-monitor — CLI: /proc e /sys em JSON, UI por fora.
//!
//! Porta fiel do brain Python (gtk-toolbox/system-monitor): 7
//! subcomandos, `--json` no mesmo contrato schema 1 do snapshot e as
//! mesmas saídas humanas. A GUI (sm-gui, S04) consome o core direto;
//! este CLI é a superfície de scripting e testes.

use std::io::Write;
use std::process::ExitCode;
use std::time::Duration;

use clap::{Parser, Subcommand};
use sm_core::VERSION;
#[cfg(unix)]
use sm_core::backend::LinuxBackend as Backend;
#[cfg(windows)]
use sm_core::backend_win::WindowsBackend as Backend;

use sm_core::backend::SystemBackend;
use sm_core::gpu::GpuInfo;
use sm_core::procs::{Order, Signal, SortKey};
use sm_core::sampler::{Sampler, Snapshot};

const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
const MIB: f64 = 1024.0 * 1024.0;

#[derive(Parser)]
#[command(
    name = "system-monitor",
    about = "Monitor de sistema: /proc e /sys em JSON, UI por fora.",
    version = VERSION
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Um snapshot com deltas
    Sample {
        #[arg(long)]
        json: bool,
        #[arg(long, default_value_t = 0.5)]
        interval: f64,
        /// Rede: inclui lo/veth/docker/...
        #[arg(long)]
        all_ifaces: bool,
    },
    /// Stream de snapshots (1 linha/s)
    Watch {
        #[arg(long)]
        json: bool,
        /// 0 = até Ctrl-C
        #[arg(long, default_value_t = 0)]
        count: u32,
        #[arg(long, default_value_t = 1.0)]
        interval: f64,
        /// Rede: inclui lo/veth/docker/...
        #[arg(long)]
        all_ifaces: bool,
    },
    /// Lista de processos
    Processes {
        #[arg(long)]
        json: bool,
        #[arg(long, default_value_t = 0.5)]
        interval: f64,
        #[arg(long, value_enum, default_value = "cpu")]
        sort: SortArg,
        #[arg(long, value_enum, default_value = "desc")]
        order: OrderArg,
        #[arg(long, default_value_t = 20)]
        top: usize,
    },
    /// Envia sinal a um processo
    Kill {
        pid: u32,
        /// TERM | KILL | INT | HUP (desconhecido cai no TERM)
        #[arg(long, default_value = "TERM")]
        signal: String,
        #[arg(long)]
        json: bool,
    },
    /// Detalhes de um processo
    Details {
        pid: u32,
        #[arg(long)]
        json: bool,
    },
    /// GPUs (nvidia-smi / amdgpu sysfs)
    Gpu {
        #[arg(long)]
        json: bool,
    },
    /// Imprime a versão
    Version,
    /// Abre a interface gráfica
    Gui,
}

#[derive(clap::ValueEnum, Clone, Copy)]
enum SortArg {
    Cpu,
    Mem,
    Name,
    Pid,
}

impl From<SortArg> for SortKey {
    fn from(a: SortArg) -> Self {
        match a {
            SortArg::Cpu => Self::Cpu,
            SortArg::Mem => Self::Mem,
            SortArg::Name => Self::Name,
            SortArg::Pid => Self::Pid,
        }
    }
}

#[derive(clap::ValueEnum, Clone, Copy)]
enum OrderArg {
    Asc,
    Desc,
}

impl From<OrderArg> for Order {
    fn from(a: OrderArg) -> Self {
        match a {
            OrderArg::Asc => Self::Asc,
            OrderArg::Desc => Self::Desc,
        }
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    ExitCode::from(match cli.cmd {
        Cmd::Sample {
            json,
            interval,
            all_ifaces,
        } => cmd_sample(json, interval, all_ifaces),
        Cmd::Watch {
            json,
            count,
            interval,
            all_ifaces,
        } => cmd_watch(json, count, interval, all_ifaces),
        Cmd::Processes {
            json,
            interval,
            sort,
            order,
            top,
        } => cmd_processes(json, interval, sort.into(), order.into(), top),
        Cmd::Kill { pid, signal, json } => cmd_kill(pid, &signal, json),
        Cmd::Details { pid, json } => cmd_details(pid, json),
        Cmd::Gpu { json } => cmd_gpu(json),
        Cmd::Version => {
            println!("{VERSION}");
            0
        }
        Cmd::Gui => match sm_gui::run() {
            Ok(()) => 0,
            Err(err) => {
                eprintln!("gui: {err}");
                1
            }
        },
    })
}

// ---------------------------------------------------------------- comandos

fn sampler(all_ifaces: bool) -> Sampler<Backend> {
    Sampler::new(Backend::new(), all_ifaces)
}

fn print_snap(snap: &Snapshot, json: bool) {
    if json {
        println!("{}", serde_json::to_string(snap).unwrap());
    } else {
        println!("{}", human_line(snap));
    }
}

/// A linha humana do snapshot (o `_human_line` do brain Python).
fn human_line(snap: &Snapshot) -> String {
    let mem = &snap.mem;
    let mut parts = vec![
        format!(
            "CPU {:.1}% ({} cores)",
            snap.cpu.total,
            snap.cpu.cores.len()
        ),
        format!(
            "load {:.2} {:.2} {:.2}",
            snap.load[0], snap.load[1], snap.load[2]
        ),
        format!(
            "MEM {:.1}/{:.1} GiB",
            mem.used as f64 / GIB,
            mem.total as f64 / GIB
        ),
    ];
    if !snap.net.is_empty() {
        let net: Vec<String> = snap
            .net
            .iter()
            .take(2)
            .map(|d| format!("{} {:.0}K/{:.0}K", d.iface, d.rx / 1024.0, d.tx / 1024.0))
            .collect();
        parts.push(format!("NET {} B/s", net.join(", ")));
    }
    if !snap.temps.is_empty() {
        let temps: Vec<String> = snap
            .temps
            .iter()
            .map(|(k, v)| format!("{k} {v:.0}°C"))
            .collect();
        parts.push(format!("TEMPS {}", temps.join(" ")));
    }
    parts.join("  ·  ")
}

fn cmd_sample(json: bool, interval: f64, all_ifaces: bool) -> u8 {
    match sampler(all_ifaces).sample(interval) {
        Ok(snap) => {
            print_snap(&snap, json);
            0
        }
        Err(e) => {
            eprintln!("sample: {e}");
            1
        }
    }
}

fn cmd_watch(json: bool, count: u32, interval: f64, all_ifaces: bool) -> u8 {
    let s = sampler(all_ifaces);
    let mut prev = match s.read() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("watch: {e}");
            return 1;
        }
    };
    let mut emitted = 0u32;
    loop {
        std::thread::sleep(Duration::from_secs_f64(interval.max(0.0)));
        let Ok(cur) = s.read() else {
            eprintln!("watch: leitura falhou");
            return 1;
        };
        let line = s.line(&prev, &cur, interval);
        prev = cur;
        if json {
            println!("{}", serde_json::to_string(&line).unwrap());
        } else {
            println!("{}", human_line(&line));
        }
        // Python: flush por linha (o stream é pipeado pela GUI).
        let _ = std::io::stdout().flush();
        emitted += 1;
        if count > 0 && emitted >= count {
            return 0;
        }
    }
}

fn cmd_processes(json: bool, interval: f64, sort: SortKey, order: Order, top: usize) -> u8 {
    let rows = match sm_core::procs::list_processes_b(&Backend::new(), interval, sort, order) {
        Ok(rows) => rows,
        Err(e) => {
            eprintln!("processes: {e}");
            return 1;
        }
    };
    if json {
        println!("{}", serde_json::to_string(&rows).unwrap());
        return 0;
    }
    println!(
        "{:>7} {:>10} {:>6} {:>5} {:>9}  NAME",
        "PID", "USER", "CPU%", "MEM%", "RSS"
    );
    for r in rows.iter().take(top) {
        println!(
            "{:>7} {:>10} {:>6.1} {:>5.1} {:>8.0}M  {}",
            r.pid,
            r.user,
            r.cpu,
            r.mem,
            r.rss as f64 / MIB,
            r.name
        );
    }
    0
}

fn cmd_kill(pid: u32, signal: &str, json: bool) -> u8 {
    // Python: SIGNALS.get(args.signal, SIGTERM) — desconhecido cai no TERM.
    let sig = signal.parse::<Signal>().unwrap_or_default();
    let res = Backend::new().kill(pid, sig);
    if json {
        println!("{}", serde_json::to_string(&res).unwrap());
        // Python: exit 0 quando ok, 1 quando falha.
        return u8::from(!res.ok);
    }
    if res.ok {
        println!("sig{signal} enviado a {pid}");
        0
    } else {
        println!("falha em {pid}: {}", res.error.as_deref().unwrap_or("?"));
        1
    }
}

fn cmd_details(pid: u32, json: bool) -> u8 {
    let det = match Backend::new().process_details(pid) {
        Ok(Some(det)) => det,
        Ok(None) => {
            if json {
                println!(
                    "{}",
                    serde_json::to_string(&serde_json::json!({
                        "error": "no such process",
                        "pid": pid,
                    }))
                    .unwrap()
                );
            } else {
                println!("processo {pid} não existe (mais?)");
            }
            return 1;
        }
        Err(e) => {
            eprintln!("details: {e}");
            return 1;
        }
    };
    if json {
        println!("{}", serde_json::to_string(&det).unwrap());
        return 0;
    }
    println!(
        "{}  (pid {}, ppid {}, {}, estado {})",
        det.name, det.pid, det.ppid, det.user, det.state
    );
    println!("exe:  {}", or_q(&det.exe));
    println!("cwd:  {}", or_q(&det.cwd));
    println!("cmd:  {}", det.cmd);
    if let Some(elapsed) = det.elapsed {
        println!("início: {elapsed:.0}s atrás · threads: {}", det.threads);
    }
    println!(
        "rss: {:.0}M · vsz: {:.0}M",
        det.rss as f64 / MIB,
        det.vsz as f64 / MIB
    );
    println!(
        "io: ↓ {:.0}M ↑ {:.0}M",
        det.io.read as f64 / MIB,
        det.io.write as f64 / MIB
    );
    0
}

fn or_q(s: &str) -> &str {
    if s.is_empty() { "?" } else { s }
}

fn cmd_gpu(json: bool) -> u8 {
    // GPUs: nvidia-smi nos dois lados; amdgpu via sysfs no Linux.
    let gpus: Vec<GpuInfo> = Backend::new().gpus();
    if json {
        println!("{}", serde_json::to_string(&gpus).unwrap());
        return 0;
    }
    if gpus.is_empty() {
        println!("sem GPU suportada (nvidia-smi / amdgpu sysfs)");
        return 0;
    }
    for g in &gpus {
        let temp = if g.temp > 0.0 {
            format!(" · {:.0}°C", g.temp)
        } else {
            String::new()
        };
        println!(
            "{}: {:.0}% · {:.0}/{:.0} MiB{}",
            g.name,
            g.util,
            g.mem_used / MIB,
            g.mem_total / MIB,
            temp
        );
    }
    0
}
