//! Servidor de janelas do Paseo: janelas Iced reais na área de trabalho,
//! controladas por HTTP. Crate compartilhada — o wallpaper-slideshow e o
//! system-monitor trazem cada um um bin fino que injeta a cara do app.
//!
//! Cada `POST /window` spawns uma thread que roda um app Iced próprio
//! (o `run_window` que o bin fino injeta) — uma janela por thread, cada
//! uma com seu surface wgpu. O painel (`GET /`) junta duas fontes:
//!
//! - **snapshot do app** — o observer do `run_with` publica o estado a
//!   cada update (ao vivo, sem polling);
//! - **probe X11** — uma thread dona do `Display` varre a `_NET_CLIENT_LIST`
//!   a cada 400ms e casa janelas do nosso PID pelo título: geometria do
//!   frame, foco (`_NET_ACTIVE_WINDOW`), visibilidade, minimizado.
//!
//! Mutações de janela (focus/move/resize/decorations/quit) são ClientMessages
//! EWMH + Xlib direto na thread X11 — o loop do iced nem participa.
//!
//! API (JSON):
//! - `GET  /`                        → painel: janelas + estado vivo
//! - `POST /window`                  → `{title?, size?, decorations?}` → `{id, wid}`
//! - `DELETE /window/:id`            → fecha (WM_DELETE_WINDOW)
//! - `POST /window/:id/focus`        → raise + focus (EWMH)
//! - `POST /window/:id/mode`         → `{mode: "manual"|"auto"}`
//! - `POST /window/:id/size`         → `{w, h}`
//! - `POST /window/:id/position`     → `{x, y}` ou `{"center": true}`
//! - `POST /window/:id/decorations`  → `{visible: bool}` (_MOTIF_WM_HINTS)
//! - `POST /window/:id/screenshot`   → `{path, max_width?}` (x11grab + crop)
//! - `POST /window/:id/quit`         → fecha a janela
//!
//! ## Modo filho (`--window`)
//!
//! O winit exige o main thread pra criar a janela, então cada janela é um
//! processo filho do mesmo binário (`window-server --window TITLE W H
//! [--no-decorations]`). O filho roda o `run_window` no main thread e o
//! snapshot volta pelo stdout, uma linha JSON por update — o servidor lê
//! e vira o painel.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(unix)]
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;
#[cfg(unix)]
use std::time::Instant;

use serde_json::{Value, json};

// ================================================================== modelo

/// O que o probe X11 sabe sobre uma janela.
#[cfg_attr(not(unix), allow(dead_code))]
#[derive(Debug, Clone)]
struct ProbeInfo {
    wid: u64,
    title: String,
    /// Origem do frame em coordenadas da root.
    x: i32,
    y: i32,
    /// Tamanho do frame (cliente + bordas).
    w: u32,
    h: u32,
    focused: bool,
    visible: bool,
    minimized: bool,
}

struct WindowEntry {
    id: u64,
    title: String,
    /// Último snapshot do app (publicado pelo observer do iced).
    panel: Arc<Mutex<Value>>,
    /// Janela X11 correspondente (0 até o probe achar).
    wid: u64,
    mode: String,
    /// PID do processo filho que roda a janela.
    pid: u32,
    /// Handle do filho (quit/DELETE mata o processo, não só a entrada).
    child: Arc<Mutex<Option<Child>>>,
}

type Registry = Arc<Mutex<HashMap<u64, WindowEntry>>>;
type Probes = Arc<Mutex<HashMap<u64, ProbeInfo>>>;

/// Comando pra thread X11 (dona do `Display`).
#[cfg_attr(not(unix), allow(dead_code))]
enum XOp {
    Focus(u64),
    /// `None` em x/y → centraliza.
    Move {
        wid: u64,
        x: Option<i32>,
        y: Option<i32>,
    },
    Resize {
        wid: u64,
        w: u32,
        h: u32,
    },
    Decorations {
        wid: u64,
        visible: bool,
    },
    Quit(u64),
    #[cfg(unix)]
    Screenshot {
        wid: u64,
        path: PathBuf,
        max_w: Option<u32>,
        reply: mpsc::Sender<Value>,
    },
}

/// O que o bin fino injeta: a cara do app.
#[derive(Clone)]
pub struct Config {
    /// Título default do `POST /window` sem title (e do `--window` sem
    /// título). É a chave que casa a janela com o probe.
    pub default_title: String,
    /// Tamanho default da janela.
    pub default_size: (u32, u32),
}

/// Observer padrão do modo filho: uma linha JSON por update no stdout
/// (o servidor lê e vira o painel).
pub fn publish_stdout(v: &Value) {
    let out = std::io::stdout();
    let mut lock = out.lock();
    let _ = writeln!(lock, "{v}");
    let _ = lock.flush();
}

// ================================================================== X11

#[cfg(unix)]
mod x11 {
    use std::collections::HashSet;
    use std::sync::{Arc, Mutex};

    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{
        Circulate, ClientMessageData, ClientMessageEvent, ConfigureWindowAux, ConnectionExt,
        EventMask, InputFocus, MapState, PropMode, Time,
    };
    use x11rb::rust_connection::RustConnection;
    use x11rb::wrapper::ConnectionExt as _;

    use crate::ProbeInfo;

    pub type Window = u32;
    pub type Atom = u32;

    struct Atoms {
        client_list: Atom,
        active_window: Atom,
        wm_pid: Atom,
        wm_name: Atom,
        wm_name_legacy: Atom,
        frame_extents: Atom,
        wm_state: Atom,
        wm_state_hidden: Atom,
        wm_protocols: Atom,
        wm_delete_window: Atom,
        motif: Atom,
    }

    fn intern(conn: &RustConnection, name: &str) -> Option<Atom> {
        conn.intern_atom(false, name.as_bytes())
            .ok()?
            .reply()
            .ok()
            .map(|r| r.atom)
    }

    /// Contexto X11 — vive numa thread só (probe + ops).
    pub struct X11 {
        conn: RustConnection,
        root: Window,
        a: Atoms,
        screen_w: i32,
        screen_h: i32,
        /// PIDs das janelas que o probe aceita (o servidor + os filhos).
        pids: Arc<Mutex<HashSet<u32>>>,
    }

    impl X11 {
        pub fn open(pids: Arc<Mutex<HashSet<u32>>>) -> Option<X11> {
            let (conn, screen_nr) = x11rb::connect(None).ok()?;
            let (root, screen_w, screen_h) = {
                let s = conn.setup().roots.get(screen_nr)?;
                (s.root, s.width_in_pixels as i32, s.height_in_pixels as i32)
            };
            let a = Atoms {
                client_list: intern(&conn, "_NET_CLIENT_LIST")?,
                active_window: intern(&conn, "_NET_ACTIVE_WINDOW")?,
                wm_pid: intern(&conn, "_NET_WM_PID")?,
                wm_name: intern(&conn, "_NET_WM_NAME")?,
                wm_name_legacy: intern(&conn, "WM_NAME")?,
                frame_extents: intern(&conn, "_NET_FRAME_EXTENTS")?,
                wm_state: intern(&conn, "_NET_WM_STATE")?,
                wm_state_hidden: intern(&conn, "_NET_WM_STATE_HIDDEN")?,
                wm_protocols: intern(&conn, "WM_PROTOCOLS")?,
                wm_delete_window: intern(&conn, "WM_DELETE_WINDOW")?,
                motif: intern(&conn, "_MOTIF_WM_HINTS")?,
            };
            Some(X11 {
                conn,
                root,
                a,
                screen_w,
                screen_h,
                pids,
            })
        }

        pub fn screen(&self) -> (i32, i32) {
            (self.screen_w, self.screen_h)
        }

        // ------------------------------------------------------------ ops

        /// Raise + focus via ClientMessage EWMH na root.
        pub fn focus(&self, wid: u64) {
            let wid = wid as Window;
            // XSetInputFocus direto (o que o xdotool windowactivate faz): o
            // mutter respeita e atualiza o _NET_ACTIVE_WINDOW. O ClientMessage
            // EWMH (source 2) sozinho é ignorado pelo compositor.
            let _ = self
                .conn
                .set_input_focus(InputFocus::PARENT, wid, Time::CURRENT_TIME);
            let _ = self.conn.circulate_window(Circulate::RAISE_LOWEST, wid);
            let _ = self.conn.flush();
        }

        pub fn move_to(&self, wid: u64, x: i32, y: i32) {
            let _ = self
                .conn
                .configure_window(wid as Window, &ConfigureWindowAux::new().x(x).y(y));
            let _ = self.conn.flush();
        }

        pub fn resize(&self, wid: u64, w: u32, h: u32) {
            let _ = self
                .conn
                .configure_window(wid as Window, &ConfigureWindowAux::new().width(w).height(h));
            let _ = self.conn.flush();
        }

        /// `_MOTIF_WM_HINTS`: flags=2 + functions/decorations.
        pub fn decorations(&self, wid: u64, visible: bool) {
            let v = if visible { 0xF } else { 0 };
            let _ = self.conn.change_property32(
                PropMode::REPLACE,
                wid as Window,
                self.a.motif,
                self.a.motif,
                &[2, v, v, 0, 0],
            );
            let _ = self.conn.flush();
        }

        /// Pedido de fechamento limpo (winit → CloseRequested → iced sai).
        pub fn quit(&self, wid: u64) {
            let wid = wid as Window;
            let ev = ClientMessageEvent::new(
                32,
                wid,
                self.a.wm_protocols,
                ClientMessageData::from([self.a.wm_delete_window, 0, 0, 0, 0]),
            );
            let _ = self
                .conn
                .send_event(false, wid, EventMask::SUBSTRUCTURE_NOTIFY, ev);
            let _ = self.conn.flush();
        }

        // ---------------------------------------------------------- probe

        /// Varre a client list e devolve o que sabe das janelas do nosso PID.
        pub fn probe(&self) -> Vec<ProbeInfo> {
            let mut clients = self.get_prop_u32(self.root, self.a.client_list);
            if clients.is_empty() {
                // Sem WM (Xvfb de CI): _NET_CLIENT_LIST é propriedade que o
                // gerenciador de janelas preenche e, sem ele, fica vazia —
                // anda na árvore a partir da root (com limite de profundidade)
                // e deixa o filtro de PID abaixo escolher as nossas janelas.
                clients = self.tree_windows(self.root, 0);
            }
            let active = self
                .get_prop_u32(self.root, self.a.active_window)
                .first()
                .copied()
                .unwrap_or(0);
            let pid = std::process::id();
            let known: HashSet<u32> = self.pids.lock().unwrap().clone();

            let mut out = Vec::new();
            for &wid in &clients {
                let wpid = self
                    .get_prop_u32(wid, self.a.wm_pid)
                    .first()
                    .copied()
                    .unwrap_or(0);
                if wpid != pid && !known.contains(&wpid) {
                    continue;
                }
                let title = self
                    .get_str(wid, self.a.wm_name)
                    .or_else(|| self.get_str(wid, self.a.wm_name_legacy))
                    .unwrap_or_default();

                let geom = self
                    .conn
                    .get_geometry(wid)
                    .ok()
                    .and_then(|c| c.reply().ok());
                let attrs = self
                    .conn
                    .get_window_attributes(wid)
                    .ok()
                    .and_then(|c| c.reply().ok());
                let (map_state, cw, ch) = match (&geom, &attrs) {
                    (Some(g), Some(a)) => (a.map_state, g.width as u32, g.height as u32),
                    _ => (MapState::VIEWABLE, 0, 0),
                };

                let (rx, ry) = self
                    .conn
                    .translate_coordinates(wid, self.root, 0, 0)
                    .ok()
                    .and_then(|c| c.reply().ok())
                    .map(|r| (r.dst_x as i32, r.dst_y as i32))
                    .unwrap_or((0, 0));

                let ext = self.get_prop_u32(wid, self.a.frame_extents);
                let (l, r, t, b): (i32, i32, i32, i32) = match ext.len() {
                    4 => (ext[0] as i32, ext[1] as i32, ext[2] as i32, ext[3] as i32),
                    _ => (0, 0, 0, 0),
                };

                let states = self.get_prop_u32(wid, self.a.wm_state);
                let minimized = states.contains(&self.a.wm_state_hidden);
                let visible = map_state == MapState::VIEWABLE && !minimized;

                out.push(ProbeInfo {
                    wid: wid as u64,
                    title,
                    x: rx - l,
                    y: ry - t,
                    w: (cw as i32 + l + r).max(0) as u32,
                    h: (ch as i32 + t + b).max(0) as u32,
                    focused: wid == active,
                    visible,
                    minimized,
                });
            }
            out
        }

        /// Geometria fresca de uma janela (pra screenshot).
        pub fn probe_one(&self, wid: u64) -> Option<ProbeInfo> {
            self.probe().into_iter().find(|p| p.wid == wid)
        }

        /// Walk recursivo da árvore X11 (profundidade limitada) — o
        /// fallback de probe quando não há WM preenchendo a client list.
        fn tree_windows(&self, w: u32, depth: u32) -> Vec<u32> {
            let mut out = Vec::new();
            if depth >= 6 {
                return out;
            }
            let Ok(cookie) = self.conn.query_tree(w) else {
                return out;
            };
            let Ok(reply) = cookie.reply() else {
                return out;
            };
            for child in &reply.children {
                out.push(*child);
                out.extend(self.tree_windows(*child, depth + 1));
            }
            out
        }

        // ------------------------------------------------------ propriedades

        /// Propriedade format 32 → Vec<u32> (vazio se ausente).
        fn get_prop_u32(&self, w: Window, prop: Atom) -> Vec<u32> {
            let Ok(req) = self.conn.get_property(false, w, prop, 0u32, 0, 4096) else {
                return Vec::new();
            };
            let Ok(reply) = req.reply() else {
                return Vec::new();
            };
            if reply.format != 32 {
                return Vec::new();
            }
            reply
                .value
                .as_chunks::<4>()
                .0
                .iter()
                .map(|c| u32::from_le_bytes(*c))
                .collect()
        }

        fn get_str(&self, w: Window, prop: Atom) -> Option<String> {
            let req = self.conn.get_property(false, w, prop, 0u32, 0, 4096).ok()?;
            let reply = req.reply().ok()?;
            if reply.format != 8 || reply.value.is_empty() {
                return None;
            }
            Some(String::from_utf8_lossy(&reply.value).into_owned())
        }
    }
}

#[cfg(unix)]
use x11::X11;
// ================================================================== http

fn read_request(stream: &mut TcpStream) -> Option<(String, String, String)> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let n = stream.read(&mut chunk).ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..pos]).to_lowercase();
            let len: usize = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length:")?.trim().parse().ok())
                .unwrap_or(0);
            if buf.len() >= pos + 4 + len {
                let head = String::from_utf8_lossy(&buf[..pos]).to_string();
                let body = String::from_utf8_lossy(&buf[pos + 4..]).to_string();
                let mut lines = head.lines();
                let req = lines.next()?.to_string();
                let mut parts = req.split_whitespace();
                return Some((parts.next()?.to_string(), parts.next()?.to_string(), body));
            }
        }
        if buf.len() > 1 << 20 {
            return None;
        }
    }
}

fn respond(stream: &mut TcpStream, body: &Value) {
    let body = body.to_string();
    let _ = stream.write_all(
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nAccess-Control-Allow-Origin: *\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        )
        .as_bytes(),
    );
}

// =================================================================== serve

/// `window-server --window TITLE W H [--no-decorations]` — roda UMA janela
/// Iced no main thread (o winit exige) e o `run_window` injeta o app. É o
/// modo filho do POST /window.
fn window_mode<F>(args: &[String], config: &Config, run_window: &F) -> i32
where
    F: Fn(String, (u32, u32), bool) -> i32,
{
    let title = args
        .get(2)
        .cloned()
        .unwrap_or_else(|| config.default_title.clone());
    let (dw, dh) = config.default_size;
    let w = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(dw);
    let h = args.get(4).and_then(|s| s.parse().ok()).unwrap_or(dh);
    let decorations = !args.iter().any(|a| a == "--no-decorations");
    run_window(title, (w, h), decorations)
}

/// Sobe o servidor: `--window` cai no modo filho, sem argumentos vira o
/// servidor HTTP (roda pra sempre). A porta sai de `PASEO_WINDOW_PORT`
/// (default 7700).
pub fn serve<F>(config: Config, run_window: F)
where
    F: Fn(String, (u32, u32), bool) -> i32,
{
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("--window") {
        std::process::exit(window_mode(&args, &config, &run_window));
    }

    let port: u16 = std::env::var("PASEO_WINDOW_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(7700);

    let registry: Registry = Arc::new(Mutex::new(HashMap::new()));
    let probes: Probes = Arc::new(Mutex::new(HashMap::new()));
    let next_id = Arc::new(AtomicU64::new(1));
    // PIDs dos filhos que rodam janelas — o probe aceita estes + o nosso.
    let pids: Arc<Mutex<HashSet<u32>>> = Arc::new(Mutex::new(HashSet::new()));

    // ---- thread X11: dona do Display (probe + ops)
    #[cfg(unix)]
    let x_registry = registry.clone();
    #[cfg(unix)]
    let x_probes = probes.clone();
    #[cfg(unix)]
    let x_pids = pids.clone();
    #[cfg(unix)]
    let (xop_tx, xop_rx) = mpsc::channel::<XOp>();
    #[cfg(unix)]
    thread::spawn(move || {
        let ctx = X11::open(x_pids);
        let rx = xop_rx;
        let mut tick = Instant::now();
        loop {
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(op) => {
                    if let Some(ctx) = &ctx {
                        exec_op(ctx, op);
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if tick.elapsed() >= Duration::from_millis(400) {
                        tick = Instant::now();
                        if let Some(ctx) = &ctx {
                            let infos = ctx.probe();
                            sync_titles(&infos, &x_registry, &x_probes);
                        }
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
    });

    eprintln!("window-server: http://127.0.0.1:{port}");
    let listener = TcpListener::bind(("127.0.0.1", port)).expect("bind 127.0.0.1");

    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        let registry = registry.clone();
        let probes = probes.clone();
        let next_id = next_id.clone();
        let pids = pids.clone();
        let config = config.clone();
        #[cfg(unix)]
        let xop_tx = xop_tx.clone();
        thread::spawn(move || {
            let mut stream = stream;
            if let Some((method, target, body)) = read_request(&mut stream) {
                let (path, _) = target.split_once('?').unwrap_or((target.as_str(), ""));
                let json: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                let reply = route(
                    &method,
                    path,
                    &json,
                    &registry,
                    &probes,
                    &next_id,
                    &pids,
                    &config,
                    #[cfg(unix)]
                    &xop_tx,
                );
                respond(&mut stream, &reply);
            }
        });
    }
}

#[cfg(unix)]
fn exec_op(ctx: &X11, op: XOp) {
    match op {
        XOp::Focus(wid) => ctx.focus(wid),
        XOp::Move { wid, x, y } => {
            let (x, y) = match (x, y) {
                (Some(x), Some(y)) => (x, y),
                _ => {
                    // Centraliza com a geometria atual do frame.
                    let (sw, sh) = ctx.screen();
                    let info = ctx.probe_one(wid);
                    let (fw, fh) = info.map(|i| (i.w as i32, i.h as i32)).unwrap_or((800, 600));
                    (((sw - fw).max(0)) / 2, ((sh - fh).max(0)) / 2)
                }
            };
            ctx.move_to(wid, x, y);
        }
        XOp::Resize { wid, w, h } => ctx.resize(wid, w, h),
        XOp::Decorations { wid, visible } => ctx.decorations(wid, visible),
        XOp::Quit(wid) => ctx.quit(wid),
        XOp::Screenshot {
            wid,
            path,
            max_w,
            reply,
        } => {
            // Sobe pra frente, espera o compositor assentar, tira o grab.
            ctx.focus(wid);
            thread::sleep(Duration::from_millis(350));
            let info = ctx.probe_one(wid);
            let (sw, sh) = ctx.screen();
            let display = std::env::var("DISPLAY").unwrap_or_else(|_| ":0".into());
            // Crop clampado aos limites da tela — o ffmpeg rejeita crop que
            // estoura (x+w > screen ou y+h > screen) com "Invalid argument".
            let vf = match &info {
                Some(i) => {
                    let x = i.x.clamp(0, sw - 1);
                    let y = i.y.clamp(0, sh - 1);
                    let w = i.w.min((sw - x) as u32).max(1);
                    let h = i.h.min((sh - y) as u32).max(1);
                    //crop usa ':' entre todos os campos (',' só funciona por
                    //engano sem scale; com scale o reinit do ffmpeg quebra).
                    format!("crop={w}:{h}:{x}:{y}")
                }
                None => format!("crop={sw}:{sh}:0:0"),
            };
            let vf = match max_w {
                Some(mw) => format!("{vf},scale='min(iw\\,{mw})':-2"),
                None => vf,
            };
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let out = std::process::Command::new("ffmpeg")
                .args([
                    "-y",
                    "-f",
                    "x11grab",
                    "-video_size",
                    &format!("{sw}x{sh}"),
                    "-i",
                    &display,
                    "-vf",
                    &vf,
                    "-frames:v",
                    "1",
                ])
                .arg(&path)
                .output();
            let result = match out {
                Ok(o) if o.status.success() => {
                    json!({"ok": true, "path": path.display().to_string()})
                }
                Ok(o) => json!({
                    "ok": false,
                    "error": String::from_utf8_lossy(&o.stderr).lines().rev().take(3).collect::<Vec<_>>().join("\n"),
                }),
                Err(e) => json!({"ok": false, "error": e.to_string()}),
            };
            let _ = reply.send(result);
        }
    }
}

/// Casa janelas probe ↔ entradas do registry pelo título e publica o probe.
#[cfg(unix)]
fn sync_titles(infos: &[ProbeInfo], registry: &Registry, probes: &Probes) {
    {
        let mut map = probes.lock().unwrap();
        for info in infos {
            map.insert(info.wid, info.clone());
        }
        let wids: Vec<u64> = infos.iter().map(|i| i.wid).collect();
        map.retain(|wid, _| wids.contains(wid));
    }

    let mut reg = registry.lock().unwrap();
    for entry in reg.values_mut() {
        if entry.wid != 0 {
            continue;
        }
        if let Some(info) = infos.iter().find(|i| i.title == entry.title) {
            entry.wid = info.wid;
        }
    }
}

// =================================================================== rota

#[allow(clippy::too_many_arguments)]
fn route(
    method: &str,
    path: &str,
    body: &Value,
    registry: &Registry,
    probes: &Probes,
    next_id: &AtomicU64,
    pids: &Arc<Mutex<HashSet<u32>>>,
    config: &Config,
    #[cfg(unix)] xop_tx: &mpsc::Sender<XOp>,
) -> Value {
    let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();

    // GET / → painel
    if method == "GET" && segs.is_empty() {
        let reg = registry.lock().unwrap();
        let probe = probes.lock().unwrap();
        let mut items: Vec<Value> = reg
            .values()
            .map(|e| {
                let info = probe.get(&e.wid);
                json!({
                    "id": e.id,
                    "title": e.title,
                    "wid": e.wid,
                    "geometry": info.map(|i| json!({"x": i.x, "y": i.y, "w": i.w, "h": i.h})).unwrap_or(Value::Null),
                    "focused": info.map(|i| i.focused).unwrap_or(false),
                    "visible": info.map(|i| i.visible).unwrap_or(false),
                    "minimized": info.map(|i| i.minimized).unwrap_or(false),
                    "mode": e.mode,
                    "state": e.panel.lock().unwrap().clone(),
                })
            })
            .collect();
        items.sort_by_key(|v| v["id"].as_u64().unwrap_or(0));
        let focused_wid = probe
            .values()
            .find(|i| i.focused)
            .map(|i| i.wid)
            .unwrap_or(0);
        return json!({"windows": items, "focused_wid": focused_wid});
    }

    // POST /window → abre
    if method == "POST" && segs == ["window"] {
        let id = next_id.fetch_add(1, Ordering::Relaxed);
        let (dw, dh) = config.default_size;
        let (w, h) = body
            .get("size")
            .map(|v| {
                (
                    v.get("w").and_then(|x| x.as_u64()).unwrap_or(dw as u64) as u32,
                    v.get("h").and_then(|x| x.as_u64()).unwrap_or(dh as u64) as u32,
                )
            })
            .unwrap_or((dw, dh));
        let decorations = body
            .get("decorations")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        let mode = body
            .get("mode")
            .and_then(|v| v.as_str())
            .unwrap_or("manual")
            .to_string();

        // Título único — é a chave que casa a janela com o probe.
        let base = body
            .get("title")
            .and_then(|v| v.as_str())
            .unwrap_or(&config.default_title)
            .to_string();
        let title = {
            let reg = registry.lock().unwrap();
            if reg.values().any(|e| e.title == base) {
                format!("{base} #{id}")
            } else {
                base
            }
        };

        let panel: Arc<Mutex<Value>> = Arc::new(Mutex::new(Value::Null));

        // Uma janela = um processo filho (o winit quer o main thread pra
        // si); o snapshot volta pelo stdout, uma linha JSON por update.
        let child = match Command::new(std::env::current_exe().unwrap_or_else(|_| {
            let _ = &pids;
            "window-server".into()
        }))
        .arg("--window")
        .arg(&title)
        .arg(w.to_string())
        .arg(h.to_string())
        .args(if decorations {
            Vec::<&str>::new()
        } else {
            vec!["--no-decorations"]
        })
        .stdout(Stdio::piped())
        // Herdado de propósito: se a janela cair na criação (a corrida
        // iced_winit), o eprintln do retry e o panic do filho aparecem
        // no stderr do servidor — visível no terminal/CI.
        .stderr(Stdio::inherit())
        .spawn()
        {
            Ok(c) => c,
            Err(e) => return json!({"error": format!("spawn da janela: {e}")}),
        };
        let pid = child.id();
        pids.lock().unwrap().insert(pid);

        let child_handle: Arc<Mutex<Option<Child>>> = Arc::new(Mutex::new(Some(child)));

        // Leitor do stdout do filho → painel.
        {
            let stdout = child_handle
                .lock()
                .unwrap()
                .as_mut()
                .and_then(|c| c.stdout.take());
            let stdout = match stdout {
                Some(s) => s,
                None => return json!({"error": "stdout do filho indisponível"}),
            };
            let panel = panel.clone();
            thread::spawn(move || {
                for line in BufReader::new(stdout).lines() {
                    let Ok(line) = line else { break };
                    if let Ok(v) = serde_json::from_str::<Value>(&line) {
                        *panel.lock().unwrap() = v;
                    }
                }
            });
        }

        // Reap o filho: o watcher faz try_wait em loop (lock curto por
        // iteração) e limpa PID + entrada quando o processo morre (crash ou
        // quit). O closing (quit/DELETE) segura o lock, mata e wait — como o
        // try_wait do watcher também pega o lock, dá pra interferir sem
        // deadlock (o watcher não segura o lock durante o wait).
        {
            let registry = registry.clone();
            let pids = pids.clone();
            let handle = child_handle.clone();
            thread::spawn(move || {
                loop {
                    let finished = {
                        let mut guard = handle.lock().unwrap();
                        match guard.as_mut() {
                            None => true, // closing já waitou e limpou
                            Some(child) => match child.try_wait() {
                                Ok(Some(_)) => true,
                                Ok(None) => false,
                                Err(_) => true, // já foi wait-ado
                            },
                        }
                    };
                    if finished {
                        break;
                    }
                    thread::sleep(Duration::from_millis(150));
                }
                pids.lock().unwrap().remove(&pid);
                let mut reg = registry.lock().unwrap();
                if reg.get(&id).map(|e| e.pid) == Some(pid) {
                    reg.remove(&id);
                }
            });
        }

        registry.lock().unwrap().insert(
            id,
            WindowEntry {
                id,
                title,
                panel,
                wid: 0,
                mode,
                pid,
                child: child_handle,
            },
        );

        // Espera o probe achar a janela (até 3s).
        let mut wid = 0;
        for _ in 0..30 {
            thread::sleep(Duration::from_millis(100));
            wid = registry
                .lock()
                .unwrap()
                .get(&id)
                .map(|e| e.wid)
                .unwrap_or(0);
            if wid != 0 {
                break;
            }
        }
        return json!({"id": id, "wid": wid});
    }

    // /window/:id[/ação]
    if segs[0] == "window" && segs.len() >= 2 {
        let Ok(id) = segs[1].parse::<u64>() else {
            return json!({"error": "id inválido"});
        };
        let action = segs.get(2).copied().unwrap_or("");
        let known = registry.lock().unwrap().contains_key(&id);
        if !known {
            return json!({"error": "janela não encontrada"});
        }
        let wid = registry
            .lock()
            .unwrap()
            .get(&id)
            .map(|e| e.wid)
            .unwrap_or(0);
        let closing = method == "DELETE" || action == "quit";
        if wid == 0 && !closing {
            return json!({"error": "janela ainda não mapeada pelo probe", "id": id});
        }

        // quit/DELETE: segura o handle, mata o processo e wait. O watcher
        // (try_wait em loop) vê o processo morto e limpa PID + entrada.
        if closing {
            let handle = {
                let reg = registry.lock().unwrap();
                reg.get(&id).map(|e| e.child.clone())
            };
            if let Some(handle) = handle {
                let mut guard = handle.lock().unwrap();
                if let Some(child) = guard.as_mut() {
                    let _ = child.kill();
                    let _ = child.wait();
                }
            }
            return json!({"ok": true});
        }

        let op = match (method, action) {
            ("DELETE", _) | ("POST", "quit") => Some(XOp::Quit(wid)),
            ("POST", "focus") => Some(XOp::Focus(wid)),
            ("POST", "mode") => {
                let mode = body
                    .get("mode")
                    .and_then(|v| v.as_str())
                    .unwrap_or("manual");
                registry.lock().unwrap().get_mut(&id).unwrap().mode = mode.to_string();
                return json!({"ok": true, "mode": mode});
            }
            ("POST", "size") => {
                let w = body.get("w").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
                let h = body.get("h").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
                if w > 0 && h > 0 {
                    Some(XOp::Resize { wid, w, h })
                } else {
                    None
                }
            }
            ("POST", "position") => {
                if body
                    .get("center")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false)
                {
                    Some(XOp::Move {
                        wid,
                        x: None,
                        y: None,
                    })
                } else {
                    let x = body.get("x").and_then(|v| v.as_i64()).map(|v| v as i32);
                    let y = body.get("y").and_then(|v| v.as_i64()).map(|v| v as i32);
                    Some(XOp::Move { wid, x, y })
                }
            }
            ("POST", "decorations") => {
                let visible = body
                    .get("visible")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true);
                Some(XOp::Decorations { wid, visible })
            }
            ("POST", "screenshot") => {
                let path = body
                    .get("path")
                    .and_then(|v| v.as_str())
                    .map(PathBuf::from)
                    .unwrap_or_else(|| PathBuf::from("/tmp/opencode/window.png"));
                let max_w = body
                    .get("max_width")
                    .and_then(|v| v.as_u64())
                    .map(|v| v as u32);
                #[cfg(unix)]
                {
                    let (reply_tx, reply_rx) = mpsc::channel();
                    let op = XOp::Screenshot {
                        wid,
                        path,
                        max_w,
                        reply: reply_tx,
                    };
                    let _ = xop_tx.send(op);
                    return reply_rx
                        .recv_timeout(Duration::from_secs(10))
                        .unwrap_or(json!({"ok": false, "error": "timeout"}));
                }
                #[cfg(not(unix))]
                {
                    let _ = (path, max_w);
                    return json!({"ok": false, "error": "screenshot precisa de X11"});
                }
            }
            _ => None,
        };
        if let Some(op) = op {
            #[cfg(unix)]
            let _ = xop_tx.send(op);
            #[cfg(not(unix))]
            let _ = op;
            return json!({"ok": true});
        }
        return json!({"error": "ação desconhecida"});
    }

    json!({"error": "rota não encontrada", "path": path})
}
