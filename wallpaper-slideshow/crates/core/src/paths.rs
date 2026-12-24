//! Onde o app mora: config, estado e timer do usuário.
//!
//! Em produção, [`Paths::from_env`] (XDG/APPDATA + overrides de teste).
//! Nos testes, um `Paths` com diretório temporário — sem env var global,
//! então os testes rodam em paralelo sem brigarem.

use std::path::{Path, PathBuf};

use crate::config;

pub const APP_DIR_NAME: &str = "wallpaper-slideshow";
/// Override do diretório de config (testes e uso manual).
pub const CONFIG_DIR_ENV: &str = "WALLPAPER_SLIDESHOW_CONFIG_DIR";
/// Override do timer do usuário (testes e uso manual).
pub const USER_TIMER_ENV: &str = "WALLPAPER_SLIDESHOW_USER_TIMER";

/// Os caminhos que o app usa.
#[derive(Debug, Clone)]
pub struct Paths {
    /// `~/.config/wallpaper-slideshow`: config.json, state.json e legados.
    pub config_dir: PathBuf,
    /// Override do timer do usuário (testes); `None` → o padrão.
    pub user_timer: Option<PathBuf>,
}

impl Paths {
    /// Caminhos de produção: env vence, senão XDG/APPDATA.
    pub fn from_env() -> Self {
        let config_dir = std::env::var_os(CONFIG_DIR_ENV)
            .map(PathBuf::from)
            .unwrap_or_else(|| config_base().join(APP_DIR_NAME));
        let user_timer = std::env::var_os(USER_TIMER_ENV).map(PathBuf::from);
        Self {
            config_dir,
            user_timer,
        }
    }

    /// Timer do usuário sem override: `~/.config/systemd/user/…timer`.
    pub fn default_timer_file(&self) -> PathBuf {
        config_base().join("systemd/user/wallpaper-slideshow.timer")
    }

    /// Timer do usuário: override (testes) ou o padrão.
    pub fn timer_file(&self) -> PathBuf {
        self.user_timer
            .clone()
            .unwrap_or_else(|| self.default_timer_file())
    }

    pub fn config_file(&self) -> PathBuf {
        self.config_dir.join("config.json")
    }

    /// Formato legado 2.x (`KEY="valor"`), só pra migração.
    pub fn legacy_config_file(&self) -> PathBuf {
        self.config_dir.join("config")
    }

    pub fn state_file(&self) -> PathBuf {
        self.config_dir.join("state.json")
    }

    /// Estado legado 2.x (uma linha com o caminho), só pra migração.
    pub fn legacy_state_file(&self) -> PathBuf {
        self.config_dir.join("state")
    }

    /// Dir dos units do usuário (o pai do timer): `~/.config/systemd/user`.
    pub fn user_unit_dir(&self) -> PathBuf {
        self.timer_file()
            .parent()
            .unwrap_or(Path::new("/"))
            .to_path_buf()
    }

    /// `~/.local/bin` (bins legados 2.x/3.0 antes do /usr/bin).
    pub fn legacy_bin_dir(&self) -> PathBuf {
        config::home().join(".local/bin")
    }
}

/// Base XDG: `$XDG_CONFIG_HOME` (Linux) ou `%APPDATA%` (Windows), com queda
/// pra `~/.config`.
fn config_base() -> PathBuf {
    dirs::config_dir().unwrap_or_else(|| PathBuf::from("/").join(".config"))
}

/// Caminho absoluto de `p` sem resolver `..` (o `absolute()` do pathlib).
pub fn absolute(p: &Path) -> PathBuf {
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(p)
    }
}
