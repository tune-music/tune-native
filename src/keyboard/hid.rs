//! Общий транспорт USB HID для Windows (`SetupDi*` + `HidD_*` + overlapped I/O)
//! и метаданные подключённых клавиатур для автоопределения и hot-plug.

use std::collections::{BTreeMap, HashSet};
use std::mem::size_of;
use std::ptr::{null, null_mut};

use windows_sys::core::GUID;
use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
    SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW,
    SetupDiGetDeviceInterfaceDetailW, DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, HDEVINFO,
    SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W,
};
use windows_sys::Win32::Devices::HumanInterfaceDevice::{
    HidD_FreePreparsedData, HidD_GetAttributes, HidD_GetHidGuid, HidD_GetPreparsedData,
    HidD_GetProductString, HidP_GetCaps, HIDD_ATTRIBUTES, HIDP_CAPS, HIDP_STATUS_SUCCESS,
    PHIDP_PREPARSED_DATA,
};
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_IO_PENDING, GENERIC_READ, GENERIC_WRITE, HANDLE,
    INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_FLAG_OVERLAPPED, FILE_SHARE_READ, FILE_SHARE_WRITE,
    OPEN_EXISTING,
};
use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows_sys::Win32::System::IO::{CancelIo, GetOverlappedResult, OVERLAPPED};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HidDeviceInfo {
    pub vid: u16,
    pub pid: u16,
    pub usage_page: u16,
    pub usage: u16,
    pub in_len: usize,
    pub out_len: usize,
    pub has_output_leds: bool,
    pub path: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HidKeyboardInfo {
    pub vid: u16,
    pub pid: u16,
    pub name: String,
}

pub struct HidHandle {
    handle: HANDLE,
    in_len: usize,
    out_len: usize,
}

unsafe impl Send for HidHandle {}

impl Drop for HidHandle {
    fn drop(&mut self) {
        if self.handle != INVALID_HANDLE_VALUE && !self.handle.is_null() {
            unsafe {
                CloseHandle(self.handle);
            }
        }
    }
}

impl HidHandle {
    /// Отправляет HID-отчёт, автоматически добавляя `report_id`, если размер отчёта устройства больше payload.
    pub fn write_report(&self, report_id: u8, payload: &[u8]) -> Result<(), String> {
        let len = if self.out_len > 0 {
            self.out_len
        } else {
            payload.len() + 1
        };
        let mut buf = vec![0u8; len];
        if len > payload.len() {
            buf[0] = report_id;
            let copy_len = payload.len().min(len - 1);
            buf[1..1 + copy_len].copy_from_slice(&payload[..copy_len]);
        } else {
            let copy_len = len.min(payload.len());
            buf[..copy_len].copy_from_slice(&payload[..copy_len]);
        }

        unsafe {
            let event = CreateEventW(null(), 1, 0, null());
            if event.is_null() {
                return Err("Не удалось создать событие HID".into());
            }
            let mut ov: OVERLAPPED = std::mem::zeroed();
            ov.hEvent = event;
            let mut written = 0u32;
            let ok = WriteFile(self.handle, buf.as_ptr(), len as u32, &mut written, &mut ov);
            if ok == 0 {
                let err = GetLastError();
                if err != ERROR_IO_PENDING {
                    CloseHandle(event);
                    return Err(format!("Ошибка записи HID ({err})"));
                }
                let wait = WaitForSingleObject(event, 200);
                if wait != WAIT_OBJECT_0 {
                    CancelIo(self.handle);
                    CloseHandle(event);
                    return Err("Таймаут записи HID".into());
                }
                if GetOverlappedResult(self.handle, &ov, &mut written, 0) == 0 {
                    let e2 = GetLastError();
                    CloseHandle(event);
                    return Err(format!("Ошибка завершения записи HID ({e2})"));
                }
            }
            CloseHandle(event);
        }
        Ok(())
    }

    /// Читает HID-отчёт (отрезая ведущий `Report ID == 0`, если он присутствует по размеру буфера).
    pub fn read_report(&self, timeout_ms: u32) -> Result<Vec<u8>, String> {
        let len = if self.in_len > 0 { self.in_len } else { 65 };
        let mut buf = vec![0u8; len];

        unsafe {
            let event = CreateEventW(null(), 1, 0, null());
            if event.is_null() {
                return Err("Не удалось создать событие чтения HID".into());
            }
            let mut ov: OVERLAPPED = std::mem::zeroed();
            ov.hEvent = event;
            let mut read = 0u32;
            let ok = ReadFile(self.handle, buf.as_mut_ptr(), len as u32, &mut read, &mut ov);
            if ok == 0 {
                let err = GetLastError();
                if err != ERROR_IO_PENDING {
                    CloseHandle(event);
                    return Err(format!("Ошибка чтения HID ({err})"));
                }
                let wait = WaitForSingleObject(event, timeout_ms);
                if wait != WAIT_OBJECT_0 {
                    CancelIo(self.handle);
                    CloseHandle(event);
                    return Err("Таймаут чтения HID".into());
                }
                if GetOverlappedResult(self.handle, &ov, &mut read, 0) == 0 {
                    let e2 = GetLastError();
                    CloseHandle(event);
                    return Err(format!("Ошибка завершения чтения HID ({e2})"));
                }
            }
            CloseHandle(event);
        }

        if (buf.len() == 33 || buf.len() == 65) && buf[0] == 0 {
            Ok(buf[1..].to_vec())
        } else {
            Ok(buf)
        }
    }
}

struct DevInfoSet(HDEVINFO);
impl Drop for DevInfoSet {
    fn drop(&mut self) {
        if self.0 != 0 && self.0 != INVALID_HANDLE_VALUE as isize {
            unsafe {
                SetupDiDestroyDeviceInfoList(self.0);
            }
        }
    }
}

unsafe fn query_info(handle: HANDLE, path: String) -> Option<HidDeviceInfo> {
    let mut attrs: HIDD_ATTRIBUTES = std::mem::zeroed();
    attrs.Size = size_of::<HIDD_ATTRIBUTES>() as u32;
    if !HidD_GetAttributes(handle, &mut attrs) {
        return None;
    }

    let mut preparsed: PHIDP_PREPARSED_DATA = 0;
    if !HidD_GetPreparsedData(handle, &mut preparsed) || preparsed == 0 {
        return None;
    }
    let mut caps: HIDP_CAPS = std::mem::zeroed();
    let caps_ok = HidP_GetCaps(preparsed, &mut caps) == HIDP_STATUS_SUCCESS;
    HidD_FreePreparsedData(preparsed);
    if !caps_ok {
        return None;
    }

    let mut name_buf = [0u16; 128];
    let name = if HidD_GetProductString(
        handle,
        name_buf.as_mut_ptr().cast(),
        (name_buf.len() * 2) as u32,
    ) {
        let end = name_buf.iter().position(|&c| c == 0).unwrap_or(name_buf.len());
        String::from_utf16_lossy(&name_buf[..end]).trim().to_string()
    } else {
        String::new()
    };

    Some(HidDeviceInfo {
        vid: attrs.VendorID,
        pid: attrs.ProductID,
        usage_page: caps.UsagePage,
        usage: caps.Usage,
        in_len: caps.InputReportByteLength as usize,
        out_len: caps.OutputReportByteLength as usize,
        has_output_leds: caps.OutputReportByteLength > 0 && caps.NumberOutputButtonCaps > 0,
        path,
        name,
    })
}

fn enumerate_hid<F: FnMut(HANDLE, HidDeviceInfo) -> bool>(
    desired_access: u32,
    flags: u32,
    mut on_device: F,
) {
    unsafe {
        let mut guid: GUID = std::mem::zeroed();
        HidD_GetHidGuid(&mut guid);
        let devs = DevInfoSet(SetupDiGetClassDevsW(
            &guid,
            null(),
            null_mut(),
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        ));
        if devs.0 == INVALID_HANDLE_VALUE as isize || devs.0 == 0 {
            return;
        }

        let mut iface: SP_DEVICE_INTERFACE_DATA = std::mem::zeroed();
        iface.cbSize = size_of::<SP_DEVICE_INTERFACE_DATA>() as u32;

        let mut index = 0u32;
        while SetupDiEnumDeviceInterfaces(devs.0, null(), &guid, index, &mut iface) != 0 {
            index += 1;
            let mut req_bytes = 0u32;
            SetupDiGetDeviceInterfaceDetailW(devs.0, &iface, null_mut(), 0, &mut req_bytes, null_mut());
            if req_bytes < size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32 {
                continue;
            }
            let mut raw_buf = vec![0u8; req_bytes as usize];
            let detail = raw_buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
            (*detail).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;

            if SetupDiGetDeviceInterfaceDetailW(devs.0, &iface, detail, req_bytes, null_mut(), null_mut()) == 0 {
                continue;
            }

            let path_ptr = (*detail).DevicePath.as_ptr();
            let path_offset = (path_ptr as usize).saturating_sub(raw_buf.as_ptr() as usize);
            let max_chars = (req_bytes as usize).saturating_sub(path_offset) / 2;
            let path_slice = std::slice::from_raw_parts(path_ptr, max_chars);
            let path_end = path_slice.iter().position(|&c| c == 0).unwrap_or(max_chars);
            let path = String::from_utf16_lossy(&path_slice[..path_end]).to_ascii_lowercase();

            let handle = CreateFileW(
                path_ptr,
                desired_access,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                null(),
                OPEN_EXISTING,
                flags,
                null_mut(),
            );
            if handle == INVALID_HANDLE_VALUE || handle.is_null() {
                continue;
            }

            let Some(info) = query_info(handle, path) else {
                CloseHandle(handle);
                continue;
            };

            let keep_open = on_device(handle, info);
            if !keep_open {
                CloseHandle(handle);
            }
        }
    }
}

/// Открывает все присутствующие HID-интерфейсы с чтением/записью, подходящие под фильтр.
pub fn open_matching<F: Fn(&HidDeviceInfo) -> bool>(filter: F) -> Vec<(HidHandle, HidDeviceInfo)> {
    let mut out = Vec::new();
    enumerate_hid(GENERIC_READ | GENERIC_WRITE, FILE_FLAG_OVERLAPPED, |handle, info| {
        if filter(&info) {
            let h = HidHandle {
                handle,
                in_len: info.in_len,
                out_len: info.out_len,
            };
            out.push((h, info));
            true
        } else {
            false
        }
    });
    out
}

fn is_primary_interface(path: &str) -> bool {
    path.contains("&mi_00") || (!path.contains("&mi_") && path.contains("&col01"))
}

pub fn classify_hid_interfaces(ifaces: &[HidDeviceInfo]) -> (Vec<HidKeyboardInfo>, HashSet<(u16, u16)>) {
    #[derive(Default)]
    struct Group {
        kb_name: Option<String>,
        any_name: Option<String>,
        has_keyboard: bool,
        has_mouse: bool,
        kb_is_primary: bool,
        mouse_is_primary: bool,
        kb_has_leds: bool,
    }

    let mut groups: BTreeMap<(u16, u16), Group> = BTreeMap::new();
    for info in ifaces {
        if info.vid == 0 && info.pid == 0 {
            continue;
        }
        let g = groups.entry((info.vid, info.pid)).or_default();
        if !info.name.is_empty() && g.any_name.is_none() {
            g.any_name = Some(info.name.clone());
        }
        let primary = is_primary_interface(&info.path);
        if info.usage_page == 0x0001 && info.usage == 0x0006 {
            g.has_keyboard = true;
            if primary {
                g.kb_is_primary = true;
            }
            if info.has_output_leds {
                g.kb_has_leds = true;
            }
            if !info.name.is_empty() && g.kb_name.is_none() {
                g.kb_name = Some(info.name.clone());
            }
        } else if info.usage_page == 0x0001 && info.usage == 0x0002 {
            g.has_mouse = true;
            if primary {
                g.mouse_is_primary = true;
            }
        }
    }

    let mut keyboards = Vec::new();
    let mut mice = HashSet::new();

    for ((vid, pid), g) in groups {
        let name = g.kb_name.or(g.any_name).unwrap_or_default();
        let lower = name.to_lowercase();
        let named_mouse = (lower.contains("mouse") || lower.contains("мышь"))
            && !(lower.contains("keyboard") || lower.contains("клавиатур"));
        let is_mouse = named_mouse
            || (g.mouse_is_primary && !g.kb_is_primary)
            || (g.has_mouse && !g.kb_has_leds && !g.kb_is_primary);
        if is_mouse {
            mice.insert((vid, pid));
        } else if g.has_keyboard {
            keyboards.push(HidKeyboardInfo { vid, pid, name });
        }
    }

    (keyboards, mice)
}

fn all_hid_interfaces() -> Vec<HidDeviceInfo> {
    let mut all = Vec::new();
    enumerate_hid(0, 0, |_handle, info| {
        all.push(info);
        false
    });
    all
}

/// Возвращает список реальных подключённых HID-клавиатур (`UsagePage 0x01, Usage 0x06`), исключая мыши и их донглы.
/// Открывает дескрипторы только для метаданных (`desired_access = 0`), чтобы Windows не блокировал системную клавиатуру.
pub fn connected_keyboards() -> Vec<HidKeyboardInfo> {
    classify_hid_interfaces(&all_hid_interfaces()).0
}

/// Проверяет, относится ли `(VID, PID)` к мыши (включая 2.4 ГГц ресивер мыши с макро-клавиатурным HID-интерфейсом).
pub fn is_mouse_device(vid: u16, pid: u16) -> bool {
    classify_hid_interfaces(&all_hid_interfaces())
        .1
        .contains(&(vid, pid))
}

/// Проверяет, подключена ли хотя бы одна HID-клавиатура указанного производителя (`VID`).
pub fn has_keyboard_vendor(vid: u16) -> bool {
    connected_keyboards().iter().any(|k| k.vid == vid)
}

/// Возвращает отсортированный снимок `(VID, PID)` подключённых клавиатур для отслеживания переподключения.
pub fn keyboard_signature() -> Vec<(u16, u16)> {
    let mut sig: Vec<(u16, u16)> = connected_keyboards()
        .into_iter()
        .map(|k| (k.vid, k.pid))
        .collect();
    sig.sort_unstable();
    sig.dedup();
    sig
}

#[cfg(test)]
mod tests {
    use super::*;

    fn iface(
        vid: u16,
        pid: u16,
        usage_page: u16,
        usage: u16,
        has_output_leds: bool,
        path: &str,
        name: &str,
    ) -> HidDeviceInfo {
        HidDeviceInfo {
            vid,
            pid,
            usage_page,
            usage,
            in_len: 9,
            out_len: if has_output_leds { 2 } else { 0 },
            has_output_leds,
            path: path.to_ascii_lowercase(),
            name: name.to_string(),
        }
    }

    #[test]
    fn excludes_composite_24ghz_mouse_with_macro_keyboard_and_leds() {
        let ifaces = vec![
            iface(0x25A7, 0xFA7B, 0x0001, 0x0002, false, r"\\?\hid#vid_25a7&pid_fa7b&mi_00#7&1234", "2.4G Wireless Mouse"),
            iface(0x25A7, 0xFA7B, 0x0001, 0x0006, true, r"\\?\hid#vid_25a7&pid_fa7b&mi_01&col01#7&5678", "2.4G Wireless Receiver"),
        ];
        let (kbs, mice) = classify_hid_interfaces(&ifaces);
        assert!(kbs.is_empty());
        assert!(mice.contains(&(0x25A7, 0xFA7B)));
    }

    #[test]
    fn excludes_single_interface_mouse_dongle() {
        let ifaces = vec![
            iface(0x1111, 0x2222, 0x0001, 0x0002, false, r"\\?\hid#vid_1111&pid_2222&col01#7&1", "Wireless Gaming Receiver"),
            iface(0x1111, 0x2222, 0x0001, 0x0006, true, r"\\?\hid#vid_1111&pid_2222&col02#7&2", "Wireless Gaming Receiver"),
        ];
        let (kbs, mice) = classify_hid_interfaces(&ifaces);
        assert!(kbs.is_empty());
        assert!(mice.contains(&(0x1111, 0x2222)));
    }

    #[test]
    fn includes_wired_keyboard_and_keeps_product_name() {
        let ifaces = vec![
            iface(0x3434, 0x0361, 0x0001, 0x0006, true, r"\\?\hid#vid_3434&pid_0361&mi_00#7&1", ""),
            iface(0x3434, 0x0361, 0xFF60, 0x0061, false, r"\\?\hid#vid_3434&pid_0361&mi_01#7&2", "Keychron Q1"),
        ];
        let (kbs, mice) = classify_hid_interfaces(&ifaces);
        assert!(!mice.contains(&(0x3434, 0x0361)));
        assert_eq!(kbs.len(), 1);
        assert_eq!(kbs[0].name, "Keychron Q1");
    }

    #[test]
    fn keeps_qmk_keyboard_with_mousekeys() {
        let ifaces = vec![
            iface(0xFEED, 0x0001, 0x0001, 0x0006, true, r"\\?\hid#vid_feed&pid_0001&mi_00#7&1", "Custom QMK Board"),
            iface(0xFEED, 0x0001, 0x0001, 0x0002, false, r"\\?\hid#vid_feed&pid_0001&mi_01#7&2", "Custom QMK Board"),
        ];
        let (kbs, mice) = classify_hid_interfaces(&ifaces);
        assert!(!mice.contains(&(0xFEED, 0x0001)));
        assert_eq!(kbs.len(), 1);
    }
}
