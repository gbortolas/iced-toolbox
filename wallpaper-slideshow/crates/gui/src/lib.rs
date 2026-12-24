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

mod i18n;
use i18n::{t, unit_word};
mod thumbs;
use thumbs::{CHUNK, ThumbLoader};

// ---------------------------------------------------------------- janela

/// Abre a janela. Chamado pelo subcomando `gui` do CLI — passa pelo
/// `run_with` (sem observer) pra herdar o retry da corrida iced_winit.
pub fn run() -> iced::Result {
    run_with("Wallpaper Slideshow", (1020, 720), true, |_| {})
}

/// Abre a janela sob controle do window-server: o observer recebe o
/// snapshot do painel depois de cada update (o servidor o publica no
/// `GET /`). O title precisa ser único por processo-servidor — é como o
/// probe X11 casa janela ↔ entrada do painel.
///
/// Retry ×3 contra a corrida do iced_winit 0.14.1 na criação da janela:
/// um evento proxy que chega enquanto o compositor está sendo criado
/// reentra no `process_event`, a surface é configurada duas vezes e o
/// wgpu panic ("Invalid surface" em `Surface::configure`). Raro, mas
/// fatal — cada tentativa usa um runtime iced fresquinho. Vale pros
/// dois caminhos (subcomando `gui` e o modo filho do window-server).
pub fn run_with(
    title: &str,
    size: (u32, u32),
    decorations: bool,
    observer: impl Fn(&Value) + Send + Sync + 'static,
) -> iced::Result {
    // Arc: o closure do iced precisa ser 'static, e cada tentativa
    // precisa de uma cópia do observer.
    let observer = std::sync::Arc::new(observer);
    for attempt in 1..=3 {
        let title = title.to_string();
        let obs = std::sync::Arc::clone(&observer);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            iced::application(
                App::new,
                move |state: &mut App, msg: Message| {
                    let task = App::update(state, msg);
                    obs(&state.panel());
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
        }));
        match result {
            Ok(r) => return r,
            Err(_) if attempt < 3 => {
                eprintln!(
                    "ws-gui: janela caiu na criação (corrida iced_winit); \
                     tentando de novo ({attempt}/3)"
                );
            }
            // Terceira queda: re-panica com o payload original (o hook
            // já imprimiu o motivo).
            Err(payload) => std::panic::resume_unwind(payload),
        }
    }
    unreachable!()
}

// ---------------------------------------------------------------- messages

#[derive(Debug, Clone)]
pub enum Message {
    /// Status carregado (do core).
    StatusLoaded(Value),
    /// Lista de imagens carregada.
    ListLoaded(Vec<ImageRow>),
    /// Clique numa thumbnail → `set` (aplica aquela imagem).
    ThumbClicked(PathBuf),
    /// Botão "Trocar agora" → `apply` (pick + set).
    SwitchNow,
    /// Modo trocado → `set-mode`.
    ModeChanged(Mode),
    /// Switch de troca automática → `enable`/`disable`.
    ToggleTimer(bool),
    /// Stepper do intervalo (+/−).
    IntervalStep(i32),
    /// Unidade do intervalo trocada (s/min/h).
    IntervalUnit(String),
    /// Botão "aplicar" do intervalo → `set-interval`.
    IntervalApplied,
    /// Botão da pasta → diálogo de seleção.
    FolderClicked,
    /// Pasta escolhida no diálogo (None = cancelado) → `set-dir`.
    FolderPicked(Option<PathBuf>),
    /// Migrar de 2.x (header) → `migrate`.
    Migrate,
    /// Ação do CLI terminou (self-spawn do binário — mesmo padrão do
    /// `run_cli` da UI GTK).
    ActionDone {
        /// Mensagem do toast (sucesso, ou stderr do CLI).
        toast: String,
        /// Exit code == 0.
        ok: bool,
        /// O que recarregar depois.
        reload: Reload,
        /// `ToggleTimer` que falhou: o switch volta ao valor anterior.
        revert: Option<bool>,
    },
    /// Recarrega status + lista (⟳ / após ação).
    Reload,
    /// Thumbs decodificados (chunks de CHUNK por task).
    ThumbsReady(Vec<(PathBuf, Option<Handle>)>),
    /// Fecha o toast.
    DismissToast,
}

/// O que recarregar depois de uma ação: status leve (badges/labels,
/// galeria intacta) ou tudo (pasta mudou → galeria inteira).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Reload {
    Status,
    All,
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
                let args: Vec<String> = vec![
                    "set".into(),
                    path.to_string_lossy().into_owned(),
                    "--json".into(),
                ];
                Task::perform(
                    async move {
                        let (ok, text) = cli_apply(&args);
                        Message::ActionDone {
                            toast: text,
                            ok,
                            reload: Reload::Status,
                            revert: None,
                        }
                    },
                    |m| m,
                )
            }
            Message::SwitchNow => {
                let args: Vec<String> = vec!["apply".into(), "--json".into()];
                Task::perform(
                    async move {
                        let (ok, text) = cli_apply(&args);
                        Message::ActionDone {
                            toast: text,
                            ok,
                            reload: Reload::Status,
                            revert: None,
                        }
                    },
                    |m| m,
                )
            }
            Message::ModeChanged(mode) => {
                self.mode = mode;
                let label = mode_label(mode);
                let args: Vec<String> = vec!["set-mode".into(), mode.as_str().to_string()];
                Task::perform(
                    async move {
                        let (ok, text) = cli_run(&args);
                        let toast = if ok {
                            format!("{}: {label}", t("mode"))
                        } else {
                            text
                        };
                        Message::ActionDone {
                            toast,
                            ok,
                            reload: Reload::Status,
                            revert: None,
                        }
                    },
                    |m| m,
                )
            }
            Message::ToggleTimer(on) => {
                self.timer_enabled = on;
                let cmd = if on { "enable" } else { "disable" };
                let toast = if on {
                    t("slideshow on").to_string()
                } else {
                    t("slideshow off").to_string()
                };
                Task::perform(
                    async move {
                        let (ok, text) = cli_run(&[cmd.to_string()]);
                        Message::ActionDone {
                            toast: if ok { toast } else { text },
                            ok,
                            reload: Reload::Status,
                            // Falhou: o switch volta ao estado anterior.
                            revert: Some(!on),
                        }
                    },
                    |m| m,
                )
            }
            Message::IntervalStep(delta) => {
                self.interval_value =
                    (i64::from(self.interval_value) + i64::from(delta)).clamp(1, 9999) as u32;
                Task::none()
            }
            Message::IntervalUnit(unit) => {
                self.interval_unit = unit;
                Task::none()
            }
            Message::IntervalApplied => {
                let value = self.interval_value;
                let args: Vec<String> = vec![
                    "set-interval".into(),
                    value.to_string(),
                    self.interval_unit.clone(),
                ];
                Task::perform(
                    async move {
                        let (ok, text) = cli_run(&args);
                        let toast = if ok {
                            format!(
                                "{} {} {}",
                                t("switch every"),
                                value,
                                unit_word(&args[2], value)
                            )
                        } else {
                            text
                        };
                        Message::ActionDone {
                            toast,
                            ok,
                            reload: Reload::Status,
                            revert: None,
                        }
                    },
                    |m| m,
                )
            }
            Message::FolderClicked => {
                let dir = self.dir.clone();
                Task::perform(async move { pick_folder(&dir) }, Message::FolderPicked)
            }
            Message::FolderPicked(Some(path)) => {
                let args: Vec<String> = vec!["set-dir".into(), path.to_string_lossy().into_owned()];
                Task::perform(
                    async move {
                        let (ok, text) = cli_run(&args);
                        let toast = if ok {
                            t("folder changed").to_string()
                        } else {
                            text
                        };
                        Message::ActionDone {
                            toast,
                            ok,
                            // Pasta nova: galeria inteira muda.
                            reload: Reload::All,
                            revert: None,
                        }
                    },
                    |m| m,
                )
            }
            Message::FolderPicked(None) => Task::none(),
            Message::Migrate => Task::perform(
                async move {
                    let (ok, text) = cli_run(&["migrate".to_string()]);
                    let first = text.lines().next().unwrap_or("migrate ok");
                    Message::ActionDone {
                        toast: first.to_string(),
                        ok,
                        reload: Reload::All,
                        revert: None,
                    }
                },
                |m| m,
            ),
            Message::ActionDone {
                toast,
                ok,
                reload,
                revert,
            } => {
                if let Some(prev) = revert.filter(|_| !ok) {
                    self.timer_enabled = prev;
                }
                self.toast = Some(toast);
                match reload {
                    Reload::Status => self.status_task(),
                    Reload::All => self.reload_task(),
                }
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

    /// Recarrega só o status (badges/labels; galeria intacta).
    fn status_task(&self) -> Task<Message> {
        let paths = self.paths.clone();
        Task::perform(
            async move { status::build_status(&paths) },
            Message::StatusLoaded,
        )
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
                Button::new(t("migrate from 2.x…"))
                    .on_press(Message::Migrate)
                    .padding([4.0, 10.0])
                    .style(flat_button),
            )
            .push(
                Button::new(Text::new(format!("⟳ {}", t("reload"))))
                    .on_press(Message::Reload)
                    .padding([4.0, 10.0])
                    .style(flat_button),
            )
            .spacing(6.0)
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
                    "{}: {}",
                    t("next"),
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
                Button::new(t("switch now"))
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
                    .push(Text::new(t("no images")).size(18))
                    .push(Text::new(t("no images hint")).size(13))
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
                    Container::new(
                        Text::new(format!("● {}", t("on desktop")))
                            .size(9)
                            .color(Color::WHITE),
                    )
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
            .push(Text::new(t("folder")).size(14))
            .push(Row::new().width(Fill))
            .push(
                Button::new(Text::new(self.dir.display().to_string()).size(11))
                    .on_press(Message::FolderClicked)
                    .padding([3.0, 8.0])
                    .style(flat_button),
            )
            .padding([8.0, 0.0])
            .align_y(Center);

        // Stepper [−] valor [+] (1..9999, como o SpinButton do GTK — o
        // widget Stepper saiu no iced 0.14) + unidade s/min/h + aplicar.
        // Em duas linhas: uma fila só estourava os 332px da sidebar e
        // esmagava o valor e o "+".
        let unit_button = |unit: &'static str| -> Element<'static, Message> {
            let active = self.interval_unit == unit;
            Button::new(unit)
                .on_press(Message::IntervalUnit(unit.to_string()))
                .padding([3.0, 8.0])
                .style(if active {
                    suggested_button
                } else {
                    flat_button
                })
                .into()
        };
        let interval_row = Row::new()
            .push(Text::new(t("switch every")).size(14))
            .push(Row::new().width(Fill))
            .push(
                Row::new()
                    .push(
                        Button::new("−")
                            .on_press(Message::IntervalStep(-1))
                            .padding([3.0, 10.0])
                            .style(flat_button),
                    )
                    .push(
                        Text::new(self.interval_value.to_string())
                            .size(13)
                            .width(36)
                            .align_x(Center),
                    )
                    .push(
                        Button::new("+")
                            .on_press(Message::IntervalStep(1))
                            .padding([3.0, 10.0])
                            .style(flat_button),
                    )
                    .spacing(2.0)
                    .align_y(Center),
            )
            .spacing(6.0)
            .padding([8.0, 0.0])
            .align_y(Center);
        let interval_controls = Row::new()
            .push(Row::new().width(Fill))
            .push(
                Row::new()
                    .push(unit_button("s"))
                    .push(unit_button("min"))
                    .push(unit_button("h"))
                    .spacing(4.0),
            )
            .push(
                Button::new(t("apply"))
                    .on_press(Message::IntervalApplied)
                    .padding([3.0, 8.0])
                    .style(flat_button),
            )
            .spacing(6.0)
            .align_y(Center);

        let mode_row = Row::new()
            .push(Text::new(t("mode")).size(14))
            .push(Row::new().width(Fill))
            .push(
                Row::new()
                    .push(
                        Button::new(t("random"))
                            .on_press(Message::ModeChanged(Mode::Shuffle))
                            .padding([4.0, 10.0])
                            .style(if self.mode == Mode::Shuffle {
                                suggested_button
                            } else {
                                flat_button
                            }),
                    )
                    .push(
                        Button::new(t("sequential"))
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
                t("timer active")
            } else {
                t("timer inactive")
            });
            if let Some(elapse) = self.timer_next.as_deref() {
                s = format!("{s} · {elapse}");
            }
            s
        };
        let timer_row = Row::new()
            .push(
                Column::new()
                    .push(Text::new(t("automatic switching")).size(14))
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
                .push(Text::new(t("settings")).size(12))
                .push(folder_row)
                .push(interval_row)
                .push(interval_controls)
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

/// Onde achar o CLI: no modo filho (`window-server --window`) o
/// current_exe é o window-server, que não tem subcomandos — o CLI
/// (wallpaper-slideshow) mora ao lado, no mesmo diretório. No modo
/// `gui` do CLI, o current_exe já é o binário certo.
fn cli_exe() -> PathBuf {
    let exe = std::env::current_exe().unwrap_or_else(|_| "wallpaper-slideshow".into());
    if exe.file_name().is_some_and(|n| n == "window-server") {
        let sibling = exe.with_file_name("wallpaper-slideshow");
        if sibling.is_file() {
            return sibling;
        }
    }
    exe
}

/// Roda o CLI (self-spawn — mesmo padrão do `run_cli` da UI GTK, que
/// chamava o CLI instalado) e devolve (ok, texto). Texto = stdout no
/// sucesso, stderr na falha, trim.
fn cli_run(args: &[String]) -> (bool, String) {
    match std::process::Command::new(cli_exe()).args(args).output() {
        Ok(out) => {
            let ok = out.status.success();
            let raw = if ok { out.stdout } else { out.stderr };
            (ok, String::from_utf8_lossy(&raw).trim().to_string())
        }
        Err(e) => (false, format!("{} ({e})", t("cli not found"))),
    }
}

/// `apply`/`set` com --json: sucesso vira "Aplicado: {name}" (o JSON do
/// CLI traz o nome do arquivo); falha vira o stderr.
fn cli_apply(args: &[String]) -> (bool, String) {
    let (ok, text) = cli_run(args);
    if ok
        && let Ok(v) = serde_json::from_str::<Value>(&text)
        && let Some(name) = v["name"].as_str()
    {
        return (true, format!("{}: {name}", t("applied")));
    }
    (ok, text)
}

/// Diálogo de pasta: rfd (portal na sessão GNOME, IFileDialog no
/// Windows) com fallback pro zenity — desktop mínimo sem portal, que é
/// o caso da máquina de teste. Bloqueante: roda dentro de um task.
fn pick_folder(current: &std::path::Path) -> Option<PathBuf> {
    let mut dlg = rfd::FileDialog::new().set_title(t("choose wallpaper folder"));
    if current.is_dir() {
        dlg = dlg.set_directory(current);
    }
    if let Some(p) = dlg.pick_folder() {
        return Some(p);
    }
    let mut cmd = std::process::Command::new("zenity");
    cmd.args([
        "--file-selection",
        "--directory",
        "--title",
        t("choose wallpaper folder"),
    ]);
    if current.is_dir() {
        cmd.args(["--filename", &format!("{}/", current.display())]);
    }
    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if path.is_empty() {
        None
    } else {
        Some(PathBuf::from(path))
    }
}

fn plural_imagem(n: usize) -> &'static str {
    if n == 1 { t("image") } else { t("images") }
}

fn mode_label(mode: Mode) -> &'static str {
    match mode {
        Mode::Shuffle => t("random"),
        Mode::Sequential => t("sequential"),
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
