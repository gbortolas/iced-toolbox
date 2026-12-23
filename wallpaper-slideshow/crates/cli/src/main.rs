//! wallpaper-slideshow — o binário único: cérebro (core) + cara (gui).
//!
//! Subcomandos (surface completa no T05): `apply`, `set`, `status`, `list`,
//! `set-dir`, `set-mode`, `set-interval`, `enable`, `disable`, `migrate`,
//! `version` e `gui`.

use std::process::ExitCode;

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

fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.cmd {
        Cmd::Gui => match ws_gui::run() {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("gui: {err}");
                ExitCode::FAILURE
            }
        },
        Cmd::Version => {
            println!("{}", ws_core::VERSION);
            ExitCode::SUCCESS
        }
    }
}
