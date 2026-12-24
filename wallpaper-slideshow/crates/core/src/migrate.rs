//! Migração 2.x → 3.0: formatos legados e os restos do antigo setup.
//!
//! Passos (idempotente, como o Python):
//! - `config` / `state`: formatos legados → config.json/state.json
//!   (auto-migram na primeira leitura; aqui só reportamos).
//! - `service-unit`: o service do usuário cujo ExecStart não é a do pacote
//!   é override legado → remove (a do /lib assume).
//! - `legacy-bin:<name>`: `~/.local/bin/<name>` → backup em
//!   `config/legacy-bin/` (o /usr/bin assume).

use std::path::PathBuf;

use serde_json::{Value, json};

use crate::config;
use crate::paths::Paths;
use crate::timer::SERVICE_UNIT;

/// ExecStart do service do pacote (3.0+).
pub const SERVICE_EXEC: &str = "/usr/bin/wallpaper-slideshow apply";
/// Bins legados (2.x e os 3.0 antes do /usr/bin).
pub const LEGACY_BINS: [&str; 2] = ["wallpaper-slideshow", "wallpaper-slideshow-ui"];

/// Um passo de migração pendente.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub key: String,
    pub detail: String,
}

/// Passos pendentes (lista de dicts, como `plan_migration` do Python).
pub fn plan_migration(paths: &Paths) -> Vec<Step> {
    let mut steps = Vec::new();

    if paths.legacy_config_file().exists() && !paths.config_file().exists() {
        steps.push(Step {
            key: "config".into(),
            detail: format!("{} → config.json", paths.legacy_config_file().display()),
        });
    }
    if paths.legacy_state_file().exists() && !paths.state_file().exists() {
        steps.push(Step {
            key: "state".into(),
            detail: format!("{} → state.json", paths.legacy_state_file().display()),
        });
    }

    let svc = paths.user_unit_dir().join(SERVICE_UNIT);
    if svc.exists()
        && let Ok(txt) = std::fs::read_to_string(&svc)
        && !txt.contains(SERVICE_EXEC)
    {
        steps.push(Step {
            key: "service-unit".into(),
            detail: format!(
                "{} é override legado → remove (a do pacote assume)",
                svc.display()
            ),
        });
    }

    for name in LEGACY_BINS {
        let p = paths.legacy_bin_dir().join(name);
        if p.exists() {
            steps.push(Step {
                key: format!("legacy-bin:{name}"),
                detail: format!(
                    "~/.local/bin/{name} → backup em config/legacy-bin/ (o /usr/bin assume)"
                ),
            });
        }
    }

    steps
}

/// Resultado de um passo executado (ou simulado).
#[derive(Debug, Clone)]
pub struct Done {
    pub step: Step,
    pub status: String,
}

/// Executa (ou simula) os passos. Idempotente.
pub fn run_migration(paths: &Paths, steps: &[Step], dry_run: bool) -> Vec<Done> {
    let mut done = Vec::new();
    for step in steps {
        if dry_run {
            done.push(Done {
                step: step.clone(),
                status: "simulado".into(),
            });
            continue;
        }
        let status = match step.key.as_str() {
            "config" => {
                let _ = config::load_config(paths); // auto-migra e grava
                "ok"
            }
            "state" => {
                let _ = crate::state::load_state(paths);
                "ok"
            }
            "service-unit" => {
                let svc = paths.user_unit_dir().join(SERVICE_UNIT);
                let _ = std::fs::remove_file(&svc);
                "ok"
            }
            key if key.starts_with("legacy-bin:") => {
                let name = &key["legacy-bin:".len()..];
                let src = paths.legacy_bin_dir().join(name);
                let backup_dir = paths.config_dir.join("legacy-bin");
                let _ = std::fs::create_dir_all(&backup_dir);
                let _ = std::fs::rename(&src, backup_dir.join(name));
                "ok"
            }
            _ => "ok",
        };
        done.push(Done {
            step: step.clone(),
            status: status.to_string(),
        });
    }
    done
}

/// Chamado no começo de apply/status/list: só age se houver legado.
pub fn ensure_migrated(paths: &Paths) {
    if !plan_migration(paths).is_empty() {
        run_migration(paths, &plan_migration(paths), false);
    }
}

/// Shape do `migrate` em JSON (para o `--json` do CLI).
pub fn migration_json(done: &[Done]) -> Value {
    json!({
        "steps": done.iter().map(|d| json!({
            "key": d.step.key,
            "detail": d.step.detail,
            "status": d.status,
        })).collect::<Vec<_>>(),
    })
}

/// O dir dos units do usuário como `Path` (helper do CLI).
pub fn user_unit_dir(paths: &Paths) -> PathBuf {
    paths.user_unit_dir()
}

/// `~/.local/bin` (helper do CLI).
pub fn legacy_bin_dir(paths: &Paths) -> PathBuf {
    paths.legacy_bin_dir()
}
