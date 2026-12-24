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

## wallpaper-slideshow 4.0

Slideshow de wallpapers para GNOME/Pop!_OS (gsettings + systemd timer) e
Windows (`SystemParametersInfo` + registry + schtasks), sem extensão do
shell. Mesmos `config.json`/`state.json` da série 2.x/3.0 (migração
automática), CLI com `--json`, GUI em Iced (pt/en por locale).

### Instalar

| Alvo | Artefato |
| --- | --- |
| Linux (deb) | `wallpaper-slideshow_4.0.0-1_amd64.deb` → `sudo apt install ./...deb` |
| Linux (tar) | `wallpaper-slideshow-x86_64-unknown-linux-gnu.tar.xz` |
| Windows | `wallpaper-slideshow-x86_64-pc-windows-msvc.msi` |
| Qualquer um | `curl …/wallpaper-slideshow-installer.sh \| sh` (ou `.ps1`) |

O release é gerado pela tag: `git tag v4.0.0 && git push --tags` →
cargo-dist (zip/msi/tar.xz/installers) + job do .deb no `release.yml`.

### Teste de campo (Windows)

1. Instalar o `.msi`; abrir o PowerShell:
   - `wallpaper-slideshow --version` → `4.0.0`
   - `wallpaper-slideshow set-dir C:\Users\<você>\Pictures\wallpapers`
   - `wallpaper-slideshow status --json` → `dir`, `mode`, `timer`
   - `wallpaper-slideshow apply` → troca o wallpaper (SPI) e grava
     `state.json`; `list --json` conta as imagens
   - `wallpaper-slideshow set-mode sequential` + `apply` → próxima da
     lista; `set-mode random` + `apply` → embaralhada (não repete a atual)
   - `wallpaper-slideshow enable` / `disable` → `schtasks /query` mostra
     o task `WallpaperSlideshow`
   - `wallpaper-slideshow set-interval 30 min` → jitter de ±3 min no task
   - `wallpaper-slideshow gui` → galeria + sidebar; trocar agora, modo,
     toggler, stepper de intervalo, pasta (IFileDialog), migrar de 2.x
2. Deixar o timer rodar um ciclo e confirmar a troca sozinha.
3. Locale: `chcp`/idioma do sistema em inglês → UI em inglês; pt-BR → pt.

### Desenvolvimento

```bash
cargo test --workspace        # 60 testes (integration tests são cfg(unix))
cargo clippy --workspace --all-targets
cargo deb -p wallpaper-slideshow          # .deb (cargo-deb)
dist build / dist plan                    # artefatos cargo-dist
cargo check -p ws-core -p wallpaper-slideshow -p ws-gui \
  --target x86_64-pc-windows-gnu          # cross-check Windows
```

O `window-server` (bin do ws-gui, fora do release) sobe janelas controladas
por HTTP (porta `PASEO_WINDOW_PORT`, default 7700) — usado pelo Paseo pra
dirigir a GUI em X11; testes: `cargo test -p ws-gui` (precisa de display).