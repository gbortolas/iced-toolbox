//! i18n — catálogo embutido (en → pt), igual ao da UI GTK: as chaves
//! vivem em inglês e só viram pt quando LC_ALL/LC_MESSAGES/LANG começa
//! com `pt`. A linguagem é fixa por processo (env não muda no meio de
//! uma run), então o resultado fica num OnceLock.
//!
//! Chave = a string em inglês (ou a que vale nas duas línguas); o
//! catálogo só traz as entradas que diferem.

use std::sync::OnceLock;

const CATALOG: &[(&str, &str)] = &[
    // Nav / páginas
    ("Overview", "Geral"),
    ("Memory", "Memória"),
    ("Network", "Rede"),
    ("Disks", "Discos"),
    ("Temperatures", "Temperaturas"),
    ("Processes", "Processos"),
    ("Cores", "Núcleos"),
    // Títulos de card (maiúsculas como no GTK)
    ("MEMORY", "MEMÓRIA"),
    ("NETWORK", "REDE"),
    ("DISKS", "DISCOS"),
    ("TEMPERATURES", "TEMPERATURAS"),
    // Geral
    ("since boot", "desde o boot"),
    ("of {} GiB", "de {} GiB"),
    ("of {} GiB · {} available", "de {} GiB · {} disponível"),
    // Vazio / ausente
    ("— no interfaces", "— sem interfaces"),
    ("— no mounts", "— sem mounts"),
    ("— no sensors", "— nenhum sensor"),
    (
        "no supported GPU (nvidia-smi / amdgpu)",
        "nenhuma GPU suportada (nvidia-smi / amdgpu)",
    ),
    ("reading /proc and /sys …", "lendo /proc e /sys …"),
    // CPU / memória / rede
    ("average frequency", "frequência média"),
    ("power", "potência"),
    // Processos — toolbar
    ("search processes…", "buscar processo…"),
    ("List", "Lista"),
    ("Tree", "Árvore"),
    ("collapse all", "recolher tudo"),
    ("expand all", "expandir tudo"),
    ("{} processes", "{} processos"),
    // Processos — colunas e ordenação
    ("USER", "USUÁRIO"),
    ("NAME", "NOME"),
    ("Name", "Nome"),
    // Processos — kill
    ("kill process?", "matar processo?"),
    ("Cancel", "Cancelar"),
    ("Kill", "Matar"),
    ("Kill (TERM)", "Matar (TERM)"),
    ("Kill (-9)", "Matar (-9)"),
    ("sig{} sent to {} ({})", "sig{} enviado a {} ({})"),
    ("failed for {}: {}", "falha em {}: {}"),
    ("process {} is gone", "processo {} não existe (mais?)"),
    // Processos — drawer
    ("STATE", "ESTADO"),
    ("START", "INÍCIO"),
];

/// Locale do processo: `LC_ALL` → `LC_MESSAGES` → `LANG` (mesma ordem
/// do gettext).
fn lang() -> &'static str {
    static LANG: OnceLock<String> = OnceLock::new();
    LANG.get_or_init(|| {
        std::env::var("LC_ALL")
            .or_else(|_| std::env::var("LC_MESSAGES"))
            .or_else(|_| std::env::var("LANG"))
            .unwrap_or_default()
    })
}

/// `true` quando o locale começa com `pt`.
fn is_pt() -> bool {
    static PT: OnceLock<bool> = OnceLock::new();
    *PT.get_or_init(|| lang().starts_with("pt"))
}

/// Traduz uma chave: o pt do catálogo quando o locale é pt, senão a
/// própria chave. `translate` fica separado pro teste não depender do
/// env (OnceLock é fixo por processo).
fn translate(key: &'static str, pt: bool) -> &'static str {
    if pt {
        CATALOG
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| *v)
            .unwrap_or(key)
    } else {
        key
    }
}

/// Traduz uma chave do catálogo.
pub fn t(key: &'static str) -> &'static str {
    translate(key, is_pt())
}

/// `format!` com template do catálogo — o `format!` exige literal como
/// primeiro argumento, e a tradução só se sabe em runtime. Cada `{}`
/// do template consome um argumento, na ordem.
pub fn tf(tpl: &str, args: &[&dyn std::fmt::Display]) -> String {
    let mut out = String::new();
    let mut parts = tpl.split("{}");
    out.push_str(parts.next().unwrap_or(""));
    for a in args {
        match parts.next() {
            Some(rest) => {
                out.push_str(&a.to_string());
                out.push_str(rest);
            }
            // args demais: o template não tem placeholder pra eles
            None => break,
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{CATALOG, tf, translate};

    #[test]
    fn pt_locale_traduz() {
        assert_eq!(translate("Overview", true), "Geral");
        assert_eq!(translate("search processes…", true), "buscar processo…");
        assert_eq!(translate("USER", true), "USUÁRIO");
        assert_eq!(
            translate("sig{} sent to {} ({})", true),
            "sig{} enviado a {} ({})"
        );
    }

    #[test]
    fn en_locale_devolve_a_chave() {
        assert_eq!(translate("Overview", false), "Overview");
        assert_eq!(translate("USER", false), "USER");
    }

    #[test]
    fn chave_fora_do_catalogo_volta_como_veio() {
        assert_eq!(translate("System Monitor", true), "System Monitor");
        assert_eq!(translate("System Monitor", false), "System Monitor");
    }

    #[test]
    fn catalogo_sem_chaves_duplicadas() {
        let mut keys: Vec<&str> = CATALOG.iter().map(|(k, _)| *k).collect();
        let n = keys.len();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), n, "chave duplicada no catálogo");
    }

    #[test]
    fn tf_preenche_os_placeholders() {
        assert_eq!(
            tf("sig{} sent to {} ({})", &[&15, &"foo", &42]),
            "sig15 sent to foo (42)"
        );
        assert_eq!(tf("{} processes", &[&7]), "7 processes");
        // args a menos: o texto segue sem o placeholder órfão
        assert_eq!(tf("{} e {}", &[&1]), "1 e ");
        // sem placeholders: volta direto
        assert_eq!(tf("swap", &[&1]), "swap");
    }
}
