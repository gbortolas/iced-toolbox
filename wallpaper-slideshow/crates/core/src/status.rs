//! `build_status`: tudo que a UI precisa, numa chamada (shape do Python).
//!
//! O JSON espelha o `build_status()` do brain 3.0:
//! ```json
//! {
//!   "version": "4.0.0",
//!   "dir": "/home/x/Pictures/wallpapers",
//!   "mode": "shuffle",
//!   "image_count": 4,
//!   "current": "/home/x/…/a.jpg",
//!   "current_name": "a.jpg",
//!   "next": "…",
//!   "last_applied": "…",
//!   "interval": {"value": 30, "unit": "min"},
//!   "timer": {"enabled": true, "active": true, "next_elapse": "…"},
//!   "config_file": "…/config.json",
//!   "state_file": "…/state.json",
//!   "timer_file": "…/wallpaper-slideshow.timer"
//! }
//! ```

use std::path::PathBuf;

use serde_json::{Value, json};

use crate::config;
use crate::images::list_images;
use crate::paths::Paths;
use crate::state;
use crate::timer;
use crate::wallpaper;

/// Status completo (dict serializável).
pub fn build_status(paths: &Paths) -> Value {
    let cfg = config::load_config(paths);
    let imgs = list_images(&cfg.dir);
    let current = current_wallpaper();
    let st = state::load_state(paths);
    let timer = timer::backend();
    let next = if cfg.mode == config::Mode::Sequential {
        crate::pick::pick_sequential(&imgs, st.last.as_deref())
    } else {
        None
    };

    let (value, unit) = timer.read_interval(paths).unwrap_or((30, "min".into()));

    json!({
        "version": crate::VERSION,
        "dir": cfg.dir.display().to_string(),
        "mode": cfg.mode.as_str(),
        "image_count": imgs.len(),
        "current": current.as_ref().map(|p| p.display().to_string()),
        "current_name": current.as_ref().and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string())),
        "next": next.map(|p| p.display().to_string()),
        "last_applied": st.last.map(|p| p.display().to_string()),
        "interval": {"value": value, "unit": unit},
        "timer": {
            "enabled": timer.enabled().unwrap_or(false),
            "active": timer.active().unwrap_or(false),
            "next_elapse": timer.next_elapse(),
        },
        "config_file": paths.config_file().display().to_string(),
        "state_file": paths.state_file().display().to_string(),
        "timer_file": paths.timer_file().display().to_string(),
    })
}

/// A imagem que está no desktop agora (gsettings/SPI), sem erro.
pub fn current_wallpaper() -> Option<PathBuf> {
    wallpaper::backend().current()
}

/// Config + estado + timers que o CLI precisa (pra não re-parsear).
pub fn config_dir(paths: &Paths) -> PathBuf {
    paths.config_dir.clone()
}

/// Helper: shape de uma linha do `list --json`.
pub fn list_row(p: &std::path::Path, current: Option<&std::path::Path>) -> Value {
    let meta = std::fs::metadata(p).ok();
    json!({
        "path": p.display().to_string(),
        "name": p.file_name().map(|n| n.to_string_lossy().to_string()),
        "size": meta.as_ref().map(|m| m.len()).unwrap_or(0),
        "mtime": meta.as_ref().and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs()),
        "is_current": current.map(|c| crate::paths::absolute(p) == crate::paths::absolute(c)).unwrap_or(false),
    })
}
