//! ws-core — o cérebro do slideshow (port Rust do CLI Python 3.0).
//!
//! Toda a lógica vive aqui: config, estado, escolha de imagem, timer e
//! wallpaper. A GUI é só uma cara; o CLI é outra. Ambos conversam com esta
//! biblioteca.

/// Versão do app (a do pacote .deb/.msi acompanha).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
