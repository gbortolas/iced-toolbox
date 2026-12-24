//! Memória: meminfo em bytes, loadavg e uptime.

use std::collections::HashMap;
use std::path::Path;

/// meminfo em bytes: total, usado (total-available), swap e breakdown.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct MemInfo {
    pub total: u64,
    pub used: u64,
    pub available: u64,
    pub buffers: u64,
    pub cached: u64,
    pub swap_total: u64,
    pub swap_used: u64,
}

/// meminfo em bytes: total, usado (total-available), swap.
/// Valores do /proc/meminfo vêm em kB.
pub fn read_meminfo(root: &Path) -> std::io::Result<MemInfo> {
    let txt = std::fs::read_to_string(root.join("meminfo"))?;
    let mut kb: HashMap<&str, u64> = HashMap::new();
    for line in txt.lines() {
        let Some((key, rest)) = line.split_once(':') else {
            continue;
        };
        let Some(v) = rest
            .split_whitespace()
            .next()
            .and_then(|x| x.parse::<u64>().ok())
        else {
            continue;
        };
        kb.insert(key.trim(), v * 1024);
    }
    let get = |k: &str| kb.get(k).copied().unwrap_or(0);
    let total = get("MemTotal");
    let available = kb
        .get("MemAvailable")
        .copied()
        .or_else(|| kb.get("MemFree").copied())
        .unwrap_or(0);
    let swap_total = get("SwapTotal");
    Ok(MemInfo {
        total,
        used: total.saturating_sub(available),
        available,
        buffers: get("Buffers"),
        // SReclaimable é slab recuperável — conta como cache.
        cached: get("Cached") + get("SReclaimable"),
        swap_total,
        swap_used: swap_total.saturating_sub(get("SwapFree")),
    })
}

/// [1m, 5m, 15m] de /proc/loadavg.
pub fn read_loadavg(root: &Path) -> std::io::Result<[f64; 3]> {
    let txt = std::fs::read_to_string(root.join("loadavg"))?;
    let mut it = txt.split_whitespace();
    let mut f = || it.next().and_then(|x| x.parse::<f64>().ok()).unwrap_or(0.0);
    Ok([f(), f(), f()])
}

/// Segundos de /proc/uptime.
pub fn read_uptime(root: &Path) -> std::io::Result<f64> {
    let txt = std::fs::read_to_string(root.join("uptime"))?;
    Ok(txt
        .split_whitespace()
        .next()
        .and_then(|x| x.parse::<f64>().ok())
        .unwrap_or(0.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meminfo_used_and_swap() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("meminfo"),
            "MemTotal:      100000 kB\nMemFree: 1000 kB\n\
             MemAvailable:  40000 kB\nSwapTotal:  10000 kB\n\
             SwapFree:       4000 kB\n",
        )
        .unwrap();
        let mem = read_meminfo(dir.path()).unwrap();
        assert_eq!(mem.used, 60000 * 1024);
        assert_eq!(mem.available, 40000 * 1024);
        assert_eq!(mem.swap_used, 6000 * 1024);
    }

    #[test]
    fn meminfo_buffers_cached() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("meminfo"),
            "MemTotal: 100000 kB\nMemFree: 10000 kB\n\
             MemAvailable: 40000 kB\nBuffers: 2048 kB\n\
             Cached: 8192 kB\nSReclaimable: 1024 kB\n",
        )
        .unwrap();
        let mem = read_meminfo(dir.path()).unwrap();
        assert_eq!(mem.buffers, 2048 * 1024);
        assert_eq!(mem.cached, (8192 + 1024) * 1024);
    }

    #[test]
    fn meminfo_available_falls_back_to_free() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("meminfo"),
            "MemTotal: 1000 kB\nMemFree: 400 kB\n",
        )
        .unwrap();
        let mem = read_meminfo(dir.path()).unwrap();
        assert_eq!(mem.available, 400 * 1024);
        assert_eq!(mem.used, 600 * 1024);
    }

    #[test]
    fn loadavg_and_uptime() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("loadavg"), "1.5 1.0 0.5 1/2955 765664\n").unwrap();
        std::fs::write(dir.path().join("uptime"), "47523.10 100000.0\n").unwrap();
        assert_eq!(read_loadavg(dir.path()).unwrap(), [1.5, 1.0, 0.5]);
        assert_eq!(read_uptime(dir.path()).unwrap(), 47523.10);
    }
}
