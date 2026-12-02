//! Клиент SteelSeries GG / Engine 3 GameSense API через локальный HTTP (`coreProps.json`).

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::keylight::effects::{Engine, LedPoint, Rgb};
use crate::keylight::Prefs;

const GAME: &str = "TUNE_NATIVE";

const ZONES: [(&str, &str, f32, f32); 4] = [
    ("TUNE_F", "function-keys", 0.5, 1.0),
    ("TUNE_NUM", "number-keys", 0.2, 0.78),
    ("TUNE_MAIN", "main-keyboard", 0.5, 0.45),
    ("TUNE_ARROWS", "arrows", 0.85, 0.15),
];

pub struct Client {
    agent: ureq::Agent,
    base_url: String,
    points: Vec<LedPoint>,
    scratch: Vec<Rgb>,
    last_sent: Vec<Rgb>,
    last_heartbeat: Instant,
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
    pub fn connect() -> Result<Self, String> {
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

        for &(event, zone, _, _) in &ZONES {
            let bind = json!({
                "game": GAME,
                "event": event,
                "value_optional": true,
                "handlers": [{
                    "device-type": "rgb-per-key-zones",
                    "zone": zone,
                    "mode": "context-color",
                    "context-frame-key": "color"
                }]
            });
            let _ = agent
                .post(&format!("{base_url}/bind_game_event"))
                .header("Content-Type", "application/json")
                .send(bind.to_string());
        }

        let points = ZONES
            .iter()
            .map(|&(_, _, x, y)| LedPoint { x, y, key: None })
            .collect();

        Ok(Self {
            agent,
            base_url,
            points,
            scratch: vec![Rgb::BLACK; ZONES.len()],
            last_sent: Vec::new(),
            last_heartbeat: Instant::now(),
        })
    }

    pub fn device_summary(&self) -> (String, usize) {
        ("Клавиатура SteelSeries".into(), ZONES.len())
    }

    pub fn apply(&mut self, engine: &Engine, prefs: &Prefs, cover: Rgb, accent: Rgb) -> Result<(), String> {
        engine.render(&self.points, &mut self.scratch, prefs, cover, accent);
        if self.scratch == self.last_sent {
            self.heartbeat()?;
            return Ok(());
        }

        for (i, &(event, _, _, _)) in ZONES.iter().enumerate() {
            let rgb = self.scratch[i];
            if self.last_sent.get(i).is_some_and(|&prev| prev == rgb) {
                continue;
            }
            let payload = json!({
                "game": GAME,
                "event": event,
                "data": {
                    "frame": {
                        "color": { "red": rgb.r, "green": rgb.g, "blue": rgb.b }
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

    pub fn restore(&mut self) {
        let body = json!({ "game": GAME });
        let _ = self
            .agent
            .post(&format!("{}/remove_game", self.base_url))
            .header("Content-Type", "application/json")
            .send(body.to_string());
        self.last_sent.clear();
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.restore();
    }
}
