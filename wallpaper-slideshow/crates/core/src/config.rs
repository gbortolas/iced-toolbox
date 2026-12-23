//! config.json: pasta + modo, com migração automática do formato legado 2.x.
//!
//! Escrita atômica (tmp + rename), como o Python: um crash no meio não
//! deixa config pela metade.

use std::collections::BTreeMap;
use std::io;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::paths::Paths;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Shuffle,
    Sequential,
}

impl Mode {
    pub fn parse(s: &str) -> Option<Mode> {
        match s {
            "shuffle" => Some(Mode::Shuffle),
            "sequential" => Some(Mode::Sequential),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Shuffle => "shuffle",
            Mode::Sequential => "sequential",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Config {
    pub version: u32,
    pub dir: PathBuf,
    pub mode: Mode,
}

pub fn home() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("/"))
}

pub fn default_config() -> Config {
    Config {
        version: 1,
        dir: home().join("Pictures/wallpapers"),
        mode: Mode::Shuffle,
    }
}

/// `~` e `$HOME` viram caminho absoluto; o resto é normalizado.
pub fn expand_path(s: &str) -> PathBuf {
    let s = s.trim();
    let expanded = if let Some(rest) = s.strip_prefix("$HOME") {
        format!("{}{rest}", home().display())
    } else {
        s.to_string()
    };
    if expanded == "~" {
        return home();
    }
    if let Some(rest) = expanded.strip_prefix("~/") {
        return home().join(rest);
    }
    PathBuf::from(expanded)
}

/// Parser do formato 2.x (`KEY="valor"`, com `$HOME`) — só pra migração.
pub fn parse_legacy_config(text: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, val)) = line.split_once('=') else {
            continue;
        };
        let val = val.trim().trim_matches('"').trim_matches('\'');
        out.insert(key.trim().to_string(), val.to_string());
    }
    out
}

/// Carrega a config: json primeiro, legado 2.x como migração automática.
/// Json quebrado cai pros defaults (não é erro — é resiliência).
pub fn load_config(paths: &Paths) -> Config {
    if paths.config_file().exists() {
        let data: serde_json::Value = std::fs::read_to_string(paths.config_file())
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or(serde_json::Value::Null);
        let mut cfg = default_config();
        if let Some(dir) = data
            .get("dir")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
        {
            cfg.dir = expand_path(dir);
        }
        if let Some(mode) = data
            .get("mode")
            .and_then(|v| v.as_str())
            .and_then(Mode::parse)
        {
            cfg.mode = mode;
        }
        return cfg;
    }

    // Formato legado ainda por aqui?
    let legacy_file = paths.legacy_config_file();
    if legacy_file.exists() {
        let text = std::fs::read_to_string(&legacy_file).unwrap_or_default();
        let legacy = parse_legacy_config(&text);
        let mut cfg = default_config();
        if let Some(dir) = legacy.get("WALLPAPER_DIR").filter(|s| !s.is_empty()) {
            cfg.dir = expand_path(dir);
        }
        if let Some(mode) = legacy.get("WALLPAPER_MODE").and_then(|s| Mode::parse(s)) {
            cfg.mode = mode;
        }
        let _ = save_config(paths, &cfg); // auto-migração, melhor esforço
        return cfg;
    }

    default_config()
}

/// Grava atômico: tmp + rename.
pub fn save_config(paths: &Paths, cfg: &Config) -> io::Result<()> {
    std::fs::create_dir_all(&paths.config_dir)?;
    let mut body = serde_json::to_string_pretty(cfg).map_err(json_err)?;
    body.push('\n');
    let tmp = paths.config_dir.join("config.json.tmp");
    std::fs::write(&tmp, body)?;
    std::fs::rename(&tmp, paths.config_file())
}

pub(crate) fn json_err(e: serde_json::Error) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, e)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_paths() -> (tempfile::TempDir, Paths) {
        let td = tempfile::tempdir().unwrap();
        let paths = Paths {
            config_dir: td.path().to_path_buf(),
            user_timer: None,
        };
        (td, paths)
    }

    #[test]
    fn parses_legacy_config() {
        let legacy = concat!(
            "# comentário\n",
            "WALLPAPER_DIR=\"$HOME/Pictures/wallpapers\"\n",
            "WALLPAPER_MODE=\"sequential\"\n",
        );
        let parsed = parse_legacy_config(legacy);
        assert_eq!(
            parsed.get("WALLPAPER_DIR").map(String::as_str),
            Some("$HOME/Pictures/wallpapers")
        );
        assert_eq!(
            expand_path(parsed["WALLPAPER_DIR"].as_str()),
            home().join("Pictures/wallpapers")
        );
    }

    #[test]
    fn legacy_migrates_on_first_load() {
        let (_td, paths) = temp_paths();
        std::fs::write(
            paths.legacy_config_file(),
            "WALLPAPER_DIR=\"$HOME/Pictures/wallpapers\"\nWALLPAPER_MODE=\"sequential\"\n",
        )
        .unwrap();

        let cfg = load_config(&paths);
        assert_eq!(cfg.mode, Mode::Sequential);
        assert_eq!(cfg.dir, home().join("Pictures/wallpapers"));
        assert!(paths.config_file().exists());

        // Segunda leitura vem do json; o legado continua lá (backup).
        let cfg2 = load_config(&paths);
        assert_eq!(cfg2, cfg);
        assert!(paths.legacy_config_file().exists());
    }

    #[test]
    fn broken_json_falls_back_to_defaults() {
        let (_td, paths) = temp_paths();
        std::fs::write(paths.config_file(), "{ broken").unwrap();
        assert_eq!(load_config(&paths).mode, Mode::Shuffle);
    }

    #[test]
    fn unknown_mode_rejected() {
        let (_td, paths) = temp_paths();
        std::fs::write(
            paths.config_file(),
            format!(r#"{{"dir": "{}", "mode": "zigzag"}}"#, _td.path().display()),
        )
        .unwrap();
        assert_eq!(load_config(&paths).mode, Mode::Shuffle);
    }
}
