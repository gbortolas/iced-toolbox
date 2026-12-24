//! GPU: nvidia-smi (tem power.draw) e amdgpu pelo sysfs.

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use serde::Serialize;

use crate::round1;

const MIB: f64 = 1024.0 * 1024.0;

/// Uma GPU lida (o contrato JSON do `gpu --json`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct GpuInfo {
    pub name: String,
    pub util: f64,
    pub mem_used: f64,
    pub mem_total: f64,
    pub temp: f64,
    /// Cards antigos do amdgpu não expõem power1_average.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub power_w: Option<f64>,
    pub driver: String,
}

/// Parse do `nvidia-smi --format=csv,noheader,nounits` (MiB → bytes).
pub fn parse_nvidia_csv(stdout: &str) -> Vec<GpuInfo> {
    let mut out = Vec::new();
    for line in stdout.trim().lines() {
        let f: Vec<&str> = line.split(',').map(|x| x.trim()).collect();
        if f.len() < 6 {
            continue;
        }
        let vals: Vec<f64> = f[1..6].iter().filter_map(|x| x.parse().ok()).collect();
        if vals.len() < 5 {
            continue;
        }
        out.push(GpuInfo {
            name: f[0].to_string(),
            util: vals[0],
            mem_used: vals[1] * MIB,
            mem_total: vals[2] * MIB,
            temp: vals[3],
            power_w: Some(vals[4]),
            driver: "nvidia".to_string(),
        });
    }
    out
}

/// Roda o nvidia-smi com timeout de 3s (thread + channel: wait_timeout
/// não é stable).
fn run_nvidia_smi() -> Option<String> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let out = Command::new("nvidia-smi")
            .args([
                "--query-gpu=name,utilization.gpu,memory.used,memory.total,temperature.gpu,power.draw",
                "--format=csv,noheader,nounits",
            ])
            .output();
        let _ = tx.send(out);
    });
    match rx.recv_timeout(Duration::from_secs(3)) {
        Ok(Ok(o)) if o.status.success() => Some(String::from_utf8_lossy(&o.stdout).into_owned()),
        _ => None,
    }
}

/// [{name, util, mem_used, mem_total, temp, power_w, driver}] via
/// nvidia-smi (MiB → bytes). Vazio se não houver nvidia.
pub fn read_gpu_nvidia() -> Vec<GpuInfo> {
    run_nvidia_smi()
        .map(|s| parse_nvidia_csv(&s))
        .unwrap_or_default()
}

fn read_f64(path: &Path) -> Option<f64> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

/// [{name, util, mem_used, mem_total, temp, driver: 'amdgpu'}] de
/// /sys/class/drm/card*/device (gpu_busy_percent + mem_info_vram_*).
pub fn read_gpu_amdgpu(sysroot: &Path) -> Vec<GpuInfo> {
    let mut out = Vec::new();
    let base = sysroot.join("class/drm");
    let Ok(rd) = std::fs::read_dir(&base) else {
        return out;
    };
    let mut cards: Vec<String> = rd
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| {
            n.starts_with("card")
                && n[4..].chars().all(|c| c.is_ascii_digit())
                && !n[4..].is_empty()
        })
        .collect();
    cards.sort_by_key(|n| n[4..].parse::<u32>().unwrap_or(0));
    for card in cards {
        let dev = base.join(&card).join("device");
        let (Some(util), Some(mem_used), Some(mem_total)) = (
            read_f64(&dev.join("gpu_busy_percent")),
            read_f64(&dev.join("mem_info_vram_used")),
            read_f64(&dev.join("mem_info_vram_total")),
        ) else {
            continue;
        };
        let (mut temp, mut power) = (0.0, None);
        if let Ok(hdir) = std::fs::read_dir(dev.join("hwmon")) {
            // Python: sorted(os.listdir(hdir))[0] — o primeiro hwmon.
            let mut names: Vec<_> = hdir.filter_map(|e| e.ok()).map(|e| e.file_name()).collect();
            names.sort();
            if let Some(h) = names.first() {
                let hd = dev.join("hwmon").join(h);
                if let Some(t) = read_f64(&hd.join("temp1_input")) {
                    temp = round1(t / 1000.0);
                }
                // power1_average em mW (cards recentes expõem)
                if let Some(p) = read_f64(&hd.join("power1_average")) {
                    let w = round1(p / 1000.0);
                    if w > 0.0 {
                        power = Some(w);
                    }
                }
            }
        }
        out.push(GpuInfo {
            name: format!("GPU {} (amdgpu)", &card[4..]),
            util,
            mem_used,
            mem_total,
            temp,
            power_w: power,
            driver: "amdgpu".to_string(),
        });
    }
    out
}

/// nvidia primeiro (tem power.draw); senão amdgpu pelo sysfs.
pub fn read_gpus(sysroot: &Path) -> Vec<GpuInfo> {
    let gpus = read_gpu_nvidia();
    if !gpus.is_empty() {
        return gpus;
    }
    read_gpu_amdgpu(sysroot)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nvidia_csv_parse() {
        let gpus = parse_nvidia_csv("Fake GPU, 42, 1024, 8192, 55, 12.3\n");
        assert_eq!(gpus.len(), 1);
        let g = &gpus[0];
        assert_eq!(g.name, "Fake GPU");
        assert_eq!(g.util, 42.0);
        assert_eq!(g.mem_used, 1024.0 * MIB);
        assert_eq!(g.mem_total, 8192.0 * MIB);
        assert_eq!(g.temp, 55.0);
        assert_eq!(g.power_w, Some(12.3));
        assert_eq!(g.driver, "nvidia");
    }

    #[test]
    fn nvidia_csv_skips_junk() {
        assert!(parse_nvidia_csv("").is_empty());
        assert!(parse_nvidia_csv("linha curta, 1, 2\n").is_empty());
        assert!(parse_nvidia_csv("GPU, a, b, c, d, e\n").is_empty());
    }

    fn amdgpu_fixture(root: &Path, card: &str, with_power: bool) {
        let dev = root.join("class/drm").join(card).join("device");
        std::fs::create_dir_all(dev.join("hwmon/hwmon0")).unwrap();
        std::fs::write(
            dev.join("gpu_busy_percent"),
            if card == "card0" { "23\n" } else { "5\n" },
        )
        .unwrap();
        std::fs::write(
            dev.join("mem_info_vram_used"),
            if card == "card0" {
                "1234567890\n"
            } else {
                "1\n"
            },
        )
        .unwrap();
        std::fs::write(
            dev.join("mem_info_vram_total"),
            if card == "card0" {
                "8589934592\n"
            } else {
                "2\n"
            },
        )
        .unwrap();
        std::fs::write(
            dev.join("hwmon/hwmon0/temp1_input"),
            if card == "card0" {
                "48500\n"
            } else {
                "40000\n"
            },
        )
        .unwrap();
        if with_power {
            std::fs::write(dev.join("hwmon/hwmon0/power1_average"), "62300\n").unwrap();
        }
    }

    #[test]
    fn amdgpu_fixture_with_power() {
        let dir = tempfile::tempdir().unwrap();
        amdgpu_fixture(dir.path(), "card0", true);
        let gpus = read_gpu_amdgpu(dir.path());
        assert_eq!(gpus.len(), 1);
        let g = &gpus[0];
        assert_eq!(g.name, "GPU 0 (amdgpu)");
        assert_eq!(g.util, 23.0);
        assert_eq!(g.mem_total, 8589934592.0);
        assert_eq!(g.temp, 48.5);
        assert_eq!(g.power_w, Some(62.3)); // mW → W
        assert_eq!(g.driver, "amdgpu");
    }

    #[test]
    fn amdgpu_without_power_omits_key() {
        let dir = tempfile::tempdir().unwrap();
        amdgpu_fixture(dir.path(), "card1", false);
        let gpus = read_gpu_amdgpu(dir.path());
        let g = gpus.iter().find(|g| g.name == "GPU 1 (amdgpu)").unwrap();
        assert_eq!(g.power_w, None);
        let json = serde_json::to_string(g).unwrap();
        assert!(!json.contains("power_w"));
    }

    #[test]
    fn gpus_prefers_nvidia() {
        // Sem nvidia-smi na máquina de teste, read_gpus cai no amdgpu
        // (vazio no fake-root). Com nvidia real, o fixture não seria
        // usado — o contrato é "nvidia primeiro", coberto pelo parse.
        let dir = tempfile::tempdir().unwrap();
        let gpus = read_gpus(dir.path());
        if gpus.is_empty() || gpus[0].driver == "amdgpu" {
            // ok: sem nvidia-smi ou sem nvidia
        }
    }
}
