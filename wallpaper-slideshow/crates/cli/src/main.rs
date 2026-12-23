//! wallpaper-slideshow — o binário único: cérebro (core) + cara (gui).
//!
//! Subcomandos (surface completa no T05): `apply`, `set`, `status`, `list`,
//! `set-dir`, `set-mode`, `set-interval`, `enable`, `disable`, `migrate`,
//! `version` e `gui`.

use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(
    name = "wallpaper-slideshow",
    version = ws_core::VERSION,
    about = "Slideshow de wallpapers para GNOME/Pop!_OS e Windows, sem extensão do shell"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Abre a interface gráfica
    Gui,
    /// Imprime a versão
    Version,
}

fn main() {
    let cli = Cli::parse();
    let code = match cli.cmd {
        Cmd::Gui => ws_gui::run().unwrap_or_else(|err| {
            eprintln!("gui: {err}");
            1
        }),
        Cmd::Version => {
            println!("{}", ws_core::VERSION);
            0
        }
    };
    std::process::exit(code);
}