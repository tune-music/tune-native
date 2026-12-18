//! Воспроизведение. Файл качается во временный файл, а декодер читает его по мере загрузки:
//! звук начинается сразу, а в памяти трек не лежит.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use aes::cipher::{KeyIvInit, StreamCipher};
use rodio::mixer::MixerSource;
use rodio::source::SeekError;
use rodio::{ChannelCount, Decoder, DeviceSinkBuilder, MixerDeviceSink, SampleRate, Source};

use crate::api::FileInfo;
use crate::crossfade::{FadeOut, Faded};
use crate::equalizer::{EqSettings, Equalized, Shared};
use crate::stretch::{Clock, Speed, Stretched};

type Ctr128 = ctr::Ctr128BE<aes::Aes128>;
type Ctr256 = ctr::Ctr128BE<aes::Aes256>;

const WAIT: Duration = Duration::from_millis(20);
/// Столько ждём байтов от сервера, прежде чем считать связь оборванной.
const READ_TIMEOUT: Duration = Duration::from_secs(15);
/// Пауза между попытками продолжить загрузку или открыть устройство вывода; растёт до потолка.
const RETRY: Duration = Duration::from_secs(1);
const RETRY_MAX: Duration = Duration::from_secs(8);

enum Cipher {
    None,
    Aes128(Box<Ctr128>),
    Aes256(Box<Ctr256>),
}

impl Cipher {
    /// Файл с transport=encraw зашифрован AES-CTR с нулевым счётчиком.
    fn new(key: Option<&str>) -> Result<Self, String> {
        let Some(hex) = key else { return Ok(Cipher::None) };
        let bytes = (0..hex.len())
            .step_by(2)
            .map(|i| hex.get(i..i + 2).and_then(|h| u8::from_str_radix(h, 16).ok()))
            .collect::<Option<Vec<u8>>>()
            .ok_or("Неверный ключ файла")?;
        let iv = [0u8; 16];
        match bytes.len() {
            16 => Ok(Cipher::Aes128(Box::new(Ctr128::new_from_slices(&bytes, &iv).map_err(|e| e.to_string())?))),
            32 => Ok(Cipher::Aes256(Box::new(Ctr256::new_from_slices(&bytes, &iv).map_err(|e| e.to_string())?))),
            _ => Err("Неверный ключ файла".into()),
        }
    }

    fn apply(&mut self, buf: &mut [u8]) {
        match self {
            Cipher::None => {}
            Cipher::Aes128(c) => c.apply_keystream(buf),
            Cipher::Aes256(c) => c.apply_keystream(buf),
        }
    }
}

#[derive(Default)]
struct Progress {
    written: AtomicU64,
    /// Загрузка закончилась: успешно, с ошибкой или её отменили.
    finished: AtomicBool,
    cancelled: AtomicBool,
}

/// Читает временный файл, ожидая байты, которые ещё не докачались.
struct Reader {
    file: File,
    pos: u64,
    len: u64,
    progress: Arc<Progress>,
}

impl Read for Reader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            let written = self.progress.written.load(Ordering::Acquire);
            if self.progress.cancelled.load(Ordering::Acquire) {
                return Ok(0);
            }
            if written > self.pos {
                let max = buf.len().min((written - self.pos) as usize);
                let n = self.file.read(&mut buf[..max])?;
                self.pos += n as u64;
                return Ok(n);
            }
            if self.pos >= self.len || self.progress.finished.load(Ordering::Acquire) {
                return Ok(0);
            }
            std::thread::sleep(WAIT);
        }
    }
}

impl Seek for Reader {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let pos = match from {
            SeekFrom::Start(p) => p as i64,
            SeekFrom::Current(d) => self.pos as i64 + d,
            SeekFrom::End(d) => self.len as i64 + d,
        };
        let pos = u64::try_from(pos).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        self.pos = self.file.seek(SeekFrom::Start(pos))?;
        Ok(self.pos)
    }
}

pub fn hint(codec: &str) -> &'static str {
    match codec {
        "mp3" => "mp3",
        "flac" => "flac",
        "aac" | "he-aac" => "aac",
        _ => "m4a",
    }
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder().timeout_connect(Some(Duration::from_secs(20))).timeout_per_read(Some(READ_TIMEOUT)).build().into()
}

/// Тело файла с байта `from` и полная длина файла. Продолжение просится заголовком `Range`.
fn request(agent: &ureq::Agent, url: &str, from: u64) -> Result<(Box<dyn Read + Send>, u64), String> {
    // Свой файл из окна подмены: читается с диска так же, как из сети.
    if let Some(path) = url.strip_prefix(crate::uncensor::LOCAL) {
        let mut file = File::open(path).map_err(|e| format!("Не удалось открыть свой файл трека: {e}"))?;
        let len = file.metadata().map_err(|e| e.to_string())?.len();
        file.seek(SeekFrom::Start(from)).map_err(|e| e.to_string())?;
        return Ok((Box::new(file), len));
    }
    let mut req = agent.get(url);
    if from > 0 {
        req = req.header("Range", format!("bytes={from}-"));
    }
    let resp = req.call().map_err(|e| format!("Не удалось получить файл трека: {e}"))?;
    let header = |name: &str| resp.headers().get(name).and_then(|v| v.to_str().ok()).map(str::to_string);
    let len = if from > 0 {
        // Ответ 206 с `Content-Range: bytes 100-999/1000`; без него сервер прислал бы файл с начала.
        if resp.status() != 206 {
            return Err("Сервер не продолжил загрузку с места обрыва".into());
        }
        header("content-range").and_then(|v| v.rsplit('/').next()?.parse().ok())
    } else {
        header("content-length").and_then(|v| v.parse().ok())
    }
    .ok_or("Сервер не сообщил размер файла")?;
    Ok((Box::new(resp.into_body().into_with_config().limit(1024 * 1024 * 1024).reader()), len))
}

/// Перекачивает тело в файл, расшифровывая на ходу. Связь может оборваться посреди файла:
/// тогда загрузка продолжается с того же байта, пока не дойдёт до конца или её не отменят.
/// `written` растёт по мере записи. Вернёт ошибку, только если продолжить нельзя совсем.
fn pump(agent: &ureq::Agent, url: &str, mut body: Box<dyn Read>, len: u64, cipher: &mut Cipher, out: &mut File, written: &AtomicU64, cancelled: &AtomicBool) -> Result<(), String> {
    let mut buf = vec![0u8; 64 * 1024];
    let mut retry = RETRY;
    loop {
        if cancelled.load(Ordering::Acquire) {
            return Ok(());
        }
        let done = written.load(Ordering::Acquire);
        match body.read(&mut buf) {
            Ok(0) if done >= len => return Ok(()),
            Ok(n) if n > 0 => {
                // Поток CTR непрерывный, поэтому кусок любой длины расшифровывается на месте.
                cipher.apply(&mut buf[..n]);
                out.write_all(&buf[..n]).map_err(|e| e.to_string())?;
                written.fetch_add(n as u64, Ordering::Release);
                retry = RETRY;
                continue;
            }
            // Тело кончилось раньше файла или чтение упало: связь оборвалась.
            _ => {}
        }
        // Ждём сеть и просим остаток файла, пока не выйдет или трек не сменят.
        loop {
            if cancelled.load(Ordering::Acquire) {
                return Ok(());
            }
            std::thread::sleep(retry);
            retry = (retry * 2).min(RETRY_MAX);
            match request(agent, url, done) {
                Ok((rest, _)) => {
                    body = Box::new(rest);
                    break;
                }
                Err(e) if e.starts_with("Сервер не продолжил") => return Err(e),
                Err(_) => {}
            }
        }
    }
}

/// Качает файл в фоне и возвращает его длину, когда известен ответ сервера.
fn download(info: &FileInfo, path: &Path, progress: Arc<Progress>) -> Result<u64, String> {
    let mut cipher = Cipher::new(info.key.as_deref())?;
    let agent = agent();
    let (body, len) = request(&agent, &info.url, 0)?;
    let mut out = File::create(path).map_err(|e| e.to_string())?;
    let url = info.url.clone();
    std::thread::spawn(move || {
        let _ = pump(&agent, &url, Box::new(body) as Box<dyn Read>, len, &mut cipher, &mut out, &progress.written, &progress.cancelled);
        progress.finished.store(true, Ordering::Release);
    });
    Ok(len)
}

/// Качает файл целиком и расшифровывает: так сохраняются скачанные треки. Блокирует поток.
pub fn save_file(info: &FileInfo, path: &Path) -> Result<u64, String> {
    let mut cipher = Cipher::new(info.key.as_deref())?;
    let agent = agent();
    let (body, len) = request(&agent, &info.url, 0)?;
    let mut out = File::create(path).map_err(|e| e.to_string())?;
    let written = AtomicU64::new(0);
    pump(&agent, &info.url, Box::new(body) as Box<dyn Read>, len, &mut cipher, &mut out, &written, &AtomicBool::new(false))?;
    Ok(written.into_inner())
}

/// Следующий трек, который уже начал качаться.
struct Prepared {
    key: String,
    codec: String,
    sound: crate::api::Sound,
    path: PathBuf,
    progress: Arc<Progress>,
    len: u64,
}

impl Prepared {
    fn discard(self) {
        self.progress.cancelled.store(true, Ordering::Release);
        let _ = std::fs::remove_file(self.path);
    }
}

/// Устройство вывода и плеер. Клонируется в фоновые задачи.
#[derive(Clone)]
pub struct Player {
    /// Два вывода: на переходе старый трек доигрывает на одном, новый начинается на другом.
    outputs: Arc<[rodio::Player; 2]>,
    active: Arc<AtomicUsize>,
    /// Затухание играющего трека и нарастание следующего.
    fade_out: Arc<Mutex<Option<FadeOut>>>,
    pending_fade_out: Arc<Mutex<Option<(u64, FadeOut, Option<Clock>, (f32, f32))>>>,
    fade_in: Arc<Mutex<Option<(f32, f32)>>>,
    /// Загрузка и файл трека, который затихает после перехода.
    fading: Arc<Mutex<Option<(Option<Arc<Progress>>, Option<PathBuf>)>>>,
    current: Arc<Mutex<Option<Arc<Progress>>>>,
    /// Файл играющего трека, если он был подготовлен заранее.
    current_file: Arc<Mutex<Option<PathBuf>>>,
    prepared: Arc<Mutex<Option<Prepared>>>,
    generation: Arc<AtomicU64>,
    /// Следующий трек откроется на паузе: его ещё надо перемотать или он и был на паузе.
    hold: Arc<AtomicBool>,
    /// Эквалайзер, через который идёт каждый трек.
    eq: Shared,
    /// Скорость и место играющего трека: при ускорении счётчик вывода отстаёт от трека.
    speed: Speed,
    reverb: crate::reverb::Amount,
    eight_d: crate::spatial::Shared,
    clock: Arc<Mutex<Option<Clock>>>,
    _device: Arc<Mutex<Option<SendDevice>>>,
    /// Сигнал, что устройство пропало и его надо открыть заново.
    device_lost: Sender<()>,
    levels: Arc<[AtomicU32; 3]>,
    spectrum: Arc<[AtomicU32; SPECTRUM_BANDS]>,
    vis_spectrum: Arc<[AtomicU32; VIS_BANDS]>,
    want_levels: Arc<AtomicBool>,
    want_spectrum: Arc<AtomicBool>,
    volume: Arc<AtomicU32>,
}

/// Число частотных полос для 16-полосного анализатора спектра (клавиатурный эквалайзер).
pub const SPECTRUM_BANDS: usize = 16;
/// Число полос для визуализаторов панели трека.
pub const VIS_BANDS: usize = 48;
const FFT_SIZE: usize = 1024;
const FFT_HOP: usize = 512;

/// Устройство только держим живым и из других потоков не трогаем.
struct SendDevice(#[allow(dead_code)] MixerDeviceSink);
unsafe impl Send for SendDevice {}
unsafe impl Sync for SendDevice {}

/// Громкость басов (до 250 Гц), середины (500 Гц — 2 кГц) и верхов (2—4 кГц) того, что
/// звучит, — те же полосы, что берёт оригинал для анимации. Фильтры простые, однополюсные:
/// анимации хватает.
struct Bands {
    /// Доля шага фильтра для частот среза 250, 500, 2000 и 4000 Гц.
    steps: [f32; 4],
    /// Доля шага сглаживания энергии.
    smooth: f32,
    filters: [f32; 4],
    energy: [f32; 3],
    /// Сумма каналов текущего кадра и сколько каналов уже пришло.
    frame: f32,
    channel: u16,
    channels: u16,
    frames: u32,
    out: Arc<[AtomicU32; 3]>,
}

/// Уровни обновляются примерно 90 раз в секунду, энергия сглаживается за 30 мс.
const BANDS_EVERY: u32 = 512;
const BANDS_SMOOTH: f32 = 0.03;

impl Bands {
    fn new(channels: ChannelCount, rate: SampleRate, out: Arc<[AtomicU32; 3]>) -> Self {
        let rate = rate.get() as f32;
        let step = |cut: f32| 1.0 - (-std::f32::consts::TAU * cut / rate).exp();
        let smooth = 1.0 - (-1.0 / (BANDS_SMOOTH * rate)).exp();
        Self { steps: [step(250.0), step(500.0), step(2000.0), step(4000.0)], smooth, filters: [0.0; 4], energy: [0.0; 3], frame: 0.0, channel: 0, channels: channels.get(), frames: 0, out }
    }

    fn push(&mut self, sample: f32) {
        self.frame += sample;
        self.channel += 1;
        if self.channel < self.channels {
            return;
        }
        let x = self.frame / self.channels as f32;
        (self.frame, self.channel) = (0.0, 0);
        for (filter, step) in self.filters.iter_mut().zip(self.steps) {
            *filter += step * (x - *filter);
        }
        let [low, from, to, top] = self.filters;
        let smooth = self.smooth;
        for (energy, band) in self.energy.iter_mut().zip([low, to - from, top - to]) {
            *energy += smooth * (band * band - *energy);
        }
        self.frames += 1;
        if self.frames >= BANDS_EVERY {
            self.frames = 0;
            for (out, energy) in self.out.iter().zip(self.energy) {
                out.store(energy.sqrt().to_bits(), Ordering::Relaxed);
            }
        }
    }
}

/// 16-полосный анализатор спектра на БПФ (512 отсчётов с окном Ханна) без аллокаций в аудиопотоке.
struct Spectrum {
    channels: u16,
    channel: u16,
    frame: f32,
    samples: [f32; FFT_SIZE],
    pos: usize,
    window: [f32; FFT_SIZE],
    re: [f32; FFT_SIZE],
    im: [f32; FFT_SIZE],
    band_ranges: [(usize, usize); SPECTRUM_BANDS],
    smoothed: [f32; SPECTRUM_BANDS],
    out: Arc<[AtomicU32; SPECTRUM_BANDS]>,
    vis_bins: [(f32, f32); VIS_BANDS],
    vis_smoothed: [f32; VIS_BANDS],
    vis_out: Arc<[AtomicU32; VIS_BANDS]>,
}

impl Spectrum {
    fn new(channels: ChannelCount, rate: SampleRate, out: Arc<[AtomicU32; SPECTRUM_BANDS]>, vis_out: Arc<[AtomicU32; VIS_BANDS]>) -> Self {
        let rate_f = rate.get().max(8000) as f32;
        let window = std::array::from_fn(|i| {
            let phase = std::f32::consts::TAU * i as f32 / (FFT_SIZE - 1) as f32;
            0.5 * (1.0 - phase.cos())
        });
        let f_min = 45.0_f32;
        let f_max = (rate_f * 0.45).min(14000.0).max(f_min * 2.0);
        let ratio = (f_max / f_min).powf(1.0 / SPECTRUM_BANDS as f32);
        let bin_hz = rate_f / FFT_SIZE as f32;
        let max_bin = FFT_SIZE / 2 - 1;
        let mut prev_end = 1usize;
        let mut band_ranges = [(1usize, 1usize); SPECTRUM_BANDS];
        for (band, slot) in band_ranges.iter_mut().enumerate() {
            let low_hz = f_min * ratio.powi(band as i32);
            let high_hz = f_min * ratio.powi(band as i32 + 1);
            let mut start = (low_hz / bin_hz).floor() as usize;
            let mut end = (high_hz / bin_hz).ceil() as usize;
            start = start.max(prev_end).min(max_bin);
            end = end.max(start).min(max_bin);
            *slot = (start, end);
            prev_end = (end + 1).min(max_bin);
        }
        let vis_ratio = (f_max / f_min).powf(1.0 / VIS_BANDS as f32);
        let vis_bins = std::array::from_fn(|band| {
            let lo = (f_min * vis_ratio.powi(band as i32) / bin_hz).clamp(1.0, max_bin as f32);
            let hi = (f_min * vis_ratio.powi(band as i32 + 1) / bin_hz).clamp(lo, max_bin as f32);
            (lo, hi)
        });
        Self {
            channels: channels.get().max(1),
            channel: 0,
            frame: 0.0,
            samples: [0.0; FFT_SIZE],
            pos: 0,
            window,
            re: [0.0; FFT_SIZE],
            im: [0.0; FFT_SIZE],
            band_ranges,
            smoothed: [0.0; SPECTRUM_BANDS],
            out,
            vis_bins,
            vis_smoothed: [0.0; VIS_BANDS],
            vis_out,
        }
    }

    fn push(&mut self, sample: f32) {
        self.frame += sample;
        self.channel += 1;
        if self.channel < self.channels {
            return;
        }
        let mono = self.frame / self.channels as f32;
        self.frame = 0.0;
        self.channel = 0;

        self.samples[self.pos] = mono;
        self.pos += 1;
        if self.pos < FFT_SIZE {
            return;
        }
        self.compute();
        self.samples.copy_within(FFT_HOP..FFT_SIZE, 0);
        self.pos = FFT_SIZE - FFT_HOP;
    }

    fn compute(&mut self) {
        for i in 0..FFT_SIZE {
            self.re[i] = self.samples[i] * self.window[i];
            self.im[i] = 0.0;
        }
        fft_in_place(&mut self.re, &mut self.im);

        let norm = FFT_SIZE as f32 * 0.25;
        const SMOOTH: f32 = 0.45;
        for (band, &(start, end)) in self.band_ranges.iter().enumerate() {
            let mut sum_sq = 0.0f32;
            for bin in start..=end {
                let r = self.re[bin];
                let im = self.im[bin];
                let mag = (r * r + im * im).sqrt() / norm;
                sum_sq += mag * mag;
            }
            // Суммарная энергия полосы по Парсевалю (без деления на число бинов, чтобы не давить верха).
            let tilt = 1.0 + (band as f32 / (SPECTRUM_BANDS - 1) as f32) * 0.8;
            let energy = sum_sq.sqrt() * tilt;
            self.smoothed[band] += SMOOTH * (energy - self.smoothed[band]);
            self.out[band].store(self.smoothed[band].to_bits(), Ordering::Relaxed);
        }

        let max_bin = FFT_SIZE / 2 - 1;
        for (band, &(lo, hi)) in self.vis_bins.iter().enumerate() {
            let raw = if hi - lo < 1.0 {
                let center = 0.5 * (lo + hi);
                let idx = (center.floor() as usize).clamp(1, max_bin - 1);
                let frac = (center - idx as f32).clamp(0.0, 1.0);
                let m0 = (self.re[idx] * self.re[idx] + self.im[idx] * self.im[idx]).sqrt() / norm;
                let m1 = (self.re[idx + 1] * self.re[idx + 1] + self.im[idx + 1] * self.im[idx + 1]).sqrt() / norm;
                m0 + (m1 - m0) * frac
            } else {
                let start = (lo.floor() as usize).clamp(1, max_bin);
                let end = (hi.ceil() as usize).clamp(start, max_bin);
                let count = (end - start + 1) as f32;
                let mut sum_sq = 0.0f32;
                for bin in start..=end {
                    let r = self.re[bin];
                    let im = self.im[bin];
                    let mag = (r * r + im * im).sqrt() / norm;
                    sum_sq += mag * mag;
                }
                (sum_sq / count).sqrt()
            };
            let tilt = 1.0 + (band as f32 / (VIS_BANDS - 1) as f32) * 2.2;
            let energy = raw * tilt;
            self.vis_smoothed[band] += 0.55 * (energy - self.vis_smoothed[band]);
            self.vis_out[band].store(self.vis_smoothed[band].to_bits(), Ordering::Relaxed);
        }
    }
}

/// Итеративное БПФ Кули — Тьюки по основанию 2 на месте.
fn fft_in_place(re: &mut [f32; FFT_SIZE], im: &mut [f32; FFT_SIZE]) {
    let mut j = 0usize;
    for i in 1..FFT_SIZE {
        let mut bit = FFT_SIZE >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2usize;
    while len <= FFT_SIZE {
        let half = len >> 1;
        let angle = -std::f32::consts::TAU / len as f32;
        let (w_step_im, w_step_re) = angle.sin_cos();
        let mut start = 0usize;
        while start < FFT_SIZE {
            let (mut w_re, mut w_im) = (1.0f32, 0.0f32);
            for k in 0..half {
                let even = start + k;
                let odd = even + half;
                let t_re = w_re * re[odd] - w_im * im[odd];
                let t_im = w_re * im[odd] + w_im * re[odd];
                re[odd] = re[even] - t_re;
                im[odd] = im[even] - t_im;
                re[even] += t_re;
                im[even] += t_im;
                let next_re = w_re * w_step_re - w_im * w_step_im;
                w_im = w_re * w_step_im + w_im * w_step_re;
                w_re = next_re;
            }
            start += len;
        }
        len <<= 1;
    }
}

/// Звук плеера на пути к устройству. Оба вывода играют в свой микшер, а устройство только
/// забирает отсюда сэмплы: при смене устройства новое подхватывает тот же звук с того же места.
#[derive(Clone)]
struct Relay {
    source: Arc<Mutex<(MixerSource, Bands, Spectrum, f32)>>,
    channels: ChannelCount,
    rate: SampleRate,
    want_levels: Arc<AtomicBool>,
    want_spectrum: Arc<AtomicBool>,
    volume: Arc<AtomicU32>,
}

impl Iterator for Relay {
    type Item = rodio::Sample;

    fn next(&mut self) -> Option<Self::Item> {
        let mut output = self.source.lock().unwrap();
        let (source, bands, spectrum, current_vol) = &mut *output;
        // Пустой микшер кончается, а устройство выкинуло бы его навсегда: вместо конца тишина.
        let sample = source.next().unwrap_or(0.0);
        if self.want_levels.load(Ordering::Relaxed) {
            bands.push(sample);
        }
        if self.want_spectrum.load(Ordering::Relaxed) {
            spectrum.push(sample);
        }
        let target = f32::from_bits(self.volume.load(Ordering::Relaxed));
        let step = 1.0 / (self.rate.get().max(1) as f32 * self.channels.get().max(1) as f32 * 0.005);
        if (*current_vol - target).abs() <= step {
            *current_vol = target;
        } else if *current_vol < target {
            *current_vol += step;
        } else {
            *current_vol -= step;
        }
        Some(sample * *current_vol)
    }
}

impl Source for Relay {
    fn current_span_len(&self) -> Option<usize> {
        None
    }

    fn channels(&self) -> ChannelCount {
        self.channels
    }

    fn sample_rate(&self) -> SampleRate {
        self.rate
    }

    fn total_duration(&self) -> Option<Duration> {
        None
    }
}

/// Открывает устройство вывода по умолчанию. Если оно пропадёт, `lost` получит сигнал.
fn open_device(lost: Sender<()>) -> Result<MixerDeviceSink, String> {
    let on_error = move |e: rodio::cpal::Error| {
        // Смену устройства по умолчанию Windows проводит сама и только сообщает о ней.
        if matches!(e.kind(), rodio::cpal::ErrorKind::DeviceNotAvailable | rodio::cpal::ErrorKind::StreamInvalidated) {
            let _ = lost.send(());
        }
    };
    let mut device = DeviceSinkBuilder::from_default_device()
        .map_err(|e| format!("Нет устройства вывода звука: {e}"))?
        .with_error_callback(on_error)
        .open_sink_or_fallback()
        .map_err(|e| format!("Нет устройства вывода звука: {e}"))?;
    device.log_on_drop(false);
    Ok(device)
}

/// Ждёт, пока устройство пропадёт, и открывает новое, как только оно появится; звук продолжается
/// с того же места. Кончается вместе с плеером.
fn watch_device(slot: Weak<Mutex<Option<SendDevice>>>, relay: Relay, lost: mpsc::Receiver<()>, signal: Sender<()>) {
    std::thread::spawn(move || loop {
        match lost.recv_timeout(RETRY_MAX) {
            Ok(()) => {}
            Err(RecvTimeoutError::Timeout) if slot.strong_count() > 0 => continue,
            Err(_) => return,
        }
        let mut retry = RETRY;
        loop {
            let Some(slot) = slot.upgrade() else { return };
            // Старый поток закрываем раньше, чем открываем новый: звук не должен уйти в оба.
            slot.lock().unwrap().take();
            while lost.try_recv().is_ok() {}
            if let Ok(device) = open_device(signal.clone()) {
                device.mixer().add(relay.clone());
                *slot.lock().unwrap() = Some(SendDevice(device));
                break;
            }
            drop(slot);
            std::thread::sleep(retry);
            retry = (retry * 2).min(RETRY_MAX);
        }
    });
}

/// Обёртка над декодером, которая пассивно снимает аудио-профиль трека при первом прослушивании.
struct ProfileTap<S: Source> {
    inner: S,
    track_id: String,
    analyzer: crate::audio_profile::StreamingAnalyzer,
    saved: bool,
}

impl<S: Source> ProfileTap<S> {
    fn new(inner: S, track_id: String) -> Self {
        let analyzer = crate::audio_profile::StreamingAnalyzer::new(
            inner.channels().get(),
            inner.sample_rate().get(),
        );
        Self { inner, track_id, analyzer, saved: false }
    }

    fn flush_if_ready(&mut self, force: bool) {
        if self.saved {
            return;
        }
        if self.analyzer.ready() || (force && self.analyzer.has_minimum()) {
            if let Some(profile) = self.analyzer.finalize() {
                crate::audio_profile::put(&self.track_id, profile);
                self.saved = true;
            }
        }
    }
}

impl<S: Source> Iterator for ProfileTap<S> {
    type Item = rodio::Sample;

    fn next(&mut self) -> Option<Self::Item> {
        let sample = self.inner.next();
        match sample {
            Some(s) => {
                if !self.saved {
                    self.analyzer.push_sample(s);
                    if self.analyzer.ready() {
                        self.flush_if_ready(false);
                    }
                }
            }
            None => self.flush_if_ready(true),
        }
        sample
    }
}

impl<S: Source> Source for ProfileTap<S> {
    fn current_span_len(&self) -> Option<usize> {
        self.inner.current_span_len()
    }

    fn channels(&self) -> ChannelCount {
        self.inner.channels()
    }

    fn sample_rate(&self) -> SampleRate {
        self.inner.sample_rate()
    }

    fn total_duration(&self) -> Option<Duration> {
        self.inner.total_duration()
    }

    fn try_seek(&mut self, position: Duration) -> Result<(), SeekError> {
        self.inner.try_seek(position)
    }
}

impl<S: Source> Drop for ProfileTap<S> {
    fn drop(&mut self) {
        self.flush_if_ready(true);
    }
}

/// Скачивает (до ~6 МБ) и тихо анализирует профиль трека без вывода на звуковое устройство.
pub fn analyze_file_info(info: &FileInfo) -> Result<crate::audio_profile::AudioProfile, String> {
    if let Some(local_path) = info.url.strip_prefix(crate::uncensor::LOCAL) {
        let path = Path::new(local_path);
        let len = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
        let progress = Arc::new(Progress::default());
        progress.written.store(len, Ordering::Release);
        progress.finished.store(true, Ordering::Release);
        return analyze_local_file(path, progress, len, &info.codec);
    }

    const MAX_ANALYZE_BYTES: u64 = 6 * 1024 * 1024;
    static ANALYZE_SEQ: AtomicU64 = AtomicU64::new(1);
    let seq = ANALYZE_SEQ.fetch_add(1, Ordering::Relaxed);
    let temp = std::env::temp_dir().join(format!("tune-native-analyze-{}-{seq}.part", std::process::id()));
    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let _cleanup = Cleanup(temp.clone());

    let mut cipher = Cipher::new(info.key.as_deref())?;
    let agent = agent();
    let (mut body, full_len) = request(&agent, &info.url, 0)?;
    let target = full_len.min(MAX_ANALYZE_BYTES);
    let mut out = File::create(&temp).map_err(|e| e.to_string())?;
    let mut written = 0u64;
    let mut buf = vec![0u8; 64 * 1024];
    while written < target {
        let max = ((target - written) as usize).min(buf.len());
        match body.read(&mut buf[..max]) {
            Ok(0) => break,
            Ok(n) => {
                cipher.apply(&mut buf[..n]);
                out.write_all(&buf[..n]).map_err(|e| e.to_string())?;
                written += n as u64;
            }
            Err(_) => break,
        }
    }
    drop(out);
    if written == 0 {
        return Err("Пустой аудиофайл для анализа".into());
    }
    let progress = Arc::new(Progress::default());
    progress.written.store(written, Ordering::Release);
    progress.finished.store(true, Ordering::Release);
    analyze_local_file(&temp, progress, written, &info.codec)
}

fn analyze_local_file(path: &Path, progress: Arc<Progress>, len: u64, codec: &str) -> Result<crate::audio_profile::AudioProfile, String> {
    let reader = Reader { file: File::open(path).map_err(|e| e.to_string())?, pos: 0, len, progress };
    let mut decoder: Box<dyn Source + Send> = if codec.starts_with("he-aac") {
        Box::new(crate::heaac::HeAac::new(reader, len)?)
    } else {
        Box::new(
            Decoder::builder()
                .with_data(reader)
                .with_byte_len(len)
                .with_seekable(true)
                .with_hint(hint(codec))
                .build()
                .map_err(|e| format!("Не удалось разобрать аудио для анализа: {e}"))?,
        )
    };
    let channels = decoder.channels().get();
    let rate = decoder.sample_rate().get();
    let mut analyzer = crate::audio_profile::StreamingAnalyzer::new(channels, rate);
    let max_samples = (rate as usize) * (channels.max(1) as usize) * 75;
    for sample in decoder.by_ref().take(max_samples) {
        analyzer.push_sample(sample);
    }
    analyzer
        .finalize()
        .ok_or_else(|| "Недостаточно аудиоданных для анализа".to_string())
}

impl Player {
    pub fn new() -> Result<Self, String> {
        let (signal, lost) = mpsc::channel();
        let device = open_device(signal.clone())?;
        let (channels, rate) = (device.config().channel_count(), device.config().sample_rate());
        let (mixer, source) = rodio::mixer::mixer(channels, rate);
        let levels: Arc<[AtomicU32; 3]> = Arc::default();
        let spectrum: Arc<[AtomicU32; SPECTRUM_BANDS]> = Arc::default();
        let vis_spectrum: Arc<[AtomicU32; VIS_BANDS]> = Arc::new(std::array::from_fn(|_| AtomicU32::new(0)));
        let want_levels: Arc<AtomicBool> = Arc::default();
        let want_spectrum: Arc<AtomicBool> = Arc::default();
        let volume = Arc::new(AtomicU32::new(1.0f32.to_bits()));
        let relay = Relay { source: Arc::new(Mutex::new((source, Bands::new(channels, rate, levels.clone()), Spectrum::new(channels, rate, spectrum.clone(), vis_spectrum.clone()), 1.0))), channels, rate, want_levels: want_levels.clone(), want_spectrum: want_spectrum.clone(), volume: volume.clone() };
        device.mixer().add(relay.clone());
        let outputs = [rodio::Player::connect_new(&mixer), rodio::Player::connect_new(&mixer)];
        let slot = Arc::new(Mutex::new(Some(SendDevice(device))));
        watch_device(Arc::downgrade(&slot), relay, lost, signal.clone());
        Ok(Self {
            outputs: Arc::new(outputs),
            active: Arc::default(),
            fade_out: Arc::default(),
            pending_fade_out: Arc::default(),
            fade_in: Arc::default(),
            fading: Arc::default(),
            current: Arc::default(),
            current_file: Arc::default(),
            prepared: Arc::default(),
            generation: Arc::default(),
            hold: Arc::default(),
            eq: Shared::default(),
            speed: Speed::default(),
            reverb: crate::reverb::Amount::default(),
            eight_d: crate::spatial::Shared::default(),
            clock: Arc::default(),
            _device: slot,
            device_lost: signal,
            levels,
            spectrum,
            vis_spectrum,
            want_levels,
            want_spectrum,
            volume,
        })
    }

    pub fn temp_file_path(generation: u64) -> PathBuf {
        Self::temp_path(generation)
    }

    fn temp_path(generation: u64) -> PathBuf {
        std::env::temp_dir().join(format!("tune-native-{}-{generation}.part", std::process::id()))
    }

    /// Вывод играющего трека.
    fn output(&self) -> &rodio::Player {
        &self.outputs[self.active.load(Ordering::Acquire)]
    }

    /// Убирает трек, который затихал после перехода, и его файл.
    fn clear_fading(&self) {
        self.outputs[1 - self.active.load(Ordering::Acquire)].clear();
        if let Some((progress, file)) = self.fading.lock().unwrap().take() {
            if let Some(progress) = progress {
                progress.cancelled.store(true, Ordering::Release);
            }
            if let Some(file) = file {
                let _ = std::fs::remove_file(file);
            }
        }
    }

    /// Останавливает текущий трек и отменяет его загрузку. Вернёт номер нового запуска.
    pub fn stop(&self) -> u64 {
        self.clear_fading();
        *self.pending_fade_out.lock().unwrap() = None;
        self.fade_in.lock().unwrap().take();
        self.output().clear();
        if let Some(old) = self.current.lock().unwrap().take() {
            old.cancelled.store(true, Ordering::Release);
        }
        let generation = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        let _ = std::fs::remove_file(Self::temp_path(generation - 1));
        if let Some(file) = self.current_file.lock().unwrap().take() {
            let _ = std::fs::remove_file(file);
        }
        generation
    }

    /// Начинает переход: играющий трек затихает между `out` и там кончается, следующий
    /// запуск нарастает между `fade_in` на другом выводе. Вернёт номер нового запуска.
    pub fn crossfade(&self, out: (f32, f32), fade_in: (f32, f32)) -> u64 {
        self.clear_fading();
        let old_fade = self.fade_out.lock().unwrap().take();
        let old_clock = self.clock.lock().unwrap().clone();
        let generation = self.generation.load(Ordering::Acquire);
        let progress = self.current.lock().unwrap().take();
        let file = self.current_file.lock().unwrap().take().unwrap_or_else(|| Self::temp_path(generation));
        *self.fading.lock().unwrap() = Some((progress, Some(file)));
        self.active.fetch_xor(1, Ordering::AcqRel);
        self.output().clear();
        *self.fade_in.lock().unwrap() = Some(fade_in);
        self.hold.store(false, Ordering::Release);
        let new_gen = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        *self.pending_fade_out.lock().unwrap() = old_fade.map(|fade| (new_gen, fade, old_clock, out));
        new_gen
    }

    /// Блокирует поток до начала звука, поэтому зовётся в фоне.
    pub fn play(&self, generation: u64, info: &FileInfo) -> Result<(), String> {
        self.play_for(generation, None, info)
    }

    pub fn play_for(&self, generation: u64, track_id: Option<&str>, info: &FileInfo) -> Result<(), String> {
        let path = Self::temp_path(generation);
        let progress = Arc::new(Progress::default());
        *self.current.lock().unwrap() = Some(progress.clone());
        let len = download(info, &path, progress.clone())?;
        self.start(generation, track_id, &path, progress, len, &info.codec)
    }

    /// Играет скачанный файл: он уже целиком на диске и после трека не удаляется.
    pub fn play_file(&self, generation: u64, path: &Path, codec: &str) -> Result<(), String> {
        self.play_file_for(generation, None, path, codec)
    }

    pub fn play_file_for(&self, generation: u64, track_id: Option<&str>, path: &Path, codec: &str) -> Result<(), String> {
        let len = std::fs::metadata(path).map_err(|_| "Скачанный файл пропал".to_string())?.len();
        let progress = Arc::new(Progress::default());
        progress.written.store(len, Ordering::Release);
        progress.finished.store(true, Ordering::Release);
        *self.current.lock().unwrap() = Some(progress.clone());
        self.start(generation, track_id, path, progress, len, codec)
    }

    /// Играет временный файл с диска и удаляет его после остановки или перехода.
    pub fn play_temp_file_for(&self, generation: u64, track_id: Option<&str>, path: PathBuf, codec: &str) -> Result<(), String> {
        *self.current_file.lock().unwrap() = Some(path.clone());
        self.play_file_for(generation, track_id, &path, codec)
    }

    /// Начинает качать следующий трек заранее, чтобы он зазвучал без паузы.
    pub fn preload(&self, key: &str, info: &FileInfo) -> Result<(), String> {
        let path = std::env::temp_dir().join(format!("tune-native-{}-next-{}.part", std::process::id(), key.replace(':', "-")));
        let progress = Arc::new(Progress::default());
        let len = download(info, &path, progress.clone())?;
        let new = Prepared { key: key.to_string(), codec: info.codec.clone(), sound: info.sound(), path, progress, len };
        if let Some(old) = self.prepared.lock().unwrap().replace(new) {
            old.discard();
        }
        Ok(())
    }

    /// Запускает подготовленный файл. `None` — такого нет, файл надо запросить обычным путём.
    pub fn play_prepared(&self, generation: u64, key: &str) -> Option<Result<crate::api::Sound, String>> {
        self.play_prepared_for(generation, None, key)
    }

    pub fn play_prepared_for(&self, generation: u64, track_id: Option<&str>, key: &str) -> Option<Result<crate::api::Sound, String>> {
        let prepared = {
            let mut slot = self.prepared.lock().unwrap();
            if slot.as_ref().is_none_or(|p| p.key != key) {
                return None;
            }
            slot.take()?
        };
        *self.current.lock().unwrap() = Some(prepared.progress.clone());
        *self.current_file.lock().unwrap() = Some(prepared.path.clone());
        Some(self.start(generation, track_id, &prepared.path, prepared.progress, prepared.len, &prepared.codec).map(|()| prepared.sound))
    }

    fn start(&self, generation: u64, track_id: Option<&str>, path: &Path, progress: Arc<Progress>, len: u64, codec: &str) -> Result<(), String> {
        let reader = Reader { file: File::open(path).map_err(|e| e.to_string())?, pos: 0, len, progress };
        // HE-AAC целиком понимает только декодер Windows, остальное — symphonia внутри rodio.
        let decoder: Box<dyn Source + Send> = if codec.starts_with("he-aac") {
            Box::new(crate::heaac::HeAac::new(reader, len)?)
        } else {
            Box::new(
                Decoder::builder()
                    .with_data(reader)
                    .with_byte_len(len)
                    .with_seekable(true)
                    .with_hint(hint(codec))
                    .build()
                    .map_err(|e| format!("Не удалось прочитать файл трека: {e}"))?,
            )
        };
        // Пока декодер открывался, могли включить другой трек.
        if self.generation.load(Ordering::Acquire) != generation {
            let mut slot = self.pending_fade_out.lock().unwrap();
            if slot.as_ref().is_some_and(|(gen, _, _, _)| *gen == generation) {
                *slot = None;
            }
            return Ok(());
        }
        let fade_in = self.fade_in.lock().unwrap().take();
        let fade_out = FadeOut::default();
        *self.fade_out.lock().unwrap() = Some(fade_out.clone());
        let output = self.output();
        let clock = Clock::default();
        *self.clock.lock().unwrap() = Some(clock.clone());
        let tapped: Box<dyn Source + Send> = match track_id.filter(|id| crate::audio_profile::get(id).is_none()) {
            Some(id) => Box::new(ProfileTap::new(decoder, id.to_string())),
            None => decoder,
        };
        let stretched = Stretched::new(Faded::new(Equalized::new(tapped, self.eq.clone()), fade_in, fade_out), self.speed.clone(), clock);
        let spatial = crate::spatial::Spatial::new(stretched, self.eight_d.clone());
        output.append(crate::reverb::Reverb::new(spatial, self.reverb.clone()));
        // Если переход начинается не с нуля, новый трек сразу встаёт на свою точку.
        if let Some((start, _)) = fade_in.filter(|(start, _)| *start >= 0.08) {
            let _ = output.try_seek(Duration::from_secs_f32(start));
        }
        let pending_out = {
            let mut slot = self.pending_fade_out.lock().unwrap();
            if slot.as_ref().is_some_and(|(gen, _, _, _)| *gen == generation) { slot.take() } else { None }
        };
        if let Some((_, old_fade, old_clock, out)) = pending_out {
            let live = old_clock.as_ref().map_or(out.0, |c| c.get().as_secs_f32());
            let anchored = crate::crossfade::anchor_out(out, live);
            old_fade.arm(anchored.0, anchored.1);
        }
        if self.hold.swap(false, Ordering::AcqRel) {
            output.pause();
        } else {
            output.play();
        }
        Ok(())
    }

    /// Открывает устройство вывода заново, как после его пропажи. Нужно только для проверки.
    pub fn reopen_device(&self) {
        let _ = self.device_lost.send(());
    }

    /// Громкость басов, середины и верхов того, что звучит сейчас, до громкости плеера.
    pub fn levels(&self) -> [f32; 3] {
        std::array::from_fn(|band| f32::from_bits(self.levels[band].load(Ordering::Relaxed)))
    }

    pub fn levels_handle(&self) -> Arc<[AtomicU32; 3]> {
        self.levels.clone()
    }

    pub fn spectrum_handle(&self) -> Arc<[AtomicU32; SPECTRUM_BANDS]> {
        self.spectrum.clone()
    }

    pub fn vis_spectrum_handle(&self) -> Arc<[AtomicU32; VIS_BANDS]> {
        self.vis_spectrum.clone()
    }

    pub fn set_analysis(&self, levels: bool, spectrum: bool) {
        self.want_levels.store(levels, Ordering::Relaxed);
        self.want_spectrum.store(spectrum, Ordering::Relaxed);
    }

    pub fn hold_next(&self, hold: bool) {
        self.hold.store(hold, Ordering::Release);
    }

    /// Пауза останавливает и затихающий трек, чтобы переход продолжился с того же места.
    pub fn toggle(&self) {
        let paused = self.output().is_paused();
        for output in self.outputs.iter() {
            if paused {
                output.play();
            } else {
                output.pause();
            }
        }
    }

    pub fn is_paused(&self) -> bool {
        self.output().is_paused()
    }

    /// Трек после перехода ещё затихает.
    pub fn fading(&self) -> bool {
        !self.outputs[1 - self.active.load(Ordering::Acquire)].empty()
    }

    pub fn is_empty(&self) -> bool {
        self.output().empty()
    }

    pub fn position(&self) -> Duration {
        match self.clock.lock().unwrap().as_ref() {
            Some(clock) if !self.output().empty() => clock.get(),
            _ => self.output().get_pos(),
        }
    }

    /// Скорость слышна сразу, в том числе в играющем треке; высота голоса не меняется.
    pub fn set_speed(&self, speed: f32) {
        self.speed.set(speed);
    }

    /// Тон вместе со скоростью: быстрее — выше, медленнее — ниже.
    pub fn set_pitch(&self, pitch: bool) {
        self.speed.set_pitch(pitch);
    }

    /// Доля зала 0…1; слышна сразу, в том числе в играющем треке.
    pub fn set_reverb(&self, amount: f32) {
        self.reverb.set(amount);
    }

    /// Настройки 8D звука; слышны сразу, в том числе в играющем треке.
    pub fn set_eight_d(&self, settings: crate::spatial::EightDSettings) {
        self.eight_d.set(settings);
    }

    /// Новые настройки эквалайзера слышны сразу, в том числе в играющем треке.
    pub fn set_eq(&self, settings: EqSettings) {
        self.eq.set(settings);
    }

    pub fn set_volume(&self, volume: f32) {
        self.volume.store(volume.max(0.0).to_bits(), Ordering::Relaxed);
    }

    /// Ждёт, пока докачается нужное место, поэтому зовётся в фоне.
    pub fn seek(&self, position: Duration) -> Result<(), String> {
        self.output().try_seek(position).map_err(|e| format!("Не удалось перемотать: {e}"))
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        // Последняя копия: убираем временный файл.
        if Arc::strong_count(&self.outputs) == 1 {
            self.stop();
            if let Some(prepared) = self.prepared.lock().unwrap().take() {
                prepared.discard();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reader_waits_and_stops_on_cancel() {
        let path = std::env::temp_dir().join(format!("tune-native-test-{}", std::process::id()));
        std::fs::write(&path, b"abcdef").unwrap();
        let progress = Arc::new(Progress::default());
        progress.written.store(3, Ordering::Release);
        let mut reader = Reader { file: File::open(&path).unwrap(), pos: 0, len: 6, progress: progress.clone() };
        let mut buf = [0u8; 6];
        assert_eq!(reader.read(&mut buf).unwrap(), 3);
        assert_eq!(&buf[..3], b"abc");
        progress.cancelled.store(true, Ordering::Release);
        assert_eq!(reader.read(&mut buf).unwrap(), 0);
        drop(reader);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn download_resumes_after_drop() {
        use std::io::BufRead;
        use std::net::TcpListener;
        let data: Vec<u8> = (0..1000u32).map(|i| (i * 7) as u8).collect();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/track", listener.local_addr().unwrap());
        let served = data.clone();
        let server = std::thread::spawn(move || {
            let mut ranges = Vec::new();
            // Первый ответ обрывается на 400-м байте, второй отдаёт остаток по `Range`.
            for cut in [Some(400), None] {
                let (mut stream, _) = listener.accept().unwrap();
                let mut lines = io::BufReader::new(stream.try_clone().unwrap()).lines();
                let range = lines.by_ref().map_while(|l| l.ok()).take_while(|l| !l.is_empty()).find_map(|l| l.to_ascii_lowercase().strip_prefix("range: bytes=").map(|r| r.trim_end_matches('-').parse::<usize>().unwrap()));
                ranges.push(range);
                let from = range.unwrap_or(0);
                let head = match range {
                    Some(_) => format!("HTTP/1.1 206 Partial Content
Content-Length: {}
Content-Range: bytes {from}-999/1000

", 1000 - from),
                    None => "HTTP/1.1 200 OK
Content-Length: 1000

".to_string(),
                };
                stream.write_all(head.as_bytes()).unwrap();
                stream.write_all(&served[from..cut.unwrap_or(1000)]).unwrap();
            }
            ranges
        });
        let path = std::env::temp_dir().join(format!("tune-native-resume-{}", std::process::id()));
        let info = FileInfo { url, key: None, codec: "mp3".into(), bitrate: 0, quality: String::new() };
        assert_eq!(save_file(&info, &path).unwrap(), 1000);
        assert_eq!(std::fs::read(&path).unwrap(), data);
        assert_eq!(server.join().unwrap(), [None, Some(400)]);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn ctr_roundtrip() {
        let key = "000102030405060708090a0b0c0d0e0f";
        let mut data = b"hello tune native".to_vec();
        let orig = data.clone();
        let mut a = Cipher::new(Some(key)).unwrap();
        a.apply(&mut data[..5]);
        a.apply(&mut data[5..]);
        assert_ne!(data, orig);
        Cipher::new(Some(key)).unwrap().apply(&mut data);
        assert_eq!(data, orig);
    }

    #[test]
    fn spectrum_detects_sine_band() {
        use std::num::NonZeroU16;
        use std::num::NonZeroU32;
        let out: Arc<[AtomicU32; SPECTRUM_BANDS]> = Arc::default();
        let vis_out: Arc<[AtomicU32; VIS_BANDS]> = Arc::new(std::array::from_fn(|_| AtomicU32::new(0)));
        let rate = 44_100u32;
        let mut spec = Spectrum::new(NonZeroU16::new(1).unwrap(), NonZeroU32::new(rate).unwrap(), out.clone(), vis_out.clone());
        for i in 0..(FFT_SIZE * 4) {
            let s = (std::f32::consts::TAU * 440.0 * i as f32 / rate as f32).sin();
            spec.push(s);
        }
        let bands: [f32; SPECTRUM_BANDS] = std::array::from_fn(|i| f32::from_bits(out[i].load(Ordering::Relaxed)));
        let peak_band = bands
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(b.1))
            .map(|(i, _)| i)
            .unwrap();
        assert!((4..=8).contains(&peak_band), "440 Hz peaked at band {peak_band}: {bands:?}");
        assert!(bands[peak_band] > 0.3, "expected strong peak, got {}", bands[peak_band]);
        assert!(bands[0] < 0.05, "expected low band near zero, got {}", bands[0]);
        assert!(bands[SPECTRUM_BANDS - 1] < 0.05, "expected high band near zero, got {}", bands[SPECTRUM_BANDS - 1]);
        let vis_bands: [f32; VIS_BANDS] = std::array::from_fn(|i| f32::from_bits(vis_out[i].load(Ordering::Relaxed)));
        let vis_peak = vis_bands.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1)).map(|(i, _)| i).unwrap();
        assert!((14..=24).contains(&vis_peak), "440 Hz vis peaked at band {vis_peak}: {vis_bands:?}");
    }

    #[test]
    fn spectrum_wideband_energy_not_crushed() {
        use std::num::{NonZeroU16, NonZeroU32};
        let out: Arc<[AtomicU32; SPECTRUM_BANDS]> = Arc::default();
        let vis_out: Arc<[AtomicU32; VIS_BANDS]> = Arc::new(std::array::from_fn(|_| AtomicU32::new(0)));
        let rate = 44_100u32;
        let mut spec = Spectrum::new(NonZeroU16::new(1).unwrap(), NonZeroU32::new(rate).unwrap(), out.clone(), vis_out);
        for i in 0..(FFT_SIZE * 4) {
            let t = i as f32 / rate as f32;
            let s = 0.2 * (std::f32::consts::TAU * 90.0 * t).sin()
                + 0.2 * (std::f32::consts::TAU * 1000.0 * t).sin()
                + 0.2 * (std::f32::consts::TAU * 8000.0 * t).sin();
            spec.push(s);
        }
        let bands: [f32; SPECTRUM_BANDS] = std::array::from_fn(|i| f32::from_bits(out[i].load(Ordering::Relaxed)));
        let low = bands[1..=3].iter().copied().fold(0.0f32, f32::max);
        let mid = bands[7..=10].iter().copied().fold(0.0f32, f32::max);
        let high = bands[13..=15].iter().copied().fold(0.0f32, f32::max);
        assert!(low > 0.08 && mid > 0.08 && high > 0.08, "low={low} mid={mid} high={high}, bands={bands:?}");
    }

    #[test]
    fn relay_analyzes_spectrum_when_muted() {
        use std::num::{NonZeroU16, NonZeroU32};
        let channels = NonZeroU16::new(1).unwrap();
        let rate = NonZeroU32::new(44_100).unwrap();
        let (mixer, source) = rodio::mixer::mixer(channels, rate);
        let levels: Arc<[AtomicU32; 3]> = Arc::default();
        let spectrum: Arc<[AtomicU32; SPECTRUM_BANDS]> = Arc::default();
        let vis_spectrum: Arc<[AtomicU32; VIS_BANDS]> = Arc::new(std::array::from_fn(|_| AtomicU32::new(0)));
        let want_levels = Arc::new(AtomicBool::new(true));
        let want_spectrum = Arc::new(AtomicBool::new(true));
        let volume = Arc::new(AtomicU32::new(0.0f32.to_bits()));
        let mut relay = Relay {
            source: Arc::new(Mutex::new((
                source,
                Bands::new(channels, rate, levels.clone()),
                Spectrum::new(channels, rate, spectrum.clone(), vis_spectrum.clone()),
                0.0,
            ))),
            channels,
            rate,
            want_levels,
            want_spectrum,
            volume,
        };
        let out = rodio::Player::connect_new(&mixer);
        out.append(rodio::source::SineWave::new(440.0));
        out.play();

        for _ in 0..(FFT_SIZE * 4) {
            let s = relay.next().unwrap();
            assert_eq!(s, 0.0);
        }

        let spec_peak = spectrum.iter().map(|a| f32::from_bits(a.load(Ordering::Relaxed))).fold(0.0f32, f32::max);
        let vis_peak = vis_spectrum.iter().map(|a| f32::from_bits(a.load(Ordering::Relaxed))).fold(0.0f32, f32::max);
        let level_peak = levels.iter().map(|a| f32::from_bits(a.load(Ordering::Relaxed))).fold(0.0f32, f32::max);
        assert!(spec_peak > 0.2, "expected non-zero spectrum when muted, got {spec_peak}");
        assert!(vis_peak > 0.2, "expected non-zero vis_spectrum when muted, got {vis_peak}");
        assert!(level_peak > 0.05, "expected non-zero levels when muted, got {level_peak}");
    }
}
