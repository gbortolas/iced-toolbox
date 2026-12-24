//! Backend: a fonte dos dados. O trait existe agora com a impl Linux
//! (lê /proc e /sys); o backend Windows (sysinfo) entra no S09 sem
//! tocar em quem consome (CLI/GUI).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::cpu::{CpuJiffies, read_cpu};
#[cfg(unix)]
use crate::disk::disk_usage;
use crate::disk::{DiskStats, read_diskstats, read_mounts};
use crate::freq::{Freqs, read_freqs};
use crate::gpu::{GpuInfo, read_gpus};
use crate::mem::{MemInfo, read_loadavg, read_meminfo, read_uptime};
use crate::net::{NetDev, read_netdev};
use crate::procs::{KillResult, ProcDetails, ProcSnapshot, Signal, proc_snapshot};
use crate::temps::{read_nvme_temps, read_temps};

/// A fonte de tudo que o monitor lê. Linux: arquivos em /proc e /sys
/// (parametrizáveis por root p/ testes); Windows: sysinfo.
pub trait SystemBackend: Send + Sync {
    /// Jiffies de CPU (total + por core).
    fn cpu(&self) -> std::io::Result<CpuJiffies>;
    /// Memória em bytes.
    fn meminfo(&self) -> std::io::Result<MemInfo>;
    /// [1m, 5m, 15m].
    fn loadavg(&self) -> std::io::Result<[f64; 3]>;
    /// Segundos de uptime.
    fn uptime(&self) -> std::io::Result<f64>;
    /// {iface: (rx, tx)} em bytes.
    fn netdev(&self) -> std::io::Result<NetDev>;
    /// [(dev, mountpoint)] reais (sem pseudo-fs).
    fn mounts(&self) -> std::io::Result<Vec<(String, String)>>;
    /// {dev: (sectores lidos, escritos, io_ms)}.
    fn diskstats(&self) -> std::io::Result<DiskStats>;
    /// (total, used) em bytes do ponto de montagem. O default é None;
    /// LinuxBackend (statvfs) e o backend Windows (sysinfo, S09)
    /// sobrescrevem.
    fn disk_usage(&self, _mount: &Path) -> Option<(u64, u64)> {
        None
    }
    /// {cpu, ccd*, igpu} em °C.
    fn temps(&self) -> BTreeMap<String, f64>;
    /// [(nome, °C)] dos sensores NVMe.
    fn nvme_temps(&self) -> Vec<(String, f64)>;
    /// ([MHz atual], [MHz máx]) por core.
    fn freqs(&self) -> Freqs;
    /// Uma passada em /proc/<pid>/.
    fn proc_snapshot(&self) -> std::io::Result<ProcSnapshot>;
    /// Detalhes de um processo (o drawer da GUI / `details --json`).
    fn process_details(&self, pid: u32) -> std::io::Result<Option<ProcDetails>>;
    /// Envia sinal a um processo.
    fn kill(&self, pid: u32, sig: Signal) -> KillResult;
    /// GPUs (nvidia primeiro, senão amdgpu).
    fn gpus(&self) -> Vec<GpuInfo>;
}

/// Backend Linux: leitores de /proc e /sys. `with_roots` aponta pro
/// fake-root de teste.
#[derive(Debug, Clone)]
pub struct LinuxBackend {
    proc_root: PathBuf,
    sys_root: PathBuf,
}

impl Default for LinuxBackend {
    fn default() -> Self {
        Self {
            proc_root: PathBuf::from("/proc"),
            sys_root: PathBuf::from("/sys"),
        }
    }
}

impl LinuxBackend {
    /// Alias de `default()` (mesma API do WindowsBackend::new).
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_roots(proc_root: impl Into<PathBuf>, sys_root: impl Into<PathBuf>) -> Self {
        Self {
            proc_root: proc_root.into(),
            sys_root: sys_root.into(),
        }
    }

    pub fn proc_root(&self) -> &Path {
        &self.proc_root
    }

    pub fn sys_root(&self) -> &Path {
        &self.sys_root
    }
}

impl SystemBackend for LinuxBackend {
    fn cpu(&self) -> std::io::Result<CpuJiffies> {
        read_cpu(&self.proc_root)
    }

    fn meminfo(&self) -> std::io::Result<MemInfo> {
        read_meminfo(&self.proc_root)
    }

    fn loadavg(&self) -> std::io::Result<[f64; 3]> {
        read_loadavg(&self.proc_root)
    }

    fn uptime(&self) -> std::io::Result<f64> {
        read_uptime(&self.proc_root)
    }

    fn netdev(&self) -> std::io::Result<NetDev> {
        read_netdev(&self.proc_root)
    }

    fn mounts(&self) -> std::io::Result<Vec<(String, String)>> {
        read_mounts(&self.proc_root)
    }

    fn diskstats(&self) -> std::io::Result<DiskStats> {
        read_diskstats(&self.proc_root)
    }

    #[cfg(unix)]
    fn disk_usage(&self, mount: &Path) -> Option<(u64, u64)> {
        disk_usage(mount)
    }

    fn temps(&self) -> BTreeMap<String, f64> {
        read_temps(&self.sys_root)
    }

    fn nvme_temps(&self) -> Vec<(String, f64)> {
        read_nvme_temps(&self.sys_root)
    }

    fn freqs(&self) -> Freqs {
        read_freqs(&self.sys_root)
    }

    fn proc_snapshot(&self) -> std::io::Result<ProcSnapshot> {
        proc_snapshot(&self.proc_root)
    }

    fn process_details(&self, pid: u32) -> std::io::Result<Option<ProcDetails>> {
        crate::procs::read_process_details(pid, &self.proc_root)
    }

    fn kill(&self, pid: u32, sig: Signal) -> KillResult {
        crate::procs::kill_process(pid, sig)
    }

    fn gpus(&self) -> Vec<GpuInfo> {
        read_gpus(&self.sys_root)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn linux_backend_reads_real_machine() {
        let b = LinuxBackend::default();
        assert!(b.cpu().unwrap().total.len() >= 8);
        assert!(b.meminfo().unwrap().total > 0);
        assert!(b.uptime().unwrap() > 0.0);
        assert!(b.netdev().unwrap().contains_key("lo"));
        assert!(b.mounts().unwrap().iter().any(|(_, m)| m == "/"));
        assert!(b.proc_snapshot().unwrap().contains_key(&1));
    }

    #[test]
    fn with_roots_points_at_fixture() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("stat"), "cpu  1 2 3 4 5 6 7 8 9 10\n").unwrap();
        let b = LinuxBackend::with_roots(dir.path().join("proc"), dir.path().join("sys"));
        // sysroot sem cpu/ vazio; procroot com stat
        assert!(b.cpu().is_err()); // proc_root ainda não existe
        std::fs::create_dir_all(dir.path().join("proc")).unwrap();
        std::fs::write(dir.path().join("proc/stat"), "cpu  1 2 3 4 5 6 7 8 9 10\n").unwrap();
        let cpu = b.cpu().unwrap();
        assert_eq!(cpu.total, vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
        assert_eq!(b.proc_root(), dir.path().join("proc"));
        assert_eq!(b.sys_root(), dir.path().join("sys"));
    }
}
