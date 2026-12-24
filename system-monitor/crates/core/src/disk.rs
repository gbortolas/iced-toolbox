//! Discos: /proc/diskstats, /proc/mounts, as taxas em MB/s + %util e o
//! disk_usage (statvfs) do ponto de montagem.

use std::collections::BTreeMap;
use std::path::Path;

use crate::{round1, round2};

/// {dev: (sectores_lidos, sectores_escritos, io_ticks_ms)} de
/// /proc/diskstats. Campos 0-based: 5=sectores lidos, 9=escritos,
/// 12=ms fazendo I/O (o mesmo que o iostat usa p/ %util).
pub type DiskStats = BTreeMap<String, (u64, u64, u64)>;

/// Taxa de um dispositivo em MB/s + %util do intervalo.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct DiskRate {
    pub dev: String,
    pub read_mbs: f64,
    pub write_mbs: f64,
    pub util_pct: f64,
}

/// Falsos sistemas de arquivos que não merecem aparecer na aba de discos.
const PSEUDO_FS: [&str; 23] = [
    "proc",
    "sysfs",
    "devtmpfs",
    "devpts",
    "tmpfs",
    "cgroup",
    "cgroup2",
    "pstore",
    "debugfs",
    "tracefs",
    "autofs",
    "mqueue",
    "hugetlbfs",
    "binfmt_misc",
    "configfs",
    "fusectl",
    "ramfs",
    "nsfs",
    "bpf",
    "rpc_pipefs",
    "sunrpc",
    "securityfs",
    "efivarfs",
];

/// [(dev, mountpoint)] filtrando falsos sistemas de arquivos e os mounts
/// temporários de AppImage (/tmp/.mount_*).
pub fn read_mounts(root: &Path) -> std::io::Result<Vec<(String, String)>> {
    let txt = std::fs::read_to_string(root.join("mounts"))?;
    let mut out = Vec::new();
    for line in txt.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() < 3 {
            continue;
        }
        let (dev, mount, fstype) = (f[0], f[1], f[2]);
        if PSEUDO_FS.contains(&fstype) || mount.starts_with("/tmp/.mount_") {
            continue;
        }
        out.push((dev.to_string(), mount.to_string()));
    }
    Ok(out)
}

/// {dev: (sectores lidos, escritos, io_ms)} de /proc/diskstats.
pub fn read_diskstats(root: &Path) -> std::io::Result<DiskStats> {
    let txt = std::fs::read_to_string(root.join("diskstats"))?;
    let mut out = DiskStats::new();
    for line in txt.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() < 13 {
            continue;
        }
        let n = |i: usize| f[i].parse::<u64>().unwrap_or(0);
        out.insert(f[2].to_string(), (n(5), n(9), n(12)));
    }
    Ok(out)
}

/// [{dev, read_mbs, write_mbs, util_pct}] entre duas leituras de
/// read_diskstats (setores → MB/s; io_ticks → % do intervalo).
pub fn disk_delta(prev: &DiskStats, cur: &DiskStats, interval: f64) -> Vec<DiskRate> {
    let mut out: Vec<DiskRate> = Vec::new();
    for (dev, &(r, w, t)) in cur {
        if let Some(&(pr, pw, pt)) = prev.get(dev) {
            out.push(DiskRate {
                dev: dev.clone(),
                read_mbs: round2(r.saturating_sub(pr) as f64 * 512.0 / interval / 1024.0 / 1024.0),
                write_mbs: round2(w.saturating_sub(pw) as f64 * 512.0 / interval / 1024.0 / 1024.0),
                util_pct: (round1(t.saturating_sub(pt) as f64 / (interval * 1000.0) * 100.0))
                    .min(100.0),
            });
        }
    }
    out.sort_by(|a, b| a.dev.cmp(&b.dev));
    out
}

/// (total, used) em bytes do ponto de montagem via statvfs — o
/// `shutil.disk_usage` do brain Python. No Windows o backend sysinfo
/// (S09) traz os números.
#[cfg(unix)]
pub fn disk_usage(mount: &Path) -> Option<(u64, u64)> {
    use std::ffi::CString;
    use std::mem::zeroed;
    let c = CString::new(mount.as_os_str().to_str()?).ok()?;
    // SAFETY: buffer zeroado e ponteiro válido pro statvfs da libc.
    let mut st: libc::statvfs = unsafe { zeroed() };
    let rc = unsafe { libc::statvfs(c.as_ptr(), &mut st) };
    if rc != 0 {
        return None;
    }
    let frsize = if st.f_frsize > 0 {
        st.f_frsize
    } else {
        st.f_bsize
    };
    let total = st.f_blocks.saturating_mul(frsize);
    let free = st.f_bfree.saturating_mul(frsize);
    Some((total, total.saturating_sub(free)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mounts_filter() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("mounts"),
            "/dev/sda1 / ext4 rw 0 0\n\
             sysfs /sys sysfs rw 0 0\n\
             /dev/nvme0n1p1 /home ext4 rw 0 0\n\
             /dev/loop3 /tmp/.mount_ShadowedS8QAbCd squashfs rw 0 0\n\
             /dev/loop4 /tmp/.mount_ParaXy7THq ext4 rw 0 0\n",
        )
        .unwrap();
        let mounts = read_mounts(dir.path()).unwrap();
        assert_eq!(
            mounts,
            vec![
                ("/dev/sda1".to_string(), "/".to_string()),
                ("/dev/nvme0n1p1".to_string(), "/home".to_string()),
            ]
        );
    }

    #[test]
    fn diskstats_parse() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("diskstats"),
            " 8 1 sda1 100 0 1000 50 200 0 2000 60 0 500 600\n\
             curta sem campos\n",
        )
        .unwrap();
        let ds = read_diskstats(dir.path()).unwrap();
        assert_eq!(ds.get("sda1"), Some(&(1000, 2000, 500)));
        assert_eq!(ds.len(), 1);
    }

    #[test]
    fn disk_delta_util_and_rate() {
        let prev: DiskStats = [("sda1".to_string(), (1000, 2000, 500))]
            .into_iter()
            .collect();
        let cur: DiskStats = [
            ("sda1".to_string(), (2024, 3024, 1300)),
            ("sdb".to_string(), (0, 0, 0)),
        ]
        .into_iter()
        .collect();
        let rows = disk_delta(&prev, &cur, 2.0);
        assert_eq!(rows.len(), 1); // sdb não tem prev
        let d = &rows[0];
        assert_eq!(d.read_mbs, round2(1024.0 * 512.0 / 2.0 / 1024.0 / 1024.0));
        assert_eq!(d.write_mbs, round2(1024.0 * 512.0 / 2.0 / 1024.0 / 1024.0));
        assert_eq!(d.util_pct, 40.0); // 800 ms de I/O em 2 s
    }

    #[cfg(unix)]
    #[test]
    fn disk_usage_real_root() {
        let (total, used) = disk_usage(Path::new("/")).expect("statvfs em /");
        assert!(total > 0);
        assert!(used <= total);
    }
}
