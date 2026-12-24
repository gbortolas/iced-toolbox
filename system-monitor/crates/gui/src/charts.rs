//! charts.rs — o chart de canvas do monitor (port do `Chart` cairo da
//! UI GTK).
//!
//! Séries = `[SeriesDef]` + `values` (uma coluna por série, mais
//! recente à direita); o eixo Y tem teto alvo com easing (sobe rápido,
//! desce devagar) pra não pulsar a cada tick. Modos: linha simples,
//! empilhado (mem), espelhado (rede: rx acima / tx abaixo do zero) e
//! heat (faixas por núcleo, azul→vermelho). Hover vira crosshair +
//! tooltip; legenda no canto superior direito; readout no canto
//! superior esquerdo.

use std::collections::VecDeque;

use iced::widget::canvas::{self, Frame, Path, Stroke, Text, gradient};
use iced::{Color, Length, Pixels, Point, Rectangle, Size};

/// Pontos de histórico: 2 minutos a 1 Hz.
pub const CAP: usize = 120;

// ------------------------------------------------------------- paleta

pub const GRID: Color = Color::from_rgb(0.55, 0.57, 0.62);
/// A linha total da CPU: branco quase puro, grossa.
pub const TOTAL: Color = Color::from_rgb(0.98, 0.98, 1.0);
pub const FREQ: Color = Color::from_rgb(0.42, 0.75, 0.92);
pub const MEM_APP: Color = Color::from_rgb(0.45, 0.72, 0.95);
pub const MEM_CACHE: Color = Color::from_rgb(0.51, 0.75, 0.47);
pub const MEM_AVAIL: Color = Color::from_rgb(0.55, 0.58, 0.63);
pub const NET_RX: Color = Color::from_rgb(0.45, 0.85, 0.55);
pub const NET_TX: Color = Color::from_rgb(0.95, 0.62, 0.28);

fn alpha(c: Color, a: f32) -> Color {
    Color::from_rgba(c.r, c.g, c.b, a)
}

/// hsv → rgb (o `hue(i, count)` da UI GTK: roda o arco inteiro pelos
/// núcleos, saturação/valor fixos).
pub fn core_color(i: usize, count: usize) -> Color {
    let h = (i as f32 / count.max(1) as f32) % 1.0;
    let (s, v) = (0.62, 0.85);
    let seg = (h * 6.0).floor();
    let f = h * 6.0 - seg;
    let p = v * (1.0 - s);
    let q = v * (1.0 - f * s);
    let t = v * (1.0 - (1.0 - f) * s);
    let (r, g, b) = match seg as i32 {
        0 => (v, t, p),
        1 => (q, v, p),
        2 => (p, v, t),
        3 => (p, q, v),
        4 => (t, p, v),
        _ => (v, p, q),
    };
    Color::from_rgb(r, g, b)
}

// ------------------------------------------------------------- formatters

/// Bytes → '512', '2.0K', '1.5G' (rótulos de eixo, sem espaço).
pub fn short_bytes(n: f64) -> String {
    let mut v = n;
    for unit in ["", "K", "M", "G", "T"] {
        if v.abs() < 1024.0 || unit == "T" {
            return if unit.is_empty() {
                format!("{v:.0}{unit}")
            } else {
                format!("{v:.1}{unit}")
            };
        }
        v /= 1024.0;
    }
    unreachable!()
}

/// Bytes → '512 B', '2.0 KiB', '1.5 GiB' (readouts e labels).
pub fn human_bytes(n: f64) -> String {
    let mut v = n;
    for unit in ["B", "KiB", "MiB", "GiB", "TiB"] {
        if v.abs() < 1024.0 || unit == "TiB" {
            return if unit == "B" {
                format!("{v:.0} {unit}")
            } else {
                format!("{v:.1} {unit}")
            };
        }
        v /= 1024.0;
    }
    unreachable!()
}

/// 0 → 'agora'; 90 → '-1m30s'; 120 → '-2m' (eixo X do tempo).
pub fn fmt_ago(sec: i64) -> String {
    if sec <= 0 {
        "agora".to_string()
    } else if sec < 60 {
        format!("-{sec}s")
    } else {
        let (m, s) = (sec / 60, sec % 60);
        if s == 0 {
            format!("-{m}m")
        } else {
            format!("-{m}m{s:02}s")
        }
    }
}

/// Easing do teto do eixo Y: sobe rápido, desce devagar, trava a 1.5%
/// do alvo (anti-jitter). Chamado a cada snapshot (1 Hz).
pub fn ease(shown: f64, target: f64) -> f64 {
    if shown <= 0.0 {
        return target;
    }
    let mut s = shown + (target - shown) * 0.35;
    if (target - s).abs() < target * 0.015 {
        s = target;
    }
    s
}

/// Largura aproximada do texto (sem medir no renderer): ~0.56×size
/// por char basta pra posicionar legenda e tooltip.
fn est_w(s: &str, size: f32) -> f32 {
    s.chars().count() as f32 * size * 0.56
}

// ------------------------------------------------------------- dados

pub struct SeriesDef {
    pub name: String,
    pub color: Color,
    pub width: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AxisFmt {
    /// `{:.0f}%` — CPU.
    #[default]
    Percent,
    /// `{:.2f} GHz` — frequência.
    Ghz,
    /// `short_bytes` + sufixo ('/s') — memória e rede.
    Bytes(&'static str),
    /// `{:.1}M/s` — I/O de disco.
    Mbs,
    /// `{:.0} W` — potência de GPU.
    Watts,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DrawMode {
    /// Só a linha destacada (total).
    #[default]
    Total,
    /// Todas as séries (núcleos + total).
    Cores,
    /// Faixas por núcleo + linhas por cima.
    Heat,
}

/// Tudo que o programa desenha — montado pela App a cada frame.
pub struct ChartData {
    pub defs: Vec<SeriesDef>,
    /// Uma coluna por série, mais antiga primeiro (len ≤ CAP).
    pub values: Vec<Vec<f64>>,
    /// Teto do eixo Y já com easing aplicado.
    pub scale: f64,
    /// Rede: rx acima do zero, tx (negativo) abaixo.
    pub mirror: bool,
    /// Memória: camadas empilhadas.
    pub stacked: bool,
    /// Só a CPU usa (Total/Cores/Heat).
    pub mode: Option<DrawMode>,
    pub fmt: AxisFmt,
    /// Linha de leitura no canto superior esquerdo ('' = nenhuma).
    pub readout: String,
}

/// Histórico de um chart: colunas com cap de CAP.
#[derive(Default, Clone)]
pub struct Hist {
    cols: Vec<VecDeque<f64>>,
}

impl Hist {
    pub fn new() -> Hist {
        Hist::default()
    }

    pub fn push(&mut self, vals: &[f64]) {
        while self.cols.len() < vals.len() {
            self.cols.push(VecDeque::new());
        }
        self.cols.truncate(vals.len());
        for (col, v) in self.cols.iter_mut().zip(vals) {
            col.push_back(*v);
            while col.len() > CAP {
                col.pop_front();
            }
        }
    }

    /// Cópia pra desenhar (120 floats × poucas séries — trivial).
    pub fn rows(&self) -> Vec<Vec<f64>> {
        self.cols
            .iter()
            .map(|c| c.iter().copied().collect())
            .collect()
    }
}

// ------------------------------------------------------------- widget

pub struct Chart {
    pub data: ChartData,
}

/// O chart pronto: largura total, altura fixa.
pub fn chart<Message>(data: ChartData, height: f32) -> canvas::Canvas<Chart, Message> {
    canvas::Canvas::new(Chart { data })
        .width(Length::Fill)
        .height(Length::Fixed(height))
}

impl<Message> canvas::Program<Message> for Chart {
    type State = ();

    fn draw(
        &self,
        _state: &Self::State,
        renderer: &iced::Renderer,
        _theme: &iced::Theme,
        bounds: Rectangle,
        cursor: iced::mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        let d = &self.data;
        let mut frame = Frame::new(renderer, bounds.size());

        // área de desenho, fora das bordas (PADs do GTK)
        let (x0, y0) = (46.0, 8.0);
        let pw = (bounds.width - 52.0).max(10.0);
        let ph = (bounds.height - 26.0).max(10.0);
        let scale = d.scale.max(1e-9);
        let count = d.values.first().map(|v| v.len()).unwrap_or(0);
        let cap = CAP as f32;
        let offset = (CAP as i64 - count as i64).max(0) as f32;

        let xv = |i: usize| x0 + (offset + i as f32) / (cap - 1.0) * pw;
        let yv = |v: f64| -> f32 {
            if d.mirror {
                let clamped = (v / scale).clamp(-1.0, 1.0) as f32;
                y0 + ph / 2.0 - clamped * (ph / 2.0)
            } else {
                y0 + ph - ((v / scale).clamp(0.0, 1.0) as f32) * ph
            }
        };
        let fmt_val = |v: f64| match d.fmt {
            AxisFmt::Percent => format!("{v:.0}%"),
            AxisFmt::Ghz => format!("{v:.2} GHz"),
            AxisFmt::Bytes(suffix) => {
                format!("{}{suffix}", short_bytes(v.abs()))
            }
            AxisFmt::Mbs => format!("{v:.1}M/s"),
            AxisFmt::Watts => format!("{v:.0} W"),
        };

        // grade + rótulos do eixo Y
        for frac in [0.0, 0.25, 0.5, 0.75, 1.0] {
            let y = y0 + ph * (1.0 - frac);
            let strong = frac == 0.0 || frac == 0.5;
            frame.stroke(
                &Path::line(Point::new(x0, y), Point::new(x0 + pw, y)),
                Stroke::default()
                    .with_color(alpha(GRID, if strong { 0.30 } else { 0.13 }))
                    .with_width(1.0),
            );
            let val = if d.mirror {
                (scale * (2.0 * frac as f64 - 1.0)).abs()
            } else {
                scale * frac as f64
            };
            frame.fill_text(text_at(
                fmt_val(val),
                x0 - 6.0,
                y - 4.0,
                9.0,
                alpha(GRID, 0.85),
                iced::alignment::Horizontal::Right,
            ));
        }

        // rótulos do eixo X (tempo até agora)
        for frac in [0.0, 0.5, 1.0] {
            let secs = ((1.0 - frac) * (cap - 1.0)).round() as i64;
            let label = fmt_ago(secs);
            let w = est_w(&label, 8.5);
            let x = (x0 + frac * pw - w / 2.0).clamp(x0, x0 + pw - w);
            frame.fill_text(text_at(
                label,
                x,
                y0 + ph + 5.0,
                8.5,
                alpha(GRID, 0.7),
                iced::alignment::Horizontal::Left,
            ));
        }

        // heat: faixa por núcleo, azul (frio) → vermelho (quente)
        let n = d.defs.len().min(d.values.len());
        if d.mode == Some(DrawMode::Heat) && n >= 2 {
            let ncore = n - 1; // tudo menos o total
            let band = pw / ncore as f32;
            for (i, vals) in d.values.iter().enumerate().take(ncore) {
                let v = vals.last().copied().unwrap_or(0.0);
                let v = v.clamp(0.0, 100.0);
                // hue 0.66*(1-v/100): azul quente→frio, s .78 v .9
                let h = 0.66 * (1.0 - (v / 100.0) as f32);
                let seg = (h * 6.0).floor();
                let f = h * 6.0 - seg;
                let (s, vv) = (0.78, 0.9);
                let p = vv * (1.0 - s);
                let q = vv * (1.0 - f * s);
                let t = vv * (1.0 - (1.0 - f) * s);
                let (r, g, b) = match seg as i32 {
                    0 => (vv, t, p),
                    1 => (q, vv, p),
                    2 => (p, vv, t),
                    3 => (p, q, vv),
                    4 => (t, p, vv),
                    _ => (vv, p, q),
                };
                frame.fill_rectangle(
                    Point::new(x0 + i as f32 * band, y0),
                    Size::new((band - 1.0).max(1.0), ph),
                    alpha(Color::from_rgb(r, g, b), 0.8),
                );
            }
        }

        // séries
        if count >= 2 && n >= 1 {
            // camadas empilhadas: (base, topo) por série
            let layers: Option<Vec<(Vec<f64>, Vec<f64>)>> = if d.stacked {
                let mut base = vec![0.0; count];
                let mut out = Vec::new();
                for vals in d.values.iter().take(n) {
                    let top: Vec<f64> =
                        base.iter().zip(vals).map(|(b, v)| b + v.max(0.0)).collect();
                    out.push((base.clone(), top.clone()));
                    base = top;
                }
                Some(out)
            } else {
                None
            };

            // Total: só a linha destacada (a última). Heat/Cores: todas.
            let draw_idx: Vec<usize> = match d.mode {
                Some(DrawMode::Total) if n >= 1 => vec![n - 1],
                _ => (0..n).collect(),
            };
            let fill = d.defs.len() <= 4;

            for si in draw_idx {
                let ser = &d.defs[si];
                let pts_t: Vec<Point> = match &layers {
                    Some(ls) => ls[si]
                        .1
                        .iter()
                        .enumerate()
                        .map(|(i, v)| Point::new(xv(i), yv(*v)))
                        .collect(),
                    None => d.values[si]
                        .iter()
                        .enumerate()
                        .map(|(i, v)| Point::new(xv(i), yv(*v)))
                        .collect(),
                };
                let pts_b: Option<Vec<Point>> = layers.as_ref().map(|ls| {
                    ls[si]
                        .0
                        .iter()
                        .enumerate()
                        .map(|(i, v)| Point::new(xv(i), yv(*v)))
                        .collect()
                });

                // fill: gradiente vertical sob a curva (≤4 séries)
                if fill {
                    let grad = gradient::Linear::new(Point::new(0.0, y0), Point::new(0.0, y0 + ph))
                        .add_stop(0.0, alpha(ser.color, 0.30))
                        .add_stop(1.0, alpha(ser.color, 0.02));
                    let fill_path = Path::new(|b| {
                        smooth_to(b, &pts_t);
                        match &pts_b {
                            // empilhado: volta pela base
                            Some(bottom) => {
                                for pt in bottom.iter().rev() {
                                    b.line_to(*pt);
                                }
                            }
                            // simples: desce até o eixo X
                            None => {
                                let yb = y0 + ph;
                                b.line_to(Point::new(pts_t[pts_t.len() - 1].x, yb));
                                b.line_to(Point::new(pts_t[0].x, yb));
                            }
                        }
                        b.close();
                    });
                    frame.fill(&fill_path, grad);
                }

                // a linha
                let line_path = Path::new(|b| smooth_to(b, &pts_t));
                frame.stroke(
                    &line_path,
                    Stroke::default()
                        .with_color(ser.color)
                        .with_width(ser.width),
                );
                // ponto no valor atual
                if let Some(last) = pts_t.last() {
                    frame.fill(&Path::circle(*last, 2.2), ser.color);
                }
            }
        }

        // hover: crosshair + tooltip
        if count >= 1 {
            let inside = |p: &Point| p.x >= x0 && p.x <= x0 + pw && p.y >= y0 && p.y <= y0 + ph;
            if let Some(pos) = cursor.position().filter(|p| inside(p)) {
                draw_hover(
                    &mut frame, d, n, count, offset, xv, yv, &fmt_val, pos.x, x0, y0, pw, ph,
                );
            }
        }

        // readout (canto superior esquerdo)
        if !d.readout.is_empty() {
            frame.fill_text(text_at(
                d.readout.clone(),
                x0 + 4.0,
                y0 + 3.0,
                11.0,
                alpha(GRID, 0.95),
                iced::alignment::Horizontal::Left,
            ));
        }

        // legenda (canto superior direito): nome + valor atual
        if n >= 1 {
            let shown: Vec<usize> = if d.defs.len() <= 6 {
                (0..n).collect()
            } else {
                vec![n - 1]
            };
            let mut y = y0 + 2.0;
            for si in shown {
                let ser = &d.defs[si];
                let val = d.values[si].last().copied().unwrap_or(0.0);
                let label = format!("{}  {}", ser.name, fmt_val(val));
                let w = est_w(&label, 9.5);
                let x = x0 + pw - 4.0 - w;
                frame.fill(&Path::circle(Point::new(x - 5.0, y + 4.5), 2.5), ser.color);
                frame.fill_text(text_at(
                    label,
                    x,
                    y,
                    9.5,
                    alpha(GRID, 0.9),
                    iced::alignment::Horizontal::Left,
                ));
                y += 13.0;
            }
            if d.defs.len() > 6 {
                let label = format!("{}×", d.defs.len());
                let w = est_w(&label, 9.5);
                frame.fill_text(text_at(
                    label,
                    x0 + pw - 4.0 - w,
                    y,
                    9.5,
                    alpha(GRID, 0.8),
                    iced::alignment::Horizontal::Left,
                ));
            }
        }

        vec![frame.into_geometry()]
    }
}

// ------------------------------------------------------------- helpers

/// Catmull-Rom → bezier: curva suave passando por todos os pontos
/// (mesma math do smooth_path cairo).
fn smooth_to(b: &mut canvas::path::Builder, pts: &[Point]) {
    let n = pts.len();
    if n == 0 {
        return;
    }
    b.move_to(pts[0]);
    for i in 0..n - 1 {
        let p0 = if i > 0 { pts[i - 1] } else { pts[0] };
        let (p1, p2) = (pts[i], pts[i + 1]);
        let p3 = if i + 2 < n { pts[i + 2] } else { pts[n - 1] };
        let c1 = Point::new(p1.x + (p2.x - p0.x) / 6.0, p1.y + (p2.y - p0.y) / 6.0);
        let c2 = Point::new(p2.x - (p3.x - p1.x) / 6.0, p2.y - (p3.y - p1.y) / 6.0);
        b.bezier_curve_to(c1, c2, p2);
    }
}

/// Crosshair + tooltip no ponto sob o mouse (port do _draw_hover).
#[allow(clippy::too_many_arguments)]
fn draw_hover(
    frame: &mut Frame<iced::Renderer>,
    d: &ChartData,
    n: usize,
    count: usize,
    offset: f32,
    xv: impl Fn(usize) -> f32,
    yv: impl Fn(f64) -> f32,
    fmt_val: &dyn Fn(f64) -> String,
    hx_raw: f32,
    x0: f32,
    y0: f32,
    pw: f32,
    ph: f32,
) {
    let cap = CAP as f32;
    let idx = (((hx_raw - x0) / pw * (cap - 1.0)).round() as i64 - offset as i64)
        .clamp(0, count as i64 - 1) as usize;
    let hx = xv(idx);

    frame.stroke(
        &Path::line(Point::new(hx, y0), Point::new(hx, y0 + ph)),
        Stroke::default()
            .with_color(alpha(GRID, 0.55))
            .with_width(1.0),
    );

    let shown: Vec<usize> = if d.defs.len() <= 6 {
        (0..n).collect()
    } else {
        vec![n - 1]
    };
    let mut rows: Vec<String> = Vec::new();
    for si in shown {
        let val = d.values[si][idx];
        frame.fill(
            &Path::circle(Point::new(hx, yv(val)), 3.2),
            d.defs[si].color,
        );
        rows.push(format!("{}  {}", d.defs[si].name, fmt_val(val)));
    }
    if d.defs.len() > 6 {
        rows.push(format!("{} séries", d.defs.len()));
    }

    // caixa do tooltip
    let size = 10.0;
    let box_w = rows.iter().map(|r| est_w(r, size)).fold(0.0f32, f32::max) + 16.0;
    let box_h = rows.len() as f32 * 14.0 + 8.0;
    let bx = if hx + 10.0 + box_w < x0 + pw {
        hx + 10.0
    } else {
        hx - 10.0 - box_w
    };
    let by = (y0 + ph / 2.0 - box_h / 2.0).clamp(y0 + 2.0, y0 + ph - box_h);
    frame.fill_rectangle(
        Point::new(bx, by),
        Size::new(box_w, box_h),
        Color::from_rgba(0.10, 0.115, 0.145, 0.96),
    );
    frame.stroke(
        &Path::rectangle(
            Point::new(bx + 0.5, by + 0.5),
            Size::new(box_w - 1.0, box_h - 1.0),
        ),
        Stroke::default()
            .with_color(alpha(GRID, 0.35))
            .with_width(1.0),
    );
    for (i, row) in rows.iter().enumerate() {
        frame.fill_text(text_at(
            row.clone(),
            bx + 8.0,
            by + 5.0 + i as f32 * 14.0,
            size,
            alpha(GRID, 1.0),
            iced::alignment::Horizontal::Left,
        ));
    }
}

fn text_at(
    content: String,
    x: f32,
    y: f32,
    size: f32,
    color: Color,
    align_x: iced::alignment::Horizontal,
) -> Text {
    let mut t: Text = content.as_str().into();
    t.position = Point::new(x, y);
    t.color = color;
    t.size = Pixels::from(size);
    t.max_width = 400.0;
    t.align_x = align_x.into();
    t
}
