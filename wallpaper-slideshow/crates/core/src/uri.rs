//! URI do wallpaper: percent-encode correto (espaço, acento, `#`, `%`…).
//!
//! O gsettings guarda `picture-uri` como file URI; a volta aceita a saída
//! crua (com aspas, como o gsettings imprime).

use std::path::{Path, PathBuf};

use percent_encoding::percent_decode_str;
use url::Url;

use crate::paths::absolute;

/// Caminho absoluto → `file://…` com percent-encode.
pub fn uri_from_path(path: &Path) -> String {
    Url::from_file_path(absolute(path))
        .expect("caminho absoluto vira file URI")
        .to_string()
}

/// `file://…` → caminho. Aceita a saída crua do gsettings (com aspas);
/// netloc vira prefixo `//host` (menos `localhost`).
pub fn path_from_uri(s: &str) -> Option<PathBuf> {
    let s = s.trim().trim_matches(|c| c == '"' || c == '\'');
    let rest = s.strip_prefix("file://")?;
    let (netloc, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    let decoded = percent_decode_str(path).decode_utf8_lossy().into_owned();
    let out = if netloc.is_empty() || netloc == "localhost" {
        decoded
    } else {
        format!("//{netloc}{decoded}")
    };
    // file:///D:/x → D:/x: no Windows o URL guarda a barra antes da
    // letra do drive.
    #[cfg(windows)]
    let out = {
        let b = out.as_bytes();
        if b.len() > 2 && b[0] == b'/' && b[1].is_ascii_alphabetic() && b[2] == b':' {
            out[1..].to_string()
        } else {
            out
        }
    };
    if out.is_empty() {
        None
    } else {
        Some(PathBuf::from(out))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spaces_and_specials_roundtrip() {
        for name in [
            "papel.png",
            "spaced name.jpg",
            "ação_noturna.jpg",
            "hash#1.webp",
            "100_percent.jpeg",
        ] {
            let raw = Path::new("/home/x/Pictures/wallpapers").join(name);
            // No Windows "/home/..." é relativo (sem drive) e o cwd entra
            // antes do file URI — a volta devolve a forma absoluta. O
            // caminho volta com "/D:/..." (barra antes da letra) e o join
            // mistura "/" e "\\": normalizamos os dois lados.
            let p = absolute(&raw);
            let norm = |x: PathBuf| {
                x.to_string_lossy()
                    .replace('\\', "/")
                    .trim_start_matches('/')
                    .to_string()
            };
            assert_eq!(
                path_from_uri(&uri_from_path(&raw)).map(&norm),
                Some(norm(p)),
                "{name}"
            );
        }
    }

    #[test]
    fn gsettings_raw_quoted_output() {
        let out = "'file:///home/x/Pictures/a%20b.jpg'\n";
        assert_eq!(
            path_from_uri(out),
            Some(PathBuf::from("/home/x/Pictures/a b.jpg"))
        );
    }

    #[test]
    fn localhost_netloc() {
        assert_eq!(
            path_from_uri("file://localhost/tmp/a.jpg"),
            Some(PathBuf::from("/tmp/a.jpg"))
        );
    }

    #[test]
    fn non_file_uri_is_none() {
        assert_eq!(path_from_uri("file+ftp://x/y"), None);
        assert_eq!(path_from_uri(""), None);
    }
}
