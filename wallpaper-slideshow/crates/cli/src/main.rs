//! wallpaper-slideshow — o binário único: cérebro (core) + cara (gui).
//!
//! Subcomandos (surface completa, idêntica ao CLI 3.0 do brain Python):
//! `apply`, `set`, `status`, `list`, `set-dir`, `set-mode`, `set-interval`,
//! `enable`, `disable`, `migrate`, `version` e `gui`.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use serde_json::{Value, json};
use ws_core::{
    config::{self, Mode},
    images::{IMG_EXTS, list_images},
    migrate,
    paths::Paths,
    pick::{pick_sequential, pick_shuffle},
    state::{self, load_state},
    status, timer,
    wallpaper::WallpaperBackend,
};

#[derive(Parser)]
#[command(
    name = "wallpaper-slideshow",
    version = ws_core::VERSION,
    about = "Slideshow de wallpapers para GNOME/Pop!_OS e Windows, sem extensão do shell"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Escolhe e aplica agora
    Apply {
        #[arg(long)]
        json: bool,
    },
    /// Aplica uma imagem específica
    Set {
        path: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Estado completo
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Imagens da pasta
    List {
        #[arg(long)]
        json: bool,
    },
    /// Troca a pasta de wallpapers
    SetDir { path: PathBuf },
    /// Troca o modo
    SetMode { mode: String },
    /// Reescreve o timer do usuário
    SetInterval { value: u32, unit: String },
    /// Liga o timer
    Enable,
    /// Desliga o timer
    Disable,
    /// Migração 2.x → 3.0
    Migrate {
        #[arg(long)]
        dry_run: bool,
    },
    /// Imprime a versão
    Version,
    /// Abre a interface gráfica
    Gui,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let code = match cli.cmd {
        Cmd::Apply { json } => cmd_apply(json),
        Cmd::Set { path, json } => cmd_set(&path, json),
        Cmd::Status { json } => cmd_status(json),
        Cmd::List { json } => cmd_list(json),
        Cmd::SetDir { path } => cmd_set_dir(&path),
        Cmd::SetMode { mode } => cmd_set_mode(&mode),
        Cmd::SetInterval { value, unit } => cmd_set_interval(value, &unit),
        Cmd::Enable => cmd_toggle(true),
        Cmd::Disable => cmd_toggle(false),
        Cmd::Migrate { dry_run } => cmd_migrate(dry_run),
        Cmd::Version => {
            println!("{}", ws_core::VERSION);
            0
        }
        Cmd::Gui => match ws_gui::run() {
            Ok(()) => 0,
            Err(err) => {
                eprintln!("gui: {err}");
                1
            }
        },
    };
    ExitCode::from(code)
}

// ---------------------------------------------------------------- comandos

fn paths() -> Paths {
    Paths::from_env()
}

/// Saída (stdout ou stderr) — o Python imprime `--json` no stdout e o
/// resto também; erros vão pro stderr.
fn emit(msg: &str) {
    let _ = std::io::stdout().write_all(msg.as_bytes());
}

fn err(msg: &str) {
    let _ = std::io::stderr().write_all(msg.as_bytes());
}

fn print_json(v: &Value) {
    emit(&format!("{}\n", serde_json::to_string(v).unwrap()));
}

fn wallpaper_backend() -> Box<dyn WallpaperBackend> {
    ws_core::wallpaper::backend()
}

fn cmd_apply(json: bool) -> u8 {
    let p = paths();
    migrate::ensure_migrated(&p);
    let cfg = config::load_config(&p);
    let imgs = list_images(&cfg.dir);
    if imgs.is_empty() {
        let msg = format!("nenhuma imagem em {}", cfg.dir.display());
        if json {
            print_json(&json!({"error": msg}));
        } else {
            err(&format!("{msg}\n"));
        }
        return 1;
    }
    let pick = if cfg.mode == Mode::Sequential {
        pick_sequential(&imgs, load_state(&p).last.as_deref())
    } else {
        pick_shuffle(
            &imgs,
            status::current_wallpaper().as_deref(),
            &mut rand::rng(),
        )
    };
    let Some(pick) = pick else { return 0 };
    if let Err(e) = wallpaper_backend().set(&pick) {
        err(&format!("erro ao aplicar wallpaper: {e}\n"));
        return 1;
    }
    if let Err(e) = state::save_state(&p, &pick) {
        err(&format!("aviso: state.json: {e}\n"));
    }
    if json {
        print_json(&json!({
            "applied": pick.display().to_string(),
            "name": pick.file_name().map(|n| n.to_string_lossy().to_string()),
            "mode": cfg.mode.as_str(),
            "image_count": imgs.len(),
        }));
    } else {
        emit(&format!(
            "wallpaper trocado para: {} (modo {})\n",
            pick.display(),
            cfg.mode.as_str()
        ));
    }
    0
}

fn cmd_set(path: &Path, json: bool) -> u8 {
    let path = config::expand_path(&path.to_string_lossy());
    if !path.is_file() {
        err(&format!("não é arquivo: {}\n", path.display()));
        return 1;
    }
    let ext = path
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy().to_lowercase()))
        .unwrap_or_default();
    if !IMG_EXTS.contains(&ext.as_str()) {
        err(&format!(
            "extensão não é imagem ({}): {}\n",
            ext,
            path.display()
        ));
        return 1;
    }
    let path = path.canonicalize().unwrap_or(path);
    if let Err(e) = wallpaper_backend().set(&path) {
        err(&format!("erro ao aplicar wallpaper: {e}\n"));
        return 1;
    }
    if let Err(e) = state::save_state(&paths(), &path) {
        err(&format!("aviso: state.json: {e}\n"));
    }
    if json {
        print_json(&json!({
            "applied": path.display().to_string(),
            "name": path.file_name().map(|n| n.to_string_lossy().to_string()),
        }));
    } else {
        emit(&format!("wallpaper trocado para: {}\n", path.display()));
    }
    0
}

fn cmd_status(json: bool) -> u8 {
    let p = paths();
    migrate::ensure_migrated(&p);
    let st = status::build_status(&p);
    if json {
        print_json(&st);
        return 0;
    }
    let iv = &st["interval"];
    let tm = &st["timer"];
    let next_elapse = tm["next_elapse"].as_str();
    emit(&format!(
        "versão:        {}\n\
         pasta:         {}  ({} imagens)\n\
         modo:          {}\n\
         atual:         {}\n",
        st["version"].as_str().unwrap_or("?"),
        st["dir"].as_str().unwrap_or("?"),
        st["image_count"].as_u64().unwrap_or(0),
        st["mode"].as_str().unwrap_or("?"),
        st["current_name"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or("—"),
    ));
    if let Some(next) = st["next"].as_str() {
        emit(&format!(
            "próxima:       {}\n",
            Path::new(next)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default()
        ));
    }
    emit(&format!(
        "intervalo:     a cada {} {}\n",
        iv["value"].as_u64().unwrap_or(0),
        unit_label(iv["unit"].as_str().unwrap_or("min")),
    ));
    let active = tm["active"].as_bool().unwrap_or(false);
    let enabled = tm["enabled"].as_bool().unwrap_or(false);
    let mut line = format!(
        "timer:         {} · {}",
        if active { "ativo" } else { "inativo" },
        if enabled { "enabled" } else { "disabled" }
    );
    if let Some(nxt) = next_elapse {
        line.push_str(&format!(" · próxima {nxt}"));
    }
    emit(&format!("{line}\n"));
    0
}

fn cmd_list(json: bool) -> u8 {
    let p = paths();
    migrate::ensure_migrated(&p);
    let cfg = config::load_config(&p);
    let imgs = list_images(&cfg.dir);
    let current = status::current_wallpaper();
    if json {
        let rows: Vec<Value> = imgs
            .iter()
            .map(|img| status::list_row(img, current.as_deref()))
            .collect();
        print_json(&Value::Array(rows));
    } else {
        for img in &imgs {
            let mark = if current
                .as_deref()
                .is_some_and(|c| ws_core::paths::absolute(img) == ws_core::paths::absolute(c))
            {
                " *"
            } else {
                ""
            };
            emit(&format!(
                "{}{}\n",
                img.file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default(),
                mark
            ));
        }
    }
    0
}

fn cmd_set_dir(path: &Path) -> u8 {
    let path = config::expand_path(&path.to_string_lossy());
    if !path.is_dir() {
        err(&format!("não é pasta: {}\n", path.display()));
        return 1;
    }
    let p = paths();
    let mut cfg = config::load_config(&p);
    cfg.dir = path.clone();
    if let Err(e) = config::save_config(&p, &cfg) {
        err(&format!("erro ao gravar config: {e}\n"));
        return 1;
    }
    emit(&format!("pasta alterada para: {}\n", path.display()));
    0
}

fn cmd_set_mode(mode: &str) -> u8 {
    let Some(m) = Mode::parse(mode) else {
        err(&format!("modo inválido: {mode}\n"));
        return 1;
    };
    let p = paths();
    let mut cfg = config::load_config(&p);
    cfg.mode = m;
    if let Err(e) = config::save_config(&p, &cfg) {
        err(&format!("erro ao gravar config: {e}\n"));
        return 1;
    }
    emit(&format!("modo: {}\n", m.as_str()));
    0
}

fn cmd_set_interval(value: u32, unit: &str) -> u8 {
    let backend = timer::backend();
    match backend.write_interval(&paths(), value, unit) {
        Ok(jitter) => {
            emit(&format!(
                "intervalo: a cada {} {} (jitter {}s, já valendo)\n",
                value,
                unit_label(unit),
                jitter
            ));
            0
        }
        Err(e) => {
            err(&format!("erro ao gravar timer: {e}\n"));
            1
        }
    }
}

fn cmd_toggle(enabled: bool) -> u8 {
    let backend = timer::backend();
    match backend.set_enabled(enabled) {
        Ok(()) => {
            emit(if enabled {
                "slideshow ativado\n"
            } else {
                "slideshow desativado\n"
            });
            0
        }
        Err(e) => {
            err(&format!("erro: {e}\n"));
            1
        }
    }
}

fn cmd_migrate(dry_run: bool) -> u8 {
    let p = paths();
    let steps = migrate::plan_migration(&p);
    if steps.is_empty() {
        emit("nada a migrar — tudo já está em 3.0\n");
        return 0;
    }
    let done = migrate::run_migration(&p, &steps, dry_run);
    let verb = if dry_run { "migraria" } else { "migrado" };
    emit(&format!("{} passo(s) {verb}:\n", done.len()));
    for d in &done {
        emit(&format!(
            "  [{}] {}: {}\n",
            d.status, d.step.key, d.step.detail
        ));
    }
    0
}

fn unit_label(unit: &str) -> String {
    match unit {
        "s" => "segundos".to_string(),
        "min" => "minutos".to_string(),
        "h" => "horas".to_string(),
        _ => unit.to_string(),
    }
}
