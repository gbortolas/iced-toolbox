//! Rede: /proc/net/dev e as taxas em bytes/s entre duas leituras.

use std::collections::BTreeMap;
use std::path::Path;

use crate::round1;

/// {iface: (rx_bytes, tx_bytes)} de /proc/net/dev.
pub type NetDev = BTreeMap<String, (u64, u64)>;

/// Taxa de uma interface em bytes/s.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct NetRate {
    pub iface: String,
    pub rx: f64,
    pub tx: f64,
}

/// Interfaces virtuais que inflam a rede agregada (lo, bridges de container,
/// VMs). `--all-ifaces` traz todas de volta.
const NET_NOISE_PREFIXES: [&str; 7] = ["veth", "br-", "docker", "virbr", "lxc", "vmbr", "tap"];

fn noise_iface(name: &str) -> bool {
    name == "lo" || NET_NOISE_PREFIXES.iter().any(|p| name.starts_with(p))
}

/// {iface: (rx_bytes, tx_bytes)} de /proc/net/dev.
pub fn read_netdev(root: &Path) -> std::io::Result<NetDev> {
    let txt = std::fs::read_to_string(root.join("net/dev"))?;
    let mut out = NetDev::new();
    for (i, line) in txt.lines().enumerate() {
        if i < 2 {
            continue; // dois cabeçalhos
        }
        let Some((name, rest)) = line.split_once(':') else {
            continue;
        };
        let f: Vec<&str> = rest.split_whitespace().collect();
        if f.len() < 9 {
            continue;
        }
        let rx = f[0].parse().unwrap_or(0);
        let tx = f[8].parse().unwrap_or(0);
        out.insert(name.trim().to_string(), (rx, tx));
    }
    Ok(out)
}

/// {iface: {rx, tx}} em bytes/s entre duas leituras de read_netdev.
/// Sem all_ifaces, sai o ruído virtual (lo/veth/docker/...).
pub fn net_delta(prev: &NetDev, cur: &NetDev, interval: f64, all_ifaces: bool) -> Vec<NetRate> {
    let mut out: Vec<NetRate> = Vec::new();
    for (iface, &(rx, tx)) in cur {
        if !all_ifaces && noise_iface(iface) {
            continue;
        }
        if let Some(&(prx, ptx)) = prev.get(iface) {
            out.push(NetRate {
                iface: iface.clone(),
                rx: round1((rx - prx) as f64 / interval),
                tx: round1((tx - ptx) as f64 / interval),
            });
        }
    }
    out.sort_by(|a, b| a.iface.cmp(&b.iface));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEV: &str = "Inter-|   Receive\n\
                        face |bytes packets\n\
                          eth0: 1000 10 0 0 0 0 0 0 5000 8 0 0 0 0 0 0\n\
                          lo:   200 2 0 0 0 0 0 0 300 2 0 0 0 0 0 0\n";

    #[test]
    fn net_delta_rates() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("net")).unwrap();
        std::fs::write(dir.path().join("net/dev"), DEV).unwrap();
        let prev = read_netdev(dir.path()).unwrap();
        std::fs::write(
            dir.path().join("net/dev"),
            DEV.replace("eth0: 1000", "eth0: 6000")
                .replace("5000 8", "15000 8"),
        )
        .unwrap();
        let cur = read_netdev(dir.path()).unwrap();
        let rates: BTreeMap<String, NetRate> = net_delta(&prev, &cur, 2.0, true)
            .into_iter()
            .map(|d| (d.iface.clone(), d))
            .collect();
        assert_eq!(rates["eth0"].rx, 2500.0);
        assert_eq!(rates["eth0"].tx, 5000.0);
    }

    #[test]
    fn net_delta_noise_filter() {
        let prev: NetDev = ["eth0", "lo", "docker0", "veth123", "virbr0", "wlp9s0"]
            .into_iter()
            .map(|i| (i.to_string(), (0, 0)))
            .collect();
        let cur: NetDev = [
            ("eth0", (5000, 2000)),
            ("lo", (9000, 9000)),
            ("docker0", (7000, 7000)),
            ("veth123", (3000, 3000)),
            ("virbr0", (1000, 1000)),
            ("wlp9s0", (4000, 1000)),
        ]
        .into_iter()
        .map(|(i, v)| (i.to_string(), v))
        .collect();
        let rates = net_delta(&prev, &cur, 1.0, false);
        let mut filtered: Vec<&str> = rates.iter().map(|d| d.iface.as_str()).collect();
        filtered.sort_unstable();
        assert_eq!(filtered, ["eth0", "wlp9s0"]);
        let everything = net_delta(&prev, &cur, 1.0, true);
        assert_eq!(everything.len(), prev.len());
    }
}
