//! CPU: jiffies de /proc/stat e o delta em % (idle = idle + iowait).

use std::path::Path;

use crate::round1;

/// Jiffies brutos de /proc/stat: total + por core (ordenado por número).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CpuJiffies {
    pub total: Vec<u64>,
    pub cores: Vec<(String, Vec<u64>)>,
}

/// {total: [jiffies], cores: [(nome, [jiffies]), ...]} de /proc/stat.
pub fn read_cpu(root: &Path) -> std::io::Result<CpuJiffies> {
    let txt = std::fs::read_to_string(root.join("stat"))?;
    let mut out = CpuJiffies::default();
    for line in txt.lines() {
        if !line.starts_with("cpu") {
            break;
        }
        let parts: Vec<u64> = line
            .split_whitespace()
            .skip(1)
            .filter_map(|x| x.parse().ok())
            .collect();
        if line.starts_with("cpu ") {
            out.total = parts;
        } else if line.as_bytes().get(3).is_some_and(u8::is_ascii_digit) {
            let name = line.split_whitespace().next().unwrap_or_default();
            out.cores.push((name.to_string(), parts));
        }
    }
    out.cores
        .sort_by_key(|(name, _)| name[3..].parse::<u32>().unwrap_or(0));
    Ok(out)
}

/// % de uso entre duas leituras de jiffies (idle = idle + iowait).
fn pct_jiffies(prev: &[u64], cur: &[u64]) -> f64 {
    let dt: Vec<u64> = prev
        .iter()
        .zip(cur)
        .map(|(p, c)| c.saturating_sub(*p))
        .collect();
    let span: u64 = dt.iter().take(8).sum();
    if span == 0 {
        return 0.0;
    }
    let idle = dt.get(3).copied().unwrap_or(0) + dt.get(4).copied().unwrap_or(0);
    let busy = span.saturating_sub(idle.min(span));
    (busy as f64 / span as f64 * 100.0).clamp(0.0, 100.0)
}

/// % de uso entre duas leituras de jiffies.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CpuDelta {
    pub total: f64,
    pub cores: Vec<(String, f64)>,
}

/// {total: %, cores: [(nome, %)]} a partir de duas leituras de read_cpu.
pub fn cpu_delta(prev: &CpuJiffies, cur: &CpuJiffies) -> CpuDelta {
    if prev.total.is_empty() || cur.total.is_empty() {
        return CpuDelta::default();
    }
    CpuDelta {
        total: round1(pct_jiffies(&prev.total, &cur.total)),
        cores: prev
            .cores
            .iter()
            .zip(&cur.cores)
            .map(|((name, p), (_, c))| (name.clone(), round1(pct_jiffies(p, c))))
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const V1: &str = "cpu  1000 0 500 3000 400 0 100 0 0 0\n\
                      cpu0 500 0 250 1500 200 0 50 0 0 0\n\
                      cpu1 500 0 250 1500 200 0 50 0 0 0\n";
    const V2: &str = "cpu  1100 0 550 3200 450 0 100 0 0 0\n\
                      cpu0 550 0 275 1600 225 0 50 0 0 0\n\
                      cpu1 550 0 275 1600 225 0 50 0 0 0\n";

    #[test]
    fn read_cpu_shape() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("stat"), V1).unwrap();
        let cpu = read_cpu(dir.path()).unwrap();
        assert_eq!(cpu.total.iter().take(8).sum::<u64>(), 5000);
        let names: Vec<&str> = cpu.cores.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["cpu0", "cpu1"]);
    }

    #[test]
    fn cores_sorted_by_number() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("stat"),
            "cpu  1 2 3 4 5 6 7 8 9 10\n\
             cpu10 1 2 3 4 5 6 7 8 9 10\n\
             cpu2 1 2 3 4 5 6 7 8 9 10\n",
        )
        .unwrap();
        let cpu = read_cpu(dir.path()).unwrap();
        let names: Vec<&str> = cpu.cores.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["cpu2", "cpu10"]);
    }

    #[test]
    fn cpu_delta_known() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("stat"), V1).unwrap();
        let prev = read_cpu(dir.path()).unwrap();
        std::fs::write(dir.path().join("stat"), V2).unwrap();
        let cur = read_cpu(dir.path()).unwrap();
        let delta = cpu_delta(&prev, &cur);
        // dt = [100,0,50,200,50,0,0,0] → span 400, idle 250 → 37.5%
        assert_eq!(delta.total, 37.5);
        assert_eq!(
            delta.cores,
            vec![("cpu0".to_string(), 37.5), ("cpu1".to_string(), 37.5)]
        );
    }

    #[test]
    fn cpu_delta_empty() {
        let empty = CpuJiffies::default();
        let full = read_cpu_from_str(V1);
        assert_eq!(cpu_delta(&empty, &full), CpuDelta::default());
        assert_eq!(cpu_delta(&full, &empty), CpuDelta::default());
    }

    fn read_cpu_from_str(txt: &str) -> CpuJiffies {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("stat"), txt).unwrap();
        read_cpu(dir.path()).unwrap()
    }
}
