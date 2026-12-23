//! As imagens da pasta: filtro por extensão e ordenação natural.
//!
//! Ordenação natural: `img2` < `img10` (e case-insensitive), como o
//! `nat_key` do Python — split em pedaços numéricos e textuais.

use std::path::{Path, PathBuf};

pub const IMG_EXTS: [&str; 4] = [".jpg", ".jpeg", ".png", ".webp"];

/// Pedaço da chave de ordenação natural: número ou texto (minúsculo).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum NatPart {
    Str(String),
    Num(u64),
}

/// Ordenação natural: img2 < img10 (e case-insensitive).
///
/// Espelho do `re.split(r'(\d+)')` do Python: pedaços textuais (podem ser
/// vazios) alternando com numéricos — a paridade é o que mantém a
/// comparação sem brigar entre Str e Num.
pub fn nat_key(name: &str) -> Vec<NatPart> {
    let mut out = Vec::new();
    let mut chars = name.chars().peekable();
    loop {
        let mut text = String::new();
        while let Some(&ch) = chars.peek() {
            if ch.is_ascii_digit() {
                break;
            }
            text.push(ch);
            chars.next();
        }
        out.push(NatPart::Str(text.to_lowercase()));
        let mut num = String::new();
        while let Some(&ch) = chars.peek() {
            if !ch.is_ascii_digit() {
                break;
            }
            num.push(ch);
            chars.next();
        }
        if num.is_empty() {
            break;
        }
        out.push(NatPart::Num(num.parse().unwrap_or(u64::MAX)));
    }
    out
}

/// Imagens da pasta (arquivos only, extensão conocida), em ordem natural.
/// Pasta que não existe ou não dá pra ler: lista vazia, sem drama.
pub fn list_images(dirpath: &Path) -> Vec<PathBuf> {
    let entries = match std::fs::read_dir(dirpath) {
        Ok(entries) => entries,
        Err(_) => return Vec::new(),
    };
    let mut imgs: Vec<PathBuf> = entries
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.is_file())
        .filter(|p| {
            p.extension()
                .and_then(|e| e.to_str())
                .map(|e| e.to_lowercase())
                // IMG_EXTS tem o ponto (como o suffix do Python);
                // a extension() do Rust não tem.
                .is_some_and(|e| IMG_EXTS.contains(&format!(".{e}").as_str()))
        })
        .collect();
    imgs.sort_by_key(|p| nat_key(&p.file_name().unwrap_or_default().to_string_lossy()));
    imgs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn natural_order() {
        assert!(nat_key("img2.jpg") < nat_key("img10.jpg"));
        assert!(nat_key("Img2.jpg") < nat_key("img10.jpg"));
    }

    #[test]
    fn list_images_filters_and_sorts() {
        let td = tempfile::tempdir().unwrap();
        for name in [
            "b10.jpg",
            "b2.jpg",
            "b1.jpeg",
            "a.PNG",
            "c.webp",
            "notas.txt",
        ] {
            std::fs::write(td.path().join(name), "x").unwrap();
        }
        std::fs::create_dir(td.path().join("sub")).unwrap();

        let names: Vec<String> = list_images(td.path())
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["a.PNG", "b1.jpeg", "b2.jpg", "b10.jpg", "c.webp"]);
    }

    #[test]
    fn list_images_missing_dir() {
        assert!(list_images(Path::new("/definitely/not/here")).is_empty());
    }
}
