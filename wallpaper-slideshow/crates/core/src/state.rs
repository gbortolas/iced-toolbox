//! state.json: a última imagem aplicada (e quando).
//!
//! O modo sequencial continua de onde parou com isso; o legado 2.x (uma
//! linha com o caminho) migra sozinho na primeira leitura.

use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::expand_path;
use crate::paths::Paths;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct State {
    pub last: Option<PathBuf>,
    pub saved_at: Option<String>,
}

pub fn load_state(paths: &Paths) -> State {
    if paths.state_file().exists() {
        let data: serde_json::Value = std::fs::read_to_string(paths.state_file())
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or(serde_json::Value::Null);
        let last = data
            .get("last")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(expand_path);
        let saved_at = data
            .get("saved_at")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        return State { last, saved_at };
    }

    let legacy_file = paths.legacy_state_file();
    if legacy_file.exists() {
        let text = std::fs::read_to_string(&legacy_file).unwrap_or_default();
        let last = text.trim();
        if !last.is_empty() {
            let _ = save_state(paths, Path::new(last)); // auto-migração
            return State {
                last: Some(PathBuf::from(last)),
                saved_at: None,
            };
        }
    }

    State {
        last: None,
        saved_at: None,
    }
}

/// Grava atômico: tmp + rename.
pub fn save_state(paths: &Paths, path: &Path) -> io::Result<()> {
    let data = serde_json::json!({
        "last": path,
        "saved_at": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
    });
    std::fs::create_dir_all(&paths.config_dir)?;
    let tmp = paths.config_dir.join("state.json.tmp");
    std::fs::write(
        &tmp,
        serde_json::to_string_pretty(&data).map_err(crate::config::json_err)?,
    )?;
    std::fs::rename(&tmp, paths.state_file())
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
    fn legacy_state_migrates() {
        let (_td, paths) = temp_paths();
        std::fs::write(paths.legacy_state_file(), "/home/x/a.jpg\n").unwrap();

        let st = load_state(&paths);
        assert_eq!(st.last, Some(PathBuf::from("/home/x/a.jpg")));
        assert!(paths.state_file().exists());
    }

    #[test]
    fn roundtrip() {
        let (_td, paths) = temp_paths();
        save_state(&paths, Path::new("/home/x/b.jpg")).unwrap();
        assert_eq!(
            load_state(&paths).last,
            Some(PathBuf::from("/home/x/b.jpg"))
        );
    }

    #[test]
    fn empty_state() {
        let (_td, paths) = temp_paths();
        assert_eq!(load_state(&paths).last, None);
    }
}
