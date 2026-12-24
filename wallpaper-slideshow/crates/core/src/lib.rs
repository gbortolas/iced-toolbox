//! ws-core — o cérebro do slideshow (port Rust do CLI Python 3.0).
//!
//! Toda a lógica vive aqui: config, estado, escolha de imagem, URI do
//! wallpaper e (nos próximos tickets) timer e plataforma. A GUI é só uma
//! cara; o CLI é outra. Ambos conversam com esta biblioteca.
//!
//! Testabilidade: nada lê o ambiente diretamente — quem chama entrega um
//! [`paths::Paths`], e os testes injetam um diretório temporário.

pub mod config;
pub mod images;
pub mod migrate;
pub mod paths;
pub mod pick;
pub mod state;
pub mod status;
pub mod timer;
pub mod uri;
pub mod wallpaper;

/// Versão do app (a do pacote .deb/.msi acompanha).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
