//! Quem dispara o slideshow periodicamente: os backends de timer.
//!
//! Linux: timer de usuário do systemd (`wallpaper-slideshow.timer`), com
//! override semeado do pacote em `~/.config/systemd/user`.
//! Windows: `schtasks` (tarefa agendada do usuário).
//!
//! A GUI e o CLI nunca falam com systemctl diretamente: falam com o trait,
//! e [`backend`] escolhe o da plataforma. As funções de intervalo
//! ([`read_interval`], [`write_interval`], [`interval_jitter`]) são puras
//! e cobrem o mesmo contrato dos testes Python (`IntervalTests`).

use std::path::{Path, PathBuf};

/// Unidade do timer (s|min|h), como no CLI Python.
pub const UNITS: [&str; 3] = ["s", "min", "h"];
/// Segundos por unidade.
pub const UNIT_SECONDS: [(&str, u64); 3] = [("s", 1), ("min", 60), ("h", 3600)];

/// Unidade do timer do systemd.
pub const TIMER_UNIT: &str = "wallpaper-slideshow.timer";
/// Unit do service (oneshot) que o timer dispara.
pub const SERVICE_UNIT: &str = "wallpaper-slideshow.service";

/// Template semeado do timer (idêntico ao do pacote 3.0).
pub const TIMER_TEMPLATE: &str = "[Unit]\n\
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

#[derive(Debug, thiserror::Error)]
pub enum TimerError {
    #[error("{0}")]
    Command(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// Erro de intervalo (valor/unidade inválidos).
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum IntervalError {
    #[error("intervalo mínimo: 1")]
    TooSmall,
    #[error("unidade inválida: {0}")]
    BadUnit(String),
}

/// Um jeito de ler e controlar o timer do usuário.
pub trait TimerBackend: Send + Sync {
    /// (valor, unidade) do intervalo em uso.
    fn read_interval(&self, paths: &crate::paths::Paths) -> Result<(u32, String), TimerError>;
    /// Reescreve o intervalo (com jitter) e rearma. Devolve o jitter em s.
    fn write_interval(
        &self,
        paths: &crate::paths::Paths,
        value: u32,
        unit: &str,
    ) -> Result<u64, TimerError>;
    /// Timer ativo (dispara agora)?
    fn active(&self) -> Result<bool, TimerError>;
    /// Timer habilitado (enable)?
    fn enabled(&self) -> Result<bool, TimerError>;
    /// Liga/desliga (enable/disable + start/stop).
    fn set_enabled(&self, enabled: bool) -> Result<(), TimerError>;
    /// Próxima disparada em ISO-8601 local, ou None.
    fn next_elapse(&self) -> Option<String>;
}

// ---------------------------------------------------------------- systemd

/// systemd do usuário. O binário `systemctl` é injetável pros testes
/// (shim no PATH ou caminho absoluto).
#[derive(Debug, Clone)]
pub struct SystemdBackend {
    pub systemctl: PathBuf,
}

impl SystemdBackend {
    pub fn new() -> Self {
        Self {
            systemctl: PathBuf::from("systemctl"),
        }
    }

    fn run(&self, args: &[&str]) -> std::io::Result<std::process::Output> {
        std::process::Command::new(&self.systemctl)
            .arg("--user")
            .args(args)
            .output()
    }

    /// `systemctl --user … --value` → stdout trimado (rc 0).
    fn value(&self, args: &[&str]) -> Option<String> {
        let out = self.run(args).ok()?;
        if out.status.success() {
            Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
        } else {
            None
        }
    }

    /// Garante o override do timer no dir do usuário (semeado do pacote).
    fn ensure_user_timer(&self, paths: &crate::paths::Paths) -> PathBuf {
        let file = paths.timer_file();
        if file.exists() {
            return file;
        }
        if let Some(parent) = file.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(&file, TIMER_TEMPLATE);
        let _ = self.run(&["daemon-reload"]);
        file
    }
}

impl Default for SystemdBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl TimerBackend for SystemdBackend {
    fn read_interval(&self, paths: &crate::paths::Paths) -> Result<(u32, String), TimerError> {
        let file = paths.timer_file();
        // 1º: o override do usuário; 2º: o do pacote (mesmo conteúdo, mas
        // o caminho pode divergir em produção).
        let system_file = Path::new("/lib/systemd/user").join(TIMER_UNIT);
        for f in [&file, system_file.as_path()] {
            let Ok(txt) = std::fs::read_to_string(f) else {
                continue;
            };
            if let Some((v, u)) = parse_on_unit_active_sec(&txt) {
                return Ok((v, u));
            }
        }
        Ok((30, "min".to_string()))
    }

    fn write_interval(
        &self,
        paths: &crate::paths::Paths,
        value: u32,
        unit: &str,
    ) -> Result<u64, TimerError> {
        if value < 1 {
            return Err(TimerError::Command("intervalo mínimo: 1".into()));
        }
        if !unit_matches(unit) {
            return Err(TimerError::Command(format!("unidade inválida: {unit}")));
        }
        let file = self.ensure_user_timer(paths);
        let txt = std::fs::read_to_string(&file)?;
        let jitter = interval_jitter(value, unit);
        let txt = replace_line(&txt, "OnUnitActiveSec", &format!("={value}{unit}"));
        let txt = replace_line(&txt, "RandomizedDelaySec", &format!("={jitter}s"));
        std::fs::write(&file, txt)?;
        let _ = self.run(&["daemon-reload"]);
        // daemon-reload não rearma timer ativo; restart aplica na hora.
        if self.active()? {
            let _ = self.run(&["restart", TIMER_UNIT]);
        }
        Ok(jitter)
    }

    fn active(&self) -> Result<bool, TimerError> {
        Ok(self
            .value(&["is-active", TIMER_UNIT])
            .map(|v| v == "active")
            .unwrap_or(false))
    }

    fn enabled(&self) -> Result<bool, TimerError> {
        Ok(self
            .value(&["is-enabled", TIMER_UNIT])
            .map(|v| v == "enabled" || v == "enabled-runtime")
            .unwrap_or(false))
    }

    fn set_enabled(&self, enabled: bool) -> Result<(), TimerError> {
        let out = self.run(if enabled {
            &["enable", "--now", TIMER_UNIT]
        } else {
            &["disable", "--now", TIMER_UNIT]
        })?;
        if out.status.success() {
            Ok(())
        } else {
            Err(TimerError::Command(format!(
                "systemctl {}: exit {}",
                if enabled { "enable" } else { "disable" },
                out.status.code().unwrap_or(-1)
            )))
        }
    }

    fn next_elapse(&self) -> Option<String> {
        // systemd 249 deixa NextElapseUSecRealtime vazio logo após o start;
        // o fallback usa o Monotonic (mesmo relógio do time.monotonic).
        if let Some(raw) = self.value(&[
            "show",
            TIMER_UNIT,
            "-p",
            "NextElapseUSecRealtime",
            "--value",
        ]) && !raw.is_empty()
            && raw != "n/a"
            && raw != "0"
            && let Ok(us) = raw.parse::<i64>()
            && us > 0
        {
            return Some(iso_from_us(us));
        }
        let raw = self.value(&[
            "show",
            TIMER_UNIT,
            "-p",
            "NextElapseUSecMonotonic",
            "--value",
        ])?;
        let secs = parse_sec_dur(&raw)?;
        let delta = secs - monotonic_secs();
        if delta > 0.0 && delta < 7.0 * 86400.0 {
            Some(iso_from_f64_secs(
                std::time::SystemTime::now() + std::time::Duration::from_secs_f64(delta),
            ))
        } else {
            None
        }
    }
}

/// Casa `min`/`s`/`h` (unidades aceitas no CLI).
fn unit_matches(unit: &str) -> bool {
    matches!(unit, "s" | "min" | "h")
}

/// `(valor, unidade)` da linha `OnUnitActiveSec=…` (regex do Python).
fn parse_on_unit_active_sec(txt: &str) -> Option<(u32, String)> {
    for line in txt.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("OnUnitActiveSec=") {
            let rest = rest.trim();
            let mut digits = String::new();
            for c in rest.chars() {
                if c.is_ascii_digit() {
                    digits.push(c);
                } else {
                    break;
                }
            }
            if digits.is_empty() {
                return None;
            }
            let unit = rest[digits.len()..].trim();
            let unit = if unit.is_empty() { "min" } else { unit };
            return Some((digits.parse().ok()?, unit.to_string()));
        }
    }
    None
}

/// Substitui a linha `KEY=…` por `KEY=value` (regex `re.subn` do Python);
/// se não existir, insere logo após a seção `[Timer]`.
fn replace_line(txt: &str, key: &str, value: &str) -> String {
    let mut out = String::with_capacity(txt.len());
    let mut replaced = false;
    for line in txt.lines() {
        if line.trim_start().starts_with(&format!("{key}=")) {
            out.push_str(&format!("{key}{value}\n"));
            replaced = true;
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    if !replaced {
        out = out.replace("[Timer]", &format!("[Timer]\n{key}{value}"));
    }
    out
}

/// 10% do intervalo, no mínimo 1s — trocas curtas ficam menos previsíveis.
pub fn interval_jitter(value: u32, unit: &str) -> u64 {
    let secs = UNIT_SECONDS
        .iter()
        .find(|(u, _)| *u == unit)
        .map(|(_, s)| *s)
        .unwrap_or(60);
    ((value as u64 * secs) / 10).max(1)
}

/// Durações do systemd (`'5h 28min 1.480672s'` → segundos).
fn parse_sec_dur(text: &str) -> Option<f64> {
    const DUR_UNITS: [(&str, f64); 5] = [
        ("h", 3600.0),
        ("min", 60.0),
        ("s", 1.0),
        ("ms", 1e-3),
        ("us", 1e-6),
    ];
    let mut total = 0.0f64;
    let mut found = false;
    // Varre "Nº unidade" (números podem ter ponto).
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() || bytes[i] == b'.' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
                i += 1;
            }
            let num: f64 = text[start..i].parse().unwrap_or(0.0);
            // Pula espaços e lê a unidade.
            let mut j = i;
            while j < bytes.len() && bytes[j] == b' ' {
                j += 1;
            }
            let word_start = j;
            while j < bytes.len() && bytes[j].is_ascii_alphabetic() {
                j += 1;
            }
            let word = &text[word_start..j];
            if let Some((_, mult)) = DUR_UNITS.iter().find(|(u, _)| *u == word) {
                total += num * *mult;
                found = true;
            }
            i = j;
        } else {
            i += 1;
        }
    }
    if found { Some(total) } else { None }
}

/// Relógio monotônico em segundos (o `time.monotonic()` do Python).
fn monotonic_secs() -> f64 {
    std::time::Instant::now().elapsed().as_secs_f64()
}

/// µs epoch → ISO-8601 local com segundos (`datetime.fromtimestamp` do Python).
fn iso_from_us(us: i64) -> String {
    iso_from_secs(us / 1_000_000)
}

/// Instant → ISO-8601 local com segundos.
fn iso_from_f64_secs(when: std::time::SystemTime) -> String {
    let secs = when
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    iso_from_secs(secs)
}

/// Timestamp Unix (s) → `"2026-12-23T20:00:00"` local (sem ms, como o Python).
fn iso_from_secs(secs: i64) -> String {
    match chrono::DateTime::from_timestamp(secs, 0) {
        Some(dt) => dt
            .with_timezone(&chrono::Local)
            .format("%Y-%m-%dT%H:%M:%S")
            .to_string(),
        None => format!("{secs}"),
    }
}

// ---------------------------------------------------------------- windows

/// Windows: tarefa agendada do usuário via `schtasks`.
#[cfg(windows)]
#[derive(Debug, Clone)]
pub struct SchtasksBackend {
    pub schtasks: PathBuf,
}

#[cfg(windows)]
impl SchtasksBackend {
    pub fn new() -> Self {
        Self {
            schtasks: PathBuf::from("schtasks"),
        }
    }

    fn run(&self, args: &[&str]) -> std::io::Result<std::process::Output> {
        std::process::Command::new(&self.schtasks)
            .arg("/tn")
            .arg(TIMER_UNIT)
            .args(args)
            .output()
    }
}

#[cfg(windows)]
impl Default for SchtasksBackend {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(windows)]
impl TimerBackend for SchtasksBackend {
    fn read_interval(&self, paths: &crate::paths::Paths) -> Result<(u32, String), TimerError> {
        // O intervalo fica no timer do usuário (arquivo), não na tarefa.
        let file = paths.timer_file();
        let Ok(txt) = std::fs::read_to_string(file) else {
            return Ok((30, "min".to_string()));
        };
        Ok(parse_on_unit_active_sec(&txt).unwrap_or((30, "min".to_string())))
    }

    fn write_interval(
        &self,
        paths: &crate::paths::Paths,
        value: u32,
        unit: &str,
    ) -> Result<u64, TimerError> {
        if value < 1 {
            return Err(TimerError::Command("intervalo mínimo: 1".into()));
        }
        if !unit_matches(unit) {
            return Err(TimerError::Command(format!("unidade inválida: {unit}")));
        }
        let file = paths.timer_file();
        if let Some(parent) = file.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let txt = std::fs::read_to_string(&file).unwrap_or_else(|_| TIMER_TEMPLATE.to_string());
        let jitter = interval_jitter(value, unit);
        let txt = replace_line(&txt, "OnUnitActiveSec", &format!("={value}{unit}"));
        let txt = replace_line(&txt, "RandomizedDelaySec", &format!("={jitter}s"));
        std::fs::write(&file, txt)?;
        // Reescreve a tarefa com o novo intervalo (schtasks /create /sc minute).
        let mins = value as u64 * unit_multiplier(unit);
        let _ = self.run(&[
            "/create",
            "/f",
            "/sc",
            "minute",
            "/mo",
            &mins.to_string(),
            "/tr",
            "wallpaper-slideshow.exe apply",
        ])?;
        Ok(jitter)
    }

    fn active(&self) -> Result<bool, TimerError> {
        // schtasks não tem "active"; a tarefa existe e está habilitada.
        Ok(self.enabled()?)
    }

    fn enabled(&self) -> Result<bool, TimerError> {
        let out = self.run(&["/query"])?;
        Ok(out.status.success())
    }

    fn set_enabled(&self, enabled: bool) -> Result<(), TimerError> {
        let out = self.run(if enabled { &["/enable"] } else { &["/disable"] })?;
        if out.status.success() {
            Ok(())
        } else {
            Err(TimerError::Command(format!(
                "schtasks {}: exit {}",
                if enabled { "enable" } else { "disable" },
                out.status.code().unwrap_or(-1)
            )))
        }
    }

    fn next_elapse(&self) -> Option<String> {
        // "Next Run Time" do /query (formato local, pt/en).
        let out = self.run(&["/query", "/fo", "list"]).ok()?;
        let txt = String::from_utf8_lossy(&out.stdout).to_string();
        let line = txt.lines().find(|l| {
            let l = l.trim().to_lowercase();
            l.starts_with("next run time") || l.starts_with("próxima execução")
        })?;
        let value = line.split(':').nth(1)?.trim().to_string();
        Some(value)
    }
}

#[cfg(windows)]
fn unit_multiplier(unit: &str) -> u64 {
    UNIT_SECONDS
        .iter()
        .find(|(u, _)| *u == unit)
        .map(|(_, s)| s / 60)
        .unwrap_or(1)
        .max(1)
}

// ---------------------------------------------------------------- escolha

/// O backend de timer desta plataforma.
pub fn backend() -> Box<dyn TimerBackend> {
    #[cfg(windows)]
    {
        Box::new(SchtasksBackend::new())
    }
    #[cfg(not(windows))]
    {
        Box::new(SystemdBackend::new())
    }
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Mutex;

    static SHIM_LOCK: Mutex<()> = Mutex::new(());

    /// Shim de systemctl igual ao dos testes Python: registra cada chamada
    /// no `log` e responde como um sistema real (active/enabled/realtime).
    fn shim(dir: &Path) -> (SystemdBackend, std::sync::MutexGuard<'static, ()>) {
        let guard = SHIM_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let script = dir.join("systemctl");
        std::fs::write(
            &script,
            r#"#!/bin/sh
HERE="$(dirname "$0")"
echo "$*" >> "$HERE/systemctl.log"
case "$*" in
  *is-active*) echo active ;;
  *is-enabled*) echo enabled ;;
  *NextElapseUSecRealtime*) echo 1797500000000000 ;;
esac
exit 0
"#,
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        (SystemdBackend { systemctl: script }, guard)
    }

    /// Paths com timer + config em um tempdir.
    fn paths(dir: &Path) -> crate::paths::Paths {
        crate::paths::Paths {
            config_dir: dir.join("cfg"),
            user_timer: Some(dir.join("systemd/user/wallpaper-slideshow.timer")),
        }
    }

    fn seed_timer(dir: &Path) -> PathBuf {
        let p = dir.join("systemd/user/wallpaper-slideshow.timer");
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, TIMER_TEMPLATE).unwrap();
        p
    }

    #[test]
    fn read_interval_default() {
        let td = tempfile::tempdir().unwrap();
        seed_timer(td.path());
        let (b, _g) = shim(td.path());
        assert_eq!(
            b.read_interval(&paths(td.path())).unwrap(),
            (30, "min".to_string())
        );
    }

    #[test]
    fn write_interval_updates_value_and_jitter() {
        let td = tempfile::tempdir().unwrap();
        let file = seed_timer(td.path());
        let (b, _g) = shim(td.path());
        let p = paths(td.path());

        let jitter = b.write_interval(&p, 45, "s").unwrap();

        let txt = std::fs::read_to_string(&file).unwrap();
        assert!(txt.contains("OnUnitActiveSec=45s"));
        assert!(txt.contains("RandomizedDelaySec=4s"));
        assert_eq!(jitter, 4);
        assert_eq!(b.read_interval(&p).unwrap(), (45, "s".to_string()));
    }

    #[test]
    fn write_interval_hours() {
        let td = tempfile::tempdir().unwrap();
        let file = seed_timer(td.path());
        let (b, _g) = shim(td.path());

        let jitter = b.write_interval(&paths(td.path()), 2, "h").unwrap();

        assert_eq!(jitter, 720);
        assert!(
            std::fs::read_to_string(&file)
                .unwrap()
                .contains("OnUnitActiveSec=2h")
        );
    }

    #[test]
    fn write_interval_rejects_bad_unit() {
        let td = tempfile::tempdir().unwrap();
        seed_timer(td.path());
        let (b, _g) = shim(td.path());

        let err = b.write_interval(&paths(td.path()), 5, "dia").unwrap_err();
        assert!(err.to_string().contains("unidade inválida"));
    }

    #[test]
    fn active_timer_gets_restarted() {
        let td = tempfile::tempdir().unwrap();
        seed_timer(td.path());
        let (b, _g) = shim(td.path());

        b.write_interval(&paths(td.path()), 15, "min").unwrap();

        let log = std::fs::read_to_string(td.path().join("systemctl.log")).unwrap();
        assert!(log.contains("daemon-reload"));
        assert!(log.contains("restart wallpaper-slideshow.timer"));
    }

    #[test]
    fn jitter_floor() {
        assert_eq!(interval_jitter(1, "s"), 1);
        assert_eq!(interval_jitter(30, "min"), 180);
    }

    #[test]
    fn enabled_and_active_from_shim() {
        let td = tempfile::tempdir().unwrap();
        seed_timer(td.path());
        let (b, _g) = shim(td.path());
        assert!(b.enabled().unwrap());
        assert!(b.active().unwrap());
    }

    #[test]
    fn set_enabled_runs_enable() {
        let td = tempfile::tempdir().unwrap();
        seed_timer(td.path());
        let (b, _g) = shim(td.path());
        b.set_enabled(true).unwrap();
        let log = std::fs::read_to_string(td.path().join("systemctl.log")).unwrap();
        assert!(log.contains("--user enable --now wallpaper-slideshow.timer"));
    }

    #[test]
    fn next_elapse_from_realtime() {
        let td = tempfile::tempdir().unwrap();
        seed_timer(td.path());
        let (b, _g) = shim(td.path());
        let next = b.next_elapse().unwrap();
        // 1797500000000000 µs ≈ 2026-12-16… (o formato é o que importa).
        assert_eq!(next.len(), 19);
        assert!(next.contains('T'));
    }

    #[test]
    fn parse_sec_dur_handles_systemd_format() {
        assert_eq!(parse_sec_dur("5h 28min 1.480672s").unwrap(), 19681.480672);
        assert_eq!(parse_sec_dur("1.5s").unwrap(), 1.5);
        assert!(parse_sec_dur("n/a").is_none());
    }
}
