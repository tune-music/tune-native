//! Клиент Razer Chroma SDK REST API (`http://localhost:54235/razer/chromasdk`) через уже подключённый `ureq`.

use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::keylight::effects::{Engine, LedPoint, Rgb};
use crate::keylight::hid::has_keyboard_vendor;
use crate::keylight::layout::{key_grid_pos, KeyId, GRID_COLS, GRID_ROWS};
use crate::keylight::Prefs;

const RAZER_VID: u16 = 0x1532;
const INIT_URL: &str = "http://localhost:54235/razer/chromasdk";
const TOTAL_CELLS: usize = GRID_ROWS * GRID_COLS;

pub struct Client {
    agent: ureq::Agent,
    session_uri: String,
    points: Vec<LedPoint>,
    scratch: Vec<Rgb>,
    last_sent: Vec<Rgb>,
    last_heartbeat: Instant,
}

impl Client {
    pub fn connect(require_hid_keyboard: bool) -> Result<Self, String> {
        if require_hid_keyboard && !has_keyboard_vendor(RAZER_VID) {
            return Err("Клавиатура Razer не подключена".into());
        }
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_connect(Some(Duration::from_millis(250)))
            .timeout_global(Some(Duration::from_millis(500)))
            .http_status_as_error(false)
            .build()
            .into();

        let body = json!({
            "title": "Tune Native",
            "description": "Светомузыка и подсветка текста треков",
            "author": {
                "name": "Tune",
                "contact": "https://tune-music.github.io/tune/"
            },
            "device_supported": ["keyboard"],
            "category": "application"
        });

        let mut resp = agent
            .post(INIT_URL)
            .header("Content-Type", "application/json")
            .send(body.to_string())
            .map_err(|e| format!("Razer Chroma недоступен: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("Razer Chroma ответил {}", resp.status()));
        }
        let text = resp.body_mut().read_to_string().map_err(|e| e.to_string())?;
        let parsed: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        let uri = parsed["uri"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "Razer Chroma не вернул URI сессии".to_string())?
            .to_string();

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
            session_uri: uri,
            points,
            scratch: vec![Rgb::BLACK; TOTAL_CELLS],
            last_sent: Vec::new(),
            last_heartbeat: Instant::now(),
        })
    }

    pub fn is_alive(&self) -> bool {
        has_keyboard_vendor(RAZER_VID)
    }

    pub fn device_summary(&self) -> (String, usize) {
        ("Клавиатура Razer Chroma".into(), TOTAL_CELLS)
    }

    pub fn apply(&mut self, engine: &Engine, prefs: &Prefs, cover: Rgb, accent: Rgb) -> Result<(), String> {
        engine.render(&self.points, &mut self.scratch, prefs, cover, accent);
        if self.scratch == self.last_sent {
            if self.last_heartbeat.elapsed() >= Duration::from_secs(5) {
                self.heartbeat()?;
            }
            return Ok(());
        }

        let mut rows = Vec::with_capacity(GRID_ROWS);
        for r in 0..GRID_ROWS {
            let mut cols = Vec::with_capacity(GRID_COLS);
            for c in 0..GRID_COLS {
                let rgb = self.scratch[r * GRID_COLS + c];
                // Razer Chroma REST принимает BGR: 0x00BBGGRR.
                let bgr = ((rgb.b as u32) << 16) | ((rgb.g as u32) << 8) | (rgb.r as u32);
                cols.push(bgr);
            }
            rows.push(cols);
        }

        let payload = json!({
            "effect": "CHROMA_CUSTOM",
            "param": rows
        });
        let resp = self
            .agent
            .put(&format!("{}/keyboard", self.session_uri))
            .header("Content-Type", "application/json")
            .send(payload.to_string())
            .map_err(|e| format!("Razer Chroma: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("Razer Chroma вернул {}", resp.status()));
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
        let resp = self
            .agent
            .put(&format!("{}/heartbeat", self.session_uri))
            .send_empty()
            .map_err(|e| format!("Razer Chroma heartbeat: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("Razer Chroma heartbeat вернул {}", resp.status()));
        }
        self.last_heartbeat = Instant::now();
        Ok(())
    }

    pub fn restore(&mut self) {
        let _ = self.agent.delete(&self.session_uri).call();
        self.last_sent.clear();
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.restore();
    }
}
