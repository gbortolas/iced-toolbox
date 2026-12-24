//! Frequência por core via cpufreq (kHz → MHz).

use std::path::Path;

use crate::round1;

/// ([MHz atual], [MHz máx]) por core.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Freqs {
    pub cur: Vec<f64>,
    pub max: Vec<f64>,
}

fn read_mhz(path: &Path) -> f64 {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|t| t.trim().parse::<i64>().ok())
        .map(|khz| round1(khz as f64 / 1000.0))
        .unwrap_or(0.0)
}

/// ([MHz atual], [MHz máx]) por core via cpufreq (kHz → MHz).
pub fn read_freqs(sysroot: &Path) -> Freqs {
    let base = sysroot.join("devices/system/cpu");
    let mut out = Freqs::default();
    let names: Vec<String> = match std::fs::read_dir(&base) {
        Ok(rd) => {
            let mut v: Vec<String> = rd
                .filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| {
                    n.starts_with("cpu")
                        && n[3..].chars().all(|c| c.is_ascii_digit())
                        && !n[3..].is_empty()
                })
                .collect();
            v.sort_by_key(|n| n[3..].parse::<u32>().unwrap_or(0));
            v
        }
        Err(_) => return out,
    };
    for name in names {
        let freq_dir = base.join(&name).join("cpufreq");
        out.cur.push(read_mhz(&freq_dir.join("scaling_cur_freq")));
        out.max.push(read_mhz(&freq_dir.join("cpuinfo_max_freq")));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn freqs_per_core() {
        let dir = tempfile::tempdir().unwrap();
        for (name, cur, mx) in [("cpu0", 3300000, 5000000), ("cpu1", 4400000, 5000000)] {
            let freq = dir
                .path()
                .join("devices/system/cpu")
                .join(name)
                .join("cpufreq");
            std::fs::create_dir_all(&freq).unwrap();
            std::fs::write(freq.join("scaling_cur_freq"), format!("{cur}\n")).unwrap();
            std::fs::write(freq.join("cpuinfo_max_freq"), format!("{mx}\n")).unwrap();
        }
        let f = read_freqs(dir.path());
        assert_eq!(f.cur, vec![3300.0, 4400.0]);
        assert_eq!(f.max, vec![5000.0, 5000.0]);
    }

    #[test]
    fn freqs_missing_dir_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        let f = read_freqs(dir.path());
        assert!(f.cur.is_empty() && f.max.is_empty());
    }

    #[test]
    fn freqs_broken_file_is_zero() {
        let dir = tempfile::tempdir().unwrap();
        let freq = dir.path().join("devices/system/cpu/cpu0/cpufreq");
        std::fs::create_dir_all(&freq).unwrap();
        std::fs::write(freq.join("scaling_cur_freq"), "lixo\n").unwrap();
        let f = read_freqs(dir.path());
        assert_eq!(f.cur, vec![0.0]);
        assert_eq!(f.max, vec![0.0]);
    }
}
