//! Клиент SteelSeries GG / Engine 3 GameSense API через локальный HTTP (`coreProps.json`).
//! Использует поклавишную 22×6 карту (`rgb-per-key-zones` + `mode: "bitmap"`).

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::keylight::effects::{Engine, LedPoint, Rgb};
use crate::keylight::hid::has_keyboard_vendor;
use crate::keylight::layout::{key_grid_pos, KeyId, GRID_COLS, GRID_ROWS};
use crate::keylight::Prefs;

const STEELSERIES_VID: u16 = 0x1038;
const GAME: &str = "TUNE_NATIVE";
const EVENT_BITMAP: &str = "TUNE_BITMAP";
const TOTAL_CELLS: usize = GRID_ROWS * GRID_COLS; // 22 * 6 = 132

pub struct Client {
    agent: ureq::Agent,
    base_url: String,
    points: Vec<LedPoint>,
    scratch: Vec<Rgb>,
    last_sent: Vec<Rgb>,
    last_heartbeat: Instant,
    active: bool,
}

fn find_address() -> Option<String> {
    let base = std::env::var_os("PROGRAMDATA").map(PathBuf::from)?;
    let candidates = [
        base.join("SteelSeries").join("SteelSeries Engine 3").join("coreProps.json"),
        base.join("SteelSeries").join("GG").join("coreProps.json"),
    ];
    for path in candidates {
        let Ok(bytes) = fs::read(path) else { continue };
        let Ok(val) = serde_json::from_slice::<Value>(&bytes) else { continue };
        if let Some(addr) = val["address"].as_str().filter(|s| !s.is_empty()) {
            return Some(format!("http://{addr}"));
        }
    }
    None
}

impl Client {
    pub fn connect(require_hid_keyboard: bool) -> Result<Self, String> {
        if require_hid_keyboard && !has_keyboard_vendor(STEELSERIES_VID) {
            return Err("Клавиатура SteelSeries не подключена".into());
        }
        let base_url = find_address().ok_or_else(|| "SteelSeries GG не запущен".to_string())?;
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_connect(Some(Duration::from_millis(200)))
            .timeout_global(Some(Duration::from_millis(450)))
            .http_status_as_error(false)
            .build()
            .into();

        let meta = json!({
            "game": GAME,
            "game_display_name": "Tune Native",
            "developer": "Tune"
        });
        let resp = agent
            .post(&format!("{base_url}/game_metadata"))
            .header("Content-Type", "application/json")
            .send(meta.to_string())
            .map_err(|e| format!("SteelSeries GG недоступен: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("SteelSeries GG ответил {}", resp.status()));
        }

        let bind = json!({
            "game": GAME,
            "event": EVENT_BITMAP,
            "value_optional": true,
            "handlers": [{
                "device-type": "rgb-per-key-zones",
                "zone": "all",
                "mode": "bitmap"
            }]
        });
        let bind_resp = agent
            .post(&format!("{base_url}/bind_game_event"))
            .header("Content-Type", "application/json")
            .send(bind.to_string())
            .map_err(|e| format!("SteelSeries GG bind: {e}"))?;
        if !bind_resp.status().is_success() {
            return Err(format!("SteelSeries GG bind ответил {}", bind_resp.status()));
        }

        let mut key_grid: [Option<KeyId>; TOTAL_CELLS] = [None; TOTAL_CELLS];
        for key in KeyId::ALL {
            let (r, c) = key_grid_pos(key);
            if r < GRID_ROWS && c < GRID_COLS {
                key_grid[r * GRID_COLS + c] = Some(key);
            }
        }

        let mut points = Vec::with_capacity(TOTAL_CELLS);
        for row in 0..GRID_ROWS {
            for col in 0..GRID_COLS {
                points.push(LedPoint {
                    x: col as f32 / (GRID_COLS - 1) as f32,
                    y: 1.0 - (row as f32 / (GRID_ROWS - 1) as f32),
                    key: key_grid[row * GRID_COLS + col],
                });
            }
        }

        Ok(Self {
            agent,
            base_url,
            points,
            scratch: vec![Rgb::BLACK; TOTAL_CELLS],
            last_sent: Vec::new(),
            last_heartbeat: Instant::now(),
            active: true,
        })
    }

    pub fn is_alive(&self) -> bool {
        has_keyboard_vendor(STEELSERIES_VID)
    }

    pub fn device_summary(&self) -> (String, usize) {
        ("Клавиатура SteelSeries".into(), TOTAL_CELLS)
    }

    pub fn apply(&mut self, engine: &Engine, prefs: &Prefs, cover: Rgb, accent: Rgb) -> Result<(), String> {
        engine.render(&self.points, &mut self.scratch, prefs, cover, accent);
        if self.scratch == self.last_sent {
            self.heartbeat()?;
            return Ok(());
        }

        let bitmap: Vec<[u8; 3]> = self
            .scratch
            .iter()
            .map(|c| [c.r, c.g, c.b])
            .collect();
        let payload = json!({
            "game": GAME,
            "event": EVENT_BITMAP,
            "data": {
                "frame": {
                    "bitmap": bitmap
                }
            }
        });
        let resp = self
            .agent
            .post(&format!("{}/game_event", self.base_url))
            .header("Content-Type", "application/json")
            .send(payload.to_string())
            .map_err(|e| format!("SteelSeries GG: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("SteelSeries GG вернул {}", resp.status()));
        }

        self.last_heartbeat = Instant::now();
        if self.last_sent.len() != self.scratch.len() {
            self.last_sent = self.scratch.clone();
        } else {
            self.last_sent.copy_from_slice(&self.scratch);
        }
        Ok(())
    }

    pub fn heartbeat(&mut self) -> Result<(), String> {
        if self.last_heartbeat.elapsed() < Duration::from_secs(5) {
            return Ok(());
        }
        let body = json!({ "game": GAME });
        let resp = self
            .agent
            .post(&format!("{}/game_heartbeat", self.base_url))
            .header("Content-Type", "application/json")
            .send(body.to_string())
            .map_err(|e| format!("SteelSeries heartbeat: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("SteelSeries heartbeat вернул {}", resp.status()));
        }
        self.last_heartbeat = Instant::now();
        Ok(())
    }

    pub fn resume(&mut self) {
        self.last_sent.clear();
        self.active = true;
    }

    pub fn restore(&mut self) {
        if !self.active {
            return;
        }
        let body = json!({ "game": GAME });
        let _ = self
            .agent
            .post(&format!("{}/remove_game", self.base_url))
            .header("Content-Type", "application/json")
            .send(body.to_string());
        self.last_sent.clear();
        self.active = false;
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.restore();
    }
}
