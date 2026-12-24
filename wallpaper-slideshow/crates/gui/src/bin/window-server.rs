//! Servidor de janelas do Paseo pro wallpaper-slideshow.
//!
//! O crate `window-server` traz o genérico (probe X11 + HTTP + EWMH +
//! modo filho `--window`); aqui só a cara do app: cada janela é um
//! `ws_gui::run_with` no main thread do filho, publicando o snapshot do
//! painel no stdout.

fn main() {
    window_server::serve(
        window_server::Config {
            default_title: "Wallpaper Slideshow".into(),
            default_size: (1200, 780),
        },
        |title, size, decorations| match ws_gui::run_with(
            &title,
            size,
            decorations,
            window_server::publish_stdout,
        ) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("window-server: janela «{title}» saiu: {e:?}");
                1
            }
        },
    );
}
