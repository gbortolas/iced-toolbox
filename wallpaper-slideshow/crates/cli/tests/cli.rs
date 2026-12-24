//! Testes de integração do CLI: rodam o binário real com shims de
//! gsettings/systemctl e um HOME temporário — espelho dos
//! CliIntegrationTests do Python (test_core.py).
//!
//! O binário é o mesmo que o usuário instala; os shims ficam no PATH e os
//! overrides (`WALLPAPER_SLIDESHOW_*`) apontam pros dirs do teste.

#![cfg(unix)] // shims de gsettings/systemctl são shell scripts

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, MutexGuard};

/// HOME/PASSWORD/PATH do processo — restaurados no tearDown.
struct Saved {
    home: Option<std::ffi::OsString>,
    path: Option<std::ffi::OsString>,
    cfg: Option<std::ffi::OsString>,
    timer: Option<std::ffi::OsString>,
}

impl Saved {
    fn capture() -> Self {
        Self {
            home: std::env::var_os("HOME"),
            path: std::env::var_os("PATH"),
            cfg: std::env::var_os("WALLPAPER_SLIDESHOW_CONFIG_DIR"),
            timer: std::env::var_os("WALLPAPER_SLIDESHOW_USER_TIMER"),
        }
    }
}

impl Drop for Saved {
    fn drop(&mut self) {
        restore("HOME", &self.home);
        restore("PATH", &self.path);
        restore("WALLPAPER_SLIDESHOW_CONFIG_DIR", &self.cfg);
        restore("WALLPAPER_SLIDESHOW_USER_TIMER", &self.timer);
    }
}

fn restore(key: &str, val: &Option<std::ffi::OsString>) {
    unsafe {
        match val {
            Some(v) => std::env::set_var(key, v),
            None => std::env::remove_var(key),
        }
    }
}

/// O binário do CLI — cargo injeta `CARGO_BIN_EXE_wallpaper-slideshow`
/// nos testes (o caminho absoluto do binário do pacote).
fn cli_bin() -> PathBuf {
    PathBuf::from(std::env::var("CARGO_BIN_EXE_wallpaper-slideshow").unwrap())
}

fn write_exec(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, body).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

const GS_SHIM: &str = r#"#!/bin/sh
HERE="$(dirname "$0")"
echo "$*" >> "$HERE/gsettings.log"
case "$1" in
  get) cat "$HERE/gsettings.store" 2>/dev/null ;;
  set) printf '%s' "$4" > "$HERE/gsettings.store" ;;
esac
exit 0
"#;

const SYSTEMCTL_SHIM: &str = r#"#!/bin/sh
HERE="$(dirname "$0")"
echo "$*" >> "$HERE/systemctl.log"
case "$*" in
  *is-active*) echo active ;;
  *is-enabled*) echo enabled ;;
  *NextElapseUSecRealtime*) echo 1797500000000000 ;;
esac
exit 0
"#;

const TIMER_SEED: &str = "[Unit]\n\
     Description=Dispara o wallpaper-slideshow periodicamente\n\
     \n\
     [Timer]\n\
     OnBootSec=2min\n\
     OnUnitActiveSec=30min\n\
     RandomizedDelaySec=3min\n\
     Persistent=true\n\
     \n\
     [Install]\n\
     WantedBy=timers.target\n";

/// Ambiente de teste: home + wallpapers + shims + timer seed.
struct Fixture {
    root: PathBuf,
    home: PathBuf,
    walls: PathBuf,
    cfgdir: PathBuf,
    shims: PathBuf,
    timer_file: PathBuf,
    _saved: Saved,
    /// O lock do FIXTURE_LOCK — vive até o Fixture morrer (o Drop do
    /// Fixture restaura as env vars e o guard sai junto).
    _guard: MutexGuard<'static, ()>,
}

/// Os testes setam env vars GLOBAIS (HOME, PATH, WALLPAPER_SLIDESHOW_*)
/// e o CLI lê do ambiente — em paralelo os fixtures se pisam. Serializa:
/// são 16 testes de ~10ms cada.
static FIXTURE_LOCK: Mutex<()> = Mutex::new(());

impl Fixture {
    fn new() -> Self {
        let guard = FIXTURE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let root = tempfile::tempdir().unwrap().keep();
        let home = root.join("home");
        let walls = home.join("Pictures/wallpapers");
        std::fs::create_dir_all(&walls).unwrap();
        for name in ["a.jpg", "b.jpg", "spaced name.jpg", "ação.jpg"] {
            std::fs::write(walls.join(name), "x".repeat(10)).unwrap();
        }
        let cfgdir = root.join("cfg");
        std::fs::create_dir_all(&cfgdir).unwrap();
        let shims = root.join("shims");
        write_exec(&shims.join("gsettings"), GS_SHIM);
        write_exec(&shims.join("systemctl"), SYSTEMCTL_SHIM);
        let timer_file = root.join("systemd/user/wallpaper-slideshow.timer");
        std::fs::create_dir_all(timer_file.parent().unwrap()).unwrap();
        std::fs::write(&timer_file, TIMER_SEED).unwrap();

        let saved = Saved::capture();
        unsafe {
            std::env::set_var("HOME", &home);
            std::env::set_var(
                "PATH",
                format!(
                    "{}:{}",
                    shims.display(),
                    std::env::var("PATH").unwrap_or_default()
                ),
            );
            std::env::set_var("WALLPAPER_SLIDESHOW_CONFIG_DIR", &cfgdir);
            std::env::set_var("WALLPAPER_SLIDESHOW_USER_TIMER", &timer_file);
        }

        Self {
            root,
            home,
            walls,
            cfgdir,
            shims,
            timer_file,
            _saved: saved,
            _guard: guard,
        }
    }

    fn run(&self, args: &[&str]) -> (i32, String, String) {
        let out = Command::new(cli_bin())
            .args(args)
            .output()
            .expect("roda o CLI");
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).to_string(),
            String::from_utf8_lossy(&out.stderr).to_string(),
        )
    }

    fn gsettings_store(&self) -> String {
        std::fs::read_to_string(self.shims.join("gsettings.store")).unwrap_or_default()
    }

    fn systemctl_log(&self) -> String {
        std::fs::read_to_string(self.shims.join("systemctl.log")).unwrap_or_default()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn json_of(s: &str) -> serde_json::Value {
    serde_json::from_str(s).expect("JSON válido")
}

// ---------------------------------------------------------------- testes

#[test]
fn version() {
    let f = Fixture::new();
    let (rc, out, _) = f.run(&["version"]);
    assert_eq!((rc, out.trim()), (0, ws_core::VERSION));
}

#[test]
fn list_json() {
    let f = Fixture::new();
    let (rc, out, _) = f.run(&["list", "--json"]);
    assert_eq!(rc, 0);
    let rows = json_of(&out);
    let names: Vec<&str> = rows
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["name"].as_str().unwrap())
        .collect();
    // ordem natural: a.jpg < ação.jpg < b.jpg < "spaced name.jpg"
    assert_eq!(names, ["a.jpg", "ação.jpg", "b.jpg", "spaced name.jpg"]);
}

#[test]
fn apply_shuffle_sets_uri_and_state() {
    let f = Fixture::new();
    let (rc, out, _) = f.run(&["apply", "--json"]);
    assert_eq!(rc, 0);
    let data = json_of(&out);
    let applied = data["applied"].as_str().unwrap();
    assert!(
        ["a.jpg", "b.jpg", "spaced name.jpg", "ação.jpg"]
            .contains(&Path::new(applied).file_name().unwrap().to_str().unwrap())
    );
    // URI no gsettings = applied
    let store = f.gsettings_store();
    let expected = format!("file://{}", urlencoding(applied));
    assert_eq!(store, expected);
    // state.json = applied
    let st = json_of(&std::fs::read_to_string(f.cfgdir.join("state.json")).unwrap());
    assert_eq!(st["last"].as_str().unwrap(), applied);
}

fn urlencoding(path: &str) -> String {
    // Mesmo encoder do core (percent-encoding crate): chars não-ASCII e
    // reserved viram %XX. O core usa `percent_encoding::utf8_percent_encode`
    // com NON_SLASH (só `/` fica literal), mas o caminho inteiro vai como
    // URI, então usamos o mesmo approach: encode tudo que não é unreserved.
    let mut out = String::new();
    for ch in path.chars() {
        match ch {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '-' | '_' | '.' | '~' | '/' => out.push(ch),
            _ => {
                for b in ch.to_string().as_bytes() {
                    out.push_str(&format!("%{b:02X}"));
                }
            }
        }
    }
    out
}

#[test]
fn set_specific_with_spaces() {
    let f = Fixture::new();
    let (rc, out, _) = f.run(&[
        "set",
        f.walls.join("spaced name.jpg").to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(rc, 0);
    assert!(f.gsettings_store().contains("spaced%20name.jpg"));
    assert_eq!(json_of(&out)["name"].as_str().unwrap(), "spaced name.jpg");
}

#[test]
fn set_rejects_non_image() {
    let f = Fixture::new();
    std::fs::write(f.walls.join("notas.txt"), "x").unwrap();
    let (rc, _, _) = f.run(&["set", f.walls.join("notas.txt").to_str().unwrap()]);
    assert_eq!(rc, 1);
}

#[test]
fn sequential_state_advance() {
    let f = Fixture::new();
    f.run(&["set", f.walls.join("b.jpg").to_str().unwrap()]);
    f.run(&["set-mode", "sequential"]);
    let (_, out, _) = f.run(&["apply", "--json"]);
    assert_eq!(
        json_of(&out)["applied"].as_str().unwrap(),
        f.walls.join("spaced name.jpg").to_str().unwrap()
    );
}

#[test]
fn status_json_shape() {
    let f = Fixture::new();
    f.run(&["set", f.walls.join("a.jpg").to_str().unwrap()]);
    let (rc, out, _) = f.run(&["status", "--json"]);
    assert_eq!(rc, 0);
    let st = json_of(&out);
    assert_eq!(st["version"].as_str().unwrap(), ws_core::VERSION);
    assert_eq!(st["image_count"].as_u64().unwrap(), 4);
    assert_eq!(st["current_name"].as_str().unwrap(), "a.jpg");
    assert_eq!(st["interval"]["value"].as_u64().unwrap(), 30);
    assert_eq!(st["interval"]["unit"].as_str().unwrap(), "min");
    assert!(st["timer"]["enabled"].as_bool().unwrap());
    assert!(st["timer"]["active"].as_bool().unwrap());
    assert!(st["timer"]["next_elapse"].as_str().is_some());
    assert!(st["next"].is_null()); // shuffle não prevê
}

#[test]
fn status_next_in_sequential() {
    let f = Fixture::new();
    f.run(&["set", f.walls.join("a.jpg").to_str().unwrap()]);
    f.run(&["set-mode", "sequential"]);
    let (_, out, _) = f.run(&["status", "--json"]);
    let st = json_of(&out);
    assert_eq!(
        st["next"].as_str().unwrap(),
        f.walls.join("ação.jpg").to_str().unwrap()
    );
}

#[test]
fn set_dir_and_mode() {
    let f = Fixture::new();
    let other = f.home.join("outras");
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(other.join("z.jpg"), "x").unwrap();
    let (rc, _, _) = f.run(&["set-dir", other.to_str().unwrap()]);
    assert_eq!(rc, 0);
    let (_, out, _) = f.run(&["status", "--json"]);
    assert_eq!(
        json_of(&out)["dir"].as_str().unwrap(),
        other.to_str().unwrap()
    );
    f.run(&["set-mode", "sequential"]);
    let (_, out, _) = f.run(&["status", "--json"]);
    assert_eq!(json_of(&out)["mode"].as_str().unwrap(), "sequential");
}

#[test]
fn set_interval() {
    let f = Fixture::new();
    let (rc, _, _) = f.run(&["set-interval", "15", "min"]);
    assert_eq!(rc, 0);
    let txt = std::fs::read_to_string(&f.timer_file).unwrap();
    assert!(txt.contains("OnUnitActiveSec=15min"));
    assert!(txt.contains("RandomizedDelaySec=90s"));
    let log = f.systemctl_log();
    assert!(log.contains("daemon-reload"));
    assert!(log.contains("restart wallpaper-slideshow.timer"));
}

#[test]
fn toggle_timer() {
    let f = Fixture::new();
    f.run(&["disable"]);
    f.run(&["enable"]);
    let log = f.systemctl_log();
    assert!(log.contains("disable --now wallpaper-slideshow.timer"));
    assert!(log.contains("enable --now wallpaper-slideshow.timer"));
}

#[test]
fn apply_empty_dir() {
    let f = Fixture::new();
    f.run(&["set-dir", f.home.to_str().unwrap()]);
    let (rc, out, _) = f.run(&["apply", "--json"]);
    assert_eq!(rc, 1);
    assert!(json_of(&out)["error"].is_string());
}

#[test]
fn full_migration() {
    let f = Fixture::new();
    // legado 2.x
    std::fs::write(
        f.cfgdir.join("config"),
        "WALLPAPER_DIR=\"$HOME/Pictures/wallpapers\"\nWALLPAPER_MODE=\"sequential\"\n",
    )
    .unwrap();
    std::fs::write(
        f.cfgdir.join("state"),
        format!("{}\n", f.walls.join("a.jpg").display()),
    )
    .unwrap();
    let legacy_svc = f
        .timer_file
        .parent()
        .unwrap()
        .join("wallpaper-slideshow.service");
    std::fs::write(
        &legacy_svc,
        "[Service]\nExecStart=%h/.local/bin/wallpaper-slideshow\n",
    )
    .unwrap();
    let local_bin = f.home.join(".local/bin");
    write_exec(
        &local_bin.join("wallpaper-slideshow"),
        "#!/bin/sh\nexit 0\n",
    );
    write_exec(
        &local_bin.join("wallpaper-slideshow-ui"),
        "#!/bin/sh\nexit 0\n",
    );

    // dry-run: 5 passos, nada mexe
    let (rc, out, _) = f.run(&["migrate", "--dry-run"]);
    assert_eq!(rc, 0);
    assert!(out.contains("5 passo(s) migraria"));
    assert!(legacy_svc.exists());

    // de verdade
    let (rc, out, _) = f.run(&["migrate"]);
    assert_eq!(rc, 0);
    assert!(out.contains("5 passo(s) migrado"));
    assert!(!legacy_svc.exists());
    assert!(!local_bin.join("wallpaper-slideshow").exists());
    assert!(f.cfgdir.join("legacy-bin/wallpaper-slideshow").exists());
    assert!(f.cfgdir.join("config.json").exists());
    let st = json_of(&std::fs::read_to_string(f.cfgdir.join("config.json")).unwrap());
    assert_eq!(st["mode"].as_str().unwrap(), "sequential");
    let stt = json_of(&std::fs::read_to_string(f.cfgdir.join("state.json")).unwrap());
    assert_eq!(
        stt["last"].as_str().unwrap(),
        f.walls.join("a.jpg").to_str().unwrap()
    );

    // idempotente
    let (_, out, _) = f.run(&["migrate"]);
    assert!(out.contains("nada a migrar"));
}

#[test]
fn migrate_removes_stale_service_unit() {
    let f = Fixture::new();
    let svc = f
        .timer_file
        .parent()
        .unwrap()
        .join("wallpaper-slideshow.service");
    std::fs::write(
        &svc,
        "[Service]\nExecStart=%h/workspaces/repo/bin/wallpaper-slideshow apply\n",
    )
    .unwrap();
    let (_, out, _) = f.run(&["migrate", "--dry-run"]);
    assert!(out.contains("service-unit"));
    f.run(&["migrate"]);
    assert!(!svc.exists());
}

#[test]
fn migrate_keeps_package_service_unit() {
    let f = Fixture::new();
    let svc = f
        .timer_file
        .parent()
        .unwrap()
        .join("wallpaper-slideshow.service");
    std::fs::write(
        &svc,
        "[Service]\nExecStart=/usr/bin/wallpaper-slideshow apply\n",
    )
    .unwrap();
    let (_, out, _) = f.run(&["migrate", "--dry-run"]);
    assert!(!out.contains("service-unit"));
    assert!(svc.exists());
}

#[test]
fn status_auto_migrates_legacy() {
    let f = Fixture::new();
    std::fs::write(
        f.cfgdir.join("config"),
        "WALLPAPER_DIR=\"$HOME/Pictures/wallpapers\"\n",
    )
    .unwrap();
    let (rc, out, _) = f.run(&["status", "--json"]);
    assert_eq!(rc, 0);
    assert!(f.cfgdir.join("config.json").exists());
    assert_eq!(
        json_of(&out)["dir"].as_str().unwrap(),
        f.walls.to_str().unwrap()
    );
}
