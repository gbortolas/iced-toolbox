//! ThumbLoader — decode em threads + cache em disco (port do GTK).
//!
//! Decode no tamanho-alvo direto (252×150, cover crop via
//! `resize_to_fill`) e cacheia os pixels crus em disco: a segunda
//! abertura lê ~2 ms em vez de decodificar. Chave =
//! `sha1("{path}|{mtime_ns}|{w}x{h}")[:24]` — o mesmo esquema do GTK,
//! então wallpaper trocado (mtime novo) re-decodifica sozinho. Cache em
//! memória LRU (260 thumbs ~150 KB cada → ~40 MB no teto).
//!
//! Formato do blob em disco: header `<QB` (rowstride u64 LE + alpha u8)
//! seguido dos pixels RGBA — layout idêntico ao do GTK; um blob de
//! rowstride RGB (3 bytes/px) não bate com `w*4` e é descartado.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::UNIX_EPOCH;

use iced::widget::image::Handle;
use sha1::{Digest, Sha1};

/// Tamanho dos thumbs: 1.5× de 168×100 (nítido em HiDPI), mesma
/// proporção do card.
pub const THUMB_SIZE: (u32, u32) = (252, 150);

/// Teto do cache em memória (~150 KB por thumb → ~40 MB).
const CACHE_CAP: usize = 260;

/// Quantos thumbs por task de decode (o executor do iced distribui as
/// tasks; 8 por task ≈ os 8 workers do GTK sem fila manual).
pub const CHUNK: usize = 8;

pub struct ThumbLoader {
    w: u32,
    h: u32,
    cache_dir: PathBuf,
    mem: Mutex<HashMap<PathBuf, Handle>>,
    order: Mutex<Vec<PathBuf>>,
    cap: usize,
}

impl ThumbLoader {
    /// Loader padrão: `XDG_CACHE_HOME/wallpaper-slideshow/thumbs`
    /// (ou `~/.cache/...`), 252×150, cap 260.
    pub fn new() -> Self {
        let base = std::env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| ws_core::config::home().join(".cache"));
        Self::with_config(
            base.join("wallpaper-slideshow").join("thumbs"),
            THUMB_SIZE.0,
            THUMB_SIZE.1,
            CACHE_CAP,
        )
    }

    /// Loader com cache/tamanho/teto próprios (testes).
    pub fn with_config(cache_dir: PathBuf, w: u32, h: u32, cap: usize) -> Self {
        Self {
            w,
            h,
            cache_dir,
            mem: Mutex::new(HashMap::new()),
            order: Mutex::new(Vec::new()),
            cap,
        }
    }

    /// Thumb do path: memória → disco → decode + save. `None` quando o
    /// arquivo sumiu/estranho (cache é melhoria, não requisito).
    pub fn get(&self, path: &Path) -> Option<Handle> {
        if let Some(h) = self.mem.lock().unwrap().get(path) {
            return Some(h.clone());
        }
        if let Some(h) = self.disk(path) {
            self.remember(path, h.clone());
            return Some(h);
        }
        let rgba = self.decode(path)?;
        self.save(path, &rgba);
        let h = Handle::from_rgba(self.w, self.h, rgba);
        self.remember(path, h.clone());
        Some(h)
    }

    /// Quantos thumbs estão no cache de memória (debug/teste).
    #[cfg(test)]
    pub fn mem_len(&self) -> usize {
        self.mem.lock().unwrap().len()
    }

    /// Limpa do cache os thumbs de wallpapers que saíram da pasta
    /// (o `sweep` do GTK, chamado a cada reload da lista).
    pub fn sweep(&self, paths: &[PathBuf]) {
        let keep: std::collections::HashSet<String> = paths
            .iter()
            .filter_map(|p| self.key(p).ok())
            .map(|k| format!("{k}.raw"))
            .collect();
        let entries = match std::fs::read_dir(&self.cache_dir) {
            Ok(e) => e,
            Err(_) => return,
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.ends_with(".raw") && !keep.contains(&name) {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }

    // ------------------------------------------------------------ internals

    /// `sha1("{path}|{mtime_ns}|{w}x{h}")[:24]`. Fonte sumiu no meio do
    /// caminho → mtime 0 (o cache não bate, como no GTK).
    fn key(&self, path: &Path) -> std::io::Result<String> {
        let mtime_ns: u128 = std::fs::metadata(path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let mut hasher = Sha1::new();
        hasher.update(path.to_string_lossy().as_bytes());
        hasher.update(b"|");
        hasher.update(mtime_ns.to_string().as_bytes());
        hasher.update(b"|");
        hasher.update(format!("{}x{}", self.w, self.h).as_bytes());
        let hex = format!("{:x}", hasher.finalize());
        Ok(hex[..24.min(hex.len())].to_string())
    }

    /// Cache em disco: header `<QB` + pixels RGBA. Rowstride que não
    /// seja `w*4` (ex.: RGB do GdkPixbuf) → blob descartado.
    fn disk(&self, path: &Path) -> Option<Handle> {
        let raw = self.cache_dir.join(format!("{}.raw", self.key(path).ok()?));
        let data = std::fs::read(&raw).ok()?;
        let rowstride = u64::from_le_bytes(data.get(0..8)?.try_into().ok()?);
        let pixels = data.get(9..)?;
        let expected = self.w as usize * 4 * self.h as usize;
        if rowstride != self.w as u64 * 4 || pixels.len() != expected {
            let _ = std::fs::remove_file(&raw);
            return None;
        }
        Some(Handle::from_rgba(self.w, self.h, pixels.to_vec()))
    }

    fn save(&self, path: &Path, rgba: &[u8]) {
        let key = match self.key(path) {
            Ok(k) => k,
            Err(_) => return,
        };
        if std::fs::create_dir_all(&self.cache_dir).is_err() {
            return;
        }
        let rowstride = self.w as u64 * 4;
        let mut blob = Vec::with_capacity(9 + rgba.len());
        blob.extend_from_slice(&rowstride.to_le_bytes());
        blob.push(1); // alpha
        blob.extend_from_slice(rgba);
        let _ = std::fs::write(self.cache_dir.join(format!("{key}.raw")), blob);
    }

    fn remember(&self, path: &Path, handle: Handle) {
        let mut mem = self.mem.lock().unwrap();
        let mut order = self.order.lock().unwrap();
        if !mem.contains_key(path) {
            order.push(path.to_path_buf());
            while order.len() > self.cap {
                if let Some(old) = order.first().cloned() {
                    order.remove(0);
                    mem.remove(&old);
                }
            }
        }
        mem.insert(path.to_path_buf(), handle);
    }

    /// Decode no tamanho-alvo: cover crop (`resize_to_fill`) + rotação
    /// EXIF (paredores de celular). Bilinear (`Triangle`), igual ao
    /// BILINEAR do GTK — a nitidez vem do crop, não do filtro.
    fn decode(&self, path: &Path) -> Option<Vec<u8>> {
        let mut img = image::open(path).ok()?;
        apply_exif_orientation(path, &mut img);
        let filled = img.resize_to_fill(self.w, self.h, image::imageops::FilterType::Triangle);
        Some(filled.to_rgba8().into_raw())
    }
}

/// Aplica a rotação EXIF (tag Orientation, 1–8) como o GdkPixbuf.
/// Só JPEG é coberto (APP1/Exif) — é o formato que paredores de celular
/// gravam; eXIf em PNG/WebP é raro o bastante pra não valer a pena.
fn apply_exif_orientation(path: &Path, img: &mut image::DynamicImage) {
    match jpeg_orientation(path) {
        Some(2) => *img = flip_h(img),
        Some(3) => *img = img.rotate180(),
        Some(4) => *img = flip_v(img),
        Some(5) => *img = flip_h(&img.rotate90()),
        Some(6) => *img = img.rotate90(),
        Some(7) => *img = flip_h(&img.rotate270()),
        Some(8) => *img = img.rotate270(),
        _ => {}
    }
}

/// DynamicImage não tem flip próprio (só rotate) — normaliza pra RGBA8
/// e usa o imageops.
fn flip_h(img: &image::DynamicImage) -> image::DynamicImage {
    let rgba = img.to_rgba8();
    image::DynamicImage::ImageRgba8(image::imageops::flip_horizontal(&rgba))
}

fn flip_v(img: &image::DynamicImage) -> image::DynamicImage {
    let rgba = img.to_rgba8();
    image::DynamicImage::ImageRgba8(image::imageops::flip_vertical(&rgba))
}

/// Rodeia os segmentos JPEG até achar um APP1 "Exif\0\0" e lê a tag
/// Orientation (0x0112) do IFD0. Parser defensivo: qualquer desvio
/// devolve None (a imagem decode sem rotação, como antes).
fn jpeg_orientation(path: &Path) -> Option<u16> {
    let data = std::fs::read(path).ok()?;
    if data.len() < 4 || data[0] != 0xFF || data[1] != 0xD8 {
        return None; // não é JPEG (SOI)
    }
    let mut i = 2;
    while i + 4 <= data.len() {
        if data[i] != 0xFF {
            return None; // desincronizou
        }
        let marker = data[i + 1];
        // Marcadores standalone (sem length): SOI, RSTn, TEM, EOI...
        if marker == 0xD8 || marker == 0xD9 || marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            i += 2;
            continue;
        }
        let len = u16::from_be_bytes([data[i + 2], data[i + 3]]) as usize;
        if len < 2 {
            return None;
        }
        // APP1 com payload "Exif\0\0"
        if marker == 0xE1 && len >= 8 && data[i + 4..i + 10] == *b"Exif\0\0" {
            let tiff_end = (i + 2 + len).min(data.len());
            return parse_tiff_orientation(&data[i + 10..tiff_end]);
        }
        if marker == 0xDA {
            return None; // SOS: varremos tudo que vem antes
        }
        i += 2 + len;
    }
    None
}

/// TIFF: magic (II/MM + 42), offset do IFD0, entries de 12 bytes.
fn parse_tiff_orientation(t: &[u8]) -> Option<u16> {
    let little = match t.get(0..2)? {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    if u16_at(t, 2, little)? != 42 {
        return None;
    }
    let ifd = u32_at(t, 4, little)? as usize;
    let count = u16_at(t, ifd, little)? as usize;
    for n in 0..count {
        let entry = ifd + 2 + n * 12;
        if u16_at(t, entry, little)? != 0x0112 {
            continue; // não é Orientation
        }
        let fmt = u16_at(t, entry + 2, little)?;
        let comp = u32_at(t, entry + 4, little)?;
        if fmt == 3 && comp == 1 {
            return u16_at(t, entry + 8, little); // SHORT no campo de valor
        }
    }
    None
}

fn u16_at(t: &[u8], off: usize, little: bool) -> Option<u16> {
    let b = t.get(off..off + 2)?;
    Some(if little {
        u16::from_le_bytes([b[0], b[1]])
    } else {
        u16::from_be_bytes([b[0], b[1]])
    })
}

fn u32_at(t: &[u8], off: usize, little: bool) -> Option<u32> {
    let b = t.get(off..off + 4)?;
    Some(if little {
        u32::from_le_bytes(b.try_into().ok()?)
    } else {
        u32::from_be_bytes(b.try_into().ok()?)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{DynamicImage, ImageBuffer, Rgba};

    fn make_png(dir: &Path, name: &str, w: u32, h: u32) -> PathBuf {
        let buf = ImageBuffer::from_pixel(w, h, Rgba([200, 100, 50, 255]));
        let p = dir.join(name);
        DynamicImage::ImageRgba8(buf)
            .save_with_format(&p, image::ImageFormat::Png)
            .unwrap();
        p
    }

    #[test]
    fn decodes_to_target_size_and_covers() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("cache");
        let loader = ThumbLoader::with_config(cache.clone(), 24, 12, 10);
        // Fonte 4:3 → cover em 24×12 (2:1): corta as laterais.
        let src = make_png(dir.path(), "a.png", 40, 30);
        assert!(loader.get(&src).is_some());

        // Blob em disco: header certo + pixels RGBA no tamanho alvo.
        let raw = std::fs::read_dir(&cache)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let data = std::fs::read(&raw).unwrap();
        let rowstride = u64::from_le_bytes(data[0..8].try_into().unwrap());
        assert_eq!(rowstride, 24 * 4);
        assert_eq!(data.len(), 9 + 24 * 12 * 4);
        // Cor sólida sobrevive ao crop.
        assert_eq!(&data[9..13], &[200, 100, 50, 255]);
    }

    #[cfg(unix)]
    #[test]
    fn disk_cache_hits_without_decoding() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("cache");
        let src = make_png(dir.path(), "b.png", 40, 30);

        let l1 = ThumbLoader::with_config(cache.clone(), 24, 12, 10);
        assert!(l1.get(&src).is_some());
        assert_eq!(std::fs::read_dir(&cache).unwrap().count(), 1);

        // Fonte ilegível: só o cache em disco explica o Some (o decode
        // falharia no open).
        std::fs::set_permissions(&src, std::fs::Permissions::from_mode(0o000)).unwrap();
        let l2 = ThumbLoader::with_config(cache.clone(), 24, 12, 10);
        let hit = l2.get(&src);
        std::fs::set_permissions(&src, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(hit.is_some(), "disk cache hit");
        assert_eq!(l2.mem_len(), 1);
    }

    #[test]
    fn sweep_removes_stale() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("cache");
        let loader = ThumbLoader::with_config(cache.clone(), 24, 12, 10);
        let a = make_png(dir.path(), "a.png", 40, 30);
        let b = make_png(dir.path(), "b.png", 40, 30);
        let c = make_png(dir.path(), "c.png", 40, 30);
        for p in [&a, &b, &c] {
            loader.get(p);
        }
        assert_eq!(std::fs::read_dir(&cache).unwrap().count(), 3);

        loader.sweep(&[a, b]);
        assert_eq!(std::fs::read_dir(&cache).unwrap().count(), 2);
    }

    #[test]
    fn lru_evicts_oldest() {
        let dir = tempfile::tempdir().unwrap();
        let loader = ThumbLoader::with_config(dir.path().join("cache"), 24, 12, 2);
        let a = make_png(dir.path(), "a.png", 40, 30);
        let b = make_png(dir.path(), "b.png", 40, 30);
        let c = make_png(dir.path(), "c.png", 40, 30);
        loader.get(&a);
        loader.get(&b);
        assert_eq!(loader.mem_len(), 2);
        loader.get(&c);
        assert_eq!(loader.mem_len(), 2); // o mais velho (a) foi expulso
    }

    /// JPEG mínimo com APP1/Exif (IFD0 LE ou BE, Orientation=6).
    fn fake_jpeg(little: bool) -> Vec<u8> {
        let u16b = |v: u16| {
            if little {
                v.to_le_bytes()
            } else {
                v.to_be_bytes()
            }
        };
        let u32b = |v: u32| {
            if little {
                v.to_le_bytes()
            } else {
                v.to_be_bytes()
            }
        };
        let mut tiff = Vec::new();
        tiff.extend_from_slice(if little { b"II" } else { b"MM" });
        tiff.extend_from_slice(&u16b(42));
        tiff.extend_from_slice(&u32b(8)); // IFD0 em 8
        tiff.extend_from_slice(&u16b(1)); // 1 entry
        // entry: tag 0x0112 (Orientation), fmt SHORT(3), comp 1, valor 6
        // — o SHORT ocupa os 2 primeiros bytes do campo de valor.
        tiff.extend_from_slice(&u16b(0x0112));
        tiff.extend_from_slice(&u16b(3));
        tiff.extend_from_slice(&u32b(1));
        tiff.extend_from_slice(&u16b(6));
        tiff.extend_from_slice(&[0x00; 4]); // padding do campo de valor
        tiff.extend_from_slice(&u32b(0)); // próximo IFD = 0

        let mut jpeg = vec![0xFF, 0xD8]; // SOI
        jpeg.push(0xFF);
        jpeg.push(0xE1); // APP1
        let len = (2 + 6 + tiff.len()) as u16;
        jpeg.extend_from_slice(&len.to_be_bytes());
        jpeg.extend_from_slice(b"Exif\0\0");
        jpeg.extend_from_slice(&tiff);
        jpeg
    }

    #[test]
    fn exif_orientation_le_and_be() {
        let dir = tempfile::tempdir().unwrap();
        let le = dir.path().join("le.jpg");
        std::fs::write(&le, fake_jpeg(true)).unwrap();
        assert_eq!(jpeg_orientation(&le), Some(6));

        let be = dir.path().join("be.jpg");
        std::fs::write(&be, fake_jpeg(false)).unwrap();
        assert_eq!(jpeg_orientation(&be), Some(6));

        // Sem APP1 → None (decode sem rotação).
        let plain = dir.path().join("plain.jpg");
        std::fs::write(&plain, [0xFF, 0xD8, 0xFF, 0xD9]).unwrap();
        assert_eq!(jpeg_orientation(&plain), None);
    }
}
