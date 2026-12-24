//! Snapshot schema 1: uma leitura de tudo (`Raw`) + `line` que transforma
//! duas leituras num snapshot com deltas — o contrato JSON que o brain
//! Python (`Sampler.line`) emitia e que CLI/GUI consomem.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use serde::Serialize;

use crate::backend::SystemBackend;
use crate::cpu::{CpuJiffies, cpu_delta};
use crate::disk::{DiskRate, DiskStats, disk_delta};
use crate::freq::Freqs;
use crate::mem::MemInfo;
use crate::net::{NetDev, NetRate, net_delta};
use crate::{SCHEMA, now_ts};

/// Uma leitura de tudo (a entrada crua do `line`).
#[derive(Debug, Clone)]
pub struct Raw {
    pub cpu: CpuJiffies,
    pub meminfo: MemInfo,
    pub load: [f64; 3],
    pub uptime: f64,
    pub net: NetDev,
    pub diskstats: DiskStats,
    pub mounts: Vec<(String, String)>,
    pub temps: BTreeMap<String, f64>,
    pub nvme: Vec<(String, f64)>,
    pub freqs: Freqs,
}

/// Bloco de CPU do snapshot: % total, % por core e MHz por core.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CpuSnap {
    pub total: f64,
    pub cores: Vec<f64>,
    pub freq_cur: Vec<f64>,
    pub freq_max: Vec<f64>,
}

/// Linha de disco do snapshot: o mount, o dispositivo curto (basename),
/// o uso e as taxas do intervalo.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DiskSnap {
    pub mount: String,
    pub dev: String,
    pub total: u64,
    pub used: u64,
    pub read_mbs: f64,
    pub write_mbs: f64,
    pub util_pct: f64,
}

/// Snapshot schema 1 — o contrato JSON do `sample --json`/`watch --json`
/// (o mesmo dict que o brain Python 1.x imprimia).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Snapshot {
    pub schema: u32,
    pub ts: f64,
    pub uptime: f64,
    pub load: [f64; 3],
    pub cpu: CpuSnap,
    pub mem: MemInfo,
    pub net: Vec<NetRate>,
    pub disks: Vec<DiskSnap>,
    pub temps: BTreeMap<String, f64>,
    pub nvme: Vec<(String, f64)>,
}

/// Uma leitura de tudo; `line(prev, cur, interval)` transforma duas
/// leituras num snapshot com deltas (cpu %, rede e disco em bytes/s).
pub struct Sampler<B: SystemBackend> {
    backend: B,
    all_ifaces: bool,
}

impl<B: SystemBackend> Sampler<B> {
    pub fn new(backend: B, all_ifaces: bool) -> Self {
        Self {
            backend,
            all_ifaces,
        }
    }

    pub fn backend(&self) -> &B {
        &self.backend
    }

    /// Uma leitura de tudo.
    pub fn read(&self) -> std::io::Result<Raw> {
        Ok(Raw {
            cpu: self.backend.cpu()?,
            meminfo: self.backend.meminfo()?,
            load: self.backend.loadavg()?,
            uptime: self.backend.uptime()?,
            net: self.backend.netdev()?,
            diskstats: self.backend.diskstats()?,
            mounts: self.backend.mounts()?,
            temps: self.backend.temps(),
            nvme: self.backend.nvme_temps(),
            freqs: self.backend.freqs(),
        })
    }

    /// Duas leituras → snapshot com deltas.
    pub fn line(&self, prev: &Raw, cur: &Raw, interval: f64) -> Snapshot {
        let cpu = cpu_delta(&prev.cpu, &cur.cpu);
        let by_dev: BTreeMap<String, DiskRate> =
            disk_delta(&prev.diskstats, &cur.diskstats, interval)
                .into_iter()
                .map(|d| (d.dev.clone(), d))
                .collect();
        let mut disks = Vec::new();
        for (dev, mount) in &cur.mounts {
            // basename do dev: /dev/sda1 → sda1 (a chave do diskstats).
            let short = Path::new(dev)
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| dev.clone());
            let zero = DiskRate {
                dev: short.clone(),
                read_mbs: 0.0,
                write_mbs: 0.0,
                util_pct: 0.0,
            };
            let rate = by_dev.get(&short).unwrap_or(&zero);
            let (total, used) = self.backend.disk_usage(Path::new(mount)).unwrap_or((0, 0));
            disks.push(DiskSnap {
                mount: mount.clone(),
                dev: short,
                total,
                used,
                read_mbs: rate.read_mbs,
                write_mbs: rate.write_mbs,
                util_pct: rate.util_pct,
            });
        }
        Snapshot {
            schema: SCHEMA,
            ts: now_ts(),
            uptime: cur.uptime,
            load: cur.load,
            cpu: CpuSnap {
                total: cpu.total,
                cores: cpu.cores.iter().map(|(_, pct)| *pct).collect(),
                freq_cur: cur.freqs.cur.clone(),
                freq_max: cur.freqs.max.clone(),
            },
            mem: cur.meminfo.clone(),
            net: net_delta(&prev.net, &cur.net, interval, self.all_ifaces),
            disks,
            temps: cur.temps.clone(),
            nvme: cur.nvme.clone(),
        }
    }

    /// read → sleep(interval) → read → line (o `Sampler.sample` do brain).
    pub fn sample(&self, interval: f64) -> std::io::Result<Snapshot> {
        let prev = self.read()?;
        std::thread::sleep(Duration::from_secs_f64(interval.max(0.0)));
        let cur = self.read()?;
        Ok(self.line(&prev, &cur, interval))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::LinuxBackend;

    const V1: &str = "cpu  1000 0 500 3000 400 0 100 0 0 0\n\
                      cpu0 500 0 250 1500 200 0 50 0 0 0\n\
                      cpu1 500 0 250 1500 200 0 50 0 0 0\n";
    #[cfg(unix)]
    const V2: &str = "cpu  1100 0 550 3200 450 0 100 0 0 0\n\
                      cpu0 550 0 275 1600 225 0 50 0 0 0\n\
                      cpu1 550 0 275 1600 225 0 50 0 0 0\n";

    fn sampler(proc: &Path, sys: &Path) -> Sampler<LinuxBackend> {
        Sampler::new(LinuxBackend::with_roots(proc, sys), false)
    }

    /// Fixture fiel do test_line_deltas_and_disks do test_core.py.
    fn write_fixture(proc: &Path) {
        std::fs::create_dir_all(proc.join("net")).unwrap();
        std::fs::write(proc.join("stat"), V1).unwrap();
        std::fs::write(
            proc.join("meminfo"),
            "MemTotal: 100000 kB\nMemAvailable: 40000 kB\n",
        )
        .unwrap();
        std::fs::write(proc.join("loadavg"), "1.5 1.0 0.5 1/2955 765664\n").unwrap();
        std::fs::write(proc.join("uptime"), "47523.10 100000.0\n").unwrap();
        std::fs::write(
            proc.join("diskstats"),
            " 8 1 sda1 100 0 1000 50 200 0 2000 60 0 500 600\n",
        )
        .unwrap();
        std::fs::write(proc.join("mounts"), "/dev/sda1 / ext4 rw 0 0\n").unwrap();
        std::fs::write(
            proc.join("net/dev"),
            "Inter-|   Receive\n face |bytes x\n  eth0: 1000 0 0 0 0 0 0 0 5000 0 0 0 0 0 0 0\n",
        )
        .unwrap();
    }

    // statvfs do mount real "/" — fixture Linux, só roda no unix.
    #[cfg(unix)]
    #[test]
    fn line_deltas_and_disks() {
        let dir = tempfile::tempdir().unwrap();
        let proc = dir.path().join("proc");
        let sys = dir.path().join("sys");
        write_fixture(&proc);
        let s = sampler(&proc, &sys);
        let prev = s.read().unwrap();
        std::fs::write(proc.join("stat"), V2).unwrap();
        std::fs::write(
            proc.join("diskstats"),
            " 8 1 sda1 150 0 1050 50 300 0 2100 60 0 1000 1100\n",
        )
        .unwrap();
        std::fs::write(
            proc.join("net/dev"),
            "Inter-|   Receive\n face |bytes x\n  eth0: 6000 0 0 0 0 0 0 0 15000 0 0 0 0 0 0 0\n",
        )
        .unwrap();
        let cur = s.read().unwrap();
        let line = s.line(&prev, &cur, 1.0);
        assert_eq!(line.schema, 1);
        assert_eq!(line.cpu.total, 37.5);
        assert_eq!(line.cpu.cores, vec![37.5, 37.5]);
        assert_eq!(line.mem.used, 60000 * 1024);
        assert_eq!(line.uptime, 47523.10);
        assert_eq!(line.net[0].rx, 5000.0);
        let disk = &line.disks[0];
        assert_eq!(disk.dev, "sda1");
        assert_eq!(disk.mount, "/");
        assert_eq!(disk.read_mbs, crate::round2(50.0 * 512.0 / 1024.0 / 1024.0));
        assert_eq!(
            disk.write_mbs,
            crate::round2(100.0 * 512.0 / 1024.0 / 1024.0)
        );
        assert_eq!(disk.util_pct, 50.0); // 500 ms de I/O em 1 s
        assert!(disk.total > 0); // statvfs do mount real "/"
    }

    #[test]
    fn line_freqs_and_nvme() {
        let dir = tempfile::tempdir().unwrap();
        let proc = dir.path().join("proc");
        let sys = dir.path().join("sys");
        write_fixture(&proc);
        std::fs::write(proc.join("diskstats"), "").unwrap();
        std::fs::write(proc.join("mounts"), "").unwrap();
        std::fs::write(proc.join("net/dev"), "Inter-|   Receive\n face |bytes x\n").unwrap();
        for (name, cur, mx) in [("cpu0", 3300000, 5000000), ("cpu1", 4400000, 5000000)] {
            let freq = sys.join("devices/system/cpu").join(name).join("cpufreq");
            std::fs::create_dir_all(&freq).unwrap();
            std::fs::write(freq.join("scaling_cur_freq"), format!("{cur}\n")).unwrap();
            std::fs::write(freq.join("cpuinfo_max_freq"), format!("{mx}\n")).unwrap();
        }
        let nvme = sys.join("class/hwmon/hwmon0");
        std::fs::create_dir_all(&nvme).unwrap();
        std::fs::write(nvme.join("name"), "nvme\n").unwrap();
        std::fs::write(nvme.join("temp1_input"), "42900\n").unwrap();
        let s = sampler(&proc, &sys);
        let line = s.line(&s.read().unwrap(), &s.read().unwrap(), 1.0);
        assert_eq!(line.cpu.freq_cur, vec![3300.0, 4400.0]);
        assert_eq!(line.cpu.freq_max, vec![5000.0, 5000.0]);
        assert_eq!(line.nvme, vec![("nvme0".to_string(), 42.9)]);
        assert!(line.disks.is_empty());
        assert!(line.net.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn sample_shape_real_machine() {
        let s = sampler(Path::new("/proc"), Path::new("/sys"));
        let snap = s.sample(0.1).unwrap();
        assert_eq!(snap.schema, 1);
        assert!(snap.ts > 0.0);
        assert!(!snap.cpu.cores.is_empty());
        // cpufreq nem sempre existe (VMs): quando vem, casa com os cores.
        if !snap.cpu.freq_cur.is_empty() {
            assert_eq!(snap.cpu.cores.len(), snap.cpu.freq_cur.len());
        }
        assert!(snap.mem.total > 0);
        assert!(snap.uptime > 0.0);
        assert_eq!(snap.load.len(), 3);
        // O JSON serializa o contrato schema 1 inteiro.
        let json = serde_json::to_value(&snap).unwrap();
        for key in [
            "schema", "ts", "uptime", "load", "cpu", "mem", "net", "disks", "temps", "nvme",
        ] {
            assert!(json.get(key).is_some(), "chave {key}");
        }
    }
}
