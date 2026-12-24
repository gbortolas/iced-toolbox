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
//! S04 trouxe o esqueleto (janela, stream, nav, geral); S05 os charts
//! de canvas (port do Chart cairo: easing de escala, stacked, mirror,
//! heat, hover) + as páginas cpu/mem/net. Discos/gpu/temps chegam no
//! S06, processos no S07, i18n + polish no S08.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use iced::border::Radius;
use iced::keyboard::{self, Key};
use iced::widget::operation;
use iced::widget::rule;
use iced::widget::{
    Button, Column, Container, PickList, Row, Space, Stack, button, column, container, row,
    scrollable, text, text_input,
};
use iced::{
    Background, Border, Center, Color, Element, Fill, Length, Padding, Size, Task, Theme,
    alignment::Horizontal, theme::Palette,
};
use serde_json::{Value, json};

use sm_core::backend::LinuxBackend;
use sm_core::gpu::{GpuInfo, read_gpus};
use sm_core::procs::{
    Order, ProcDetails, ProcRow, Signal, SortKey, kill_process, list_processes,
    read_process_details,
};
use sm_core::sampler::{Sampler, Snapshot};

mod charts;
mod i18n;
use charts::{AxisFmt, ChartData, DrawMode, Hist};
use i18n::{t, tf};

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
        (Page::Geral, "Overview"),
        (Page::Cpu, "CPU"),
        (Page::Mem, "Memory"),
        (Page::Net, "Network"),
        (Page::Disks, "Disks"),
        (Page::Gpu, "GPU"),
        (Page::Temps, "Temperatures"),
        (Page::Processos, "Processes"),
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

    /// `SYSTEM_MONITOR_PAGE=cpu` abre direto na página (o GTK tinha o
    /// SYSTEM_MONITOR_TAB; útil pra teste de campo e screenshots).
    fn from_env() -> Option<Page> {
        let slug = std::env::var("SYSTEM_MONITOR_PAGE").ok()?;
        Page::ALL
            .iter()
            .find(|(p, _)| p.slug() == slug)
            .map(|(p, _)| *p)
    }
}

// ---------------------------------------------------------------- messages

#[derive(Debug, Clone)]
pub enum Message {
    /// Tick de 250ms: pega o snapshot novo do stream, se houve.
    Tick,
    /// Teclapressionada (só chega o que nenhum widget focado comeu —
    /// `iced::event::listen` descarta Status::Captured).
    Key(Key, keyboard::Modifiers),
    /// Troca de página.
    GoTo(Page),
    /// Modo do chart de CPU: total / núcleos / heat.
    CpuMode(DrawMode),
    /// Interface do chart de rede ('auto' = soma de todas).
    NetIface(String),
    // ---- S07: processos
    /// Busca por nome/cmd/pid.
    ProcQuery(String),
    /// Cabeçalho de ordenação: mesma chave inverte, outra assume desc.
    ProcSort(GuiSort),
    /// Botão ↑/↓ inverte a ordem.
    ProcOrder,
    /// Lista | Árvore.
    ProcViewMode(bool),
    /// Recolher/expander tudo (modo árvore).
    ProcToggleAll,
    /// Recolher/expander um ramo.
    ProcCollapse(u32),
    /// Selecionar linha.
    ProcSelect(u32),
    /// ✕ da linha: pede confirmação de TERM.
    ProcAskKill(u32),
    /// Confirma o kill pendente.
    ProcKillGo,
    /// Cancela o kill pendente (ou fecha o drawer).
    ProcKillCancel,
    /// Duplo clique / menu: abre os detalhes.
    ProcDetails(u32),
    /// Fecha o drawer de detalhes.
    ProcDetailsClose,
    /// Matar pelo drawer.
    ProcDetailsKill(Signal),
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

/// Stream de GPU: o snapshot não carrega GPUs (o GTK também pagava um
/// thread próprio — nvidia-smi é subprocesso), então uma segunda
/// thread lê a cada 2s e a janela polla junto do Tick.
struct GpuStream {
    latest: Arc<Mutex<Vec<GpuInfo>>>,
    seq: Arc<AtomicU64>,
}

impl GpuStream {
    fn spawn() -> GpuStream {
        let latest: Arc<Mutex<Vec<GpuInfo>>> = Arc::new(Mutex::new(Vec::new()));
        let seq = Arc::new(AtomicU64::new(0));
        let l = Arc::clone(&latest);
        let s = Arc::clone(&seq);
        thread::spawn(move || {
            loop {
                let gpus = read_gpus(Path::new("/sys"));
                *l.lock().unwrap() = gpus;
                s.fetch_add(1, Ordering::Relaxed);
                thread::sleep(Duration::from_secs(2));
            }
        });
        GpuStream { latest, seq }
    }

    fn take(&self, seen: &mut u64) -> Option<Vec<GpuInfo>> {
        let now = self.seq.load(Ordering::Relaxed);
        if now == *seen {
            return None;
        }
        *seen = now;
        Some(self.latest.lock().unwrap().clone())
    }
}

/// Stream de processos: `list_processes` faz duas passadas em /proc
/// com delta de 0.5s (mesmo contrato do `processes --json` do CLI);
/// o loop dorme 1.5s entre rodadas (~2s de ciclo, como no GTK).
struct ProcStream {
    latest: Arc<Mutex<Vec<ProcRow>>>,
    seq: Arc<AtomicU64>,
}

impl ProcStream {
    fn spawn() -> ProcStream {
        let latest: Arc<Mutex<Vec<ProcRow>>> = Arc::new(Mutex::new(Vec::new()));
        let seq = Arc::new(AtomicU64::new(0));
        let l = Arc::clone(&latest);
        let s = Arc::clone(&seq);
        thread::spawn(move || {
            loop {
                let rows = list_processes(
                    Path::new("/proc"),
                    0.5,
                    SortKey::Cpu,
                    Order::Desc,
                    None,
                    None,
                )
                .unwrap_or_default();
                *l.lock().unwrap() = rows;
                s.fetch_add(1, Ordering::Relaxed);
                thread::sleep(Duration::from_millis(1500));
            }
        });
        ProcStream { latest, seq }
    }

    fn take(&self, seen: &mut u64) -> Option<Vec<ProcRow>> {
        let now = self.seq.load(Ordering::Relaxed);
        if now == *seen {
            return None;
        }
        *seen = now;
        Some(self.latest.lock().unwrap().clone())
    }
}

// ---------------------------------------------------------------- processos (view)

/// Chave de ordenação da tabela (o core só tem cpu/mem/name/pid; o
/// GTK também ordena por RSS).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GuiSort {
    #[default]
    Cpu,
    Mem,
    Rss,
    Name,
    Pid,
}

impl GuiSort {
    const ALL: [(GuiSort, &'static str); 5] = [
        (GuiSort::Cpu, "CPU %"),
        (GuiSort::Mem, "MEM %"),
        (GuiSort::Rss, "RSS"),
        (GuiSort::Name, "Nome"),
        (GuiSort::Pid, "PID"),
    ];

    fn cmp(self, a: &ProcRow, b: &ProcRow) -> std::cmp::Ordering {
        match self {
            GuiSort::Cpu => a.cpu.partial_cmp(&b.cpu).unwrap(),
            GuiSort::Mem => a.mem.partial_cmp(&b.mem).unwrap(),
            GuiSort::Rss => a.rss.cmp(&b.rss),
            GuiSort::Name => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
            GuiSort::Pid => a.pid.cmp(&b.pid),
        }
    }
}

/// Linha achata da hierarquia ppid (port do `_tree_rows` do GTK):
/// filhos ordenados por pid, ramos recolhidos cortados, órfãos e
/// ciclos viram raízes — nada some da lista.
struct TreeRow<'a> {
    row: &'a ProcRow,
    depth: usize,
    has_children: bool,
    collapsed: bool,
}

fn tree_rows<'a>(rows: &'a [ProcRow], collapsed: &HashSet<u32>) -> Vec<TreeRow<'a>> {
    let by_pid: HashMap<u32, usize> = rows.iter().enumerate().map(|(i, r)| (r.pid, i)).collect();
    let mut kids: HashMap<u32, Vec<usize>> = HashMap::new();
    for (i, r) in rows.iter().enumerate() {
        kids.entry(r.ppid).or_default().push(i);
    }
    for lst in kids.values_mut() {
        lst.sort_by_key(|&i| rows[i].pid);
    }

    // Membros de ciclo ppid (cadeia de pais que revisitam nó): sem
    // raiz, entram por último para não sumir.
    let mut state: HashMap<u32, u8> = HashMap::new();
    let mut in_cycle: HashSet<u32> = HashSet::new();
    for r in rows {
        let mut path: Vec<u32> = Vec::new();
        let mut cur = r.pid;
        while cur != 0 && state.get(&cur).copied().unwrap_or(0) == 0 {
            state.insert(cur, 1);
            path.push(cur);
            cur = by_pid.get(&cur).map(|&i| rows[i].ppid).unwrap_or(0);
        }
        if state.get(&cur).copied() == Some(1) {
            in_cycle.extend(path.iter().copied());
        }
        for pid in path {
            state.insert(pid, 2);
        }
    }

    let mut out: Vec<TreeRow<'a>> = Vec::with_capacity(rows.len());
    let mut seen: HashSet<u32> = HashSet::new();
    let mut stack: Vec<(usize, usize)> = Vec::new();
    // raízes: ppid 0 + órfãos (pai não está na lista)
    for (i, r) in rows.iter().enumerate() {
        if r.ppid == 0 || !by_pid.contains_key(&r.ppid) {
            stack.push((i, 0));
        }
    }
    while !stack.is_empty() || !in_cycle.is_empty() {
        if stack.is_empty() {
            let fresh: Vec<usize> = rows
                .iter()
                .enumerate()
                .filter(|(_, r)| !seen.contains(&r.pid) && in_cycle.contains(&r.pid))
                .map(|(i, _)| i)
                .collect();
            if fresh.is_empty() {
                break;
            }
            stack.extend(fresh.into_iter().map(|i| (i, 0)));
        }
        let (i, depth) = stack.remove(0);
        let r = &rows[i];
        if !seen.insert(r.pid) {
            continue;
        }
        let children = kids.get(&r.pid).map(Vec::as_slice).unwrap_or(&[]);
        out.push(TreeRow {
            row: r,
            depth,
            has_children: !children.is_empty(),
            collapsed: collapsed.contains(&r.pid),
        });
        // colapsado: a linha fica (com ▸), os filhos são cortados
        if !collapsed.contains(&r.pid) {
            let mut child_stack: Vec<(usize, usize)> =
                children.iter().map(|&c| (c, depth + 1)).collect();
            child_stack.append(&mut stack);
            stack = child_stack;
        }
    }
    out
}

// ---------------------------------------------------------------- app

pub struct App {
    page: Page,
    snap: Option<Snapshot>,
    seen: u64,
    stream: Stream,
    // charts (S05): histórico + easing de escala + estado das páginas
    hist_cpu: Hist,
    hist_freq: Hist,
    hist_mem: Hist,
    hist_net: Hist,
    cpu_shown: f64,
    freq_shown: f64,
    mem_shown: f64,
    net_shown: f64,
    cpu_mode: DrawMode,
    net_sel: String,
    ncore: usize,
    readout_cpu: String,
    readout_mem: String,
    readout_net: String,
    // S06: discos (chart I/O por mount) + GPUs (stream próprio)
    hist_disks: HashMap<String, charts::Hist>,
    disk_scale: HashMap<String, f64>,
    gpu_stream: GpuStream,
    gpu_seen: u64,
    gpus: Vec<GpuInfo>,
    gpu_hist: Vec<charts::Hist>,
    gpu_pw_hist: Vec<charts::Hist>,
    gpu_peak: Vec<f64>,
    // S07: processos
    proc_stream: ProcStream,
    proc_seen: u64,
    procs: Vec<ProcRow>,
    proc_query: String,
    proc_sort: GuiSort,
    proc_desc: bool,
    tree_mode: bool,
    collapsed: HashSet<u32>,
    selected_pid: Option<u32>,
    details: Option<ProcDetails>,
    kill_ask: Option<(u32, String)>,
    proc_status: String,
}

impl App {
    fn new() -> (App, Task<Message>) {
        let app = App {
            page: Page::from_env().unwrap_or_default(),
            snap: None,
            seen: 0,
            stream: Stream::spawn(false),
            hist_cpu: Hist::new(),
            hist_freq: Hist::new(),
            hist_mem: Hist::new(),
            hist_net: Hist::new(),
            cpu_shown: 0.0,
            freq_shown: 0.0,
            mem_shown: 0.0,
            net_shown: 0.0,
            cpu_mode: DrawMode::default(),
            net_sel: "auto".to_string(),
            ncore: 0,
            readout_cpu: String::new(),
            readout_mem: String::new(),
            readout_net: String::new(),
            hist_disks: HashMap::new(),
            disk_scale: HashMap::new(),
            gpu_stream: GpuStream::spawn(),
            gpu_seen: 0,
            gpus: Vec::new(),
            gpu_hist: Vec::new(),
            gpu_pw_hist: Vec::new(),
            gpu_peak: Vec::new(),
            proc_stream: ProcStream::spawn(),
            proc_seen: 0,
            procs: Vec::new(),
            proc_query: String::new(),
            proc_sort: GuiSort::default(),
            proc_desc: true,
            tree_mode: false,
            collapsed: HashSet::new(),
            selected_pid: None,
            details: None,
            kill_ask: None,
            proc_status: String::new(),
        };
        (app, Task::none())
    }

    fn update(&mut self, msg: Message) -> Task<Message> {
        match msg {
            Message::Tick => {
                if let Some(snap) = self.stream.take(&mut self.seen) {
                    self.ingest(&snap);
                    self.snap = Some(snap);
                }
                if let Some(gpus) = self.gpu_stream.take(&mut self.gpu_seen) {
                    self.gpu_hist.resize(gpus.len(), charts::Hist::new());
                    self.gpu_pw_hist.resize(gpus.len(), charts::Hist::new());
                    self.gpu_peak.resize(gpus.len(), 0.0);
                    for (i, g) in gpus.iter().enumerate() {
                        self.gpu_hist[i].push(&[g.util]);
                        self.gpu_pw_hist[i].push(&[g.power_w.unwrap_or(0.0)]);
                        if let Some(pw) = g.power_w {
                            // escala persegue o pico (mín 30 W)
                            self.gpu_peak[i] = self.gpu_peak[i].max(pw * 1.25).max(30.0);
                        }
                    }
                    self.gpus = gpus;
                }
                if let Some(rows) = self.proc_stream.take(&mut self.proc_seen) {
                    self.procs = rows;
                }
            }
            Message::Key(key, mods) => return self.on_key(key, mods),
            Message::GoTo(page) => self.page = page,
            Message::CpuMode(mode) => self.cpu_mode = mode,
            Message::NetIface(iface) => self.net_sel = iface,
            Message::ProcQuery(q) => self.proc_query = q,
            Message::ProcSort(key) => {
                if self.proc_sort == key {
                    self.proc_desc = !self.proc_desc;
                } else {
                    self.proc_sort = key;
                    self.proc_desc = true;
                }
            }
            Message::ProcOrder => self.proc_desc = !self.proc_desc,
            Message::ProcViewMode(tree) => self.tree_mode = tree,
            Message::ProcToggleAll => {
                if self.collapsed.is_empty() {
                    let parents: HashSet<u32> = self.procs.iter().map(|r| r.ppid).collect();
                    self.collapsed = self
                        .procs
                        .iter()
                        .map(|r| r.pid)
                        .filter(|pid| parents.contains(pid))
                        .collect();
                } else {
                    self.collapsed.clear();
                }
            }
            Message::ProcCollapse(pid) => {
                if !self.collapsed.remove(&pid) {
                    self.collapsed.insert(pid);
                }
            }
            Message::ProcSelect(pid) => self.selected_pid = Some(pid),
            Message::ProcAskKill(pid) => self.ask_kill(pid),
            Message::ProcKillGo => {
                if let Some((pid, name)) = self.kill_ask.take() {
                    let res = kill_process(pid, Signal::Term);
                    self.proc_status = if res.ok {
                        tf(
                            t("sig{} sent to {} ({})"),
                            &[&Signal::Term.number(), &name, &pid],
                        )
                    } else {
                        tf(
                            t("failed for {}: {}"),
                            &[&pid, &res.error.as_deref().unwrap_or("?")],
                        )
                    };
                    if res.ok && self.selected_pid == Some(pid) {
                        self.selected_pid = None;
                    }
                }
            }
            Message::ProcKillCancel => self.kill_ask = None,
            Message::ProcDetails(pid) => {
                if let Ok(Some(det)) = read_process_details(pid, Path::new("/proc")) {
                    self.details = Some(det);
                } else {
                    self.proc_status = tf(t("process {} is gone"), &[&pid]);
                }
            }
            Message::ProcDetailsClose => self.details = None,
            Message::ProcDetailsKill(sig) => {
                if let Some(det) = self.details.as_ref() {
                    let (pid, name) = (det.pid, det.name.clone());
                    let res = kill_process(pid, sig);
                    self.proc_status = if res.ok {
                        tf(t("sig{} sent to {} ({})"), &[&sig.number(), &name, &pid])
                    } else {
                        tf(
                            t("failed for {}: {}"),
                            &[&pid, &res.error.as_deref().unwrap_or("?")],
                        )
                    };
                    self.details = None;
                }
            }
        }
        Task::none()
    }

    /// Um snapshot novo chegou: alimenta os históricos, easa as
    // escalas e monta os readouts (a mesma matemática do _on_snap
    // GTK).
    fn ingest(&mut self, s: &Snapshot) {
        // CPU: núcleos + total destacada
        if self.ncore == 0 {
            self.ncore = s.cpu.cores.len();
        }
        let mut vals = s.cpu.cores.clone();
        vals.push(s.cpu.total);
        self.hist_cpu.push(&vals);
        self.cpu_shown = charts::ease(self.cpu_shown, 100.0);
        let freqs = &s.cpu.freq_cur;
        let avg_ghz = if freqs.is_empty() {
            0.0
        } else {
            freqs.iter().sum::<f64>() / freqs.len() as f64 / 1000.0
        };
        self.readout_cpu = format!(
            "{:.1}%{}",
            s.cpu.total,
            if freqs.is_empty() {
                String::new()
            } else {
                format!("  ·  {avg_ghz:.2} GHz")
            }
        );
        self.hist_freq.push(&[avg_ghz]);
        let fmax = s.cpu.freq_max.iter().copied().fold(0.0f64, f64::max);
        self.freq_shown = charts::ease(
            self.freq_shown,
            if fmax > 0.0 { fmax / 1000.0 } else { 1.0 },
        );

        // MEMÓRIA: app/cache/avail empilhados fechando no total
        let cache = s.mem.buffers as f64 + s.mem.cached as f64;
        let app = (s.mem.used as f64 - cache).max(0.0);
        let avail = (s.mem.total as f64 - app - cache).max(0.0);
        self.hist_mem.push(&[app, cache, avail]);
        self.mem_shown = charts::ease(self.mem_shown, s.mem.total as f64);
        self.readout_mem = format!(
            "{} / {}",
            charts::human_bytes(s.mem.used as f64),
            charts::human_bytes(s.mem.total as f64)
        );

        // REDE: 'auto' soma tudo; espelhado rx acima / −tx abaixo
        let mut ifaces: Vec<&str> = s.net.iter().map(|d| d.iface.as_str()).collect();
        ifaces.sort();
        let sel = if ifaces.contains(&self.net_sel.as_str()) {
            self.net_sel.as_str()
        } else {
            "auto"
        };
        let (rx, tx) = if sel == "auto" {
            (
                s.net.iter().map(|d| d.rx).sum(),
                s.net.iter().map(|d| d.tx).sum(),
            )
        } else {
            s.net
                .iter()
                .find(|d| d.iface == sel)
                .map(|d| (d.rx, d.tx))
                .unwrap_or((0.0, 0.0))
        };
        self.hist_net.push(&[rx, -tx]);
        self.net_shown = charts::ease(self.net_shown, rx.max(tx).max(10240.0) * 1.15);
        self.readout_net = if sel == "auto" {
            let mut top: Vec<_> = s.net.iter().filter(|d| d.rx + d.tx > 0.0).collect();
            top.sort_by(|a, b| (b.rx + b.tx).partial_cmp(&(a.rx + a.tx)).unwrap());
            top.truncate(3);
            if top.is_empty() {
                "—".to_string()
            } else {
                top.iter()
                    .map(|d| {
                        format!(
                            "{} {} ↓  {} ↑",
                            d.iface,
                            charts::human_bytes(d.rx),
                            charts::human_bytes(d.tx)
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("  ·  ")
            }
        } else {
            format!(
                "{}  {} ↓  {} ↑",
                sel,
                charts::human_bytes(rx),
                charts::human_bytes(tx)
            )
        };

        // DISCOS: um chart I/O por mount (read/write, escala peak×1.25)
        for d in &s.disks {
            let hist = self.hist_disks.entry(d.mount.clone()).or_default();
            hist.push(&[d.read_mbs, d.write_mbs]);
            let peak = self
                .disk_scale
                .entry(d.mount.clone())
                .or_insert(d.read_mbs.max(d.write_mbs).max(1.0) * 1.25);
            *peak = charts::ease(*peak, d.read_mbs.max(d.write_mbs).max(1.0) * 1.25);
        }
    }

    /// Abre o diálogo de kill de um pid (nome vindo da lista, ou o
    /// próprio pid se ela já sumiu).
    fn ask_kill(&mut self, pid: u32) {
        let name = self
            .procs
            .iter()
            .find(|r| r.pid == pid)
            .map(|r| r.name.clone())
            .unwrap_or_else(|| pid.to_string());
        self.kill_ask = Some((pid, name));
    }

    /// Atalhos de teclado (paridade GTK): `/` foca a busca, Delete mata
    /// a seleção, Esc fecha overlay / limpa a busca, F5 recarrega os
    /// detalhes, Ctrl+1..8 navegam. Só chega o que nenhum widget
    /// focado capturou (a busca focada digita `/` em vez de dar foco).
    fn on_key(&mut self, key: Key, mods: keyboard::Modifiers) -> Task<Message> {
        use iced::keyboard::key::Named;

        // characteres: Ctrl+1..8 navegam; `/` foca a busca (a barra
        // não é Named — vem como Character).
        if let Key::Character(c) = key.as_ref() {
            if mods.control() {
                if let Ok(idx) = c.parse::<usize>()
                    && (1..=8).contains(&idx)
                {
                    self.page = Page::ALL[idx - 1].0;
                    return Task::none();
                }
            } else if c == "/" && self.page == Page::Processos {
                return operation::focus(search_id());
            }
        }

        match key {
            Key::Named(Named::Escape) => {
                if self.kill_ask.is_some() {
                    self.kill_ask = None;
                } else if self.details.is_some() {
                    self.details = None;
                } else if !self.proc_query.is_empty() {
                    self.proc_query.clear();
                }
                Task::none()
            }
            Key::Named(Named::Delete) if self.page == Page::Processos => {
                if let Some(pid) = self.selected_pid {
                    self.ask_kill(pid);
                }
                Task::none()
            }
            Key::Named(Named::F5) => {
                if let Some(pid) = self.selected_pid {
                    match read_process_details(pid, Path::new("/proc")) {
                        Ok(Some(det)) => self.details = Some(det),
                        _ => self.proc_status = tf(t("process {} is gone"), &[&pid]),
                    }
                }
                Task::none()
            }
            _ => Task::none(),
        }
    }

    fn subscription(&self) -> iced::Subscription<Message> {
        let ticks = iced::time::every(Duration::from_millis(250)).map(|_| Message::Tick);
        // Teclado: KeyPressed que nenhum widget focado capturou (com a
        // busca focada, `/` Digita e o atalho nem dispara — sem conflito).
        let keys = iced::event::listen_with(|event, status, _window| {
            if let iced::Event::Keyboard(keyboard::Event::KeyPressed { key, modifiers, .. }) = event
                && status == iced::event::Status::Ignored
            {
                return Some(Message::Key(key, modifiers));
            }
            None
        });
        iced::Subscription::batch([ticks, keys])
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
            "gpus": self.gpus.len(),
        })
    }

    // ------------------------------------------------------------ view

    fn view(&self) -> Element<'_, Message> {
        let mut nav = Row::new().spacing(4);
        for (page, label) in Page::ALL {
            nav = nav.push(nav_button(t(label), page, self.page));
        }

        // Chips ao vivo no header (CPU/RAM, como os chip_* do GTK).
        let chips: Element<'_, Message> = match &self.snap {
            Some(s) => row![
                chip(format!("CPU {:.0}%", s.cpu.total)),
                chip(format!(
                    "RAM {}/{}",
                    charts::human_bytes(s.mem.used as f64),
                    charts::human_bytes(s.mem.total as f64)
                )),
            ]
            .spacing(6)
            .into(),
            None => Space::new().width(0).into(),
        };

        let header = row![
            text("System Monitor").size(17),
            chips,
            Space::new().width(Fill),
            nav,
        ]
        .spacing(10)
        .align_y(Center);

        let body = match self.page {
            Page::Geral => self.view_geral(),
            Page::Cpu => self.view_cpu(),
            Page::Mem => self.view_mem(),
            Page::Net => self.view_net(),
            Page::Disks => self.view_disks(),
            Page::Gpu => self.view_gpu(),
            Page::Temps => self.view_temps(),
            Page::Processos => self.view_processos(),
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
                t("MEMORY"),
                format!("{:.1} GiB", s.mem.used as f64 / GIB),
                tf(
                    t("of {} GiB · {} available"),
                    &[&(s.mem.total as f64 / GIB), &(s.mem.available as f64 / GIB),],
                ),
            ),
            metric(
                "SWAP",
                format!("{:.1} GiB", s.mem.swap_used as f64 / GIB),
                tf(t("of {} GiB"), &[&(s.mem.swap_total as f64 / GIB)]),
            ),
            metric(
                "UPTIME",
                human_uptime(s.uptime),
                t("since boot").to_string()
            ),
        ]
        .spacing(12);

        let net_card = card(
            t("NETWORK"),
            if s.net.is_empty() {
                text(t("— no interfaces")).color(MUTED).into()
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
                text(t("— no mounts")).color(MUTED).into()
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
            t("TEMPERATURES"),
            if s.temps.is_empty() && s.nvme.is_empty() {
                text(t("— no sensors")).color(MUTED).into()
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
            column![metrics, row![net_card, disks_card, temps_card].spacing(12),].spacing(12),
        )
        .into()
    }

    /// Séries do chart de CPU: um hue por núcleo + a total destacada.
    fn cpu_defs(&self) -> Vec<charts::SeriesDef> {
        let mut defs: Vec<charts::SeriesDef> = (0..self.ncore)
            .map(|i| charts::SeriesDef {
                name: format!("core{i}"),
                color: charts::core_color(i, self.ncore),
                width: 1.0,
            })
            .collect();
        defs.push(charts::SeriesDef {
            name: "total".to_string(),
            color: charts::TOTAL,
            width: 2.2,
        });
        defs
    }

    /// Página CPU: chart de núcleos + total (Total/Cores/Heat) e o
    /// chart fino de frequência média abaixo.
    fn view_cpu(&self) -> Element<'_, Message> {
        let data = ChartData {
            defs: self.cpu_defs(),
            values: self.hist_cpu.rows(),
            scale: self.cpu_shown.max(1e-9),
            mirror: false,
            stacked: false,
            mode: Some(self.cpu_mode),
            fmt: AxisFmt::Percent,
            readout: self.readout_cpu.clone(),
        };

        let mut modes = Row::new().spacing(4);
        for (mode, label) in [
            (DrawMode::Total, "Total"),
            (DrawMode::Cores, "Cores"),
            (DrawMode::Heat, "Heat"),
        ] {
            modes = modes.push(pill(
                t(label),
                self.cpu_mode == mode,
                Message::CpuMode(mode),
            ));
        }

        let freq = ChartData {
            defs: vec![charts::SeriesDef {
                name: "freq".to_string(),
                color: charts::FREQ,
                width: 1.6,
            }],
            values: self.hist_freq.rows(),
            scale: self.freq_shown.max(1e-9),
            mirror: false,
            stacked: false,
            mode: None,
            fmt: AxisFmt::Ghz,
            readout: String::new(),
        };

        scrollable(card(
            "CPU",
            column![
                charts::chart(data, 300.0),
                modes,
                text(t("average frequency")).size(12).color(MUTED),
                charts::chart(freq, 72.0),
            ]
            .spacing(10)
            .into(),
        ))
        .into()
    }

    /// Página memória: empilhado app/cache/disponível + faixa de swap.
    fn view_mem(&self) -> Element<'_, Message> {
        let Some(s) = &self.snap else {
            return reading();
        };

        let data = ChartData {
            defs: vec![
                charts::SeriesDef {
                    name: "app".to_string(),
                    color: charts::MEM_APP,
                    width: 1.4,
                },
                charts::SeriesDef {
                    name: "cache".to_string(),
                    color: charts::MEM_CACHE,
                    width: 1.4,
                },
                charts::SeriesDef {
                    name: "avail".to_string(),
                    color: charts::MEM_AVAIL,
                    width: 1.4,
                },
            ],
            values: self.hist_mem.rows(),
            scale: self.mem_shown.max(1e-9),
            mirror: false,
            stacked: true,
            mode: None,
            fmt: AxisFmt::Bytes(""),
            readout: self.readout_mem.clone(),
        };

        let swap: Element<'_, Message> = if s.mem.swap_total > 0 {
            let frac = s.mem.swap_used as f64 / s.mem.swap_total as f64;
            column![
                row![
                    text("swap").size(12).color(MUTED),
                    Space::new().width(Fill),
                    text(format!(
                        "{} / {}",
                        charts::human_bytes(s.mem.swap_used as f64),
                        charts::human_bytes(s.mem.swap_total as f64)
                    ))
                    .size(12)
                    .color(MUTED),
                ],
                level_bar(frac),
            ]
            .spacing(4)
            .into()
        } else {
            row![
                text("swap").size(12).color(MUTED),
                Space::new().width(Fill),
                text("—").size(12).color(MUTED),
            ]
            .into()
        };

        scrollable(card(
            "MEMÓRIA",
            column![charts::chart(data, 300.0), swap].spacing(10).into(),
        ))
        .into()
    }

    /// Página rede: rx acima / tx abaixo do zero + seletor de iface.
    fn view_net(&self) -> Element<'_, Message> {
        let mut ifaces: Vec<String> = self
            .snap
            .as_ref()
            .map(|s| s.net.iter().map(|d| d.iface.clone()).collect())
            .unwrap_or_default();
        ifaces.sort();
        let options: Vec<String> = std::iter::once("auto".to_string()).chain(ifaces).collect();
        let sel = if options.contains(&self.net_sel) {
            self.net_sel.clone()
        } else {
            "auto".to_string()
        };

        let picker = PickList::new(options, Some(sel), Message::NetIface).text_size(13);

        let data = ChartData {
            defs: vec![
                charts::SeriesDef {
                    name: "rx".to_string(),
                    color: charts::NET_RX,
                    width: 1.6,
                },
                charts::SeriesDef {
                    name: "tx".to_string(),
                    color: charts::NET_TX,
                    width: 1.6,
                },
            ],
            values: self.hist_net.rows(),
            scale: self.net_shown.max(1e-9),
            mirror: true,
            stacked: false,
            mode: None,
            fmt: AxisFmt::Bytes("/s"),
            readout: self.readout_net.clone(),
        };

        scrollable(card(
            "REDE",
            column![
                row![text("iface").size(12).color(MUTED), picker],
                charts::chart(data, 320.0),
            ]
            .spacing(10)
            .into(),
        ))
        .into()
    }

    /// Página discos: um bloco por mount — ocupação + nível + chart
    /// I/O (read/write em MB/s).
    fn view_disks(&self) -> Element<'_, Message> {
        let Some(s) = &self.snap else {
            return reading();
        };

        let blocks: Vec<Element<'_, Message>> = s
            .disks
            .iter()
            .map(|d| {
                let total = d.total as f64;
                let frac = if total > 0.0 {
                    (d.used as f64 / total).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let values = self
                    .hist_disks
                    .get(&d.mount)
                    .map(|h| h.rows())
                    .unwrap_or_default();
                let data = ChartData {
                    defs: vec![
                        charts::SeriesDef {
                            name: "read".to_string(),
                            color: charts::NET_RX,
                            width: 1.4,
                        },
                        charts::SeriesDef {
                            name: "write".to_string(),
                            color: charts::NET_TX,
                            width: 1.4,
                        },
                    ],
                    values,
                    scale: self.disk_scale.get(&d.mount).copied().unwrap_or(1.0),
                    mirror: false,
                    stacked: false,
                    mode: None,
                    fmt: AxisFmt::Mbs,
                    readout: String::new(),
                };
                column![
                    row![
                        text(trunc(&d.mount, 24)).size(14),
                        Space::new().width(Fill),
                        text(format!(
                            "{:.0}% de {}",
                            frac * 100.0,
                            charts::human_bytes(d.total as f64)
                        ))
                        .size(12)
                        .color(MUTED),
                    ]
                    .align_y(Center),
                    text(format!(
                        "↓ {:.1}M/s   ↑ {:.1}M/s   ·   util {:.0}%",
                        d.read_mbs, d.write_mbs, d.util_pct
                    ))
                    .size(12)
                    .color(MUTED),
                    level_bar(frac),
                    charts::chart(data, 110.0),
                ]
                .spacing(6)
                .into()
            })
            .collect();

        scrollable(card(
            t("DISKS"),
            Column::from_iter(blocks).spacing(14).into(),
        ))
        .into()
    }

    /// Página GPU: util + potência por card, barra de VRAM.
    fn view_gpu(&self) -> Element<'_, Message> {
        if self.gpus.is_empty() {
            return card(
                "GPU",
                column![
                    text(t("no supported GPU (nvidia-smi / amdgpu)"))
                        .size(13)
                        .color(MUTED)
                ]
                .spacing(10)
                .into(),
            )
            .into();
        }

        let blocks: Vec<Element<'_, Message>> = self
            .gpus
            .iter()
            .enumerate()
            .map(|(i, g)| {
                let util = ChartData {
                    defs: vec![charts::SeriesDef {
                        name: "util".to_string(),
                        color: charts::TOTAL,
                        width: 1.8,
                    }],
                    values: self.gpu_hist.get(i).map(|h| h.rows()).unwrap_or_default(),
                    scale: 100.0,
                    mirror: false,
                    stacked: false,
                    mode: None,
                    fmt: AxisFmt::Percent,
                    readout: String::new(),
                };
                let power = ChartData {
                    defs: vec![charts::SeriesDef {
                        name: t("power").to_string(),
                        color: charts::FREQ,
                        width: 1.6,
                    }],
                    values: self
                        .gpu_pw_hist
                        .get(i)
                        .map(|h| h.rows())
                        .unwrap_or_default(),
                    scale: self.gpu_peak.get(i).copied().unwrap_or(30.0).max(30.0),
                    mirror: false,
                    stacked: false,
                    mode: None,
                    fmt: AxisFmt::Watts,
                    readout: String::new(),
                };

                let mut stats = format!("{:.0}%", g.util);
                if g.temp > 0.0 {
                    stats.push_str(&format!("  ·  {:.0}°C", g.temp));
                }
                if let Some(pw) = g.power_w {
                    stats.push_str(&format!("  ·  {:.0}W", pw));
                }
                let memfrac = if g.mem_total > 0.0 {
                    g.mem_used / g.mem_total
                } else {
                    0.0
                };

                column![
                    row![
                        text(g.name.clone()).size(14),
                        Space::new().width(Fill),
                        text(stats).size(12).color(MUTED),
                    ]
                    .align_y(Center),
                    charts::chart(util, 110.0),
                    row![
                        text("VRAM").size(12).color(MUTED),
                        Space::new().width(Fill),
                        text(format!(
                            "{} / {}",
                            charts::human_bytes(g.mem_used),
                            charts::human_bytes(g.mem_total)
                        ))
                        .size(12)
                        .color(MUTED),
                    ]
                    .align_y(Center),
                    level_bar(memfrac),
                    text(t("power")).size(12).color(MUTED),
                    charts::chart(power, 72.0),
                ]
                .spacing(6)
                .into()
            })
            .collect();

        scrollable(card("GPU", Column::from_iter(blocks).spacing(14).into())).into()
    }

    /// Página temperaturas: uma linha por sensor (≥70 âmbar, ≥85
    /// quente), NVMe junto.
    fn view_temps(&self) -> Element<'_, Message> {
        let Some(s) = &self.snap else {
            return reading();
        };

        let mut rows: Vec<Element<'_, Message>> = Vec::new();
        let push_temp = |rows: &mut Vec<Element<'_, Message>>, key: String, v: f64| {
            let color = if v >= 85.0 {
                Color::from_rgb(0.94, 0.42, 0.35)
            } else if v >= 70.0 {
                Color::from_rgb(0.95, 0.72, 0.32)
            } else {
                TEXT
            };
            rows.push(
                row![
                    text(key).size(13),
                    Space::new().width(Fill),
                    text(format!("{v:.0}°C")).size(13).color(color),
                ]
                .align_y(Center)
                .into(),
            );
        };
        for (key, v) in &s.temps {
            push_temp(&mut rows, key.clone(), *v);
        }
        for (key, v) in &s.nvme {
            push_temp(&mut rows, key.clone(), *v);
        }

        scrollable(card(
            t("TEMPERATURES"),
            if rows.is_empty() {
                column![text("—").size(13).color(MUTED)].spacing(10).into()
            } else {
                Column::from_iter(rows).spacing(8).into()
            },
        ))
        .into()
    }

    /// Página processos: toolbar (busca/ordenar/árvore) + tabela com
    /// ✕ de kill, drawer de detalhes e diálogo de confirmação — tudo
    /// via `Stack` (o GTK pagava ColumnView + PopoverMenu + janela).
    fn view_processos(&self) -> Element<'_, Message> {
        // ---- linhas: busca → sort estável → árvore opcional
        let q = self.proc_query.trim().to_lowercase();
        let mut rows: Vec<&ProcRow> = if q.is_empty() {
            self.procs.iter().collect()
        } else {
            self.procs
                .iter()
                .filter(|r| {
                    r.name.to_lowercase().contains(&q)
                        || r.cmd.to_lowercase().contains(&q)
                        || r.pid.to_string().contains(&q)
                })
                .collect()
        };
        // ordem estável: pré-ordena por PID e o sort estável mantém
        // empates (CPU% idêntico é a norma) sem fazer a lista dançar.
        rows.sort_by_key(|r| r.pid);
        rows.sort_by(|a, b| {
            let ord = self.proc_sort.cmp(a, b);
            if self.proc_desc { ord.reverse() } else { ord }
        });

        let tree: Vec<TreeRow<'_>> = if self.tree_mode && q.is_empty() {
            tree_rows(&self.procs, &self.collapsed)
                .into_iter()
                .filter(|tr| rows.iter().any(|r| r.pid == tr.row.pid))
                .collect()
        } else {
            Vec::new()
        };

        // ---- toolbar
        let mut sort_pills = Row::new().spacing(4);
        for (key, label) in GuiSort::ALL {
            let arrow = if self.proc_sort == key {
                if self.proc_desc { " ↓" } else { " ↑" }
            } else {
                ""
            };
            sort_pills = sort_pills.push(pill(
                format!("{}{arrow}", t(label)),
                self.proc_sort == key,
                Message::ProcSort(key),
            ));
        }
        let view_pills = row![
            pill(t("List"), !self.tree_mode, Message::ProcViewMode(false)),
            pill(t("Tree"), self.tree_mode, Message::ProcViewMode(true)),
        ]
        .spacing(4);
        let collapse_pill: Element<'_, Message> = if self.tree_mode {
            pill(
                if self.collapsed.is_empty() {
                    t("collapse all")
                } else {
                    t("expand all")
                },
                false,
                Message::ProcToggleAll,
            )
            .into()
        } else {
            Space::new().width(0).into()
        };

        let toolbar = column![
            row![
                text_input(t("search processes…"), &self.proc_query)
                    .id(search_id())
                    .on_input(Message::ProcQuery)
                    .padding([7.0, 12.0])
                    .size(13)
                    .width(Fill)
                    .style(
                        |_theme: &Theme, _status: text_input::Status| text_input::Style {
                            background: Background::Color(CARD),
                            border: Border {
                                width: 1.0,
                                radius: Radius::new(8.0),
                                color: BORDER,
                            },
                            icon: MUTED,
                            placeholder: MUTED,
                            selection: ACCENT,
                            value: TEXT,
                        }
                    ),
                sort_pills,
                view_pills,
                pill(
                    if self.proc_desc { "↓" } else { "↑" },
                    false,
                    Message::ProcOrder
                ),
                collapse_pill,
            ]
            .spacing(6)
            .align_y(Center),
        ]
        .spacing(6);

        let status: Element<'_, Message> = if self.proc_status.is_empty() {
            // contador do que está na tela (a busca filtra, o total não)
            text(tf(t("{} processes"), &[&rows.len()]))
                .size(12)
                .color(MUTED)
                .into()
        } else {
            text(self.proc_status.clone()).size(12).color(ACCENT).into()
        };

        // ---- tabela
        let header = row![
            cell(t("PID"), 74, Horizontal::Right),
            cell(t("USER"), 120, Horizontal::Left),
            cell(t("CPU %"), 62, Horizontal::Right),
            cell(t("MEM %"), 62, Horizontal::Right),
            cell(t("RSS"), 84, Horizontal::Right),
            cell(t("ST"), 36, Horizontal::Left),
            cell(t("NAME"), Fill, Horizontal::Left),
            Space::new().width(34),
        ]
        .spacing(6)
        .align_y(Center);

        let mut table = Column::new().spacing(1);
        table = table.push(header);
        table = table.push(rule::horizontal(1).style(|theme| rule::Style {
            color: BORDER,
            ..rule::default(theme)
        }));

        if tree.is_empty() {
            for r in rows {
                table = table.push(self.proc_line_inner(r, None));
            }
        } else {
            for tr in &tree {
                table = table.push(self.proc_line_inner(tr.row, Some(tr)));
            }
        }

        let body: Element<'_, Message> =
            column![toolbar, status, scrollable(table).height(Length::Fill),]
                .spacing(8)
                .into();

        // ---- overlays (Stack): drawer de detalhes, diálogo de kill
        let mut stack: Stack<'_, Message> = Stack::new();
        stack = stack.push(body);

        if let Some(det) = self.details.clone() {
            let drawer: Element<'_, Message> = container(details_drawer(&det))
                .width(Fill)
                .height(Fill)
                .align_x(Horizontal::Right)
                .into();
            stack = stack.push(drawer);
        }

        if let Some((pid, name)) = self.kill_ask.clone() {
            let mut dlg: Stack<'_, Message> = Stack::new();
            dlg = dlg.push(backdrop(Message::ProcKillCancel));
            let centered: Element<'_, Message> = container(
                container(
                    column![
                        text(t("kill process?")).size(15),
                        text(format!("{name}  (pid {pid})")).size(13).color(MUTED),
                        row![
                            Space::new().width(Fill),
                            pill(t("Cancel"), false, Message::ProcKillCancel),
                            pill(t("Kill"), true, Message::ProcKillGo),
                        ]
                        .spacing(6),
                    ]
                    .spacing(8),
                )
                .padding(18)
                .width(380)
                .style(|_| container::Style {
                    background: Some(Background::Color(CARD)),
                    border: Border {
                        width: 1.0,
                        radius: Radius::new(12.0),
                        color: BORDER,
                    },
                    ..Default::default()
                }),
            )
            .width(Fill)
            .height(Fill)
            .center_x(Fill)
            .center_y(Fill)
            .into();
            dlg = dlg.push(centered);
            let dialog: Element<'_, Message> = dlg.width(Fill).height(Fill).into();
            stack = stack.push(dialog);
        }

        stack.width(Fill).height(Fill).into()
    }

    /// Linha da tabela: modo lista (`tr = None`) ou árvore (indent +
    /// triângulo de ramo).
    fn proc_line_inner<'a>(
        &self,
        r: &'a ProcRow,
        tr: Option<&TreeRow<'a>>,
    ) -> Element<'a, Message> {
        let sel = self.selected_pid == Some(r.pid);
        let depth = tr.map(|t| t.depth).unwrap_or(0);

        // NOME clicável: abre o drawer de detalhes (o GTK usava duplo
        // clique + menu de contexto; aqui o botão interno vence o da
        // linha). Triângulo de ramo é irmão, não filho.
        let name_cell: Element<'a, Message> = match tr {
            Some(t) => {
                let indent: Element<'a, Message> = if depth > 0 {
                    Space::new()
                        .width(Length::Fixed((depth * 14) as f32))
                        .into()
                } else {
                    Space::new().width(0).into()
                };
                let toggle: Element<'a, Message> = if t.has_children {
                    Button::new(
                        text(if t.collapsed { "▸" } else { "▾" })
                            .size(12)
                            .color(MUTED),
                    )
                    .padding([0.0, 4.0])
                    .on_press(Message::ProcCollapse(r.pid))
                    .style(|_theme: &Theme, status: button::Status| button::Style {
                        background: Some(Background::Color(match status {
                            button::Status::Hovered => HOVER,
                            _ => Color::TRANSPARENT,
                        })),
                        text_color: TEXT,
                        border: Border {
                            width: 0.0,
                            radius: Radius::new(4.0),
                            color: Color::TRANSPARENT,
                        },
                        ..Default::default()
                    })
                    .into()
                } else {
                    Space::new().width(20).into()
                };
                row![
                    indent,
                    toggle,
                    Button::new(
                        row![text(r.name.clone()).size(13), Space::new().width(Fill),]
                            .spacing(4)
                            .align_y(Center)
                    )
                    .padding([0.0, 4.0])
                    .width(Fill)
                    .on_press(Message::ProcDetails(r.pid))
                    .style(ghost_button),
                ]
                .spacing(4)
                .align_y(Center)
                .into()
            }
            None => Button::new(
                row![text(r.name.clone()).size(13), Space::new().width(Fill)]
                    .spacing(4)
                    .align_y(Center),
            )
            .padding([0.0, 4.0])
            .width(Fill)
            .on_press(Message::ProcDetails(r.pid))
            .style(ghost_button)
            .into(),
        };

        let line = row![
            container(text(r.pid.to_string()).size(13).color(MUTED))
                .width(74)
                .align_x(Horizontal::Right),
            container(text(r.user.clone()).size(13)).width(120),
            container(text(format!("{:.1}", r.cpu)).size(13))
                .width(62)
                .align_x(Horizontal::Right),
            container(text(format!("{:.1}", r.mem)).size(13))
                .width(62)
                .align_x(Horizontal::Right),
            container(
                text(charts::human_bytes(r.rss as f64))
                    .size(13)
                    .color(MUTED)
            )
            .width(84)
            .align_x(Horizontal::Right),
            container(text(r.state.clone()).size(13).color(MUTED)).width(36),
            container(name_cell).width(Fill),
            Button::new(text("✕").size(12).color(MUTED))
                .padding([2.0, 9.0])
                .on_press(Message::ProcAskKill(r.pid))
                .style(|_theme: &Theme, status: button::Status| button::Style {
                    background: Some(Background::Color(match status {
                        button::Status::Hovered => Color::from_rgba(0.9, 0.35, 0.3, 0.85),
                        _ => Color::TRANSPARENT,
                    })),
                    text_color: if status == button::Status::Hovered {
                        Color::WHITE
                    } else {
                        MUTED
                    },
                    border: Border {
                        width: 1.0,
                        radius: Radius::new(6.0),
                        color: if status == button::Status::Hovered {
                            Color::TRANSPARENT
                        } else {
                            BORDER
                        },
                    },
                    ..Default::default()
                }),
        ]
        .spacing(6)
        .align_y(Center);

        Button::new(line)
            .padding([3.0, 8.0])
            .width(Fill)
            .on_press(Message::ProcSelect(r.pid))
            .style(
                move |_theme: &Theme, status: button::Status| button::Style {
                    background: Some(Background::Color(if sel {
                        Color::from_rgba(0.35, 0.55, 0.95, 0.16)
                    } else {
                        match status {
                            button::Status::Hovered => HOVER,
                            _ => Color::TRANSPARENT,
                        }
                    })),
                    text_color: TEXT,
                    border: Border {
                        width: if sel { 1.0 } else { 0.0 },
                        radius: Radius::new(6.0),
                        color: if sel {
                            Color::from_rgba(0.35, 0.55, 0.95, 0.5)
                        } else {
                            Color::TRANSPARENT
                        },
                    },
                    ..Default::default()
                },
            )
            .into()
    }
}

// ---------------------------------------------------------------- widgets

/// Pill de navegação/modo (mesmo style; o msg vem pronto).
fn pill(label: impl Into<String>, active: bool, msg: Message) -> Button<'static, Message> {
    Button::new(text(label.into()).size(13))
        .padding([6.0, 12.0])
        .on_press(msg)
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

fn nav_button(label: &'static str, page: Page, current: Page) -> Button<'static, Message> {
    pill(label, page == current, Message::GoTo(page))
}

/// Barra de nível (swap): trilha escura + preenchimento ACCENT na
/// fração dada. FillPortion nos dois lados = proporção exata; com 0%
/// só a trilha (FillPortion(0) comeria tudo no layout do iced).
fn level_bar(fraction: f64) -> Row<'static, Message> {
    let pct = (fraction.clamp(0.0, 1.0) * 100.0).round() as u16;
    let mut bar = row![
        container(Space::new())
            .height(6)
            .width(Length::FillPortion(100 - pct))
            .style(|_| container::Style {
                background: Some(Background::Color(Color::from_rgb(0.14, 0.155, 0.19))),
                border: Border {
                    width: 1.0,
                    radius: Radius::new(3.0),
                    color: BORDER,
                },
                ..Default::default()
            }),
    ]
    .spacing(0);
    if pct > 0 {
        bar = bar.push(
            container(Space::new())
                .height(6)
                .width(Length::FillPortion(pct))
                .style(|_| container::Style {
                    background: Some(Background::Color(ACCENT)),
                    border: Border {
                        width: 1.0,
                        radius: Radius::new(3.0),
                        color: ACCENT,
                    },
                    ..Default::default()
                }),
        );
    }
    bar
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
        column![text(t("reading /proc and /sys …")).size(15).color(MUTED),]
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

/// Id fixo do campo de busca (o atalho `/` foca por ele).
fn search_id() -> iced::widget::Id {
    iced::widget::Id::new("sm-search")
}

/// Chip de status do header (CPU/RAM ao vivo, como os chip_* do GTK).
fn chip(label: String) -> Container<'static, Message> {
    container(text(label).size(12).color(MUTED))
        .padding([3.0, 10.0])
        .style(|_| container::Style {
            background: Some(Background::Color(CARD)),
            border: Border {
                width: 1.0,
                radius: Radius::new(999.0),
                color: BORDER,
            },
            ..Default::default()
        })
}

fn cell(
    label: &'static str,
    width: impl Into<Length>,
    align: Horizontal,
) -> Container<'static, Message> {
    container(text(label).size(11).color(MUTED))
        .width(width)
        .align_x(align)
}

/// Botão fantasma (hover suave): nome de processo etc.
fn ghost_button(_theme: &Theme, status: button::Status) -> button::Style {
    button::Style {
        background: Some(Background::Color(match status {
            button::Status::Hovered => HOVER,
            _ => Color::TRANSPARENT,
        })),
        text_color: TEXT,
        border: Border {
            width: 0.0,
            radius: Radius::new(4.0),
            color: Color::TRANSPARENT,
        },
        ..Default::default()
    }
}

/// Backdrop transparente que captura o clique (fecha o diálogo).
fn backdrop<'a>(msg: Message) -> Button<'a, Message> {
    Button::new(Space::new().width(Fill).height(Fill))
        .width(Fill)
        .height(Fill)
        .on_press(msg)
        .style(|_theme: &Theme, _status: button::Status| button::Style {
            background: Some(Background::Color(Color::from_rgba(0.0, 0.0, 0.0, 0.45))),
            text_color: TEXT,
            border: Border {
                width: 0.0,
                radius: Radius::new(0.0),
                color: Color::TRANSPARENT,
            },
            ..Default::default()
        })
}

/// Drawer de detalhes do processo (o "segunda janela" do GTK): campos
/// de /proc + botões de kill no pé.
fn details_drawer(det: &ProcDetails) -> Container<'static, Message> {
    let field = |label: String, value: String| -> Element<'static, Message> {
        column![text(label).size(11).color(MUTED), text(value).size(13)]
            .spacing(2)
            .into()
    };

    let mut fields: Vec<Element<'static, Message>> = Vec::new();
    let add = |label: &str, value: String, fields: &mut Vec<Element<'static, Message>>| {
        fields.push(field(label.to_string(), value));
    };
    add("PID", det.pid.to_string(), &mut fields);
    add("PPID", det.ppid.to_string(), &mut fields);
    add(t("USER"), det.user.clone(), &mut fields);
    add(t("STATE"), det.state.clone(), &mut fields);
    add(t("THREADS"), det.threads.to_string(), &mut fields);
    add(
        t("START"),
        det.elapsed
            .map(|e| charts::fmt_ago(e as i64))
            .unwrap_or("—".into()),
        &mut fields,
    );
    add("RSS", charts::human_bytes(det.rss as f64), &mut fields);
    add("VSZ", charts::human_bytes(det.vsz as f64), &mut fields);
    add(
        "I/O ↓",
        charts::human_bytes(det.io.read as f64),
        &mut fields,
    );
    add(
        "I/O ↑",
        charts::human_bytes(det.io.write as f64),
        &mut fields,
    );
    add("EXE", or_dash(&det.exe), &mut fields);
    add("CWD", or_dash(&det.cwd), &mut fields);
    add("CMD", det.cmd.clone(), &mut fields);

    container(
        column![
            row![
                text(format!("{} — {}", det.name, det.pid)).size(15),
                Space::new().width(Fill),
                Button::new(text("✕").size(13).color(MUTED))
                    .padding([2.0, 9.0])
                    .on_press(Message::ProcDetailsClose)
                    .style(|_theme: &Theme, status: button::Status| button::Style {
                        background: Some(Background::Color(match status {
                            button::Status::Hovered => HOVER,
                            _ => Color::TRANSPARENT,
                        })),
                        text_color: TEXT,
                        border: Border {
                            width: 1.0,
                            radius: Radius::new(6.0),
                            color: BORDER,
                        },
                        ..Default::default()
                    }),
            ]
            .align_y(Center),
            rule::horizontal(1).style(|theme| rule::Style {
                color: BORDER,
                ..rule::default(theme)
            }),
            container(scrollable(Column::from_iter(fields).spacing(10)))
                .padding([4.0, 0.0])
                .height(Length::Fill),
            rule::horizontal(1).style(|theme| rule::Style {
                color: BORDER,
                ..rule::default(theme)
            }),
            row![
                pill(
                    t("Kill (TERM)"),
                    false,
                    Message::ProcDetailsKill(Signal::Term)
                ),
                pill(
                    t("Kill (-9)"),
                    false,
                    Message::ProcDetailsKill(Signal::Kill)
                ),
            ]
            .spacing(6),
        ]
        .spacing(10),
    )
    .padding(16)
    .width(480)
    .height(Fill)
    .style(|_| container::Style {
        background: Some(Background::Color(CARD)),
        border: Border {
            width: 1.0,
            radius: Radius::new(0.0),
            color: BORDER,
        },
        ..Default::default()
    })
}

fn or_dash(s: &str) -> String {
    if s.is_empty() {
        "—".to_string()
    } else {
        s.to_string()
    }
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
