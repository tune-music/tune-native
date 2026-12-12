//! Бэкенд Logitech G HUB / Logitech Gaming Software (LIGHTSYNC) через официальный LED SDK DLL.
//! Загружается динамически только при наличии подключённой клавиатуры Logitech (`VID 0x046D`).

use std::ffi::c_char;
use std::path::PathBuf;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{FreeLibrary, HMODULE};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};

use crate::keylight::effects::{Engine, LedPoint, Rgb};
use crate::keylight::hid::has_keyboard_vendor;
use crate::keylight::layout::{key_grid_pos, KeyId};
use crate::keylight::Prefs;

const LOGITECH_VID: u16 = 0x046D;

pub const LOGI_COLS: usize = 21;
pub const LOGI_ROWS: usize = 6;
pub const LOGI_CELLS: usize = LOGI_COLS * LOGI_ROWS;
pub const BITMAP_SIZE: usize = LOGI_CELLS * 4;

const DEV_RGB: i32 = 1 << 1;
const DEV_PERKEY_RGB: i32 = 1 << 2;

type FnInit = unsafe extern "C" fn() -> bool;
type FnInitWithName = unsafe extern "C" fn(*const c_char) -> bool;
type FnSetTargetDevice = unsafe extern "C" fn(i32) -> bool;
type FnSaveLighting = unsafe extern "C" fn() -> bool;
type FnRestoreLighting = unsafe extern "C" fn() -> bool;
type FnSetLighting = unsafe extern "C" fn(i32, i32, i32) -> bool;
type FnSetLightingFromBitmap = unsafe extern "C" fn(*mut u8) -> bool;
type FnShutdown = unsafe extern "C" fn();

struct LogiApi {
    module: HMODULE,
    init: Option<FnInit>,
    init_with_name: Option<FnInitWithName>,
    set_target_device: Option<FnSetTargetDevice>,
    save_lighting: Option<FnSaveLighting>,
    restore_lighting: Option<FnRestoreLighting>,
    set_lighting: Option<FnSetLighting>,
    set_lighting_from_bitmap: FnSetLightingFromBitmap,
    shutdown: FnShutdown,
}

unsafe impl Send for LogiApi {}

impl Drop for LogiApi {
    fn drop(&mut self) {
        if !self.module.is_null() {
            unsafe {
                FreeLibrary(self.module);
            }
        }
    }
}

fn wide_z(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn read_registry_dll_path() -> Option<PathBuf> {
    let subkey = wide_z(r"SOFTWARE\Classes\CLSID\{a6519e67-7632-4375-afdf-caa889744403}\ServerBinary");
    let mut size = 0u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            subkey.as_ptr(),
            null(),
            RRF_RT_REG_SZ,
            null_mut(),
            null_mut(),
            &mut size,
        )
    };
    if status != 0 || size < 4 {
        return None;
    }
    let mut buf = vec![0u16; (size as usize).div_ceil(2)];
    let status2 = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            subkey.as_ptr(),
            null(),
            RRF_RT_REG_SZ,
            null_mut(),
            buf.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if status2 != 0 {
        return None;
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let text = String::from_utf16_lossy(&buf[..end]).trim().to_string();
    (!text.is_empty()).then(|| PathBuf::from(text))
}

fn candidate_dll_paths() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(p) = read_registry_dll_path() {
        out.push(p);
    }
    if let Some(pf) = std::env::var_os("ProgramFiles").map(PathBuf::from) {
        out.push(pf.join("LGHUB").join("sdks").join("sdk_legacy_led_x64.dll"));
        out.push(
            pf.join("Logitech Gaming Software")
                .join("SDK")
                .join("LED")
                .join("x64")
                .join("LogitechLed.dll"),
        );
    }
    out
}

unsafe fn load_logi_api() -> Result<LogiApi, String> {
    for path in candidate_dll_paths() {
        if !path.is_file() {
            continue;
        }
        let wide: Vec<u16> = path
            .as_os_str()
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let module = LoadLibraryW(wide.as_ptr());
        if module.is_null() {
            continue;
        }
        macro_rules! opt {
            ($name:literal) => {
                GetProcAddress(module, concat!($name, "\0").as_ptr())
                    .map(|f| std::mem::transmute::<unsafe extern "system" fn() -> isize, _>(f))
            };
        }
        let Some(set_lighting_from_bitmap) = opt!("LogiLedSetLightingFromBitmap") else {
            FreeLibrary(module);
            continue;
        };
        let Some(shutdown) = opt!("LogiLedShutdown") else {
            FreeLibrary(module);
            continue;
        };
        return Ok(LogiApi {
            module,
            init: opt!("LogiLedInit"),
            init_with_name: opt!("LogiLedInitWithName"),
            set_target_device: opt!("LogiLedSetTargetDevice"),
            save_lighting: opt!("LogiLedSaveCurrentLighting"),
            restore_lighting: opt!("LogiLedRestoreLighting"),
            set_lighting: opt!("LogiLedSetLighting"),
            set_lighting_from_bitmap,
            shutdown,
        });
    }
    Err("Logitech G HUB / LGS LED SDK не найден".into())
}

pub fn pack_bgra_bitmap(colors: &[Rgb]) -> [u8; BITMAP_SIZE] {
    let mut bitmap = [0u8; BITMAP_SIZE];
    for (i, rgb) in colors.iter().take(LOGI_CELLS).enumerate() {
        let off = i * 4;
        bitmap[off] = rgb.b;
        bitmap[off + 1] = rgb.g;
        bitmap[off + 2] = rgb.r;
        bitmap[off + 3] = 255;
    }
    bitmap
}

pub struct Client {
    api: LogiApi,
    points: Vec<LedPoint>,
    scratch: Vec<Rgb>,
    last_sent: Vec<Rgb>,
    active: bool,
}

impl Client {
    pub fn connect() -> Result<Self, String> {
        if !has_keyboard_vendor(LOGITECH_VID) {
            return Err("Клавиатура Logitech не подключена".into());
        }
        let api = unsafe { load_logi_api()? };
        let initialized = unsafe {
            if let Some(f) = api.init_with_name {
                f(c"Tune Native".as_ptr())
            } else if let Some(f) = api.init {
                f()
            } else {
                false
            }
        };
        if !initialized {
            return Err("Logitech G HUB не отвечает (LogiLedInit)".into());
        }
        unsafe {
            if let Some(set_target) = api.set_target_device {
                let _ = set_target(DEV_PERKEY_RGB | DEV_RGB);
            }
            if let Some(save) = api.save_lighting {
                let _ = save();
            }
        }

        let mut key_grid: [Option<KeyId>; LOGI_CELLS] = [None; LOGI_CELLS];
        for key in KeyId::ALL {
            let (r, c) = key_grid_pos(key);
            // В сетке Logitech 21 колонка (без левой макро-колонки Razer).
            let logi_col = c.saturating_sub(1);
            if r < LOGI_ROWS && logi_col < LOGI_COLS {
                key_grid[r * LOGI_COLS + logi_col] = Some(key);
            }
        }

        let mut points = Vec::with_capacity(LOGI_CELLS);
        for row in 0..LOGI_ROWS {
            for col in 0..LOGI_COLS {
                points.push(LedPoint {
                    x: col as f32 / (LOGI_COLS - 1) as f32,
                    y: 1.0 - (row as f32 / (LOGI_ROWS - 1) as f32),
                    key: key_grid[row * LOGI_COLS + col],
                });
            }
        }

        Ok(Self {
            api,
            points,
            scratch: vec![Rgb::BLACK; LOGI_CELLS],
            last_sent: Vec::new(),
            active: true,
        })
    }

    pub fn is_alive(&self) -> bool {
        has_keyboard_vendor(LOGITECH_VID)
    }

    pub fn device_summary(&self) -> (String, usize) {
        ("Клавиатура Logitech LIGHTSYNC".into(), LOGI_CELLS)
    }

    pub fn apply(&mut self, engine: &Engine, prefs: &Prefs, cover: Rgb, accent: Rgb) -> Result<(), String> {
        engine.render(&self.points, &mut self.scratch, prefs, cover, accent);
        if self.scratch == self.last_sent {
            return Ok(());
        }

        let mut bitmap = pack_bgra_bitmap(&self.scratch);
        unsafe {
            if let (Some(set_target), Some(set_zone)) = (self.api.set_target_device, self.api.set_lighting) {
                let (mut sr, mut sg, mut sb) = (0u32, 0u32, 0u32);
                for c in &self.scratch {
                    sr += c.r as u32;
                    sg += c.g as u32;
                    sb += c.b as u32;
                }
                let n = self.scratch.len().max(1) as u32;
                let r_pct = ((sr / n) * 100 / 255) as i32;
                let g_pct = ((sg / n) * 100 / 255) as i32;
                let b_pct = ((sb / n) * 100 / 255) as i32;
                let _ = set_target(DEV_RGB);
                let _ = set_zone(r_pct, g_pct, b_pct);
                let _ = set_target(DEV_PERKEY_RGB);
            }
            if !(self.api.set_lighting_from_bitmap)(bitmap.as_mut_ptr()) {
                return Err("Logitech LED SDK отклонил кадр".into());
            }
        }

        if self.last_sent.len() != self.scratch.len() {
            self.last_sent = self.scratch.clone();
        } else {
            self.last_sent.copy_from_slice(&self.scratch);
        }
        Ok(())
    }

    pub fn resume(&mut self) {
        unsafe {
            if let Some(save) = self.api.save_lighting {
                let _ = save();
            }
        }
        self.last_sent.clear();
        self.active = true;
    }

    pub fn restore(&mut self) {
        if !self.active {
            return;
        }
        unsafe {
            if let Some(restore) = self.api.restore_lighting {
                let _ = restore();
            }
        }
        self.last_sent.clear();
        self.active = false;
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.restore();
        unsafe {
            (self.api.shutdown)();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packs_21x6_bgra_bitmap() {
        let mut cells = vec![Rgb::BLACK; LOGI_CELLS];
        cells[0] = Rgb::new(10, 20, 30);
        cells[5 * LOGI_COLS + 20] = Rgb::new(200, 150, 100);

        let buf = pack_bgra_bitmap(&cells);
        assert_eq!(buf.len(), 504);
        assert_eq!(&buf[0..4], &[30, 20, 10, 255]);
        let last = (5 * 21 + 20) * 4;
        assert_eq!(&buf[last..last + 4], &[100, 150, 200, 255]);
    }
}
