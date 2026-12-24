//! sm-core — o cérebro do system-monitor.
//!
//! Porta fiel do brain Python (gtk-toolbox/system-monitor/bin/system-monitor,
//! schema 1): leitores de /proc e /sys parametrizáveis por `root`/`sysroot`
//! (fake-roots testáveis), deltas (cpu %, rede e disco em bytes/s), snapshot
//! `Sampler::line` no contrato JSON schema 1, processos (snapshot → delta →
//! lista com sort → details → kill) e GPU (nvidia-smi + amdgpu sysfs).
//!
//! O backend é um trait ([`backend::SystemBackend`]): `LinuxBackend` lê
//! /proc e /sys; `WindowsBackend` usa o sysinfo (S09) sem tocar em quem
//! consome (CLI/GUI). `current_backend` é o que cada plataforma usa.

pub mod backend;
#[cfg(windows)]
pub mod backend_win;
pub mod cpu;
pub mod disk;
pub mod freq;
pub mod gpu;
pub mod mem;
pub mod net;
pub mod procs;
pub mod sampler;
pub mod temps;

/// Schema do contrato JSON do snapshot (o mesmo do brain Python 1.x).
pub const SCHEMA: u32 = 1;

/// Versão do monitor (o `version` do CLI).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// round(x, 1) do Python — suficiente pro contrato (meia-distância
/// exata é raríssima em jiffies/bytes e os testes usam números limpos).
pub fn round1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

/// round(x, 2) do Python (MB/s de disco).
pub fn round2(x: f64) -> f64 {
    (x * 100.0).round() / 100.0
}

/// Timestamp unix em segundos (o `ts` do snapshot).
pub fn now_ts() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// O backend da plataforma: Linux lê /proc e /sys; Windows sysinfo.
#[cfg(unix)]
pub fn current_backend() -> backend::LinuxBackend {
    backend::LinuxBackend::default()
}

/// O backend da plataforma: Windows via sysinfo.
#[cfg(windows)]
pub fn current_backend() -> backend_win::WindowsBackend {
    backend_win::WindowsBackend::new()
}
