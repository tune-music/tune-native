//! Эффекты подсветки, палитры, контрастный фон неактивной зоны, АРУ, детектор ударов и синхронизация текста.

use crate::keylight::layout::{char_to_key, KeyId};
use crate::keylight::{LyricsSnap, Prefs};
use crate::player::SPECTRUM_BANDS;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    pub const BLACK: Self = Self { r: 0, g: 0, b: 0 };

    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    pub fn from_iced(c: iced::Color) -> Self {
        Self {
            r: (c.r.clamp(0.0, 1.0) * 255.0).round() as u8,
            g: (c.g.clamp(0.0, 1.0) * 255.0).round() as u8,
            b: (c.b.clamp(0.0, 1.0) * 255.0).round() as u8,
        }
    }

    pub fn scale(self, factor: f32) -> Self {
        let f = factor.clamp(0.0, 2.0);
        Self {
            r: ((self.r as f32 * f).round()).clamp(0.0, 255.0) as u8,
            g: ((self.g as f32 * f).round()).clamp(0.0, 255.0) as u8,
            b: ((self.b as f32 * f).round()).clamp(0.0, 255.0) as u8,
        }
    }

    pub fn lerp(self, other: Self, t: f32) -> Self {
        let t = t.clamp(0.0, 1.0);
        Self {
            r: (self.r as f32 + (other.r as f32 - self.r as f32) * t).round().clamp(0.0, 255.0) as u8,
            g: (self.g as f32 + (other.g as f32 - self.g as f32) * t).round().clamp(0.0, 255.0) as u8,
            b: (self.b as f32 + (other.b as f32 - self.b as f32) * t).round().clamp(0.0, 255.0) as u8,
        }
    }

    pub fn add_clamped(self, other: Self) -> Self {
        Self {
            r: self.r.saturating_add(other.r),
            g: self.g.saturating_add(other.g),
            b: self.b.saturating_add(other.b),
        }
    }

    pub fn to_hsv(self) -> (f32, f32, f32) {
        let r = self.r as f32 / 255.0;
        let g = self.g as f32 / 255.0;
        let b = self.b as f32 / 255.0;
        let max = r.max(g).max(b);
        let min = r.min(g).min(b);
        let delta = max - min;
        let h = if delta < 1e-5 {
            0.0
        } else if (max - r).abs() < 1e-5 {
            ((g - b) / delta).rem_euclid(6.0) / 6.0
        } else if (max - g).abs() < 1e-5 {
            ((b - r) / delta + 2.0) / 6.0
        } else {
            ((r - g) / delta + 4.0) / 6.0
        };
        let s = if max < 1e-5 { 0.0 } else { delta / max };
        (h, s, max)
    }

    pub fn from_hsv(h: f32, s: f32, v: f32) -> Self {
        let h = h.rem_euclid(1.0) * 6.0;
        let s = s.clamp(0.0, 1.0);
        let v = v.clamp(0.0, 1.0);
        let i = h.floor() as u8;
        let f = h - h.floor();
        let p = v * (1.0 - s);
        let q = v * (1.0 - s * f);
        let t = v * (1.0 - s * (1.0 - f));
        let (r, g, b) = match i % 6 {
            0 => (v, t, p),
            1 => (q, v, p),
            2 => (p, v, t),
            3 => (p, q, v),
            4 => (t, p, v),
            _ => (v, p, q),
        };
        Self {
            r: (r * 255.0).round() as u8,
            g: (g * 255.0).round() as u8,
            b: (b * 255.0).round() as u8,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Bars,
    Mirror,
    Zones,
    Ripples,
    Starlight,
    Wave,
    Heat,
    Pulse,
    LyricsLetters,
    LyricsWords,
}

impl Mode {
    pub const ALL: [Mode; 10] = [
        Mode::Bars,
        Mode::Mirror,
        Mode::Zones,
        Mode::Ripples,
        Mode::Starlight,
        Mode::Wave,
        Mode::Heat,
        Mode::Pulse,
        Mode::LyricsLetters,
        Mode::LyricsWords,
    ];

    pub fn code(self) -> &'static str {
        match self {
            Mode::Bars => "bars",
            Mode::Mirror => "mirror",
            Mode::Zones => "zones",
            Mode::Ripples => "ripples",
            Mode::Starlight => "starlight",
            Mode::Wave => "wave",
            Mode::Heat => "heat",
            Mode::Pulse => "pulse",
            Mode::LyricsLetters => "lyrics_letters",
            Mode::LyricsWords => "lyrics_words",
        }
    }

    pub fn from_code(code: &str) -> Self {
        Self::ALL.into_iter().find(|m| m.code() == code).unwrap_or(Mode::Bars)
    }

    pub fn label(self) -> &'static str {
        match self {
            Mode::Bars => "Столбцы частот",
            Mode::Mirror => "От центра",
            Mode::Zones => "Зоны по частотам",
            Mode::Ripples => "Волны от ударов",
            Mode::Starlight => "Искры ритма",
            Mode::Wave => "Спектр-волна",
            Mode::Heat => "Тепловая карта",
            Mode::Pulse => "Пульс баса",
            Mode::LyricsLetters => "Текст по буквам",
            Mode::LyricsWords => "Текст по словам",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Mode::Bars => "Классический эквалайзер: басы слева, высокие справа, высота растёт снизу вверх с пиками",
            Mode::Mirror => "Симметричный эквалайзер от середины клавиатуры к краям",
            Mode::Zones => "Басы пульсируют слева, вокал и середина — по центру, верха — справа и в верхнем ряду",
            Mode::Ripples => "На каждом ударе баса или акценте по клавишам расходятся световые кольца из точки частоты",
            Mode::Starlight => "Яркие разноцветные вспышки-искры на клавишах в такт битам и высоким частотам",
            Mode::Wave => "Плавная световая волна поперёк клавиатуры, меняющая высоту и цвет под музыку",
            Mode::Heat => "Мягкое свечение всей клавиатуры, переливающееся по спектру трека",
            Mode::Pulse => "Вся клавиатура дышит в такт басу и громкости — подходит и для однозонной подсветки",
            Mode::LyricsLetters => "Подсвечивает буквы звучащей строки со шлейфом (кириллица и латиница). Без текста включает эквалайзер",
            Mode::LyricsWords => "Подсвечивает все клавиши текущего слова целиком. Без текста включает эквалайзер",
        }
    }

    pub fn uses_lyrics(self) -> bool {
        matches!(self, Mode::LyricsLetters | Mode::LyricsWords)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Palette {
    Cover,
    Spectrum,
    Cyber,
    Aurora,
    Sunset,
    Meter,
    Fire,
    Ocean,
    Accent,
}

impl Palette {
    pub const ALL: [Palette; 9] = [
        Palette::Cover,
        Palette::Spectrum,
        Palette::Cyber,
        Palette::Aurora,
        Palette::Sunset,
        Palette::Meter,
        Palette::Fire,
        Palette::Ocean,
        Palette::Accent,
    ];

    pub fn code(self) -> &'static str {
        match self {
            Palette::Cover => "cover",
            Palette::Spectrum => "spectrum",
            Palette::Cyber => "cyber",
            Palette::Aurora => "aurora",
            Palette::Sunset => "sunset",
            Palette::Meter => "meter",
            Palette::Fire => "fire",
            Palette::Ocean => "ocean",
            Palette::Accent => "accent",
        }
    }

    pub fn from_code(code: &str) -> Self {
        Self::ALL.into_iter().find(|p| p.code() == code).unwrap_or(Palette::Cover)
    }

    pub fn label(self) -> &'static str {
        match self {
            Palette::Cover => "Цвет обложки",
            Palette::Spectrum => "Радуга частот",
            Palette::Cyber => "Киберпанк",
            Palette::Aurora => "Северное сияние",
            Palette::Sunset => "Закат",
            Palette::Meter => "Индикатор",
            Palette::Fire => "Огонь",
            Palette::Ocean => "Океан",
            Palette::Accent => "Акцент Tune",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backdrop {
    Contrast,
    Aurora,
    Rainbow,
    Tone,
    Dark,
}

impl Backdrop {
    pub const ALL: [Backdrop; 5] = [
        Backdrop::Contrast,
        Backdrop::Aurora,
        Backdrop::Rainbow,
        Backdrop::Tone,
        Backdrop::Dark,
    ];

    pub fn code(self) -> &'static str {
        match self {
            Backdrop::Contrast => "contrast",
            Backdrop::Aurora => "aurora",
            Backdrop::Rainbow => "rainbow",
            Backdrop::Tone => "tone",
            Backdrop::Dark => "dark",
        }
    }

    pub fn from_code(code: &str) -> Self {
        Self::ALL.into_iter().find(|b| b.code() == code).unwrap_or(Backdrop::Contrast)
    }

    pub fn label(self) -> &'static str {
        match self {
            Backdrop::Contrast => "Контрастный",
            Backdrop::Aurora => "Перелив",
            Backdrop::Rainbow => "Радуга",
            Backdrop::Tone => "В тон",
            Backdrop::Dark => "Выключен",
        }
    }
}

/// Нормализованная точка светодиода: `x` слева направо (0..1), `y` снизу вверх (0..1).
#[derive(Clone, Copy, Debug)]
pub struct LedPoint {
    pub x: f32,
    pub y: f32,
    pub key: Option<KeyId>,
}

#[derive(Clone, Copy, Debug)]
struct Ripple {
    cx: f32,
    cy: f32,
    radius: f32,
    strength: f32,
    hue_pos: f32,
}

#[derive(Clone, Copy, Debug)]
struct Star {
    cx: f32,
    cy: f32,
    age: f32,
    life: f32,
    strength: f32,
    hue_pos: f32,
}

const MAX_RIPPLES: usize = 8;
const MAX_STARS: usize = 24;

pub struct Engine {
    smooth: [f32; SPECTRUM_BANDS],
    peaks: [f32; SPECTRUM_BANDS],
    agc_peak: f32,
    bass_fast: f32,
    bass_slow: f32,
    mid_fast: f32,
    mid_slow: f32,
    high_fast: f32,
    high_slow: f32,
    bass_cooldown: f32,
    mid_cooldown: f32,
    high_cooldown: f32,
    star_cooldown: f32,
    pulse_wave: f32,
    ripples: Vec<Ripple>,
    stars: Vec<Star>,
    rng_state: u32,
    key_glow: [f32; KeyId::COUNT],
    active_line: Option<String>,
    has_active_lyrics: bool,
    time: f32,
    activity: f32,
}

impl Default for Engine {
    fn default() -> Self {
        Self::new()
    }
}

impl Engine {
    pub fn new() -> Self {
        Self {
            smooth: [0.0; SPECTRUM_BANDS],
            peaks: [0.0; SPECTRUM_BANDS],
            agc_peak: 0.15,
            bass_fast: 0.0,
            bass_slow: 0.0,
            mid_fast: 0.0,
            mid_slow: 0.0,
            high_fast: 0.0,
            high_slow: 0.0,
            bass_cooldown: 0.0,
            mid_cooldown: 0.0,
            high_cooldown: 0.0,
            star_cooldown: 0.0,
            pulse_wave: 0.0,
            ripples: Vec::with_capacity(MAX_RIPPLES),
            stars: Vec::with_capacity(MAX_STARS),
            rng_state: 0x6D2B_79F5,
            key_glow: [0.0; KeyId::COUNT],
            active_line: None,
            has_active_lyrics: false,
            time: 0.0,
            activity: 0.0,
        }
    }

    pub fn active_line(&self) -> Option<&str> {
        self.active_line.as_deref()
    }

    fn next_rand(&mut self) -> f32 {
        let mut x = self.rng_state;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.rng_state = x;
        (x >> 8) as f32 / ((1u32 << 24) as f32)
    }

    pub fn step(
        &mut self,
        dt: f32,
        raw_spectrum: &[f32; SPECTRUM_BANDS],
        gain: f32,
        playing: bool,
        prefs: &Prefs,
        lyrics: Option<&LyricsSnap>,
        position_secs: f32,
    ) {
        let dt = dt.clamp(0.001, 0.2);
        self.time += dt;

        let target_act = if playing { 1.0 } else { 0.0 };
        let act_rate = if playing { 14.0 } else { 6.0 };
        self.activity += (target_act - self.activity) * (1.0 - (-dt * act_rate).exp());
        if !playing && self.activity < 0.01 {
            self.activity = 0.0;
        }

        // Адаптивная АРУ под громкость трека: тихие и громкие треки используют всю шкалу 0..1.
        let safe_gain = gain.max(0.05);
        let mut frame_max = 0.0f32;
        if playing {
            for &raw in raw_spectrum {
                frame_max = frame_max.max(raw / safe_gain);
            }
            if frame_max > self.agc_peak {
                self.agc_peak += (frame_max - self.agc_peak) * (1.0 - (-dt * 6.0).exp());
            } else {
                let floor = 0.06;
                let target = frame_max.max(floor);
                self.agc_peak += (target - self.agc_peak) * (1.0 - (-dt * 0.45).exp());
            }
        }
        let norm_ref = self.agc_peak.max(0.06);

        let smooth_k = prefs.smoothness.clamp(0.0, 1.0);
        let attack = 36.0 - 20.0 * smooth_k;
        let release = 16.0 - 11.0 * smooth_k;
        let peak_fall = 1.4 - 0.9 * smooth_k;

        let sens = prefs.sensitivity.clamp(0.2, 2.5);
        for (i, &raw) in raw_spectrum.iter().enumerate() {
            let val = if playing {
                let norm = ((raw / safe_gain) / norm_ref) * sens;
                norm.max(0.0).powf(0.75).min(1.0)
            } else {
                0.0
            };
            let rate = if val > self.smooth[i] { attack } else { release };
            self.smooth[i] += (val - self.smooth[i]) * (1.0 - (-dt * rate).exp());
            if self.smooth[i] >= self.peaks[i] {
                self.peaks[i] = self.smooth[i];
            } else {
                self.peaks[i] = (self.peaks[i] - peak_fall * dt).max(self.smooth[i]);
            }
        }

        // Трёхполосный детектор атак для волн, пульса и искр.
        let bass = (self.smooth[0] + self.smooth[1] + self.smooth[2] + self.smooth[3]) * 0.25;
        let mid = (self.smooth[5] + self.smooth[6] + self.smooth[7] + self.smooth[8]) * 0.25;
        let high = (self.smooth[11] + self.smooth[12] + self.smooth[13] + self.smooth[14]) * 0.25;

        self.bass_fast += (bass - self.bass_fast) * (1.0 - (-dt * 32.0).exp());
        self.bass_slow += (bass - self.bass_slow) * (1.0 - (-dt * 4.0).exp());
        self.mid_fast += (mid - self.mid_fast) * (1.0 - (-dt * 32.0).exp());
        self.mid_slow += (mid - self.mid_slow) * (1.0 - (-dt * 4.5).exp());
        self.high_fast += (high - self.high_fast) * (1.0 - (-dt * 34.0).exp());
        self.high_slow += (high - self.high_slow) * (1.0 - (-dt * 5.0).exp());

        self.bass_cooldown = (self.bass_cooldown - dt).max(0.0);
        self.mid_cooldown = (self.mid_cooldown - dt).max(0.0);
        self.high_cooldown = (self.high_cooldown - dt).max(0.0);
        self.star_cooldown = (self.star_cooldown - dt).max(0.0);
        self.pulse_wave = (self.pulse_wave * (-dt * 6.5).exp()).max(0.0);

        if playing {
            if self.bass_cooldown <= 0.0 && (self.bass_fast - self.bass_slow) > 0.085 && self.bass_fast > 0.18 {
                let cx = 0.16 + ((self.time * 1.7).sin() * 0.5 + 0.5) * 0.18;
                let cy = 0.30 + ((self.time * 2.3).cos() * 0.5 + 0.5) * 0.40;
                self.push_ripple(Ripple {
                    cx,
                    cy,
                    radius: 0.02,
                    strength: (self.bass_fast * 1.2).clamp(0.6, 1.0),
                    hue_pos: 0.08,
                });
                self.pulse_wave = 1.0;
                self.bass_cooldown = 0.17;
                for _ in 0..2 {
                    self.spawn_star(0.05..0.42, (self.bass_fast * 1.15).clamp(0.65, 1.0));
                }
            }
            if self.mid_cooldown <= 0.0 && (self.mid_fast - self.mid_slow) > 0.095 && self.mid_fast > 0.20 {
                let cx = 0.44 + ((self.time * 2.1).sin() * 0.5 + 0.5) * 0.14;
                let cy = 0.40 + ((self.time * 2.7).cos() * 0.5 + 0.5) * 0.30;
                self.push_ripple(Ripple {
                    cx,
                    cy,
                    radius: 0.02,
                    strength: (self.mid_fast * 1.15).clamp(0.55, 1.0),
                    hue_pos: 0.45,
                });
                self.mid_cooldown = 0.19;
                self.spawn_star(0.32..0.70, (self.mid_fast * 1.1).clamp(0.55, 1.0));
            }
            if self.high_cooldown <= 0.0 && (self.high_fast - self.high_slow) > 0.09 && self.high_fast > 0.18 {
                let cx = 0.68 + ((self.time * 2.9).sin() * 0.5 + 0.5) * 0.22;
                let cy = 0.45 + ((self.time * 1.9).cos() * 0.5 + 0.5) * 0.42;
                self.push_ripple(Ripple {
                    cx,
                    cy,
                    radius: 0.02,
                    strength: (self.high_fast * 1.15).clamp(0.5, 1.0),
                    hue_pos: 0.85,
                });
                self.high_cooldown = 0.18;
                for _ in 0..2 {
                    self.spawn_star(0.58..0.96, (self.high_fast * 1.15).clamp(0.55, 1.0));
                }
            }

            let energy = (bass * 0.45 + mid * 0.35 + high * 0.35).clamp(0.0, 1.0);
            if self.star_cooldown <= 0.0 && energy > 0.14 {
                self.spawn_star(0.04..0.96, (0.45 + energy * 0.65).clamp(0.45, 1.0));
                self.star_cooldown = (0.14 - energy * 0.08).clamp(0.05, 0.14);
            }
        }

        for r in &mut self.ripples {
            r.radius += dt * 1.2;
            r.strength *= (-dt * 1.65).exp();
        }
        self.ripples.retain(|r| r.strength > 0.03 && r.radius < 1.6);

        for s in &mut self.stars {
            s.age += dt;
        }
        self.stars.retain(|s| s.age < s.life);

        // Затухание шлейфа клавиш для режимов текста.
        let glow_decay = (-dt * 3.8).exp();
        for g in &mut self.key_glow {
            *g *= glow_decay;
            if *g < 0.01 {
                *g = 0.0;
            }
        }

        self.active_line = None;
        self.has_active_lyrics = false;
        if playing && prefs.mode.uses_lyrics() {
            if let Some(lyr) = lyrics {
                self.step_lyrics(lyr, position_secs, prefs.mode);
            }
        }
    }

    fn push_ripple(&mut self, ripple: Ripple) {
        if self.ripples.len() >= MAX_RIPPLES {
            self.ripples.remove(0);
        }
        self.ripples.push(ripple);
    }

    fn spawn_star(&mut self, x_range: std::ops::Range<f32>, strength: f32) {
        if self.stars.len() >= MAX_STARS {
            self.stars.remove(0);
        }
        let rx = self.next_rand();
        let ry = self.next_rand();
        let rl = self.next_rand();
        let rh = self.next_rand();
        let cx = x_range.start + rx * (x_range.end - x_range.start);
        let cy = 0.06 + ry * 0.88;
        let life = 0.36 + rl * 0.34;
        self.stars.push(Star {
            cx,
            cy,
            age: 0.0,
            life,
            strength,
            hue_pos: rh,
        });
    }

    fn step_lyrics(&mut self, lyrics: &LyricsSnap, pos: f32, mode: Mode) {
        if lyrics.lines.is_empty() {
            return;
        }
        let mut idx = None;
        for (i, (t, _)) in lyrics.lines.iter().enumerate() {
            if *t <= pos + 0.05 {
                idx = Some(i);
            } else {
                break;
            }
        }
        let Some(i) = idx else { return };
        let (t_start, ref text) = lyrics.lines[i];
        if text.trim().is_empty() {
            return;
        }
        let next_t = lyrics
            .lines
            .get(i + 1)
            .map(|(t, _)| *t)
            .unwrap_or_else(|| (t_start + 4.5).min(lyrics.duration.max(t_start + 4.5)));
        let span = (next_t - t_start).clamp(0.4, 8.0) * 0.90;
        let elapsed = (pos - t_start).max(0.0);

        self.active_line = Some(text.clone());
        self.has_active_lyrics = true;

        match mode {
            Mode::LyricsLetters => {
                let keys: Vec<KeyId> = text.chars().filter_map(char_to_key).collect();
                if keys.is_empty() {
                    self.has_active_lyrics = false;
                    return;
                }
                let per_char = (span / keys.len() as f32).min(0.18).max(0.045);
                let active_pos = elapsed / per_char;
                let char_idx = (active_pos.floor() as usize).min(keys.len() - 1);
                let frac = active_pos - active_pos.floor();
                let key = keys[char_idx];
                let same_as_prev = char_idx > 0 && keys[char_idx - 1] == key;
                let level = if same_as_prev && frac < 0.22 { 0.25 } else { 1.0 };
                if elapsed <= per_char * keys.len() as f32 + 0.35 {
                    self.key_glow[key.index()] = level;
                }
            }
            Mode::LyricsWords => {
                let words: Vec<&str> = text.split_whitespace().collect();
                if words.is_empty() {
                    self.has_active_lyrics = false;
                    return;
                }
                let total_chars: usize = words.iter().map(|w| w.chars().count().max(1)).sum();
                let mut cursor = 0.0f32;
                let mut chosen = words[words.len() - 1];
                for word in &words {
                    let w_span = span * (word.chars().count().max(1) as f32 / total_chars.max(1) as f32);
                    if elapsed < cursor + w_span {
                        chosen = word;
                        break;
                    }
                    cursor += w_span;
                }
                for key in chosen.chars().filter_map(char_to_key) {
                    self.key_glow[key.index()] = 1.0;
                }
            }
            _ => {}
        }
    }

    fn effective_mode(&self, mode: Mode) -> Mode {
        match mode {
            Mode::LyricsLetters if !self.has_active_lyrics => Mode::Bars,
            Mode::LyricsWords if !self.has_active_lyrics => Mode::Pulse,
            other => other,
        }
    }

    pub fn render(&self, points: &[LedPoint], out: &mut [Rgb], prefs: &Prefs, cover: Rgb, accent: Rgb) {
        if out.len() != points.len() {
            return;
        }
        let mode = self.effective_mode(prefs.mode);
        let bg_floor = prefs.background_glow.clamp(0.0, 0.65);
        let master = prefs.brightness.clamp(0.05, 1.0);
        let vivid_cover = vivid_cover_color(cover);

        let bass_level = (self.smooth[0] + self.smooth[1] + self.smooth[2] + self.smooth[3]) * 0.25;
        let mid_level = (self.smooth[4] + self.smooth[5] + self.smooth[6] + self.smooth[7] + self.smooth[8] + self.smooth[9]) / 6.0;
        let high_level = (self.smooth[10] + self.smooth[11] + self.smooth[12] + self.smooth[13] + self.smooth[14] + self.smooth[15]) / 6.0;

        for (pt, dst) in points.iter().zip(out.iter_mut()) {
            let x = pt.x.clamp(0.0, 1.0);
            let y = pt.y.clamp(0.0, 1.0);

            let (mut intensity, color_pos, peak_boost) = match mode {
                Mode::Bars => {
                    let band_f = x * (SPECTRUM_BANDS - 1) as f32;
                    let level = sample_band(&self.smooth, band_f);
                    let peak = sample_band(&self.peaks, band_f);
                    let row_bot = y * 0.84;
                    let bar = ((level - row_bot) / 0.16).clamp(0.0, 1.0);
                    let peak_glow = if (y - peak).abs() < 0.10 && peak > 0.08 {
                        (1.0 - (y - peak).abs() / 0.10) * 0.95
                    } else {
                        0.0
                    };
                    (bar.max(peak_glow), (x, y), peak_glow)
                }
                Mode::Mirror => {
                    let dist = ((x - 0.5).abs() * 2.0).clamp(0.0, 1.0);
                    let band_f = dist * (SPECTRUM_BANDS - 1) as f32;
                    let level = sample_band(&self.smooth, band_f);
                    let peak = sample_band(&self.peaks, band_f);
                    let row_bot = y * 0.84;
                    let bar = ((level - row_bot) / 0.16).clamp(0.0, 1.0);
                    let peak_glow = if (y - peak).abs() < 0.10 && peak > 0.08 {
                        (1.0 - (y - peak).abs() / 0.10) * 0.95
                    } else {
                        0.0
                    };
                    (bar.max(peak_glow), (dist, y), peak_glow)
                }
                Mode::Zones => {
                    let g_bass = gaussian(x, 0.16, 0.26);
                    let g_mid = gaussian(x, 0.50, 0.28);
                    let g_high = gaussian(x, 0.84, 0.26) * (0.65 + 0.35 * y);
                    let e_bass = g_bass * bass_level;
                    let e_mid = g_mid * mid_level;
                    let e_high = g_high * high_level;
                    let total = (e_bass + e_mid + e_high).min(1.0);
                    let hue_x = if total > 0.01 {
                        (e_bass * 0.08 + e_mid * 0.50 + e_high * 0.92) / (e_bass + e_mid + e_high)
                    } else {
                        x
                    };
                    (total, (hue_x, total), if total > 0.85 { (total - 0.85) * 2.0 } else { 0.0 })
                }
                Mode::Ripples => {
                    let mut sum = 0.0f32;
                    let mut hue_acc = x;
                    let mut best = 0.0f32;
                    for r in &self.ripples {
                        let dx = x - r.cx;
                        let dy = (y - r.cy) * 0.55;
                        let dist = (dx * dx + dy * dy).sqrt();
                        let ring = (1.0 - ((dist - r.radius).abs() / 0.24)).max(0.0);
                        let contrib = ring * ring * r.strength;
                        sum += contrib;
                        if contrib > best {
                            best = contrib;
                            hue_acc = r.hue_pos;
                        }
                    }
                    (sum.min(1.0), (hue_acc, sum.min(1.0)), best * 0.5)
                }
                Mode::Starlight => {
                    let mut sum = 0.0f32;
                    let mut best = 0.0f32;
                    let mut hue_acc = x;
                    for s in &self.stars {
                        let dx = x - s.cx;
                        let dy = (y - s.cy) * 0.65;
                        let dist2 = dx * dx + dy * dy;
                        let env = ((s.age / s.life) * std::f32::consts::PI).sin().max(0.0);
                        let spot = (-dist2 / 0.016).exp();
                        let contrib = spot * env * s.strength;
                        sum += contrib;
                        if contrib > best {
                            best = contrib;
                            hue_acc = s.hue_pos;
                        }
                    }
                    let amp = sum.min(1.0);
                    (amp, (hue_acc, amp), (best * 0.7).min(1.0))
                }
                Mode::Wave => {
                    let band_f = x * (SPECTRUM_BANDS - 1) as f32;
                    let level = sample_band(&self.smooth, band_f);
                    let sway = (x * 6.5 - self.time * 2.8).sin() * (0.14 + 0.26 * bass_level);
                    let wave_y = (0.18 + level * 0.72 + sway * 0.45).clamp(0.05, 0.96);
                    let dist = (y - wave_y).abs();
                    let ribbon = (1.0 - dist / 0.26).clamp(0.0, 1.0);
                    let fill_below = if y < wave_y {
                        0.45 * (1.0 - (wave_y - y) * 0.85).clamp(0.0, 1.0) * (0.35 + 0.65 * level)
                    } else {
                        0.0
                    };
                    let val = ribbon.max(fill_below).min(1.0);
                    let crest = if dist < 0.09 { (1.0 - dist / 0.09) * 0.75 } else { 0.0 };
                    (val, ((x + self.time * 0.08).rem_euclid(1.0), val), crest)
                }
                Mode::Heat => {
                    let band_f = x * (SPECTRUM_BANDS - 1) as f32;
                    let local = sample_band(&self.smooth, band_f);
                    let wave = 0.5 + 0.5 * (x * 4.5 - self.time * 1.8 + y * 1.5).sin();
                    let val = (local * 0.85 + wave * (bass_level * 0.32 + 0.06)).min(1.0);
                    (val, ((x + self.time * 0.06).rem_euclid(1.0), val), 0.0)
                }
                Mode::Pulse => {
                    let dx = x - 0.5;
                    let dy = (y - 0.45) * 0.65;
                    let rad = (dx * dx + dy * dy).sqrt();
                    let wave_front = ((1.0 - rad * 1.15).clamp(0.0, 1.0)) * self.pulse_wave * 0.45;
                    let overall = (bass_level * 0.65 + mid_level * 0.25 + high_level * 0.10 + wave_front).min(1.0);
                    let hue_x = (x + self.pulse_wave * 0.18 + self.time * 0.05).rem_euclid(1.0);
                    (overall, (hue_x, overall), if self.pulse_wave > 0.5 { (self.pulse_wave - 0.5) * 0.8 } else { 0.0 })
                }
                Mode::LyricsLetters | Mode::LyricsWords => {
                    let glow = pt.key.map_or(0.0, |k| self.key_glow[k.index()]);
                    let hue_x = (x + (1.0 - glow) * 0.14).rem_euclid(1.0);
                    (glow, (hue_x, glow), if glow > 0.85 { (glow - 0.85) * 3.0 } else { 0.0 })
                }
            };

            intensity = (intensity * self.activity).clamp(0.0, 1.0);
            let base_color = palette_color(prefs.palette, color_pos.0, color_pos.1, self.time, vivid_cover, accent);

            let bg_color = if prefs.backdrop == Backdrop::Dark || bg_floor <= 0.001 {
                Rgb::BLACK
            } else {
                let wave = 0.78 + 0.22 * (x * 3.2 - self.time * 1.4 + y * 1.8).sin();
                let breath = (wave + bass_level * 0.25).clamp(0.45, 1.25);
                let bg_scale = (bg_floor * breath * (0.35 + 0.65 * self.activity)).clamp(0.0, 0.85);
                backdrop_color(prefs.backdrop, prefs.palette, x, y, self.time, vivid_cover, accent)
                    .scale(bg_scale)
            };

            let fg_color = base_color
                .add_clamped(Rgb::new(255, 255, 255).scale(peak_boost * 0.45 * self.activity));

            let mixed = if bg_color == Rgb::BLACK {
                fg_color.scale(intensity)
            } else {
                bg_color.lerp(fg_color, intensity.powf(0.85))
            };
            *dst = mixed.scale(master);
        }
    }
}

fn gaussian(x: f32, center: f32, sigma: f32) -> f32 {
    let d = (x - center) / sigma.max(0.01);
    (-0.5 * d * d).exp()
}

fn sample_band(bands: &[f32; SPECTRUM_BANDS], pos: f32) -> f32 {
    let clamped = pos.clamp(0.0, (SPECTRUM_BANDS - 1) as f32);
    let lo = clamped.floor() as usize;
    let hi = (lo + 1).min(SPECTRUM_BANDS - 1);
    let t = clamped - lo as f32;
    bands[lo] + (bands[hi] - bands[lo]) * t
}

fn vivid_cover_color(cover: Rgb) -> Rgb {
    let (h, s, _v) = cover.to_hsv();
    if s < 0.08 {
        Rgb::new(255, 240, 210)
    } else {
        Rgb::from_hsv(h, s.max(0.72), 1.0)
    }
}

fn analogous_gradient(seed: Rgb, x: f32, y: f32, time: f32) -> Rgb {
    let (h, s, _) = seed.to_hsv();
    if s < 0.22 {
        // Для монохромных обложек — тёплое золото в жемчужно-голубой перелив.
        let c1 = Rgb::new(255, 215, 145);
        let c2 = Rgb::new(150, 200, 255);
        return c1.lerp(c2, (x * 0.65 + y * 0.35).clamp(0.0, 1.0));
    }
    let drift = 0.03 * (time * 0.6).sin();
    let shift = -0.09 + 0.18 * (x * 0.7 + y * 0.3) + drift;
    let base = Rgb::from_hsv((h + shift).rem_euclid(1.0), s.max(0.78), 1.0);
    let hi = Rgb::from_hsv((h + shift + 0.04).rem_euclid(1.0), (s * 0.55).max(0.32), 1.0);
    base.lerp(hi, (y - 0.65).max(0.0) / 0.35 * 0.55)
}

fn palette_color(palette: Palette, x: f32, y: f32, time: f32, vivid_cover: Rgb, accent: Rgb) -> Rgb {
    match palette {
        Palette::Cover => analogous_gradient(vivid_cover, x, y, time),
        Palette::Spectrum => Rgb::from_hsv((0.76 - x * 0.76 + time * 0.03).rem_euclid(1.0), 0.94, 1.0),
        Palette::Cyber => {
            let t = (x * 0.75 + y * 0.25 + 0.08 * (time * 0.9).sin()).clamp(0.0, 1.0);
            if t < 0.5 {
                Rgb::new(236, 40, 220).lerp(Rgb::new(139, 92, 246), t / 0.5)
            } else {
                Rgb::new(139, 92, 246).lerp(Rgb::new(34, 211, 238), (t - 0.5) / 0.5)
            }
        }
        Palette::Aurora => {
            let flow = (x * 0.7 + y * 0.3 + 0.12 * (time * 0.7 - x * 2.0).sin()).clamp(0.0, 1.0);
            if flow < 0.5 {
                Rgb::new(16, 220, 145).lerp(Rgb::new(20, 184, 220), flow / 0.5)
            } else {
                Rgb::new(20, 184, 220).lerp(Rgb::new(168, 85, 247), (flow - 0.5) / 0.5)
            }
        }
        Palette::Sunset => {
            let t = (x * 0.5 + y * 0.5).clamp(0.0, 1.0);
            if t < 0.5 {
                Rgb::new(244, 63, 94).lerp(Rgb::new(251, 146, 60), t / 0.5)
            } else {
                Rgb::new(251, 146, 60).lerp(Rgb::new(253, 224, 71), (t - 0.5) / 0.5)
            }
        }
        Palette::Meter => {
            if y < 0.55 {
                Rgb::new(34, 211, 102).lerp(Rgb::new(250, 204, 21), y / 0.55)
            } else {
                Rgb::new(250, 204, 21).lerp(Rgb::new(244, 63, 94), (y - 0.55) / 0.45)
            }
        }
        Palette::Fire => {
            if y < 0.5 {
                Rgb::new(190, 24, 12).lerp(Rgb::new(249, 115, 22), y / 0.5)
            } else {
                Rgb::new(249, 115, 22).lerp(Rgb::new(253, 224, 71), (y - 0.5) / 0.5)
            }
        }
        Palette::Ocean => Rgb::new(29, 78, 216)
            .lerp(Rgb::new(56, 189, 248), x * 0.6 + y * 0.4)
            .lerp(Rgb::new(224, 242, 254), (y - 0.65).max(0.0) / 0.35),
        Palette::Accent => analogous_gradient(accent, x, y, time),
    }
}

fn backdrop_color(
    backdrop: Backdrop,
    palette: Palette,
    x: f32,
    y: f32,
    time: f32,
    vivid_cover: Rgb,
    accent: Rgb,
) -> Rgb {
    match backdrop {
        Backdrop::Dark => Rgb::BLACK,
        Backdrop::Contrast => match palette {
            Palette::Fire | Palette::Meter | Palette::Sunset => {
                Rgb::new(35, 95, 245).lerp(Rgb::new(115, 85, 245), (x * 0.65 + y * 0.35).clamp(0.0, 1.0))
            }
            Palette::Ocean => {
                Rgb::new(245, 95, 55).lerp(Rgb::new(251, 165, 60), (x * 0.6 + y * 0.4).clamp(0.0, 1.0))
            }
            Palette::Cyber => {
                Rgb::new(245, 170, 35).lerp(Rgb::new(55, 225, 165), (x * 0.5 + y * 0.5).clamp(0.0, 1.0))
            }
            Palette::Aurora => {
                Rgb::new(225, 55, 155).lerp(Rgb::new(250, 125, 65), (x * 0.6 + y * 0.4).clamp(0.0, 1.0))
            }
            Palette::Spectrum => {
                Rgb::from_hsv((0.26 - x * 0.76 + time * 0.03).rem_euclid(1.0), 0.88, 1.0)
            }
            Palette::Cover => {
                let (h, _, _) = vivid_cover.to_hsv();
                let comp = (h + 0.48 + 0.12 * (x - 0.5) + 0.03 * (time * 0.5).sin()).rem_euclid(1.0);
                Rgb::from_hsv(comp, 0.90, 1.0)
            }
            Palette::Accent => {
                let (h, _, _) = accent.to_hsv();
                let comp = (h + 0.48 + 0.12 * (x - 0.5) + 0.03 * (time * 0.5).sin()).rem_euclid(1.0);
                Rgb::from_hsv(comp, 0.90, 1.0)
            }
        },
        Backdrop::Aurora => {
            let phase = (0.5 + 0.5 * (x * 3.1 - time * 0.55 + y * 1.4).sin()).clamp(0.0, 1.0);
            if phase < 0.5 {
                Rgb::new(45, 110, 245).lerp(Rgb::new(20, 210, 175), phase / 0.5)
            } else {
                Rgb::new(20, 210, 175).lerp(Rgb::new(190, 75, 245), (phase - 0.5) / 0.5)
            }
        }
        Backdrop::Rainbow => Rgb::from_hsv((x * 0.85 + y * 0.15 - time * 0.05).rem_euclid(1.0), 0.90, 1.0),
        Backdrop::Tone => {
            let base = palette_color(palette, x, y, time, vivid_cover, accent);
            let (h, s, v) = base.to_hsv();
            Rgb::from_hsv((h + 0.10).rem_euclid(1.0), s.max(0.75), v)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keylight::layout::preview_layout;

    fn sample_points() -> Vec<LedPoint> {
        preview_layout()
            .iter()
            .map(|k| LedPoint {
                x: (k.x + k.w * 0.5) / 18.5,
                y: 1.0 - (k.row as f32 / 5.0),
                key: k.key_id,
            })
            .collect()
    }

    #[test]
    fn all_modes_render_visible_output() {
        let pts = sample_points();
        let mut out = vec![Rgb::BLACK; pts.len()];
        let low = [0.05; SPECTRUM_BANDS];
        let high = [0.65; SPECTRUM_BANDS];
        let lyrics = LyricsSnap {
            track_id: "t1".into(),
            lines: vec![(0.0, "привет мир".into()), (4.0, "дальше".into())],
            duration: 10.0,
        };
        for mode in Mode::ALL {
            let mut prefs = Prefs::default();
            prefs.enabled = true;
            prefs.mode = mode;
            let mut engine = Engine::new();
            engine.step(0.033, &low, 1.0, true, &prefs, Some(&lyrics), 0.1);
            for _ in 0..8 {
                engine.step(0.033, &high, 1.0, true, &prefs, Some(&lyrics), 0.3);
            }
            engine.render(&pts, &mut out, &prefs, Rgb::new(80, 140, 240), Rgb::new(255, 200, 40));
            let lit = out.iter().filter(|c| c.r > 5 || c.g > 5 || c.b > 5).count();
            assert!(lit > 0, "mode {mode:?} rendered all black");
        }
    }

    #[test]
    fn bars_zero_signal_is_dark_on_bottom_row() {
        let mut prefs = Prefs::default();
        prefs.enabled = true;
        prefs.mode = Mode::Bars;
        prefs.background_glow = 0.0;
        let engine = Engine::new();
        let pts = vec![
            LedPoint { x: 0.2, y: 0.0, key: None },
            LedPoint { x: 0.5, y: 0.0, key: None },
            LedPoint { x: 0.8, y: 1.0, key: None },
        ];
        let mut out = vec![Rgb::new(1, 1, 1); 3];
        engine.render(&pts, &mut out, &prefs, Rgb::new(100, 200, 255), Rgb::new(255, 200, 0));
        assert_eq!(out, vec![Rgb::BLACK, Rgb::BLACK, Rgb::BLACK]);
    }

    #[test]
    fn contrast_backdrop_lights_inactive_area_with_distinct_color() {
        let mut prefs = Prefs::default();
        prefs.enabled = true;
        prefs.mode = Mode::Bars;
        prefs.palette = Palette::Fire;
        prefs.backdrop = Backdrop::Contrast;
        prefs.background_glow = 0.30;

        let mut engine = Engine::new();
        let spec = [0.0; SPECTRUM_BANDS];
        engine.step(0.05, &spec, 1.0, true, &prefs, None, 0.0);

        let pts = vec![LedPoint { x: 0.5, y: 1.0, key: None }];
        let mut out = vec![Rgb::BLACK; 1];
        engine.render(&pts, &mut out, &prefs, Rgb::new(255, 80, 20), Rgb::new(255, 200, 0));
        // Для палитры «Огонь» контрастный фон должен светиться холодным сине-фиолетовым оттенком.
        assert!(out[0].b > out[0].r && out[0].b > 20, "expected blue contrast backdrop, got {:?}", out[0]);

        prefs.backdrop = Backdrop::Dark;
        engine.render(&pts, &mut out, &prefs, Rgb::new(255, 80, 20), Rgb::new(255, 200, 0));
        assert_eq!(out[0], Rgb::BLACK);
    }

    #[test]
    fn starlight_spawns_stars_on_energetic_spectrum() {
        let mut prefs = Prefs::default();
        prefs.enabled = true;
        prefs.mode = Mode::Starlight;
        let mut engine = Engine::new();
        let punch = [0.6; SPECTRUM_BANDS];
        for i in 0..8 {
            engine.step(0.04, &punch, 1.0, true, &prefs, None, i as f32 * 0.04);
        }
        assert!(!engine.stars.is_empty(), "expected Starlight to spawn stars");
    }

    #[test]
    fn ripples_spawn_on_beat_transient() {
        let mut prefs = Prefs::default();
        prefs.enabled = true;
        prefs.mode = Mode::Ripples;
        let mut engine = Engine::new();
        let quiet = [0.04; SPECTRUM_BANDS];
        for _ in 0..10 {
            engine.step(0.033, &quiet, 1.0, true, &prefs, None, 0.0);
        }
        let mut punch = [0.05; SPECTRUM_BANDS];
        punch[0] = 0.45;
        punch[1] = 0.45;
        punch[2] = 0.40;
        for _ in 0..4 {
            engine.step(0.033, &punch, 1.0, true, &prefs, None, 0.5);
        }
        assert!(!engine.ripples.is_empty(), "expected beat ripple to spawn");
    }

    #[test]
    fn cover_palette_boosts_dark_tint() {
        let vivid = vivid_cover_color(Rgb::new(30, 20, 45));
        let max_ch = vivid.r.max(vivid.g).max(vivid.b);
        assert!(max_ch > 180, "expected bright cover color, got {vivid:?}");
    }

    #[test]
    fn lyrics_letters_lights_exact_cyrillic_keys_and_repeats() {
        let mut prefs = Prefs::default();
        prefs.enabled = true;
        prefs.mode = Mode::LyricsLetters;
        prefs.background_glow = 0.0;
        let lyrics = LyricsSnap {
            track_id: "t1".into(),
            lines: vec![(1.0, "привет".into()), (3.0, "класс".into()), (5.0, "конец".into())],
            duration: 8.0,
        };
        let mut engine = Engine::new();
        let zero = [0.0; SPECTRUM_BANDS];
        engine.step(0.033, &zero, 1.0, true, &prefs, Some(&lyrics), 1.02);
        assert!(engine.key_glow[KeyId::G.index()] > 0.9);
        assert_eq!(engine.key_glow[KeyId::H.index()], 0.0);

        let mut engine2 = Engine::new();
        engine2.step(0.033, &zero, 1.0, true, &prefs, Some(&lyrics), 3.73);
        let dip = engine2.key_glow[KeyId::C.index()];
        engine2.step(0.05, &zero, 1.0, true, &prefs, Some(&lyrics), 3.78);
        let peak = engine2.key_glow[KeyId::C.index()];
        assert!(dip < 0.4 && peak > 0.9, "dip={dip}, peak={peak}");
    }

    #[test]
    fn lyrics_falls_back_to_equalizer_without_text() {
        let mut prefs = Prefs::default();
        prefs.enabled = true;
        prefs.mode = Mode::LyricsLetters;
        let mut engine = Engine::new();
        let spectrum = [0.5; SPECTRUM_BANDS];
        engine.step(0.033, &spectrum, 1.0, true, &prefs, None, 1.0);
        assert_eq!(engine.effective_mode(prefs.mode), Mode::Bars);
    }
}
