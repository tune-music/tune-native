//! Универсальный прямой USB HID драйвер для клавиатур на прошивке QMK / VIA / Vial
//! (`UsagePage 0xFF60, Usage 0x0061`, 32-байтные Raw HID отчёты).
//! Поддерживает поклавишный протокол SignalRGB-QMK (`0x22..0x27`) и стандартный VIA RGB Matrix / RGBLight (`0x07`/`0x08`).

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::api;
use crate::keylight::effects::{Engine, LedPoint, Rgb};
use crate::keylight::hid::{connected_keyboards, is_mouse_device, open_matching, HidHandle};
use crate::keylight::Prefs;

const QMK_RAW_USAGE_PAGE: u16 = 0xFF60;
const QMK_RAW_USAGE: u16 = 0x0061;

// Стандартные команды VIA / Vial.
const CMD_GET_PROTOCOL_VERSION: u8 = 0x01;
const CMD_CUSTOM_SET_VALUE: u8 = 0x07;
const CMD_CUSTOM_GET_VALUE: u8 = 0x08;
const CH_RGBLIGHT: u8 = 0x02;
const CH_RGB_MATRIX: u8 = 0x03;
const VAL_BRIGHTNESS: u8 = 0x01;
const VAL_EFFECT: u8 = 0x02;
const VAL_COLOR: u8 = 0x04;
const SOLID_COLOR_EFFECT: u8 = 1;

// Расширение SignalRGB для QMK (поклавишный поток).
const CMD_SRGB_PROTOCOL_VERSION: u8 = 0x22;
const CMD_SRGB_STREAM_LEDS: u8 = 0x24;
const CMD_SRGB_EFFECT_ENABLE: u8 = 0x25;
const CMD_SRGB_EFFECT_DISABLE: u8 = 0x26;
const CMD_SRGB_GET_TOTAL_LEDS: u8 = 0x27;
const SRGB_LEDS_PER_PACKET: usize = 9; // (32 - 3) / 3 = 9

pub fn pack_cmd32(bytes: &[u8]) -> [u8; 32] {
    let mut pkt = [0u8; 32];
    let n = bytes.len().min(32);
    pkt[..n].copy_from_slice(&bytes[..n]);
    pkt
}

pub fn pack_via_get(channel: u8, value_id: u8) -> [u8; 32] {
    pack_cmd32(&[CMD_CUSTOM_GET_VALUE, channel, value_id])
}

pub fn pack_via_set(channel: u8, value_id: u8, data: &[u8]) -> [u8; 32] {
    let mut pkt = [0u8; 32];
    pkt[0] = CMD_CUSTOM_SET_VALUE;
    pkt[1] = channel;
    pkt[2] = value_id;
    let n = data.len().min(29);
    pkt[3..3 + n].copy_from_slice(&data[..n]);
    pkt
}

pub fn pack_srgb_stream_chunk(start_idx: u8, leds: &[Rgb]) -> [u8; 32] {
    let mut pkt = [0u8; 32];
    let count = leds.len().min(SRGB_LEDS_PER_PACKET);
    pkt[0] = CMD_SRGB_STREAM_LEDS;
    pkt[1] = start_idx;
    pkt[2] = count as u8;
    for (i, rgb) in leds.iter().take(count).enumerate() {
        let off = 3 + i * 3;
        pkt[off] = rgb.r;
        pkt[off + 1] = rgb.g;
        pkt[off + 2] = rgb.b;
    }
    pkt
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct QmkBackup {
    vid: u16,
    pid: u16,
    channel: u8,
    brightness: u8,
    effect: u8,
    hue: u8,
    sat: u8,
}

fn backup_path() -> PathBuf {
    api::data_dir().join("keyboard_backup_qmk.json")
}

fn serialize_backup(b: &QmkBackup) -> Value {
    json!({
        "vid": b.vid,
        "pid": b.pid,
        "channel": b.channel,
        "brightness": b.brightness,
        "effect": b.effect,
        "hue": b.hue,
        "sat": b.sat,
    })
}

fn parse_backup(v: &Value) -> Option<QmkBackup> {
    Some(QmkBackup {
        vid: u16::try_from(v["vid"].as_u64()?).ok()?,
        pid: u16::try_from(v["pid"].as_u64()?).ok()?,
        channel: u8::try_from(v["channel"].as_u64()?).ok()?,
        brightness: u8::try_from(v["brightness"].as_u64()?).ok()?,
        effect: u8::try_from(v["effect"].as_u64()?).ok()?,
        hue: u8::try_from(v["hue"].as_u64()?).ok()?,
        sat: u8::try_from(v["sat"].as_u64()?).ok()?,
    })
}

fn load_backup() -> Option<QmkBackup> {
    let bytes = fs::read(backup_path()).ok()?;
    let val: Value = serde_json::from_slice(&bytes).ok()?;
    parse_backup(&val)
}

fn save_backup(b: &QmkBackup) {
    let _ = fs::write(backup_path(), serialize_backup(b).to_string());
}

fn clear_backup() {
    let _ = fs::remove_file(backup_path());
}

fn raw_exchange(hid: &HidHandle, pkt: &[u8; 32], timeout_ms: u32) -> Result<Vec<u8>, String> {
    hid.write_report(0, pkt)?;
    hid.read_report(timeout_ms)
}

enum Protocol {
    SignalRgb {
        total_leds: usize,
        points: Vec<LedPoint>,
        scratch: Vec<Rgb>,
        last_sent: Vec<Rgb>,
    },
    ViaZone {
        channel: u8,
        sample_points: Vec<LedPoint>,
        sample_buf: Vec<Rgb>,
        orig_brightness: u8,
        orig_effect: u8,
        orig_hue: u8,
        orig_sat: u8,
        last_hs: Option<(u8, u8)>,
        last_val: Option<u8>,
    },
}

pub struct Client {
    hid: HidHandle,
    vid: u16,
    pid: u16,
    name: String,
    proto: Protocol,
    active: bool,
    last_write: Instant,
}

fn probe_signalrgb(hid: &HidHandle) -> Option<usize> {
    let resp = raw_exchange(hid, &pack_cmd32(&[CMD_SRGB_PROTOCOL_VERSION]), 200).ok()?;
    if resp.len() < 4 || resp[0] != CMD_SRGB_PROTOCOL_VERSION || (resp[1] == 0 && resp[2] == 0) {
        return None;
    }
    let total_resp = raw_exchange(hid, &pack_cmd32(&[CMD_SRGB_GET_TOTAL_LEDS]), 200).ok()?;
    if total_resp.len() < 2 || total_resp[0] != CMD_SRGB_GET_TOTAL_LEDS {
        return None;
    }
    let total = total_resp[1] as usize;
    (total > 0).then_some(total)
}

fn read_via_channel(hid: &HidHandle, ch: u8) -> Option<(u8, u8, u8, u8)> {
    let br = raw_exchange(hid, &pack_via_get(ch, VAL_BRIGHTNESS), 200).ok()?;
    if br.len() < 4 || br[0] != CMD_CUSTOM_GET_VALUE || br[1] != ch || br[2] != VAL_BRIGHTNESS {
        return None;
    }
    let ef = raw_exchange(hid, &pack_via_get(ch, VAL_EFFECT), 200).ok()?;
    if ef.len() < 4 || ef[0] != CMD_CUSTOM_GET_VALUE || ef[1] != ch || ef[2] != VAL_EFFECT {
        return None;
    }
    let cl = raw_exchange(hid, &pack_via_get(ch, VAL_COLOR), 200).ok()?;
    if cl.len() < 5 || cl[0] != CMD_CUSTOM_GET_VALUE || cl[1] != ch || cl[2] != VAL_COLOR {
        return None;
    }
    Some((br[3], ef[3], cl[3], cl[4]))
}

fn probe_via(hid: &HidHandle) -> Option<(u8, u8, u8, u8, u8)> {
    let ver = raw_exchange(hid, &pack_cmd32(&[CMD_GET_PROTOCOL_VERSION]), 200).ok()?;
    if ver.len() < 3 || ver[0] != CMD_GET_PROTOCOL_VERSION {
        return None;
    }
    let proto_ver = u16::from_be_bytes([ver[1], ver[2]]);
    if !(7..=20).contains(&proto_ver) {
        return None;
    }
    for ch in [CH_RGB_MATRIX, CH_RGBLIGHT] {
        if let Some((b, e, h, s)) = read_via_channel(hid, ch) {
            return Some((ch, b, e, h, s));
        }
    }
    None
}

fn restore_via_with_hid(hid: &HidHandle, ch: u8, effect: u8, hue: u8, sat: u8, brightness: u8) -> bool {
    let ok_eff = hid
        .write_report(0, &pack_via_set(ch, VAL_EFFECT, &[effect]))
        .is_ok();
    let ok_col = hid
        .write_report(0, &pack_via_set(ch, VAL_COLOR, &[hue, sat]))
        .is_ok();
    let ok_bri = hid
        .write_report(0, &pack_via_set(ch, VAL_BRIGHTNESS, &[brightness]))
        .is_ok();
    ok_eff && ok_col && ok_bri
}

/// Восстанавливает исходную подсветку QMK/VIA из сохранённого на диске бэкапа после аварийного завершения.
pub fn restore_from_backup() -> bool {
    let Some(b) = load_backup() else {
        return false;
    };
    let matches = open_matching(|info| {
        info.vid == b.vid
            && info.pid == b.pid
            && info.usage_page == QMK_RAW_USAGE_PAGE
            && info.usage == QMK_RAW_USAGE
            && info.in_len >= 32
            && info.out_len >= 32
    });
    for (hid, _) in matches {
        if restore_via_with_hid(&hid, b.channel, b.effect, b.hue, b.sat, b.brightness) {
            clear_backup();
            return true;
        }
    }
    false
}

impl Client {
    pub fn connect() -> Result<Self, String> {
        let candidates = open_matching(|info| {
            info.usage_page == QMK_RAW_USAGE_PAGE
                && info.usage == QMK_RAW_USAGE
                && info.in_len >= 32
                && info.out_len >= 32
        });

        for (hid, info) in candidates {
            if is_mouse_device(info.vid, info.pid) {
                continue;
            }
            let name = if info.name.is_empty() {
                "QMK Keyboard".to_string()
            } else {
                info.name.clone()
            };

            // 1. Сначала пробуем поклавишный протокол SignalRGB-QMK.
            if let Some(total_leds) = probe_signalrgb(&hid) {
                if hid
                    .write_report(0, &pack_cmd32(&[CMD_SRGB_EFFECT_ENABLE]))
                    .is_ok()
                {
                    let cols = total_leds.div_ceil(6).max(1);
                    let mut points = Vec::with_capacity(total_leds);
                    for i in 0..total_leds {
                        let r = i / cols;
                        let c = i % cols;
                        let x = if cols > 1 {
                            c as f32 / (cols - 1) as f32
                        } else {
                            0.5
                        };
                        let y = (1.0 - (r as f32 / 5.0)).clamp(0.0, 1.0);
                        points.push(LedPoint { x, y, key: None });
                    }
                    return Ok(Self {
                        hid,
                        vid: info.vid,
                        pid: info.pid,
                        name,
                        proto: Protocol::SignalRgb {
                            total_leds,
                            points,
                            scratch: vec![Rgb::BLACK; total_leds],
                            last_sent: Vec::new(),
                        },
                        active: true,
                        last_write: Instant::now() - Duration::from_secs(1),
                    });
                }
            }

            // 2. Затем пробуем стандартный VIA/Vial RGB Matrix или RGBLight (динамический цвет в RAM без EEPROM).
            if let Some((ch, bri, eff, hue, sat)) = probe_via(&hid) {
                let backup = load_backup()
                    .filter(|b| b.vid == info.vid && b.pid == info.pid && b.channel == ch)
                    .unwrap_or(QmkBackup {
                        vid: info.vid,
                        pid: info.pid,
                        channel: ch,
                        brightness: bri,
                        effect: eff,
                        hue,
                        sat,
                    });
                save_backup(&backup);
                crate::keylight::ensure_watchdog();

                if hid
                    .write_report(0, &pack_via_set(ch, VAL_EFFECT, &[SOLID_COLOR_EFFECT]))
                    .is_ok()
                {
                    let sample_points: Vec<LedPoint> = (0..12)
                        .map(|i| LedPoint {
                            x: i as f32 / 11.0,
                            y: 0.25,
                            key: None,
                        })
                        .collect();
                    let sample_buf = vec![Rgb::BLACK; sample_points.len()];
                    return Ok(Self {
                        hid,
                        vid: info.vid,
                        pid: info.pid,
                        name,
                        proto: Protocol::ViaZone {
                            channel: ch,
                            sample_points,
                            sample_buf,
                            orig_brightness: backup.brightness,
                            orig_effect: backup.effect,
                            orig_hue: backup.hue,
                            orig_sat: backup.sat,
                            last_hs: None,
                            last_val: None,
                        },
                        active: true,
                        last_write: Instant::now() - Duration::from_secs(1),
                    });
                }
            }
        }

        Err("QMK/VIA клавиатура не найдена".into())
    }

    pub fn is_alive(&self) -> bool {
        connected_keyboards()
            .iter()
            .any(|k| k.vid == self.vid && k.pid == self.pid)
    }

    pub fn device_summary(&self) -> (String, usize) {
        let count = match &self.proto {
            Protocol::SignalRgb { total_leds, .. } => *total_leds,
            Protocol::ViaZone { .. } => 1,
        };
        (self.name.clone(), count)
    }

    pub fn apply(&mut self, engine: &Engine, prefs: &Prefs, cover: Rgb, accent: Rgb) -> Result<(), String> {
        match &mut self.proto {
            Protocol::SignalRgb {
                points,
                scratch,
                last_sent,
                ..
            } => {
                if self.last_write.elapsed() < Duration::from_millis(30) {
                    return Ok(());
                }
                engine.render(points, scratch, prefs, cover, accent);
                if scratch == last_sent {
                    return Ok(());
                }
                for (chunk_idx, chunk) in scratch.chunks(SRGB_LEDS_PER_PACKET).enumerate() {
                    if chunk_idx > 0 {
                        std::thread::sleep(Duration::from_micros(500));
                    }
                    let start = (chunk_idx * SRGB_LEDS_PER_PACKET) as u8;
                    self.hid.write_report(0, &pack_srgb_stream_chunk(start, chunk))?;
                }
                if last_sent.len() != scratch.len() {
                    *last_sent = scratch.clone();
                } else {
                    last_sent.copy_from_slice(scratch);
                }
                self.last_write = Instant::now();
                Ok(())
            }
            Protocol::ViaZone {
                channel,
                sample_points,
                sample_buf,
                last_hs,
                last_val,
                ..
            } => {
                if self.last_write.elapsed() < Duration::from_millis(25) {
                    return Ok(());
                }
                engine.render(sample_points, sample_buf, prefs, cover, accent);
                let chosen = sample_buf
                    .iter()
                    .copied()
                    .max_by_key(|c| (c.r as u32) * 30 + (c.g as u32) * 59 + (c.b as u32) * 11)
                    .unwrap_or(Rgb::BLACK);
                let (h, s, v) = chosen.to_hsv();
                let hue = (h * 255.0).round().clamp(0.0, 255.0) as u8;
                let sat = (s * 255.0).round().clamp(0.0, 255.0) as u8;
                let val = (v * 255.0).round().clamp(0.0, 255.0) as u8;

                let hs_changed = last_hs.is_none_or(|(lh, ls)| lh.abs_diff(hue) > 1 || ls.abs_diff(sat) > 2);
                if hs_changed && val > 2 {
                    self.hid
                        .write_report(0, &pack_via_set(*channel, VAL_COLOR, &[hue, sat]))?;
                    *last_hs = Some((hue, sat));
                }
                let val_changed = last_val.is_none_or(|lv| lv.abs_diff(val) > 1 || (val == 0 && lv != 0));
                if val_changed {
                    self.hid
                        .write_report(0, &pack_via_set(*channel, VAL_BRIGHTNESS, &[val]))?;
                    *last_val = Some(val);
                }
                self.last_write = Instant::now();
                Ok(())
            }
        }
    }

    pub fn resume(&mut self) {
        match &mut self.proto {
            Protocol::SignalRgb { last_sent, .. } => {
                let _ = self.hid.write_report(0, &pack_cmd32(&[CMD_SRGB_EFFECT_ENABLE]));
                last_sent.clear();
            }
            Protocol::ViaZone {
                channel,
                orig_brightness,
                orig_effect,
                orig_hue,
                orig_sat,
                last_hs,
                last_val,
                ..
            } => {
                save_backup(&QmkBackup {
                    vid: self.vid,
                    pid: self.pid,
                    channel: *channel,
                    brightness: *orig_brightness,
                    effect: *orig_effect,
                    hue: *orig_hue,
                    sat: *orig_sat,
                });
                crate::keylight::ensure_watchdog();
                let _ = self
                    .hid
                    .write_report(0, &pack_via_set(*channel, VAL_EFFECT, &[SOLID_COLOR_EFFECT]));
                *last_hs = None;
                *last_val = None;
            }
        }
        self.active = true;
    }

    pub fn restore(&mut self) {
        if !self.active {
            return;
        }
        match &mut self.proto {
            Protocol::SignalRgb { last_sent, .. } => {
                let _ = self.hid.write_report(0, &pack_cmd32(&[CMD_SRGB_EFFECT_DISABLE]));
                last_sent.clear();
            }
            Protocol::ViaZone {
                channel,
                orig_brightness,
                orig_effect,
                orig_hue,
                orig_sat,
                last_hs,
                last_val,
                ..
            } => {
                if restore_via_with_hid(
                    &self.hid,
                    *channel,
                    *orig_effect,
                    *orig_hue,
                    *orig_sat,
                    *orig_brightness,
                ) {
                    clear_backup();
                }
                *last_hs = None;
                *last_val = None;
            }
        }
        self.active = false;
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.restore();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packs_srgb_stream_chunks() {
        let leds = [
            Rgb::new(255, 10, 20),
            Rgb::new(0, 128, 255),
            Rgb::new(1, 2, 3),
        ];
        let pkt = pack_srgb_stream_chunk(9, &leds);
        assert_eq!(pkt[0], CMD_SRGB_STREAM_LEDS);
        assert_eq!(pkt[1], 9);
        assert_eq!(pkt[2], 3);
        assert_eq!(&pkt[3..12], &[255, 10, 20, 0, 128, 255, 1, 2, 3]);
        assert!(pkt[12..].iter().all(|&b| b == 0));
    }

    #[test]
    fn packs_via_get_and_set_commands() {
        let g = pack_via_get(CH_RGB_MATRIX, VAL_COLOR);
        assert_eq!(&g[..4], &[CMD_CUSTOM_GET_VALUE, CH_RGB_MATRIX, VAL_COLOR, 0]);
        let s = pack_via_set(CH_RGB_MATRIX, VAL_COLOR, &[120, 240]);
        assert_eq!(&s[..6], &[CMD_CUSTOM_SET_VALUE, CH_RGB_MATRIX, VAL_COLOR, 120, 240, 0]);
    }

    #[test]
    fn qmk_backup_json_roundtrip() {
        let orig = QmkBackup {
            vid: 0x3434,
            pid: 0x0361,
            channel: CH_RGB_MATRIX,
            brightness: 180,
            effect: 5,
            hue: 42,
            sat: 255,
        };
        let parsed = parse_backup(&serialize_backup(&orig)).unwrap();
        assert_eq!(parsed, orig);
    }
}
