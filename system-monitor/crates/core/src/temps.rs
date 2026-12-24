//! Temperaturas: hwmon (k10temp/coretemp/amdgpu) e sensores NVMe.

use std::collections::BTreeMap;
use std::path::Path;

use crate::round1;

/// Chips de CPU que viram entradas 'cpu'/'ccdN'.
fn chip_temps(dir: &Path, chip: &str, out: &mut BTreeMap<String, f64>) {
    let entries = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(_) => return,
    };
    let mut names: Vec<String> = entries
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    for entry in names {
        // amdgpu também expõe freq*_input/in*_input/power*_input:
        // só temperatura começa com 'temp' e termina com '_input'.
        if !entry.starts_with("temp") || !entry.ends_with("_input") {
            continue;
        }
        let stem = &entry[..entry.len() - 6];
        let Ok(val) = std::fs::read_to_string(dir.join(&entry)) else {
            continue;
        };
        let Ok(label) = std::fs::read_to_string(dir.join(format!("{stem}_label"))) else {
            continue;
        };
        let val = val
            .trim()
            .parse::<i64>()
            .map(|v| v as f64 / 1000.0)
            .unwrap_or(0.0);
        let label = label.trim();
        let key = match chip {
            "amdgpu" => Some("igpu".to_string()),
            _ if label == "Tctl" || label == "Tdie" => Some("cpu".to_string()),
            _ if label.starts_with("Tccd") => Some(format!("ccd{}", &label[4..])),
            _ => None,
        };
        if let Some(key) = key {
            out.entry(key).or_insert(val);
        }
    }
}

/// {cpu, ccd1, ccd2, igpu} de /sys/class/hwmon (k10temp + amdgpu).
pub fn read_temps(sysroot: &Path) -> BTreeMap<String, f64> {
    let mut out = BTreeMap::new();
    let base = sysroot.join("class/hwmon");
    let Ok(rd) = std::fs::read_dir(&base) else {
        return out;
    };
    let mut names: Vec<String> = rd
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    for hw in names {
        let d = base.join(&hw);
        let Ok(chip) = std::fs::read_to_string(d.join("name")) else {
            continue;
        };
        let chip = chip.trim();
        if !matches!(chip, "k10temp" | "coretemp" | "amdgpu") {
            continue;
        }
        chip_temps(&d, chip, &mut out);
    }
    out
}

/// [(nome, °C)] dos sensores NVMe (hwmon de nome nvme*, temp em m°C).
/// Sem serial no name, ganha índice: nvme0, nvme1, ...
pub fn read_nvme_temps(sysroot: &Path) -> Vec<(String, f64)> {
    let mut out: Vec<(String, f64)> = Vec::new();
    let base = sysroot.join("class/hwmon");
    let Ok(rd) = std::fs::read_dir(&base) else {
        return out;
    };
    let mut names: Vec<String> = rd
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    for hw in names {
        let d = base.join(&hw);
        let Ok(chip) = std::fs::read_to_string(d.join("name")) else {
            continue;
        };
        if !chip.trim().starts_with("nvme") {
            continue;
        }
        let Ok(val) = std::fs::read_to_string(d.join("temp1_input")) else {
            continue;
        };
        if let Ok(v) = val.trim().parse::<i64>() {
            out.push((format!("nvme{}", out.len()), round1(v as f64 / 1000.0)));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temps_hwmon() {
        type Fixture = (
            &'static str,
            &'static str,
            Vec<(&'static str, &'static str, i64)>,
        );
        let dir = tempfile::tempdir().unwrap();
        let fixtures: [Fixture; 2] = [
            (
                "hwmon1",
                "k10temp",
                vec![
                    ("1", "Tctl", 58875),
                    ("3", "Tccd1", 56625),
                    ("4", "Tccd2", 51125),
                ],
            ),
            ("hwmon2", "amdgpu", vec![("1", "edge", 53000)]),
        ];
        for (hw, chip, temps) in fixtures {
            let d = dir.path().join("class/hwmon").join(hw);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("name"), format!("{chip}\n")).unwrap();
            for (num, label, val) in temps {
                std::fs::write(d.join(format!("temp{num}_input")), val.to_string()).unwrap();
                std::fs::write(d.join(format!("temp{num}_label")), label).unwrap();
            }
        }
        let temps = read_temps(dir.path());
        assert_eq!(temps.get("cpu"), Some(&58.875));
        assert_eq!(temps.get("ccd1"), Some(&56.625));
        assert_eq!(temps.get("ccd2"), Some(&51.125));
        assert_eq!(temps.get("igpu"), Some(&53.0));
        assert_eq!(temps.len(), 4);
    }

    #[test]
    fn nvme_temps() {
        let dir = tempfile::tempdir().unwrap();
        let nvme = dir.path().join("class/hwmon/hwmon0");
        std::fs::create_dir_all(&nvme).unwrap();
        std::fs::write(nvme.join("name"), "nvme\n").unwrap();
        std::fs::write(nvme.join("temp1_input"), "42900\n").unwrap();
        let temps = read_nvme_temps(dir.path());
        assert_eq!(temps, vec![("nvme0".to_string(), 42.9)]);
    }
}
