//! Темы Tune: свой вид поверх обычного — палитра, фон окна, стекло и эффекты.
//!
//! Видео темы Aquarium (20 МБ) в программу не вшито: при первом включении копируется
//! из папки Tune Client или скачивается из репозитория тем. Пока видео нет или живой фон
//! выключен, на фоне стоит первый кадр — он вшит, как и фоны остальных тем.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use iced::widget::image;
use iced::Color;

use crate::settings::Skin;
use crate::video::{Particles, StaticFrame};

const VIDEO_URL: &str = "https://raw.githubusercontent.com/tune-music/next-music-themes/main/themes/Aquarium/assets/bg.mp4";
/// Короче — файл недокачан.
const VIDEO_MIN: u64 = 1024 * 1024;
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(600);

const AQUARIUM_BYTES: &[u8] = include_bytes!("../assets/aquarium-poster.jpg");
const FREEZE_BYTES: &[u8] = include_bytes!("../assets/themes/everything-will-freeze.jpg");
const AERO_BYTES: &[u8] = include_bytes!("../assets/themes/frutiger-aero.jpg");
const KOKOU_BYTES: &[u8] = include_bytes!("../assets/themes/kokou-no-sousei.jpg");
const KNIGHTS_BYTES: &[u8] = include_bytes!("../assets/themes/night-of-knights.jpg");
const KNIGHTS_EYES_BYTES: &[u8] = include_bytes!("../assets/themes/night-of-knights-eyes.png");

/// Характеристики темы для фона, стекла и карточки в «Кастомизации».
#[derive(Clone, Copy, Debug)]
pub struct Spec {
    pub about: &'static str,
    pub focus: (f32, f32),
    pub saturation: f32,
    pub contrast: f32,
    pub vignette_center: (f32, f32),
    pub vignette_edge: f32,
    pub dim_color: Color,
    pub panel_color: Color,
    pub panel_preview_alpha: f32,
    pub glass_glow: [f32; 3],
    pub aero_sheen: f32,
    pub particles: Particles,
    pub eyes_reactive: bool,
    pub has_live_video: bool,
    pub particles_label: &'static str,
    pub particles_about: &'static str,
}

pub fn spec(skin: Skin) -> Spec {
    match skin {
        Skin::Standard => Spec {
            about: "Как в Яндекс Музыке: тёмная, светлая или как в системе",
            focus: (0.5, 0.5),
            saturation: 1.0,
            contrast: 1.0,
            vignette_center: (0.5, 0.5),
            vignette_edge: 0.0,
            dim_color: Color::BLACK,
            panel_color: Color::BLACK,
            panel_preview_alpha: 1.0,
            glass_glow: [1.0, 1.0, 1.0],
            aero_sheen: 0.0,
            particles: Particles::None,
            eyes_reactive: false,
            has_live_video: false,
            particles_label: "",
            particles_about: "",
        },
        Skin::Aquarium => Spec {
            about: "Живой аквариум с обложки sqwore, бирюзовое стекло и пузыри",
            focus: (0.4, 0.5),
            saturation: 0.8,
            contrast: 1.05,
            vignette_center: (0.45, 0.35),
            vignette_edge: 0.35,
            dim_color: Color::from_rgb8(3, 30, 40),
            panel_color: Color::from_rgb8(6, 46, 58),
            panel_preview_alpha: 0.55,
            glass_glow: [0.55, 0.97, 0.91],
            aero_sheen: 0.0,
            particles: Particles::Bubbles { color: [0.63, 1.0, 0.94], count: 14.0 },
            eyes_reactive: false,
            has_live_video: true,
            particles_label: "Пузыри",
            particles_about: "Медленно поднимаются по фону",
        },
        Skin::EverythingWillFreeze => Spec {
            about: "Чёрно-белый монохром с матовым стеклом и строгим контрастом",
            focus: (0.5, 0.42),
            saturation: 0.0,
            contrast: 1.12,
            vignette_center: (0.5, 0.42),
            vignette_edge: 0.42,
            dim_color: Color::from_rgb8(8, 8, 8),
            panel_color: Color::from_rgb8(10, 10, 10),
            panel_preview_alpha: 0.72,
            glass_glow: [0.92, 0.92, 0.92],
            aero_sheen: 0.0,
            particles: Particles::None,
            eyes_reactive: false,
            has_live_video: false,
            particles_label: "",
            particles_about: "",
        },
        Skin::FrutigerAero => Spec {
            about: "Голубое небо, зелёные холмы, глянец Windows 7 и воздушные пузыри",
            focus: (0.72, 0.85),
            saturation: 1.1,
            contrast: 1.02,
            vignette_center: (0.7, 0.2),
            vignette_edge: 0.18,
            dim_color: Color::from_rgb8(6, 48, 96),
            panel_color: Color::from_rgb8(12, 70, 130),
            panel_preview_alpha: 0.34,
            glass_glow: [0.49, 0.83, 1.0],
            aero_sheen: 1.0,
            particles: Particles::Bubbles { color: [0.63, 0.88, 1.0], count: 14.0 },
            eyes_reactive: false,
            has_live_video: false,
            particles_label: "Пузыри",
            particles_about: "Медленно поднимаются по небу Aero",
        },
        Skin::KokouNoSousei => Spec {
            about: "Холодное кристальное стекло, дымка и прозрачные панели",
            focus: (0.5, 0.38),
            saturation: 0.95,
            contrast: 1.06,
            vignette_center: (0.5, 0.4),
            vignette_edge: 0.35,
            dim_color: Color::from_rgb8(11, 12, 17),
            panel_color: Color::from_rgb8(14, 17, 26),
            panel_preview_alpha: 0.42,
            glass_glow: [0.74, 0.80, 0.85],
            aero_sheen: 0.0,
            particles: Particles::None,
            eyes_reactive: false,
            has_live_video: false,
            particles_label: "",
            particles_about: "",
        },
        Skin::NightOfKnights => Spec {
            about: "Сакуя под луной: алые лепестки, стекло и глаза, горящие под музыку",
            focus: (0.75, 0.25),
            saturation: 1.05,
            contrast: 1.06,
            vignette_center: (0.7, 0.3),
            vignette_edge: 0.45,
            dim_color: Color::from_rgb8(4, 6, 18),
            panel_color: Color::from_rgb8(12, 18, 48),
            panel_preview_alpha: 0.46,
            glass_glow: [1.0, 0.30, 0.44],
            aero_sheen: 0.0,
            particles: Particles::Petals { count: 18.0 },
            eyes_reactive: true,
            has_live_video: false,
            particles_label: "Лепестки",
            particles_about: "Алые лепестки плавно падают по экрану",
        },
    }
}

pub fn video_path() -> PathBuf {
    crate::api::data_dir().join("themes").join("aquarium").join("bg.mp4")
}

/// Видео уже на диске.
pub fn video_ready() -> bool {
    fs::metadata(video_path()).is_ok_and(|meta| meta.len() >= VIDEO_MIN)
}

/// Кладёт видео темы на диск: из папки Tune Client или из сети. Блокирует: зовётся в фоне.
pub fn ensure_video() -> Result<PathBuf, String> {
    let path = video_path();
    if video_ready() {
        return Ok(path);
    }
    let dir = path.parent().ok_or("Нет папки темы")?;
    fs::create_dir_all(dir).map_err(|e| format!("Не удалось создать папку темы: {e}"))?;
    let part = path.with_extension("part");
    let client = std::env::var_os("APPDATA").map(|appdata| PathBuf::from(appdata).join("dev.tune.music").join("addons").join("Aquarium").join("assets").join("bg.mp4"));
    let copied = client.filter(|source| fs::metadata(source).is_ok_and(|meta| meta.len() >= VIDEO_MIN)).is_some_and(|source| fs::copy(source, &part).is_ok());
    if !copied {
        download(&part)?;
    }
    if fs::metadata(&part).map_or(0, |meta| meta.len()) < VIDEO_MIN {
        let _ = fs::remove_file(&part);
        return Err("Видео темы скачалось не целиком".to_string());
    }
    fs::rename(&part, &path).map_err(|e| format!("Не удалось сохранить видео темы: {e}"))?;
    Ok(path)
}

fn download(part: &std::path::Path) -> Result<(), String> {
    let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(DOWNLOAD_TIMEOUT)).build().into();
    let response = agent.get(VIDEO_URL).header("User-Agent", "TuneNative").call().map_err(|e| format!("Видео темы не скачалось: {e}"))?;
    let mut body = response.into_body();
    let mut reader = body.as_reader();
    let mut file = File::create(part).map_err(|e| e.to_string())?;
    let mut buffer = vec![0u8; 256 * 1024];
    loop {
        let n = reader.read(&mut buffer).map_err(|e| format!("Видео темы не скачалось: {e}"))?;
        if n == 0 {
            return Ok(());
        }
        file.write_all(&buffer[..n]).map_err(|e| e.to_string())?;
    }
}

/// Картинка темы для запасного фона.
pub fn poster(skin: Skin) -> Option<image::Handle> {
    static AQUARIUM: OnceLock<image::Handle> = OnceLock::new();
    static FREEZE: OnceLock<image::Handle> = OnceLock::new();
    static AERO: OnceLock<image::Handle> = OnceLock::new();
    static KOKOU: OnceLock<image::Handle> = OnceLock::new();
    static KNIGHTS: OnceLock<image::Handle> = OnceLock::new();
    match skin {
        Skin::Standard => None,
        Skin::Aquarium => Some(AQUARIUM.get_or_init(|| image::Handle::from_bytes(AQUARIUM_BYTES)).clone()),
        Skin::EverythingWillFreeze => Some(FREEZE.get_or_init(|| image::Handle::from_bytes(FREEZE_BYTES)).clone()),
        Skin::FrutigerAero => Some(AERO.get_or_init(|| image::Handle::from_bytes(AERO_BYTES)).clone()),
        Skin::KokouNoSousei => Some(KOKOU.get_or_init(|| image::Handle::from_bytes(KOKOU_BYTES)).clone()),
        Skin::NightOfKnights => Some(KNIGHTS.get_or_init(|| image::Handle::from_bytes(KNIGHTS_BYTES)).clone()),
    }
}

fn decode_preview(bytes: &[u8]) -> image::Handle {
    let img = ::image::load_from_memory(bytes).expect("встроенный фон темы читается");
    let small = img.resize(360, 360, ::image::imageops::FilterType::Triangle).to_rgba8();
    let (w, h) = small.dimensions();
    image::Handle::from_rgba(w, h, small.into_raw())
}

/// Уменьшенная миниатюра для карточек в «Кастомизации», чтобы не тратить видеопамять на полные фоны.
pub fn preview(skin: Skin) -> Option<image::Handle> {
    static AQUARIUM: OnceLock<image::Handle> = OnceLock::new();
    static FREEZE: OnceLock<image::Handle> = OnceLock::new();
    static AERO: OnceLock<image::Handle> = OnceLock::new();
    static KOKOU: OnceLock<image::Handle> = OnceLock::new();
    static KNIGHTS: OnceLock<image::Handle> = OnceLock::new();
    match skin {
        Skin::Standard => None,
        Skin::Aquarium => Some(AQUARIUM.get_or_init(|| decode_preview(AQUARIUM_BYTES)).clone()),
        Skin::EverythingWillFreeze => Some(FREEZE.get_or_init(|| decode_preview(FREEZE_BYTES)).clone()),
        Skin::FrutigerAero => Some(AERO.get_or_init(|| decode_preview(AERO_BYTES)).clone()),
        Skin::KokouNoSousei => Some(KOKOU.get_or_init(|| decode_preview(KOKOU_BYTES)).clone()),
        Skin::NightOfKnights => Some(KNIGHTS.get_or_init(|| decode_preview(KNIGHTS_BYTES)).clone()),
    }
}

fn decode_frame(bytes: &[u8], mask_bytes: Option<&[u8]>) -> Arc<StaticFrame> {
    let rgba = ::image::load_from_memory(bytes).expect("встроенный фон темы читается").to_rgba8();
    let (width, height) = rgba.dimensions();
    let mut pixels = rgba.into_raw();
    if let Some(mask) = mask_bytes {
        let mask_rgba = ::image::load_from_memory(mask).expect("маска глаз темы читается").to_rgba8();
        if mask_rgba.dimensions() == (width, height) {
            let mask_raw = mask_rgba.into_raw();
            for (dst, src) in pixels.chunks_exact_mut(4).zip(mask_raw.chunks_exact(4)) {
                dst[3] = src[3];
            }
        }
    } else {
        for px in pixels.chunks_exact_mut(4) {
            px[3] = 0;
        }
    }
    Arc::new(StaticFrame { width, height, pixels })
}

/// Раскодированный кадр темы для шейдера (фон и размытие/преломление стекла).
pub fn backdrop_frame(skin: Skin) -> Option<Arc<StaticFrame>> {
    static AQUARIUM: OnceLock<Arc<StaticFrame>> = OnceLock::new();
    static FREEZE: OnceLock<Arc<StaticFrame>> = OnceLock::new();
    static AERO: OnceLock<Arc<StaticFrame>> = OnceLock::new();
    static KOKOU: OnceLock<Arc<StaticFrame>> = OnceLock::new();
    static KNIGHTS: OnceLock<Arc<StaticFrame>> = OnceLock::new();
    match skin {
        Skin::Standard => None,
        Skin::Aquarium => Some(AQUARIUM.get_or_init(|| decode_frame(AQUARIUM_BYTES, None)).clone()),
        Skin::EverythingWillFreeze => Some(FREEZE.get_or_init(|| decode_frame(FREEZE_BYTES, None)).clone()),
        Skin::FrutigerAero => Some(AERO.get_or_init(|| decode_frame(AERO_BYTES, None)).clone()),
        Skin::KokouNoSousei => Some(KOKOU.get_or_init(|| decode_frame(KOKOU_BYTES, None)).clone()),
        Skin::NightOfKnights => Some(KNIGHTS.get_or_init(|| decode_frame(KNIGHTS_BYTES, Some(KNIGHTS_EYES_BYTES))).clone()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_theme_assets_decode_and_knights_has_eyes_mask() {
        assert!(poster(Skin::Standard).is_none());
        assert!(preview(Skin::Standard).is_none());
        assert!(backdrop_frame(Skin::Standard).is_none());
        for skin in Skin::ALL.into_iter().filter(|s| s.has_backdrop()) {
            assert!(poster(skin).is_some(), "missing poster for {skin:?}");
            assert!(preview(skin).is_some(), "missing preview for {skin:?}");
            let frame = backdrop_frame(skin).expect("missing backdrop frame");
            assert!(frame.width > 0 && frame.height > 0);
            assert_eq!(frame.pixels.len(), (frame.width * frame.height * 4) as usize);
        }
        let knights = backdrop_frame(Skin::NightOfKnights).unwrap();
        let eye_pixels = knights.pixels.chunks_exact(4).filter(|px| px[3] > 10).count();
        assert!(eye_pixels > 500, "expected eye mask alpha pixels, got {eye_pixels}");
    }
}
