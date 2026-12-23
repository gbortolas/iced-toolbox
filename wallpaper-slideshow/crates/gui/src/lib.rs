//! ws-gui — a cara do slideshow em Iced (port da UI GTK4/libadwaita).
//!
//! Layout alvo: galeria de thumbnails à esquerda (lazy-load em threads),
//! sidebar com preview grande + preferências à direita.

use iced::widget::{Button, column, container, text};
use iced::{Element, Length, Size, Task};
use serde_json::{Value, json};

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

struct App {
    clicks: u32,
}

#[derive(Debug, Clone)]
enum Message {
    Click,
}

impl App {
    fn new() -> (App, Task<Message>) {
        (App { clicks: 0 }, Task::none())
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Click => self.clicks += 1,
        }
        Task::none()
    }

    fn view(&self) -> Element<'_, Message> {
        container(
            column![
                text("Wallpaper Slideshow").size(32),
                text(format!("v{} · cliques: {}", ws_core::VERSION, self.clicks)),
                Button::new(text("clica aí")).on_press(Message::Click),
            ]
            .spacing(16),
        )
        .width(Length::Fill)
        .height(Length::Fill)
        .center_x(Length::Fill)
        .center_y(Length::Fill)
        .into()
    }

    /// Estado vivo pro painel do window-server (cresce com a UI real).
    fn panel(&self) -> Value {
        json!({
            "version": ws_core::VERSION,
            "clicks": self.clicks,
        })
    }
}
