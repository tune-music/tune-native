//! Бэкенд Windows Dynamic Lighting (`Windows.Devices.Lights.LampArray`).
//!
//! Обычный Win32 `.exe` без MSIX-пакета управляет LampArray, пока окно Tune в фокусе
//! (для фонового режима в Windows 11 требуется пакет с расширением `com.microsoft.windows.lighting`).

use windows::core::HSTRING;
use windows::Devices::Enumeration::DeviceInformation;
use windows::Devices::Lights::{LampArray, LampArrayKind};
use windows::System::VirtualKey;
use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};
use windows::UI::Color;

use crate::keylight::effects::{Engine, LedPoint, Rgb};
use crate::keylight::layout::{key_to_virtual_key, KeyId};
use crate::keylight::Prefs;

struct LampDevice {
    lamp_array: LampArray,
    name: String,
    points: Vec<LedPoint>,
    indices: Vec<i32>,
    scratch: Vec<Rgb>,
    last_sent: Vec<Rgb>,
    colors_buf: Vec<Color>,
}

pub struct Client {
    devices: Vec<LampDevice>,
}

pub fn init_winrt() {
    let res = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
    if let Err(err) = res {
        if err.code() != RPC_E_CHANGED_MODE {
            // Игнорируем: если WinRT уже инициализирован иначе, последующие вызовы сами вернут ошибку.
        }
    }
}

impl Client {
    pub fn connect() -> Result<Self, String> {
        init_winrt();
        let selector: HSTRING = LampArray::GetDeviceSelector().map_err(|e| format!("LampArray недоступен: {e}"))?;
        let infos = DeviceInformation::FindAllAsyncAqsFilter(&selector)
            .map_err(|e| e.to_string())?
            .join()
            .map_err(|e| e.to_string())?;

        let count = infos.Size().unwrap_or(0);
        let mut devices = Vec::new();

        for i in 0..count {
            let Ok(info) = infos.GetAt(i) else { continue };
            let Ok(id) = info.Id() else { continue };
            let Ok(op) = LampArray::FromIdAsync(&id) else { continue };
            let Ok(lamp_array) = op.join() else { continue };

            let Ok(kind) = lamp_array.LampArrayKind() else { continue };
            if kind != LampArrayKind::Keyboard {
                continue;
            }
            let lamp_count = lamp_array.LampCount().unwrap_or(0);
            if lamp_count <= 0 {
                continue;
            }

            let name = info.Name().map(|n| n.to_string()).unwrap_or_else(|_| "Клавиатура Windows".into());
            let bbox = lamp_array.BoundingBox().ok();
            let supports_vk = lamp_array.SupportsVirtualKeys().unwrap_or(false);

            let mut key_by_index: Vec<Option<KeyId>> = vec![None; lamp_count as usize];
            if supports_vk {
                for key in KeyId::ALL {
                    let vk = VirtualKey(key_to_virtual_key(key) as i32);
                    if let Ok(arr) = lamp_array.GetIndicesForKey(vk) {
                        for &idx in arr.as_slice() {
                            if let Ok(u) = usize::try_from(idx) {
                                if let Some(slot) = key_by_index.get_mut(u) {
                                    *slot = Some(key);
                                }
                            }
                        }
                    }
                }
            }

            let mut points = Vec::with_capacity(lamp_count as usize);
            let mut indices = Vec::with_capacity(lamp_count as usize);

            // Определяем, какая ось (Z или Y) отвечает за глубину клавиатуры (ряды).
            let use_z = bbox.is_some_and(|b| b.Z >= b.Y);
            let max_x = bbox.map_or(1.0, |b| b.X.max(0.001));
            let max_depth = bbox.map_or(1.0, |b| if use_z { b.Z } else { b.Y }.max(0.001));

            for idx in 0..lamp_count {
                let (x, y) = if let Ok(lamp_info) = lamp_array.GetLampInfo(idx) {
                    if let Ok(pos) = lamp_info.Position() {
                        let nx = (pos.X / max_x).clamp(0.0, 1.0);
                        let depth = if use_z { pos.Z } else { pos.Y };
                        // В LampArray 0 — верхний край; для эквалайзера y=0 снизу, y=1 сверху.
                        let ny = (1.0 - (depth / max_depth)).clamp(0.0, 1.0);
                        (nx, ny)
                    } else {
                        (idx as f32 / (lamp_count - 1).max(1) as f32, 0.5)
                    }
                } else {
                    (idx as f32 / (lamp_count - 1).max(1) as f32, 0.5)
                };
                points.push(LedPoint {
                    x,
                    y,
                    key: key_by_index[idx as usize],
                });
                indices.push(idx);
            }

            devices.push(LampDevice {
                lamp_array,
                name,
                points,
                indices,
                scratch: vec![Rgb::BLACK; lamp_count as usize],
                last_sent: Vec::new(),
                colors_buf: vec![Color { A: 255, R: 0, G: 0, B: 0 }; lamp_count as usize],
            });
        }

        if devices.is_empty() {
            return Err("Совместимые клавиатуры Windows Dynamic Lighting не найдены".into());
        }

        Ok(Self { devices })
    }

    pub fn device_summary(&self) -> (String, usize) {
        let name = self.devices.first().map_or_else(String::new, |d| d.name.clone());
        let leds = self.devices.iter().map(|d| d.points.len()).sum();
        (name, leds)
    }

    pub fn apply(&mut self, engine: &Engine, prefs: &Prefs, cover: Rgb, accent: Rgb) -> Result<(), String> {
        for dev in &mut self.devices {
            engine.render(&dev.points, &mut dev.scratch, prefs, cover, accent);
            if dev.scratch == dev.last_sent {
                continue;
            }
            for (dst, src) in dev.colors_buf.iter_mut().zip(&dev.scratch) {
                *dst = Color {
                    A: 255,
                    R: src.r,
                    G: src.g,
                    B: src.b,
                };
            }
            dev.lamp_array
                .SetColorsForIndices(&dev.colors_buf, &dev.indices)
                .map_err(|e| format!("LampArray: {e}"))?;
            if dev.last_sent.len() != dev.scratch.len() {
                dev.last_sent = dev.scratch.clone();
            } else {
                dev.last_sent.copy_from_slice(&dev.scratch);
            }
        }
        Ok(())
    }

    pub fn restore(&mut self) {
        // Очищаем кэш последнего кадра; при освобождении объектов Windows сама возвращает подсветку.
        for dev in &mut self.devices {
            dev.last_sent.clear();
        }
    }
}
