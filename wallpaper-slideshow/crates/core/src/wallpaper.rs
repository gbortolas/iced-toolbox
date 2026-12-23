//! Quem troca o wallpaper de verdade: os backends de plataforma.
//!
//! Linux/GNOME: `gsettings org.gnome.desktop.background picture-uri`.
//! Windows: `SystemParametersInfoW(SPI_SETDESKWALLPAPER)` — o
//! `SPIF_UPDATEINIFILE` persiste no registro (`HKCU\Control Panel\Desktop`).
//!
//! A GUI e o CLI nunca falam com gsettings diretamente: falam com o trait,
//! e [`backend`] escolhe o da plataforma.

use std::path::{Path, PathBuf};

use crate::uri::{path_from_uri, uri_from_path};

/// Schema do background no GNOME.
pub const SCHEMA: &str = "org.gnome.desktop.background";

#[derive(Debug, thiserror::Error)]
pub enum WallpaperError {
    #[error("{0}")]
    Command(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// Um jeito de ler e gravar a imagem do desktop.
pub trait WallpaperBackend: Send + Sync {
    /// A imagem que está no desktop agora (None se não há ou não dá pra ler).
    fn current(&self) -> Option<PathBuf>;
    /// Aplica a imagem no desktop.
    fn set(&self, path: &Path) -> Result<(), WallpaperError>;
}

// ---------------------------------------------------------------- gsettings

/// GNOME/Pop!_OS via `gsettings`. O binário é injetável pros testes
/// (shim no PATH ou caminho absoluto).
#[derive(Debug, Clone)]
pub struct GsettingsBackend {
    pub gsettings: PathBuf,
}

impl GsettingsBackend {
    pub fn new() -> Self {
        Self {
            gsettings: PathBuf::from("gsettings"),
        }
    }

    fn run(&self, args: &[&str]) -> std::io::Result<std::process::Output> {
        std::process::Command::new(&self.gsettings)
            .args(args)
            .output()
    }
}

impl Default for GsettingsBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl WallpaperBackend for GsettingsBackend {
    fn current(&self) -> Option<PathBuf> {
        let out = self.run(&["get", SCHEMA, "picture-uri"]).ok()?;
        if !out.status.success() {
            return None;
        }
        path_from_uri(&String::from_utf8_lossy(&out.stdout))
    }

    fn set(&self, path: &Path) -> Result<(), WallpaperError> {
        let uri = uri_from_path(path);
        // espelha no modo escuro também (schema antigo pode não ter a chave:
        // erro ali é tolerado, o do modo claro não)
        for (key, required) in [("picture-uri", true), ("picture-uri-dark", false)] {
            let status = self.run(&["set", SCHEMA, key, &uri])?.status;
            if !status.success() && required {
                return Err(WallpaperError::Command(format!(
                    "gsettings set {key}: exit {}",
                    status.code().unwrap_or(-1)
                )));
            }
        }
        Ok(())
    }
}

// ---------------------------------------------------------------- windows

/// Windows: registro + `SystemParametersInfoW`.
#[cfg(windows)]
#[derive(Debug, Clone, Default)]
pub struct WindowsBackend;

#[cfg(windows)]
impl WindowsBackend {
    const DESKTOP_KEY: &'static str = "Control Panel\\Desktop";
}

#[cfg(windows)]
impl WallpaperBackend for WindowsBackend {
    fn current(&self) -> Option<PathBuf> {
        use windows::Win32::Foundation::ERROR_SUCCESS;
        use windows::Win32::System::Registry::{
            HKEY, HKEY_CURRENT_USER, KEY_READ, RRF_RT_REG_SZ, RegCloseKey, RegGetValueW,
            RegOpenKeyExW,
        };
        use windows::core::{HSTRING, PCWSTR};

        unsafe {
            let mut key = HKEY::default();
            if RegOpenKeyExW(
                HKEY_CURRENT_USER,
                &HSTRING::from(Self::DESKTOP_KEY),
                None,
                KEY_READ,
                &mut key,
            ) != ERROR_SUCCESS
            {
                return None;
            }
            let mut buf: Vec<u16> = vec![0; 512];
            let mut len = (buf.len() * 2) as u32;
            let rc = RegGetValueW(
                key,
                PCWSTR::null(),
                &HSTRING::from("Wallpaper"),
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr() as *mut std::ffi::c_void),
                Some(&mut len),
            );
            let _ = RegCloseKey(key);
            if rc != ERROR_SUCCESS {
                return None;
            }
            let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            path_from_uri(&String::from_utf16_lossy(&buf[..end]))
        }
    }

    fn set(&self, path: &Path) -> Result<(), WallpaperError> {
        use windows::Win32::UI::WindowsAndMessaging::{
            SPI_SETDESKWALLPAPER, SPIF_SENDCHANGE, SPIF_UPDATEINIFILE, SystemParametersInfoW,
        };

        let mut wide: Vec<u16> = path.to_string_lossy().encode_utf16().collect();
        wide.push(0);
        unsafe {
            SystemParametersInfoW(
                SPI_SETDESKWALLPAPER,
                0,
                Some(wide.as_ptr() as *mut std::ffi::c_void),
                SPIF_UPDATEINIFILE | SPIF_SENDCHANGE,
            )
            .map_err(|e| {
                WallpaperError::Command(format!("SystemParametersInfoW(SPI_SETDESKWALLPAPER): {e}"))
            })?;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------- escolha

/// O backend de wallpaper desta plataforma.
pub fn backend() -> Box<dyn WallpaperBackend> {
    #[cfg(windows)]
    {
        Box::new(WindowsBackend)
    }
    #[cfg(not(windows))]
    {
        Box::new(GsettingsBackend::new())
    }
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Mutex;

    /// Os testes do shim spawnam `/bin/sh` e escriptam o mesmo `$PATH`
    /// relativo ao dir do teste; em paralelo o kernel as vezes devolve
    /// ETXTBSY no exec. Serializa: são 3 testes de 0.01s.
    static SHIM_LOCK: Mutex<()> = Mutex::new(());

    /// Shim de gsettings igual ao dos testes Python: guarda o valor no
    /// `store` e registra cada chamada no `log`. Devolve o guard junto —
    /// quem executa precisa segurar o lock até o fim do teste.
    fn shim(dir: &Path) -> (GsettingsBackend, std::sync::MutexGuard<'static, ()>) {
        let guard = SHIM_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let script = dir.join("gsettings");
        std::fs::write(
            &script,
            r#"#!/bin/sh
HERE="$(dirname "$0")"
echo "$*" >> "$HERE/log"
case "$1" in
  get) cat "$HERE/store" 2>/dev/null ;;
  set) printf '%s' "$4" > "$HERE/store" ;;
esac
exit 0
"#,
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        (GsettingsBackend { gsettings: script }, guard)
    }

    #[test]
    fn set_mirrors_dark_and_roundtrips() {
        let td = tempfile::tempdir().unwrap();
        let (backend, _guard) = shim(td.path());
        let path = Path::new("/home/x/Pictures/wallpapers/a b.jpg");

        backend.set(path).unwrap();

        let log = std::fs::read_to_string(td.path().join("log")).unwrap();
        assert!(log.contains("set org.gnome.desktop.background picture-uri file://"));
        assert!(log.contains("set org.gnome.desktop.background picture-uri-dark file://"));
        assert_eq!(backend.current(), Some(path.to_path_buf()));
    }

    #[test]
    fn current_reads_quoted_output() {
        let td = tempfile::tempdir().unwrap();
        let (backend, _guard) = shim(td.path());
        std::fs::write(
            td.path().join("store"),
            "'file:///home/x/Pictures/a%20b.jpg'\n",
        )
        .unwrap();
        assert_eq!(
            backend.current(),
            Some(PathBuf::from("/home/x/Pictures/a b.jpg"))
        );
    }

    #[test]
    fn current_missing_store_is_none() {
        let td = tempfile::tempdir().unwrap();
        let (backend, _guard) = shim(td.path());
        assert_eq!(backend.current(), None);
    }
}
