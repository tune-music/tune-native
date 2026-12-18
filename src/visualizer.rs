//! Аудиовизуализаторы для панели трека: «Волна» и «Разделённые столбы».
//!
//! Читает 48-полосный спектр напрямую из `Player::vis_spectrum_handle()` через атомарные числа
//! без блокировки аудиопотока и сам перерисовывает канву с частотой ~60 кадров/с, пока играет
//! музыка или открыта вкладка «Визуализаторы».

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use iced::mouse;
use iced::widget::canvas::{self, Action, Event, Frame, Geometry, Path, Stroke};
use iced::{window, Color, Point, Rectangle, Renderer, Size, Theme};
use serde_json::{json, Value};

use crate::api;
use crate::player::VIS_BANDS;
use crate::Message;

const FILE: &str = "visualizer.json";
const FRAME_STEP: Duration = Duration::from_micros(16_667);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    Wave,
    Bars,
}

impl Style {
    pub const ALL: [Style; 2] = [Style::Wave, Style::Bars];

    pub fn code(self) -> &'static str {
        match self {
            Style::Wave => "wave",
            Style::Bars => "bars",
        }
    }

    pub fn from_code(s: &str) -> Self {
        match s {
            "bars" => Style::Bars,
            _ => Style::Wave,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Style::Wave => "Волна",
            Style::Bars => "Разделённые столбы",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Style::Wave => "Плавная звуковая волна вдоль панели трека с мягкой заливкой и слоями",
            Style::Bars => "Отдельные вертикальные столбы частот с настраиваемым скруглением и пиками",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorMode {
    Accent,
    Cover,
    Gradient,
    Custom,
    Spectrum,
}

impl ColorMode {
    pub const ALL: [ColorMode; 5] = [
        ColorMode::Accent,
        ColorMode::Cover,
        ColorMode::Gradient,
        ColorMode::Custom,
        ColorMode::Spectrum,
    ];

    pub fn code(self) -> &'static str {
        match self {
            ColorMode::Accent => "accent",
            ColorMode::Cover => "cover",
            ColorMode::Gradient => "gradient",
            ColorMode::Custom => "custom",
            ColorMode::Spectrum => "spectrum",
        }
    }

    pub fn from_code(s: &str) -> Self {
        match s {
            "cover" => ColorMode::Cover,
            "gradient" => ColorMode::Gradient,
            "custom" => ColorMode::Custom,
            "spectrum" => ColorMode::Spectrum,
            _ => ColorMode::Accent,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ColorMode::Accent => "Акцент темы",
            ColorMode::Cover => "Цвет обложки",
            ColorMode::Gradient => "Градиент",
            ColorMode::Custom => "Свой цвет",
            ColorMode::Spectrum => "Радуга частот",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Anchor {
    Bottom,
    Center,
}

impl Anchor {
    pub const ALL: [Anchor; 2] = [Anchor::Bottom, Anchor::Center];

    pub fn code(self) -> &'static str {
        match self {
            Anchor::Bottom => "bottom",
            Anchor::Center => "center",
        }
    }

    pub fn from_code(s: &str) -> Self {
        match s {
            "center" => Anchor::Center,
            _ => Anchor::Bottom,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Anchor::Bottom => "Снизу",
            Anchor::Center => "По центру",
        }
    }
}

pub const SWATCHES: [([u8; 3], &str); 10] = [
    ([255, 204, 0], "Янтарь"),
    ([255, 107, 107], "Коралл"),
    ([244, 63, 94], "Малина"),
    ([168, 85, 247], "Фиалка"),
    ([56, 189, 248], "Небо"),
    ([45, 212, 191], "Бирюза"),
    ([52, 211, 153], "Изумруд"),
    ([163, 230, 53], "Лайм"),
    ([251, 191, 36], "Золото"),
    ([226, 232, 240], "Лёд"),
];

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Prefs {
    pub enabled: bool,
    pub style: Style,
    pub color_mode: ColorMode,
    pub color_a: [u8; 3],
    pub color_b: [u8; 3],
    pub height: f32,
    pub opacity: f32,
    pub sensitivity: f32,
    pub smoothness: f32,
    pub mirror: bool,
    pub anchor: Anchor,
    // Параметры «Волны».
    pub wave_fill: bool,
    pub wave_stroke: f32,
    pub wave_smooth: f32,
    pub wave_layers: u8,
    // Параметры «Разделённых столбов».
    pub bar_count: u8,
    pub bar_radius: f32,
    pub bar_gap: f32,
    pub bar_peaks: bool,
    pub bar_segmented: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            enabled: false,
            style: Style::Wave,
            color_mode: ColorMode::Accent,
            color_a: [255, 204, 0],
            color_b: [124, 92, 255],
            height: 0.72,
            opacity: 0.42,
            sensitivity: 1.0,
            smoothness: 0.55,
            mirror: false,
            anchor: Anchor::Bottom,
            wave_fill: true,
            wave_stroke: 2.5,
            wave_smooth: 0.75,
            wave_layers: 2,
            bar_count: 40,
            bar_radius: 0.65,
            bar_gap: 0.35,
            bar_peaks: true,
            bar_segmented: false,
        }
    }
}

pub fn format_hex(rgb: [u8; 3]) -> String {
    format!("#{:02X}{:02X}{:02X}", rgb[0], rgb[1], rgb[2])
}

pub fn parse_hex(text: &str) -> Option<[u8; 3]> {
    let clean = text.trim().trim_start_matches('#');
    if clean.len() != 6 || !clean.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let r = u8::from_str_radix(&clean[0..2], 16).ok()?;
    let g = u8::from_str_radix(&clean[2..4], 16).ok()?;
    let b = u8::from_str_radix(&clean[4..6], 16).ok()?;
    Some([r, g, b])
}

fn parse_rgb(v: &Value, fallback: [u8; 3]) -> [u8; 3] {
    if let Some(s) = v.as_str() {
        if let Some(rgb) = parse_hex(s) {
            return rgb;
        }
    }
    if let Some(arr) = v.as_array() {
        if arr.len() == 3 {
            if let (Some(r), Some(g), Some(b)) = (arr[0].as_u64(), arr[1].as_u64(), arr[2].as_u64()) {
                return [r.min(255) as u8, g.min(255) as u8, b.min(255) as u8];
            }
        }
    }
    fallback
}

fn clamp_f(v: &Value, base: f32, min: f32, max: f32) -> f32 {
    v.as_f64()
        .filter(|x| x.is_finite())
        .map_or(base, |x| (x as f32).clamp(min, max))
}

pub fn parse(v: &Value) -> Prefs {
    let base = Prefs::default();
    Prefs {
        enabled: v["enabled"].as_bool().unwrap_or(base.enabled),
        style: v["style"].as_str().map_or(base.style, Style::from_code),
        color_mode: v["colorMode"].as_str().map_or(base.color_mode, ColorMode::from_code),
        color_a: parse_rgb(&v["colorA"], base.color_a),
        color_b: parse_rgb(&v["colorB"], base.color_b),
        height: clamp_f(&v["height"], base.height, 0.25, 1.0),
        opacity: clamp_f(&v["opacity"], base.opacity, 0.10, 1.0),
        sensitivity: clamp_f(&v["sensitivity"], base.sensitivity, 0.4, 2.0),
        smoothness: clamp_f(&v["smoothness"], base.smoothness, 0.0, 1.0),
        mirror: v["mirror"].as_bool().unwrap_or(base.mirror),
        anchor: v["anchor"].as_str().map_or(base.anchor, Anchor::from_code),
        wave_fill: v["waveFill"].as_bool().unwrap_or(base.wave_fill),
        wave_stroke: clamp_f(&v["waveStroke"], base.wave_stroke, 1.0, 5.0),
        wave_smooth: clamp_f(&v["waveSmooth"], base.wave_smooth, 0.0, 1.0),
        wave_layers: v["waveLayers"].as_u64().map_or(base.wave_layers, |x| (x as u8).clamp(1, 3)),
        bar_count: v["barCount"].as_u64().map_or(base.bar_count, |x| (x as u8).clamp(16, 64)),
        bar_radius: clamp_f(&v["barRadius"], base.bar_radius, 0.0, 1.0),
        bar_gap: clamp_f(&v["barGap"], base.bar_gap, 0.10, 0.70),
        bar_peaks: v["barPeaks"].as_bool().unwrap_or(base.bar_peaks),
        bar_segmented: v["barSegmented"].as_bool().unwrap_or(base.bar_segmented),
    }
}

pub fn load() -> Prefs {
    let bytes = std::fs::read(api::data_dir().join(FILE)).unwrap_or_default();
    parse(&serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

pub fn save(prefs: &Prefs) {
    let value = json!({
        "enabled": prefs.enabled,
        "style": prefs.style.code(),
        "colorMode": prefs.color_mode.code(),
        "colorA": format_hex(prefs.color_a),
        "colorB": format_hex(prefs.color_b),
        "height": prefs.height,
        "opacity": prefs.opacity,
        "sensitivity": prefs.sensitivity,
        "smoothness": prefs.smoothness,
        "mirror": prefs.mirror,
        "anchor": prefs.anchor.code(),
        "waveFill": prefs.wave_fill,
        "waveStroke": prefs.wave_stroke,
        "waveSmooth": prefs.wave_smooth,
        "waveLayers": prefs.wave_layers,
        "barCount": prefs.bar_count,
        "barRadius": prefs.bar_radius,
        "barGap": prefs.bar_gap,
        "barPeaks": prefs.bar_peaks,
        "barSegmented": prefs.bar_segmented,
    });
    let dir = api::data_dir();
    if std::fs::create_dir_all(&dir).is_ok() {
        let _ = std::fs::write(dir.join(FILE), value.to_string());
    }
}

// --- Цвета и пересчёт спектра -------------------------------------------------------------------

fn hsv_to_color(h: f32, s: f32, v: f32) -> Color {
    let h = h.rem_euclid(1.0) * 6.0;
    let i = h.floor() as i32;
    let f = h - i as f32;
    let p = v * (1.0 - s);
    let q = v * (1.0 - f * s);
    let t = v * (1.0 - (1.0 - f) * s);
    let (r, g, b) = match i.rem_euclid(6) {
        0 => (v, t, p),
        1 => (q, v, p),
        2 => (p, v, t),
        3 => (p, q, v),
        4 => (t, p, v),
        _ => (v, p, q),
    };
    Color::from_rgb(r, g, b)
}

fn lerp_color(a: Color, b: Color, t: f32) -> Color {
    let t = t.clamp(0.0, 1.0);
    Color {
        r: a.r + (b.r - a.r) * t,
        g: a.g + (b.g - a.g) * t,
        b: a.b + (b.b - a.b) * t,
        a: a.a + (b.a - a.a) * t,
    }
}

fn rgb_color(rgb: [u8; 3]) -> Color {
    Color::from_rgb8(rgb[0], rgb[1], rgb[2])
}

fn resolve_color(prefs: &Prefs, accent: Color, cover: Color, t: f32) -> Color {
    match prefs.color_mode {
        ColorMode::Accent => accent,
        ColorMode::Cover => cover,
        ColorMode::Gradient => lerp_color(rgb_color(prefs.color_a), rgb_color(prefs.color_b), t),
        ColorMode::Custom => rgb_color(prefs.color_a),
        ColorMode::Spectrum => hsv_to_color(t * 0.85, 0.82, 0.96),
    }
}

fn edge_taper(t: f32) -> f32 {
    let edge = t.min(1.0 - t);
    (edge / 0.05).clamp(0.25, 1.0)
}

fn sample_band(bands: &[f32; VIS_BANDS], pos: f32) -> f32 {
    let clamped = pos.clamp(0.0, (VIS_BANDS - 1) as f32);
    let lo = clamped.floor() as usize;
    let hi = (lo + 1).min(VIS_BANDS - 1);
    let frac = clamped - lo as f32;
    bands[lo] + (bands[hi] - bands[lo]) * frac
}

pub fn build_display_values(raw: &[f32; VIS_BANDS], count: usize, mirror: bool) -> Vec<f32> {
    let count = count.max(2);
    (0..count)
        .map(|i| {
            let t = i as f32 / (count - 1) as f32;
            let pos = if mirror {
                let dist = (t * 2.0 - 1.0).abs();
                dist * (VIS_BANDS - 1) as f32
            } else {
                t * (VIS_BANDS - 1) as f32
            };
            (sample_band(raw, pos) * edge_taper(t)).clamp(0.0, 1.0)
        })
        .collect()
}

fn preview_spectrum(phase: f32) -> [f32; VIS_BANDS] {
    std::array::from_fn(|i| {
        let x = i as f32 / (VIS_BANDS - 1) as f32;
        let w1 = (x * 4.5 - phase * 2.2).sin() * 0.5 + 0.5;
        let w2 = (x * 11.0 + phase * 3.1).sin() * 0.5 + 0.5;
        let pulse = ((phase * 2.4).sin() * 0.5 + 0.5) * (1.0 - x * 0.6);
        let env = 0.22 + 0.38 * w1 + 0.24 * w2 + 0.26 * pulse;
        (env * (1.05 - x * 0.32)).clamp(0.05, 0.95)
    })
}

fn horizontal_gradient(prefs: &Prefs, accent: Color, cover: Color, width: f32, alpha: f32) -> Option<canvas::gradient::Linear> {
    match prefs.color_mode {
        ColorMode::Gradient => {
            let ca = Color { a: alpha, ..rgb_color(prefs.color_a) };
            let cb = Color { a: alpha, ..rgb_color(prefs.color_b) };
            Some(
                canvas::gradient::Linear::new(Point::new(0.0, 0.0), Point::new(width.max(1.0), 0.0))
                    .add_stop(0.0, ca)
                    .add_stop(1.0, cb),
            )
        }
        ColorMode::Spectrum => {
            let mut grad = canvas::gradient::Linear::new(Point::new(0.0, 0.0), Point::new(width.max(1.0), 0.0));
            for i in 0..8 {
                let t = i as f32 / 7.0;
                let c = Color { a: alpha, ..hsv_to_color(t * 0.85, 0.82, 0.96) };
                grad = grad.add_stop(t, c);
            }
            Some(grad)
        }
        ColorMode::Accent | ColorMode::Cover | ColorMode::Custom => {
            let _ = (accent, cover);
            None
        }
    }
}

// --- Канва визуализатора на панели трека --------------------------------------------------------

pub struct Visualizer {
    pub prefs: Prefs,
    pub spectrum: Option<Arc<[AtomicU32; VIS_BANDS]>>,
    pub playing: bool,
    pub gain: f32,
    pub accent: Color,
    pub cover: Color,
}

pub struct VisState {
    live: [f32; VIS_BANDS],
    smoothed: [f32; VIS_BANDS],
    peaks: [f32; VIS_BANDS],
    peak_vel: [f32; VIS_BANDS],
    peak_env: f32,
    play_mix: f32,
    was_playing: bool,
    phase: f32,
    last: Option<Instant>,
}

impl Default for VisState {
    fn default() -> Self {
        Self {
            live: [0.0; VIS_BANDS],
            smoothed: [0.0; VIS_BANDS],
            peaks: [0.0; VIS_BANDS],
            peak_vel: [0.0; VIS_BANDS],
            peak_env: 0.15,
            play_mix: 0.0,
            was_playing: false,
            phase: 0.0,
            last: None,
        }
    }
}

impl VisState {
    fn step(
        &mut self,
        dt: f32,
        first_frame: bool,
        playing: bool,
        gain: f32,
        prefs: &Prefs,
        raw_vals: Option<[f32; VIS_BANDS]>,
    ) {
        if first_frame {
            self.play_mix = if playing { 1.0 } else { 0.0 };
            self.was_playing = playing;
        }
        if playing && !self.was_playing && self.play_mix < 0.05 {
            self.live = self.smoothed;
        }
        self.was_playing = playing;
        self.phase = (self.phase + dt) % 600.0;

        let target_mix = if playing { 1.0 } else { 0.0 };
        let mix_rate = if playing { 4.8 } else { 3.0 };
        self.play_mix += (target_mix - self.play_mix) * (1.0 - (-dt * mix_rate).exp());
        if (target_mix - self.play_mix).abs() < 0.001 {
            self.play_mix = target_mix;
        }

        let base_idle = preview_spectrum(self.phase);
        let idle: [f32; VIS_BANDS] = std::array::from_fn(|i| (base_idle[i] * prefs.sensitivity).clamp(0.0, 1.0));

        let smooth = prefs.smoothness.clamp(0.0, 1.0);
        let base_up = (1.0 - smooth * 0.55).clamp(0.25, 1.0);
        let base_down = (1.0 - smooth * 0.85).clamp(0.05, 0.85);
        let frames = dt * 60.0;
        let alpha_up = if base_up >= 0.999 { 1.0 } else { 1.0 - (1.0 - base_up).powf(frames) };
        let alpha_down = 1.0 - (1.0 - base_down).powf(frames);

        if playing {
            if let Some(vals) = raw_vals {
                let norm = 1.0 / gain.max(0.05);
                let scaled: [f32; VIS_BANDS] = std::array::from_fn(|i| vals[i] * norm);
                let frame_peak = scaled.iter().copied().fold(0.0f32, f32::max);
                if frame_peak > self.peak_env {
                    self.peak_env += (frame_peak - self.peak_env) * (1.0 - (-dt * 15.0).exp());
                } else {
                    self.peak_env = (self.peak_env - dt * 0.35 * self.peak_env).max(0.05);
                }
                let env = self.peak_env.clamp(0.05, 1.0);
                for i in 0..VIS_BANDS {
                    let target = if scaled[i] < 0.003 {
                        0.0
                    } else {
                        ((scaled[i] / env) * prefs.sensitivity).powf(0.75).clamp(0.0, 1.0)
                    };
                    let k = if target > self.live[i] { alpha_up } else { alpha_down };
                    self.live[i] += k * (target - self.live[i]);
                    if self.live[i] < 0.0005 {
                        self.live[i] = 0.0;
                    }
                }
            } else {
                for i in 0..VIS_BANDS {
                    self.live[i] += alpha_down * (0.0 - self.live[i]);
                    if self.live[i] < 0.0005 {
                        self.live[i] = 0.0;
                    }
                }
            }
        } else {
            let decay = (-dt * 1.8).exp();
            for i in 0..VIS_BANDS {
                self.live[i] *= decay;
                if self.live[i] < 0.0005 {
                    self.live[i] = 0.0;
                }
            }
        }

        for i in 0..VIS_BANDS {
            let blended = self.live[i] * self.play_mix + idle[i] * (1.0 - self.play_mix);
            self.smoothed[i] = if blended < 0.0005 { 0.0 } else { blended };

            if self.smoothed[i] >= self.peaks[i] {
                self.peaks[i] = self.smoothed[i];
                self.peak_vel[i] = 0.0;
            } else {
                self.peak_vel[i] += dt * 1.45;
                self.peaks[i] = (self.peaks[i] - self.peak_vel[i] * dt).max(self.smoothed[i]);
            }
        }
    }
}

impl canvas::Program<Message> for Visualizer {
    type State = VisState;

    fn update(&self, state: &mut VisState, event: &Event, _: Rectangle, _: mouse::Cursor) -> Option<Action<Message>> {
        let Event::Window(window::Event::RedrawRequested(now)) = event else {
            return None;
        };
        if !crate::caption::visible() {
            state.last = None;
            return None;
        }
        let first_frame = state.last.is_none();
        let dt = state
            .last
            .map_or(1.0 / 60.0, |prev| now.duration_since(prev).as_secs_f32().clamp(0.001, 0.05));
        state.last = Some(*now);

        let raw_vals = if self.playing {
            self.spectrum.as_ref().map(|handle| {
                std::array::from_fn(|i| f32::from_bits(handle[i].load(Ordering::Relaxed)))
            })
        } else {
            None
        };
        state.step(dt, first_frame, self.playing, self.gain, &self.prefs, raw_vals);
        Some(Action::request_redraw_at(*now + FRAME_STEP))
    }

    fn draw(&self, state: &VisState, renderer: &Renderer, _: &Theme, bounds: Rectangle, _: mouse::Cursor) -> Vec<Geometry> {
        let mut frame = Frame::new(renderer, bounds.size());
        if bounds.width <= 2.0 || bounds.height <= 2.0 {
            return vec![frame.into_geometry()];
        }

        match self.prefs.style {
            Style::Wave => self.draw_wave(&mut frame, state, bounds.size()),
            Style::Bars => self.draw_bars(&mut frame, state, bounds.size()),
        }
        vec![frame.into_geometry()]
    }
}

impl Visualizer {
    fn draw_wave(&self, frame: &mut Frame, state: &VisState, size: Size) {
        let pts_count = VIS_BANDS;
        let base_vals = build_display_values(&state.smoothed, pts_count, self.prefs.mirror);
        let max_h = (size.height - 4.0).max(8.0) * self.prefs.height;
        let layers = self.prefs.wave_layers.clamp(1, 3);
        let smooth_k = self.prefs.wave_smooth.clamp(0.0, 1.0) * 0.25;

        // Внешние слои рисуются первыми (чуть мягче и шире по фазе), передний слой — самый чёткий.
        for layer in (0..layers).rev() {
            let depth = layer as f32;
            let amp_scale = 1.0 - depth * 0.16;
            let alpha_scale = if layer == 0 { 1.0 } else { 0.48 / depth };
            let phase_shift = depth * 1.4;

            let points: Vec<Point> = (0..pts_count)
                .map(|i| {
                    let t = i as f32 / (pts_count - 1) as f32;
                    let pad_x = 8.0f32;
                    let x = pad_x + t * (size.width - pad_x * 2.0).max(8.0);
                    let val = if layer == 0 {
                        base_vals[i]
                    } else {
                        let ripple = 0.85 + 0.15 * (t * 9.0 + state.phase * 2.5 + phase_shift).sin();
                        (base_vals[i] * amp_scale * ripple).clamp(0.0, 1.0)
                    };
                    let y = match self.prefs.anchor {
                        Anchor::Bottom => size.height - val * max_h,
                        Anchor::Center => size.height * 0.5 - val * max_h * 0.48,
                    };
                    Point::new(x, y)
                })
                .collect();

            let crest = build_wave_path(&points, smooth_k, None);
            let stroke_alpha = (self.prefs.opacity * alpha_scale).clamp(0.05, 1.0);
            let fill_alpha = (self.prefs.opacity * 0.45 * alpha_scale).clamp(0.02, 0.75);

            if self.prefs.wave_fill {
                match self.prefs.anchor {
                    Anchor::Bottom => {
                        let area = build_wave_path(&points, smooth_k, Some(size.height));
                        if let Some(grad) = horizontal_gradient(&self.prefs, self.accent, self.cover, size.width, fill_alpha) {
                            frame.fill(&area, grad);
                        } else {
                            let c = resolve_color(&self.prefs, self.accent, self.cover, 0.5);
                            let grad = canvas::gradient::Linear::new(Point::new(0.0, (size.height - max_h).max(0.0)), Point::new(0.0, size.height))
                                .add_stop(0.0, Color { a: fill_alpha, ..c })
                                .add_stop(1.0, Color { a: fill_alpha * 0.12, ..c });
                            frame.fill(&area, grad);
                        }
                    }
                    Anchor::Center => {
                        let mirror_pts: Vec<Point> = points
                            .iter()
                            .map(|p| Point::new(p.x, size.height - p.y))
                            .collect();
                        let ribbon = build_mirror_ribbon(&points, &mirror_pts, smooth_k);
                        if let Some(grad) = horizontal_gradient(&self.prefs, self.accent, self.cover, size.width, fill_alpha) {
                            frame.fill(&ribbon, grad);
                        } else {
                            let c = resolve_color(&self.prefs, self.accent, self.cover, 0.5);
                            frame.fill(&ribbon, Color { a: fill_alpha, ..c });
                        }
                    }
                }
            }

            if let Some(grad) = horizontal_gradient(&self.prefs, self.accent, self.cover, size.width, stroke_alpha) {
                frame.stroke(
                    &crest,
                    Stroke {
                        style: canvas::Style::Gradient(grad.into()),
                        width: self.prefs.wave_stroke,
                        ..Stroke::default()
                    },
                );
            } else {
                let c = Color { a: stroke_alpha, ..resolve_color(&self.prefs, self.accent, self.cover, 0.5) };
                frame.stroke(&crest, Stroke::default().with_width(self.prefs.wave_stroke).with_color(c));
            }

            if self.prefs.anchor == Anchor::Center {
                let lower_pts: Vec<Point> = points.iter().map(|p| Point::new(p.x, size.height - p.y)).collect();
                let lower_crest = build_wave_path(&lower_pts, smooth_k, None);
                if let Some(grad) = horizontal_gradient(&self.prefs, self.accent, self.cover, size.width, stroke_alpha) {
                    frame.stroke(
                        &lower_crest,
                        Stroke {
                            style: canvas::Style::Gradient(grad.into()),
                            width: self.prefs.wave_stroke,
                            ..Stroke::default()
                        },
                    );
                } else {
                    let c = Color { a: stroke_alpha, ..resolve_color(&self.prefs, self.accent, self.cover, 0.5) };
                    frame.stroke(&lower_crest, Stroke::default().with_width(self.prefs.wave_stroke).with_color(c));
                }
            }
        }
    }

    fn draw_bars(&self, frame: &mut Frame, state: &VisState, size: Size) {
        let count = self.prefs.bar_count.clamp(16, 64) as usize;
        let vals = build_display_values(&state.smoothed, count, self.prefs.mirror);
        let peaks = build_display_values(&state.peaks, count, self.prefs.mirror);
        let pad_x = 8.0f32;
        let usable_w = (size.width - pad_x * 2.0).max(16.0);
        let slot = usable_w / count as f32;
        let gap = slot * self.prefs.bar_gap.clamp(0.10, 0.70);
        let bar_w = (slot - gap).max(2.0);
        let radius = ((bar_w * 0.5) * self.prefs.bar_radius.clamp(0.0, 1.0)).min(bar_w * 0.5);
        let max_h = (size.height - 4.0).max(8.0) * self.prefs.height;
        let alpha = self.prefs.opacity.clamp(0.10, 1.0);

        for i in 0..count {
            let t = i as f32 / (count - 1).max(1) as f32;
            let x = pad_x + i as f32 * slot + gap * 0.5;
            let base_color = resolve_color(&self.prefs, self.accent, self.cover, t);
            let bar_color = Color { a: alpha, ..base_color };
            let h = (vals[i] * max_h).max(2.5);

            match self.prefs.anchor {
                Anchor::Bottom => {
                    let top = size.height - h;
                    if self.prefs.bar_segmented {
                        draw_segmented_bar(frame, x, top, bar_w, h, radius, bar_color);
                    } else {
                        let rect = Path::rounded_rectangle(Point::new(x, top), Size::new(bar_w, h), radius.into());
                        frame.fill(&rect, bar_color);
                    }
                    if self.prefs.bar_peaks {
                        let peak_y = (size.height - (peaks[i] * max_h).max(3.5)).clamp(2.0, size.height - 2.5);
                        let cap = Path::rounded_rectangle(Point::new(x, peak_y), Size::new(bar_w, 2.5), radius.min(1.25).into());
                        frame.fill(&cap, Color { a: (alpha * 1.35).min(1.0), ..base_color });
                    }
                }
                Anchor::Center => {
                    let cy = size.height * 0.5;
                    let top = cy - h * 0.5;
                    if self.prefs.bar_segmented {
                        draw_segmented_bar(frame, x, top, bar_w, h, radius, bar_color);
                    } else {
                        let rect = Path::rounded_rectangle(Point::new(x, top), Size::new(bar_w, h), radius.into());
                        frame.fill(&rect, bar_color);
                    }
                    if self.prefs.bar_peaks {
                        let ph = (peaks[i] * max_h * 0.5).max(2.5);
                        let cap_color = Color { a: (alpha * 1.35).min(1.0), ..base_color };
                        let r = radius.min(1.25);
                        frame.fill(&Path::rounded_rectangle(Point::new(x, (cy - ph).max(2.0)), Size::new(bar_w, 2.2), r.into()), cap_color);
                        frame.fill(&Path::rounded_rectangle(Point::new(x, (cy + ph - 2.2).min(size.height - 4.2)), Size::new(bar_w, 2.2), r.into()), cap_color);
                    }
                }
            }
        }
    }
}

fn draw_segmented_bar(frame: &mut Frame, x: f32, top: f32, w: f32, h: f32, radius: f32, color: Color) {
    let seg_h = 3.5f32;
    let seg_gap = 2.0f32;
    let step = seg_h + seg_gap;
    let bottom = top + h;
    let mut y = bottom - seg_h;
    let r = radius.min(seg_h * 0.5);
    while y >= top - 0.5 {
        let actual_y = y.max(top);
        let actual_h = (y + seg_h - actual_y).max(1.5);
        frame.fill(&Path::rounded_rectangle(Point::new(x, actual_y), Size::new(w, actual_h), r.into()), color);
        y -= step;
    }
}

fn push_catmull_rom_segments(builder: &mut canvas::path::Builder, points: &[Point], tension: f32) {
    if points.len() < 2 {
        return;
    }
    for i in 0..points.len() - 1 {
        let p0 = if i == 0 { points[0] } else { points[i - 1] };
        let p1 = points[i];
        let p2 = points[i + 1];
        let p3 = if i + 2 < points.len() { points[i + 2] } else { p2 };
        let c1 = Point::new(p1.x + (p2.x - p0.x) * tension, p1.y + (p2.y - p0.y) * tension);
        let c2 = Point::new(p2.x - (p3.x - p1.x) * tension, p2.y - (p3.y - p1.y) * tension);
        builder.bezier_curve_to(c1, c2, p2);
    }
}

fn build_wave_path(points: &[Point], tension: f32, close_y: Option<f32>) -> Path {
    let mut b = canvas::path::Builder::new();
    if let Some(&first) = points.first() {
        b.move_to(first);
        push_catmull_rom_segments(&mut b, points, tension);
        if let (Some(y), Some(last)) = (close_y, points.last()) {
            b.line_to(Point::new(last.x, y));
            b.line_to(Point::new(first.x, y));
            b.close();
        }
    }
    b.build()
}

fn build_mirror_ribbon(upper: &[Point], lower: &[Point], tension: f32) -> Path {
    let mut b = canvas::path::Builder::new();
    if let (Some(&first_u), Some(&last_l)) = (upper.first(), lower.last()) {
        b.move_to(first_u);
        push_catmull_rom_segments(&mut b, upper, tension);
        b.line_to(last_l);
        let rev_lower: Vec<Point> = lower.iter().copied().rev().collect();
        push_catmull_rom_segments(&mut b, &rev_lower, tension);
        b.close();
    }
    b.build()
}

// --- Миниатюра стиля для карточек во вкладке «Визуализаторы» -------------------------------------

pub struct CardPreview {
    pub style: Style,
    pub accent: Color,
    pub tile: Color,
}

impl canvas::Program<Message> for CardPreview {
    type State = ();

    fn draw(&self, _: &(), renderer: &Renderer, _: &Theme, bounds: Rectangle, _: mouse::Cursor) -> Vec<Geometry> {
        let mut frame = Frame::new(renderer, bounds.size());
        let bg = Path::rounded_rectangle(Point::ORIGIN, bounds.size(), 10.0.into());
        frame.fill(&bg, self.tile);

        let w = bounds.width;
        let h = bounds.height;
        match self.style {
            Style::Wave => {
                let sample = [0.18, 0.34, 0.62, 0.45, 0.82, 0.90, 0.56, 0.74, 0.40, 0.66, 0.32, 0.20];
                let pts: Vec<Point> = sample
                    .iter()
                    .enumerate()
                    .map(|(i, &v)| {
                        let x = (i as f32 / (sample.len() - 1) as f32) * w;
                        let y = h - 8.0 - v * (h - 22.0);
                        Point::new(x, y)
                    })
                    .collect();
                let area = build_wave_path(&pts, 0.2, Some(h));
                let grad = canvas::gradient::Linear::new(Point::new(0.0, 10.0), Point::new(0.0, h))
                    .add_stop(0.0, Color { a: 0.42, ..self.accent })
                    .add_stop(1.0, Color { a: 0.05, ..self.accent });
                frame.fill(&area, grad);
                let crest = build_wave_path(&pts, 0.2, None);
                frame.stroke(&crest, Stroke::default().with_width(2.4).with_color(self.accent));
            }
            Style::Bars => {
                let sample = [0.24, 0.48, 0.76, 0.54, 0.92, 0.68, 0.84, 0.46, 0.72, 0.38, 0.58, 0.28];
                let count = sample.len();
                let pad_x = 14.0;
                let slot = (w - pad_x * 2.0) / count as f32;
                let bar_w = (slot * 0.62).max(4.0);
                let gap = slot - bar_w;
                let max_h = h - 22.0;
                for (i, &v) in sample.iter().enumerate() {
                    let x = pad_x + i as f32 * slot + gap * 0.5;
                    let bh = v * max_h;
                    let y = h - 10.0 - bh;
                    let rect = Path::rounded_rectangle(Point::new(x, y), Size::new(bar_w, bh), (bar_w * 0.45).into());
                    frame.fill(&rect, Color { a: 0.82, ..self.accent });
                    let cap = Path::rounded_rectangle(Point::new(x, y - 4.5), Size::new(bar_w, 2.2), 1.1.into());
                    frame.fill(&cap, self.accent);
                }
            }
        }
        vec![frame.into_geometry()]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefs_round_trip_and_clamps() {
        let parsed = parse(&json!({
            "enabled": true,
            "style": "bars",
            "colorMode": "gradient",
            "colorA": "#112233",
            "colorB": "#AABBCC",
            "height": 5.0,
            "barCount": 120,
            "waveLayers": 9
        }));
        assert!(parsed.enabled);
        assert_eq!(parsed.style, Style::Bars);
        assert_eq!(parsed.color_mode, ColorMode::Gradient);
        assert_eq!(parsed.color_a, [0x11, 0x22, 0x33]);
        assert_eq!(parsed.color_b, [0xAA, 0xBB, 0xCC]);
        assert_eq!(parsed.height, 1.0);
        assert_eq!(parsed.bar_count, 64);
        assert_eq!(parsed.wave_layers, 3);
        assert_eq!(parse(&Value::Null), Prefs::default());
    }

    #[test]
    fn hex_round_trip() {
        assert_eq!(format_hex([255, 204, 0]), "#FFCC00");
        assert_eq!(parse_hex("#ffcc00"), Some([255, 204, 0]));
        assert_eq!(parse_hex("00aaff"), Some([0, 0xaa, 0xff]));
        assert_eq!(parse_hex("xyz"), None);
    }

    #[test]
    fn mirror_produces_symmetric_values() {
        let mut raw = [0.0f32; VIS_BANDS];
        for (i, slot) in raw.iter_mut().enumerate() {
            *slot = (i as f32 + 1.0) / VIS_BANDS as f32;
        }
        let mirrored = build_display_values(&raw, 20, true);
        for i in 0..10 {
            assert!((mirrored[i] - mirrored[19 - i]).abs() < 1e-4, "mismatch at {i}");
        }
    }

    #[test]
    fn play_to_pause_transitions_smoothly_to_idle() {
        let prefs = Prefs::default();
        let mut state = VisState::default();
        let loud = [0.8f32; VIS_BANDS];
        for i in 0..30 {
            state.step(1.0 / 60.0, i == 0, true, 1.0, &prefs, Some(loud));
        }
        let before_pause = state.smoothed[0];
        assert!(before_pause > 0.5, "expected high live energy, got {before_pause}");

        // Первый кадр паузы: значение меняется плавно, без мгновенного падения в 0.
        state.step(1.0 / 60.0, false, false, 1.0, &prefs, None);
        let first_pause = state.smoothed[0];
        assert!(
            (before_pause - first_pause).abs() < 0.15 && first_pause > 0.3,
            "expected smooth first pause frame: before={before_pause}, first={first_pause}"
        );

        for _ in 0..120 {
            state.step(1.0 / 60.0, false, false, 1.0, &prefs, None);
        }
        let idle = preview_spectrum(state.phase);
        assert!(state.play_mix < 0.01, "expected play_mix near 0, got {}", state.play_mix);
        assert!(
            (state.smoothed[0] - idle[0]).abs() < 0.05,
            "expected settled idle curve: got {}, idle={}",
            state.smoothed[0],
            idle[0]
        );
    }

    #[test]
    fn pause_to_play_transitions_without_zero_dip() {
        let prefs = Prefs::default();
        let mut state = VisState::default();
        for i in 0..30 {
            state.step(1.0 / 60.0, i == 0, false, 1.0, &prefs, None);
        }
        let before_play = state.smoothed[0];
        assert!(before_play > 0.1, "expected active idle wave before play, got {before_play}");

        // Переход на play с пустым буфером спектра в первые кадры не должен ронять полосы в 0.
        state.step(1.0 / 60.0, false, true, 1.0, &prefs, Some([0.0; VIS_BANDS]));
        let first_play = state.smoothed[0];
        assert!(
            (first_play - before_play).abs() < 0.1 && first_play > 0.1,
            "expected no zero dip on resume: before={before_play}, first={first_play}"
        );

        let loud = [0.75f32; VIS_BANDS];
        for _ in 0..90 {
            state.step(1.0 / 60.0, false, true, 1.0, &prefs, Some(loud));
        }
        assert!(state.play_mix > 0.99, "expected play_mix near 1, got {}", state.play_mix);
    }
}
