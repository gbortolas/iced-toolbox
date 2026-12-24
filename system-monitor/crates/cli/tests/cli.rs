//! Testes de integração do CLI: rodam o binário real (`system-monitor`)
//! contra a máquina de verdade — o contrato schema 1, as saídas humanas
//! e os exit codes do brain Python.

#![cfg(unix)] // /proc, kill e o sleep de fixture

use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_system-monitor");

fn run(args: &[&str]) -> (String, String, i32) {
    let out = Command::new(BIN).args(args).output().expect("spawn");
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
        out.status.code().unwrap_or(-1),
    )
}

fn json_of(args: &[&str]) -> serde_json::Value {
    let (out, err, code) = run(args);
    assert_eq!(code, 0, "exit {code}: {err}");
    serde_json::from_str(&out).unwrap_or_else(|e| panic!("json: {e}: {out}"))
}

#[test]
fn version_prints() {
    let (out, _, code) = run(&["version"]);
    assert_eq!(code, 0);
    assert_eq!(out.trim(), env!("CARGO_PKG_VERSION"));
}

#[test]
fn sample_json_schema1() {
    let v = json_of(&["sample", "--json", "--interval", "0.05"]);
    assert_eq!(v["schema"], 1);
    assert!(v["ts"].as_f64().unwrap() > 0.0);
    assert!(v["cpu"]["total"].as_f64().unwrap() >= 0.0);
    assert!(!v["cpu"]["cores"].as_array().unwrap().is_empty());
    assert!(v["mem"]["total"].as_f64().unwrap() > 0.0);
    assert!(v["uptime"].as_f64().unwrap() > 0.0);
    assert_eq!(v["load"].as_array().unwrap().len(), 3);
    assert!(
        v["disks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["mount"] == "/")
    );
    assert!(v["nvme"].is_array());
    assert!(v["temps"].is_object());
}

#[test]
fn sample_human_line() {
    let (out, _, code) = run(&["sample", "--interval", "0.05"]);
    assert_eq!(code, 0);
    assert!(out.starts_with("CPU "), "{out}");
    assert!(out.contains("cores)"), "{out}");
    assert!(out.contains("load "), "{out}");
    assert!(out.contains("MEM "), "{out}");
    assert!(out.contains("GiB"), "{out}");
}

#[test]
fn watch_count_streams_jsonl() {
    let (out, _, code) = run(&["watch", "--json", "--count", "2", "--interval", "0.05"]);
    assert_eq!(code, 0);
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.len(), 2, "{out}");
    for l in lines {
        let v: serde_json::Value = serde_json::from_str(l).expect("jsonl");
        assert_eq!(v["schema"], 1);
    }
}

#[test]
fn processes_own_pid() {
    let v = json_of(&["processes", "--json", "--interval", "0.1"]);
    let rows = v.as_array().expect("lista");
    assert!(rows.iter().any(|r| r["pid"] == std::process::id()));
    let row = rows
        .iter()
        .find(|r| r["pid"] == std::process::id())
        .unwrap();
    assert!(!row["name"].as_str().unwrap().is_empty());
    assert!(row["rss"].as_u64().unwrap() > 0);
}

#[test]
fn processes_sort_pid_asc() {
    let v = json_of(&[
        "processes",
        "--json",
        "--interval",
        "0.1",
        "--sort",
        "pid",
        "--order",
        "asc",
    ]);
    let pids: Vec<u64> = v
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["pid"].as_u64().unwrap())
        .collect();
    let mut sorted = pids.clone();
    sorted.sort_unstable();
    assert_eq!(pids, sorted);
}

#[test]
fn processes_top_limits_human() {
    let (out, _, code) = run(&["processes", "--interval", "0.1", "--top", "3"]);
    assert_eq!(code, 0);
    assert!(out.starts_with("    PID"), "{out}");
    assert_eq!(out.lines().count(), 4); // header + 3
}

#[test]
fn details_own_pid() {
    let v = json_of(&["details", "--json", &std::process::id().to_string()]);
    assert_eq!(v["pid"], std::process::id());
    assert!(!v["name"].as_str().unwrap().is_empty());
    assert!(v["rss"].as_u64().unwrap() > 0);
}

#[test]
fn details_gone_json() {
    let (out, _, code) = run(&["details", "--json", "99999999"]);
    assert_eq!(code, 1);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["error"], "no such process");
    assert_eq!(v["pid"], 99999999);
}

#[test]
fn details_human() {
    let (out, _, code) = run(&["details", &std::process::id().to_string()]);
    assert_eq!(code, 0);
    assert!(out.contains("(pid "), "{out}");
    assert!(out.contains("exe:  "), "{out}");
    assert!(out.contains("cmd:  "), "{out}");
    assert!(out.contains("rss: "), "{out}");
}

#[test]
fn kill_child_term() {
    let mut child = Command::new("sleep").arg("30").spawn().unwrap();
    let pid = child.id().to_string();
    let v = json_of(&["kill", "--json", &pid]);
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["signal"], 15);
    let _ = child.wait();
}

#[test]
fn kill_human_message() {
    let mut child = Command::new("sleep").arg("30").spawn().unwrap();
    let pid = child.id();
    let (out, _, code) = run(&["kill", &pid.to_string()]);
    assert_eq!(code, 0);
    assert_eq!(out.trim(), format!("sigTERM enviado a {pid}"));
    let _ = child.wait();
}

#[test]
fn kill_pid1_permission() {
    // Non-root: EPERM; root: o pid 1 aguenta SIGTERM.
    let (out, _, code) = run(&["kill", "--json", "1"]);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    if v["ok"] == true {
        assert_eq!(code, 0);
    } else {
        assert_eq!(code, 1);
        assert_eq!(v["error"], "permission");
    }
}

#[test]
fn signal_unknown_falls_back_to_term() {
    // Python: SIGNALS.get(args.signal, SIGTERM).
    let mut child = Command::new("sleep").arg("30").spawn().unwrap();
    let pid = child.id().to_string();
    let v = json_of(&["kill", "--json", &pid, "--signal", "BOGUS"]);
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["signal"], 15);
    let _ = child.wait();
}

#[test]
fn gpu_json_is_list() {
    let v = json_of(&["gpu", "--json"]);
    assert!(v.is_array(), "{v}");
}

#[test]
fn gpu_human_or_sem_gpu() {
    let (out, _, code) = run(&["gpu"]);
    assert_eq!(code, 0);
    assert!(
        out.contains("sem GPU suportada") || out.contains('%'),
        "{out}"
    );
}
