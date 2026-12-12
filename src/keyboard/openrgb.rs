//! Лёгкий TCP-клиент OpenRGB SDK (протоколы v0–v4) без внешних зависимостей.
//! По умолчанию подключается к `127.0.0.1:6742`, находит клавиатуры (`device_type == 5`),
//! читает 2D-матрицу и имена клавиш и отправляет кадры через `UPDATE_LEDS`.

use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::time::Duration;

use crate::keylight::effects::{Engine, LedPoint, Rgb};
use crate::keylight::layout::parse_openrgb_led_name;
use crate::keylight::Prefs;

const MAGIC: [u8; 4] = *b"ORGB";
const DEVICE_TYPE_KEYBOARD: i32 = 5;

const PKT_CONTROLLER_COUNT: u32 = 0;
const PKT_CONTROLLER_DATA: u32 = 1;
const PKT_PROTOCOL_VERSION: u32 = 40;
const PKT_SET_CLIENT_NAME: u32 = 50;
const PKT_DEVICE_LIST_UPDATED: u32 = 100;
const PKT_UPDATE_LEDS: u32 = 1050;
const PKT_SET_CUSTOM_MODE: u32 = 1100;
const PKT_UPDATE_MODE: u32 = 1101;

const MAX_PROTO: u32 = 4;

#[derive(Clone, Debug)]
struct ParsedMode {
    name: String,
    value: i32,
    flags: u32,
    speed_min: u32,
    speed_max: u32,
    brightness_min: u32,
    brightness_max: u32,
    colors_min: u32,
    colors_max: u32,
    speed: u32,
    brightness: u32,
    direction: u32,
    color_mode: u32,
    colors: Vec<Rgb>,
}

struct KeyboardDev {
    dev_id: u32,
    proto: u32,
    name: String,
    points: Vec<LedPoint>,
    original_colors: Vec<Rgb>,
    original_mode: Option<(i32, ParsedMode)>,
    direct_mode: Option<(i32, ParsedMode)>,
    scratch: Vec<Rgb>,
    last_sent: Vec<Rgb>,
}

pub struct Client {
    stream: TcpStream,
    devices: Vec<KeyboardDev>,
}

impl Client {
    pub fn connect(addr_str: &str) -> Result<Self, String> {
        let addr = resolve_addr(addr_str)?;
        let stream = TcpStream::connect_timeout(&addr, Duration::from_millis(350))
            .map_err(|e| format!("OpenRGB недоступен ({addr}): {e}"))?;
        let _ = stream.set_nodelay(true);
        let _ = stream.set_read_timeout(Some(Duration::from_millis(450)));
        let _ = stream.set_write_timeout(Some(Duration::from_millis(450)));

        let mut conn = Conn { stream };

        // 1. Согласование версии протокола (v0 не отвечает на PKT_PROTOCOL_VERSION).
        conn.send(0, PKT_PROTOCOL_VERSION, &MAX_PROTO.to_le_bytes()).map_err(|e| e.to_string())?;
        let proto = match conn.recv_until(PKT_PROTOCOL_VERSION) {
            Ok(payload) if payload.len() >= 4 => {
                u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]).min(MAX_PROTO)
            }
            _ => 0,
        };

        // 2. Имя клиента.
        conn.send(0, PKT_SET_CLIENT_NAME, b"Tune Native\0").map_err(|e| e.to_string())?;

        // 3. Количество устройств.
        conn.send(0, PKT_CONTROLLER_COUNT, &[]).map_err(|e| e.to_string())?;
        let count_bytes = conn.recv_until(PKT_CONTROLLER_COUNT).map_err(|e| e.to_string())?;
        if count_bytes.len() < 4 {
            return Err("Некорректный ответ OpenRGB о числе устройств".into());
        }
        let count = u32::from_le_bytes([count_bytes[0], count_bytes[1], count_bytes[2], count_bytes[3]]);

        let mut devices = Vec::new();
        for dev_id in 0..count {
            let req_payload = if proto >= 1 { proto.to_le_bytes().to_vec() } else { Vec::new() };
            conn.send(dev_id, PKT_CONTROLLER_DATA, &req_payload).map_err(|e| e.to_string())?;
            let data = conn.recv_until(PKT_CONTROLLER_DATA).map_err(|e| e.to_string())?;
            if let Ok(parsed) = parse_controller_data(&data, proto) {
                if parsed.device_type == DEVICE_TYPE_KEYBOARD && !parsed.leds.is_empty() {
                    let points = build_led_points(&parsed);
                    let mut orig = parsed.colors;
                    orig.resize(parsed.leds.len(), Rgb::BLACK);

                    let original_mode = usize::try_from(parsed.active_mode)
                        .ok()
                        .and_then(|idx| parsed.modes.get(idx).cloned().map(|m| (parsed.active_mode, m)));
                    let direct_mode = parsed
                        .modes
                        .iter()
                        .position(|m| m.name.eq_ignore_ascii_case("Direct"))
                        .map(|idx| (idx as i32, parsed.modes[idx].clone()));

                    if let Some((idx, ref mode)) = direct_mode {
                        send_update_mode(&mut conn.stream, dev_id, proto, idx, mode)
                            .map_err(|e| e.to_string())?;
                    } else {
                        conn.send(dev_id, PKT_SET_CUSTOM_MODE, &[])
                            .map_err(|e| e.to_string())?;
                    }

                    devices.push(KeyboardDev {
                        dev_id,
                        proto,
                        name: parsed.name,
                        points,
                        original_colors: orig,
                        original_mode,
                        direct_mode,
                        scratch: vec![Rgb::BLACK; parsed.leds.len()],
                        last_sent: Vec::new(),
                    });
                }
            }
        }

        if devices.is_empty() {
            return Err("В OpenRGB не найдены клавиатуры с RGB-подсветкой".into());
        }

        Ok(Self {
            stream: conn.stream,
            devices,
        })
    }

    pub fn device_summary(&self) -> (String, usize) {
        let name = self.devices.first().map_or_else(String::new, |d| d.name.clone());
        let leds = self.devices.iter().map(|d| d.points.len()).sum();
        (name, leds)
    }

    pub fn apply(&mut self, engine: &Engine, prefs: &Prefs, cover: Rgb, accent: Rgb) -> io::Result<()> {
        for dev in &mut self.devices {
            engine.render(&dev.points, &mut dev.scratch, prefs, cover, accent);
            if dev.scratch == dev.last_sent {
                continue;
            }
            send_update_leds(&mut self.stream, dev.dev_id, &dev.scratch)?;
            if dev.last_sent.len() != dev.scratch.len() {
                dev.last_sent = dev.scratch.clone();
            } else {
                dev.last_sent.copy_from_slice(&dev.scratch);
            }
        }
        Ok(())
    }

    pub fn is_alive(&mut self) -> bool {
        if self.stream.set_nonblocking(true).is_err() {
            return true;
        }
        let mut alive = true;
        for _ in 0..4 {
            let mut hdr = [0u8; 16];
            match self.stream.read(&mut hdr) {
                Ok(0) => {
                    alive = false;
                    break;
                }
                Ok(n) if n == 16 && hdr[0..4] == MAGIC => {
                    let pkt_id = u32::from_le_bytes([hdr[8], hdr[9], hdr[10], hdr[11]]);
                    let size = u32::from_le_bytes([hdr[12], hdr[13], hdr[14], hdr[15]]) as usize;
                    if size > 0 && size <= 16 * 1024 * 1024 {
                        let _ = self.stream.set_nonblocking(false);
                        let mut dump = vec![0u8; size];
                        let ok = self.stream.read_exact(&mut dump).is_ok();
                        let _ = self.stream.set_nonblocking(true);
                        if !ok {
                            alive = false;
                            break;
                        }
                    }
                    if pkt_id == PKT_DEVICE_LIST_UPDATED {
                        alive = false;
                        break;
                    }
                }
                Ok(_) => {
                    alive = false;
                    break;
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(_) => {
                    alive = false;
                    break;
                }
            }
        }
        let _ = self.stream.set_nonblocking(false);
        alive
    }

    pub fn resume(&mut self) {
        for dev in &mut self.devices {
            if let Some((idx, ref mode)) = dev.direct_mode {
                let _ = send_update_mode(&mut self.stream, dev.dev_id, dev.proto, idx, mode);
            } else {
                let _ = send_packet(&mut self.stream, dev.dev_id, PKT_SET_CUSTOM_MODE, &[]);
            }
            dev.last_sent.clear();
        }
    }

    pub fn restore(&mut self) {
        for dev in &mut self.devices {
            if let Some((idx, ref mode)) = dev.original_mode {
                let _ = send_update_mode(&mut self.stream, dev.dev_id, dev.proto, idx, mode);
            }
            let _ = send_update_leds(&mut self.stream, dev.dev_id, &dev.original_colors);
            dev.last_sent.clear();
        }
    }
}

fn resolve_addr(s: &str) -> Result<SocketAddr, String> {
    let trimmed = s.trim();
    let target = if trimmed.is_empty() { "127.0.0.1:6742" } else { trimmed };
    target
        .to_socket_addrs()
        .map_err(|e| format!("Неверный адрес OpenRGB ({target}): {e}"))?
        .next()
        .ok_or_else(|| format!("Не удалось разобрать адрес OpenRGB: {target}"))
}

fn send_packet(stream: &mut TcpStream, dev_id: u32, pkt_id: u32, payload: &[u8]) -> io::Result<()> {
    let mut header = [0u8; 16];
    header[0..4].copy_from_slice(&MAGIC);
    header[4..8].copy_from_slice(&dev_id.to_le_bytes());
    header[8..12].copy_from_slice(&pkt_id.to_le_bytes());
    header[12..16].copy_from_slice(&(payload.len() as u32).to_le_bytes());
    stream.write_all(&header)?;
    if !payload.is_empty() {
        stream.write_all(payload)?;
    }
    Ok(())
}

fn send_update_leds(stream: &mut TcpStream, dev_id: u32, colors: &[Rgb]) -> io::Result<()> {
    let count = colors.len().min(u16::MAX as usize);
    let data_size = (6 + 4 * count) as u32;
    let mut payload = Vec::with_capacity(data_size as usize);
    payload.extend_from_slice(&data_size.to_le_bytes());
    payload.extend_from_slice(&(count as u16).to_le_bytes());
    for c in &colors[..count] {
        payload.push(c.r);
        payload.push(c.g);
        payload.push(c.b);
        payload.push(0);
    }
    send_packet(stream, dev_id, PKT_UPDATE_LEDS, &payload)
}

fn send_update_mode(
    stream: &mut TcpStream,
    dev_id: u32,
    proto: u32,
    mode_idx: i32,
    mode: &ParsedMode,
) -> io::Result<()> {
    let mut payload = Vec::with_capacity(96);
    payload.extend_from_slice(&0u32.to_le_bytes()); // placeholder for data_size
    payload.extend_from_slice(&mode_idx.to_le_bytes());

    let name_bytes = mode.name.as_bytes();
    let name_len = (name_bytes.len() + 1) as u16;
    payload.extend_from_slice(&name_len.to_le_bytes());
    payload.extend_from_slice(name_bytes);
    payload.push(0);

    payload.extend_from_slice(&mode.value.to_le_bytes());
    payload.extend_from_slice(&mode.flags.to_le_bytes());
    payload.extend_from_slice(&mode.speed_min.to_le_bytes());
    payload.extend_from_slice(&mode.speed_max.to_le_bytes());
    if proto >= 3 {
        payload.extend_from_slice(&mode.brightness_min.to_le_bytes());
        payload.extend_from_slice(&mode.brightness_max.to_le_bytes());
    }
    payload.extend_from_slice(&mode.colors_min.to_le_bytes());
    payload.extend_from_slice(&mode.colors_max.to_le_bytes());
    payload.extend_from_slice(&mode.speed.to_le_bytes());
    if proto >= 3 {
        payload.extend_from_slice(&mode.brightness.to_le_bytes());
    }
    payload.extend_from_slice(&mode.direction.to_le_bytes());
    payload.extend_from_slice(&mode.color_mode.to_le_bytes());
    let num_colors = mode.colors.len().min(u16::MAX as usize);
    payload.extend_from_slice(&(num_colors as u16).to_le_bytes());
    for c in &mode.colors[..num_colors] {
        payload.push(c.r);
        payload.push(c.g);
        payload.push(c.b);
        payload.push(0);
    }

    let data_size = payload.len() as u32;
    payload[0..4].copy_from_slice(&data_size.to_le_bytes());
    send_packet(stream, dev_id, PKT_UPDATE_MODE, &payload)
}

struct Conn {
    stream: TcpStream,
}

impl Conn {
    fn send(&mut self, dev_id: u32, pkt_id: u32, payload: &[u8]) -> io::Result<()> {
        send_packet(&mut self.stream, dev_id, pkt_id, payload)
    }

    fn recv_until(&mut self, expected_pkt: u32) -> io::Result<Vec<u8>> {
        for _ in 0..8 {
            let mut header = [0u8; 16];
            self.stream.read_exact(&mut header)?;
            if header[0..4] != MAGIC {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "Неверный заголовок OpenRGB"));
            }
            let pkt_id = u32::from_le_bytes([header[8], header[9], header[10], header[11]]);
            let size = u32::from_le_bytes([header[12], header[13], header[14], header[15]]) as usize;
            if size > 16 * 1024 * 1024 {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "Слишком большой пакет OpenRGB"));
            }
            let mut buf = vec![0u8; size];
            if size > 0 {
                self.stream.read_exact(&mut buf)?;
            }
            if pkt_id == PKT_DEVICE_LIST_UPDATED {
                continue;
            }
            if pkt_id == expected_pkt {
                return Ok(buf);
            }
        }
        Err(io::Error::new(io::ErrorKind::TimedOut, "Таймаут ожидания ответа OpenRGB"))
    }
}

struct ParsedZone {
    leds_count: u32,
    matrix: Option<(u32, u32, Vec<u32>)>,
}

struct ParsedController {
    device_type: i32,
    name: String,
    active_mode: i32,
    modes: Vec<ParsedMode>,
    zones: Vec<ParsedZone>,
    leds: Vec<String>,
    colors: Vec<Rgb>,
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn read_bytes(&mut self, n: usize) -> Result<&'a [u8], ()> {
        let end = self.pos.checked_add(n).ok_or(())?;
        let slice = self.data.get(self.pos..end).ok_or(())?;
        self.pos = end;
        Ok(slice)
    }

    fn read_u16(&mut self) -> Result<u16, ()> {
        let b = self.read_bytes(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    fn read_u32(&mut self) -> Result<u32, ()> {
        let b = self.read_bytes(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_i32(&mut self) -> Result<i32, ()> {
        let b = self.read_bytes(4)?;
        Ok(i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_string(&mut self) -> Result<String, ()> {
        let len = self.read_u16()? as usize;
        let bytes = self.read_bytes(len)?;
        let text = bytes.split(|&b| b == 0).next().unwrap_or(bytes);
        Ok(String::from_utf8_lossy(text).into_owned())
    }

    fn read_rgb(&mut self) -> Result<Rgb, ()> {
        let b = self.read_bytes(4)?;
        Ok(Rgb::new(b[0], b[1], b[2]))
    }
}

fn parse_controller_data(raw: &[u8], proto: u32) -> Result<ParsedController, ()> {
    let mut r = Reader { data: raw, pos: 0 };
    let _data_size = r.read_u32()?;
    let device_type = r.read_i32()?;
    let name = r.read_string()?;
    if proto >= 1 {
        let _vendor = r.read_string()?;
    }
    let _description = r.read_string()?;
    let _version = r.read_string()?;
    let _serial = r.read_string()?;
    let _location = r.read_string()?;

    let num_modes = r.read_u16()?;
    let active_mode = r.read_i32()?;
    let mut modes = Vec::with_capacity(num_modes as usize);
    for _ in 0..num_modes {
        let mode_name = r.read_string()?;
        let value = r.read_i32()?;
        let flags = r.read_u32()?;
        let speed_min = r.read_u32()?;
        let speed_max = r.read_u32()?;
        let (brightness_min, brightness_max) = if proto >= 3 {
            (r.read_u32()?, r.read_u32()?)
        } else {
            (0, 0)
        };
        let colors_min = r.read_u32()?;
        let colors_max = r.read_u32()?;
        let speed = r.read_u32()?;
        let brightness = if proto >= 3 { r.read_u32()? } else { 0 };
        let direction = r.read_u32()?;
        let color_mode = r.read_u32()?;
        let mode_colors = r.read_u16()?;
        let mut mc = Vec::with_capacity(mode_colors as usize);
        for _ in 0..mode_colors {
            mc.push(r.read_rgb()?);
        }
        modes.push(ParsedMode {
            name: mode_name,
            value,
            flags,
            speed_min,
            speed_max,
            brightness_min,
            brightness_max,
            colors_min,
            colors_max,
            speed,
            brightness,
            direction,
            color_mode,
            colors: mc,
        });
    }

    let num_zones = r.read_u16()?;
    let mut zones = Vec::with_capacity(num_zones as usize);
    for _ in 0..num_zones {
        let _zone_name = r.read_string()?;
        let _zone_type = r.read_i32()?;
        let _leds_min = r.read_u32()?;
        let _leds_max = r.read_u32()?;
        let leds_count = r.read_u32()?;
        let matrix_len = r.read_u16()?;
        let matrix = if matrix_len >= 8 {
            let height = r.read_u32()?;
            let width = r.read_u32()?;
            let expected_cells = (matrix_len as usize - 8) / 4;
            let mut cells = Vec::with_capacity(expected_cells);
            for _ in 0..expected_cells {
                cells.push(r.read_u32()?);
            }
            Some((height, width, cells))
        } else {
            if matrix_len > 0 {
                let _ = r.read_bytes(matrix_len as usize)?;
            }
            None
        };
        if proto >= 4 {
            let num_segments = r.read_u16()?;
            for _ in 0..num_segments {
                let _seg_name = r.read_string()?;
                let _seg_type = r.read_i32()?;
                let _start_idx = r.read_u32()?;
                let _seg_leds_count = r.read_u32()?;
            }
        }
        zones.push(ParsedZone { leds_count, matrix });
    }

    let num_leds = r.read_u16()?;
    let mut leds = Vec::with_capacity(num_leds as usize);
    for _ in 0..num_leds {
        let led_name = r.read_string()?;
        let _led_value = r.read_u32()?;
        leds.push(led_name);
    }

    let num_colors = r.read_u16()?;
    let mut colors = Vec::with_capacity(num_colors as usize);
    for _ in 0..num_colors {
        colors.push(r.read_rgb()?);
    }

    Ok(ParsedController {
        device_type,
        name,
        active_mode,
        modes,
        zones,
        leds,
        colors,
    })
}

fn build_led_points(ctrl: &ParsedController) -> Vec<LedPoint> {
    let total = ctrl.leds.len();
    let mut coords: Vec<Option<(f32, f32)>> = vec![None; total];
    let mut zone_offset = 0usize;

    for zone in &ctrl.zones {
        if let Some((h, w, ref map)) = zone.matrix {
            let h_denom = (h.saturating_sub(1)).max(1) as f32;
            let w_denom = (w.saturating_sub(1)).max(1) as f32;
            for row in 0..h {
                for col in 0..w {
                    let cell_idx = (row * w + col) as usize;
                    let Some(&local_led) = map.get(cell_idx) else { continue };
                    if local_led == u32::MAX {
                        continue;
                    }
                    let global_idx = zone_offset + local_led as usize;
                    if let Some(slot) = coords.get_mut(global_idx) {
                        let x = col as f32 / w_denom;
                        let y = 1.0 - (row as f32 / h_denom);
                        *slot = Some((x, y));
                    }
                }
            }
        }
        zone_offset = zone_offset.saturating_add(zone.leds_count as usize);
    }

    let denom = (total.saturating_sub(1)).max(1) as f32;
    ctrl.leds
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let (x, y) = coords[i].unwrap_or((i as f32 / denom, 0.5));
            LedPoint {
                x,
                y,
                key: parse_openrgb_led_name(name),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    fn push_str(buf: &mut Vec<u8>, s: &str) {
        let len = (s.len() + 1) as u16;
        buf.extend_from_slice(&len.to_le_bytes());
        buf.extend_from_slice(s.as_bytes());
        buf.push(0);
    }

    #[test]
    fn openrgb_handshake_matrix_and_restore() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let received_packets = Arc::new(Mutex::new(Vec::<(u32, Vec<u8>)>::new()));
        let rec_clone = received_packets.clone();

        let server = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let read_pkt = |s: &mut TcpStream| -> Option<(u32, u32, Vec<u8>)> {
                let mut h = [0u8; 16];
                if s.read_exact(&mut h).is_err() {
                    return None;
                }
                let dev = u32::from_le_bytes([h[4], h[5], h[6], h[7]]);
                let id = u32::from_le_bytes([h[8], h[9], h[10], h[11]]);
                let sz = u32::from_le_bytes([h[12], h[13], h[14], h[15]]) as usize;
                let mut body = vec![0u8; sz];
                if sz > 0 {
                    s.read_exact(&mut body).unwrap();
                }
                Some((dev, id, body))
            };

            while let Some((dev, id, body)) = read_pkt(&mut sock) {
                rec_clone.lock().unwrap().push((id, body.clone()));
                match id {
                    PKT_PROTOCOL_VERSION => send_packet(&mut sock, 0, PKT_PROTOCOL_VERSION, &4u32.to_le_bytes()).unwrap(),
                    PKT_SET_CLIENT_NAME => {}
                    PKT_CONTROLLER_COUNT => send_packet(&mut sock, 0, PKT_CONTROLLER_COUNT, &1u32.to_le_bytes()).unwrap(),
                    PKT_CONTROLLER_DATA => {
                        let mut c = Vec::new();
                        c.extend_from_slice(&DEVICE_TYPE_KEYBOARD.to_le_bytes());
                        push_str(&mut c, "MockBoard");
                        push_str(&mut c, "Vendor");
                        push_str(&mut c, "Desc");
                        push_str(&mut c, "1.0");
                        push_str(&mut c, "SN");
                        push_str(&mut c, "USB");
                        c.extend_from_slice(&2u16.to_le_bytes()); // num_modes
                        c.extend_from_slice(&0i32.to_le_bytes()); // active_mode = 0 ("Static")
                        for mode_name in ["Static", "Direct"] {
                            push_str(&mut c, mode_name);
                            c.extend_from_slice(&0i32.to_le_bytes()); // value
                            c.extend_from_slice(&0u32.to_le_bytes()); // flags
                            c.extend_from_slice(&0u32.to_le_bytes()); // speed_min
                            c.extend_from_slice(&0u32.to_le_bytes()); // speed_max
                            c.extend_from_slice(&0u32.to_le_bytes()); // b_min (v3)
                            c.extend_from_slice(&100u32.to_le_bytes()); // b_max (v3)
                            c.extend_from_slice(&0u32.to_le_bytes()); // c_min
                            c.extend_from_slice(&0u32.to_le_bytes()); // c_max
                            c.extend_from_slice(&0u32.to_le_bytes()); // speed
                            c.extend_from_slice(&100u32.to_le_bytes()); // brightness (v3)
                            c.extend_from_slice(&0u32.to_le_bytes()); // direction
                            c.extend_from_slice(&0u32.to_le_bytes()); // color_mode
                            c.extend_from_slice(&0u16.to_le_bytes()); // mode colors
                        }
                        c.extend_from_slice(&1u16.to_le_bytes()); // num_zones
                        push_str(&mut c, "Keyboard");
                        c.extend_from_slice(&2i32.to_le_bytes()); // Matrix
                        c.extend_from_slice(&4u32.to_le_bytes());
                        c.extend_from_slice(&4u32.to_le_bytes());
                        c.extend_from_slice(&4u32.to_le_bytes()); // leds_count
                        // 2x2 matrix: (4 cells * 4) + 8 = 24
                        c.extend_from_slice(&24u16.to_le_bytes());
                        c.extend_from_slice(&2u32.to_le_bytes()); // h
                        c.extend_from_slice(&2u32.to_le_bytes()); // w
                        for idx in 0u32..4 {
                            c.extend_from_slice(&idx.to_le_bytes());
                        }
                        c.extend_from_slice(&0u16.to_le_bytes()); // num_segments (v4)
                        c.extend_from_slice(&4u16.to_le_bytes()); // num_leds
                        for n in ["Key: Q", "Key: W", "Key: A", "Key: S"] {
                            push_str(&mut c, n);
                            c.extend_from_slice(&0u32.to_le_bytes());
                        }
                        c.extend_from_slice(&4u16.to_le_bytes()); // num_colors
                        for _ in 0..4 {
                            c.extend_from_slice(&[10, 20, 30, 0]);
                        }
                        let mut full = Vec::with_capacity(4 + c.len());
                        full.extend_from_slice(&((c.len() + 4) as u32).to_le_bytes());
                        full.extend_from_slice(&c);
                        send_packet(&mut sock, dev, PKT_CONTROLLER_DATA, &full).unwrap();
                    }
                    _ => {}
                }
            }
        });

        let mut client = Client::connect(&addr).unwrap();
        let (name, leds) = client.device_summary();
        assert_eq!(name, "MockBoard");
        assert_eq!(leds, 4);

        assert!(client.is_alive());
        let mut prefs = Prefs::default();
        prefs.enabled = true;
        let mut engine = Engine::new();
        engine.step(0.033, &[0.8; 16], 1.0, true, &prefs, None, 0.0);
        client.apply(&engine, &prefs, Rgb::new(100, 150, 255), Rgb::new(255, 200, 0)).unwrap();
        client.restore();
        drop(client);
        server.join().unwrap();

        let pkts = received_packets.lock().unwrap();
        let mode_updates: Vec<_> = pkts.iter().filter(|(id, _)| *id == PKT_UPDATE_MODE).collect();
        assert_eq!(mode_updates.len(), 2);
        // Первый PKT_UPDATE_MODE должен включить Direct (индекс 1), второй — вернуть Static (индекс 0).
        assert_eq!(i32::from_le_bytes(mode_updates[0].1[4..8].try_into().unwrap()), 1);
        assert_eq!(i32::from_le_bytes(mode_updates[1].1[4..8].try_into().unwrap()), 0);

        let updates: Vec<_> = pkts.iter().filter(|(id, _)| *id == PKT_UPDATE_LEDS).collect();
        assert_eq!(updates.len(), 2);
        // Последний UPDATE_LEDS должен вернуть исходный цвет (10, 20, 30).
        let restore_payload = &updates[1].1;
        assert_eq!(&restore_payload[6..10], &[10, 20, 30, 0]);
    }
}
