//! Подсветка клавиатуры: настройки, фоновый поток 30 FPS и универсальный выбор подключения
//! (прямой USB HID Chilkey/QMK/VIA, OpenRGB SDK, Logitech LIGHTSYNC, Razer Chroma, SteelSeries GG, Windows Dynamic Lighting).

pub mod chilkey;
pub mod effects;
pub mod hid;
pub mod lamparray;
pub mod layout;
pub mod logitech;
pub mod openrgb;
pub mod preview;
pub mod qmk;
pub mod razer;
pub mod steelseries;

use std::fs;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::api;
use crate::keylight::effects::{Engine, LedPoint, Rgb};
use crate::keylight::layout::{preview_layout, PREVIEW_UNITS_W};
use crate::player::SPECTRUM_BANDS;

pub use effects::{Backdrop, Mode, Palette};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackendKind {
    Auto,
    DirectHid,
    OpenRgb,
    DynamicLighting,
    PreviewOnly,
}

impl BackendKind {
    pub const ALL: [BackendKind; 5] = [
        BackendKind::Auto,
        BackendKind::DirectHid,
        BackendKind::OpenRgb,
        BackendKind::DynamicLighting,
        BackendKind::PreviewOnly,
    ];

    pub fn code(self) -> &'static str {
        match self {
            BackendKind::Auto => "auto",
            BackendKind::DirectHid => "direct_hid",
            BackendKind::OpenRgb => "openrgb",
            BackendKind::DynamicLighting => "dynamic_lighting",
            BackendKind::PreviewOnly => "preview",
        }
    }

    pub fn from_code(code: &str) -> Self {
        match code {
            "chilkey" | "direct_hid" => BackendKind::DirectHid,
            // Старый отдельный выбор Razer объединяем с универсальным «Авто».
            "razer" => BackendKind::Auto,
            other => Self::ALL.into_iter().find(|b| b.code() == other).unwrap_or(BackendKind::Auto),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            BackendKind::Auto => "Авто",
            BackendKind::DirectHid => "Напрямую (USB HID)",
            BackendKind::OpenRgb => "OpenRGB",
            BackendKind::DynamicLighting => "Windows Dynamic Lighting",
            BackendKind::PreviewOnly => "Только предпросмотр",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Prefs {
    pub enabled: bool,
    pub backend: BackendKind,
    pub mode: Mode,
    pub palette: Palette,
    pub backdrop: Backdrop,
    pub brightness: f32,
    pub sensitivity: f32,
    pub smoothness: f32,
    pub background_glow: f32,
    pub pause_restore: bool,
    pub openrgb_addr: String,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            enabled: false,
            backend: BackendKind::Auto,
            mode: Mode::Bars,
            palette: Palette::Cover,
            backdrop: Backdrop::Contrast,
            brightness: 0.85,
            sensitivity: 1.0,
            smoothness: 0.55,
            background_glow: 0.24,
            pause_restore: true,
            openrgb_addr: "127.0.0.1:6742".to_string(),
        }
    }
}

fn parse(v: &Value) -> Prefs {
    let base = Prefs::default();
    let unit = |key: &str, def: f32, min: f32, max: f32| {
        v[key]
            .as_f64()
            .map(|x| x as f32)
            .filter(|x| x.is_finite() && *x >= min && *x <= max)
            .unwrap_or(def)
    };
    Prefs {
        enabled: v["enabled"].as_bool().unwrap_or(base.enabled),
        backend: v["backend"].as_str().map(BackendKind::from_code).unwrap_or(base.backend),
        mode: v["mode"].as_str().map(Mode::from_code).unwrap_or(base.mode),
        palette: v["palette"].as_str().map(Palette::from_code).unwrap_or(base.palette),
        backdrop: v["backdrop"].as_str().map(Backdrop::from_code).unwrap_or(base.backdrop),
        brightness: unit("brightness", base.brightness, 0.05, 1.0),
        sensitivity: unit("sensitivity", base.sensitivity, 0.2, 2.5),
        smoothness: unit("smoothness", base.smoothness, 0.0, 1.0),
        background_glow: unit("backgroundGlow", base.background_glow, 0.0, 0.65),
        pause_restore: v["pauseRestore"].as_bool().unwrap_or(base.pause_restore),
        openrgb_addr: v["openrgbAddr"]
            .as_str()
            .map(str::to_string)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(base.openrgb_addr),
    }
}

fn serialize(prefs: &Prefs) -> Value {
    json!({
        "enabled": prefs.enabled,
        "backend": prefs.backend.code(),
        "mode": prefs.mode.code(),
        "palette": prefs.palette.code(),
        "backdrop": prefs.backdrop.code(),
        "brightness": prefs.brightness,
        "sensitivity": prefs.sensitivity,
        "smoothness": prefs.smoothness,
        "backgroundGlow": prefs.background_glow,
        "pauseRestore": prefs.pause_restore,
        "openrgbAddr": prefs.openrgb_addr,
    })
}

pub fn load() -> Prefs {
    let text = fs::read(api::data_dir().join("keyboard.json")).unwrap_or_default();
    parse(&serde_json::from_slice(&text).unwrap_or(Value::Null))
}

pub fn save(prefs: &Prefs) {
    let path = api::data_dir().join("keyboard.json");
    let _ = fs::write(path, serialize(prefs).to_string());
}

#[derive(Clone, Debug)]
pub struct LyricsSnap {
    pub track_id: String,
    pub lines: Vec<(f32, String)>,
    pub duration: f32,
}

#[derive(Clone, Debug)]
pub struct PlaybackSnap {
    pub playing: bool,
    pub position_secs: f32,
    pub position_at: Instant,
    pub gain: f32,
    pub cover: Rgb,
    pub accent: Rgb,
    pub lyrics: Option<Arc<LyricsSnap>>,
}

impl Default for PlaybackSnap {
    fn default() -> Self {
        Self {
            playing: false,
            position_secs: 0.0,
            position_at: Instant::now(),
            gain: 1.0,
            cover: Rgb::new(110, 140, 220),
            accent: Rgb::new(255, 204, 0),
            lyrics: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Off,
    PreviewOnly,
    Searching {
        target: &'static str,
        detected: Vec<String>,
    },
    Connected {
        backend: &'static str,
        device: String,
        leds: usize,
    },
}

enum Cmd {
    Prefs(Prefs),
    Playback(PlaybackSnap),
    PreviewVisible(bool),
    Reconnect,
    Shutdown,
}

pub struct Handle {
    tx: Sender<Cmd>,
    preview_colors: Arc<Mutex<Vec<Rgb>>>,
    active_line: Arc<Mutex<Option<String>>>,
    status: Arc<Mutex<Status>>,
    worker: Option<JoinHandle<()>>,
    stopped: Arc<AtomicBool>,
}

impl Handle {
    pub fn spawn(prefs: Prefs, spectrum: Option<Arc<[AtomicU32; SPECTRUM_BANDS]>>) -> Self {
        let (tx, rx) = mpsc::channel();
        let key_count = preview_layout().len();
        let preview_colors = Arc::new(Mutex::new(vec![Rgb::BLACK; key_count]));
        let active_line = Arc::new(Mutex::new(None));
        let initial_status = if !prefs.enabled {
            Status::Off
        } else if prefs.backend == BackendKind::PreviewOnly {
            Status::PreviewOnly
        } else {
            Status::Searching {
                target: prefs.backend.label(),
                detected: Vec::new(),
            }
        };
        let status = Arc::new(Mutex::new(initial_status));
        let stopped = Arc::new(AtomicBool::new(false));

        let pc = preview_colors.clone();
        let al = active_line.clone();
        let st = status.clone();
        let stp = stopped.clone();

        let worker = std::thread::Builder::new()
            .name("tune-keyboard".into())
            .spawn(move || run_worker(rx, prefs, spectrum, pc, al, st, stp))
            .ok();

        Self {
            tx,
            preview_colors,
            active_line,
            status,
            worker,
            stopped,
        }
    }

    pub fn set_prefs(&self, prefs: Prefs) {
        let _ = self.tx.send(Cmd::Prefs(prefs));
    }

    pub fn update_playback(&self, snap: PlaybackSnap) {
        let _ = self.tx.send(Cmd::Playback(snap));
    }

    pub fn set_preview_visible(&self, visible: bool) {
        let _ = self.tx.send(Cmd::PreviewVisible(visible));
    }

    pub fn reconnect(&self) {
        let _ = self.tx.send(Cmd::Reconnect);
    }

    pub fn preview_colors(&self) -> Vec<Rgb> {
        self.preview_colors.lock().unwrap().clone()
    }

    pub fn active_line(&self) -> Option<String> {
        self.active_line.lock().unwrap().clone()
    }

    pub fn status(&self) -> Status {
        self.status.lock().unwrap().clone()
    }

    pub fn shutdown(&mut self) {
        if self.stopped.swap(true, Ordering::AcqRel) {
            return;
        }
        let _ = self.tx.send(Cmd::Shutdown);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

enum ActiveBackend {
    DirectChilkey(chilkey::Client),
    DirectQmk(qmk::Client),
    OpenRgb(openrgb::Client),
    Logitech(logitech::Client),
    Razer(razer::Client),
    SteelSeries(steelseries::Client),
    DynamicLighting(lamparray::Client),
}

impl ActiveBackend {
    fn label(&self) -> &'static str {
        match self {
            ActiveBackend::DirectChilkey(_) => "USB HID",
            ActiveBackend::DirectQmk(_) => "QMK / VIA",
            ActiveBackend::OpenRgb(_) => "OpenRGB",
            ActiveBackend::Logitech(_) => "Logitech LIGHTSYNC",
            ActiveBackend::Razer(_) => "Razer Chroma",
            ActiveBackend::SteelSeries(_) => "SteelSeries GG",
            ActiveBackend::DynamicLighting(_) => "Windows Dynamic Lighting",
        }
    }

    fn summary(&self) -> (String, usize) {
        match self {
            ActiveBackend::DirectChilkey(c) => c.device_summary(),
            ActiveBackend::DirectQmk(c) => c.device_summary(),
            ActiveBackend::OpenRgb(c) => c.device_summary(),
            ActiveBackend::Logitech(c) => c.device_summary(),
            ActiveBackend::Razer(c) => c.device_summary(),
            ActiveBackend::SteelSeries(c) => c.device_summary(),
            ActiveBackend::DynamicLighting(c) => c.device_summary(),
        }
    }

    fn apply(&mut self, engine: &Engine, prefs: &Prefs, cover: Rgb, accent: Rgb) -> Result<(), String> {
        match self {
            ActiveBackend::DirectChilkey(c) => c.apply(engine, prefs, cover, accent),
            ActiveBackend::DirectQmk(c) => c.apply(engine, prefs, cover, accent),
            ActiveBackend::OpenRgb(c) => c.apply(engine, prefs, cover, accent).map_err(|e| e.to_string()),
            ActiveBackend::Logitech(c) => c.apply(engine, prefs, cover, accent),
            ActiveBackend::Razer(c) => c.apply(engine, prefs, cover, accent),
            ActiveBackend::SteelSeries(c) => c.apply(engine, prefs, cover, accent),
            ActiveBackend::DynamicLighting(c) => c.apply(engine, prefs, cover, accent),
        }
    }

    fn resume(&mut self) {
        match self {
            ActiveBackend::DirectChilkey(c) => c.resume(),
            ActiveBackend::DirectQmk(c) => c.resume(),
            ActiveBackend::OpenRgb(c) => c.resume(),
            ActiveBackend::Logitech(c) => c.resume(),
            ActiveBackend::SteelSeries(c) => c.resume(),
            ActiveBackend::DynamicLighting(c) => c.resume(),
            ActiveBackend::Razer(_) => {}
        }
    }

    fn restore(&mut self) {
        match self {
            ActiveBackend::DirectChilkey(c) => c.restore(),
            ActiveBackend::DirectQmk(c) => c.restore(),
            ActiveBackend::OpenRgb(c) => c.restore(),
            ActiveBackend::Logitech(c) => c.restore(),
            ActiveBackend::Razer(c) => c.restore(),
            ActiveBackend::SteelSeries(c) => c.restore(),
            ActiveBackend::DynamicLighting(c) => c.restore(),
        }
    }

    fn heartbeat(&mut self) {
        match self {
            ActiveBackend::Razer(c) => {
                let _ = c.heartbeat();
            }
            ActiveBackend::SteelSeries(c) => {
                let _ = c.heartbeat();
            }
            _ => {}
        }
    }

    fn is_alive(&mut self) -> bool {
        match self {
            ActiveBackend::DirectChilkey(c) => c.is_alive(),
            ActiveBackend::DirectQmk(c) => c.is_alive(),
            ActiveBackend::OpenRgb(c) => c.is_alive(),
            ActiveBackend::Logitech(c) => c.is_alive(),
            ActiveBackend::Razer(c) => c.is_alive(),
            ActiveBackend::SteelSeries(c) => c.is_alive(),
            ActiveBackend::DynamicLighting(c) => c.is_alive(),
        }
    }
}

fn detected_keyboard_names() -> Vec<String> {
    let mut names = Vec::new();
    for kb in hid::connected_keyboards() {
        let label = if !kb.name.is_empty() {
            kb.name
        } else {
            format!("{:04X}:{:04X}", kb.vid, kb.pid)
        };
        if !names.contains(&label) {
            names.push(label);
        }
    }
    names
}

fn try_connect(kind: BackendKind, openrgb_addr: &str) -> Option<ActiveBackend> {
    match kind {
        BackendKind::Auto => {
            if let Ok(c) = openrgb::Client::connect(openrgb_addr) {
                return Some(ActiveBackend::OpenRgb(c));
            }
            if let Ok(c) = chilkey::Client::connect() {
                return Some(ActiveBackend::DirectChilkey(c));
            }
            if let Ok(c) = qmk::Client::connect() {
                return Some(ActiveBackend::DirectQmk(c));
            }
            if let Ok(c) = logitech::Client::connect() {
                return Some(ActiveBackend::Logitech(c));
            }
            if let Ok(c) = razer::Client::connect(true) {
                return Some(ActiveBackend::Razer(c));
            }
            if let Ok(c) = steelseries::Client::connect(true) {
                return Some(ActiveBackend::SteelSeries(c));
            }
            if let Ok(c) = lamparray::Client::connect() {
                return Some(ActiveBackend::DynamicLighting(c));
            }
            None
        }
        BackendKind::DirectHid => chilkey::Client::connect()
            .ok()
            .map(ActiveBackend::DirectChilkey)
            .or_else(|| qmk::Client::connect().ok().map(ActiveBackend::DirectQmk)),
        BackendKind::OpenRgb => openrgb::Client::connect(openrgb_addr).ok().map(ActiveBackend::OpenRgb),
        BackendKind::DynamicLighting => lamparray::Client::connect().ok().map(ActiveBackend::DynamicLighting),
        BackendKind::PreviewOnly => None,
    }
}

fn run_worker(
    rx: mpsc::Receiver<Cmd>,
    mut prefs: Prefs,
    spectrum: Option<Arc<[AtomicU32; SPECTRUM_BANDS]>>,
    preview_colors: Arc<Mutex<Vec<Rgb>>>,
    active_line: Arc<Mutex<Option<String>>>,
    status_slot: Arc<Mutex<Status>>,
    stopped: Arc<AtomicBool>,
) {
    let preview_points: Vec<LedPoint> = preview_layout()
        .iter()
        .map(|k| LedPoint {
            x: ((k.x + k.w * 0.5) / PREVIEW_UNITS_W).clamp(0.0, 1.0),
            y: (1.0 - (k.row as f32 / 5.0)).clamp(0.0, 1.0),
            key: k.key_id,
        })
        .collect();
    let mut preview_buf = vec![Rgb::BLACK; preview_points.len()];

    let mut engine = Engine::new();
    let mut playback = PlaybackSnap::default();
    let mut preview_visible = false;
    let mut backend: Option<ActiveBackend> = None;
    let mut last_connect_try = Instant::now() - Duration::from_secs(10);
    let mut paused_since: Option<Instant> = None;
    let mut restored_on_pause = false;
    let mut last_tick = Instant::now();

    // Фоновый поиск устройств и hot-plug отслеживание, чтобы USB/HID-опрос не тормозил предпросмотр.
    let (probe_tx, probe_rx) = mpsc::channel::<(u64, Option<ActiveBackend>, Vec<String>)>();
    let mut probe_inflight = false;
    let mut probe_gen = 0u64;

    let (sig_tx, sig_rx) = mpsc::channel::<(Vec<(u16, u16)>, Vec<String>)>();
    let mut sig_inflight = false;
    let mut known_sig: Vec<(u16, u16)> = Vec::new();
    let mut last_detected: Vec<String> = Vec::new();
    let mut last_sig_check = Instant::now() - Duration::from_secs(5);

    loop {
        let active_loop = prefs.enabled || preview_visible;
        let first = if active_loop {
            rx.recv_timeout(Duration::from_millis(33))
        } else if probe_inflight || sig_inflight {
            rx.recv_timeout(Duration::from_millis(200))
        } else {
            rx.recv().map_err(|_| RecvTimeoutError::Disconnected)
        };
        let mut disconnect_backend = false;
        let mut quit = false;

        let apply_cmd = |cmd: Cmd,
                         prefs: &mut Prefs,
                         playback: &mut PlaybackSnap,
                         preview_visible: &mut bool,
                         disconnect_backend: &mut bool,
                         last_connect_try: &mut Instant,
                         quit: &mut bool| match cmd {
            Cmd::Prefs(next) => {
                let target_changed = next.backend != prefs.backend
                    || next.openrgb_addr != prefs.openrgb_addr
                    || (!next.enabled && prefs.enabled);
                if target_changed {
                    *disconnect_backend = true;
                }
                if next.enabled && !prefs.enabled {
                    *last_connect_try = Instant::now() - Duration::from_secs(10);
                }
                *prefs = next;
            }
            Cmd::Playback(next) => {
                *playback = next;
            }
            Cmd::PreviewVisible(vis) => {
                *preview_visible = vis;
            }
            Cmd::Reconnect => {
                *disconnect_backend = true;
                *last_connect_try = Instant::now() - Duration::from_secs(10);
            }
            Cmd::Shutdown => {
                *quit = true;
            }
        };

        match first {
            Ok(cmd) => apply_cmd(
                cmd,
                &mut prefs,
                &mut playback,
                &mut preview_visible,
                &mut disconnect_backend,
                &mut last_connect_try,
                &mut quit,
            ),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => quit = true,
        }
        while let Ok(cmd) = rx.try_recv() {
            apply_cmd(
                cmd,
                &mut prefs,
                &mut playback,
                &mut preview_visible,
                &mut disconnect_backend,
                &mut last_connect_try,
                &mut quit,
            );
        }

        if quit || stopped.load(Ordering::Acquire) {
            if let Some(mut b) = backend.take() {
                b.restore();
            }
            *status_slot.lock().unwrap() = Status::Off;
            return;
        }

        if disconnect_backend {
            probe_gen = probe_gen.wrapping_add(1);
            if let Some(mut b) = backend.take() {
                b.restore();
            }
            restored_on_pause = false;
        }

        // Забираем результат фонового поиска клавиатуры, если он уже завершился.
        while let Ok((gen, found, detected)) = probe_rx.try_recv() {
            probe_inflight = false;
            last_detected = detected;
            if gen == probe_gen && prefs.enabled && prefs.backend != BackendKind::PreviewOnly && backend.is_none() {
                if let Some(b) = found {
                    let (device, leds) = b.summary();
                    *status_slot.lock().unwrap() = Status::Connected {
                        backend: b.label(),
                        device,
                        leds,
                    };
                    backend = Some(b);
                    restored_on_pause = false;
                }
            } else if let Some(mut b) = found {
                b.restore();
            }
        }

        // Отслеживаем подключение / отключение USB-клавиатур в фоне, не блокируя 30 FPS цикл.
        while let Ok((new_sig, detected)) = sig_rx.try_recv() {
            sig_inflight = false;
            last_detected = detected;
            let sig_changed = new_sig != known_sig;
            known_sig = new_sig;
            if let Some(ref mut b) = backend {
                let alive = if sig_changed || matches!(b, ActiveBackend::OpenRgb(_)) {
                    b.is_alive()
                } else {
                    true
                };
                if !alive {
                    b.restore();
                    backend = None;
                    restored_on_pause = false;
                    last_connect_try = Instant::now() - Duration::from_secs(10);
                }
            } else if sig_changed {
                last_connect_try = Instant::now() - Duration::from_secs(10);
            }
        }

        if prefs.enabled
            && prefs.backend != BackendKind::PreviewOnly
            && !sig_inflight
            && last_sig_check.elapsed() >= Duration::from_millis(1500)
        {
            last_sig_check = Instant::now();
            sig_inflight = true;
            let stx = sig_tx.clone();
            std::thread::spawn(move || {
                let _ = stx.send((hid::keyboard_signature(), detected_keyboard_names()));
            });
        }

        let now = Instant::now();
        let dt = now.duration_since(last_tick).as_secs_f32().clamp(0.005, 0.2);
        last_tick = now;

        // Подключение / переподключение в отдельном потоке, не блокируя 30 FPS цикл.
        if !prefs.enabled {
            *status_slot.lock().unwrap() = Status::Off;
        } else if prefs.backend == BackendKind::PreviewOnly {
            if let Some(mut b) = backend.take() {
                b.restore();
            }
            *status_slot.lock().unwrap() = Status::PreviewOnly;
        } else if backend.is_none() {
            *status_slot.lock().unwrap() = Status::Searching {
                target: prefs.backend.label(),
                detected: last_detected.clone(),
            };
            if !probe_inflight && last_connect_try.elapsed() >= Duration::from_millis(2500) {
                last_connect_try = Instant::now();
                probe_inflight = true;
                let kind = prefs.backend;
                let addr = prefs.openrgb_addr.clone();
                let ptx = probe_tx.clone();
                let gen = probe_gen;
                std::thread::spawn(move || {
                    let res = try_connect(kind, &addr);
                    let detected = detected_keyboard_names();
                    let _ = ptx.send((gen, res, detected));
                });
            }
        }

        if !prefs.enabled && !preview_visible {
            continue;
        }

        let mut spec_arr = [0.0f32; SPECTRUM_BANDS];
        if let Some(spec) = &spectrum {
            for (dst, src) in spec_arr.iter_mut().zip(spec.iter()) {
                *dst = f32::from_bits(src.load(Ordering::Relaxed));
            }
        }

        let interp_pos = if playback.playing {
            playback.position_secs + playback.position_at.elapsed().as_secs_f32()
        } else {
            playback.position_secs
        };

        engine.step(
            dt,
            &spec_arr,
            playback.gain,
            playback.playing,
            &prefs,
            playback.lyrics.as_deref(),
            interp_pos,
        );

        if preview_visible {
            let mut preview_prefs = prefs.clone();
            preview_prefs.enabled = true;
            engine.render(
                &preview_points,
                &mut preview_buf,
                &preview_prefs,
                playback.cover,
                playback.accent,
            );
            *preview_colors.lock().unwrap() = preview_buf.clone();
            *active_line.lock().unwrap() = engine.active_line().map(str::to_string);
        }

        if !prefs.enabled {
            continue;
        }

        if !playback.playing && prefs.pause_restore {
            let since = *paused_since.get_or_insert(now);
            if since.elapsed() >= Duration::from_millis(450) && !restored_on_pause {
                if let Some(b) = &mut backend {
                    b.restore();
                }
                restored_on_pause = true;
            } else if let Some(b) = &mut backend {
                if !restored_on_pause {
                    if b.apply(&engine, &prefs, playback.cover, playback.accent).is_err() {
                        backend = None;
                    }
                } else {
                    b.heartbeat();
                }
            }
            continue;
        }

        paused_since = None;
        if restored_on_pause {
            if let Some(b) = &mut backend {
                b.resume();
            }
            restored_on_pause = false;
        }

        if let Some(b) = &mut backend {
            if b.apply(&engine, &prefs, playback.cover, playback.accent).is_err() {
                backend = None;
                *status_slot.lock().unwrap() = Status::Searching {
                    target: prefs.backend.label(),
                    detected: last_detected.clone(),
                };
            }
        }
    }
}

static WATCHDOG_SPAWNED: AtomicBool = AtomicBool::new(false);

pub fn restore_from_backup() -> bool {
    chilkey::restore_from_backup() | qmk::restore_from_backup()
}

pub(crate) fn ensure_watchdog() {
    if WATCHDOG_SPAWNED.swap(true, Ordering::AcqRel) {
        return;
    }
    let Ok(exe) = std::env::current_exe() else { return };
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
    let _ = std::process::Command::new(exe)
        .arg("--keyboard-watchdog")
        .arg(std::process::id().to_string())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
}

pub fn run_watchdog(parent_pid: u32) {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, WaitForSingleObject, INFINITE, PROCESS_SYNCHRONIZE,
    };
    unsafe {
        let handle = OpenProcess(PROCESS_SYNCHRONIZE, 0, parent_pid);
        if !handle.is_null() {
            WaitForSingleObject(handle, INFINITE);
            CloseHandle(handle);
        }
    }
    // Даём Windows освободить HID-дескрипторы упавшего процесса, затем восстанавливаем подсветку.
    std::thread::sleep(Duration::from_millis(80));
    restore_from_backup();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefs_json_roundtrip() {
        let orig = Prefs {
            enabled: true,
            backend: BackendKind::OpenRgb,
            mode: Mode::LyricsLetters,
            palette: Palette::Spectrum,
            backdrop: Backdrop::Aurora,
            brightness: 0.72,
            sensitivity: 1.4,
            smoothness: 0.3,
            background_glow: 0.32,
            pause_restore: false,
            openrgb_addr: "127.0.0.1:7777".into(),
        };
        let parsed = parse(&serialize(&orig));
        assert_eq!(parsed, orig);
    }
}
