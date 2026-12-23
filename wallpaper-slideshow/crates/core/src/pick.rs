//! Escolha de imagem: shuffle (sem repetir a do desktop) e sequencial
//! (próxima na ordem natural, com volta).

use std::path::{Path, PathBuf};

use rand::{Rng, RngExt};

use crate::paths::absolute;

/// Sorteia sem repetir a imagem que está no desktop (se possível).
pub fn pick_shuffle<R: Rng + ?Sized>(
    images: &[PathBuf],
    current: Option<&Path>,
    rng: &mut R,
) -> Option<PathBuf> {
    if images.is_empty() {
        return None;
    }
    let cands: Vec<&PathBuf> = match current {
        Some(cur) => {
            let cur = absolute(cur);
            let filtered: Vec<&PathBuf> = images.iter().filter(|p| absolute(p) != cur).collect();
            if filtered.is_empty() {
                images.iter().collect()
            } else {
                filtered
            }
        }
        None => images.iter().collect(),
    };
    let idx = rng.random_range(0..cands.len());
    Some(cands[idx].clone())
}

/// Próxima na ordem alfabética natural, com volta. Casa por caminho;
/// se o arquivo sumiu/foi renomeado, cai pro match por nome.
pub fn pick_sequential(images: &[PathBuf], last: Option<&Path>) -> Option<PathBuf> {
    if images.is_empty() {
        return None;
    }
    if let Some(last) = last {
        let last = absolute(last);
        for (i, p) in images.iter().enumerate() {
            if absolute(p) == last {
                return Some(images[(i + 1) % images.len()].clone());
            }
        }
        let name = last.file_name().map(|n| n.to_string_lossy().into_owned());
        if let Some(name) = name {
            for (i, p) in images.iter().enumerate() {
                if p.file_name().is_some_and(|n| n == name.as_str()) {
                    return Some(images[(i + 1) % images.len()].clone());
                }
            }
        }
    }
    Some(images[0].clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::SeedableRng;

    fn imgs(td: &Path, names: &[&str]) -> Vec<PathBuf> {
        names
            .iter()
            .map(|n| {
                let p = td.join(n);
                std::fs::write(&p, "x").unwrap();
                p
            })
            .collect()
    }

    #[test]
    fn never_repeats_current() {
        let td = tempfile::tempdir().unwrap();
        let v = imgs(td.path(), &["a.jpg", "b.jpg", "c.jpg"]);
        let mut rng = rand::rngs::SmallRng::seed_from_u64(42);
        for _ in 0..50 {
            let pick = pick_shuffle(&v, Some(&v[1]), &mut rng);
            assert!(pick == Some(v[0].clone()) || pick == Some(v[2].clone()));
        }
    }

    #[test]
    fn single_image_falls_back_to_it() {
        let td = tempfile::tempdir().unwrap();
        let v = imgs(td.path(), &["a.jpg"]);
        let mut rng = rand::rngs::SmallRng::seed_from_u64(1);
        assert_eq!(pick_shuffle(&v, Some(&v[0]), &mut rng), Some(v[0].clone()));
    }

    #[test]
    fn empty() {
        let mut rng = rand::rngs::SmallRng::seed_from_u64(1);
        assert_eq!(pick_shuffle(&[], None, &mut rng), None);
    }

    #[test]
    fn next_and_wrap() {
        let td = tempfile::tempdir().unwrap();
        let v = imgs(td.path(), &["a.jpg", "b.jpg", "c.jpg"]);
        assert_eq!(pick_sequential(&v, Some(&v[1])), Some(v[2].clone()));
        assert_eq!(pick_sequential(&v, Some(&v[2])), Some(v[0].clone()));
        assert_eq!(pick_sequential(&v, None), Some(v[0].clone()));
    }

    #[test]
    fn missing_path_falls_back_to_name() {
        let td = tempfile::tempdir().unwrap();
        let v = imgs(td.path(), &["a.jpg", "b.jpg"]);
        let ghost = Path::new("/outra/pasta/b.jpg"); // renomeado/movido
        assert_eq!(pick_sequential(&v, Some(ghost)), Some(v[0].clone()));
    }

    #[test]
    fn unknown_last_starts_over() {
        let td = tempfile::tempdir().unwrap();
        let v = imgs(td.path(), &["a.jpg", "b.jpg"]);
        assert_eq!(
            pick_sequential(&v, Some(Path::new("/x/y/inexistente.jpg"))),
            Some(v[0].clone())
        );
    }

    #[test]
    fn sequential_empty() {
        assert_eq!(pick_sequential(&[], None), None);
    }
}
