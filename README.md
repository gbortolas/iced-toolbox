# iced-toolbox

Coleção de utilitários desktop em **Rust + Iced** — a sucessora da série
gtk-toolbox. Hoje: **wallpaper-slideshow** (migrado de GTK4/Python para
Rust + Iced 0.14, com alvos Linux e Windows).

Estrutura: um workspace por projeto, em `crates/`:

- `crates/core` — o cérebro: config, estado, escolha de imagem, backends de
  wallpaper e de timer. Biblioteca pura, testável por env.
- `crates/cli` — o binário `wallpaper-slideshow`: subcomandos do CLI + `gui`.
- `crates/gui` — a cara em Iced: galeria, sidebar, toasts, i18n.

```bash
cargo build --release
./target/release/wallpaper-slideshow gui
cargo test
```