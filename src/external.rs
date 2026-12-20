//! Сторонние источники аудио для недоступных или отсутствующих в Яндексе треков,
//! а также ручной выбор варианта из других сервисов («Другие источники»).
//!
//! Повторяет логику мобильных версий Tune:
//! - Tier 1: ВКонтакте (если подключён), MP3uk, Hitmotop, LMusic, MP3.pm, JioSaavn, SoundCloud.
//! - Tier 2: Audius, Invidious (только автопоиск).

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine;
use serde_json::{json, Value};
use ureq::ResponseExt;

use crate::api::{self, Track};

const HIT_TTL: Duration = Duration::from_secs(25 * 60);
const MISS_TTL: Duration = Duration::from_secs(60);
const SC_ID_TTL_SECS: u64 = 24 * 60 * 60;
const INVIDIOUS_TTL: Duration = Duration::from_secs(6 * 60 * 60);
const MAX_DOWNLOAD_BYTES: usize = 128 * 1024 * 1024;
const MANUAL_SEARCH_DEADLINE: Duration = Duration::from_secs(6);

const VK_APP_ID: &str = "6287487";
const VK_API_VERSION: &str = "5.289";
const JIOSAAVN_DES_KEY: &[u8; 8] = b"38346591";
const WEB_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/134.0.0.0 Safari/537.36";
const DEFAULT_SC_PROXY: &str = "https://tune-sc-proxy.netlify.app";

const UNWANTED_VARIANT_TOKENS: &[&str] = &[
    "cover", "live", "karaoke", "instrumental", "remix", "slowed", "reverb",
    "sped up", "nightcore", "8d", "bass boosted", "кавер", "минус", "ремикс",
    "замедлен", "концерт",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Source {
    Vk,
    Mp3uk,
    Hitmotop,
    LMusic,
    Mp3Pm,
    JioSaavn,
    SoundCloud,
    Audius,
    Invidious,
}

impl Source {
    pub const ALL: [Source; 9] = [
        Source::Vk,
        Source::Mp3uk,
        Source::Hitmotop,
        Source::LMusic,
        Source::Mp3Pm,
        Source::JioSaavn,
        Source::SoundCloud,
        Source::Audius,
        Source::Invidious,
    ];

    pub fn short_name(self) -> &'static str {
        match self {
            Source::Vk => "VK",
            Source::Mp3uk => "MP3uk",
            Source::Hitmotop => "Hitmotop",
            Source::LMusic => "LMusic",
            Source::Mp3Pm => "MP3.pm",
            Source::JioSaavn => "JioSaavn",
            Source::SoundCloud => "SoundCloud",
            Source::Audius => "Audius",
            Source::Invidious => "Invidious",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Source::Vk => "ВКонтакте",
            Source::Mp3uk => "MP3uk",
            Source::Hitmotop => "Hitmotop",
            Source::LMusic => "LMusic",
            Source::Mp3Pm => "MP3.pm",
            Source::JioSaavn => "JioSaavn",
            Source::SoundCloud => "SoundCloud",
            Source::Audius => "Audius",
            Source::Invidious => "Invidious",
        }
    }

    pub fn code(self) -> &'static str {
        match self {
            Source::Vk => "vk",
            Source::Mp3uk => "mp3uk",
            Source::Hitmotop => "hitmotop",
            Source::LMusic => "lmusic",
            Source::Mp3Pm => "mp3pm",
            Source::JioSaavn => "jiosaavn",
            Source::SoundCloud => "soundcloud",
            Source::Audius => "audius",
            Source::Invidious => "invidious",
        }
    }

    pub fn from_code(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|src| src.code().eq_ignore_ascii_case(s.trim()))
    }
}

#[derive(Clone, Debug)]
pub struct Candidate {
    pub id: String,
    pub title: String,
    pub artist: String,
    pub duration_ms: u64,
    pub source: Source,
    pub stream_url: Option<String>,
    pub headers: Vec<(String, String)>,
    pub is_hls: bool,
}

#[derive(Clone, Debug)]
pub struct Hit {
    pub source: Source,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub title: String,
    pub artist: String,
    pub duration_ms: u64,
    pub is_hls: bool,
    #[allow(dead_code)]
    pub supports_range: bool,
    pub fetched_at: Instant,
}

#[derive(Clone, Debug)]
pub struct SoundCloudTranscoding {
    pub url: String,
    pub is_hls: bool,
    pub priority: u8,
}

#[derive(Clone, Debug)]
pub struct AudioOption {
    pub candidate: Candidate,
    pub score: i32,
    pub sc_transcodings: Vec<SoundCloudTranscoding>,
    pub sc_auth: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HlsSegment {
    pub url: String,
    pub key_url: Option<String>,
    pub iv: Option<[u8; 16]>,
    pub sequence: u64,
}

#[derive(Clone, Debug)]
pub struct VkSession {
    pub cookie: String,
    pub token: String,
    pub expires_sec: u64,
    pub user_name: String,
}

#[derive(Clone, Debug)]
pub struct PinnedRecord {
    pub source: Source,
    pub url: String,
    pub title: String,
    pub artist: String,
    pub duration_ms: u64,
    pub codec: String,
}

struct StreamProbeResult {
    ok: bool,
    supports_range: bool,
}

#[derive(Default)]
struct State {
    initialized: bool,
    positive_cache: HashMap<String, Hit>,
    negative_cache: HashMap<String, Instant>,
    hls_playlist_cache: HashMap<String, (String, Instant)>,
    options_cache: HashMap<String, (Vec<AudioOption>, Instant)>,
    pinned_hits: HashMap<String, Hit>,
    pinned_records: HashMap<String, PinnedRecord>,
    active_sources: HashMap<String, Source>,
    saved_sources: HashMap<String, Source>,
    vk_session: Option<VkSession>,
    sc_client_id: Option<(String, u64)>,
    invidious_hosts: (Vec<String>, Option<Instant>),
}

static STATE: OnceLock<Mutex<State>> = OnceLock::new();
static VK_LOCK: Mutex<()> = Mutex::new(());
static SC_LOCK: Mutex<()> = Mutex::new(());

fn state() -> &'static Mutex<State> {
    STATE.get_or_init(|| Mutex::new(State::default()))
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn pinned_dir() -> PathBuf {
    api::data_dir().join("pinned_ext")
}

fn safe_id(id: &str) -> String {
    id.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect()
}

fn read_json_file(name: &str) -> Option<Value> {
    let bytes = fs::read(api::data_dir().join(name)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn write_json_file(name: &str, value: &Value) {
    let dir = api::data_dir();
    if fs::create_dir_all(&dir).is_err() {
        return;
    }
    let tmp = dir.join(format!("{name}.tmp"));
    if fs::write(&tmp, value.to_string()).is_ok() {
        let _ = fs::rename(&tmp, dir.join(name));
    }
}

fn load_vk_session_from_disk() -> Option<VkSession> {
    let v = read_json_file("vk_session.json")?;
    let cookie = v["cookie"].as_str().unwrap_or_default().to_string();
    let token = v["token"].as_str().unwrap_or_default().to_string();
    let expires_sec = v["expiresSec"].as_u64().unwrap_or(0);
    let user_name = v["userName"].as_str().unwrap_or_default().to_string();
    (!cookie.is_empty() || !token.is_empty()).then_some(VkSession { cookie, token, expires_sec, user_name })
}

/// Загружает с диска сессию ВК, закреплённые треки и историю источников.
pub fn init() {
    let mut st = state().lock().unwrap();
    if st.initialized {
        return;
    }
    st.initialized = true;

    st.vk_session = load_vk_session_from_disk();

    if let Some(v) = read_json_file("sc_client.json") {
        if let (Some(id), Some(at)) = (v["id"].as_str(), v["at"].as_u64()) {
            if !id.is_empty() {
                st.sc_client_id = Some((id.to_string(), at));
            }
        }
    }

    if let Some(obj) = read_json_file("ext_sources.json").and_then(|v| v.as_object().cloned()) {
        for (track_id, code) in obj {
            if let Some(src) = code.as_str().and_then(Source::from_code) {
                st.saved_sources.insert(track_id, src);
            }
        }
    }

    if let Some(obj) = read_json_file("pinned_external.json").and_then(|v| v.as_object().cloned()) {
        for (track_id, item) in obj {
            let Some(src) = item["source"].as_str().and_then(Source::from_code) else { continue };
            let url = item["url"].as_str().unwrap_or_default().to_string();
            let title = item["title"].as_str().unwrap_or_default().to_string();
            let artist = item["artist"].as_str().unwrap_or_default().to_string();
            let duration_ms = item["durationMs"].as_u64().unwrap_or(0);
            let codec = item["codec"].as_str().filter(|s| !s.is_empty()).unwrap_or("mp3").to_string();
            let path = pinned_dir().join(format!("{}.{}", safe_id(&track_id), safe_id(&codec)));
            if path.exists() {
                st.pinned_records.insert(track_id, PinnedRecord { source: src, url, title, artist, duration_ms, codec });
            }
        }
    }
}

fn save_pinned_records(records: &HashMap<String, PinnedRecord>) {
    let mut map = serde_json::Map::new();
    for (id, rec) in records {
        map.insert(
            id.clone(),
            json!({
                "source": rec.source.code(),
                "url": rec.url,
                "title": rec.title,
                "artist": rec.artist,
                "durationMs": rec.duration_ms,
                "codec": rec.codec,
            }),
        );
    }
    write_json_file("pinned_external.json", &Value::Object(map));
}

fn save_sources_map(sources: &HashMap<String, Source>) {
    let mut map = serde_json::Map::new();
    for (id, src) in sources {
        map.insert(id.clone(), Value::String(src.code().to_string()));
    }
    write_json_file("ext_sources.json", &Value::Object(map));
}

pub fn active_source(track_id: &str) -> Option<Source> {
    init();
    state().lock().unwrap().active_sources.get(track_id).copied()
}

pub fn set_active(track_id: &str, source: Source) {
    init();
    state().lock().unwrap().active_sources.insert(track_id.to_string(), source);
}

pub fn clear_active(track_id: Option<&str>) {
    init();
    let mut st = state().lock().unwrap();
    match track_id {
        Some(id) => {
            st.active_sources.remove(id);
        }
        None => st.active_sources.clear(),
    }
}

pub fn remember_source(track_id: &str, source: Source) {
    init();
    let mut st = state().lock().unwrap();
    st.active_sources.insert(track_id.to_string(), source);
    st.saved_sources.insert(track_id.to_string(), source);
    let snapshot = st.saved_sources.clone();
    drop(st);
    save_sources_map(&snapshot);
}

pub fn has_pinned(track_id: &str) -> bool {
    init();
    let st = state().lock().unwrap();
    st.pinned_records.contains_key(track_id) || st.pinned_hits.contains_key(track_id)
}

pub fn pinned_file(track_id: &str) -> Option<(PathBuf, String, Source)> {
    init();
    let st = state().lock().unwrap();
    let rec = st.pinned_records.get(track_id)?;
    let path = pinned_dir().join(format!("{}.{}", safe_id(track_id), safe_id(&rec.codec)));
    path.exists().then(|| (path, rec.codec.clone(), rec.source))
}

pub fn active_hit_url(track_id: &str) -> Option<String> {
    init();
    let st = state().lock().unwrap();
    if let Some(hit) = st.pinned_hits.get(track_id) {
        return Some(hit.url.clone());
    }
    if let Some(rec) = st.pinned_records.get(track_id) {
        if !rec.url.is_empty() {
            return Some(rec.url.clone());
        }
    }
    st.positive_cache.get(track_id).map(|h| h.url.clone())
}

pub fn vk_account_name() -> Option<String> {
    init();
    let st = state().lock().unwrap();
    let s = st.vk_session.as_ref()?;
    if s.cookie.is_empty() && s.token.is_empty() {
        return None;
    }
    Some(if s.user_name.trim().is_empty() { "Подключён".to_string() } else { s.user_name.clone() })
}

pub fn has_vk_session() -> bool {
    init();
    state().lock().unwrap().vk_session.as_ref().is_some_and(|s| !s.cookie.is_empty() || !s.token.is_empty())
}

pub fn reload_vk_session() {
    init();
    let _guard = VK_LOCK.lock().unwrap();
    let loaded = load_vk_session_from_disk();
    let mut st = state().lock().unwrap();
    st.vk_session = loaded;
    st.options_cache.clear();
    st.negative_cache.clear();
    st.hls_playlist_cache.clear();
}

pub fn save_vk_session(session: VkSession) {
    init();
    let _guard = VK_LOCK.lock().unwrap();
    let display = if session.user_name.trim().is_empty() { "Подключён".to_string() } else { session.user_name.trim().to_string() };
    let stored = VkSession { user_name: display.clone(), ..session };
    write_json_file(
        "vk_session.json",
        &json!({
            "cookie": stored.cookie,
            "token": stored.token,
            "expiresSec": stored.expires_sec,
            "userName": display,
        }),
    );
    let mut st = state().lock().unwrap();
    st.vk_session = Some(stored);
    st.options_cache.clear();
    st.negative_cache.clear();
    st.hls_playlist_cache.clear();
}

pub fn clear_vk_session() {
    init();
    let _guard = VK_LOCK.lock().unwrap();
    let _ = fs::remove_file(api::data_dir().join("vk_session.json"));
    let mut st = state().lock().unwrap();
    st.vk_session = None;
    drop(st);
    clear_cache();
}

pub fn clear_cache() {
    init();
    let mut st = state().lock().unwrap();
    st.positive_cache.clear();
    st.pinned_hits.clear();
    st.options_cache.clear();
    st.negative_cache.clear();
    st.hls_playlist_cache.clear();
    st.active_sources.clear();
}

// --- HTTP helpers -------------------------------------------------------------------------------

fn log_url_label(url: &str) -> String {
    let without_scheme = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://")).unwrap_or(url);
    let no_query = without_scheme.split(&['?', '#'][..]).next().unwrap_or(without_scheme);
    no_query.chars().take(96).collect()
}

fn is_sc_proxy_url(url: &str) -> bool {
    sc_proxy_base().is_some_and(|base| url.starts_with(&base))
}

fn url_host(url: &str) -> Option<&str> {
    let rest = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://"))?;
    let authority = rest.split(&['/', '?', '#'][..]).next()?;
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    let host = host_port.split(':').next().unwrap_or(host_port);
    (!host.is_empty()).then_some(host)
}

pub fn is_soundcloud_media_host(url: &str) -> bool {
    let Some(host) = url_host(url).map(|h| h.to_ascii_lowercase()) else {
        return false;
    };
    host == "sndcdn.com"
        || host.ends_with(".sndcdn.com")
        || host == "soundcloud.cloud"
        || host.ends_with(".soundcloud.cloud")
}

pub fn parse_content_range_total(header: &str) -> Option<usize> {
    let raw = header.rsplit('/').next()?.trim();
    if raw.is_empty() || raw == "*" {
        return None;
    }
    raw.parse::<usize>().ok()
}

fn sc_chunk_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .ip_family(ureq::config::IpFamily::Ipv4Only)
        .max_idle_connections(0)
        .timeout_connect(Some(Duration::from_secs(5)))
        .timeout_per_read(Some(Duration::from_secs(5)))
        .http_status_as_error(false)
        .build()
        .into()
}

fn sc_proxy_agent(connect_secs: u64, read_secs: u64) -> ureq::Agent {
    ureq::Agent::config_builder()
        .ip_family(ureq::config::IpFamily::Ipv4Only)
        .timeout_connect(Some(Duration::from_secs(connect_secs)))
        .timeout_per_read(Some(Duration::from_secs(read_secs)))
        .http_status_as_error(false)
        .build()
        .into()
}

fn agent_for_url(url: &str, connect_secs: u64, read_secs: u64) -> ureq::Agent {
    if is_sc_proxy_url(url) || is_soundcloud_media_host(url) {
        sc_proxy_agent(connect_secs, read_secs)
    } else {
        ureq::Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(connect_secs)))
            .timeout_per_read(Some(Duration::from_secs(read_secs)))
            .http_status_as_error(false)
            .build()
            .into()
    }
}

fn search_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(4)))
        .timeout_per_read(Some(Duration::from_secs(10)))
        .http_status_as_error(false)
        .build()
        .into()
}

fn encode_url(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            b' ' => "+".to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn encode_path(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

pub fn resolve_https_url(raw: &str, base_url: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with("https://") {
        return Some(trimmed.to_string());
    }
    if trimmed.starts_with("http://") {
        return None;
    }
    if trimmed.starts_with("//") {
        return Some(format!("https:{trimmed}"));
    }
    let scheme_end = base_url.find("://")?;
    let rest = &base_url[scheme_end + 3..];
    let host_end = rest.find('/').map_or(base_url.len(), |i| scheme_end + 3 + i);
    let origin = &base_url[..host_end];
    if trimmed.starts_with('/') {
        let out = format!("{origin}{trimmed}");
        return out.starts_with("https://").then_some(out);
    }
    let base_no_q = base_url.split(&['?', '#'][..]).next().unwrap_or(base_url);
    let dir = match base_no_q.rfind('/') {
        Some(idx) if idx >= host_end => &base_no_q[..=idx],
        _ => return origin.starts_with("https://").then(|| format!("{origin}/{trimmed}")),
    };
    let out = format!("{dir}{trimmed}");
    out.starts_with("https://").then_some(out)
}

fn get_bytes(url: &str, headers: &[(&str, &str)], max_bytes: usize) -> Option<Vec<u8>> {
    if !url.starts_with("https://") {
        return None;
    }
    let mut req = agent_for_url(url, 5, 10).get(url);
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let mut resp = match req.call() {
        Ok(r) => r,
        Err(e) => {
            if is_sc_proxy_url(url) {
                api::log(&format!("sc-proxy get_bytes {}: {e}", log_url_label(url)));
            }
            return None;
        }
    };
    if !resp.status().is_success() {
        if is_sc_proxy_url(url) {
            api::log(&format!("sc-proxy get_bytes {}: HTTP {}", log_url_label(url), resp.status().as_u16()));
        }
        return None;
    }
    resp.body_mut().with_config().limit(max_bytes as u64).read_to_vec().ok()
}

fn get_text_with_final_url(url: &str, headers: &[(&str, &str)], max_bytes: usize, timeout_secs: u64) -> (u16, Option<String>, String) {
    if !url.starts_with("https://") {
        return (0, None, url.to_string());
    }
    let proxied = is_sc_proxy_url(url);
    let agent = agent_for_url(url, if proxied { 5 } else { 4 }, timeout_secs);
    let mut req = agent.get(url);
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let mut resp = match req.call() {
        Ok(r) => r,
        Err(e) => {
            if proxied {
                api::log(&format!("sc-proxy get {}: {e}", log_url_label(url)));
            }
            return (0, None, url.to_string());
        }
    };
    let final_url = resp.get_uri().to_string();
    let status = resp.status().as_u16();
    if !(200..300).contains(&status) {
        if proxied {
            api::log(&format!("sc-proxy get {}: HTTP {status}", log_url_label(url)));
        }
        return (status, None, final_url);
    }
    let text = resp.body_mut().with_config().limit(max_bytes as u64).read_to_string().ok();
    (status, text, final_url)
}

fn get_text(url: &str, headers: &[(&str, &str)], max_bytes: usize) -> Option<String> {
    get_text_with_final_url(url, headers, max_bytes, 10).1
}

fn get_json_with_status(url: &str, headers: &[(&str, &str)]) -> (u16, Option<Value>) {
    let (status, text, _) = get_text_with_final_url(url, headers, 1024 * 1024, 10);
    let json = text.and_then(|t| serde_json::from_str(&t).ok());
    (status, json)
}

fn get_json(url: &str, headers: &[(&str, &str)]) -> Option<Value> {
    get_json_with_status(url, headers).1
}

fn post_form(agent: &ureq::Agent, url: &str, headers: &[(&str, &str)], form: &[(&str, &str)]) -> Option<Value> {
    if !url.starts_with("https://") {
        return None;
    }
    let mut req = agent.post(url);
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let mut resp = req.send_form(form.iter().copied()).ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let text = resp.body_mut().with_config().limit(1024 * 1024).read_to_string().ok()?;
    serde_json::from_str(&text).ok()
}

fn probe_stream(url: &str, headers: &[(String, String)], require_full_get: bool) -> StreamProbeResult {
    if !url.starts_with("https://") {
        return StreamProbeResult { ok: false, supports_range: false };
    }
    let proxied = is_sc_proxy_url(url);
    let mut req = agent_for_url(url, if proxied { 5 } else { 4 }, 10).get(url);
    if !require_full_get {
        req = req.header("Range", "bytes=0-1");
    }
    for (k, v) in headers {
        req = req.header(k.as_str(), v.as_str());
    }
    let resp = match req.call() {
        Ok(r) => r,
        Err(e) => {
            if proxied {
                api::log(&format!("sc-proxy probe {}: {e}", log_url_label(url)));
            }
            return StreamProbeResult { ok: false, supports_range: false };
        }
    };
    let code = resp.status().as_u16();
    if code != 200 && code != 206 {
        if proxied {
            api::log(&format!("sc-proxy probe {}: HTTP {code}", log_url_label(url)));
        }
        return StreamProbeResult { ok: false, supports_range: false };
    }
    let ct = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let ct = ct.split(';').next().unwrap_or_default().trim();
    if ct.starts_with("text/") || ct == "application/json" || ct == "application/xml" {
        return StreamProbeResult { ok: false, supports_range: false };
    }
    let ok = ct.is_empty()
        || ct.starts_with("audio/")
        || ct == "video/mp4"
        || ct == "application/octet-stream"
        || ct == "binary/octet-stream";
    let supports_range = if require_full_get { true } else { code == 206 };
    StreamProbeResult { ok, supports_range }
}

// --- Text normalization, HTML parsing & Scoring -------------------------------------------------

pub fn unescape_html(text: &str) -> String {
    if !text.contains('&') {
        return text.to_string();
    }
    let basic = text
        .replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#039;", "'")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&nbsp;", " ");
    let mut out = String::with_capacity(basic.len());
    let mut rest = basic.as_str();
    while let Some(pos) = rest.find("&#") {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + 2..];
        if let Some(semi) = after.find(';').filter(|&i| i > 0 && i <= 10) {
            let num = &after[..semi];
            let code = if let Some(hex) = num.strip_prefix('x').or_else(|| num.strip_prefix('X')) {
                u32::from_str_radix(hex, 16).ok()
            } else {
                num.parse::<u32>().ok()
            };
            if let Some(ch) = code.and_then(char::from_u32) {
                out.push(ch);
                rest = &after[semi + 1..];
                continue;
            }
        }
        out.push_str("&#");
        rest = after;
    }
    out.push_str(rest);
    out
}

fn is_combining_mark(c: char) -> bool {
    matches!(c as u32, 0x0300..=0x036F | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF | 0x20D0..=0x20FF | 0xFE20..=0xFE2F)
}

pub fn normalize_text(text: &str) -> String {
    let mut normalized = String::with_capacity(text.len());
    let mut prev_space = true;
    for ch in text.chars() {
        if is_combining_mark(ch) {
            continue;
        }
        for lower in ch.to_lowercase() {
            let c = if lower == 'ё' { 'е' } else { lower };
            if c.is_alphanumeric() {
                normalized.push(c);
                prev_space = false;
            } else if !prev_space {
                normalized.push(' ');
                prev_space = true;
            }
        }
    }
    normalized.trim().to_string()
}

pub fn strip_parens(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut depth_round = 0usize;
    let mut depth_sq = 0usize;
    for ch in text.chars() {
        match ch {
            '(' => depth_round += 1,
            ')' => {
                if depth_round > 0 {
                    depth_round -= 1;
                }
            }
            '[' => depth_sq += 1,
            ']' => {
                if depth_sq > 0 {
                    depth_sq -= 1;
                }
            }
            _ if depth_round == 0 && depth_sq == 0 => out.push(ch),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn parse_duration_ms(text: Option<&str>) -> u64 {
    let Some(text) = text else { return 0 };
    let mut seconds = 0u64;
    let mut count = 0usize;
    for part in text.trim().split(':') {
        let Ok(v) = part.trim().parse::<u64>() else { return 0 };
        seconds = seconds.saturating_mul(60).saturating_add(v);
        count += 1;
    }
    if !(2..=3).contains(&count) {
        return 0;
    }
    seconds.saturating_mul(1000)
}

fn extract_attr<'a>(block: &'a str, name: &str) -> Option<&'a str> {
    for quote in ['"', '\''] {
        let needle = format!("{name}={quote}");
        if let Some(idx) = block.find(&needle) {
            let after = &block[idx + needle.len()..];
            if let Some(end) = after.find(quote) {
                return Some(&after[..end]);
            }
        }
    }
    None
}

fn extract_class_text<'a>(block: &'a str, class_substr: &str) -> Option<&'a str> {
    let idx = block.find(class_substr)?;
    let after_class = &block[idx..];
    let gt = after_class.find('>')?;
    let content = &after_class[gt + 1..];
    let lt = content.find('<')?;
    Some(&content[..lt])
}

pub fn parse_lmusic_html(html: &str) -> Vec<Candidate> {
    let mut chunks = html.split("class=\"c-card-mp3 ");
    let _ = chunks.next();
    chunks
        .filter_map(|block| {
            let id = extract_attr(block, "data-mp3_id").filter(|s| !s.trim().is_empty())?.to_string();
            let artist = unescape_html(extract_attr(block, "data-artist_name").unwrap_or_default()).trim().to_string();
            let title = unescape_html(extract_attr(block, "data-song_name").unwrap_or_default()).trim().to_string();
            if title.is_empty() {
                return None;
            }
            let raw_src = extract_attr(block, "data-src_url").unwrap_or_default().trim();
            let url = if raw_src.starts_with("https://") {
                raw_src.to_string()
            } else if raw_src.starts_with('/') {
                format!("https://lmusic.kz{raw_src}")
            } else {
                format!("https://lmusic.kz/api/stream/{id}")
            };
            let duration_ms = parse_duration_ms(extract_class_text(block, "c-card-mp3__duration"));
            Some(Candidate {
                id,
                title,
                artist,
                duration_ms,
                source: Source::LMusic,
                stream_url: Some(url),
                headers: Vec::new(),
                is_hls: false,
            })
        })
        .collect()
}

pub fn parse_mp3pm_html(html: &str) -> Vec<Candidate> {
    let mut out = Vec::new();
    let mut rest = html;
    let marker = "<li class=\"cplayer-sound-item\"";
    while let Some(start) = rest.find(marker) {
        let after = &rest[start..];
        let end = after.find("</li>").unwrap_or(after.len());
        let item = &after[..end];
        rest = &after[end..];

        let Some(id) = extract_attr(item, "data-sound-id").filter(|s| !s.trim().is_empty()) else { continue };
        let Some(raw_url) = extract_attr(item, "data-sound-url") else { continue };
        let url = unescape_html(raw_url).trim().to_string();
        if !url.starts_with("https://") {
            continue;
        }
        let artist = unescape_html(extract_class_text(item, "cplayer-data-sound-author").unwrap_or_default()).trim().to_string();
        let title = unescape_html(extract_class_text(item, "cplayer-data-sound-title").unwrap_or_default()).trim().to_string();
        if title.is_empty() {
            continue;
        }
        let duration_ms = parse_duration_ms(extract_class_text(item, "cplayer-data-sound-time"));
        out.push(Candidate {
            id: id.to_string(),
            title,
            artist,
            duration_ms,
            source: Source::Mp3Pm,
            stream_url: Some(url),
            headers: Vec::new(),
            is_hls: false,
        });
    }
    out
}

pub fn parse_mp3uk_html(html: &str, base_url: &str) -> Vec<Candidate> {
    let mut chunks = html.split("class=\"track-item ");
    let _ = chunks.next();
    chunks
        .filter_map(|block| {
            let raw_track = unescape_html(extract_attr(block, "data-track")?).trim().to_string();
            if raw_track.is_empty() {
                return None;
            }
            let url = resolve_https_url(&raw_track, base_url)?;
            let title = unescape_html(extract_attr(block, "data-title").unwrap_or_default()).trim().to_string();
            if title.is_empty() {
                return None;
            }
            let artist = unescape_html(extract_attr(block, "data-artist").unwrap_or_default()).trim().to_string();
            let duration_ms = parse_duration_ms(extract_class_text(block, "track-time"));
            Some(Candidate {
                id: raw_track,
                title,
                artist,
                duration_ms,
                source: Source::Mp3uk,
                stream_url: Some(url),
                headers: Vec::new(),
                is_hls: false,
            })
        })
        .collect()
}

pub fn parse_hitmotop_html(html: &str) -> Vec<Candidate> {
    let mut chunks = html.split("class=\"tracks__item");
    let _ = chunks.next();
    chunks
        .filter_map(|block| {
            let raw_meta = extract_attr(block, "data-musmeta")?;
            let json: Value = serde_json::from_str(&unescape_html(raw_meta)).ok()?;
            let raw_url = json["url"].as_str().unwrap_or_default().trim();
            let url = resolve_https_url(raw_url, "https://rus.hitmotop.com/")?;
            let title = unescape_html(json["title"].as_str().unwrap_or_default()).trim().to_string();
            if title.is_empty() {
                return None;
            }
            let artist = unescape_html(json["artist"].as_str().unwrap_or_default()).trim().to_string();
            let id = json["id"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .map(str::to_string)
                .or_else(|| json["id"].as_u64().map(|n| n.to_string()))
                .unwrap_or_else(|| url.clone());
            let duration_ms = parse_duration_ms(extract_class_text(block, "track__fulltime"));
            Some(Candidate {
                id,
                title,
                artist,
                duration_ms,
                source: Source::Hitmotop,
                stream_url: Some(url),
                headers: Vec::new(),
                is_hls: false,
            })
        })
        .collect()
}

fn track_artists(track: &Track) -> Vec<String> {
    if !track.artist_list.is_empty() {
        track.artist_list.iter().map(|(name, _)| name.clone()).collect()
    } else if !track.artists.trim().is_empty() {
        track.artists.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()
    } else {
        Vec::new()
    }
}

pub fn score_candidate(track: &Track, candidate: &Candidate) -> i32 {
    let track_dur_ms = track.duration.as_millis() as u64;
    if track_dur_ms > 0 && candidate.duration_ms > 0 {
        let diff = track_dur_ms.abs_diff(candidate.duration_ms);
        let max_diff = 12_000u64.max((track_dur_ms as f64 * 0.08) as u64);
        if diff > max_diff {
            return -1;
        }
    }

    let raw_track_norm = normalize_text(&track.title);
    let stripped_norm = normalize_text(&strip_parens(&track.title));
    let base_track_norm = if stripped_norm.is_empty() { raw_track_norm.clone() } else { stripped_norm };
    let cand_title_norm = normalize_text(&candidate.title);
    let cand_artist_norm = normalize_text(&candidate.artist);
    if base_track_norm.is_empty() || cand_title_norm.is_empty() {
        return -1;
    }

    let cand_combined = format!(" {cand_title_norm} {cand_artist_norm} ");
    let padded_track = format!(" {raw_track_norm} ");
    for variant in UNWANTED_VARIANT_TOKENS {
        let needle = format!(" {variant} ");
        if cand_combined.contains(&needle) && !padded_track.contains(&needle) {
            return -1;
        }
    }

    let title_tokens: Vec<&str> = base_track_norm.split(' ').filter(|s| !s.is_empty()).collect();
    if title_tokens.is_empty() {
        return -1;
    }
    let padded_cand_title = format!(" {cand_title_norm} ");
    let matched_title_tokens = title_tokens.iter().filter(|t| padded_cand_title.contains(&format!(" {t} "))).count();
    let min_title_tokens = if title_tokens.len() <= 2 {
        title_tokens.len()
    } else {
        ((title_tokens.len() as f64) * 0.7).ceil() as usize
    };
    if matched_title_tokens < min_title_tokens {
        return -1;
    }

    let artists = track_artists(track);
    let mut artist_matched_directly = false;
    if !artists.is_empty() {
        let padded_cand_artist = format!(" {cand_artist_norm} ");
        let mut any_artist = false;
        for artist in &artists {
            let artist_norm = normalize_text(artist);
            if artist_norm.is_empty() {
                continue;
            }
            let mut artist_tokens: Vec<&str> = artist_norm
                .split(' ')
                .filter(|t| t.chars().count() > 1 || artist_norm.chars().count() <= 2)
                .collect();
            if artist_tokens.is_empty() {
                artist_tokens = artist_norm.split(' ').filter(|s| !s.is_empty()).collect();
            }
            if artist_tokens.is_empty() {
                continue;
            }
            let padded_a = format!(" {artist_norm} ");
            if padded_cand_artist.contains(&padded_a)
                || artist_tokens.iter().all(|t| padded_cand_artist.contains(&format!(" {t} ")))
            {
                any_artist = true;
                artist_matched_directly = true;
                break;
            }
            if padded_cand_title.contains(&padded_a)
                || artist_tokens.iter().all(|t| padded_cand_title.contains(&format!(" {t} ")))
            {
                any_artist = true;
                break;
            }
        }
        if !any_artist {
            return -1;
        }
    }

    let mut score = 40i32;
    score += if cand_title_norm == raw_track_norm || cand_title_norm == base_track_norm {
        30
    } else if cand_title_norm.contains(&base_track_norm) {
        24
    } else {
        ((matched_title_tokens * 20) / title_tokens.len()) as i32
    };
    if artist_matched_directly {
        score += 20;
    }
    if track_dur_ms > 0 && candidate.duration_ms > 0 {
        let diff = track_dur_ms.abs_diff(candidate.duration_ms);
        if diff <= 3_000 {
            score += 15;
        } else if diff <= 7_000 {
            score += 8;
        }
    }
    if score >= 60 { score } else { -1 }
}

pub fn score_loose_candidate(track: &Track, candidate: &Candidate) -> i32 {
    let strict = score_candidate(track, candidate);
    if strict >= 0 {
        return strict;
    }

    let stripped_norm = normalize_text(&strip_parens(&track.title));
    let base_track_norm = if stripped_norm.is_empty() { normalize_text(&track.title) } else { stripped_norm };
    let cand_title_norm = normalize_text(&candidate.title);
    let cand_artist_norm = normalize_text(&candidate.artist);
    if base_track_norm.is_empty() || cand_title_norm.is_empty() {
        return -1;
    }

    let mut title_tokens: Vec<&str> = base_track_norm.split(' ').filter(|s| s.chars().count() >= 2).collect();
    if title_tokens.is_empty() {
        title_tokens = base_track_norm.split(' ').filter(|s| !s.is_empty()).collect();
    }
    if title_tokens.is_empty() {
        return -1;
    }

    let cand_all = format!(" {cand_title_norm} {cand_artist_norm} ");
    let matched_title = title_tokens.iter().filter(|t| cand_all.contains(&format!(" {t} "))).count();
    if matched_title == 0 {
        return -1;
    }

    let mut score = ((matched_title * 30) / title_tokens.len()) as i32;
    if format!(" {cand_title_norm} ").contains(&format!(" {base_track_norm} ")) {
        score += 12;
    }
    let artist_match = track_artists(track).iter().any(|artist| {
        let norm = normalize_text(artist);
        if norm.is_empty() {
            return false;
        }
        let mut tokens: Vec<&str> = norm.split(' ').filter(|t| t.chars().count() > 1).collect();
        if tokens.is_empty() {
            tokens = norm.split(' ').filter(|s| !s.is_empty()).collect();
        }
        !tokens.is_empty()
            && (cand_all.contains(&format!(" {norm} "))
                || tokens.iter().all(|t| cand_all.contains(&format!(" {t} "))))
    });
    if artist_match {
        score += 15;
    }
    score.clamp(1, 58)
}

fn rank_candidates(track: &Track, candidates: Vec<Candidate>) -> Vec<Candidate> {
    let mut scored: Vec<(Candidate, i32)> = candidates
        .into_iter()
        .filter_map(|c| {
            let s = score_candidate(track, &c);
            (s >= 0).then_some((c, s))
        })
        .collect();
    scored.sort_by(|a, b| b.1.cmp(&a.1));
    scored.into_iter().map(|(c, _)| c).collect()
}

// --- Crypto, HLS & MPEG-TS demuxing -------------------------------------------------------------

pub fn decrypt_jiosaavn_url(encrypted: &str) -> Option<String> {
    use des::cipher::{BlockDecrypt, KeyInit};

    let clean = encrypted.trim();
    if clean.is_empty() {
        return None;
    }
    let mut bytes = base64::engine::general_purpose::STANDARD.decode(clean).ok()?;
    if bytes.is_empty() || bytes.len() % 8 != 0 {
        return None;
    }
    let cipher = des::Des::new_from_slice(JIOSAAVN_DES_KEY).ok()?;
    for chunk in bytes.chunks_exact_mut(8) {
        let block = des::cipher::generic_array::GenericArray::from_mut_slice(chunk);
        cipher.decrypt_block(block);
    }
    let pad = *bytes.last()? as usize;
    if pad == 0 || pad > 8 || pad > bytes.len() || !bytes[bytes.len() - pad..].iter().all(|&b| b as usize == pad) {
        return None;
    }
    bytes.truncate(bytes.len() - pad);
    let decrypted = String::from_utf8(bytes).ok()?.trim().to_string();
    let https_url = if let Some(rest) = decrypted.strip_prefix("http://") {
        format!("https://{rest}")
    } else {
        decrypted
    };
    https_url.starts_with("https://").then_some(https_url)
}

fn parse_hex_iv(hex: &str) -> Option<[u8; 16]> {
    let clean = hex.trim();
    if clean.is_empty() || clean.len() > 32 {
        return None;
    }
    let padded = format!("{clean:0>32}");
    let mut iv = [0u8; 16];
    for (i, slot) in iv.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&padded[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(iv)
}

pub fn hls_sequence_iv(sequence: u64) -> [u8; 16] {
    let mut iv = [0u8; 16];
    iv[8..16].copy_from_slice(&sequence.to_be_bytes());
    iv
}

pub fn decrypt_aes128_cbc(data: &[u8], key: &[u8; 16], iv: &[u8; 16]) -> Result<Vec<u8>, String> {
    use aes::cipher::{BlockCipherDecrypt, KeyInit};

    if data.is_empty() || data.len() % 16 != 0 {
        return Err("Неверная длина зашифрованного фрагмента".into());
    }
    let cipher = aes::Aes128::new_from_slice(key).map_err(|_| "Неверный ключ потока".to_string())?;
    let mut out = Vec::with_capacity(data.len());
    let mut prev = *iv;
    for chunk in data.chunks_exact(16) {
        let arr: [u8; 16] = chunk.try_into().unwrap();
        let mut block = arr.into();
        cipher.decrypt_block(&mut block);
        let dec: [u8; 16] = block.into();
        for i in 0..16 {
            out.push(dec[i] ^ prev[i]);
        }
        prev = arr;
    }
    let pad = *out.last().unwrap_or(&0) as usize;
    if pad == 0 || pad > 16 || pad > out.len() || !out[out.len() - pad..].iter().all(|&b| b as usize == pad) {
        return Err("Ошибка расшифровки фрагмента потока".into());
    }
    out.truncate(out.len() - pad);
    Ok(out)
}

pub fn parse_hls_segments(m3u8: &str, base_url: &str) -> Vec<HlsSegment> {
    let lines: Vec<&str> = m3u8.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let mut segments = Vec::new();
    for line in &lines {
        if line.starts_with("#EXT-X-MAP") {
            let raw_uri = extract_attr(line, "URI")
                .map(str::to_string)
                .or_else(|| {
                    let after = line.split("URI=").nth(1)?;
                    Some(after.split(',').next()?.trim().trim_matches('"').to_string())
                });
            if let Some(uri) = raw_uri.and_then(|u| resolve_https_url(&u, base_url)) {
                segments.push(HlsSegment { url: uri, key_url: None, iv: None, sequence: 0 });
            }
            break;
        }
    }
    let mut seq = 0u64;
    let mut current_key_url: Option<String> = None;
    let mut current_iv: Option<[u8; 16]> = None;
    for line in &lines {
        if let Some(val) = line.strip_prefix("#EXT-X-MEDIA-SEQUENCE:") {
            seq = val.trim().parse::<u64>().unwrap_or(seq);
            continue;
        }
        if line.starts_with("#EXT-X-KEY") {
            let method = line
                .split("METHOD=")
                .nth(1)
                .and_then(|s| s.split(',').next())
                .unwrap_or("NONE")
                .trim()
                .to_ascii_uppercase();
            match method.as_str() {
                "NONE" => {
                    current_key_url = None;
                    current_iv = None;
                }
                "AES-128" => {
                    let Some(raw_key) = extract_attr(line, "URI") else { return Vec::new() };
                    let Some(key_url) = resolve_https_url(raw_key, base_url) else { return Vec::new() };
                    let iv = if let Some(pos) = line.find("IV=0x").or_else(|| line.find("IV=0X")) {
                        let hex_part = &line[pos + 5..];
                        let hex = hex_part.split(',').next().unwrap_or_default();
                        let Some(parsed) = parse_hex_iv(hex) else { return Vec::new() };
                        Some(parsed)
                    } else {
                        None
                    };
                    current_key_url = Some(key_url);
                    current_iv = iv;
                }
                _ => return Vec::new(),
            }
            continue;
        }
        if line.starts_with('#') {
            continue;
        }
        let Some(seg_url) = resolve_https_url(line, base_url) else { continue };
        segments.push(HlsSegment { url: seg_url, key_url: current_key_url.clone(), iv: current_iv, sequence: seq });
        seq += 1;
    }
    segments
}

fn parse_hls_unencrypted_urls(m3u8: &str, base_url: &str) -> Vec<String> {
    for line in m3u8.lines().map(str::trim) {
        if line.starts_with("#EXT-X-KEY") && !line.to_ascii_uppercase().contains("METHOD=NONE") {
            return Vec::new();
        }
    }
    parse_hls_segments(m3u8, base_url).into_iter().map(|s| s.url).collect()
}

pub fn is_mpeg_ts_stream(data: &[u8]) -> bool {
    data.len() >= 188 && data[0] == 0x47 && (data.len() < 376 || data[188] == 0x47)
}

pub fn extract_mpeg_ts_audio(data: &[u8], audio_pid: &mut Option<u16>, out: &mut impl Write) -> std::io::Result<()> {
    let mut pos = 0usize;
    while pos + 188 <= data.len() {
        if data[pos] != 0x47 {
            pos += 1;
            continue;
        }
        let b1 = data[pos + 1];
        let b2 = data[pos + 2];
        let b3 = data[pos + 3];
        let pusi = (b1 & 0x40) != 0;
        let pid = (((b1 & 0x1F) as u16) << 8) | (b2 as u16);
        let afc = (b3 & 0x30) >> 4;
        let packet_end = pos + 188;
        pos += 188;
        if (afc & 1) == 0 {
            continue;
        }
        let mut offset = packet_end - 188 + 4;
        if (afc & 2) != 0 {
            if offset >= packet_end {
                continue;
            }
            let adapt_len = data[offset] as usize;
            offset += 1 + adapt_len;
        }
        if offset >= packet_end || pid == 0 || pid == 0x1FFF {
            continue;
        }
        if pusi && offset + 9 <= packet_end && data[offset] == 0 && data[offset + 1] == 0 && data[offset + 2] == 1 {
            let stream_id = data[offset + 3];
            if (0xC0..=0xDF).contains(&stream_id) {
                *audio_pid = Some(pid);
                let pes_header_len = 9 + (data[offset + 8] as usize);
                let payload_start = offset + pes_header_len;
                if payload_start < packet_end {
                    out.write_all(&data[payload_start..packet_end])?;
                }
            }
        } else if !pusi && *audio_pid == Some(pid) {
            out.write_all(&data[offset..packet_end])?;
        }
    }
    Ok(())
}

pub fn sniff_codec_bytes(bytes: &[u8]) -> &'static str {
    if bytes.get(4..8) == Some(b"ftyp") {
        "m4a"
    } else if bytes.starts_with(b"fLaC") {
        "flac"
    } else if bytes.starts_with(b"ID3") {
        "mp3"
    } else if bytes.len() >= 2 && bytes[0] == 0xFF && (bytes[1] & 0xF6) == 0xF0 {
        "aac"
    } else if bytes.len() >= 2 && bytes[0] == 0xFF && (bytes[1] & 0xE0) == 0xE0 {
        "mp3"
    } else {
        "mp3"
    }
}

pub fn sniff_codec_file(path: &Path) -> &'static str {
    let mut buf = [0u8; 32];
    if let Ok(mut f) = File::open(path) {
        use std::io::Read;
        if let Ok(n) = f.read(&mut buf) {
            return sniff_codec_bytes(&buf[..n]);
        }
    }
    "mp3"
}

// --- SoundCloud client_id & transcodings --------------------------------------------------------

fn sc_proxy_base() -> Option<String> {
    match std::env::var("TUNE_SC_PROXY") {
        Ok(val) => {
            let trimmed = val.trim();
            if trimmed.is_empty()
                || trimmed.eq_ignore_ascii_case("off")
                || trimmed == "0"
                || trimmed.eq_ignore_ascii_case("none")
            {
                None
            } else if trimmed.starts_with("https://") {
                Some(trimmed.trim_end_matches('/').to_string())
            } else {
                Some(DEFAULT_SC_PROXY.to_string())
            }
        }
        Err(_) => Some(DEFAULT_SC_PROXY.to_string()),
    }
}

fn sc_proxy_media_url(proxy_base: &str, media_url: &str, rewrite_m3u8: bool) -> String {
    let base = proxy_base.trim_end_matches('/');
    let rewrite = if rewrite_m3u8 { "&rewrite=1" } else { "" };
    format!("{base}/sc/media?url={}{rewrite}", encode_path(media_url))
}

fn sc_proxy_hls_url(proxy_base: &str, m3u8_url: &str) -> String {
    let base = proxy_base.trim_end_matches('/');
    format!("{base}/sc/hls?url={}", encode_path(m3u8_url))
}

fn extract_sc_client_id(js: &str) -> Option<String> {
    for needle in ["client_id:\"", "client_id: \"", "client_id="] {
        let mut rest = js;
        while let Some(idx) = rest.find(needle) {
            let after = &rest[idx + needle.len()..];
            let cand: String = after.chars().take(32).collect();
            if cand.len() == 32 && cand.bytes().all(|b| b.is_ascii_alphanumeric()) {
                let next = after.as_bytes().get(32).copied();
                if needle.ends_with('"') && next == Some(b'"') {
                    return Some(cand);
                }
                if needle.ends_with('=') && !next.is_some_and(|b| b.is_ascii_alphanumeric()) {
                    return Some(cand);
                }
            }
            rest = after;
        }
    }
    None
}

fn soundcloud_client_id(force_refresh: bool) -> Option<String> {
    init();
    let _guard = SC_LOCK.lock().unwrap();
    let now = now_secs();
    if !force_refresh {
        if let Some((id, at)) = &state().lock().unwrap().sc_client_id {
            if now.saturating_sub(*at) < SC_ID_TTL_SECS {
                return Some(id.clone());
            }
        }
    }
    let html = get_text("https://soundcloud.com", &[("User-Agent", WEB_UA)], 512 * 1024)?;
    let mut scripts = Vec::new();
    let mut rest = html.as_str();
    while let Some(idx) = rest.find("https://a-v2.sndcdn.com/assets/") {
        let after = &rest[idx..];
        if let Some(end) = after.find(|c: char| c == '"' || c == '\'' || c.is_whitespace()) {
            let url = &after[..end];
            if url.ends_with(".js") {
                scripts.push(url.to_string());
            }
            rest = &after[end..];
        } else {
            break;
        }
    }
    for script_url in scripts.into_iter().rev().take(12) {
        let (_, js_opt, _) = get_text_with_final_url(&script_url, &[("User-Agent", WEB_UA)], 8 * 1024 * 1024, 20);
        let Some(js) = js_opt else { continue };
        if let Some(found) = extract_sc_client_id(&js) {
            write_json_file("sc_client.json", &json!({ "id": found, "at": now }));
            state().lock().unwrap().sc_client_id = Some((found.clone(), now));
            return Some(found);
        }
    }
    None
}

fn select_sc_transcodings(item: &Value) -> Vec<SoundCloudTranscoding> {
    let Some(arr) = item["media"]["transcodings"].as_array() else { return Vec::new() };
    let mut out: Vec<SoundCloudTranscoding> = arr
        .iter()
        .filter_map(|entry| {
            if entry["snipped"].as_bool() == Some(true) {
                return None;
            }
            let url = entry["url"].as_str().filter(|u| u.starts_with("https://"))?.to_string();
            let proto = entry["format"]["protocol"].as_str().unwrap_or_default();
            let mime = entry["format"]["mime_type"].as_str().unwrap_or_default().to_ascii_lowercase();
            let quality = entry["quality"].as_str().unwrap_or_default().to_ascii_lowercase();
            // Ogg/Opus пропускаем: декодер rodio в tune-native поддерживает mp3, aac/m4a и flac.
            let (priority, is_hls) = if proto == "progressive" && (mime.contains("audio/mpeg") || mime.contains("audio/mp4")) {
                (0, false)
            } else if proto == "hls" && mime.starts_with("audio/mpeg") && !mime.contains("mpegurl") {
                (1, true)
            } else if proto == "hls" && mime.contains("audio/mp4") && quality == "sq" {
                (2, true)
            } else if proto == "hls" && mime.contains("audio/mp4") {
                (3, true)
            } else if proto == "hls" && mime.contains("audio/mpegurl") {
                (4, true)
            } else {
                return None;
            };
            Some(SoundCloudTranscoding { url, is_hls, priority })
        })
        .collect();
    out.sort_by_key(|t| t.priority);
    out
}

// --- VK session & API ---------------------------------------------------------------------------

pub fn exchange_vk_web_token(cookie: &str) -> Option<VkSession> {
    if cookie.trim().is_empty() {
        return None;
    }
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_per_read(Some(Duration::from_secs(12)))
        .http_status_as_error(false)
        .build()
        .into();
    let endpoints = [
        ("https://login.vk.ru/?act=web_token", "https://vk.ru", "https://vk.ru/"),
        ("https://login.vk.com/?act=web_token", "https://vk.com", "https://vk.com/"),
    ];
    let mut data: Option<Value> = None;
    for (endpoint, origin, referer) in endpoints {
        let headers = [("Cookie", cookie), ("Origin", origin), ("Referer", referer), ("User-Agent", WEB_UA)];
        if let Some(root) = post_form(&agent, endpoint, &headers, &[("version", "1"), ("app_id", VK_APP_ID)]) {
            let d = &root["data"];
            if d["access_token"].as_str().is_some_and(|t| !t.is_empty()) {
                data = Some(d.clone());
                break;
            }
        }
    }
    let data = data?;
    let token = data["access_token"].as_str()?.to_string();
    let expires_sec = data["expires"].as_u64().unwrap_or(0);
    let mut user_name = String::new();
    let url = format!("https://web.api.vk.ru/method/users.get?v={VK_API_VERSION}&client_id={VK_APP_ID}");
    let headers = [("User-Agent", WEB_UA), ("Origin", "https://vk.ru"), ("Referer", "https://vk.ru/")];
    if let Some(root) = post_form(&agent, &url, &headers, &[("access_token", &token), ("v", VK_API_VERSION), ("client_id", VK_APP_ID), ("lang", "ru")]) {
        if let Some(user) = root["response"].as_array().and_then(|a| a.first()) {
            let first = user["first_name"].as_str().unwrap_or_default().trim();
            let last = user["last_name"].as_str().unwrap_or_default().trim();
            user_name = [first, last].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ");
        }
    }
    Some(VkSession { cookie: cookie.to_string(), token, expires_sec, user_name })
}

fn vk_access_token(force_refresh: bool) -> Option<String> {
    init();
    let _guard = VK_LOCK.lock().unwrap();
    let (token_opt, expires, cookie) = {
        let st = state().lock().unwrap();
        let s = st.vk_session.as_ref()?;
        (s.token.clone(), s.expires_sec, s.cookie.clone())
    };
    let now = now_secs();
    if !force_refresh && !token_opt.is_empty() && (expires == 0 || now + 300 < expires) {
        return Some(token_opt);
    }
    if cookie.trim().is_empty() {
        return (!token_opt.is_empty()).then_some(token_opt);
    }
    let session = exchange_vk_web_token(&cookie)?;
    let tok = session.token.clone();
    drop(_guard);
    save_vk_session(session);
    Some(tok)
}

fn vk_headers() -> Vec<(String, String)> {
    vec![
        ("User-Agent".into(), WEB_UA.into()),
        ("Origin".into(), "https://vk.ru".into()),
        ("Referer".into(), "https://vk.ru/".into()),
    ]
}

fn call_vk_method(method: &str, token: &str, params: &[(&str, &str)]) -> Option<Value> {
    let url = format!("https://web.api.vk.ru/method/{method}?v={VK_API_VERSION}&client_id={VK_APP_ID}");
    let headers = [("User-Agent", WEB_UA), ("Origin", "https://vk.ru"), ("Referer", "https://vk.ru/")];
    let mut form = vec![("access_token", token), ("v", VK_API_VERSION), ("client_id", VK_APP_ID), ("lang", "ru")];
    form.extend_from_slice(params);
    post_form(&search_agent(), &url, &headers, &form)
}

fn search_vk(query: &str) -> Vec<Candidate> {
    let Some(mut token) = vk_access_token(false) else { return Vec::new() };
    let Some(mut root) = call_vk_method("audio.search", &token, &[("q", query), ("count", "25")]) else {
        return Vec::new();
    };
    if root["error"]["error_code"].as_i64() == Some(5) {
        let Some(fresh) = vk_access_token(true) else { return Vec::new() };
        token = fresh;
        let Some(retry) = call_vk_method("audio.search", &token, &[("q", query), ("count", "25")]) else {
            return Vec::new();
        };
        root = retry;
    }
    let Some(items) = root["response"]["items"].as_array() else { return Vec::new() };
    items
        .iter()
        .filter_map(|item| {
            if item["content_restricted"].as_i64().unwrap_or(0) > 0 {
                return None;
            }
            let raw_url = item["url"].as_str()?.trim();
            if !raw_url.starts_with("https://") {
                return None;
            }
            let title = item["title"].as_str()?.trim().to_string();
            if title.is_empty() {
                return None;
            }
            let artist = item["artist"].as_str().unwrap_or_default().trim().to_string();
            let duration_ms = item["duration"].as_u64().unwrap_or(0) * 1000;
            let owner_id = item["owner_id"].as_i64().map(|n| n.to_string()).or_else(|| item["owner_id"].as_str().map(str::to_string)).unwrap_or_default();
            let audio_id = item["id"].as_i64().map(|n| n.to_string()).or_else(|| item["id"].as_str().map(str::to_string)).unwrap_or_default();
            let id = if !owner_id.is_empty() && !audio_id.is_empty() { format!("{owner_id}_{audio_id}") } else { raw_url.to_string() };
            Some(Candidate {
                id,
                title,
                artist,
                duration_ms,
                source: Source::Vk,
                stream_url: Some(raw_url.to_string()),
                headers: vk_headers(),
                is_hls: raw_url.to_ascii_lowercase().contains(".m3u8"),
            })
        })
        .collect()
}

fn resolve_vk_hit(candidate: &Candidate) -> Option<Hit> {
    let url = candidate.stream_url.as_ref()?;
    let headers = if candidate.headers.is_empty() { vk_headers() } else { candidate.headers.clone() };
    let h_refs: Vec<(&str, &str)> = headers.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    if candidate.is_hls {
        let m3u8 = get_text(url, &h_refs, 1024 * 1024)?;
        let segments = parse_hls_segments(&m3u8, url);
        let first = segments.first()?;
        if let Some(key_url) = &first.key_url {
            let key = get_bytes(key_url, &h_refs, 1024)?;
            if key.len() != 16 {
                return None;
            }
        }
        if !probe_stream(&first.url, &headers, false).ok {
            return None;
        }
        return Some(Hit {
            source: Source::Vk,
            url: url.clone(),
            headers,
            title: candidate.title.clone(),
            artist: candidate.artist.clone(),
            duration_ms: candidate.duration_ms,
            is_hls: true,
            supports_range: true,
            fetched_at: Instant::now(),
        });
    }
    let probe = probe_stream(url, &headers, false);
    if !probe.ok {
        return None;
    }
    Some(Hit {
        source: Source::Vk,
        url: url.clone(),
        headers,
        title: candidate.title.clone(),
        artist: candidate.artist.clone(),
        duration_ms: candidate.duration_ms,
        is_hls: false,
        supports_range: probe.supports_range,
        fetched_at: Instant::now(),
    })
}

// --- Remaining 9 providers ----------------------------------------------------------------------

fn probe_candidate_hit(candidate: &Candidate) -> Option<Hit> {
    let url = candidate.stream_url.as_ref()?;
    let probe = probe_stream(url, &candidate.headers, false);
    if !probe.ok {
        return None;
    }
    Some(Hit {
        source: candidate.source,
        url: url.clone(),
        headers: candidate.headers.clone(),
        title: candidate.title.clone(),
        artist: candidate.artist.clone(),
        duration_ms: candidate.duration_ms,
        is_hls: false,
        supports_range: probe.supports_range,
        fetched_at: Instant::now(),
    })
}

fn probe_ranked(track: &Track, candidates: Vec<Candidate>) -> Option<Hit> {
    for c in rank_candidates(track, candidates).into_iter().take(2) {
        if let Some(hit) = probe_candidate_hit(&c) {
            return Some(hit);
        }
    }
    None
}

fn search_mp3uk(query: &str) -> Vec<Candidate> {
    let url = format!("https://mp3uk.net/search?q={}", encode_url(query));
    let (_, html_opt, final_url) = get_text_with_final_url(&url, &[("User-Agent", WEB_UA), ("Accept-Language", "ru-RU,ru;q=0.9")], 1024 * 1024, 10);
    let Some(html) = html_opt else { return Vec::new() };
    let headers = vec![("User-Agent".into(), WEB_UA.into()), ("Referer".into(), final_url.clone())];
    parse_mp3uk_html(&html, &final_url)
        .into_iter()
        .map(|mut c| {
            c.headers = headers.clone();
            c
        })
        .collect()
}

fn search_hitmotop(query: &str) -> Vec<Candidate> {
    let url = format!("https://rus.hitmotop.com/search?q={}", encode_url(query));
    let Some(html) = get_text(&url, &[("User-Agent", WEB_UA), ("Accept-Language", "ru-RU,ru;q=0.9")], 1024 * 1024) else {
        return Vec::new();
    };
    let headers = vec![("User-Agent".into(), WEB_UA.into()), ("Referer".into(), "https://rus.hitmotop.com/".into())];
    parse_hitmotop_html(&html)
        .into_iter()
        .map(|mut c| {
            c.headers = headers.clone();
            c
        })
        .collect()
}

fn search_lmusic(query: &str) -> Vec<Candidate> {
    let url = format!("https://lmusic.kz/search?q={}", encode_url(query));
    let Some(html) = get_text(&url, &[("User-Agent", WEB_UA), ("Accept-Language", "ru-RU,ru;q=0.9")], 1024 * 1024) else {
        return Vec::new();
    };
    let headers = vec![("User-Agent".into(), WEB_UA.into()), ("Referer".into(), "https://lmusic.kz/".into())];
    parse_lmusic_html(&html)
        .into_iter()
        .map(|mut c| {
            c.headers = headers.clone();
            c
        })
        .collect()
}

fn search_mp3pm(query: &str) -> Vec<Candidate> {
    let url = format!("https://mp3.pm/s/f/{}/", encode_url(&query.to_lowercase()));
    let Some(html) = get_text(&url, &[("User-Agent", WEB_UA), ("Accept-Language", "ru-RU,ru;q=0.9")], 1024 * 1024) else {
        return Vec::new();
    };
    let headers = vec![("User-Agent".into(), WEB_UA.into()), ("Referer".into(), "https://mp3.pm/".into())];
    parse_mp3pm_html(&html)
        .into_iter()
        .map(|mut c| {
            c.headers = headers.clone();
            c
        })
        .collect()
}

fn search_audius(query: &str) -> Vec<Candidate> {
    let url = format!("https://api.audius.co/v1/tracks/search?query={}", encode_url(query));
    let Some(root) = get_json(&url, &[("User-Agent", WEB_UA)]) else { return Vec::new() };
    let Some(arr) = root["data"].as_array() else { return Vec::new() };
    let headers = vec![("User-Agent".into(), WEB_UA.into())];
    arr.iter()
        .filter_map(|item| {
            let id = item["id"].as_str().filter(|s| !s.trim().is_empty())?.to_string();
            let title = item["title"].as_str()?.trim().to_string();
            if title.is_empty() {
                return None;
            }
            let artist = item["user"]["name"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| item["user"]["handle"].as_str().map(str::trim))
                .unwrap_or_default()
                .to_string();
            let duration_ms = item["duration"].as_u64().unwrap_or(0) * 1000;
            let stream = format!("https://api.audius.co/v1/tracks/{}/stream", encode_path(&id));
            Some(Candidate {
                id,
                title,
                artist,
                duration_ms,
                source: Source::Audius,
                stream_url: Some(stream),
                headers: headers.clone(),
                is_hls: false,
            })
        })
        .collect()
}

fn search_jiosaavn(query: &str) -> Vec<Candidate> {
    let url = format!(
        "https://www.jiosaavn.com/api.php?__call=search.getResults&_format=json&_marker=0&api_version=4&ctx=web6dot0&q={}&p=1&n=10",
        encode_url(query)
    );
    let Some(root) = get_json(&url, &[("User-Agent", WEB_UA)]) else { return Vec::new() };
    let Some(results) = root["results"].as_array() else { return Vec::new() };
    let headers = vec![("User-Agent".into(), WEB_UA.into())];
    results
        .iter()
        .filter_map(|item| {
            let id = item["id"].as_str()?.to_string();
            let title = unescape_html(item["title"].as_str().unwrap_or_default()).trim().to_string();
            if title.is_empty() {
                return None;
            }
            let info = &item["more_info"];
            let primary = info["artistMap"]["primary_artists"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|a| a["name"].as_str().map(|s| unescape_html(s).trim().to_string()).filter(|s| !s.is_empty()))
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_default();
            let artist = if primary.is_empty() {
                unescape_html(item["subtitle"].as_str().unwrap_or_default())
            } else {
                primary
            };
            let duration_ms = info["duration"]
                .as_str()
                .and_then(|s| s.parse::<u64>().ok())
                .or_else(|| info["duration"].as_u64())
                .unwrap_or(0)
                * 1000;
            let encrypted = info["encrypted_media_url"].as_str()?.to_string();
            Some(Candidate {
                id,
                title,
                artist,
                duration_ms,
                source: Source::JioSaavn,
                stream_url: Some(encrypted),
                headers: headers.clone(),
                is_hls: false,
            })
        })
        .collect()
}

fn resolve_jiosaavn_hit(candidate: &Candidate) -> Option<Hit> {
    let raw_url = decrypt_jiosaavn_url(candidate.stream_url.as_deref()?)?;
    let headers = if candidate.headers.is_empty() { vec![("User-Agent".into(), WEB_UA.into())] } else { candidate.headers.clone() };
    let mut variants = vec![
        raw_url.replace("_96.mp4", "_320.mp4"),
        raw_url.replace("_96.mp4", "_160.mp4"),
        raw_url,
    ];
    variants.dedup();
    for url in variants {
        let probe = probe_stream(&url, &headers, false);
        if probe.ok {
            return Some(Hit {
                source: Source::JioSaavn,
                url,
                headers,
                title: candidate.title.clone(),
                artist: candidate.artist.clone(),
                duration_ms: candidate.duration_ms,
                is_hls: false,
                supports_range: probe.supports_range,
                fetched_at: Instant::now(),
            });
        }
    }
    None
}

struct ScEntry {
    candidate: Candidate,
    transcodings: Vec<SoundCloudTranscoding>,
    auth: Option<String>,
}

fn search_soundcloud_items(query: &str) -> Vec<ScEntry> {
    let mut root_opt = None;
    if let Some(proxy) = sc_proxy_base() {
        let proxy_url = format!("{proxy}/sc/search?q={}&limit=20&compact=1", encode_url(query));
        let (status, json) = get_json_with_status(&proxy_url, &[("User-Agent", WEB_UA)]);
        if (200..300).contains(&status) && json.is_some() {
            root_opt = json;
        } else {
            api::log(&format!("sc-proxy search failed: HTTP {status}"));
        }
    }
    if root_opt.is_none() {
        let Some(mut client_id) = soundcloud_client_id(false) else { return Vec::new() };
        let url = format!("https://api-v2.soundcloud.com/search/tracks?q={}&client_id={client_id}&limit=20", encode_url(query));
        let (status, direct_opt) = get_json_with_status(&url, &[("User-Agent", WEB_UA)]);
        if status == 401 || status == 403 {
            let Some(fresh) = soundcloud_client_id(true) else { return Vec::new() };
            client_id = fresh;
            let retry_url = format!("https://api-v2.soundcloud.com/search/tracks?q={}&client_id={client_id}&limit=20", encode_url(query));
            root_opt = get_json_with_status(&retry_url, &[("User-Agent", WEB_UA)]).1;
        } else {
            root_opt = direct_opt;
        }
    }
    let Some(collection) = root_opt.as_ref().and_then(|v| v["collection"].as_array()) else {
        return Vec::new();
    };
    collection
        .iter()
        .filter_map(|item| {
            if item["policy"].as_str() == Some("SNIP") {
                return None;
            }
            let id = item["id"].as_u64().map(|n| n.to_string()).or_else(|| item["id"].as_str().map(str::to_string))?;
            let title = item["title"].as_str()?.to_string();
            let artist = item["user"]["username"].as_str().unwrap_or_default().to_string();
            let duration_ms = item["duration"].as_u64().unwrap_or(0);
            let transcodings = select_sc_transcodings(item);
            let first = transcodings.first()?;
            let candidate = Candidate {
                id,
                title,
                artist,
                duration_ms,
                source: Source::SoundCloud,
                stream_url: Some(first.url.clone()),
                headers: Vec::new(),
                is_hls: first.is_hls,
            };
            let auth = item["track_authorization"].as_str().map(str::to_string);
            Some(ScEntry { candidate, transcodings, auth })
        })
        .collect()
}

fn resolve_soundcloud_item(
    candidate: &Candidate,
    transcodings: &[SoundCloudTranscoding],
    auth: Option<&str>,
) -> Option<Hit> {
    let headers = vec![("User-Agent".into(), WEB_UA.into())];
    let proxy_base = sc_proxy_base();
    let clean_auth = auth.filter(|s| !s.trim().is_empty());
    let auth_query_suffix = clean_auth.map(|a| format!("&track_authorization={}", encode_url(a))).unwrap_or_default();
    let auth_proxy_suffix = clean_auth.map(|a| format!("&auth={}", encode_path(a))).unwrap_or_default();
    let mut direct_client_id: Option<Option<String>> = None;

    for tr in transcodings {
        if let Some(proxy) = &proxy_base {
            let req_url = format!("{proxy}/sc/resolve?url={}{auth_proxy_suffix}", encode_path(&tr.url));
            if let Some(resolved) = get_json(&req_url, &[("User-Agent", WEB_UA)]) {
                if let Some(stream_url) = resolved["url"].as_str().filter(|u| u.starts_with("https://")) {
                    if tr.is_hls {
                        let (_, m3u8_opt, _) = get_text_with_final_url(stream_url, &[("User-Agent", WEB_UA)], 1024 * 1024, 5);
                        if let Some(m3u8) = m3u8_opt {
                            if !parse_hls_unencrypted_urls(&m3u8, stream_url).is_empty() {
                                state().lock().unwrap().hls_playlist_cache.insert(stream_url.to_string(), (m3u8, Instant::now()));
                                return Some(Hit {
                                    source: Source::SoundCloud,
                                    url: stream_url.to_string(),
                                    headers,
                                    title: candidate.title.clone(),
                                    artist: candidate.artist.clone(),
                                    duration_ms: candidate.duration_ms,
                                    is_hls: true,
                                    supports_range: true,
                                    fetched_at: Instant::now(),
                                });
                            }
                        }
                        if tr.priority <= 3 {
                            return Some(Hit {
                                source: Source::SoundCloud,
                                url: sc_proxy_hls_url(proxy, stream_url),
                                headers,
                                title: candidate.title.clone(),
                                artist: candidate.artist.clone(),
                                duration_ms: candidate.duration_ms,
                                is_hls: false,
                                supports_range: false,
                                fetched_at: Instant::now(),
                            });
                        } else {
                            let proxied_url = sc_proxy_media_url(proxy, stream_url, true);
                            if let Some(m3u8) = get_text(&proxied_url, &[("User-Agent", WEB_UA)], 1024 * 1024) {
                                let urls = parse_hls_unencrypted_urls(&m3u8, &proxied_url);
                                if let Some(probe_url) = urls.first() {
                                    if probe_stream(probe_url, &headers, false).ok {
                                        return Some(Hit {
                                            source: Source::SoundCloud,
                                            url: proxied_url,
                                            headers,
                                            title: candidate.title.clone(),
                                            artist: candidate.artist.clone(),
                                            duration_ms: candidate.duration_ms,
                                            is_hls: true,
                                            supports_range: true,
                                            fetched_at: Instant::now(),
                                        });
                                    }
                                }
                            }
                        }
                    } else {
                        let direct_probe = probe_stream(stream_url, &headers, false);
                        if direct_probe.ok {
                            return Some(Hit {
                                source: Source::SoundCloud,
                                url: stream_url.to_string(),
                                headers,
                                title: candidate.title.clone(),
                                artist: candidate.artist.clone(),
                                duration_ms: candidate.duration_ms,
                                is_hls: false,
                                supports_range: direct_probe.supports_range,
                                fetched_at: Instant::now(),
                            });
                        }
                        return Some(Hit {
                            source: Source::SoundCloud,
                            url: sc_proxy_media_url(proxy, stream_url, false),
                            headers,
                            title: candidate.title.clone(),
                            artist: candidate.artist.clone(),
                            duration_ms: candidate.duration_ms,
                            is_hls: false,
                            supports_range: true,
                            fetched_at: Instant::now(),
                        });
                    }
                }
            }
        }

        let client_id_opt = direct_client_id.get_or_insert_with(|| soundcloud_client_id(false));
        let Some(client_id) = client_id_opt.as_deref() else { continue };
        let sep = if tr.url.contains('?') { '&' } else { '?' };
        let req_url = format!("{}{sep}client_id={client_id}{auth_query_suffix}", tr.url);
        let Some(resolved) = get_json(&req_url, &[("User-Agent", WEB_UA)]) else { continue };
        let Some(stream_url) = resolved["url"].as_str().filter(|u| u.starts_with("https://")) else { continue };
        if tr.is_hls {
            let Some(m3u8) = get_text(stream_url, &[("User-Agent", WEB_UA)], 1024 * 1024) else { continue };
            let urls = parse_hls_unencrypted_urls(&m3u8, stream_url);
            let Some(probe_url) = urls.first() else { continue };
            if !probe_stream(probe_url, &headers, false).ok {
                continue;
            }
            return Some(Hit {
                source: Source::SoundCloud,
                url: stream_url.to_string(),
                headers,
                title: candidate.title.clone(),
                artist: candidate.artist.clone(),
                duration_ms: candidate.duration_ms,
                is_hls: true,
                supports_range: true,
                fetched_at: Instant::now(),
            });
        } else {
            let probe = probe_stream(stream_url, &headers, false);
            if probe.ok {
                return Some(Hit {
                    source: Source::SoundCloud,
                    url: stream_url.to_string(),
                    headers,
                    title: candidate.title.clone(),
                    artist: candidate.artist.clone(),
                    duration_ms: candidate.duration_ms,
                    is_hls: false,
                    supports_range: probe.supports_range,
                    fetched_at: Instant::now(),
                });
            }
        }
    }
    None
}

fn try_soundcloud_query(track: &Track, query: &str) -> Option<Hit> {
    let entries = search_soundcloud_items(query);
    if entries.is_empty() {
        return None;
    }
    let track_dur_ms = track.duration.as_millis() as u64;
    let mut scored: Vec<(ScEntry, i32)> = entries
        .into_iter()
        .filter_map(|e| {
            let dur = e.candidate.duration_ms;
            if track_dur_ms > 60_000 && (1..40_000).contains(&dur) {
                return None;
            }
            let s = score_candidate(track, &e.candidate);
            (s >= 0).then_some((e, s))
        })
        .collect();
    scored.sort_by(|a, b| b.1.cmp(&a.1));
    for (entry, _) in scored.into_iter().take(3) {
        if let Some(hit) = resolve_soundcloud_item(&entry.candidate, &entry.transcodings, entry.auth.as_deref()) {
            return Some(hit);
        }
    }
    None
}

fn try_soundcloud(track: &Track, query: &str) -> Option<Hit> {
    if let Some(hit) = try_soundcloud_query(track, query) {
        return Some(hit);
    }
    let stripped = strip_parens(&track.title);
    if !stripped.is_empty() && stripped != track.title {
        let artist_prefix = track_artists(track).into_iter().next().unwrap_or_default();
        let fallback = format!("{artist_prefix} {stripped}").trim().to_string();
        if !fallback.is_empty() && fallback != query {
            return try_soundcloud_query(track, &fallback);
        }
    }
    None
}

fn public_invidious_instances() -> Vec<String> {
    {
        let st = state().lock().unwrap();
        if let (hosts, Some(at)) = &st.invidious_hosts {
            if !hosts.is_empty() && at.elapsed() < INVIDIOUS_TTL {
                return hosts.clone();
            }
        }
    }
    let Some(Value::Array(list)) = get_json("https://api.invidious.io/instances.json", &[("User-Agent", WEB_UA)]) else {
        return state().lock().unwrap().invidious_hosts.0.clone();
    };
    let found: Vec<String> = list
        .iter()
        .filter_map(|pair| {
            let arr = pair.as_array()?;
            let domain = arr.first()?.as_str()?.trim();
            let info = arr.get(1)?;
            if !domain.is_empty() && info["type"].as_str() == Some("https") && info["api"].as_bool() == Some(true) {
                Some(format!("https://{domain}"))
            } else {
                None
            }
        })
        .collect();
    if !found.is_empty() {
        state().lock().unwrap().invidious_hosts = (found.clone(), Some(Instant::now()));
    }
    found
}

fn try_invidious(track: &Track, query: &str) -> Option<Hit> {
    for mirror in public_invidious_instances().into_iter().take(3) {
        let search_url = format!("{mirror}/api/v1/search?q={}&type=video", encode_url(query));
        let Some(Value::Array(items)) = get_json(&search_url, &[("User-Agent", WEB_UA)]) else { continue };
        let candidates: Vec<Candidate> = items
            .iter()
            .filter_map(|item| {
                let id = item["videoId"].as_str()?.to_string();
                let title = item["title"].as_str()?.to_string();
                let artist = item["author"].as_str().unwrap_or_default().to_string();
                let duration_ms = item["lengthSeconds"].as_u64().unwrap_or(0) * 1000;
                Some(Candidate { id, title, artist, duration_ms, source: Source::Invidious, stream_url: None, headers: Vec::new(), is_hls: false })
            })
            .collect();
        for cand in rank_candidates(track, candidates).into_iter().take(2) {
            let vid_url = format!("{mirror}/api/v1/videos/{}", encode_path(&cand.id));
            let Some(video) = get_json(&vid_url, &[("User-Agent", WEB_UA)]) else { continue };
            let Some(formats) = video["adaptiveFormats"].as_array() else { continue };
            let best = formats
                .iter()
                .filter(|f| {
                    let mime = f["type"].as_str().unwrap_or_default();
                    mime.starts_with("audio/mp4") && f["url"].as_str().is_some_and(|u| u.starts_with("https://"))
                })
                .max_by_key(|f| {
                    f["bitrate"]
                        .as_str()
                        .and_then(|s| s.parse::<u64>().ok())
                        .or_else(|| f["bitrate"].as_u64())
                        .unwrap_or(0)
                });
            let Some(audio) = best else { continue };
            let Some(stream_url) = audio["url"].as_str().map(str::to_string) else { continue };
            let headers = vec![("User-Agent".into(), WEB_UA.into())];
            let probe = probe_stream(&stream_url, &headers, false);
            if probe.ok {
                return Some(Hit {
                    source: Source::Invidious,
                    url: stream_url,
                    headers,
                    title: cand.title,
                    artist: cand.artist,
                    duration_ms: cand.duration_ms,
                    is_hls: false,
                    supports_range: probe.supports_range,
                    fetched_at: Instant::now(),
                });
            }
        }
    }
    None
}

// --- Orchestration (auto-resolve & manual picker) -----------------------------------------------

fn try_provider(source: Source, track: &Track, query: &str) -> Option<Hit> {
    match source {
        Source::Vk => {
            for cand in rank_candidates(track, search_vk(query)).into_iter().take(2) {
                if let Some(hit) = resolve_vk_hit(&cand) {
                    return Some(hit);
                }
            }
            None
        }
        Source::Mp3uk => probe_ranked(track, search_mp3uk(query)),
        Source::Hitmotop => probe_ranked(track, search_hitmotop(query)),
        Source::LMusic => probe_ranked(track, search_lmusic(query)),
        Source::Mp3Pm => probe_ranked(track, search_mp3pm(query)),
        Source::JioSaavn => {
            for cand in rank_candidates(track, search_jiosaavn(query)).into_iter().take(2) {
                if let Some(hit) = resolve_jiosaavn_hit(&cand) {
                    return Some(hit);
                }
            }
            None
        }
        Source::SoundCloud => try_soundcloud(track, query),
        Source::Audius => probe_ranked(track, search_audius(query)),
        Source::Invidious => try_invidious(track, query),
    }
}

fn race_providers(sources: &[Source], track: &Track, query: &str) -> Option<Hit> {
    if sources.is_empty() {
        return None;
    }
    let cancel = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::channel::<Option<Hit>>();
    for &src in sources {
        let cancel = cancel.clone();
        let tx = tx.clone();
        let track = track.clone();
        let query = query.to_string();
        std::thread::spawn(move || {
            let hit = if cancel.load(Ordering::Acquire) { None } else { try_provider(src, &track, &query) };
            let _ = tx.send(hit);
        });
    }
    drop(tx);
    while let Ok(res) = rx.recv() {
        if let Some(hit) = res {
            cancel.store(true, Ordering::Release);
            return Some(hit);
        }
    }
    None
}

fn resolve_query(track: &Track, query: &str, exclude: &[Source], include_tier2: bool, include_sc: bool) -> Option<Hit> {
    let mut tier1 = Vec::new();
    if has_vk_session() {
        tier1.push(Source::Vk);
    }
    tier1.extend([Source::Mp3uk, Source::Hitmotop, Source::LMusic, Source::Mp3Pm, Source::JioSaavn]);
    if include_sc {
        tier1.push(Source::SoundCloud);
    }
    tier1.retain(|s| !exclude.contains(s));
    if let Some(hit) = race_providers(&tier1, track, query) {
        return Some(hit);
    }
    if !include_tier2 {
        return None;
    }
    let mut tier2 = vec![Source::Audius, Source::Invidious];
    tier2.retain(|s| !exclude.contains(s));
    race_providers(&tier2, track, query)
}

pub fn resolve(track: &Track, exclude: &[Source]) -> Option<Hit> {
    init();
    {
        let mut st = state().lock().unwrap();
        if let Some(hit) = st.pinned_hits.get(&track.id).filter(|h| !exclude.contains(&h.source)) {
            return Some(hit.clone());
        }
        if let Some(hit) = st.positive_cache.get(&track.id).filter(|h| h.fetched_at.elapsed() < HIT_TTL && !exclude.contains(&h.source)) {
            return Some(hit.clone());
        }
        if exclude.is_empty() {
            if let Some(at) = st.negative_cache.get(&track.id) {
                if at.elapsed() < MISS_TTL {
                    st.active_sources.remove(&track.id);
                    return None;
                }
            }
        }
    }

    let artist_prefix = track_artists(track).into_iter().next().unwrap_or_default();
    let query = format!("{artist_prefix} {}", track.title).trim().to_string();
    if query.is_empty() {
        return None;
    }

    let mut hit = resolve_query(track, &query, exclude, true, true);
    if hit.is_none() {
        let stripped = strip_parens(&track.title);
        if !stripped.is_empty() && stripped != track.title {
            let fallback = format!("{artist_prefix} {stripped}").trim().to_string();
            if !fallback.is_empty() && fallback != query {
                hit = resolve_query(track, &fallback, exclude, false, false);
            }
        }
    }
    if hit.is_none() {
        let folded = query.replace('ё', "е").replace('Ё', "Е");
        if folded != query && !folded.trim().is_empty() {
            hit = resolve_query(track, &folded, exclude, false, false);
        }
    }

    let mut st = state().lock().unwrap();
    if let Some(h) = &hit {
        st.positive_cache.insert(track.id.clone(), h.clone());
        st.negative_cache.remove(&track.id);
    } else if exclude.is_empty() {
        st.positive_cache.remove(&track.id);
        st.negative_cache.insert(track.id.clone(), Instant::now());
        st.active_sources.remove(&track.id);
    }
    hit
}

pub fn search_all_options(track: &Track, force_refresh: bool) -> Vec<AudioOption> {
    init();
    if !force_refresh {
        let mut st = state().lock().unwrap();
        if let Some((opts, at)) = st.options_cache.get(&track.id) {
            if at.elapsed() < HIT_TTL {
                return opts.clone();
            }
            st.options_cache.remove(&track.id);
        }
    }

    let artist_prefix = track_artists(track).into_iter().next().unwrap_or_default();
    let raw_query = format!("{artist_prefix} {}", track.title).trim().to_string();
    if raw_query.is_empty() {
        return Vec::new();
    }
    let stripped = strip_parens(&track.title);
    let search_query = if !stripped.is_empty() && stripped != track.title {
        format!("{artist_prefix} {stripped}").trim().to_string()
    } else {
        raw_query.clone()
    };

    let mut providers = Vec::new();
    if has_vk_session() {
        providers.push(Source::Vk);
    }
    providers.extend([
        Source::Mp3uk,
        Source::Hitmotop,
        Source::LMusic,
        Source::Mp3Pm,
        Source::JioSaavn,
        Source::SoundCloud,
        Source::Audius,
    ]);

    let (tx, rx) = mpsc::channel::<Vec<AudioOption>>();
    let total = providers.len();
    for src in providers {
        let tx = tx.clone();
        let track = track.clone();
        let raw_q = raw_query.clone();
        let search_q = search_query.clone();
        std::thread::spawn(move || {
            let chunk = match src {
                Source::Vk => {
                    let mut cands = search_vk(&raw_q);
                    if cands.is_empty() && search_q != raw_q {
                        cands = search_vk(&search_q);
                    }
                    cands
                        .into_iter()
                        .filter_map(|c| {
                            let s = score_loose_candidate(&track, &c);
                            (s >= 0).then_some(AudioOption { candidate: c, score: s, sc_transcodings: Vec::new(), sc_auth: None })
                        })
                        .collect()
                }
                Source::Mp3uk => score_loose_list(&track, search_mp3uk(&raw_q)),
                Source::Hitmotop => score_loose_list(&track, search_hitmotop(&raw_q)),
                Source::LMusic => score_loose_list(&track, search_lmusic(&raw_q)),
                Source::Mp3Pm => score_loose_list(&track, search_mp3pm(&raw_q)),
                Source::JioSaavn => score_loose_list(&track, search_jiosaavn(&raw_q)),
                Source::SoundCloud => search_soundcloud_items(&search_q)
                    .into_iter()
                    .filter_map(|e| {
                        let s = score_loose_candidate(&track, &e.candidate);
                        (s >= 0).then_some(AudioOption { candidate: e.candidate, score: s, sc_transcodings: e.transcodings, sc_auth: e.auth })
                    })
                    .collect(),
                Source::Audius => score_loose_list(&track, search_audius(&raw_q)),
                Source::Invidious => Vec::new(),
            };
            let _ = tx.send(chunk);
        });
    }
    drop(tx);

    let deadline = Instant::now() + MANUAL_SEARCH_DEADLINE;
    let mut all = Vec::new();
    for _ in 0..total {
        let Some(remain) = deadline.checked_duration_since(Instant::now()) else { break };
        match rx.recv_timeout(remain) {
            Ok(chunk) => all.extend(chunk),
            Err(_) => break,
        }
    }

    let track_dur_ms = track.duration.as_millis() as u64;
    all.sort_by(|a, b| {
        b.score.cmp(&a.score).then_with(|| {
            let da = if track_dur_ms > 0 && a.candidate.duration_ms > 0 { track_dur_ms.abs_diff(a.candidate.duration_ms) } else { u64::MAX };
            let db = if track_dur_ms > 0 && b.candidate.duration_ms > 0 { track_dur_ms.abs_diff(b.candidate.duration_ms) } else { u64::MAX };
            da.cmp(&db)
        })
    });

    let mut seen = HashSet::new();
    let mut per_source: HashMap<Source, usize> = HashMap::new();
    let mut result = Vec::new();
    for opt in all {
        let key = format!("{}:{}", opt.candidate.source.code(), opt.candidate.id);
        if !seen.insert(key) {
            continue;
        }
        let count = per_source.entry(opt.candidate.source).or_insert(0);
        if *count >= 8 {
            continue;
        }
        *count += 1;
        result.push(opt);
        if result.len() >= 50 {
            break;
        }
    }
    if !result.is_empty() {
        state().lock().unwrap().options_cache.insert(track.id.clone(), (result.clone(), Instant::now()));
    }
    result
}

fn score_loose_list(track: &Track, cands: Vec<Candidate>) -> Vec<AudioOption> {
    cands
        .into_iter()
        .filter_map(|c| {
            let s = score_loose_candidate(track, &c);
            (s >= 0).then_some(AudioOption { candidate: c, score: s, sc_transcodings: Vec::new(), sc_auth: None })
        })
        .collect()
}

pub fn resolve_option(option: &AudioOption) -> Option<Hit> {
    let cand = &option.candidate;
    match cand.source {
        Source::Vk => resolve_vk_hit(cand),
        Source::Mp3uk | Source::Hitmotop | Source::LMusic | Source::Mp3Pm | Source::Audius => probe_candidate_hit(cand),
        Source::JioSaavn => resolve_jiosaavn_hit(cand),
        Source::SoundCloud => {
            resolve_soundcloud_item(cand, &option.sc_transcodings, option.sc_auth.as_deref())
        }
        Source::Invidious => None,
    }
}

// --- Downloading (Direct + HLS AES-128-CBC / MPEG-TS) -------------------------------------------

const SC_CHUNK_SIZE: usize = 12 * 1024;
const SC_CHUNK_CONCURRENCY: usize = 28;

fn send_range_chunk(
    url: &str,
    headers: &[(String, String)],
    start: usize,
    end: usize,
) -> Result<(Vec<u8>, Option<usize>), String> {
    let mut last_err = "Не удалось получить фрагмент трека".to_string();
    for attempt in 0..=2 {
        let mut req = sc_chunk_agent().get(url);
        let mut has_accept = false;
        for (k, v) in headers {
            if k.eq_ignore_ascii_case("accept") {
                has_accept = true;
            }
            if !k.eq_ignore_ascii_case("host")
                && !k.eq_ignore_ascii_case("accept-encoding")
                && !k.eq_ignore_ascii_case("connection")
            {
                req = req.header(k.as_str(), v.as_str());
            }
        }
        if !has_accept {
            req = req.header("Accept", "*/*");
        }
        req = req
            .header("Accept-Encoding", "identity")
            .header("Connection", "close")
            .header("Range", &format!("bytes={start}-{end}"));

        match req.call() {
            Ok(mut resp) => {
                let code = resp.status().as_u16();
                if code != 200 && code != 206 {
                    last_err = format!("Ошибка загрузки фрагмента ({code})");
                } else {
                    let total = if code == 206 {
                        resp.headers()
                            .get("content-range")
                            .and_then(|v| v.to_str().ok())
                            .and_then(parse_content_range_total)
                    } else {
                        None
                    };
                    let max_len = end.saturating_sub(start).saturating_add(4096).max(64 * 1024);
                    match resp.body_mut().with_config().limit(max_len as u64).read_to_vec() {
                        Ok(data) => return Ok((data, total)),
                        Err(_) => last_err = "Пустой фрагмент потока".to_string(),
                    }
                }
            }
            Err(_) => {
                last_err = "Не удалось получить файл трека".to_string();
            }
        }
        if attempt < 2 {
            std::thread::sleep(Duration::from_millis(150));
        }
    }
    Err(last_err)
}

fn download_chunked_range(url: &str, headers: &[(String, String)], out: &mut impl Write) -> Result<(), String> {
    let (first_data, total_opt) = send_range_chunk(url, headers, 0, SC_CHUNK_SIZE - 1)?;
    let Some(total) = total_opt else {
        if first_data.len() > MAX_DOWNLOAD_BYTES {
            return Err("Аудиофайл слишком большой".into());
        }
        out.write_all(&first_data).map_err(|e| format!("Ошибка записи файла: {e}"))?;
        return Ok(());
    };
    if first_data.len() >= total {
        if first_data.len() > MAX_DOWNLOAD_BYTES {
            return Err("Аудиофайл слишком большой".into());
        }
        out.write_all(&first_data).map_err(|e| format!("Ошибка записи файла: {e}"))?;
        return Ok(());
    }
    if total > MAX_DOWNLOAD_BYTES {
        return Err("Аудиофайл слишком большой".into());
    }

    let mut ranges = Vec::new();
    let mut offset = first_data.len();
    while offset < total {
        let end = (offset + SC_CHUNK_SIZE - 1).min(total - 1);
        ranges.push((offset, end));
        offset = end + 1;
    }

    let mut parts = Vec::with_capacity(ranges.len() + 1);
    parts.push((0usize, first_data));
    let (tx, rx) = mpsc::channel::<Result<(usize, Vec<u8>), String>>();
    let mut next_idx = 0usize;
    let mut active = 0usize;

    while active < SC_CHUNK_CONCURRENCY && next_idx < ranges.len() {
        let (start, end) = ranges[next_idx];
        next_idx += 1;
        active += 1;
        let tx = tx.clone();
        let u = url.to_string();
        let h = headers.to_vec();
        std::thread::spawn(move || {
            let res = send_range_chunk(&u, &h, start, end).map(|(data, _)| (start, data));
            let _ = tx.send(res);
        });
    }
    while active > 0 {
        let res = rx.recv().map_err(|_| "Не удалось получить файл трека".to_string())??;
        active -= 1;
        parts.push(res);
        if next_idx < ranges.len() {
            let (start, end) = ranges[next_idx];
            next_idx += 1;
            active += 1;
            let tx = tx.clone();
            let u = url.to_string();
            let h = headers.to_vec();
            std::thread::spawn(move || {
                let res = send_range_chunk(&u, &h, start, end).map(|(data, _)| (start, data));
                let _ = tx.send(res);
            });
        }
    }

    parts.sort_by_key(|(start, _)| *start);
    for (_, chunk) in parts {
        out.write_all(&chunk).map_err(|e| format!("Ошибка записи файла: {e}"))?;
    }
    Ok(())
}

fn download_soundcloud_hls(
    segments: &[HlsSegment],
    keys: &HashMap<String, [u8; 16]>,
    headers: &[(String, String)],
    out: &mut impl Write,
) -> Result<(), String> {
    struct ChunkJob {
        seg_idx: usize,
        start: usize,
        end: usize,
        is_first: bool,
    }
    struct ChunkResult {
        seg_idx: usize,
        start: usize,
        is_first: bool,
        data: Vec<u8>,
        total: Option<usize>,
    }

    let mut pending = VecDeque::new();
    for idx in 0..segments.len() {
        pending.push_back(ChunkJob {
            seg_idx: idx,
            start: 0,
            end: SC_CHUNK_SIZE - 1,
            is_first: true,
        });
    }
    let mut segment_parts: Vec<Vec<(usize, Vec<u8>)>> = vec![Vec::new(); segments.len()];
    let (tx, rx) = mpsc::channel::<Result<ChunkResult, String>>();
    let mut active = 0usize;

    while active < SC_CHUNK_CONCURRENCY {
        let Some(job) = pending.pop_front() else { break };
        active += 1;
        let tx = tx.clone();
        let seg_url = segments[job.seg_idx].url.clone();
        let h = headers.to_vec();
        std::thread::spawn(move || {
            let res = send_range_chunk(&seg_url, &h, job.start, job.end).map(|(data, total)| ChunkResult {
                seg_idx: job.seg_idx,
                start: job.start,
                is_first: job.is_first,
                data,
                total: if job.is_first { total } else { None },
            });
            let _ = tx.send(res);
        });
    }

    while active > 0 {
        let res = rx.recv().map_err(|_| "Ошибка загрузки потока".to_string())??;
        active -= 1;
        if res.is_first {
            let total = res.total.unwrap_or(res.data.len());
            let mut offset = res.data.len();
            while offset < total {
                let end = (offset + SC_CHUNK_SIZE - 1).min(total - 1);
                pending.push_back(ChunkJob {
                    seg_idx: res.seg_idx,
                    start: offset,
                    end,
                    is_first: false,
                });
                offset = end + 1;
            }
        }
        segment_parts[res.seg_idx].push((res.start, res.data));

        while active < SC_CHUNK_CONCURRENCY {
            let Some(job) = pending.pop_front() else { break };
            active += 1;
            let tx = tx.clone();
            let seg_url = segments[job.seg_idx].url.clone();
            let h = headers.to_vec();
            std::thread::spawn(move || {
                let res = send_range_chunk(&seg_url, &h, job.start, job.end).map(|(data, total)| ChunkResult {
                    seg_idx: job.seg_idx,
                    start: job.start,
                    is_first: job.is_first,
                    data,
                    total: if job.is_first { total } else { None },
                });
                let _ = tx.send(res);
            });
        }
    }

    let mut audio_pid: Option<u16> = None;
    for (idx, seg) in segments.iter().enumerate() {
        let parts = &mut segment_parts[idx];
        parts.sort_by_key(|(start, _)| *start);
        let total_len: usize = parts.iter().map(|(_, p)| p.len()).sum();
        let mut raw = Vec::with_capacity(total_len);
        for (_, part) in parts.iter() {
            raw.extend_from_slice(part);
        }
        let chunk = if let Some(k) = seg.key_url.as_ref().and_then(|k| keys.get(k).copied()) {
            decrypt_aes128_cbc(&raw, &k, &seg.iv.unwrap_or_else(|| hls_sequence_iv(seg.sequence)))?
        } else {
            raw
        };
        if is_mpeg_ts_stream(&chunk) {
            extract_mpeg_ts_audio(&chunk, &mut audio_pid, out).map_err(|e| format!("Ошибка записи потока: {e}"))?;
        } else {
            out.write_all(&chunk).map_err(|e| format!("Ошибка записи потока: {e}"))?;
        }
    }
    Ok(())
}

fn download_direct(url: &str, headers: &[(String, String)], out: &mut impl Write) -> Result<(), String> {
    if !url.starts_with("https://") {
        return Err("Неверный адрес файла".into());
    }
    if is_soundcloud_media_host(url) {
        return download_chunked_range(url, headers, out);
    }
    let proxied = is_sc_proxy_url(url);
    let mut req = agent_for_url(url, 8, 30).get(url);
    for (k, v) in headers {
        req = req.header(k.as_str(), v.as_str());
    }
    let mut resp = req.call().map_err(|e| {
        if proxied {
            api::log(&format!("sc-proxy download_direct {}: {e}", log_url_label(url)));
        }
        "Не удалось получить файл трека".to_string()
    })?;
    if !resp.status().is_success() {
        if proxied {
            api::log(&format!("sc-proxy download_direct {}: HTTP {}", log_url_label(url), resp.status().as_u16()));
        }
        return Err("Сервер не отдал аудиофайл".into());
    }
    let total = resp
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<usize>().ok());
    if total.is_some_and(|t| t > MAX_DOWNLOAD_BYTES) {
        return Err("Аудиофайл слишком большой".into());
    }
    let mut reader = resp.body_mut().with_config().limit(MAX_DOWNLOAD_BYTES as u64).reader();
    let mut buf = [0u8; 64 * 1024];
    let mut read_total = 0usize;
    loop {
        let n = std::io::Read::read(&mut reader, &mut buf).map_err(|_| "Не удалось получить файл трека".to_string())?;
        if n == 0 {
            break;
        }
        read_total += n;
        if read_total > MAX_DOWNLOAD_BYTES {
            return Err("Аудиофайл слишком большой".into());
        }
        out.write_all(&buf[..n]).map_err(|e| format!("Ошибка записи файла: {e}"))?;
    }
    if let Some(expected) = total {
        if read_total != expected {
            return Err("Скачивание прервалось".into());
        }
    }
    if read_total == 0 {
        return Err("Пустой аудиофайл".into());
    }
    Ok(())
}

fn download_hls(m3u8_url: &str, headers: &[(String, String)], out: &mut impl Write) -> Result<(), String> {
    let h_refs: Vec<(&str, &str)> = headers.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let cached_playlist = {
        let mut st = state().lock().unwrap();
        match st.hls_playlist_cache.get(m3u8_url) {
            Some((text, at)) if at.elapsed() < Duration::from_secs(60) => Some(text.clone()),
            Some(_) => {
                st.hls_playlist_cache.remove(m3u8_url);
                None
            }
            None => None,
        }
    };
    let playlist = match cached_playlist {
        Some(text) => text,
        None => get_text(m3u8_url, &h_refs, 1024 * 1024).ok_or("Не удалось загрузить поток")?,
    };
    let segments = parse_hls_segments(&playlist, m3u8_url);
    if segments.is_empty() {
        return Err("Пустой аудиопоток".into());
    }
    let mut keys: HashMap<String, [u8; 16]> = HashMap::new();
    for seg in &segments {
        let Some(key_url) = &seg.key_url else { continue };
        if keys.contains_key(key_url) {
            continue;
        }
        let key_bytes = get_bytes(key_url, &h_refs, 1024)
            .and_then(|b| <[u8; 16]>::try_from(b).ok())
            .ok_or("Не удалось загрузить ключ потока")?;
        keys.insert(key_url.clone(), key_bytes);
    }
    if is_soundcloud_media_host(m3u8_url) || segments.iter().any(|s| is_soundcloud_media_host(&s.url)) {
        return download_soundcloud_hls(&segments, &keys, headers, out);
    }

    let agent = agent_for_url(m3u8_url, 8, 30);
    let mut audio_pid: Option<u16> = None;
    for batch in segments.chunks(6) {
        let handles: Vec<_> = batch
            .iter()
            .map(|seg| {
                let agent = agent.clone();
                let seg = seg.clone();
                let headers = headers.to_vec();
                let key = seg.key_url.as_ref().and_then(|k| keys.get(k).copied());
                std::thread::spawn(move || -> Result<Vec<u8>, String> {
                    let proxied = is_sc_proxy_url(&seg.url);
                    let mut req = agent.get(&seg.url);
                    for (k, v) in &headers {
                        req = req.header(k.as_str(), v.as_str());
                    }
                    let mut resp = req.call().map_err(|e| {
                        if proxied {
                            api::log(&format!("sc-proxy hls seg {}: {e}", log_url_label(&seg.url)));
                        }
                        "Ошибка загрузки потока".to_string()
                    })?;
                    if !resp.status().is_success() {
                        if proxied {
                            api::log(&format!("sc-proxy hls seg {}: HTTP {}", log_url_label(&seg.url), resp.status().as_u16()));
                        }
                        return Err("Ошибка загрузки потока".into());
                    }
                    let raw = resp
                        .body_mut()
                        .with_config()
                        .limit(16 * 1024 * 1024)
                        .read_to_vec()
                        .map_err(|_| "Пустой фрагмент потока".to_string())?;
                    if let Some(k) = key {
                        decrypt_aes128_cbc(&raw, &k, &seg.iv.unwrap_or_else(|| hls_sequence_iv(seg.sequence)))
                    } else {
                        Ok(raw)
                    }
                })
            })
            .collect();

        for handle in handles {
            let bytes = handle.join().map_err(|_| "Ошибка загрузки потока".to_string())??;
            if is_mpeg_ts_stream(&bytes) {
                extract_mpeg_ts_audio(&bytes, &mut audio_pid, out).map_err(|e| format!("Ошибка записи потока: {e}"))?;
            } else {
                out.write_all(&bytes).map_err(|e| format!("Ошибка записи потока: {e}"))?;
            }
        }
    }
    Ok(())
}

pub fn download_hit_to(hit: &Hit, dest_path: &Path) -> Result<String, String> {
    if let Some(parent) = dest_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let tmp = dest_path.with_extension("dlpart");
    let res = (|| -> Result<(), String> {
        let mut file = File::create(&tmp).map_err(|e| format!("Не удалось создать файл: {e}"))?;
        if hit.is_hls {
            download_hls(&hit.url, &hit.headers, &mut file)?;
        } else {
            download_direct(&hit.url, &hit.headers, &mut file)?;
        }
        file.flush().map_err(|e| e.to_string())?;
        Ok(())
    })();
    if let Err(e) = res {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    let codec = sniff_codec_file(&tmp).to_string();
    let _ = fs::remove_file(dest_path);
    fs::rename(&tmp, dest_path).map_err(|e| format!("Не удалось сохранить файл: {e}"))?;
    Ok(codec)
}

/// Ищет трек в сторонних источниках и скачивает во временный файл (до 3 попыток с исключением сбойных).
pub fn resolve_and_download(track: &Track, dest_path: &Path) -> Result<(String, Source, u64), String> {
    init();
    let mut exclude = Vec::new();
    let mut last_err = None;
    for _ in 0..3 {
        let Some(hit) = resolve(track, &exclude) else { break };
        match download_hit_to(&hit, dest_path) {
            Ok(codec) => {
                remember_source(&track.id, hit.source);
                return Ok((codec, hit.source, hit.duration_ms));
            }
            Err(e) => {
                exclude.push(hit.source);
                let mut st = state().lock().unwrap();
                st.pinned_hits.remove(&track.id);
                st.positive_cache.remove(&track.id);
                st.active_sources.remove(&track.id);
                last_err = Some(e);
            }
        }
    }
    if exclude.is_empty() {
        return Err("Трек не найден в других сервисах".into());
    }
    state().lock().unwrap().negative_cache.insert(track.id.clone(), Instant::now());
    clear_active(Some(&track.id));
    Err(last_err.unwrap_or_else(|| "Трек не найден в других сервисах".into()))
}

pub fn save_pinned(track: &Track, hit: &Hit) -> Result<(PathBuf, String), String> {
    init();
    let dir = pinned_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("Не удалось создать папку для источников: {e}"))?;
    let temp = dir.join(format!("{}.part", safe_id(&track.id)));
    let codec = download_hit_to(hit, &temp)?;
    for ext in ["mp3", "m4a", "flac", "aac"] {
        let old = dir.join(format!("{}.{}", safe_id(&track.id), ext));
        if old.exists() {
            let _ = fs::remove_file(old);
        }
    }
    let dest = dir.join(format!("{}.{}", safe_id(&track.id), safe_id(&codec)));
    fs::rename(&temp, &dest).map_err(|e| format!("Не удалось сохранить вариант: {e}"))?;

    let mut st = state().lock().unwrap();
    st.pinned_hits.insert(track.id.clone(), hit.clone());
    st.positive_cache.insert(track.id.clone(), hit.clone());
    st.negative_cache.remove(&track.id);
    st.active_sources.insert(track.id.clone(), hit.source);
    st.saved_sources.insert(track.id.clone(), hit.source);
    st.pinned_records.insert(
        track.id.clone(),
        PinnedRecord {
            source: hit.source,
            url: hit.url.clone(),
            title: hit.title.clone(),
            artist: hit.artist.clone(),
            duration_ms: hit.duration_ms,
            codec: codec.clone(),
        },
    );
    let pinned_snap = st.pinned_records.clone();
    let sources_snap = st.saved_sources.clone();
    drop(st);
    save_pinned_records(&pinned_snap);
    save_sources_map(&sources_snap);
    Ok((dest, codec))
}

pub fn clear_pinned(track_id: &str) {
    init();
    let mut st = state().lock().unwrap();
    st.pinned_hits.remove(track_id);
    st.positive_cache.remove(track_id);
    st.negative_cache.remove(track_id);
    st.active_sources.remove(track_id);
    let removed = st.pinned_records.remove(track_id);
    let snap = st.pinned_records.clone();
    drop(st);
    if let Some(rec) = removed {
        let _ = fs::remove_file(pinned_dir().join(format!("{}.{}", safe_id(track_id), safe_id(&rec.codec))));
        save_pinned_records(&snap);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_track(title: &str, artist: &str, secs: u64) -> Track {
        Track {
            id: "123".into(),
            title: title.into(),
            artists: artist.into(),
            artist_list: vec![(artist.into(), "1".into())],
            duration: Duration::from_secs(secs),
            ..Default::default()
        }
    }

    #[test]
    fn parses_html_sources() {
        let lm = r#"<div class="c-card-mp3 active" data-mp3_id="42" data-artist_name="CUPSIZE" data-song_name="Клей &amp; Мир" data-src_url="/audio/42.mp3"><span class="c-card-mp3__duration">02:35</span></div>"#;
        let parsed = parse_lmusic_html(lm);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].title, "Клей & Мир");
        assert_eq!(parsed[0].stream_url.as_deref(), Some("https://lmusic.kz/audio/42.mp3"));
        assert_eq!(parsed[0].duration_ms, 155_000);

        let pm = r#"<li class="cplayer-sound-item" data-sound-id="7" data-sound-url="https://cdn.mp3.pm/7.mp3"><span class="cplayer-data-sound-author">Луна</span><span class="cplayer-data-sound-title">Грустный дэнс</span><span class="cplayer-data-sound-time">03:10</span></li>"#;
        let parsed = parse_mp3pm_html(pm);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].artist, "Луна");
        assert_eq!(parsed[0].duration_ms, 190_000);

        let uk = r#"<div class="track-item fx" data-track="/mp3/1.mp3" data-title="Швепс" data-artist="sqwore"><div class="track-time">01:40</div></div>"#;
        let parsed = parse_mp3uk_html(uk, "https://mp3uk.net/search?q=x");
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].stream_url.as_deref(), Some("https://mp3uk.net/mp3/1.mp3"));

        let hm = r#"<li class="tracks__item x" data-musmeta='{"id":"9","title":"Тест","artist":"Артист","url":"/get/9.mp3"}'><div class="track__fulltime">02:00</div></li>"#;
        let parsed = parse_hitmotop_html(hm);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].stream_url.as_deref(), Some("https://rus.hitmotop.com/get/9.mp3"));
    }

    #[test]
    fn scoring_filters_variants_and_ranks_matches() {
        let track = sample_track("Грустный дэнс (Deluxe)", "Луна", 190);
        let good = Candidate {
            id: "1".into(),
            title: "Грустный дэнс".into(),
            artist: "Луна".into(),
            duration_ms: 191_000,
            source: Source::LMusic,
            stream_url: None,
            headers: Vec::new(),
            is_hls: false,
        };
        assert!(score_candidate(&track, &good) >= 90);

        let remix = Candidate { title: "Грустный дэнс (slowed remix)".into(), ..good.clone() };
        assert_eq!(score_candidate(&track, &remix), -1);
        assert!(score_loose_candidate(&track, &remix) > 0);

        let wrong_dur = Candidate { duration_ms: 60_000, ..good };
        assert_eq!(score_candidate(&track, &wrong_dur), -1);
    }

    #[test]
    fn decrypts_jiosaavn_and_aes_hls() {
        use aes::cipher::{BlockCipherEncrypt, KeyInit as AesKeyInit};
        use des::cipher::{BlockEncrypt, KeyInit as DesKeyInit};

        // JioSaavn DES-ECB roundtrip.
        let plain = b"http://aac.saavncdn.com/test_96.mp4";
        let pad = 8 - (plain.len() % 8);
        let mut buf = plain.to_vec();
        buf.resize(plain.len() + pad, pad as u8);
        let des_cipher = des::Des::new_from_slice(JIOSAAVN_DES_KEY).unwrap();
        for chunk in buf.chunks_exact_mut(8) {
            des_cipher.encrypt_block(des::cipher::generic_array::GenericArray::from_mut_slice(chunk));
        }
        let b64 = base64::engine::general_purpose::STANDARD.encode(&buf);
        assert_eq!(decrypt_jiosaavn_url(&b64).as_deref(), Some("https://aac.saavncdn.com/test_96.mp4"));

        // HLS AES-128-CBC roundtrip.
        let key = [0x11u8; 16];
        let iv = hls_sequence_iv(42);
        let msg = b"hello hls audio segment!";
        let p = 16 - (msg.len() % 16);
        let mut padded = msg.to_vec();
        padded.resize(msg.len() + p, p as u8);
        let aes_cipher = aes::Aes128::new_from_slice(&key).unwrap();
        let mut enc = Vec::new();
        let mut prev = iv;
        for chunk in padded.chunks_exact(16) {
            let mut xored = [0u8; 16];
            for i in 0..16 {
                xored[i] = chunk[i] ^ prev[i];
            }
            let mut block = xored.into();
            aes_cipher.encrypt_block(&mut block);
            let out_arr: [u8; 16] = block.into();
            enc.extend_from_slice(&out_arr);
            prev = out_arr;
        }
        assert_eq!(decrypt_aes128_cbc(&enc, &key, &iv).unwrap(), msg);

        let m3u8 = "#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:10\n#EXT-X-KEY:METHOD=AES-128,URI=\"/k.key\"\nseg1.ts\n";
        let segs = parse_hls_segments(m3u8, "https://cdn.example.com/hls/index.m3u8");
        assert_eq!(segs.len(), 1);
        assert_eq!(segs[0].key_url.as_deref(), Some("https://cdn.example.com/k.key"));
        assert_eq!(segs[0].sequence, 10);
    }

    #[test]
    fn sniffs_codecs_and_mpeg_ts() {
        assert_eq!(sniff_codec_bytes(b"\x00\x00\x00\x18ftypM4A "), "m4a");
        assert_eq!(sniff_codec_bytes(b"fLaC\x00\x00"), "flac");
        assert_eq!(sniff_codec_bytes(b"ID3\x03\x00"), "mp3");
        assert_eq!(sniff_codec_bytes(b"\xFF\xF1\x50\x80"), "aac");

        let mut pkt = vec![0u8; 188];
        pkt[0] = 0x47;
        pkt[1] = 0x41; // PUSI + PID 0x100
        pkt[2] = 0x00;
        pkt[3] = 0x10; // payload only
        pkt[4..8].copy_from_slice(&[0x00, 0x00, 0x01, 0xC0]);
        pkt[12] = 0; // PES header len 0
        pkt[13..18].copy_from_slice(b"AUDIO");
        assert!(is_mpeg_ts_stream(&pkt));
        let mut out = Vec::new();
        let mut pid = None;
        extract_mpeg_ts_audio(&pkt, &mut pid, &mut out).unwrap();
        assert!(out.starts_with(b"AUDIO"));
    }

    #[test]
    fn encodes_sc_proxy_media_urls_and_parses_rewritten_m3u8() {
        let base = DEFAULT_SC_PROXY;
        let raw = "https://playback.media-streaming.soundcloud.cloud/abc/playlist.m3u8?a=1&b=c+d";
        let hls = sc_proxy_media_url(base, raw, true);
        assert_eq!(
            hls,
            format!("{DEFAULT_SC_PROXY}/sc/media?url=https%3A%2F%2Fplayback.media-streaming.soundcloud.cloud%2Fabc%2Fplaylist.m3u8%3Fa%3D1%26b%3Dc%2Bd&rewrite=1")
        );
        let direct = sc_proxy_media_url("https://proxy.example/", "https://cf-media.sndcdn.com/x.mp3?sig=1=2", false);
        assert_eq!(
            direct,
            "https://proxy.example/sc/media?url=https%3A%2F%2Fcf-media.sndcdn.com%2Fx.mp3%3Fsig%3D1%3D2"
        );
        let assembled = sc_proxy_hls_url("https://proxy.example/", "https://playback.media-streaming.soundcloud.cloud/abc/playlist.m3u8?a=1&b=2");
        assert_eq!(
            assembled,
            "https://proxy.example/sc/hls?url=https%3A%2F%2Fplayback.media-streaming.soundcloud.cloud%2Fabc%2Fplaylist.m3u8%3Fa%3D1%26b%3D2"
        );

        let init_url = sc_proxy_media_url(base, "https://playback.media-streaming.soundcloud.cloud/abc/init.mp4?Policy=x&Signature=y", false);
        let seg_url = sc_proxy_media_url(base, "https://playback.media-streaming.soundcloud.cloud/abc/seg0.m4s?Policy=x&Signature=y", false);
        let m3u8 = format!(
            "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-MAP:URI=\"{init_url}\"\n#EXTINF:10.0,\n{seg_url}\n"
        );
        let segs = parse_hls_segments(&m3u8, &hls);
        assert_eq!(segs.len(), 2);
        assert_eq!(segs[0].url, init_url);
        assert_eq!(segs[1].url, seg_url);
    }

    #[test]
    fn matches_soundcloud_media_hosts_and_parses_content_range() {
        assert!(is_soundcloud_media_host("https://playback.media-streaming.soundcloud.cloud/a/b.m3u8"));
        assert!(is_soundcloud_media_host("https://cf-media.sndcdn.com/track.mp3"));
        assert!(is_soundcloud_media_host("https://sndcdn.com/a"));
        assert!(is_soundcloud_media_host("https://soundcloud.cloud/a"));
        assert!(!is_soundcloud_media_host("https://tune-sc-proxy.netlify.app/sc/search"));
        assert!(!is_soundcloud_media_host("https://evil-sndcdn.com/a.mp3"));
        assert!(!is_soundcloud_media_host("https://example.com/a.mp3"));

        assert_eq!(parse_content_range_total("bytes 0-12287/204800"), Some(204800));
        assert_eq!(parse_content_range_total("bytes 0-10/*"), None);
        assert_eq!(parse_content_range_total(""), None);
    }

    #[test]
    #[ignore]
    fn soundcloud_proxy_end_to_end() {
        let track = sample_track("Around the World", "Daft Punk", 429);
        let hit = try_soundcloud(&track, "Daft Punk Around the World Westend")
            .expect("SoundCloud proxy search+resolve should return a hit");
        assert!(hit.url.starts_with(DEFAULT_SC_PROXY), "expected proxied URL, got {}", hit.url);
        let dest = std::env::temp_dir().join(format!("tune_sc_smoke_{}.audio", now_secs()));
        let codec = download_hit_to(&hit, &dest).expect("download_hit_to should succeed via proxy");
        let size = fs::metadata(&dest).map(|m| m.len()).unwrap_or(0);
        let _ = fs::remove_file(&dest);
        println!("SC proxy smoke test ok: source={:?} is_hls={} codec={} bytes={}", hit.source, hit.is_hls, codec, size);
        assert!(matches!(codec.as_str(), "mp3" | "m4a" | "aac"), "unexpected codec: {codec}");
        assert!(size > 100 * 1024, "downloaded file too small: {size} bytes");
    }
}
