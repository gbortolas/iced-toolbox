//! ws-gui — a cara do slideshow em Iced (port da UI GTK4/libadwaita).
//!
//! Layout alvo (docs/screenshot-3.0.png): galeria de thumbnails à
//! esquerda, sidebar com preview grande + preferências à direita.
//!
//! Zero lógica própria: toda decisão (escolha, sequência, timer,
//! wallpaper) vive no `ws-core` — a UI só lê `status`/`list` e chama as
//! ações (T08). Textos em pt (o i18n pt/en vem com o T08/T09).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use iced::border;
use iced::widget::container;
use iced::widget::image::Handle;
use iced::widget::{Button, Column, Container, Image, Row, Scrollable, Text, Toggler, button};
use iced::{
    Background, Border, Center, Color, ContentFit, Element, Fill, Padding, Shadow, Size, Task,
    Theme,
};
use serde_json::{Value, json};

use ws_core::{
    config::{self, Mode},
    images,
    paths::{self, Paths},
    status,
};

mod thumbs;
use thumbs::{CHUNK, ThumbLoader};

// ---------------------------------------------------------------- janela

/// Abre a janela. Chamado pelo subcomando `gui` do CLI.
pub fn run() -> iced::Result {
    iced::application(App::new, App::update, App::view)
        .title("Wallpaper Slideshow")
        .window_size(Size::new(1020.0, 720.0))
        .run()
}

/// Abre a janela sob controle do window-server: o observer recebe o
/// snapshot do painel depois de cada update (o servidor o publica no
/// `GET /`). O title precisa ser único por processo-servidor — é como o
/// probe X11 casa janela ↔ entrada do painel.
pub fn run_with(
    title: &str,
    size: (u32, u32),
    decorations: bool,
    observer: impl Fn(&Value) + Send + 'static,
) -> iced::Result {
    let title = title.to_string();
    iced::application(
        App::new,
        move |state: &mut App, msg: Message| {
            let task = App::update(state, msg);
            observer(&state.panel());
            task
        },
        App::view,
    )
    .title(move |_: &App| title.clone())
    .window(iced::window::Settings {
        size: Size::new(size.0 as f32, size.1 as f32),
        decorations,
        ..Default::default()
    })
    .run()
}

// ---------------------------------------------------------------- messages

#[derive(Debug, Clone)]
pub enum Message {
    /// Status carregado (do core).
    StatusLoaded(Value),
    /// Lista de imagens carregada.
    ListLoaded(Vec<ImageRow>),
    /// Clique numa thumbnail → aplica (T08).
    ThumbClicked(PathBuf),
    /// Botão "Trocar agora" → pick + apply (T08).
    SwitchNow,
    /// Modo trocado → set-mode (T08).
    ModeChanged(Mode),
    /// Switch de troca automática → enable/disable (T08).
    ToggleTimer(bool),
    /// Intervalo aplicado → set-interval (T08).
    IntervalApplied,
    /// Recarrega status + lista (menu ⟳ / após ação).
    Reload,
    /// Thumbs decodificados (chunks de CHUNK por task).
    ThumbsReady(Vec<(PathBuf, Option<Handle>)>),
    /// Fecha o toast.
    DismissToast,
}

/// Estado do thumb de uma imagem na galeria.
#[derive(Clone)]
enum ThumbSlot {
    /// Pedido em voo (decode em task).
    Loading,
    Ready(Handle),
    /// Fonte sumiu/estranha: card vazio, sem retry.
    Failed,
}

/// Uma imagem da galeria.
#[derive(Debug, Clone)]
pub struct ImageRow {
    pub path: PathBuf,
    pub name: String,
    pub is_current: bool,
}

// ---------------------------------------------------------------- app

pub struct App {
    paths: Paths,
    // status
    dir: PathBuf,
    image_count: usize,
    mode: Mode,
    interval_value: u32,
    interval_unit: String,
    timer_enabled: bool,
    timer_active: bool,
    timer_next: Option<String>,
    current: Option<PathBuf>,
    current_name: Option<String>,
    next: Option<PathBuf>,
    // galeria
    images: Vec<ImageRow>,
    loader: Arc<ThumbLoader>,
    thumbs: HashMap<PathBuf, ThumbSlot>,
    // toast
    toast: Option<String>,
}

impl App {
    fn new() -> (App, Task<Message>) {
        let paths = Paths::from_env();
        let mut app = App {
            paths: paths.clone(),
            dir: config::default_config().dir,
            image_count: 0,
            mode: Mode::Shuffle,
            interval_value: 30,
            interval_unit: "min".to_string(),
            timer_enabled: false,
            timer_active: false,
            timer_next: None,
            current: None,
            current_name: None,
            next: None,
            images: Vec::new(),
            loader: Arc::new(ThumbLoader::new()),
            thumbs: HashMap::new(),
            toast: None,
        };
        // Carga inicial síncrona (status + lista são baratos; o
        // lazy-load das thumbnails vem no T07). O Task::done dispara o
        // primeiro update — é ele que publica o painel no window-server.
        let st = status::build_status(&paths);
        app.apply_status(&st);
        app.images = rows_for(&paths);
        (app, Task::done(Message::Reload))
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::StatusLoaded(v) => {
                self.apply_status(&v);
                Task::none()
            }
            Message::ListLoaded(rows) => {
                self.images = rows;
                self.thumb_tasks()
            }
            Message::ThumbClicked(path) => {
                // T08: pick + set_wallpaper + save_state.
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default();
                self.toast = Some(format!("aplicando {name}…"));
                self.reload_task()
            }
            Message::SwitchNow => {
                // T08: pick_image + set_wallpaper + save_state.
                self.toast = Some("trocando…".to_string());
                self.reload_task()
            }
            Message::ModeChanged(mode) => {
                self.mode = mode;
                // T08: config::save_config com o modo novo.
                self.reload_task()
            }
            Message::ToggleTimer(on) => {
                self.timer_enabled = on;
                // T08: timer backend enable/disable.
                self.reload_task()
            }
            Message::IntervalApplied => {
                // T08: set-interval (valor + unidade + jitter).
                self.toast = Some("intervalo aplicado".to_string());
                self.reload_task()
            }
            Message::Reload => self.reload_task(),
            Message::ThumbsReady(items) => {
                for (path, handle) in items {
                    let slot = match handle {
                        Some(h) => ThumbSlot::Ready(h),
                        None => ThumbSlot::Failed,
                    };
                    self.thumbs.insert(path, slot);
                }
                Task::none()
            }
            Message::DismissToast => {
                self.toast = None;
                Task::none()
            }
        }
    }

    fn apply_status(&mut self, st: &Value) {
        self.dir = st["dir"]
            .as_str()
            .map(PathBuf::from)
            .unwrap_or(self.dir.clone());
        self.image_count = st["image_count"].as_u64().unwrap_or(0) as usize;
        self.current = st["current"].as_str().map(PathBuf::from);
        self.current_name = st["current_name"].as_str().map(|s| s.to_string());
        self.next = st["next"].as_str().map(PathBuf::from);
        self.mode = Mode::parse(st["mode"].as_str().unwrap_or("shuffle")).unwrap_or(Mode::Shuffle);
        self.interval_value = st["interval"]["value"].as_u64().unwrap_or(30) as u32;
        self.interval_unit = st["interval"]["unit"].as_str().unwrap_or("min").to_string();
        self.timer_enabled = st["timer"]["enabled"].as_bool().unwrap_or(false);
        self.timer_active = st["timer"]["active"].as_bool().unwrap_or(false);
        self.timer_next = st["timer"]["next_elapse"].as_str().map(|s| s.to_string());
    }

    /// Recarrega status + lista (assíncrono, em duas tasks). O task da
    /// lista também faz o sweep do cache de thumbs.
    fn reload_task(&self) -> Task<Message> {
        let paths_a = self.paths.clone();
        let paths_b = self.paths.clone();
        let loader = Arc::clone(&self.loader);
        Task::batch([
            Task::perform(
                async move { status::build_status(&paths_a) },
                Message::StatusLoaded,
            ),
            Task::perform(
                async move {
                    let rows = rows_for(&paths_b);
                    let paths: Vec<PathBuf> = rows.iter().map(|r| r.path.clone()).collect();
                    loader.sweep(&paths);
                    rows
                },
                Message::ListLoaded,
            ),
        ])
    }

    /// Pede os thumbs que faltam: chunks de `CHUNK` paths por task
    /// (≈ os 8 workers do GTK). Paths já pedidos/prontos não voltam.
    fn thumb_tasks(&mut self) -> Task<Message> {
        let missing: Vec<PathBuf> = self
            .images
            .iter()
            .filter(|i| !self.thumbs.contains_key(&i.path))
            .map(|i| i.path.clone())
            .collect();
        if missing.is_empty() {
            return Task::none();
        }
        for p in &missing {
            self.thumbs.insert(p.clone(), ThumbSlot::Loading);
        }
        let tasks = missing
            .chunks(CHUNK)
            .map(|chunk| {
                let loader = Arc::clone(&self.loader);
                let chunk = chunk.to_vec();
                Task::perform(
                    async move {
                        chunk
                            .into_iter()
                            .map(|p| {
                                let h = loader.get(&p);
                                (p, h)
                            })
                            .collect::<Vec<_>>()
                    },
                    Message::ThumbsReady,
                )
            })
            .collect::<Vec<_>>();
        Task::batch(tasks)
    }

    /// Estado vivo pro painel do window-server (vai em `state` no GET /).
    fn panel(&self) -> Value {
        json!({
            "version": ws_core::VERSION,
            "dir": self.dir.display().to_string(),
            "mode": self.mode.as_str(),
            "image_count": self.image_count,
            "current": self.current.as_ref().map(|p| p.display().to_string()),
            "current_name": self.current_name,
            "interval": {"value": self.interval_value, "unit": self.interval_unit},
            "timer": {
                "enabled": self.timer_enabled,
                "active": self.timer_active,
                "next_elapse": self.timer_next,
            },
        })
    }

    // ---------------------------------------------------------------- view

    fn view(&self) -> Element<'_, Message> {
        let mut root = Column::new().push(self.header()).push(
            Row::new()
                .push(self.gallery())
                .push(self.sidebar())
                .height(Fill),
        );
        if let Some(toast) = self.toast.as_deref() {
            root = root.push(toast_bar(toast));
        }
        root.into()
    }

    fn header(&self) -> Element<'_, Message> {
        let subtitle = format!(
            "{} {} · {}",
            self.image_count,
            plural_imagem(self.image_count),
            mode_label(self.mode),
        );

        Row::new()
            .push(
                Column::new()
                    .push(Text::new("Wallpaper Slideshow").size(17))
                    .push(Text::new(subtitle).size(12))
                    .spacing(1),
            )
            .push(Row::new().width(Fill))
            .push(
                Button::new("⟳ recarregar")
                    .on_press(Message::Reload)
                    .padding([4.0, 10.0])
                    .style(flat_button),
            )
            .padding([10.0, 14.0])
            .align_y(Center)
            .into()
    }

    fn gallery(&self) -> Element<'_, Message> {
        let mut top = Row::new().push(
            Text::new(format!(
                "{} {}",
                self.image_count,
                plural_imagem(self.image_count),
            ))
            .size(16),
        );
        if let Some(n) = self.next.as_ref() {
            top = top.push(
                Text::new(format!(
                    "próxima: {}",
                    n.file_name()
                        .map(|f| f.to_string_lossy())
                        .unwrap_or_default()
                ))
                .size(12),
            );
        }
        let top = top
            .push(Row::new().width(Fill))
            .push(
                Button::new("Trocar agora")
                    .on_press(Message::SwitchNow)
                    .padding([4.0, 12.0])
                    .style(suggested_button),
            )
            .spacing(8)
            .padding(Padding {
                top: 12.0,
                right: 16.0,
                bottom: 8.0,
                left: 12.0,
            })
            .align_y(Center);

        let content: Element<Message> = if self.images.is_empty() {
            Container::new(
                Column::new()
                    .push(Text::new("Nenhuma imagem").size(18))
                    .push(Text::new("A pasta escolhida não tem imagens.").size(13))
                    .spacing(8)
                    .align_x(Center),
            )
            .width(Fill)
            .height(Fill)
            .center_x(Fill)
            .center_y(Fill)
            .into()
        } else {
            // Grid simples: rows de N thumbnails (o FlowBox do GTK).
            let cols = 4;
            let rows: Vec<Element<Message>> = self
                .images
                .chunks(cols)
                .map(|chunk| {
                    Row::with_children(chunk.iter().map(|img| self.thumb(img)).collect::<Vec<_>>())
                        .spacing(12)
                        .into()
                })
                .collect();
            Scrollable::new(Column::new().extend(rows).spacing(12).padding(Padding {
                top: 0.0,
                right: 16.0,
                bottom: 14.0,
                left: 16.0,
            }))
            .height(Fill)
            .into()
        };

        Column::new()
            .push(top)
            .push(content)
            .width(Fill)
            .spacing(0)
            .into()
    }

    /// Card de thumbnail: 168×100, imagem em cover, badge "● no desktop"
    /// quando é a atual. (T07: ThumbLoader com cache em disco.)
    fn thumb(&self, img: &ImageRow) -> Element<'_, Message> {
        let picture: Element<Message> = match self.thumbs.get(&img.path) {
            Some(ThumbSlot::Ready(h)) => Image::new(h.clone())
                .content_fit(ContentFit::Cover)
                .width(168)
                .height(100)
                .into(),
            _ => Container::new(Text::new(img.name.clone()).size(9))
                .width(168)
                .height(100)
                .center_x(Fill)
                .center_y(Fill)
                .into(),
        };

        let card: Element<Message> = if img.is_current {
            Column::new()
                .push(Container::new(picture).style(|_: &Theme| container::Style {
                    background: Some(Background::Color(card_bg())),
                    border: Border::default().rounded(border::radius(10.0)),
                    ..Default::default()
                }))
                .push(
                    Container::new(Text::new("● no desktop").size(9).color(Color::WHITE))
                        .padding([2.0, 8.0])
                        .style(|_: &Theme| container::Style {
                            background: Some(Background::Color(accent())),
                            border: Border::default().rounded(pill()),
                            ..Default::default()
                        }),
                )
                .spacing(3.0)
                .align_x(Center)
                .into()
        } else {
            Container::new(picture)
                .style(|_: &Theme| container::Style {
                    background: Some(Background::Color(card_bg())),
                    border: Border::default().rounded(border::radius(10.0)),
                    ..Default::default()
                })
                .into()
        };

        Button::new(card)
            .padding(0)
            .style(flat_button)
            .on_press(Message::ThumbClicked(img.path.clone()))
            .into()
    }

    fn sidebar(&self) -> Element<'_, Message> {
        // Preview grande do wallpaper atual (cover, 190px).
        let preview: Element<Message> = match self.current.as_ref() {
            Some(p) if p.exists() => Image::new(Handle::from_path(p))
                .content_fit(ContentFit::Cover)
                .width(Fill)
                .height(190)
                .into(),
            _ => Container::new("").width(Fill).height(190).into(),
        };
        let preview = Container::new(preview)
            .width(Fill)
            .height(190)
            .style(|_: &Theme| container::Style {
                background: Some(Background::Color(card_bg())),
                border: Border::default().rounded(border::radius(14.0)),
                ..Default::default()
            });

        // Chip com o nome do atual.
        let chip: Element<Message> = match self.current_name.as_deref() {
            Some(name) => Container::new(Text::new(name).size(11).color(Color::WHITE))
                .padding([3.0, 12.0])
                .style(|_: &Theme| container::Style {
                    background: Some(Background::Color(Color::from_rgba(0.0, 0.0, 0.0, 0.62))),
                    border: Border::default().rounded(pill()),
                    ..Default::default()
                })
                .into(),
            None => Container::new("").into(),
        };

        let folder_row = Row::new()
            .push(Text::new("Pasta").size(14))
            .push(Row::new().width(Fill))
            .push(Text::new(self.dir.display().to_string()).size(11))
            .padding([8.0, 0.0])
            .align_y(Center);

        let interval_row = Row::new()
            .push(Text::new("Trocar a cada").size(14))
            .push(Row::new().width(Fill))
            .push(
                Text::new(format!(
                    "{} {}",
                    self.interval_value,
                    unit_label(&self.interval_unit, self.interval_value)
                ))
                .size(13),
            )
            .push(
                Button::new("aplicar")
                    .on_press(Message::IntervalApplied)
                    .padding([3.0, 8.0])
                    .style(flat_button),
            )
            .spacing(6.0)
            .padding([8.0, 0.0])
            .align_y(Center);

        let mode_row = Row::new()
            .push(Text::new("Modo").size(14))
            .push(Row::new().width(Fill))
            .push(
                Row::new()
                    .push(
                        Button::new("Aleatório")
                            .on_press(Message::ModeChanged(Mode::Shuffle))
                            .padding([4.0, 10.0])
                            .style(if self.mode == Mode::Shuffle {
                                suggested_button
                            } else {
                                flat_button
                            }),
                    )
                    .push(
                        Button::new("Sequencial")
                            .on_press(Message::ModeChanged(Mode::Sequential))
                            .padding([4.0, 10.0])
                            .style(if self.mode == Mode::Sequential {
                                suggested_button
                            } else {
                                flat_button
                            }),
                    )
                    .spacing(4.0),
            )
            .padding([8.0, 0.0])
            .align_y(Center);

        let timer_sub = {
            let mut s = String::from(if self.timer_active {
                "timer ativo"
            } else {
                "timer inativo"
            });
            if let Some(elapse) = self.timer_next.as_deref() {
                s = format!("{s} · {elapse}");
            }
            s
        };
        let timer_row = Row::new()
            .push(
                Column::new()
                    .push(Text::new("Troca automática").size(14))
                    .push(Text::new(timer_sub).size(11))
                    .spacing(2.0),
            )
            .push(Row::new().width(Fill))
            .push(Toggler::new(self.timer_enabled).on_toggle(Message::ToggleTimer))
            .padding([8.0, 0.0])
            .align_y(Center);

        Scrollable::new(
            Column::new()
                .push(preview)
                .push(chip)
                .push(Text::new("Configuração").size(12))
                .push(folder_row)
                .push(interval_row)
                .push(mode_row)
                .push(timer_row)
                .spacing(6.0)
                .padding(14.0),
        )
        .width(360)
        .into()
    }
}

// ---------------------------------------------------------------- helpers

fn plural_imagem(n: usize) -> &'static str {
    if n == 1 { "imagem" } else { "imagens" }
}

fn mode_label(mode: Mode) -> &'static str {
    match mode {
        Mode::Shuffle => "Aleatório",
        Mode::Sequential => "Sequencial",
    }
}

fn unit_label(unit: &str, value: u32) -> &str {
    match (unit, value) {
        ("s", 1) => "segundo",
        ("s", _) => "segundos",
        ("min", 1) => "minuto",
        ("min", _) => "minutos",
        ("h", 1) => "hora",
        ("h", _) => "horas",
        _ => unit,
    }
}

/// Carrega a lista do core com o badge do atual (carga inicial e reload).
fn rows_for(paths: &Paths) -> Vec<ImageRow> {
    let cfg = config::load_config(paths);
    let current = status::current_wallpaper();
    images::list_images(&cfg.dir)
        .into_iter()
        .map(|p| ImageRow {
            name: p
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default(),
            is_current: current
                .as_ref()
                .is_some_and(|c| paths::absolute(&p) == paths::absolute(c)),
            path: p,
        })
        .collect()
}

fn toast_bar(toast: &str) -> Element<'static, Message> {
    Row::new()
        .push(Text::new(toast.to_string()).size(12))
        .push(Row::new().width(Fill))
        .push(
            Button::new("✕")
                .on_press(Message::DismissToast)
                .padding([2.0, 8.0])
                .style(flat_button),
        )
        .padding([6.0, 14.0])
        .align_y(Center)
        .into()
}

// ---------------------------------------------------------------- styles

/// Fundo do card (thumbnail/preview) — cinza translúcido, funciona em
/// tema claro e escuro (o GTK usava alpha(currentColor, 0.06)).
fn card_bg() -> Color {
    Color::from_rgba(0.5, 0.5, 0.5, 0.12)
}

/// Cor de destaque (badge "no desktop").
fn accent() -> Color {
    Color::from_rgb(0.22, 0.52, 0.9)
}

/// Pill (badge/chip): raio gigante em tudo.
fn pill() -> border::Radius {
    border::Radius {
        top_left: 999.0,
        top_right: 999.0,
        bottom_right: 999.0,
        bottom_left: 999.0,
    }
}

/// Botão "invisível": sem fundo nem borda, herda a cor do texto do tema
/// (thumbnails, recarregar, aplicar, ✕, modo inativo).
fn flat_button(theme: &Theme, _status: button::Status) -> button::Style {
    button::Style {
        background: None,
        text_color: theme.palette().text,
        border: Border::default(),
        shadow: Shadow::default(),
        snap: false,
    }
}

/// Botão sugerido: fundo accent, texto branco ("Trocar agora", modo ativo).
fn suggested_button(theme: &Theme, _status: button::Status) -> button::Style {
    button::Style {
        background: Some(Background::Color(theme.palette().primary)),
        text_color: Color::WHITE,
        border: Border::default(),
        shadow: Shadow::default(),
        snap: false,
    }
}
