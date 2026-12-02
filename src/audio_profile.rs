//! Акустический профиль трека: энергия, бас, яркость, темп и настроение.
//! Считается чистым Rust-DSP по PCM-сэмплам один раз на трек и кешируется на диске
//! в `audio-profiles.json`. Используется для подбора локальных, удалённых и
//! каталожных треков в «Моей волне» под настроение и характер волны.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use serde_json::{json, Map, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mood {
    Active,
    Fun,
    Calm,
    Sad,
}

impl Mood {
    pub fn as_str(self) -> &'static str {
        match self {
            Mood::Active => "active",
            Mood::Fun => "fun",
            Mood::Calm => "calm",
            Mood::Sad => "sad",
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "active" => Some(Mood::Active),
            "fun" => Some(Mood::Fun),
            "calm" => Some(Mood::Calm),
            "sad" => Some(Mood::Sad),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AudioProfile {
    pub energy: f32,
    pub bass: f32,
    pub brightness: f32,
    pub tempo: f32,
    pub pulse: f32,
    pub mood: Mood,
    pub vocal: Option<f32>,
    pub timbre: Option<[f32; 12]>,
}

const TIMBRE_BANDS: [f32; 12] = [
    55.0, 85.0, 130.0, 200.0, 310.0, 480.0, 740.0, 1150.0, 1780.0, 2750.0, 4200.0, 5100.0,
];
const TIMBRE_WIN: usize = 512;

impl AudioProfile {
    pub fn to_json(self) -> Value {
        let round3 = |x: f32| ((x.clamp(0.0, 1.0) as f64) * 1000.0).round() / 1000.0;
        let round3s = |x: f32| ((x as f64) * 1000.0).round() / 1000.0;
        let tempo = ((self.tempo.clamp(40.0, 220.0) as f64) * 10.0).round() / 10.0;
        let mut obj = Map::new();
        obj.insert("v".into(), json!(2));
        obj.insert("energy".into(), json!(round3(self.energy)));
        obj.insert("bass".into(), json!(round3(self.bass)));
        obj.insert("brightness".into(), json!(round3(self.brightness)));
        obj.insert("tempo".into(), json!(tempo));
        obj.insert("pulse".into(), json!(round3(self.pulse)));
        obj.insert("mood".into(), json!(self.mood.as_str()));
        if let Some(v) = self.vocal {
            obj.insert("vocal".into(), json!(round3(v)));
        }
        if let Some(t) = self.timbre {
            let arr: Vec<f64> = t.iter().map(|&x| round3s(x)).collect();
            obj.insert("timbre".into(), json!(arr));
        }
        Value::Object(obj)
    }

    pub fn from_json(v: &Value) -> Option<Self> {
        let obj = v.as_object()?;
        let energy = obj.get("energy")?.as_f64()? as f32;
        let bass = obj.get("bass")?.as_f64()? as f32;
        let brightness = obj.get("brightness").and_then(Value::as_f64).unwrap_or(0.5) as f32;
        let tempo = obj.get("tempo").and_then(Value::as_f64).unwrap_or(110.0) as f32;
        let pulse = obj.get("pulse").and_then(Value::as_f64).unwrap_or(0.35) as f32;
        let vocal = obj
            .get("vocal")
            .and_then(Value::as_f64)
            .filter(|x| x.is_finite())
            .map(|x| (x as f32).clamp(0.0, 1.0));
        let timbre = obj.get("timbre").and_then(Value::as_array).and_then(|arr| {
            if arr.len() != 12 {
                return None;
            }
            let mut out = [0.0f32; 12];
            for (i, item) in arr.iter().enumerate() {
                let val = item.as_f64().filter(|x| x.is_finite())? as f32;
                out[i] = val;
            }
            Some(out)
        });
        let mood = obj
            .get("mood")
            .and_then(Value::as_str)
            .and_then(Mood::from_str)
            .unwrap_or_else(|| {
                let mut tmp = AudioProfile {
                    energy: energy.clamp(0.0, 1.0),
                    bass: bass.clamp(0.0, 1.0),
                    brightness: brightness.clamp(0.0, 1.0),
                    tempo: tempo.clamp(40.0, 220.0),
                    pulse: pulse.clamp(0.0, 1.0),
                    mood: Mood::Calm,
                    vocal,
                    timbre,
                };
                tmp.mood = tmp.best_mood();
                tmp.mood
            });
        Some(AudioProfile {
            energy: energy.clamp(0.0, 1.0),
            bass: bass.clamp(0.0, 1.0),
            brightness: brightness.clamp(0.0, 1.0),
            tempo: tempo.clamp(40.0, 220.0),
            pulse: pulse.clamp(0.0, 1.0),
            mood,
            vocal,
            timbre,
        })
    }

    pub fn mood_affinity(&self, mood: Mood) -> f32 {
        let tempo_norm = ((self.tempo - 95.0) / 60.0).clamp(0.0, 1.0);
        let raw = match mood {
            Mood::Sad => {
                (1.0 - self.energy) * 0.45
                    + (1.0 - self.bass) * 0.30
                    + (1.0 - self.pulse) * 0.15
                    + (1.0 - self.brightness) * 0.10
            }
            Mood::Calm => {
                (1.0 - self.energy) * 0.50
                    + (1.0 - self.bass) * 0.25
                    + (1.0 - self.pulse) * 0.25
            }
            Mood::Active => {
                self.energy * 0.45 + self.pulse * 0.25 + self.bass * 0.20 + tempo_norm * 0.10
            }
            Mood::Fun => {
                self.energy * 0.35 + self.brightness * 0.30 + self.pulse * 0.25 + tempo_norm * 0.10
            }
        };
        raw.clamp(0.0, 1.0)
    }

    fn best_mood(&self) -> Mood {
        [Mood::Active, Mood::Fun, Mood::Calm, Mood::Sad]
            .into_iter()
            .max_by(|a, b| self.mood_affinity(*a).total_cmp(&self.mood_affinity(*b)))
            .unwrap_or(Mood::Calm)
    }

    pub fn timbre_similarity(&self, other: &AudioProfile) -> Option<f32> {
        let a = self.timbre?;
        let b = other.timbre?;
        let mut dot = 0.0f32;
        let mut na = 0.0f32;
        let mut nb = 0.0f32;
        for i in 0..12 {
            dot += a[i] * b[i];
            na += a[i] * a[i];
            nb += b[i] * b[i];
        }
        let denom = na.sqrt() * nb.sqrt();
        if denom < 1e-6 {
            return None;
        }
        Some((dot / denom).clamp(-1.0, 1.0))
    }

    /// Взвешенное расстояние от 0 (идентично) до ~1.0 (противоположно).
    /// Больший вес у энергии, баса и спектрального тембра.
    pub fn distance(&self, other: &AudioProfile) -> f32 {
        let de = (self.energy - other.energy).abs() * 0.36;
        let db = (self.bass - other.bass).abs() * 0.34;
        let dp = (self.pulse - other.pulse).abs() * 0.16;
        let dbr = (self.brightness - other.brightness).abs() * 0.14;
        let scalar_dist = (de + db + dp + dbr).clamp(0.0, 1.0);
        match self.timbre_similarity(other) {
            Some(sim) => {
                let timbre_dist = ((1.0 - sim) * 0.5).clamp(0.0, 1.0);
                (0.70 * scalar_dist + 0.30 * timbre_dist).clamp(0.0, 1.0)
            }
            None => scalar_dist,
        }
    }

    pub fn average(list: &[AudioProfile]) -> Option<AudioProfile> {
        if list.is_empty() {
            return None;
        }
        let n = list.len() as f32;
        let energy = list.iter().map(|p| p.energy).sum::<f32>() / n;
        let bass = list.iter().map(|p| p.bass).sum::<f32>() / n;
        let brightness = list.iter().map(|p| p.brightness).sum::<f32>() / n;
        let tempo = list.iter().map(|p| p.tempo).sum::<f32>() / n;
        let pulse = list.iter().map(|p| p.pulse).sum::<f32>() / n;
        let vocal_vals: Vec<f32> = list.iter().filter_map(|p| p.vocal).collect();
        let vocal = (!vocal_vals.is_empty())
            .then(|| vocal_vals.iter().sum::<f32>() / vocal_vals.len() as f32);
        let timbre_vecs: Vec<[f32; 12]> = list.iter().filter_map(|p| p.timbre).collect();
        let timbre = if timbre_vecs.is_empty() {
            None
        } else {
            let mut sum = [0.0f32; 12];
            for t in &timbre_vecs {
                for i in 0..12 {
                    sum[i] += t[i];
                }
            }
            let norm = sum.iter().map(|x| x * x).sum::<f32>().sqrt();
            if norm > 1e-6 {
                for x in &mut sum {
                    *x /= norm;
                }
                Some(sum)
            } else {
                None
            }
        };
        let mut out = AudioProfile {
            energy,
            bass,
            brightness,
            tempo,
            pulse,
            mood: Mood::Calm,
            vocal,
            timbre,
        };
        out.mood = out.best_mood();
        Some(out)
    }
}

/// 40 кадров в секунду (шаг 25 мс).
const FRAMES_PER_SEC: usize = 40;
const MIN_FINALIZE_FRAMES: usize = 10 * FRAMES_PER_SEC;
const TARGET_READY_FRAMES: usize = 45 * FRAMES_PER_SEC;
const MAX_FRAMES: usize = 90 * FRAMES_PER_SEC;

#[derive(Clone, Copy)]
struct FrameStat {
    rms: f32,
    bass_rms: f32,
    high_rms: f32,
    vocal_rms: f32,
    zcr_hz: f32,
}

/// Потоковый анализатор аудио. Смешивает каналы в моно и собирает статистику
/// по 25-миллисекундным окнам без выделения больших буферов.
pub struct StreamingAnalyzer {
    channels: u16,
    sample_rate: u32,
    frame_samples: usize,
    ch_accum: f32,
    ch_idx: u16,
    lp1: f32,
    lp2: f32,
    lp_hi: f32,
    v_hp_lp: f32,
    v_lp: f32,
    alpha_lp: f32,
    alpha_hp: f32,
    alpha_v_hp: f32,
    alpha_v_lp: f32,
    prev_x: f32,
    cur_count: usize,
    sum_sq: f32,
    bass_sq: f32,
    high_sq: f32,
    vocal_sq: f32,
    zcr_count: u32,
    frames: Vec<FrameStat>,
    timbre_hann: Vec<f32>,
    timbre_coeffs: [f32; 12],
    timbre_buf: Vec<f32>,
    timbre_sums: [f64; 12],
    timbre_blocks: usize,
}

impl StreamingAnalyzer {
    pub fn new(channels: u16, sample_rate: u32) -> Self {
        let rate = sample_rate.max(8_000);
        let sr_f = rate as f32;
        let step = |hz: f32| 1.0 - (-std::f32::consts::TAU * hz / sr_f).exp();
        let timbre_hann: Vec<f32> = (0..TIMBRE_WIN)
            .map(|i| 0.5 * (1.0 - (std::f32::consts::TAU * i as f32 / (TIMBRE_WIN - 1) as f32).cos()))
            .collect();
        let mut timbre_coeffs = [0.0f32; 12];
        for (i, &hz) in TIMBRE_BANDS.iter().enumerate() {
            let clamped = hz.min(sr_f * 0.47);
            let k = (TIMBRE_WIN as f32 * clamped / sr_f).round();
            timbre_coeffs[i] = 2.0 * (std::f32::consts::TAU * k / TIMBRE_WIN as f32).cos();
        }
        Self {
            channels: channels.max(1),
            sample_rate: rate,
            frame_samples: (rate as usize / FRAMES_PER_SEC).max(1),
            ch_accum: 0.0,
            ch_idx: 0,
            lp1: 0.0,
            lp2: 0.0,
            lp_hi: 0.0,
            v_hp_lp: 0.0,
            v_lp: 0.0,
            alpha_lp: step(180.0),
            alpha_hp: step(2000.0),
            alpha_v_hp: step(300.0),
            alpha_v_lp: step(3400.0),
            prev_x: 0.0,
            cur_count: 0,
            sum_sq: 0.0,
            bass_sq: 0.0,
            high_sq: 0.0,
            vocal_sq: 0.0,
            zcr_count: 0,
            frames: Vec::with_capacity(MAX_FRAMES.min(1800)),
            timbre_hann,
            timbre_coeffs,
            timbre_buf: Vec::with_capacity(TIMBRE_WIN),
            timbre_sums: [0.0; 12],
            timbre_blocks: 0,
        }
    }

    pub fn push_sample(&mut self, sample: f32) {
        if self.frames.len() >= MAX_FRAMES {
            return;
        }
        self.ch_accum += sample;
        self.ch_idx += 1;
        if self.ch_idx < self.channels {
            return;
        }
        let x = (self.ch_accum / self.channels as f32).clamp(-2.0, 2.0);
        self.ch_accum = 0.0;
        self.ch_idx = 0;

        self.lp1 += self.alpha_lp * (x - self.lp1);
        self.lp2 += self.alpha_lp * (self.lp1 - self.lp2);
        let bass = self.lp2;

        self.lp_hi += self.alpha_hp * (x - self.lp_hi);
        let high = x - self.lp_hi;

        self.v_hp_lp += self.alpha_v_hp * (x - self.v_hp_lp);
        let v_after_hp = x - self.v_hp_lp;
        self.v_lp += self.alpha_v_lp * (v_after_hp - self.v_lp);
        let vocal = self.v_lp;

        if (self.prev_x < 0.0) != (x < 0.0) {
            self.zcr_count += 1;
        }
        self.prev_x = x;

        self.sum_sq += x * x;
        self.bass_sq += bass * bass;
        self.high_sq += high * high;
        self.vocal_sq += vocal * vocal;
        self.cur_count += 1;

        self.timbre_buf.push(x);
        if self.timbre_buf.len() >= TIMBRE_WIN {
            let rms = (self.timbre_buf.iter().map(|&s| s * s).sum::<f32>() / TIMBRE_WIN as f32).sqrt();
            if rms > 0.003 {
                for (band_idx, &coeff) in self.timbre_coeffs.iter().enumerate() {
                    let mut s1 = 0.0f32;
                    let mut s2 = 0.0f32;
                    for (&s, &w) in self.timbre_buf.iter().zip(self.timbre_hann.iter()) {
                        let s0 = (s * w) + coeff * s1 - s2;
                        s2 = s1;
                        s1 = s0;
                    }
                    let power = (s1 * s1 + s2 * s2 - coeff * s1 * s2).max(0.0) / (TIMBRE_WIN as f32);
                    self.timbre_sums[band_idx] += (power as f64 + 1e-8).log10();
                }
                self.timbre_blocks += 1;
            }
            self.timbre_buf.clear();
        }

        if self.cur_count >= self.frame_samples {
            let n = self.cur_count as f32;
            let frame_secs = n / self.sample_rate as f32;
            self.frames.push(FrameStat {
                rms: (self.sum_sq / n).sqrt(),
                bass_rms: (self.bass_sq / n).sqrt(),
                high_rms: (self.high_sq / n).sqrt(),
                vocal_rms: (self.vocal_sq / n).sqrt(),
                zcr_hz: (self.zcr_count as f32 / frame_secs) * 0.5,
            });
            self.cur_count = 0;
            self.sum_sq = 0.0;
            self.bass_sq = 0.0;
            self.high_sq = 0.0;
            self.vocal_sq = 0.0;
            self.zcr_count = 0;
        }
    }

    pub fn ready(&self) -> bool {
        self.frames.len() >= TARGET_READY_FRAMES
    }

    pub fn has_minimum(&self) -> bool {
        self.frames.len() >= MIN_FINALIZE_FRAMES
    }

    fn finalize_timbre(&self) -> Option<[f32; 12]> {
        if self.timbre_blocks < 8 {
            return None;
        }
        let mut vec12 = [0.0f64; 12];
        for i in 0..12 {
            vec12[i] = self.timbre_sums[i] / self.timbre_blocks as f64;
        }
        let mean = vec12.iter().sum::<f64>() / 12.0;
        for v in &mut vec12 {
            *v -= mean;
        }
        let norm = vec12.iter().map(|v| v * v).sum::<f64>().sqrt();
        if norm < 1e-6 {
            return None;
        }
        let mut out = [0.0f32; 12];
        for i in 0..12 {
            out[i] = (vec12[i] / norm) as f32;
        }
        Some(out)
    }

    pub fn finalize(&self) -> Option<AudioProfile> {
        let mut active: Vec<&FrameStat> = self.frames.iter().filter(|f| f.rms > 0.003).collect();
        if active.len() < 8 * FRAMES_PER_SEC {
            return None;
        }

        let mut rms_vals: Vec<f32> = active.iter().map(|f| f.rms).collect();
        let mut bass_rms_vals: Vec<f32> = active.iter().map(|f| f.bass_rms).collect();
        let mut bass_ratios: Vec<f32> = active.iter().map(|f| f.bass_rms / f.rms.max(1e-6)).collect();
        let mut high_ratios: Vec<f32> = active.iter().map(|f| f.high_rms / f.rms.max(1e-6)).collect();
        let mut vocal_ratios: Vec<f32> = active.iter().map(|f| f.vocal_rms / f.rms.max(1e-6)).collect();
        let mut zcr_vals: Vec<f32> = active.iter().map(|f| f.zcr_hz).collect();

        let rms_p75 = percentile(&mut rms_vals, 0.75);
        let bass_p85 = percentile(&mut bass_rms_vals, 0.85);
        let bass_ratio_p75 = percentile(&mut bass_ratios, 0.75);
        let high_ratio_p50 = percentile(&mut high_ratios, 0.50);
        let vocal_ratio_p50 = percentile(&mut vocal_ratios, 0.50);
        let zcr_p50 = percentile(&mut zcr_vals, 0.50);

        let rms_db = 20.0 * rms_p75.max(1e-6).log10();
        let loudness_score = ((rms_db + 26.0) / 21.0).clamp(0.0, 1.0).powf(1.15);

        let bass_db = 20.0 * bass_p85.max(1e-6).log10();
        let bass_level = ((bass_db + 26.0) / 18.0).clamp(0.0, 1.0);
        let bass_ratio = ((bass_ratio_p75 - 0.16) / 0.54).clamp(0.0, 1.0);
        let bass = (0.55 * bass_ratio + 0.45 * bass_level).clamp(0.0, 1.0);

        let high_score = ((high_ratio_p50 - 0.08) / 0.42).clamp(0.0, 1.0);
        let zcr_score = ((zcr_p50 - 180.0) / 1800.0).clamp(0.0, 1.0);
        let brightness = (0.65 * high_score + 0.35 * zcr_score).clamp(0.0, 1.0);

        let (tempo, pulse, mean_onset) = estimate_tempo(&self.frames);
        let onset_norm = (mean_onset / rms_p75.max(1e-4)).clamp(0.0, 1.0);
        let onset_score = ((onset_norm - 0.04) / 0.24).clamp(0.0, 1.0);
        let energy = (0.40 * loudness_score + 0.25 * onset_score + 0.20 * pulse + 0.15 * bass).clamp(0.0, 1.0);

        let mut mod_vals: Vec<f32> = active
            .windows(5)
            .map(|w| {
                let a = w[0].vocal_rms;
                let b = w[4].vocal_rms;
                (b - a).abs() / (a + b + 1e-4)
            })
            .collect();
        let mod_p75 = percentile(&mut mod_vals, 0.75);
        let mod_score = ((mod_p75 - 0.05) / 0.28).clamp(0.0, 1.0);
        let vocal_ratio_score = ((vocal_ratio_p50 - 0.15) / 0.45).clamp(0.0, 1.0);
        let vocal = (vocal_ratio_score * (0.20 + 0.80 * mod_score)).clamp(0.0, 1.0);
        let timbre = self.finalize_timbre();

        active.clear();
        let mut profile = AudioProfile {
            energy,
            bass,
            brightness,
            tempo,
            pulse,
            mood: Mood::Calm,
            vocal: Some(vocal),
            timbre,
        };
        profile.mood = profile.best_mood();
        Some(profile)
    }
}

fn percentile(vals: &mut [f32], q: f32) -> f32 {
    if vals.is_empty() {
        return 0.0;
    }
    vals.sort_by(f32::total_cmp);
    let idx = ((vals.len() - 1) as f32 * q.clamp(0.0, 1.0)).round() as usize;
    vals[idx.min(vals.len() - 1)]
}

fn estimate_tempo(frames: &[FrameStat]) -> (f32, f32, f32) {
    if frames.len() < 4 * FRAMES_PER_SEC {
        return (100.0, 0.0, 0.0);
    }
    let mut onsets: Vec<f32> = frames
        .windows(2)
        .map(|w| {
            (w[1].rms - w[0].rms).max(0.0) + 0.8 * (w[1].bass_rms - w[0].bass_rms).max(0.0)
        })
        .collect();
    let mean = onsets.iter().sum::<f32>() / onsets.len() as f32;
    for v in &mut onsets {
        *v = (*v - mean).max(0.0);
    }
    let denom: f32 = onsets.iter().map(|v| v * v).sum();
    if denom < 1e-6 {
        return (90.0, 0.0, mean);
    }

    // Лаги от 12 кадров (~200 BPM) до 40 кадров (~60 BPM) при 40 Гц.
    let mut best_lag = 20usize;
    let mut best_weighted = 0.0f32;
    let mut best_corr = 0.0f32;
    let max_lag = 40.min(onsets.len() / 2);
    for lag in 12..=max_lag {
        let mut num = 0.0f32;
        for i in 0..(onsets.len() - lag) {
            num += onsets[i] * onsets[i + lag];
        }
        let corr = (num / denom).clamp(0.0, 1.0);
        let bpm = FRAMES_PER_SEC as f32 * 60.0 / lag as f32;
        let prior = (-((bpm / 118.0).ln() / 0.38).powi(2) * 0.5).exp();
        let weighted = corr * prior;
        if weighted > best_weighted {
            best_weighted = weighted;
            best_corr = corr;
            best_lag = lag;
        }
    }

    let tempo = (FRAMES_PER_SEC as f32 * 60.0 / best_lag as f32).clamp(60.0, 200.0);
    let pulse = (best_corr * 1.45).clamp(0.0, 1.0);
    (tempo, pulse, mean)
}

#[derive(Default)]
struct Store {
    profiles: HashMap<String, AudioProfile>,
    failed: HashSet<String>,
}

static STORE: Mutex<Option<Store>> = Mutex::new(None);
static BUSY: AtomicBool = AtomicBool::new(false);

fn cache_path() -> std::path::PathBuf {
    crate::api::data_dir().join("audio-profiles.json")
}

fn load_store() -> Store {
    let mut store = Store::default();
    let bytes = std::fs::read(cache_path()).unwrap_or_default();
    let val = serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null);
    for (id, entry) in val.as_object().into_iter().flatten() {
        if let Some(profile) = AudioProfile::from_json(entry) {
            store.profiles.insert(id.clone(), profile);
        }
    }
    store
}

fn save_store(store: &Store) {
    let mut obj = Map::new();
    for (id, profile) in &store.profiles {
        obj.insert(id.clone(), profile.to_json());
    }
    let dir = crate::api::data_dir();
    if std::fs::create_dir_all(&dir).is_ok() {
        let _ = std::fs::write(cache_path(), Value::Object(obj).to_string());
    }
}

pub fn get(track_id: &str) -> Option<AudioProfile> {
    let cached = {
        let mut guard = STORE.lock().unwrap();
        let store = guard.get_or_insert_with(load_store);
        store.profiles.get(track_id).copied()
    };
    cached.or_else(|| crate::uncensor::catalog_audio_profile(track_id))
}

pub fn put(track_id: &str, profile: AudioProfile) {
    let mut guard = STORE.lock().unwrap();
    let store = guard.get_or_insert_with(load_store);
    store.failed.remove(track_id);
    store.profiles.insert(track_id.to_string(), profile);
    save_store(store);
}

/// Тихо анализирует в фоне до 6 непрофилированных треков (загруженные пользователем и
/// каталожные треки без встроенного `audioProfile`). Не тратит трафик на уже проанализированные.
pub fn ensure_analyzed(ids: Vec<String>, token: String) {
    if ids.is_empty() || BUSY.load(Ordering::Acquire) {
        return;
    }
    let need: Vec<String> = {
        let mut guard = STORE.lock().unwrap();
        let store = guard.get_or_insert_with(load_store);
        ids.into_iter()
            .filter(|id| {
                !store.profiles.contains_key(id)
                    && !store.failed.contains(id)
                    && crate::uncensor::catalog_audio_profile(id).is_none()
            })
            .take(6)
            .collect()
    };
    if need.is_empty() || BUSY.swap(true, Ordering::AcqRel) {
        return;
    }
    std::thread::spawn(move || {
        for id in need {
            match crate::api::file_info(&id, "lq", &token)
                .and_then(|info| crate::player::analyze_file_info(&info))
            {
                Ok(profile) => put(&id, profile),
                Err(_) => {
                    let mut guard = STORE.lock().unwrap();
                    if let Some(store) = guard.as_mut() {
                        store.failed.insert(id);
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(400));
        }
        BUSY.store(false, Ordering::Release);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn analyze_mono(samples: &[f32], rate: u32) -> AudioProfile {
        let mut a = StreamingAnalyzer::new(1, rate);
        for &s in samples {
            a.push_sample(s);
        }
        a.finalize().expect("expected valid profile")
    }

    #[test]
    fn hard_bass_vs_soft_sad_profile() {
        let sr = 11_025u32;
        let len = 25 * sr as usize;

        // Агрессивный бас + удары каждые 0.45с (~133 BPM).
        let period = (0.45 * sr as f32) as usize;
        let bass_wave: Vec<f32> = (0..len)
            .map(|i| {
                let t = i as f32 / sr as f32;
                let phase = (i % period) as f32 / sr as f32;
                let env = (-phase * 14.0).exp();
                let kick = (std::f32::consts::TAU * 62.0 * t).sin() * 0.85 * env;
                let sub = (std::f32::consts::TAU * 52.0 * t).sin() * 0.45;
                (kick + sub).clamp(-1.0, 1.0)
            })
            .collect();
        let heavy = analyze_mono(&bass_wave, sr);

        // Тихая плавная мелодия без низких частот и резких ударов.
        let sad_wave: Vec<f32> = (0..len)
            .map(|i| {
                let t = i as f32 / sr as f32;
                let slow = 0.75 + 0.25 * (std::f32::consts::TAU * 0.25 * t).sin();
                let sig = (std::f32::consts::TAU * 440.0 * t).sin() * 0.08
                    + (std::f32::consts::TAU * 659.25 * t).sin() * 0.04;
                sig * slow
            })
            .collect();
        let calm = analyze_mono(&sad_wave, sr);

        assert!(heavy.bass > 0.65, "heavy bass was {}", heavy.bass);
        assert!(heavy.energy > 0.45, "heavy energy was {}", heavy.energy);
        assert!(heavy.tempo > 115.0 && heavy.tempo < 150.0, "heavy tempo was {}", heavy.tempo);
        assert!(heavy.timbre.is_some());
        assert!(heavy.mood_affinity(Mood::Sad) < 0.45);
        assert!(calm.bass < 0.25, "calm bass was {}", calm.bass);
        assert!(calm.energy < 0.35, "calm energy was {}", calm.energy);
        assert!(calm.mood_affinity(Mood::Sad) > 0.60);
        assert!(calm.mood_affinity(Mood::Calm) > 0.60);
        assert!(heavy.distance(&calm) > 0.35);
    }

    #[test]
    fn json_roundtrip_and_centroid() {
        let p1 = AudioProfile {
            energy: 0.82,
            bass: 0.76,
            brightness: 0.54,
            tempo: 132.0,
            pulse: 0.71,
            mood: Mood::Active,
            vocal: Some(0.62),
            timbre: Some([0.28; 12]),
        };
        let p2 = AudioProfile {
            energy: 0.22,
            bass: 0.16,
            brightness: 0.24,
            tempo: 84.0,
            pulse: 0.11,
            mood: Mood::Sad,
            vocal: Some(0.42),
            timbre: Some([0.28; 12]),
        };
        let v = p1.to_json();
        assert_eq!(v["v"], json!(2));
        let back = AudioProfile::from_json(&v).unwrap();
        assert!((back.bass - p1.bass).abs() < 0.002);
        assert_eq!(back.mood, Mood::Active);
        assert_eq!(back.vocal, Some(0.62));
        assert!(back.timbre.is_some());

        let avg = AudioProfile::average(&[p1, p2]).unwrap();
        assert!((avg.energy - 0.52).abs() < 0.01);
        assert!((avg.bass - 0.46).abs() < 0.01);
        assert!((avg.vocal.unwrap() - 0.52).abs() < 0.01);
    }
}
