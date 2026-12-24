//! sm-gui — a GUI iced do system-monitor (port da UI GTK4/libadwaita).
//!
//! Layout alvo (system-monitor-ui): switcher de páginas no header
//! (geral, cpu, mem, net, disks, gpu, temps, processos), charts cairo
//! viram widgets iced, chips de status e a lista de processos com
//! sort/order/kill/details.
//!
//! Zero lógica própria: os números vêm do `sm-core` — a GUI só lê o
//! stream. O GTK pagava um subprocesso `watch` + supervisor de backoff
//! pra isso; aqui o core roda direto numa task própria (1 leitura/s) e
//! a janela polla o último snapshot a cada 250ms.
//!
//! S04 é o esqueleto: janela, stream, nav e a página geral com os
//! números reais. Charts (S05), discos/gpu/temps (S06), processos
//! (S07), i18n + polish (S08).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use iced::border::Radius;
use iced::widget::rule;
use iced::widget::{
    Button, Container, Row, Space, button, column, container, row, scrollable, text,
};
use iced::{
    Background, Border, Center, Color, Element, Fill, Length, Padding, Size, Task, Theme,
    theme::Palette,
};
use serde_json::{Value, json};

use sm_core::backend::LinuxBackend;
use sm_core::sampler::{Sampler, Snapshot};

// ---------------------------------------------------------------- janela

/// Abre a janela. Chamado pelo subcomando `gui` do CLI — passa pelo
/// `run_with` (sem observer) pra herdar o retry da corrida iced_winit.
pub fn run() -> iced::Result {
    run_with("System Monitor", (1280, 820), true, |_| {})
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
/// fatal — cada tentativa usa um runtime iced fresquinho.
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
            .theme(|_: &App| theme())
            .subscription(App::subscription)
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
                    "sm-gui: janela caiu na criação (corrida iced_winit); \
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

// ---------------------------------------------------------------- tema

const BG: Color = Color::from_rgb(0.055, 0.065, 0.085);
const CARD: Color = Color::from_rgb(0.095, 0.11, 0.135);
const BORDER: Color = Color::from_rgb(0.17, 0.19, 0.235);
const TEXT: Color = Color::from_rgb(0.90, 0.91, 0.93);
const MUTED: Color = Color::from_rgb(0.55, 0.57, 0.62);
const ACCENT: Color = Color::from_rgb(0.30, 0.56, 0.95);
const HOVER: Color = Color::from_rgb(0.13, 0.15, 0.19);

fn theme() -> Theme {
    Theme::custom(
        "sm",
        Palette {
            background: BG,
            text: TEXT,
            primary: ACCENT,
            success: Color::from_rgb(0.35, 0.72, 0.45),
            danger: Color::from_rgb(0.85, 0.35, 0.35),
            warning: Color::from_rgb(0.90, 0.70, 0.30),
        },
    )
}

const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

// ---------------------------------------------------------------- páginas

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Page {
    #[default]
    Geral,
    Cpu,
    Mem,
    Net,
    Disks,
    Gpu,
    Temps,
    Processos,
}

impl Page {
    const ALL: [(Page, &'static str); 8] = [
        (Page::Geral, "Geral"),
        (Page::Cpu, "CPU"),
        (Page::Mem, "Memória"),
        (Page::Net, "Rede"),
        (Page::Disks, "Discos"),
        (Page::Gpu, "GPU"),
        (Page::Temps, "Temperaturas"),
        (Page::Processos, "Processos"),
    ];

    fn slug(self) -> &'static str {
        match self {
            Page::Geral => "geral",
            Page::Cpu => "cpu",
            Page::Mem => "mem",
            Page::Net => "net",
            Page::Disks => "disks",
            Page::Gpu => "gpu",
            Page::Temps => "temps",
            Page::Processos => "processos",
        }
    }
}

// ---------------------------------------------------------------- messages

#[derive(Debug, Clone)]
pub enum Message {
    /// Tick de 250ms: pega o snapshot novo do stream, se houve.
    Tick,
    /// Troca de página.
    GoTo(Page),
}

// ---------------------------------------------------------------- stream

/// Stream vivo: uma thread dona do `Sampler` lê tudo a cada segundo e
/// publica o snapshot; a janela polla o último a cada 250ms (o seq
/// evita clonar quando não mudou nada).
struct Stream {
    latest: Arc<Mutex<Option<Snapshot>>>,
    seq: Arc<AtomicU64>,
}

impl Stream {
    fn spawn(all_ifaces: bool) -> Stream {
        let latest: Arc<Mutex<Option<Snapshot>>> = Arc::new(Mutex::new(None));
        let seq = Arc::new(AtomicU64::new(0));
        let l = Arc::clone(&latest);
        let s = Arc::clone(&seq);
        thread::spawn(move || {
            let sampler = Sampler::new(LinuxBackend::default(), all_ifaces);
            loop {
                // sample(1.0) já paced: lê, dorme 1s, lê de novo.
                match sampler.sample(1.0) {
                    Ok(snap) => {
                        *l.lock().unwrap() = Some(snap);
                        s.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(_) => thread::sleep(Duration::from_millis(500)),
                }
            }
        });
        Stream { latest, seq }
    }

    /// O snapshot mais novo, se o seq avançou desde a última visita.
    fn take(&self, seen: &mut u64) -> Option<Snapshot> {
        let now = self.seq.load(Ordering::Relaxed);
        if now == *seen {
            return None;
        }
        *seen = now;
        self.latest.lock().unwrap().clone()
    }
}

// ---------------------------------------------------------------- app

pub struct App {
    page: Page,
    snap: Option<Snapshot>,
    seen: u64,
    stream: Stream,
}

impl App {
    fn new() -> (App, Task<Message>) {
        let app = App {
            page: Page::default(),
            snap: None,
            seen: 0,
            stream: Stream::spawn(false),
        };
        (app, Task::none())
    }

    fn update(&mut self, msg: Message) -> Task<Message> {
        match msg {
            Message::Tick => {
                if let Some(snap) = self.stream.take(&mut self.seen) {
                    self.snap = Some(snap);
                }
            }
            Message::GoTo(page) => self.page = page,
        }
        Task::none()
    }

    fn subscription(&self) -> iced::Subscription<Message> {
        iced::time::every(Duration::from_millis(250)).map(|_| Message::Tick)
    }

    /// Snapshot do painel pro window-server (GET /).
    fn panel(&self) -> Value {
        let s = self.snap.as_ref();
        json!({
            "page": self.page.slug(),
            "schema": s.map(|s| s.schema),
            "ts": s.map(|s| s.ts),
            "uptime": s.map(|s| s.uptime),
            "cpu": s.map(|s| s.cpu.total),
            "cores": s.map(|s| s.cpu.cores.len()),
            "load": s.map(|s| s.load),
            "mem_used": s.map(|s| s.mem.used),
            "mem_total": s.map(|s| s.mem.total),
            "ifaces": s.map(|s| s.net.len()),
            "disks": s.map(|s| s.disks.len()),
        })
    }

    // ------------------------------------------------------------ view

    fn view(&self) -> Element<'_, Message> {
        let mut nav = Row::new().spacing(4);
        for (page, label) in Page::ALL {
            nav = nav.push(nav_button(label, page, self.page));
        }
        let header = row![
            text("System Monitor").size(17),
            Space::new().width(Fill),
            nav,
        ]
        .spacing(10)
        .align_y(Center);

        let body = match self.page {
            Page::Geral => self.view_geral(),
            other => placeholder(other),
        };

        container(
            column![
                header,
                rule::horizontal(1).style(|theme| rule::Style {
                    color: BORDER,
                    ..rule::default(theme)
                }),
                container(body).padding(Padding {
                    top: 16.0,
                    right: 0.0,
                    bottom: 0.0,
                    left: 0.0,
                }),
            ]
            .spacing(12),
        )
        .padding(16)
        .width(Fill)
        .height(Fill)
        .into()
    }

    /// Página geral: os números do snapshot (charts chegam no S05).
    fn view_geral(&self) -> Element<'_, Message> {
        let Some(s) = &self.snap else {
            return reading();
        };

        let metrics = row![
            metric(
                "CPU",
                format!("{:.1}%", s.cpu.total),
                format!(
                    "{} cores · load {:.2} {:.2} {:.2}",
                    s.cpu.cores.len(),
                    s.load[0],
                    s.load[1],
                    s.load[2]
                ),
            ),
            metric(
                "MEMÓRIA",
                format!("{:.1} GiB", s.mem.used as f64 / GIB),
                format!(
                    "de {:.1} GiB · {:.1} GiB disponível",
                    s.mem.total as f64 / GIB,
                    s.mem.available as f64 / GIB
                ),
            ),
            metric(
                "SWAP",
                format!("{:.1} GiB", s.mem.swap_used as f64 / GIB),
                format!("de {:.1} GiB", s.mem.swap_total as f64 / GIB),
            ),
            metric("UPTIME", human_uptime(s.uptime), "desde o boot".to_string()),
        ]
        .spacing(12);

        let net_card = card(
            "REDE",
            if s.net.is_empty() {
                text("— sem interfaces").color(MUTED).into()
            } else {
                column(s.net.iter().map(|d| {
                    row![
                        text(&d.iface).width(110),
                        text(format!(
                            "↓ {:.0}K  ↑ {:.0}K B/s",
                            d.rx / 1024.0,
                            d.tx / 1024.0
                        ))
                        .color(MUTED),
                    ]
                    .spacing(12)
                    .into()
                }))
                .spacing(6)
                .into()
            },
        );

        let disks_card = card(
            "DISCOS",
            if s.disks.is_empty() {
                text("— sem mounts").color(MUTED).into()
            } else {
                column(s.disks.iter().map(|d| {
                    row![
                        text(trunc(&d.mount, 16)).width(110),
                        text(format!(
                            "{:.0}/{:.0} GiB · ↓ {:.1} ↑ {:.1} MB/s",
                            d.used as f64 / GIB,
                            d.total as f64 / GIB,
                            d.read_mbs,
                            d.write_mbs
                        ))
                        .color(MUTED),
                    ]
                    .spacing(12)
                    .into()
                }))
                .spacing(6)
                .into()
            },
        );

        let temps_card = card(
            "TEMPERATURAS",
            if s.temps.is_empty() && s.nvme.is_empty() {
                text("— nenhum sensor").color(MUTED).into()
            } else {
                column(
                    s.temps
                        .iter()
                        .map(|(k, v)| {
                            row![
                                text(k.clone()).width(110),
                                text(format!("{v:.0}°C")).color(MUTED)
                            ]
                            .spacing(12)
                            .into()
                        })
                        .chain(s.nvme.iter().map(|(k, v)| {
                            row![
                                text(k.clone()).width(110),
                                text(format!("{v:.0}°C")).color(MUTED)
                            ]
                            .spacing(12)
                            .into()
                        })),
                )
                .spacing(6)
                .into()
            },
        );

        scrollable(
            column![
                metrics,
                row![net_card, disks_card, temps_card].spacing(12),
            ]
            .spacing(12),
        )
        .into()
    }
}

// ---------------------------------------------------------------- widgets

fn nav_button(label: &'static str, page: Page, current: Page) -> Button<'static, Message> {
    let active = page == current;
    Button::new(text(label).size(13))
        .padding([6.0, 12.0])
        .on_press(Message::GoTo(page))
        .style(
            move |_theme: &Theme, status: button::Status| button::Style {
                background: Some(Background::Color(match status {
                    button::Status::Hovered if !active => HOVER,
                    _ if active => ACCENT,
                    _ => Color::TRANSPARENT,
                })),
                text_color: if active { Color::WHITE } else { TEXT },
                border: Border {
                    width: 1.0,
                    radius: Radius::new(8.0),
                    color: if active { ACCENT } else { BORDER },
                },
                ..Default::default()
            },
        )
}

fn metric(label: &'static str, value: String, sub: String) -> Container<'static, Message> {
    container(
        column![
            text(label).size(12).color(MUTED),
            text(value).size(26),
            text(sub).size(12).color(MUTED),
        ]
        .spacing(6),
    )
    .padding(16)
    .width(Fill)
    .style(|_| container::Style {
        background: Some(Background::Color(CARD)),
        border: Border {
            width: 1.0,
            radius: Radius::new(12.0),
            color: BORDER,
        },
        ..Default::default()
    })
}

fn card<'a>(title: &'static str, body: Element<'a, Message>) -> Container<'a, Message> {
    container(column![text(title).size(12).color(MUTED), body].spacing(10))
        .padding(16)
        .width(Fill)
        .style(|_| container::Style {
            background: Some(Background::Color(CARD)),
            border: Border {
                width: 1.0,
                radius: Radius::new(12.0),
                color: BORDER,
            },
            ..Default::default()
        })
}

fn reading<'a>() -> Element<'a, Message> {
    container(
        column![text("lendo /proc e /sys …").size(15).color(MUTED),]
            .spacing(8)
            .width(Fill)
            .align_x(Center),
    )
    .width(Fill)
    .height(Fill)
    .center_x(Length::Fill)
    .center_y(Length::Fill)
    .into()
}

fn placeholder(page: Page) -> Element<'static, Message> {
    let label = Page::ALL
        .iter()
        .find(|(p, _)| *p == page)
        .map(|(_, l)| *l)
        .unwrap_or("?");
    container(
        column![
            text(label).size(18),
            text("conteúdo chega nos próximos tickets")
                .size(13)
                .color(MUTED),
        ]
        .spacing(8)
        .width(Fill)
        .align_x(Center),
    )
    .width(Fill)
    .height(Fill)
    .center_x(Length::Fill)
    .center_y(Length::Fill)
    .into()
}

/// Corta com reticências (monts longos não podem quebrar linha no card).
fn trunc(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

/// "3d 4h" / "5h 12m" / "42m" — o human_uptime do brain Python.
fn human_uptime(sec: f64) -> String {
    let d = (sec / 86400.0) as u64;
    let h = ((sec % 86400.0) / 3600.0) as u64;
    let m = ((sec % 3600.0) / 60.0) as u64;
    if d > 0 {
        format!("{d}d {h}h")
    } else if h > 0 {
        format!("{h}h {m}m")
    } else {
        format!("{m}m")
    }
}
