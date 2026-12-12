//! Прямой USB HID драйвер для клавиатур Chilkey (Slice75 HE, Slice68 HE и др.)
//! по протоколу KB2 (`UsagePage 0xFFA0, Usage 0x0001`, 64-байтные пакеты с заголовком `0x5C`).

use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::api;
use crate::keylight::effects::{Engine, LedPoint, Rgb};
use crate::keylight::hid::{connected_keyboards, open_matching, HidHandle};
use crate::keylight::layout::hid_usage_to_key;
use crate::keylight::Prefs;

const HEAD: u8 = 0x5C;
const CMD_PRGB: u8 = 24;
const CMD_KRGB: u8 = 42;
const CMD_DEFKEY: u8 = 43;

const CUSTOM_LIGHT_MODE: u8 = 21;
const TARGET_USAGE_PAGE: u16 = 0xFFA0;
const TARGET_USAGE: u16 = 0x0001;

const SUPPORTED_DEVICES: [(u16, u16); 4] = [
    (0x1CA3, 0x0701), // Chilkey Slice75 HE
    (0x1CA5, 0x0701),
    (0x1CA3, 0x0D01),
    (0x1CA3, 0x0703), // Chilkey Slice68 HE
];

/// Контрольная сумма пакета KB2: `(53 + pkt[0] + pkt[1] + pkt[2] + pkt[len + 3]) & 0xFF`.
pub fn checksum(pkt: &[u8; 64]) -> u8 {
    let len = pkt[1] as usize;
    let mut sum: u32 = 53 + pkt[0] as u32 + pkt[1] as u32 + pkt[2] as u32;
    if len > 0 && len <= 60 {
        sum += pkt[len + 3] as u32;
    }
    (sum & 0xFF) as u8
}

pub fn pack_defkey(row_a: u8, row_b: u8) -> [u8; 64] {
    let mut pkt = [0u8; 64];
    pkt[0] = HEAD;
    pkt[1] = 3;
    pkt[2] = CMD_DEFKEY;
    pkt[4] = 0;
    pkt[5] = row_a;
    pkt[6] = row_b;
    pkt[3] = checksum(&pkt);
    pkt
}

pub fn pack_prgb_read() -> [u8; 64] {
    let mut pkt = [0u8; 64];
    pkt[0] = HEAD;
    pkt[1] = 43;
    pkt[2] = CMD_PRGB;
    pkt[4] = 0;
    for slot in 0..7 {
        pkt[9 + slot * 4 + 3] = 255;
    }
    pkt[3] = checksum(&pkt);
    pkt
}

pub fn pack_prgb_write(payload: &[u8; 43]) -> [u8; 64] {
    let mut pkt = [0u8; 64];
    pkt[0] = HEAD;
    pkt[1] = 43;
    pkt[2] = CMD_PRGB;
    pkt[4..47].copy_from_slice(payload);
    pkt[4] = 1;
    pkt[3] = checksum(&pkt);
    pkt
}

pub fn pack_krgb(write: bool, entries: &[(u8, Rgb)]) -> [u8; 64] {
    let mut pkt = [0xFFu8; 64];
    let count = entries.len().min(14);
    pkt[0] = HEAD;
    pkt[1] = (1 + count * 4) as u8;
    pkt[2] = CMD_KRGB;
    pkt[4] = if write { 1 } else { 0 };
    for (i, &(key_val, rgb)) in entries.iter().take(count).enumerate() {
        let off = 5 + i * 4;
        pkt[off] = key_val;
        pkt[off + 1] = rgb.r;
        pkt[off + 2] = rgb.g;
        pkt[off + 3] = rgb.b;
    }
    pkt[3] = checksum(&pkt);
    pkt
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct KeyEntry {
    row: usize,
    col: usize,
    key_val: u8,
}

fn parse_defkey_response(resp: &[u8; 64], out: &mut Vec<KeyEntry>, seen: &mut HashSet<u8>) {
    let a = &resp[4..];
    for (row_idx, keys_offset) in [(a[1] as usize, 2usize), (a[23] as usize, 24usize)] {
        if row_idx >= 6 {
            continue;
        }
        for col in 0..21 {
            let key_val = a[keys_offset + col];
            if key_val != 0 && seen.insert(key_val) {
                out.push(KeyEntry {
                    row: row_idx,
                    col,
                    key_val,
                });
            }
        }
    }
}

fn write_packet(hid: &HidHandle, pkt: &[u8; 64]) -> Result<(), String> {
    hid.write_report(0, pkt)
}

fn read_packet(hid: &HidHandle, timeout_ms: u32) -> Result<[u8; 64], String> {
    let raw = hid.read_report(timeout_ms)?;
    let mut out = [0u8; 64];
    let n = raw.len().min(64);
    out[..n].copy_from_slice(&raw[..n]);
    Ok(out)
}

fn send_and_recv(hid: &HidHandle, pkt: &[u8; 64], expected_cmd: u8) -> Result<[u8; 64], String> {
    write_packet(hid, pkt)?;
    let expected = expected_cmd.wrapping_add(128);
    for _ in 0..8 {
        let resp = read_packet(hid, 250)?;
        if resp[0] == HEAD && resp[2] == expected {
            return Ok(resp);
        }
    }
    Err(format!("Chilkey не ответил на команду {expected_cmd}"))
}

fn open_chilkey_hids() -> Vec<(HidHandle, String, u16, u16)> {
    open_matching(|info| {
        info.usage_page == TARGET_USAGE_PAGE
            && info.usage == TARGET_USAGE
            && SUPPORTED_DEVICES
                .iter()
                .any(|&(v, p)| v == info.vid && p == info.pid)
    })
    .into_iter()
    .map(|(hid, info)| {
        let name = if info.name.is_empty() {
            "Chilkey Slice75 HE".to_string()
        } else {
            info.name
        };
        (hid, name, info.vid, info.pid)
    })
    .collect()
}

struct Backup {
    prgb: [u8; 43],
    key_colors: Vec<(u8, u8, u8, u8)>,
}

fn backup_path() -> PathBuf {
    api::data_dir().join("keyboard_backup.json")
}

fn serialize_backup(b: &Backup) -> Value {
    json!({
        "prgb": b.prgb.as_slice(),
        "keyColors": b.key_colors.iter().map(|&(k, r, g, bl)| [k, r, g, bl]).collect::<Vec<_>>(),
    })
}

fn parse_backup(v: &Value) -> Option<Backup> {
    let arr = v["prgb"].as_array()?;
    if arr.len() != 43 {
        return None;
    }
    let mut prgb = [0u8; 43];
    for (dst, val) in prgb.iter_mut().zip(arr) {
        *dst = u8::try_from(val.as_u64()?).ok()?;
    }
    let mut key_colors = Vec::new();
    if let Some(items) = v["keyColors"].as_array() {
        for item in items {
            let Some(c) = item.as_array() else { continue };
            if c.len() == 4 {
                if let (Some(k), Some(r), Some(g), Some(bl)) = (
                    c[0].as_u64().and_then(|x| u8::try_from(x).ok()),
                    c[1].as_u64().and_then(|x| u8::try_from(x).ok()),
                    c[2].as_u64().and_then(|x| u8::try_from(x).ok()),
                    c[3].as_u64().and_then(|x| u8::try_from(x).ok()),
                ) {
                    key_colors.push((k, r, g, bl));
                }
            }
        }
    }
    Some(Backup { prgb, key_colors })
}

fn load_backup() -> Option<Backup> {
    let bytes = fs::read(backup_path()).ok()?;
    let val: Value = serde_json::from_slice(&bytes).ok()?;
    parse_backup(&val)
}

fn save_backup(prgb: &[u8; 43], key_colors: &[(u8, Rgb)]) {
    let b = Backup {
        prgb: *prgb,
        key_colors: key_colors.iter().map(|&(k, c)| (k, c.r, c.g, c.b)).collect(),
    };
    let _ = fs::write(backup_path(), serialize_backup(&b).to_string());
}

fn clear_backup() {
    let _ = fs::remove_file(backup_path());
}

fn restore_with_hid(
    hid: &HidHandle,
    orig_prgb: Option<[u8; 43]>,
    orig_key_colors: &[(u8, Rgb)],
) -> bool {
    // Даём контроллеру завершить предыдущие KRGB-пакеты перед возвратом режима.
    std::thread::sleep(Duration::from_millis(15));
    if !orig_key_colors.is_empty() {
        for chunk in orig_key_colors.chunks(14) {
            let _ = write_packet(hid, &pack_krgb(true, chunk));
            std::thread::sleep(Duration::from_millis(2));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let mut ok = true;
    if let Some(orig) = orig_prgb {
        let pkt = pack_prgb_write(&orig);
        if send_and_recv(hid, &pkt, CMD_PRGB).is_err() {
            std::thread::sleep(Duration::from_millis(25));
            ok = send_and_recv(hid, &pkt, CMD_PRGB).is_ok();
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    ok
}

/// Восстанавливает исходную подсветку из сохранённого на диске бэкапа (после краша или убийства процесса).
pub fn restore_from_backup() -> bool {
    let Some(b) = load_backup() else {
        return false;
    };
    let hids = open_chilkey_hids();
    if hids.is_empty() {
        return false;
    }
    let key_colors: Vec<(u8, Rgb)> = b
        .key_colors
        .into_iter()
        .map(|(k, r, g, bl)| (k, Rgb::new(r, g, bl)))
        .collect();
    for (hid, _, _, _) in hids {
        if restore_with_hid(&hid, Some(b.prgb), &key_colors) {
            clear_backup();
            return true;
        }
    }
    false
}

pub struct Client {
    hid: HidHandle,
    vid: u16,
    pid: u16,
    name: String,
    key_values: Vec<u8>,
    points: Vec<LedPoint>,
    scratch: Vec<Rgb>,
    last_sent: Vec<Rgb>,
    orig_prgb: Option<[u8; 43]>,
    orig_key_colors: Vec<(u8, Rgb)>,
    in_custom_mode: bool,
    last_write: Instant,
}

impl Client {
    pub fn connect() -> Result<Self, String> {
        let candidates = open_chilkey_hids();
        if candidates.is_empty() {
            return Err("Клавиатура Chilkey HID не найдена".into());
        }

        let mut picked = None;
        for (hid, name, vid, pid) in candidates {
            // 1. Читаем физическую раскладку клавиш (6 рядов по 21 колонке).
            let mut entries = Vec::new();
            let mut seen = HashSet::new();
            for (r0, r1) in [(0u8, 1u8), (2, 3), (4, 5)] {
                if let Ok(resp) = send_and_recv(&hid, &pack_defkey(r0, r1), CMD_DEFKEY) {
                    parse_defkey_response(&resp, &mut entries, &mut seen);
                }
            }
            if !entries.is_empty() {
                picked = Some((hid, name, vid, pid, entries));
                break;
            }
        }

        let Some((hid, name, vid, pid, entries)) = picked else {
            return Err("Не удалось прочитать матрицу клавиш Chilkey".into());
        };

        let max_row = entries.iter().map(|e| e.row).max().unwrap_or(5).max(1) as f32;
        let max_col = entries.iter().map(|e| e.col).max().unwrap_or(15).max(1) as f32;
        let mut key_values = Vec::with_capacity(entries.len());
        let mut points = Vec::with_capacity(entries.len());
        for e in &entries {
            key_values.push(e.key_val);
            points.push(LedPoint {
                x: (e.col as f32 / max_col).clamp(0.0, 1.0),
                y: (1.0 - e.row as f32 / max_row).clamp(0.0, 1.0),
                key: hid_usage_to_key(e.key_val),
            });
        }

        // 2. Если остался бэкап от прошлого аварийного завершения, берём исходный режим из него,
        // чтобы не запомнить оставшийся от прошлого запуска custom-режим (21) как «исходный».
        let (orig_prgb, orig_key_colors) = if let Some(b) = load_backup() {
            let kc = b
                .key_colors
                .into_iter()
                .map(|(k, r, g, bl)| (k, Rgb::new(r, g, bl)))
                .collect();
            (Some(b.prgb), kc)
        } else {
            let prgb = send_and_recv(&hid, &pack_prgb_read(), CMD_PRGB).ok().map(|r| {
                let mut arr = [0u8; 43];
                arr.copy_from_slice(&r[4..47]);
                arr
            });

            let mut kc = Vec::new();
            if prgb.is_some_and(|p| p[39] == CUSTOM_LIGHT_MODE) {
                for chunk in key_values.chunks(14) {
                    let req: Vec<(u8, Rgb)> = chunk.iter().map(|&k| (k, Rgb::BLACK)).collect();
                    if let Ok(resp) = send_and_recv(&hid, &pack_krgb(false, &req), CMD_KRGB) {
                        let a = &resp[4..];
                        for n in 0..14 {
                            let off = 1 + n * 4;
                            let kv = a[off];
                            if kv != 0 && kv != 0xFF {
                                kc.push((kv, Rgb::new(a[off + 1], a[off + 2], a[off + 3])));
                            }
                        }
                    }
                }
            }
            if let Some(ref p) = prgb {
                save_backup(p, &kc);
            }
            (prgb, kc)
        };

        let mut client = Self {
            hid,
            vid,
            pid,
            name,
            key_values,
            points,
            scratch: vec![Rgb::BLACK; entries.len()],
            last_sent: Vec::new(),
            orig_prgb,
            orig_key_colors,
            in_custom_mode: false,
            last_write: Instant::now() - Duration::from_secs(1),
        };
        crate::keylight::ensure_watchdog();
        client.enter_custom_mode()?;
        client.in_custom_mode = true;
        Ok(client)
    }

    pub fn is_alive(&self) -> bool {
        connected_keyboards()
            .iter()
            .any(|k| k.vid == self.vid && k.pid == self.pid)
    }

    fn enter_custom_mode(&self) -> Result<(), String> {
        let mut p = self.orig_prgb.unwrap_or_else(|| {
            let mut def = [0u8; 43];
            for slot in 0..7 {
                def[5 + slot * 4 + 3] = 255;
            }
            def
        });
        p[37] |= 1; // LightSwitch = true
        p[38] = 4; // Максимальная аппаратная яркость (яркость регулируется программно)
        p[39] = CUSTOM_LIGHT_MODE;
        write_packet(&self.hid, &pack_prgb_write(&p))?;
        std::thread::sleep(Duration::from_millis(15));
        // Очищаем старые цвета клавиш перед первым кадром.
        for chunk in self.key_values.chunks(14) {
            let pairs: Vec<(u8, Rgb)> = chunk.iter().map(|&kv| (kv, Rgb::BLACK)).collect();
            write_packet(&self.hid, &pack_krgb(true, &pairs))?;
            std::thread::sleep(Duration::from_millis(1));
        }
        Ok(())
    }

    pub fn device_summary(&self) -> (String, usize) {
        (self.name.clone(), self.key_values.len())
    }

    pub fn apply(&mut self, engine: &Engine, prefs: &Prefs, cover: Rgb, accent: Rgb) -> Result<(), String> {
        if self.last_write.elapsed() < Duration::from_millis(45) {
            return Ok(());
        }
        engine.render(&self.points, &mut self.scratch, prefs, cover, accent);

        let mut changed = Vec::new();
        for (i, (&kv, &new_rgb)) in self.key_values.iter().zip(&self.scratch).enumerate() {
            let send_it = match self.last_sent.get(i) {
                None => true,
                Some(&old) => {
                    if old == new_rgb {
                        false
                    } else if old == Rgb::BLACK || new_rgb == Rgb::BLACK {
                        true
                    } else {
                        let diff = old.r.abs_diff(new_rgb.r) as u16
                            + old.g.abs_diff(new_rgb.g) as u16
                            + old.b.abs_diff(new_rgb.b) as u16;
                        diff >= 4
                    }
                }
            };
            if send_it {
                changed.push((i, kv, new_rgb));
            }
        }

        if changed.is_empty() {
            return Ok(());
        }

        for (idx, chunk) in changed.chunks(14).enumerate() {
            if idx > 0 {
                std::thread::sleep(Duration::from_millis(1));
            }
            let pairs: Vec<(u8, Rgb)> = chunk.iter().map(|&(_, kv, rgb)| (kv, rgb)).collect();
            write_packet(&self.hid, &pack_krgb(true, &pairs))?;
        }

        if self.last_sent.len() != self.scratch.len() {
            self.last_sent = self.scratch.clone();
        } else {
            for &(i, _, rgb) in &changed {
                self.last_sent[i] = rgb;
            }
        }
        self.last_write = Instant::now();
        Ok(())
    }

    pub fn resume(&mut self) {
        if let Some(ref p) = self.orig_prgb {
            save_backup(p, &self.orig_key_colors);
        }
        crate::keylight::ensure_watchdog();
        if self.enter_custom_mode().is_ok() {
            self.in_custom_mode = true;
        }
        self.last_sent.clear();
    }

    pub fn restore(&mut self) {
        if !self.in_custom_mode {
            return;
        }
        if restore_with_hid(&self.hid, self.orig_prgb, &self.orig_key_colors) {
            clear_backup();
        }
        self.in_custom_mode = false;
        self.last_sent.clear();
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
    fn chilkey_checksum_and_packets() {
        let def = pack_defkey(0, 1);
        assert_eq!(def[0], 0x5C);
        assert_eq!(def[1], 3);
        assert_eq!(def[2], 43);
        assert_eq!(def[4], 0);
        assert_eq!(def[5], 0);
        assert_eq!(def[6], 1);
        assert_eq!(def[3], ((53u32 + 0x5C + 3 + 43 + 1) & 0xFF) as u8);

        let k = pack_krgb(true, &[(4, Rgb::new(255, 128, 0))]);
        assert_eq!(k[0], 0x5C);
        assert_eq!(k[1], 5);
        assert_eq!(k[2], 42);
        assert_eq!(k[4], 1);
        assert_eq!(&k[5..9], &[4, 255, 128, 0]);
        assert_eq!(k[9], 0xFF);
        assert_eq!(k[3], ((53u32 + 0x5C + 5 + 42 + 0) & 0xFF) as u8);
    }

    #[test]
    fn chilkey_parses_defkey_matrix() {
        let mut resp = [0u8; 64];
        resp[0] = HEAD;
        resp[2] = CMD_DEFKEY + 128;
        // row 0 at a[1], Esc(41) at col 0
        resp[5] = 0;
        resp[6] = 41;
        // row 2 at a[23], Q(20) at col 1, Space(44) at col 5
        resp[27] = 2;
        resp[29] = 20;
        resp[33] = 44;

        let mut entries = Vec::new();
        let mut seen = HashSet::new();
        parse_defkey_response(&resp, &mut entries, &mut seen);
        assert_eq!(
            entries,
            vec![
                KeyEntry { row: 0, col: 0, key_val: 41 },
                KeyEntry { row: 2, col: 1, key_val: 20 },
                KeyEntry { row: 2, col: 5, key_val: 44 },
            ]
        );
        assert_eq!(hid_usage_to_key(entries[0].key_val), Some(crate::keylight::layout::KeyId::Esc));
        assert_eq!(hid_usage_to_key(entries[1].key_val), Some(crate::keylight::layout::KeyId::Q));
        assert_eq!(hid_usage_to_key(entries[2].key_val), Some(crate::keylight::layout::KeyId::Space));
    }

    #[test]
    fn chilkey_backup_json_roundtrip() {
        let mut prgb = [0u8; 43];
        prgb[37] = 1;
        prgb[38] = 4;
        prgb[39] = 7;
        let orig = Backup {
            prgb,
            key_colors: vec![(4, 255, 10, 20), (20, 0, 128, 255)],
        };
        let parsed = parse_backup(&serialize_backup(&orig)).unwrap();
        assert_eq!(parsed.prgb, orig.prgb);
        assert_eq!(parsed.key_colors, orig.key_colors);
    }
}
