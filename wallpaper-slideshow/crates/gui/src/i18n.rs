//! i18n — catálogo embutido (en → pt), igual ao da UI GTK: as chaves
//! vivem em inglês e só viram pt quando LC_ALL/LC_MESSAGES/LANG começa
//! com `pt`. A linguagem é fixa por processo (env não muda no meio de
//! uma run), então o resultado fica num OnceLock.

use std::sync::OnceLock;

const CATALOG: &[(&str, &str)] = &[
    // Galeria
    ("image", "imagem"),
    ("images", "imagens"),
    ("next", "próxima"),
    ("switch now", "Trocar agora"),
    ("no images", "Nenhuma imagem"),
    (
        "no images hint",
        "A pasta escolhida não tem imagens (.jpg, .jpeg, .png, .webp).",
    ),
    ("on desktop", "no desktop"),
    // Sidebar — configurações
    ("settings", "Configuração"),
    ("folder", "Pasta"),
    ("change…", "Alterar…"),
    ("switch every", "Trocar a cada"),
    ("apply", "Aplicar"),
    ("mode", "Modo"),
    ("random", "Aleatório"),
    ("sequential", "Sequencial"),
    ("automatic switching", "Troca automática"),
    // Unidades (intervalo)
    ("second", "segundo"),
    ("seconds", "segundos"),
    ("minute", "minuto"),
    ("minutes", "minutos"),
    ("hour", "hora"),
    ("hours", "horas"),
    // Toasts
    ("applied", "Aplicado"),
    ("slideshow on", "Slideshow ativado"),
    ("slideshow off", "Slideshow desativado"),
    ("folder changed", "Pasta alterada"),
    ("timer active", "timer ativo"),
    ("timer inactive", "timer inativo"),
    // Header / diálogos
    ("reload", "Recarregar"),
    ("migrate from 2.x…", "Migrar de 2.x…"),
    ("about", "Sobre"),
    ("choose a folder…", "Escolher pasta…"),
    ("choose wallpaper folder", "Escolher pasta de wallpapers"),
    (
        "cli not found",
        "CLI wallpaper-slideshow não encontrado — instale o pacote 3.0.",
    ),
    (
        "wallpaper slideshow for gnome",
        "Slideshow de wallpapers para GNOME/Pop!_OS sem extensão do shell.",
    ),
];

/// Locale do processo: `LC_ALL` → `LC_MESSAGES` → `LANG` (mesma ordem
/// do GTK).
fn is_pt() -> bool {
    static PT: OnceLock<bool> = OnceLock::new();
    *PT.get_or_init(|| {
        let lang = std::env::var("LC_ALL")
            .ok()
            .or_else(|| std::env::var("LC_MESSAGES").ok())
            .or_else(|| std::env::var("LANG").ok())
            .unwrap_or_default();
        lang.starts_with("pt")
    })
}

/// Traduz uma chave: o pt do catálogo quando o locale é pt, senão a
/// própria chave (inglês).
pub fn t(key: &'static str) -> &'static str {
    if is_pt() {
        CATALOG
            .iter()
            .find(|(en, _)| *en == key)
            .map(|(_, pt)| *pt)
            .unwrap_or(key)
    } else {
        key
    }
}

/// Palavra da unidade do intervalo, no plural certo (1 segundo,
/// 2 segundos…). Unit desconhecida volta como veio.
pub fn unit_word(unit: &str, value: u32) -> String {
    let key = match (unit, value) {
        ("s", 1) => Some("second"),
        ("s", _) => Some("seconds"),
        ("min", 1) => Some("minute"),
        ("min", _) => Some("minutes"),
        ("h", 1) => Some("hour"),
        ("h", _) => Some("hours"),
        _ => None,
    };
    match key {
        Some(k) => t(k).to_string(),
        None => unit.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::{CATALOG, t, unit_word};

    #[test]
    fn catalog_keys_unique() {
        let mut keys: Vec<&str> = CATALOG.iter().map(|(k, _)| *k).collect();
        let n = keys.len();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), n, "chave duplicada no catálogo");
    }

    #[test]
    fn catalog_values_nonempty() {
        for (en, pt) in CATALOG {
            assert!(!en.is_empty() && !pt.is_empty(), "vazia em {en}");
        }
    }

    #[test]
    fn unknown_key_falls_through() {
        // Chave fora do catálogo volta como veio (em qualquer locale).
        assert_eq!(t("totally-unknown-key"), "totally-unknown-key");
    }

    #[test]
    fn unit_word_pluralizes() {
        // Em não-pt as palavras são as chaves; o plural é o contrato.
        let one = unit_word("s", 1);
        let many = unit_word("s", 3);
        assert_ne!(one, many);
        assert_eq!(unit_word("min", 1), unit_word("minute", 1));
        assert_eq!(unit_word("h", 2), unit_word("hours", 2));
        assert_eq!(unit_word("xyz", 5), "xyz");
    }
}
