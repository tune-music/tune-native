//! Яндекс Музыка: токен, поиск, библиотека, волна и ссылка на файл трека.
//!
//! Те же запросы делает оригинальный клиент. Данные приложения общеизвестны, их используют
//! открытые клиенты (MarshalX/yandex-music-api).

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine;
use hmac::{Hmac, KeyInit, Mac};
use serde_json::{json, Value};
use sha2::Sha256;

const API: &str = "https://api.music.yandex.net";
const CLIENT: &str = "YandexMusicDesktopAppWindows/5.120.0";
/// Так видеоплеер Яндекса узнаёт браузер: другим клиентам он отвечает `old_browser`
/// без потоков. Официальный клиент — тоже браузер (Electron), с тем же токеном.
pub const BROWSER: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/138.0.0.0 Safari/537.36";
const VIDEO_PLAYER: &str = "https://frontend.vh.yandex.ru/player";
const SIGN_KEY: &[u8] = b"kzqU4XhfCaY6B6JTHODeq5";
const CODECS: [&str; 7] = ["flac", "flac-mp4", "mp3", "aac", "aac-mp4", "he-aac", "he-aac-mp4"];
const TRANSPORT: &str = "encraw";
const WAVE_SEED: &str = "user:onyourwave";
const FROM: &str = "tune-native";

/// Ошибка: токен отозвали или он истёк.
pub const NEED_LOGIN: &str = "NEED_LOGIN";

/// Акустические параметры трека из ответа Волны Яндекса (`sequence[].trackParameters`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct WaveTrackParams {
    pub bpm: f32,
    pub energy: f32,
    pub hue: Option<f32>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Track {
    pub id: String,
    pub title: String,
    pub artists: String,
    pub duration: Duration,
    pub cover: Option<String>,
    pub album: Option<String>,
    pub album_title: String,
    /// Имя и номер каждого исполнителя.
    pub artist_list: Vec<(String, String)>,
    /// С ненормативной лексикой.
    pub explicit: bool,
    /// У Яндекса есть текст песни.
    pub lyrics: bool,
    /// Пачка волны, из которой пришёл трек.
    pub batch: Option<String>,
    /// Яндекс не даёт его слушать: нет прав или трек убран.
    pub unavailable: bool,
    /// Точки плавного перехода в секундах: нарастание и затухание. Есть только у музыки.
    pub fade: Option<Fade>,
    /// Точки перехода для волны-сета: в ней треки сведены плотнее, чем обычно.
    pub mix_fade: Option<Fade>,
    /// Выпуск подкаста или глава книги: Яндекс помнит, где остановились.
    pub remember: bool,
    /// Где остановились в прошлый раз, секунды.
    pub progress: Option<f32>,
    /// Когда вышел выпуск подкаста: «25 сентября 2026».
    pub published: Option<String>,
    /// Выпуск или глава дослушаны или отмечены прослушанными: место тогда сброшено в начало.
    pub finished: bool,
    /// Без подписки играет только отрывок: в оригинале у таких треков значок Плюса.
    pub plus_only: bool,
    /// Громкость по EBU R128 из ответа о треке: интегральная в LUFS и истинный пик в dBTP.
    pub loudness: Option<(f32, f32)>,
    /// Загружен самим пользователем: название и исполнителя можно править.
    pub ugc: bool,
    /// Отрывок из трейлера: играет короткий «умный» фрагмент вместо трека.
    pub smart_preview: bool,
    /// Коды жанров Яндекса (`albums[0].genre` / `genres` из каталога).
    pub genres: Vec<String>,
    /// Год релиза трека или альбома.
    pub year: Option<u32>,
    /// Язык вокала из каталога (`russian` | `foreign` | `instrumental`).
    pub language: Option<String>,
    /// Параметры Волны Яндекса (`bpm`, `energy`, `hue`), если трек пришёл из `sequence`.
    pub wave_params: Option<WaveTrackParams>,
    /// Похожие артисты (ID Яндекса), встроенные в карточку каталога.
    pub similar_artists: Vec<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Fade {
    pub in_start: f32,
    pub in_stop: f32,
    pub out_start: f32,
    pub out_stop: f32,
}

impl Fade {
    pub fn parse(v: &Value) -> Option<Fade> {
        let point = |key: &str| v[key].as_f64().map(|x| x as f32).filter(|x| x.is_finite() && *x >= 0.0);
        let fade = Fade { in_start: point("inStart")?, in_stop: point("inStop")?, out_start: point("outStart")?, out_stop: point("outStop")? };
        (fade.in_stop >= fade.in_start && fade.out_stop > fade.out_start).then_some(fade)
    }
}

impl Track {
    pub fn share_link(&self) -> String {
        match &self.album {
            Some(album) => format!("https://music.yandex.ru/album/{album}/track/{}", self.id),
            None => format!("https://music.yandex.ru/track/{}", self.id),
        }
    }

    /// Так трек называют обратная связь и очередь волны: id:альбом.
    pub fn full_id(&self) -> String {
        match &self.album {
            Some(album) => format!("{}:{album}", self.id),
            None => self.id.clone(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Profile {
    pub uid: String,
    pub name: String,
    pub plus: bool,
    pub login: String,
    pub email: String,
    /// Адрес аватарки. У аккаунта без своей картинки его нет.
    pub avatar: Option<String>,
    /// До какого дня действует подписка, в виде ДД.ММ.ГГГГ.
    pub plus_until: Option<String>,
    /// Подписка получена от владельца семейной группы.
    pub family: bool,
}

impl Playlist {
    pub fn album(id: &str, title: &str) -> Self {
        Self { source: Source::Album, owner: String::new(), kind: id.to_string(), title: title.to_string(), count: 1, cover: None }
    }

    pub fn artist(id: &str, title: &str) -> Self {
        Self { source: Source::Artist, owner: String::new(), kind: id.to_string(), title: title.to_string(), count: 1, cover: None }
    }
}

/// Откуда берутся треки списка.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Source {
    Playlist,
    Album,
    Artist,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Playlist {
    pub source: Source,
    pub owner: String,
    pub kind: String,
    pub title: String,
    pub count: u64,
    pub cover: Option<String>,
}

/// Что пользователь закрепил в боковой панели.
#[derive(Clone, Debug)]
pub enum PinTarget {
    List(Playlist),
    Wave(Vec<String>),
}

#[derive(Clone, Debug)]
pub struct Pin {
    /// Что он открывает и включает.
    pub target: PinTarget,
    pub title: String,
    pub subtitle: String,
    pub cover: Option<String>,
    pub round: bool,
    /// Цвет под картинкой волны: сама картинка прозрачная.
    pub color: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Wave {
    pub session: String,
    pub tracks: Vec<Track>,
    /// Затравки, с которыми Яндекс ведёт сессию.
    pub seeds: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct FileInfo {
    pub url: String,
    pub key: Option<String>,
    pub codec: String,
    /// Кбит/с; ноль, если Яндекс не сказал.
    pub bitrate: u64,
    /// Качество, которое Яндекс дал на самом деле: lossless он отдаёт не всем и не всегда.
    pub quality: String,
}

/// Что играет: подпись и качество файла.
#[derive(Clone, Debug, PartialEq)]
pub struct Sound {
    pub label: String,
    pub quality: String,
}

impl Sound {
    /// Яндекс дал хуже, чем просили.
    pub fn below(&self, asked: &str) -> bool {
        let rank = |quality: &str| ["lq", "nq", "hq", "lossless"].iter().position(|known| *known == quality);
        matches!((rank(&self.quality), rank(asked)), (Some(got), Some(asked)) if got < asked)
    }
}

impl FileInfo {
    pub fn sound(&self) -> Sound {
        Sound { label: self.label(), quality: self.quality.clone() }
    }

    /// Что слышит пользователь, например «AAC, 256 кбит/с».
    pub fn label(&self) -> String {
        match self.bitrate {
            0 => codec_name(&self.codec),
            bitrate => format!("{}, {bitrate} кбит/с", codec_name(&self.codec)),
        }
    }
}

pub fn codec_name(codec: &str) -> String {
    match codec {
        "flac" | "flac-mp4" => "FLAC".to_string(),
        "mp3" => "MP3".to_string(),
        "aac" | "aac-mp4" => "AAC".to_string(),
        "he-aac" | "he-aac-mp4" => "HE-AAC".to_string(),
        other => other.to_uppercase(),
    }
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(15))).http_status_as_error(false).build().into()
}

pub fn data_dir() -> PathBuf {
    PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default()).join("dev.tune.native")
}

/// Журнал ошибок: у собранной программы нет консоли, а без журнала редкую ошибку не найти.
/// Больше полумегабайта — старый журнал уходит в `log.old.txt`.
pub fn log(message: &str) {
    use std::io::Write;
    let path = data_dir().join("log.txt");
    if std::fs::metadata(&path).is_ok_and(|meta| meta.len() > 512 * 1024) {
        let _ = std::fs::rename(&path, data_dir().join("log.old.txt"));
    }
    let seconds = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(file, "{seconds} {message}");
    }
}

fn token_path() -> PathBuf {
    data_dir().join("token")
}

pub fn load_token() -> Option<String> {
    let token = std::fs::read_to_string(token_path()).ok()?;
    let token = token.trim();
    (!token.is_empty()).then(|| token.to_string())
}

pub fn save_token(token: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(data_dir())?;
    std::fs::write(token_path(), token)
}

/// Куки страницы входа: без них Яндекс помнит аккаунт, как браузер.
pub fn login_data_dir() -> PathBuf {
    data_dir().join("login")
}

pub fn logout() {
    clear_sync_session();
    forget_cache();
    let _ = std::fs::remove_file(token_path());
    let _ = std::fs::remove_dir_all(login_data_dir());
}

/// Сколько живёт ответ сервера: повторный заход на страницу не должен идти в сеть.
const CACHE_TIME: Duration = Duration::from_secs(120);
const CACHE_SIZE: usize = 64;
/// Паузы перед повтором, когда Яндекс просит подождать.
const BUSY_WAITS: [Duration; 2] = [Duration::from_secs(1), Duration::from_secs(3)];
/// Сколько блоков главной грузить одновременно.
const HOME_PARALLEL: usize = 4;
const BUSY: &str = "Яндекс просит подождать: слишком много запросов";

#[derive(Default)]
struct Cache {
    entries: HashMap<String, (Instant, Value)>,
}

impl Cache {
    fn get(&self, key: &str, now: Instant) -> Option<Value> {
        self.entries.get(key).filter(|(at, _)| now.duration_since(*at) < CACHE_TIME).map(|(_, value)| value.clone())
    }

    fn put(&mut self, key: String, value: Value, now: Instant) {
        self.entries.retain(|_, (at, _)| now.duration_since(*at) < CACHE_TIME);
        if self.entries.len() >= CACHE_SIZE {
            if let Some(oldest) = self.entries.iter().min_by_key(|(_, (at, _))| *at).map(|(key, _)| key.clone()) {
                self.entries.remove(&oldest);
            }
        }
        self.entries.insert(key, (now, value));
    }
}

static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(Mutex::default);

/// Любое изменение на сервере делает сохранённые ответы устаревшими.
fn forget_cache() {
    CACHE.lock().unwrap().entries.clear();
}

/// История и ссылки на файлы всегда нужны свежими.
fn cacheable(path: &str) -> bool {
    !path.starts_with("music-history") && !path.contains("file-info") && !path.starts_with("rotor") && !path.ends_with("/lyrics")
}

fn get_fresh(path: &str, query: &[(&str, &str)], token: &str) -> Result<Value, String> {
    let mut waits = BUSY_WAITS.iter();
    loop {
        match fetch(path, query, token) {
            Err(e) if e == BUSY => match waits.next() {
                Some(wait) => std::thread::sleep(*wait),
                None => return Err(e),
            },
            other => return other,
        }
    }
}

fn get(path: &str, query: &[(&str, &str)], token: &str) -> Result<Value, String> {
    let key = format!("{path}?{query:?}");
    if cacheable(path) {
        if let Some(value) = CACHE.lock().unwrap().get(&key, Instant::now()) {
            return Ok(value);
        }
    }
    let value = get_fresh(path, query, token)?;
    if cacheable(path) {
        CACHE.lock().unwrap().put(key, value.clone(), Instant::now());
    }
    Ok(value)
}

fn fetch(path: &str, query: &[(&str, &str)], token: &str) -> Result<Value, String> {
    let mut req = agent()
        .get(format!("{API}/{path}"))
        .header("Authorization", &format!("OAuth {token}"))
        .header("X-Yandex-Music-Client", CLIENT);
    for (k, v) in query {
        req = req.query(*k, *v);
    }
    let resp = req.call().map_err(|e| format!("Не удалось связаться с Яндексом: {e}"))?;
    let status = resp.status().as_u16();
    if status == 401 {
        return Err(NEED_LOGIN.into());
    }
    if status == 429 {
        return Err(BUSY.into());
    }
    let body = resp.into_body().read_to_string().map_err(|e| e.to_string())?;
    let v: Value = serde_json::from_str(&body).map_err(|_| format!("Яндекс ответил {status}"))?;
    if status != 200 {
        let name = v["error"]["name"].as_str().or(v["result"]["message"].as_str()).unwrap_or("ошибка");
        return Err(format!("Яндекс ответил {status}: {name}"));
    }
    Ok(v)
}

fn post(path: &str, content_type: &str, body: String, token: &str) -> Result<Value, String> {
    // «Слишком много запросов» бывает на запуске, когда всё грузится разом: ждём и повторяем.
    let mut waits = BUSY_WAITS.iter();
    loop {
        match post_once(path, content_type, body.clone(), token) {
            Err(e) if e == BUSY => match waits.next() {
                Some(wait) => std::thread::sleep(*wait),
                None => return Err(e),
            },
            other => return other,
        }
    }
}

fn post_once(path: &str, content_type: &str, body: String, token: &str) -> Result<Value, String> {
    // Отзывы волны и отчёты о прослушивании ничего из сохранённого не меняют.
    if !path.starts_with("rotor") && !path.starts_with("words") && !path.starts_with("wheel") && !path.starts_with("plays") && !path.starts_with("lyric-views") && !path.starts_with("availability") && !path.starts_with("streams/progress/sync") {
        forget_cache();
    }
    let resp = agent()
        .post(format!("{API}/{path}"))
        .header("Authorization", &format!("OAuth {token}"))
        .header("X-Yandex-Music-Client", CLIENT)
        .header("Content-Type", content_type)
        .send(body)
        .map_err(|e| format!("Не удалось связаться с Яндексом: {e}"))?;
    let status = resp.status().as_u16();
    if status == 401 {
        return Err(NEED_LOGIN.into());
    }
    if status == 429 {
        return Err(BUSY.into());
    }
    let body = resp.into_body().read_to_string().map_err(|e| e.to_string())?;
    let v: Value = serde_json::from_str(&body).map_err(|_| format!("Яндекс ответил {status}"))?;
    if status != 200 {
        let name = v["error"]["name"].as_str().or(v["result"]["message"].as_str()).unwrap_or("ошибка");
        return Err(format!("Яндекс ответил {status}: {name}"));
    }
    Ok(v)
}

/// Часть ответов лежит в result, часть — сразу в корне.
fn result(v: &Value) -> &Value {
    if v["result"].is_object() || v["result"].is_array() {
        &v["result"]
    } else {
        v
    }
}

fn parse_artist_list(v: &Value) -> Vec<(String, String)> {
    v.as_array().into_iter().flatten().filter_map(|a| Some((a["name"].as_str()?.to_string(), id_text(&a["id"]).unwrap_or_default()))).collect()
}

/// У загруженных пользователем треков исполнители — одна строка «А, Б, В», а номер
/// один на всех или его нет. Таких разбиваем по именам; пустой номер значит «искать по имени».
fn parse_track_artists(v: &Value) -> Vec<(String, String)> {
    if v["trackSource"].as_str() != Some("UGC") {
        return parse_artist_list(&v["artists"]);
    }
    let line = v["artists"].as_array().into_iter().flatten().filter_map(|a| a["name"].as_str()).collect::<Vec<_>>().join(", ");
    let names: Vec<&str> = line.split(", ").filter(|name| !name.is_empty()).collect();
    let single = id_text(&v["artists"][0]["id"]).filter(|_| names.len() == 1);
    names.into_iter().map(|name| (name.to_string(), single.clone().unwrap_or_default())).collect()
}

fn parse_track(v: &Value) -> Option<Track> {
    let patched = crate::uncensor::patch_track(v);
    let v = patched.as_ref().unwrap_or(v);
    let id = match &v["id"] {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => return None,
    };
    let artists = v["artists"].as_array().into_iter().flatten().filter_map(|a| a["name"].as_str()).collect::<Vec<_>>().join(", ");
    let mut genres: Vec<String> = v["genres"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|g| g.as_str().map(|s| s.trim().to_ascii_lowercase()))
        .filter(|s| !s.is_empty())
        .collect();
    if let Some(album_genre) = v["albums"][0]["genre"].as_str().map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty()) {
        if !genres.contains(&album_genre) {
            genres.push(album_genre);
        }
    }
    let year = v["year"]
        .as_u64()
        .or_else(|| v["albums"][0]["year"].as_u64())
        .and_then(|y| u32::try_from(y).ok())
        .filter(|&y| y > 0);
    let language = v["language"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase());
    let similar_artists = v["similarArtists"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(id_text)
        .collect();
    Some(Track {
        ugc: v["trackSource"].as_str() == Some("UGC"),
        id,
        title: v["title"].as_str()?.to_string(),
        artists,
        duration: Duration::from_millis(v["durationMs"].as_u64().unwrap_or(0)),
        cover: v["coverUri"].as_str().filter(|c| !c.is_empty()).map(str::to_string),
        album: v["albums"][0]["id"].as_u64().map(|a| a.to_string()),
        album_title: v["albums"][0]["title"].as_str().unwrap_or_default().to_string(),
        artist_list: parse_track_artists(v),
        explicit: v["contentWarning"].as_str() == Some("explicit"),
        lyrics: v["lyricsInfo"]["hasAvailableSyncLyrics"].as_bool() == Some(true) || v["lyricsInfo"]["hasAvailableTextLyrics"].as_bool() == Some(true),
        batch: None,
        unavailable: v["available"].as_bool() == Some(false),
        plus_only: v["availableFullWithoutPermission"].as_bool() == Some(false),
        loudness: v["r128"]["i"].as_f64().zip(v["r128"]["tp"].as_f64()).map(|(i, tp)| (i as f32, tp as f32)),
        smart_preview: false,
        // Как в оригинале: переход только между музыкальными треками, не подкастами и книгами.
        fade: Fade::parse(&v["fade"]).filter(|_| v["type"].as_str() == Some("music")),
        mix_fade: Fade::parse(&v["mixFade"]).filter(|_| v["type"].as_str() == Some("music")),
        remember: v["rememberPosition"].as_bool() == Some(true),
        progress: v["streamProgress"]["endPositionSec"].as_f64().map(|x| x as f32),
        published: v["pubDate"].as_str().and_then(release_date),
        finished: v["streamProgress"]["everFinished"].as_bool() == Some(true),
        genres,
        year,
        language,
        wave_params: None,
        similar_artists,
    })
}

pub fn search(text: &str, token: &str) -> Result<Vec<Track>, String> {
    let v = get("search", &[("text", text), ("type", "track"), ("page", "0")], token)?;
    let mut out: Vec<Track> = crate::uncensor::search_tracks(text).iter().filter_map(parse_track).collect();
    let mut seen: std::collections::HashSet<String> = out.iter().map(|t| t.id.clone()).collect();
    for track in v["result"]["tracks"]["results"].as_array().into_iter().flatten().filter_map(parse_track) {
        if seen.insert(track.id.clone()) {
            out.push(track);
        }
    }
    Ok(out)
}

/// Сырой ответ API для разбора новых запросов: `tune-native --api путь`.
pub fn raw(path: &str, token: &str) -> Result<String, String> {
    get(path, &[], token).map(|v| serde_json::to_string_pretty(&v).unwrap_or_default())
}

/// Прошёл ли аккаунт мастер первого запуска: иначе оригинал предлагает выбрать исполнителей.
pub fn wizard_passed(token: &str) -> Result<bool, String> {
    let v = get("account/settings", &[], token)?;
    Ok(result(&v)["wizardIsPassed"].as_bool().unwrap_or(true))
}

/// Жанры мастера: номер для запроса и название, первым «Микс» — всё вместе.
pub fn wizard_genres(token: &str) -> Result<Vec<(String, String)>, String> {
    let v = get("feed/wizard2-new/get-genres", &[], token)?;
    Ok(result(&v)["genres"].as_array().into_iter().flatten().filter_map(|g| Some((g["id"].as_str()?.to_string(), g["title"].as_str()?.to_string()))).collect())
}

/// Ещё исполнители жанра для мастера, кроме уже показанных.
pub fn wizard_artists(genre: &str, showed: &[String], liked: &[String], count: usize, token: &str) -> Result<Vec<Card>, String> {
    let ids = |list: &[String]| list.iter().filter_map(|id| id.parse::<u64>().ok()).collect::<Vec<_>>();
    let body = json!({ "genre": genre, "showedArtists": ids(showed), "likedArtists": ids(liked), "unlikedArtists": [], "countOfNewArtists": count });
    let v = post("feed/wizard2-new/get-artists-by-genre", "application/json", body.to_string(), token)?;
    Ok(result(&v)["artists"].as_array().into_iter().flatten().filter_map(artist_card).collect())
}

/// Завершает мастер: выбранные исполнители уходят в рекомендации, мастер больше не предлагается.
pub fn wizard_finish(genre: &str, liked: &[String], token: &str) -> Result<(), String> {
    let ids: Vec<u64> = liked.iter().filter_map(|id| id.parse().ok()).collect();
    let body = json!({ "genre": genre, "likedArtists": ids, "unlikedArtists": [] });
    post("feed/wizard2-new/finish", "application/json", body.to_string(), token).map(|_| ())
}

/// Включено ли «Меньше ИИ» в аккаунте.
pub fn ai_reduction(token: &str) -> Result<bool, String> {
    let v = get("account/settings", &[], token)?;
    Ok(result(&v)["aiContentReductionEnabled"].as_bool().unwrap_or(false))
}

pub fn set_ai_reduction(enabled: bool, token: &str) -> Result<(), String> {
    post(&format!("account/settings?aiContentReductionEnabled={enabled}"), "application/x-www-form-urlencoded", String::new(), token).map(|_| ())
}

/// «Показывать раздел «Детям»» в настройках аккаунта.
pub fn set_child_mode(enabled: bool, token: &str) -> Result<(), String> {
    post(&format!("account/settings?childModEnabled={enabled}"), "application/x-www-form-urlencoded", String::new(), token).map(|_| ())
}

pub fn profile(token: &str) -> Result<Profile, String> {
    let v = get("account/status", &[], token)?;
    let v = result(&v);
    let account = &v["account"];
    let uid = account["uid"].as_u64().map(|u| u.to_string()).ok_or("Яндекс не сообщил номер аккаунта")?;
    let name = account["displayName"].as_str().or(account["firstName"].as_str()).or(account["login"].as_str()).unwrap_or_default();
    // Без этих сведений приложение работает: их показывает только окно аккаунта.
    let about = get("account/about", &[], token).unwrap_or_default();
    let about = result(&about);
    Ok(Profile {
        uid,
        name: name.to_string(),
        plus: v["plus"]["hasPlus"].as_bool().unwrap_or(false),
        login: about["login"].as_str().or(account["login"].as_str()).unwrap_or_default().to_string(),
        email: about["email"].as_str().or(v["defaultEmail"].as_str()).unwrap_or_default().to_string(),
        avatar: about["avatarId"].as_str().and_then(avatar_uri),
        plus_until: v["subscription"]["autoRenewable"][0]["expires"].as_str().and_then(short_date),
        family: account["nonOwnerFamilyMember"].as_bool().unwrap_or(false),
    })
}

/// 0/0-0 Яндекс отдаёт тем, кто не ставил себе картинку.
fn avatar_uri(id: &str) -> Option<String> {
    (!id.is_empty() && id != "0/0-0").then(|| format!("avatars.mds.yandex.net/get-yapic/{id}/%%"))
}

fn short_date(stamp: &str) -> Option<String> {
    let (year, month, day) = (stamp.get(0..4)?, stamp.get(5..7)?, stamp.get(8..10)?);
    Some(format!("{day}.{month}.{year}"))
}

fn merge_prefix_ids(prefix: Vec<String>, base: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(prefix.len() + base.len());
    for id in prefix.into_iter().chain(base) {
        if seen.insert(id.clone()) {
            out.push(id);
        }
    }
    out
}

fn parse_iso_epoch_sec(v: &Value) -> Option<u64> {
    if let Some(n) = v.as_u64() {
        return Some(if n >= 10_000_000_000 { n / 1000 } else { n });
    }
    let s = v.as_str()?.trim();
    if s.len() < 19 || s.as_bytes().get(10) != Some(&b'T') {
        return None;
    }
    let year: i64 = s.get(0..4)?.parse().ok()?;
    let month: i64 = s.get(5..7)?.parse().ok()?;
    let day: i64 = s.get(8..10)?.parse().ok()?;
    let hour: i64 = s.get(11..13)?.parse().ok()?;
    let min: i64 = s.get(14..16)?.parse().ok()?;
    let sec: i64 = s.get(17..19)?.parse().ok()?;
    let tz_start = s[19..].find(['Z', 'z', '+', '-']).map(|i| 19 + i);
    let offset_secs: i64 = match tz_start.and_then(|idx| s.get(idx..)) {
        None | Some("Z") | Some("z") => 0,
        Some(tz) => {
            let sign = if tz.starts_with('-') { -1 } else { 1 };
            let digits: String = tz[1..].chars().filter(|c| c.is_ascii_digit()).collect();
            let oh: i64 = digits.get(0..2).and_then(|x| x.parse().ok()).unwrap_or(0);
            let om: i64 = digits.get(2..4).and_then(|x| x.parse().ok()).unwrap_or(0);
            sign * (oh * 3_600 + om * 60)
        }
    };
    let epoch = days_from_civil(year, month, day) * 86_400 + hour * 3_600 + min * 60 + sec - offset_secs;
    (epoch >= 0).then_some(epoch as u64)
}

fn merge_timed_ordered<T>(
    local: Vec<(T, u64)>,
    remote: Vec<(T, Option<u64>)>,
    ascending: bool,
    id_of: impl Fn(&T) -> &str,
) -> Vec<T> {
    let mut local_q: std::collections::VecDeque<(T, u64)> = local.into();
    let mut remote_q: std::collections::VecDeque<(T, Option<u64>)> = remote.into();
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(local_q.len() + remote_q.len());
    let mut last_remote_ts: Option<u64> = None;

    let mut push = |item: T| {
        let id = id_of(&item).to_string();
        if seen.insert(id) {
            out.push(item);
        }
    };

    while !local_q.is_empty() && !remote_q.is_empty() {
        let local_ts = local_q.front().unwrap().1;
        let remote_ts = remote_q.front().unwrap().1.or(last_remote_ts);
        let take_remote = matches!(remote_ts, Some(rt) if if ascending { rt < local_ts } else { rt > local_ts });
        if take_remote {
            let (item, ts) = remote_q.pop_front().unwrap();
            if ts.is_some() {
                last_remote_ts = ts;
            }
            push(item);
        } else {
            let (item, _) = local_q.pop_front().unwrap();
            push(item);
        }
    }
    for (item, _) in local_q {
        push(item);
    }
    for (item, _) in remote_q {
        push(item);
    }
    out
}

fn merge_timed_desc<T>(local: Vec<(T, u64)>, remote: Vec<(T, Option<u64>)>, id_of: impl Fn(&T) -> &str) -> Vec<T> {
    merge_timed_ordered(local, remote, false, id_of)
}

fn merge_timed_playlist<T>(
    mut local: Vec<(T, u64)>,
    remote: Vec<(T, Option<u64>)>,
    force_desc: bool,
    id_of: impl Fn(&T) -> &str,
) -> Vec<T> {
    let first_ts = remote.iter().find_map(|(_, ts)| *ts);
    let last_ts = remote.iter().rev().find_map(|(_, ts)| *ts);
    let ascending = !force_desc && matches!((first_ts, last_ts), (Some(a), Some(b)) if a < b);
    if ascending {
        local.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| id_of(&a.0).cmp(id_of(&b.0))));
    } else {
        local.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| id_of(&a.0).cmp(id_of(&b.0))));
    }
    merge_timed_ordered(local, remote, ascending, id_of)
}

/// Номера треков из «Мне нравится», сначала новые.
pub fn liked_ids(uid: &str, token: &str) -> Result<Vec<String>, String> {
    if let Ok(ids) = full_liked_ids_for(Some(uid), token) {
        return Ok(ids);
    }
    let v = get(&format!("users/{uid}/likes/tracks"), &[], token)?;
    Ok(merge_timed_desc(
        crate::uncensor::local_liked_tracks_timed(),
        parse_liked_timed(result(&v)),
        |id| id.as_str(),
    ))
}

pub fn full_liked_ids(token: &str) -> Result<Vec<String>, String> {
    full_liked_ids_for(None, token)
}

fn full_liked_ids_for(uid: Option<&str>, token: &str) -> Result<Vec<String>, String> {
    let value = post("collection/sync", "application/json", r#"{"likedTracks":{"revision":0}}"#.to_string(), token)?;
    let mut remote = parse_full_liked_timed(result(&value))?;
    if !remote.is_empty() && remote.iter().all(|(_, ts)| ts.is_none()) {
        if let Some(uid) = uid {
            if let Ok(v) = get(&format!("users/{uid}/likes/tracks"), &[], token) {
                let ts_map: HashMap<String, u64> = parse_liked_timed(result(&v))
                    .into_iter()
                    .filter_map(|(id, ts)| Some((id, ts?)))
                    .collect();
                for (id, ts) in &mut remote {
                    *ts = ts_map.get(id).copied();
                }
            }
        }
    }
    Ok(merge_timed_desc(
        crate::uncensor::local_liked_tracks_timed(),
        remote,
        |id| id.as_str(),
    ))
}

fn parse_full_liked_timed(value: &Value) -> Result<Vec<(String, Option<u64>)>, String> {
    let rows = value["values"]["likedTracks"]["values"]["liked"].as_array().ok_or("Яндекс не прислал полный список лайков")?;
    let mut seen = std::collections::HashSet::new();
    Ok(rows
        .iter()
        .filter_map(|track| {
            let id = id_text(&track["trackId"]).or_else(|| id_text(&track["id"]))?;
            let ts = parse_iso_epoch_sec(&track["timestamp"]).or_else(|| parse_iso_epoch_sec(&track["addedAt"]));
            Some((id, ts))
        })
        .filter(|(id, _)| seen.insert(id.clone()))
        .collect())
}

fn parse_full_liked_ids(value: &Value) -> Result<Vec<String>, String> {
    Ok(parse_full_liked_timed(value)?.into_iter().map(|(id, _)| id).collect())
}

fn parse_liked_timed(v: &Value) -> Vec<(String, Option<u64>)> {
    v["library"]["tracks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| Some((id_text(&t["id"])?, parse_iso_epoch_sec(&t["timestamp"]))))
        .collect()
}

fn parse_liked_ids(v: &Value) -> Vec<String> {
    parse_liked_timed(v).into_iter().map(|(id, _)| id).collect()
}

/// Изменились ли «Мне нравится» с ревизии `revision`, например на другом устройстве.
/// Без изменений Яндекс отвечает коротким `no-updates`, поэтому проверять можно часто.
pub fn likes_since(uid: &str, revision: u64, token: &str) -> Result<Option<(Vec<String>, u64)>, String> {
    let since = revision.to_string();
    let v = get(&format!("users/{uid}/likes/tracks"), &[("if-modified-since-revision", &since)], token)?;
    let Some((_, next_revision)) = parse_likes_since(&v, revision)? else { return Ok(None) };
    // Some removed tracks are absent from the public playlist, even though their like is saved.
    let ids = full_liked_ids_for(Some(uid), token)?;
    Ok(Some((ids, next_revision)))
}

fn parse_likes_since(v: &Value, revision: u64) -> Result<Option<(Vec<String>, u64)>, String> {
    // `result` здесь бывает строкой, а `result()` отдаёт строку целым ответом — смотрим сами.
    if v["result"].as_str() == Some("no-updates") {
        return Ok(None);
    }
    let v = result(v);
    // Без списка треков это не «лайков нет», а непонятный ответ: старый список не трогаем.
    if !v["library"]["tracks"].is_array() {
        return Err("сверка лайков: в ответе нет списка треков".to_string());
    }
    Ok(Some((parse_liked_ids(v), v["library"]["revision"].as_u64().unwrap_or(revision))))
}

/// Сведения о треках в том же порядке, что и номера.
pub fn tracks_by_ids(ids: &[String], token: &str) -> Result<Vec<Track>, String> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let yandex_ids: Vec<&str> = ids
        .iter()
        .map(String::as_str)
        .filter(|id| !crate::uncensor::is_synthetic_track_id(id))
        .collect();
    let found: Vec<Track> = if yandex_ids.is_empty() {
        Vec::new()
    } else {
        let body = format!("track-ids={}", yandex_ids.join("%2C"));
        let v = post("tracks", "application/x-www-form-urlencoded", body, token)?;
        v["result"].as_array().into_iter().flatten().filter_map(parse_track).collect()
    };
    Ok(ids.iter().filter_map(|id| {
        found.iter().find(|t| t.id == *id).cloned().or_else(|| {
            crate::uncensor::catalog_track_json(id).as_ref().and_then(parse_track).or_else(|| {
                if crate::uncensor::file(id).is_none() { return None }
                parse_track(&json!({"id": id, "available": false}))
            })
        })
    }).collect())
}

pub fn catalog_track(id: &str) -> Option<Track> {
    crate::uncensor::catalog_track_json(id).as_ref().and_then(parse_track)
}

/// Какие из треков Яндекс закрыл или удалил: `available: false` в ответе как есть, до
/// подмены «Без цензуры».
pub fn unavailable_ids(ids: &[String], token: &str) -> Result<Vec<String>, String> {
    let body = format!("track-ids={}", ids.join("%2C"));
    let v = post("tracks", "application/x-www-form-urlencoded", body, token)?;
    Ok(v["result"].as_array().into_iter().flatten().filter(|t| t["available"].as_bool() == Some(false)).filter_map(|t| id_text(&t["id"])).collect())
}

/// Номера похожих исполнителей.
pub fn similar_artist_ids(id: &str, token: &str) -> Result<Vec<String>, String> {
    if crate::uncensor::is_synthetic_artist_id(id) {
        return Ok(Vec::new());
    }
    let v = get(&format!("artists/{id}/similar"), &[], token)?;
    Ok(result(&v)["similarArtists"].as_array().into_iter().flatten().filter_map(|a| id_text(&a["id"])).collect())
}

/// Сколько найденных треков показываем при поиске внутри списка.
const FILTER_LIMIT: usize = 300;
const FILTER_PAGE: usize = 100;

fn parse_filter_ids(v: &Value) -> Vec<String> {
    result(v)["playlistTrackIds"].as_array().into_iter().flatten().filter_map(|id| id.as_str()).take(FILTER_LIMIT).map(str::to_string).collect()
}

/// Поиск внутри плейлиста на сервере. Лайки для него тоже плейлист.
pub fn search_playlist(uid: &str, kind: &str, part: &str, token: &str) -> Result<Vec<Track>, String> {
    if uid == crate::uncensor::CATALOG_OWNER {
        let (_, ids) = crate::uncensor::catalog_playlist(kind)
            .ok_or_else(|| "Плейлист не найден в каталоге Tune".to_string())?;
        let matched: Vec<String> = ids
            .into_iter()
            .filter(|id| crate::uncensor::track_matches_query(id, part))
            .take(FILTER_LIMIT)
            .collect();
        return tracks_by_ids(&matched, token);
    }
    let local_candidates = if kind == "3" {
        crate::uncensor::local_liked_tracks()
    } else {
        crate::uncensor::local_playlist_tracks(uid, kind)
    };
    let local_ids: Vec<String> = local_candidates
        .into_iter()
        .filter(|id| crate::uncensor::track_matches_query(id, part))
        .take(FILTER_LIMIT)
        .collect();
    let local_tracks = if local_ids.is_empty() {
        Vec::new()
    } else {
        tracks_by_ids(&local_ids, token).unwrap_or_default()
    };

    let mut tracks = local_tracks;
    let mut seen: HashSet<String> = tracks.iter().map(|t| t.id.clone()).collect();
    match get(&format!("search-playlist/{uid}/{kind}"), &[("part", part)], token) {
        Ok(v) => {
            for page in parse_filter_ids(&v).chunks(FILTER_PAGE) {
                for track in tracks_by_ids(page, token)? {
                    if seen.insert(track.id.clone()) {
                        tracks.push(track);
                    }
                }
            }
            Ok(tracks)
        }
        Err(_) if !tracks.is_empty() => Ok(tracks),
        Err(e) => Err(e),
    }
}

fn parse_credits(v: &Value) -> Vec<(String, String)> {
    let items = result(v)["credits"].as_array().into_iter().flatten();
    items.filter_map(|item| Some((item["title"].as_str()?.to_string(), item["value"].as_str().filter(|value| !value.is_empty())?.to_string()))).collect()
}

/// Сведения о треке: исполнитель, авторы, лейбл.
/// Окно «Сведения о треке»: строки сведений и похожие треки.
#[derive(Clone, Debug, Default)]
pub struct TrackDetails {
    pub facts: Vec<(String, String)>,
    pub similar: Vec<Track>,
}

/// Русское название жанра по коду из ответа трека, например rock → «Рок».
fn genre_title(genres: &Value, code: &str) -> Option<String> {
    let list = genres.as_array()?;
    list.iter().chain(list.iter().flat_map(|genre| genre["subGenres"].as_array().into_iter().flatten())).find(|genre| genre["id"].as_str() == Some(code)).and_then(|genre| {
        genre["titles"]["ru"]["title"].as_str().or(genre["title"].as_str()).map(str::to_string)
    })
}

fn parse_details(full: &Value, genres: &Value, credits: Vec<(String, String)>) -> TrackDetails {
    let track = &full["track"];
    let album = &track["albums"][0];
    let mut facts = Vec::new();
    if let Some(genre) = album["genre"].as_str().and_then(|code| genre_title(genres, code)) {
        facts.push(("Жанр".to_string(), genre));
    }
    if let Some(year) = album["year"].as_u64() {
        facts.push(("Год".to_string(), year.to_string()));
    }
    if let Some(version) = track["version"].as_str().map(str::trim).filter(|version| !version.is_empty()) {
        facts.push(("Издание".to_string(), version.to_string()));
    }
    facts.extend(credits);
    TrackDetails { facts, similar: full["similarTracks"].as_array().into_iter().flatten().filter_map(parse_track).collect() }
}

/// Авторы — главное в окне, остальное дополняет их и может не прийти.
pub fn track_details(id: &str, token: &str) -> Result<TrackDetails, String> {
    if crate::uncensor::is_synthetic_track_id(id) {
        let mut facts = vec![("Источник".to_string(), "Каталог Tune".to_string())];
        let mut similar = Vec::new();
        if let Some(track) = crate::uncensor::catalog_track_json(id).as_ref().and_then(parse_track) {
            if let Some(album_id) = track.album.as_deref() {
                if !track.album_title.is_empty() {
                    facts.push(("Альбом".to_string(), track.album_title.clone()));
                }
                if let Some(alb) = crate::uncensor::catalog_album_json(album_id) {
                    if let Some(year) = alb["year"].as_u64() {
                        facts.push(("Год".to_string(), year.to_string()));
                    }
                }
                if let Some(volumes) = crate::uncensor::album_volumes(album_id) {
                    let peers: Vec<String> = volumes
                        .into_iter()
                        .flatten()
                        .filter(|tid| tid != id)
                        .take(15)
                        .collect();
                    if !peers.is_empty() {
                        similar = tracks_by_ids(&peers, token).unwrap_or_default();
                    }
                }
            }
        }
        return Ok(TrackDetails { facts, similar });
    }
    let credits = parse_credits(&get(&format!("tracks/{id}/credits"), &[], token)?);
    let full = get(&format!("tracks/{id}/full-info"), &[], token).map(|v| result(&v).clone()).unwrap_or(Value::Null);
    let genres = get("genres", &[], token).map(|v| result(&v).clone()).unwrap_or(Value::Null);
    Ok(parse_details(&full, &genres, credits))
}

pub fn set_liked(uid: &str, track_id: &str, liked: bool, token: &str) -> Result<(), String> {
    if crate::uncensor::is_synthetic_track_id(track_id) {
        return crate::uncensor::set_local_track_liked(track_id, liked);
    }
    let path = if liked {
        format!("users/{uid}/likes/tracks/add?track-id={track_id}")
    } else {
        format!("users/{uid}/likes/tracks/{track_id}/remove")
    };
    let v = post(&path, "application/x-www-form-urlencoded", String::new(), token)?;
    if result(&v)["revision"].is_null() && !full_liked_ids(token).is_ok_and(|ids| ids.iter().any(|id| id == track_id) == liked) {
        return Err("Яндекс не сохранил лайк".into());
    }
    Ok(())
}

/// Дизлайк: Яндекс больше не предложит этот трек.
pub fn set_disliked(uid: &str, track_id: &str, disliked: bool, token: &str) -> Result<(), String> {
    if crate::uncensor::is_synthetic_track_id(track_id) {
        return crate::uncensor::set_local_track_disliked(track_id, disliked);
    }
    let path = if disliked {
        format!("users/{uid}/dislikes/tracks/add?track-id={track_id}")
    } else {
        format!("users/{uid}/dislikes/tracks/{track_id}/remove")
    };
    let v = post(&path, "application/x-www-form-urlencoded", String::new(), token)?;
    if result(&v)["revision"].is_null() {
        return Err("Яндекс не сохранил дизлайк".into());
    }
    Ok(())
}

pub fn disliked_ids(uid: &str, token: &str) -> Result<Vec<String>, String> {
    let v = get(&format!("users/{uid}/dislikes/tracks"), &[], token)?;
    let tracks = result(&v)["library"]["tracks"].as_array().cloned().unwrap_or_default();
    let yandex_ids: Vec<String> = tracks
        .iter()
        .filter_map(|t| match &t["id"] {
            Value::String(s) => Some(s.clone()),
            Value::Number(n) => Some(n.to_string()),
            _ => None,
        })
        .collect();
    Ok(merge_prefix_ids(crate::uncensor::local_disliked_tracks(), yandex_ids))
}

const TUNE_AVATAR_PNG: &[u8] = include_bytes!("../assets/tune.png");
const SYNC_COALESCE_DELAY: Duration = Duration::from_millis(200);

#[derive(Default)]
struct PushQueue {
    running: bool,
    pending: Option<(String, String)>,
}

static SYNC_SESSION: LazyLock<Mutex<Option<(String, String)>>> = LazyLock::new(Mutex::default);
static PUSH_QUEUE: LazyLock<Mutex<PushQueue>> = LazyLock::new(Mutex::default);
static SYNC_IO_LOCK: LazyLock<Mutex<()>> = LazyLock::new(Mutex::default);
static LAST_SYNC_PULL_SECS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn epoch_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

pub fn set_sync_session(uid: &str, token: &str) {
    if !uid.is_empty() && !token.is_empty() {
        *SYNC_SESSION.lock().unwrap() = Some((uid.to_string(), token.to_string()));
    }
}

pub fn clear_sync_session() {
    *SYNC_SESSION.lock().unwrap() = None;
    PUSH_QUEUE.lock().unwrap().pending = None;
}

fn is_sync_playlist_json(v: &Value) -> bool {
    let title = v["title"].as_str().unwrap_or("");
    let desc = v["description"].as_str().unwrap_or("");
    crate::uncensor::is_sync_playlist(title, desc)
}

fn has_custom_playlist_cover(v: &Value) -> bool {
    v["cover"]["custom"].as_bool() == Some(true)
        || (v["cover"]["type"].as_str() == Some("pic")
            && v["cover"]["uri"].as_str().is_some_and(|s| !s.is_empty()))
}

fn extract_sync_shards(v: &Value) -> Vec<crate::uncensor::SyncShardInfo> {
    v["result"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|p| is_sync_playlist_json(p))
        .filter_map(|p| {
            Some(crate::uncensor::SyncShardInfo {
                kind: id_text(&p["kind"])?,
                title: p["title"].as_str().unwrap_or("").to_string(),
                description: p["description"].as_str().unwrap_or("").to_string(),
                has_custom_cover: has_custom_playlist_cover(p),
            })
        })
        .collect()
}

fn upload_sync_cover(uid: &str, kind: &str, token: &str) {
    if let Err(png_err) = upload_cover(uid, kind, TUNE_AVATAR_PNG.to_vec(), "image/png", token) {
        let jpeg_res = image::load_from_memory(TUNE_AVATAR_PNG)
            .map_err(|e| e.to_string())
            .and_then(|img| {
                let rgb = img.to_rgb8();
                let mut out = Vec::new();
                image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 92)
                    .encode_image(&rgb)
                    .map_err(|e| e.to_string())?;
                Ok(out)
            })
            .and_then(|bytes| upload_cover(uid, kind, bytes, "image/jpeg", token));
        if let Err(jpeg_err) = jpeg_res {
            log(&format!("Tune Sync обложка {kind}: png: {png_err}; jpeg: {jpeg_err}"));
        }
    }
}

fn sync_push_once(uid: &str, token: &str) -> Result<(), String> {
    let _guard = SYNC_IO_LOCK.lock().unwrap();
    let v = get_fresh(&format!("users/{uid}/playlists/list"), &[], token)?;
    let shards = extract_sync_shards(&v);
    let Some(plan) = crate::uncensor::build_sync_push_plan(uid, &shards) else {
        return Ok(());
    };

    for kind in plan.delete_kinds {
        if let Err(e) = post(
            &format!("users/{uid}/playlists/{kind}/delete"),
            "application/x-www-form-urlencoded",
            String::new(),
            token,
        ) {
            log(&format!("Tune Sync удаление лишнего плейлиста {kind}: {e}"));
        }
    }

    for target in plan.targets {
        match target.existing_kind {
            Some(kind) => {
                if target.existing_title.as_deref() != Some(target.title.as_str()) {
                    rename_playlist(uid, &kind, &target.title, token)?;
                }
                if target.existing_description.as_deref() != Some(target.description.as_str()) {
                    set_description(uid, &kind, &target.description, token)?;
                }
                if target.needs_cover {
                    upload_sync_cover(uid, &kind, token);
                }
            }
            None => {
                let created = create_playlist(uid, &target.title, token)?;
                upload_sync_cover(uid, &created.kind, token);
                set_description(uid, &created.kind, &target.description, token)?;
            }
        }
    }
    forget_cache();
    Ok(())
}

pub fn schedule_sync_push() {
    let Some((uid, token)) = SYNC_SESSION.lock().unwrap().clone() else {
        return;
    };
    let mut queue = PUSH_QUEUE.lock().unwrap();
    queue.pending = Some((uid, token));
    if queue.running {
        return;
    }
    queue.running = true;
    drop(queue);

    std::thread::spawn(|| {
        loop {
            std::thread::sleep(SYNC_COALESCE_DELAY);
            let next = {
                let mut queue = PUSH_QUEUE.lock().unwrap();
                match queue.pending.take() {
                    Some(req) => req,
                    None => {
                        queue.running = false;
                        break;
                    }
                }
            };
            if let Err(e) = sync_push_once(&next.0, &next.1) {
                log(&format!("Tune Sync отправка: {e}"));
            }
        }
    });
}

pub fn sync_pull(uid: &str, token: &str) -> Result<bool, String> {
    set_sync_session(uid, token);
    let _guard = SYNC_IO_LOCK.lock().unwrap();
    let v = get_fresh(&format!("users/{uid}/playlists/list"), &[], token)?;
    LAST_SYNC_PULL_SECS.store(epoch_secs(), std::sync::atomic::Ordering::Relaxed);
    let shards = extract_sync_shards(&v);
    let outcome = crate::uncensor::apply_remote_sync_shards(uid, &shards);
    drop(_guard);
    if outcome.needs_push {
        schedule_sync_push();
    }
    Ok(outcome.active_changed)
}

pub fn sync_pull_if_stale(min_interval_secs: u64) {
    let last = LAST_SYNC_PULL_SECS.load(std::sync::atomic::Ordering::Relaxed);
    if epoch_secs().saturating_sub(last) < min_interval_secs {
        return;
    }
    let Some((uid, token)) = SYNC_SESSION.lock().unwrap().clone() else {
        return;
    };
    let _ = sync_pull(&uid, &token);
}

fn parse_playlist(v: &Value, uid: &str) -> Option<Playlist> {
    let kind = v["kind"].as_u64()?.to_string();
    let cover = v["cover"]["uri"].as_str().or(v["cover"]["itemsUri"][0].as_str()).or(v["ogImage"].as_str());
    Some(Playlist {
        source: Source::Playlist,
        owner: v["owner"]["uid"].as_u64().map_or_else(|| uid.to_string(), |u| u.to_string()),
        kind,
        title: v["title"].as_str()?.to_string(),
        count: v["trackCount"].as_u64().unwrap_or(0),
        cover: cover.filter(|c| !c.is_empty()).map(str::to_string),
    })
}

pub fn playlists(uid: &str, token: &str) -> Result<Vec<Playlist>, String> {
    set_sync_session(uid, token);
    let v = get_fresh(&format!("users/{uid}/playlists/list"), &[], token)?;
    let shards = extract_sync_shards(&v);
    let outcome = crate::uncensor::apply_remote_sync_shards(uid, &shards);
    if outcome.needs_push {
        schedule_sync_push();
    }
    Ok(v["result"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|p| !is_sync_playlist_json(p))
        .filter_map(|p| parse_playlist(p, uid))
        .map(|mut pl| {
            pl.count = pl.count.saturating_add(crate::uncensor::local_playlist_tracks(&pl.owner, &pl.kind).len() as u64);
            pl
        })
        .collect())
}

fn id_text(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn parse_pin(item: &Value) -> Option<Pin> {
    let data = &item["data"];
    let list = |source, title: &str, cover: Option<&str>| Playlist {
        source,
        owner: String::new(),
        kind: id_text(&data["id"]).unwrap_or_default(),
        title: title.to_string(),
        count: 0,
        cover: cover.map(str::to_string),
    };
    match item["type"].as_str()? {
        "playlist_item" => {
            let title = data["title"].as_str()?.to_string();
            let desc = data["description"].as_str().unwrap_or("");
            if crate::uncensor::is_sync_playlist(&title, desc) {
                return None;
            }
            let cover = data["cover"]["uri"].as_str().or(data["cover"]["itemsUri"][0].as_str()).map(str::to_string);
            let owner = id_text(&data["uid"])?;
            let target = Playlist { source: Source::Playlist, owner, kind: id_text(&data["kind"])?, title: title.clone(), count: 0, cover: cover.clone() };
            Some(Pin { target: PinTarget::List(target), title, subtitle: "Плейлист".to_string(), cover, round: false, color: None })
        }
        "wave_item" => {
            let seeds = data["seeds"].as_array()?.iter().filter_map(|s| s.as_str().map(str::to_string)).collect();
            let cover = [&data["backgroundImageUrl"], &data["agent"]["cover"]["uri"]].iter().find_map(|uri| uri.as_str().filter(|uri| !uri.is_empty())).map(str::to_string);
            let title = data["title"].as_str()?.to_string();
            // Подпись говорит, по чему волна: «Моя волна по альбому» и так далее.
            let subtitle = data["header"].as_str().filter(|header| *header != title).unwrap_or("Волна").to_string();
            Some(Pin { target: PinTarget::Wave(seeds), title, subtitle, cover, round: true, color: data["colors"]["average"].as_str().map(str::to_string) })
        }
        "album_item" => {
            let title = data["title"].as_str()?;
            let cover = data["coverUri"].as_str();
            Some(Pin { target: PinTarget::List(list(Source::Album, title, cover)), title: title.to_string(), subtitle: "Альбом".to_string(), cover: cover.map(str::to_string), round: false, color: None })
        }
        "artist_item" => {
            let title = data["name"].as_str()?;
            let cover = data["cover"]["uri"].as_str().or(data["coverUri"].as_str());
            Some(Pin { target: PinTarget::List(list(Source::Artist, title, cover)), title: title.to_string(), subtitle: "Исполнитель".to_string(), cover: cover.map(str::to_string), round: true, color: None })
        }
        _ => None,
    }
}

fn resolve_local_pins() -> Vec<Pin> {
    let mut out = Vec::new();
    for key in crate::uncensor::local_pins() {
        if let Some(id) = key.strip_prefix("album:") {
            if let Some(raw) = crate::uncensor::catalog_album_json(id) {
                let title = raw["title"].as_str().unwrap_or("Альбом").to_string();
                let cover = cover_uri(&raw);
                let list = Playlist { cover: cover.clone(), ..Playlist::album(id, &title) };
                out.push(Pin { target: PinTarget::List(list), title, subtitle: "Альбом".to_string(), cover, round: false, color: None });
            }
        } else if let Some(id) = key.strip_prefix("artist:") {
            if let Some((raw, _, _)) = crate::uncensor::catalog_artist_json(id) {
                let name = raw["name"].as_str().unwrap_or("Исполнитель").to_string();
                let cover = cover_uri(&raw);
                let list = Playlist { cover: cover.clone(), ..Playlist::artist(id, &name) };
                out.push(Pin { target: PinTarget::List(list), title: name, subtitle: "Исполнитель".to_string(), cover, round: true, color: None });
            }
        } else if let Some(kind) = key.strip_prefix(&format!("playlist:{}:", crate::uncensor::CATALOG_OWNER)) {
            if let Some((fields, tracks)) = crate::uncensor::catalog_playlist(kind) {
                let title = fields.get("title").and_then(Value::as_str).unwrap_or("Плейлист").to_string();
                let cover = fields.get("coverUri").and_then(Value::as_str).map(str::to_string);
                let list = Playlist {
                    source: Source::Playlist,
                    owner: crate::uncensor::CATALOG_OWNER.to_string(),
                    kind: kind.to_string(),
                    title: title.clone(),
                    count: tracks.len() as u64,
                    cover: cover.clone(),
                };
                out.push(Pin { target: PinTarget::List(list), title, subtitle: "Плейлист".to_string(), cover, round: false, color: None });
            }
        }
    }
    out
}

/// Закреплённое. Ответ сохраняется: без сети показывается то, что было в прошлый раз.
pub fn pins(token: &str) -> Result<Vec<Pin>, String> {
    let saved = data_dir().join("pins.json");
    let v = match get("pins", &[], token) {
        Ok(v) => {
            let _ = std::fs::create_dir_all(data_dir());
            let _ = std::fs::write(&saved, v.to_string());
            v
        }
        Err(e) if network_error(&e) => std::fs::read(&saved).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).ok_or(e)?,
        Err(e) => return Err(e),
    };
    let mut out = resolve_local_pins();
    let mut seen: HashSet<String> = out.iter().map(Pin::key).collect();
    for pin in result(&v)["pins"].as_array().into_iter().flatten().filter_map(parse_pin) {
        if seen.insert(pin.key()) {
            out.push(pin);
        }
    }
    Ok(out)
}

fn merge_artist_all_tracks(remote: Vec<Track>, extra: Vec<Track>) -> Vec<Track> {
    let mut seen: HashSet<String> = remote.iter().map(|t| t.id.clone()).collect();
    let mut out = remote;
    for track in extra {
        if seen.insert(track.id.clone()) {
            out.push(track);
        }
    }
    out
}

pub fn playlist_tracks(playlist: &Playlist, token: &str) -> Result<Vec<Track>, String> {
    match playlist.source {
        Source::Playlist if playlist.owner == crate::uncensor::CATALOG_OWNER => {
            let (_, ids) = crate::uncensor::catalog_playlist(&playlist.kind)
                .ok_or_else(|| "Плейлист не найден в каталоге Tune".to_string())?;
            return tracks_by_ids(&ids, token);
        }
        Source::Playlist => {}
        Source::Album if crate::uncensor::is_synthetic_album_id(&playlist.kind) => {
            return album(&playlist.kind, token).map(|(_, tracks)| tracks);
        }
        Source::Album => {
            let v = get(&format!("albums/{}/with-tracks", playlist.kind), &[], token)?;
            return Ok(result(&v)["volumes"].as_array().into_iter().flatten().flat_map(|disk| disk.as_array().into_iter().flatten()).filter_map(parse_track).collect());
        }
        Source::Artist if crate::uncensor::is_synthetic_artist_id(&playlist.kind) => {
            return artist(&playlist.kind, token).map(|a| a.popular);
        }
        Source::Artist => {
            let v = get(&format!("artists/{}/tracks", playlist.kind), &[("page-size", "100")], token)?;
            let remote: Vec<Track> = result(&v)["tracks"].as_array().into_iter().flatten().filter_map(parse_track).collect();
            let (ins_tracks, _) = crate::uncensor::artist_inserts(&playlist.kind);
            let extra = if ins_tracks.is_empty() {
                Vec::new()
            } else {
                tracks_by_ids(&ins_tracks, token).unwrap_or_default()
            };
            return Ok(merge_artist_all_tracks(remote, extra));
        }
    }
    let v = get(&format!("users/{}/playlists/{}", playlist.owner, playlist.kind), &[("rich-tracks", "true")], token)?;
    let mut local_timed = if playlist.kind == "3" {
        crate::uncensor::local_liked_tracks_timed()
    } else {
        Vec::new()
    };
    let mut seen_local: HashSet<String> = local_timed.iter().map(|(id, _)| id.clone()).collect();
    for (id, ts) in crate::uncensor::local_playlist_tracks_timed(&playlist.owner, &playlist.kind) {
        if seen_local.insert(id.clone()) {
            local_timed.push((id, ts));
        }
    }
    let local_ids: Vec<String> = local_timed.iter().map(|(id, _)| id.clone()).collect();
    let local_ts: HashMap<String, u64> = local_timed.into_iter().collect();
    let local_items: Vec<(Track, u64)> = if local_ids.is_empty() {
        Vec::new()
    } else {
        tracks_by_ids(&local_ids, token)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|t| local_ts.get(&t.id).map(|ts| (t, *ts)))
            .collect()
    };
    let remote_items: Vec<(Track, Option<u64>)> = result(&v)["tracks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let track = parse_track(&item["track"])?;
            let ts = parse_iso_epoch_sec(&item["timestamp"]).or_else(|| parse_iso_epoch_sec(&item["addedAt"]));
            Some((track, ts))
        })
        .collect();
    Ok(merge_timed_playlist(local_items, remote_items, playlist.kind == "3", |t| &t.id))
}

fn parse_sequence(v: &Value) -> Vec<Track> {
    let batch = v["batchId"].as_str().map(str::to_string);
    v["sequence"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let mut track = parse_track(&item["track"])?;
            track.batch = batch.clone();
            let tp = &item["trackParameters"];
            if let (Some(bpm), Some(energy)) = (tp["bpm"].as_f64(), tp["energy"].as_f64()) {
                if bpm.is_finite() && energy.is_finite() {
                    track.wave_params = Some(WaveTrackParams {
                        bpm: bpm as f32,
                        energy: (energy as f32).clamp(0.0, 1.0),
                        hue: tp["hue"].as_f64().filter(|h| h.is_finite()).map(|h| h as f32),
                    });
                }
            }
            Some(track)
        })
        .collect()
}

/// Шапка альбома.
#[derive(Clone, Debug)]
pub struct Album {
    pub id: String,
    pub title: String,
    /// Код жанра, например `rock`: по нему полка «Новые альбомы в жанре».
    pub genre: Option<String>,
    /// Предупреждения под шапкой, например «Исполнитель признан иноагентом».
    pub disclaimer: Vec<String>,
    /// Окно перед страницей, как в оригинале: «Не буду слушать» или открыть.
    pub modal: Option<Modal>,
    pub year: Option<u64>,
    pub artists: Vec<(String, String)>,
    pub cover: Option<String>,
    /// Сколько треков на каждом диске; у обычного альбома один диск.
    pub volumes: Vec<usize>,
    /// Пометка издания, например «Deluxe Edition».
    pub version: String,
    /// Лейблы: номер страницы лейбла, если Яндекс его дал, и название.
    pub labels: Vec<(Option<String>, String)>,
    /// Дата выхода словами: «1 января 2011».
    pub released: Option<String>,
    /// Другие издания того же альбома.
    pub versions: Vec<Card>,
    pub kind: AlbumKind,
    /// Описание подкаста или книги простым текстом.
    pub description: String,
    /// С ненормативной лексикой: на странице «18+».
    pub explicit: bool,
    /// Подкаст или книга прослушаны целиком.
    pub finished: bool,
    /// Кнопка издателя, например «Читать в Яндекс Книгах»: подпись и адрес.
    pub action: Option<(String, String)>,
}

/// Что за альбом: музыка, подкаст или аудиокнига.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum AlbumKind {
    #[default]
    Music,
    Podcast,
    Audiobook,
}

impl AlbumKind {
    fn parse(v: &Value) -> AlbumKind {
        match v["type"].as_str() {
            Some("podcast") => AlbumKind::Podcast,
            Some("audiobook") => AlbumKind::Audiobook,
            _ if v["metaType"].as_str() == Some("podcast") => AlbumKind::Podcast,
            _ => AlbumKind::Music,
        }
    }
}

/// Описание от Яндекса приходит с разметкой: переносы строк остаются, теги и сущности — нет.
pub fn html_text(html: &str) -> String {
    let html = html.replace("<br/>", "\n").replace("<br />", "\n").replace("<br>", "\n").replace("</p>", "\n");
    let mut plain = String::new();
    let mut inside = false;
    for c in html.chars() {
        match c {
            '<' => inside = true,
            '>' if inside => inside = false,
            _ if !inside => plain.push(c),
            _ => {}
        }
    }
    let mut out = String::new();
    let mut rest = plain.as_str();
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let Some(end) = rest.char_indices().take(10).find(|&(_, c)| c == ';').map(|(at, _)| at) else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let name = &rest[1..end];
        let named = match name {
            "laquo" => Some('«'),
            "raquo" => Some('»'),
            "quot" => Some('"'),
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "nbsp" => Some(' '),
            "mdash" => Some('—'),
            "ndash" => Some('–'),
            "hellip" => Some('…'),
            "apos" => Some('\''),
            _ => name.strip_prefix('#').and_then(|code| code.parse::<u32>().ok()).and_then(char::from_u32),
        };
        match named {
            Some(c) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    // Не больше одной пустой строки подряд.
    let mut text = String::new();
    let mut blank = 0;
    for line in out.lines().map(str::trim) {
        blank = if line.is_empty() { blank + 1 } else { 0 };
        if blank < 2 {
            text.push_str(line);
            text.push('\n');
        }
    }
    text.trim().to_string()
}

/// Альбом или исполнитель в сетке обложек.
#[derive(Clone, Debug)]
pub struct Card {
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub cover: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Artist {
    pub id: String,
    pub name: String,
    pub cover: Option<String>,
    pub listeners: u64,
    pub popular: Vec<Track>,
    pub extra_tracks: Vec<Track>,
    pub albums: Vec<Card>,
    pub also: Vec<Card>,
    pub similar: Vec<Card>,
    /// «Об исполнителе»: текст и официальные страницы.
    pub about: String,
    pub links: Vec<ArtistLink>,
    /// «Знакомо вам»: его треки в коллекции и те, что звучали в Моей волне.
    pub familiar_collection: Vec<Track>,
    pub familiar_wave: Vec<Track>,
    /// «Новый релиз»: последний альбом или сингл.
    pub release: Option<Card>,
    /// Плейлисты исполнителя: «Лучшее», «В стиле».
    pub playlists: Vec<HomeItem>,
    /// Клипы: название, обложка и адрес плеера Яндекса.
    pub videos: Vec<Video>,
    /// Клипы из блока исполнителя (`artist-clips`), как у оригинала: с номерами для лайка.
    pub clips: Vec<Clip>,
    /// Фотографии исполнителя.
    pub photos: Vec<String>,
    /// BandLink: «Плейлисты, где встречается» на других площадках.
    pub bandlink: Option<ArtistLink>,
    /// Предупреждения под шапкой, например «Исполнитель признан иноагентом».
    pub disclaimer: Vec<String>,
    /// Окно перед страницей, как в оригинале: «Не буду слушать» или открыть.
    pub modal: Option<Modal>,
    /// Альбом, который скоро выйдет: подпись карточки — дата выхода.
    pub upcoming: Option<Card>,
    /// Ближайшие концерты исполнителя.
    pub concerts: Vec<Concert>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Video {
    pub id: String,
    pub title: String,
    pub cover: Option<String>,
    pub url: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ArtistLink {
    pub title: String,
    pub subtitle: String,
    pub url: String,
}

/// Страница релизов исполнителя: свои или сборники, где он есть.
#[derive(Clone, Debug)]
pub struct Releases {
    pub albums: Vec<Card>,
    pub total: u64,
}

pub const RELEASES_PAGE: u64 = 100;

fn cover_uri(v: &Value) -> Option<String> {
    v["coverUri"].as_str().or(v["cover"]["uri"].as_str()).filter(|u| !u.is_empty()).map(str::to_string)
}

fn parse_album(v: &Value) -> Option<Album> {
    let patched = crate::uncensor::patch_album(v);
    let v = patched.as_ref().unwrap_or(v);
    Some(Album {
        id: id_text(&v["id"])?,
        title: v["title"].as_str().unwrap_or_default().to_string(),
        year: v["year"].as_u64(),
        artists: parse_artist_list(&v["artists"]),
        cover: cover_uri(v),
        volumes: Vec::new(),
        version: v["version"].as_str().unwrap_or_default().trim().to_string(),
        genre: v["genre"].as_str().filter(|genre| !genre.is_empty()).map(str::to_string),
        disclaimer: Vec::new(),
        modal: None,
        labels: v["labels"].as_array().into_iter().flatten().filter_map(|label| Some((id_text(&label["id"]), label["name"].as_str().or(label.as_str())?.to_string()))).collect(),
        released: v["releaseDate"].as_str().and_then(release_date),
        versions: parse_cards(&v["duplicates"], version_card),
        kind: AlbumKind::parse(v),
        description: html_text(v["description"].as_str().unwrap_or_default()),
        explicit: v["contentWarning"].as_str() == Some("explicit"),
        finished: v["listeningFinished"].as_bool() == Some(true),
        action: v["actionButton"]["text"].as_str().zip(v["actionButton"]["url"].as_str()).filter(|(_, url)| url.starts_with("https://")).map(|(label, url)| (label.to_string(), url.to_string())),
    })
}

/// «2011-01-01T00:00:00+03:00» → «1 января 2011».
fn release_date(iso: &str) -> Option<String> {
    const MONTHS: [&str; 12] = ["января", "февраля", "марта", "апреля", "мая", "июня", "июля", "августа", "сентября", "октября", "ноября", "декабря"];
    let mut parts = iso.get(..10)?.split('-');
    let (year, month, day) = (parts.next()?, parts.next()?.parse::<usize>().ok()?, parts.next()?.parse::<u32>().ok()?);
    Some(format!("{day} {} {year}", MONTHS.get(month.checked_sub(1)?)?))
}

/// Издание альбома: подпись — его пометка, а если её нет, то год.
fn version_card(v: &Value) -> Option<Card> {
    let mut card = album_card(v)?;
    if let Some(version) = v["version"].as_str().map(str::trim).filter(|version| !version.is_empty()) {
        card.subtitle = version.to_string();
    }
    Some(card)
}

fn parse_cards(v: &Value, card: impl Fn(&Value) -> Option<Card>) -> Vec<Card> {
    v.as_array().into_iter().flatten().filter_map(card).collect()
}

fn album_card(v: &Value) -> Option<Card> {
    Some(Card {
        id: id_text(&v["id"])?,
        title: v["title"].as_str()?.to_string(),
        subtitle: album_subtitle(v),
        cover: cover_uri(v),
    })
}

/// Год и вид релиза, как на карточках официального клиента: «2020 · Сингл».
fn album_subtitle(v: &Value) -> String {
    // На лендинге книг и подкастов вид альбома лежит в albumType.
    let kind = match v["type"].as_str().or(v["albumType"].as_str()) {
        Some("single") => Some("Сингл"),
        Some("compilation") => Some("Сборник"),
        Some("podcast") => Some("Подкаст"),
        Some("audiobook") => Some("Аудиокнига"),
        _ => None,
    };
    match (v["year"].as_u64(), kind) {
        (Some(year), Some(kind)) => format!("{year} · {kind}"),
        (Some(year), None) => year.to_string(),
        (None, Some(kind)) => kind.to_string(),
        (None, None) => "Альбом".to_string(),
    }
}

fn artist_card(v: &Value) -> Option<Card> {
    let patched = crate::uncensor::patch_artist(v);
    let v = patched.as_ref().unwrap_or(v);
    Some(Card { id: id_text(&v["id"])?, title: v["name"].as_str()?.to_string(), subtitle: "Исполнитель".to_string(), cover: cover_uri(v) })
}

fn parse_artist(v: &Value) -> Option<Artist> {
    let patched = crate::uncensor::patch_artist(&v["artist"]);
    let artist = patched.as_ref().unwrap_or(&v["artist"]);
    Some(Artist {
        id: id_text(&artist["id"])?,
        name: artist["name"].as_str().unwrap_or_default().to_string(),
        cover: cover_uri(artist),
        listeners: v["stats"]["lastMonthListeners"].as_u64().unwrap_or(0),
        popular: v["popularTracks"].as_array().into_iter().flatten().filter_map(parse_track).collect(),
        extra_tracks: Vec::new(),
        albums: parse_cards(&v["albums"], album_card),
        also: parse_cards(&v["alsoAlbums"], album_card),
        similar: parse_cards(&v["similarArtists"], artist_card),
        about: String::new(),
        links: Vec::new(),
        familiar_collection: Vec::new(),
        familiar_wave: Vec::new(),
        disclaimer: Vec::new(),
        modal: None,
        upcoming: None,
        concerts: Vec::new(),
        release: v["lastReleases"].as_array().and_then(|list| list.first()).and_then(album_card),
        playlists: v["playlists"].as_array().into_iter().flatten().filter_map(parse_home_playlist).collect(),
        clips: Vec::new(),
        videos: v["videos"].as_array().into_iter().flatten().filter_map(|video| {
            let url = video["embedUrl"].as_str().filter(|url| url.starts_with("https://"))?;
            Some(Video {
                id: video["providerVideoId"].as_str().unwrap_or(url).to_string(),
                title: video["title"].as_str()?.to_string(),
                cover: video["cover"].as_str().map(|uri| uri.trim_start_matches("https://").to_string()),
                url: url.to_string(),
            })
        }).collect(),
        photos: v["allCovers"].as_array().into_iter().flatten().filter_map(|cover| cover["uri"].as_str().map(str::to_string)).collect(),
        bandlink: Some(&v["bandlinkScannerLink"]).filter(|link| link.is_object()).and_then(|link| {
            let url = link["url"].as_str().filter(|url| url.starts_with("https://"))?;
            Some(ArtistLink { title: link["title"].as_str()?.to_string(), subtitle: "BandLink".to_string(), url: url.to_string() })
        }),
    })
}

fn parse_about(v: &Value) -> (String, Vec<ArtistLink>) {
    let links = v["links"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|link| {
            let url = link["url"].as_str().filter(|url| url.starts_with("https://") || url.starts_with("http://"))?;
            Some(ArtistLink { title: link["title"].as_str()?.to_string(), subtitle: link["subtitle"].as_str().unwrap_or_default().to_string(), url: url.to_string() })
        })
        .collect();
    (v["description"].as_str().unwrap_or_default().trim().to_string(), links)
}

/// Свои релизы (`direct-albums`) или сборники с исполнителем (`also-albums`).
pub fn releases(id: &str, also: bool, by_year: bool, page: u64, token: &str) -> Result<Releases, String> {
    if crate::uncensor::is_synthetic_artist_id(id) {
        if also || page > 0 {
            return Ok(Releases { albums: Vec::new(), total: 0 });
        }
        let (_, _, album_ids) = crate::uncensor::catalog_artist_json(id).ok_or_else(|| NOT_FOUND.to_string())?;
        let albums: Vec<Card> = albums_by_ids(&album_ids, token).unwrap_or_default().into_iter().map(|(card, _)| card).collect();
        let total = albums.len() as u64;
        return Ok(Releases { albums, total });
    }
    let path = format!("artists/{id}/{}", if also { "also-albums" } else { "direct-albums" });
    let (page_str, size) = (page.to_string(), RELEASES_PAGE.to_string());
    let v = get(&path, &[("page", &page_str), ("pageSize", &size), ("sort-by", if by_year { "year" } else { "rating" }), ("sort-order", "desc")], token)?;
    let v = result(&v);
    let mut albums = parse_cards(&v["albums"], album_card);
    let mut total = v["pager"]["total"].as_u64().unwrap_or(0);
    if !also && page == 0 {
        let (_, ins_albums) = crate::uncensor::artist_inserts(id);
        if !ins_albums.is_empty() {
            let extra: Vec<Card> = albums_by_ids(&ins_albums, token)
                .unwrap_or_default()
                .into_iter()
                .map(|(card, _)| card)
                .filter(|card| !albums.iter().any(|known| known.id == card.id))
                .collect();
            let extra_len = extra.len() as u64;
            if extra_len > 0 {
                albums.splice(0..0, extra);
                total = total.max(albums.len() as u64).saturating_add(extra_len);
            }
        }
    }
    Ok(Releases { albums, total })
}

/// Так же, как настоящий 404: страницы нет, показываем «Ничего не нашлось».
const NOT_FOUND: &str = "Яндекс ответил 404: not-found";

fn catalog_album(id: &str, token: &str) -> Option<(Album, Vec<Track>)> {
    let raw = crate::uncensor::catalog_album_json(id)?;
    let mut alb = parse_album(&raw)?;
    let volumes = crate::uncensor::album_volumes(id).unwrap_or_default();
    let flat: Vec<String> = volumes.iter().flatten().cloned().collect();
    let tracks = tracks_by_ids(&flat, token).unwrap_or_default();
    let by_id: HashMap<String, Track> = tracks.into_iter().map(|t| (t.id.clone(), t)).collect();
    let mut ordered = Vec::new();
    let mut sizes = Vec::new();
    for disk in &volumes {
        let mut count = 0;
        for tid in disk {
            if let Some(t) = by_id.get(tid) {
                ordered.push(t.clone());
                count += 1;
            }
        }
        if count > 0 {
            sizes.push(count);
        }
    }
    alb.volumes = sizes;
    Some((alb, ordered))
}

pub fn album(id: &str, token: &str) -> Result<(Album, Vec<Track>), String> {
    if crate::uncensor::is_synthetic_album_id(id) {
        return catalog_album(id, token).ok_or_else(|| NOT_FOUND.to_string());
    }
    // Как в официальном клиенте: у выпусков и глав приходят место, где остановились, и дата выхода.
    let v = match get(&format!("albums/{id}/with-tracks"), &[("resumeStream", "true"), ("richTracks", "true"), ("withListeningFinished", "true")], token) {
        Ok(v) => v,
        Err(err) => return catalog_album(id, token).ok_or(err),
    };
    let v = result(&v);
    if v["error"].as_str() == Some("not-found") {
        return catalog_album(id, token).ok_or_else(|| NOT_FOUND.to_string());
    }
    let mut disks: Vec<Vec<Track>> = v["volumes"].as_array().into_iter().flatten().map(|disk| disk.as_array().into_iter().flatten().filter_map(parse_track).collect()).collect();
    // Подкасты приходят от новых выпусков к старым: здесь всегда от первого сезона к последнему.
    if v["sortOrder"].as_str() == Some("desc") {
        disks.reverse();
        disks.iter_mut().for_each(|disk| disk.reverse());
    }
    // Без цензуры: треки по дискам, как в списке FckCensor, с удалёнными Яндексом.
    if let Some(want) = crate::uncensor::album_volumes(id) {
        let mut have: HashMap<String, Track> = disks.drain(..).flatten().map(|track| (track.id.clone(), track)).collect();
        let missing: Vec<String> = want.iter().flatten().filter(|id| !have.contains_key(*id)).cloned().collect();
        if !missing.is_empty() {
            have.extend(tracks_by_ids(&missing, token).unwrap_or_default().into_iter().map(|track| (track.id.clone(), track)));
        }
        disks = want.iter().map(|disk| disk.iter().filter_map(|id| have.remove(id)).collect()).collect();
        // Треки, которых нет в списке, остаются в конце.
        if let Some(last) = disks.last_mut() {
            last.extend(have.into_values());
        }
    }
    let mut album = parse_album(v).ok_or("Яндекс не прислал альбом")?;
    album.disclaimer = disclaimer("albums", id, &v["disclaimers"], token);
    album.modal = modal(&v["disclaimers"], token);
    album.volumes = disks.iter().map(Vec::len).filter(|&size| size > 0).collect();
    Ok((album, disks.into_iter().flatten().collect()))
}

/// Треки альбома у Яндекса по дискам, как есть: для «Как в Яндексе» в «Подменить…».
pub fn album_track_ids(id: &str, token: &str) -> Result<Vec<Vec<String>>, String> {
    let v = get(&format!("albums/{id}/with-tracks"), &[], token)?;
    let v = result(&v);
    let mut disks: Vec<Vec<String>> = v["volumes"].as_array().into_iter().flatten().map(|disk| disk.as_array().into_iter().flatten().filter_map(|track| id_text(&track["id"])).collect()).collect();
    if v["sortOrder"].as_str() == Some("desc") {
        disks.reverse();
        disks.iter_mut().for_each(|disk| disk.reverse());
    }
    disks.retain(|disk| !disk.is_empty());
    Ok(disks)
}

/// Альбомы по номерам: карточка и исполнители через запятую.
pub fn albums_by_ids(ids: &[String], token: &str) -> Result<Vec<(Card, String)>, String> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let yandex_ids: Vec<&str> = ids
        .iter()
        .map(String::as_str)
        .filter(|id| !crate::uncensor::is_synthetic_album_id(id))
        .collect();
    let mut found: HashMap<String, (Card, String)> = if yandex_ids.is_empty() {
        HashMap::new()
    } else {
        let v = get("albums", &[("album-ids", &yandex_ids.join(","))], token)?;
        result(&v)
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(album_with_artists)
            .map(|pair| (pair.0.id.clone(), pair))
            .collect()
    };
    Ok(ids
        .iter()
        .filter_map(|id| {
            found.remove(id).or_else(|| {
                crate::uncensor::catalog_album_json(id)
                    .as_ref()
                    .and_then(album_with_artists)
            })
        })
        .collect())
}

/// Поиск альбомов для «Подменить…».
pub fn search_albums(text: &str, token: &str) -> Result<Vec<(Card, String)>, String> {
    let v = get("search", &[("text", text), ("type", "album"), ("page", "0")], token)?;
    let mut out: Vec<(Card, String)> = crate::uncensor::search_albums(text)
        .iter()
        .filter_map(album_with_artists)
        .collect();
    let mut seen: std::collections::HashSet<String> = out.iter().map(|(c, _)| c.id.clone()).collect();
    for pair in v["result"]["albums"]["results"].as_array().into_iter().flatten().filter_map(album_with_artists) {
        if seen.insert(pair.0.id.clone()) {
            out.push(pair);
        }
    }
    Ok(out)
}

fn album_with_artists(v: &Value) -> Option<(Card, String)> {
    let patched = crate::uncensor::patch_album(v);
    let v = patched.as_ref().unwrap_or(v);
    let artists = v["artists"].as_array().into_iter().flatten().filter_map(|artist| artist["name"].as_str()).collect::<Vec<_>>().join(", ");
    Some((album_card(v)?, artists))
}

fn catalog_artist(id: &str, token: &str) -> Option<Artist> {
    let (raw, track_ids, album_ids) = crate::uncensor::catalog_artist_json(id)?;
    let popular = tracks_by_ids(&track_ids, token).unwrap_or_default();
    let albums: Vec<Card> = albums_by_ids(&album_ids, token)
        .unwrap_or_default()
        .into_iter()
        .map(|(card, _)| card)
        .collect();
    let release = albums.first().cloned();
    Some(Artist {
        id: id.to_string(),
        name: raw["name"].as_str().unwrap_or("Без имени").to_string(),
        cover: cover_uri(&raw),
        listeners: 0,
        popular,
        extra_tracks: Vec::new(),
        albums,
        also: Vec::new(),
        similar: Vec::new(),
        about: raw["description"].as_str().unwrap_or_default().to_string(),
        links: Vec::new(),
        familiar_collection: Vec::new(),
        familiar_wave: Vec::new(),
        release,
        playlists: Vec::new(),
        videos: Vec::new(),
        clips: Vec::new(),
        photos: Vec::new(),
        bandlink: None,
        disclaimer: Vec::new(),
        modal: None,
        upcoming: None,
        concerts: Vec::new(),
    })
}

pub fn artist(id: &str, token: &str) -> Result<Artist, String> {
    if crate::uncensor::is_synthetic_artist_id(id) {
        return catalog_artist(id, token).ok_or_else(|| NOT_FOUND.to_string());
    }
    let v = match get(&format!("artists/{id}/brief-info"), &[], token) {
        Ok(v) => v,
        Err(err) => return catalog_artist(id, token).ok_or(err),
    };
    // Несуществующего исполнителя Яндекс отдаёт пустым, с пометкой вместо 404.
    if result(&v)["artist"]["error"].as_str() == Some("not-found") {
        return catalog_artist(id, token).ok_or_else(|| NOT_FOUND.to_string());
    }
    let mut artist = parse_artist(result(&v)).ok_or_else(|| "Яндекс не прислал исполнителя".to_string())?;
    artist.disclaimer = disclaimer("artists", id, &result(&v)["artist"]["disclaimers"], token);
    artist.modal = modal(&result(&v)["artist"]["disclaimers"], token);
    // Предстоящего релиза чаще всего нет: тогда Яндекс отвечает 404.
    if let Ok(v) = get(&format!("artists/{id}/blocks/artist-upcoming-release"), &[], token) {
        artist.upcoming = upcoming_card(&result(&v)["release"]);
    }
    // Описание не главное: без него страница всё равно откроется.
    if let Ok(v) = get(&format!("artists/{id}/about-artist"), &[], token) {
        (artist.about, artist.links) = parse_about(result(&v));
    }
    if let Ok(v) = get(&format!("artists/{id}/blocks/artist-clips"), &[("page", "0"), ("pageSize", "50")], token) {
        artist.clips = parse_clips(&result(&v)["items"]);
    }
    artist.concerts = artist_concerts(id, None, token).unwrap_or_default();
    let limit = FAMILIAR_LIMIT.to_string();
    if let Ok(v) = get(&format!("artists/{id}/familiar-you"), &[("waveTracksLimit", &limit), ("collectionTracksLimit", &limit), ("collectionAlbumsLimit", "0")], token) {
        (artist.familiar_collection, artist.familiar_wave) = parse_familiar(result(&v));
    }
    // Не родные треки (из FckCensor и Tune Catalog) не засоряют «Популярные треки»,
    // а идут в отдельный блок «Добавленные треки» и во «Все треки».
    let (tracks, albums) = crate::uncensor::artist_inserts(id);
    if !tracks.is_empty() {
        if let Ok(found) = tracks_by_ids(&tracks, token) {
            artist.extra_tracks = found
                .into_iter()
                .filter(|track| !artist.popular.iter().any(|known| known.id == track.id))
                .collect();
        }
    }
    if let Ok(found) = albums_by_ids(&albums, token).map(|found| found.into_iter().map(|(card, _)| card).filter(|card| !artist.albums.iter().any(|known| known.id == card.id)).collect::<Vec<_>>()) {
        artist.albums.splice(0..0, found);
    }
    Ok(artist)
}

/// Трейлер альбома, исполнителя или плейлиста: название и отрывки. `path` — `albums/1`,
/// `artists/1` или `users/1/playlists/3`. Нет трейлера — `None`.
pub fn trailer(path: &str, token: &str) -> Result<Option<(String, Vec<Track>)>, String> {
    let catalog_prefix = format!("users/{}/", crate::uncensor::CATALOG_OWNER);
    if path.strip_prefix("albums/").is_some_and(crate::uncensor::is_synthetic_album_id)
        || path.strip_prefix("artists/").is_some_and(crate::uncensor::is_synthetic_artist_id)
        || path.starts_with(&catalog_prefix)
    {
        return Ok(None);
    }
    let v = get(&format!("{path}/trailer"), &[], token)?;
    Ok(parse_trailer(&result(&v)["trailer"]))
}

fn parse_trailer(v: &Value) -> Option<(String, Vec<Track>)> {
    let tracks: Vec<Track> = v["tracks"].as_array().into_iter().flatten().filter_map(smart_preview_track).collect();
    if tracks.is_empty() {
        return None;
    }
    Some((v["title"].as_str().unwrap_or("Трейлер").to_string(), tracks))
}

/// Отрывок трейлера: своя длина и свои точки перехода.
fn smart_preview_track(v: &Value) -> Option<Track> {
    let params = &v["smartPreviewParams"];
    let length = params["durationMs"].as_u64().filter(|&ms| ms > 0)?;
    let mut track = parse_track(v)?;
    track.duration = Duration::from_millis(length);
    track.fade = Fade::parse(&params["fade"]);
    track.mix_fade = None;
    track.smart_preview = true;
    Some(track)
}

/// Предстоящий альбом: `{album, artists, releaseDate}`, в подписи — дата выхода.
fn upcoming_card(v: &Value) -> Option<Card> {
    let mut card = album_card(&v["album"]).or_else(|| album_card(v))?;
    if let Some(date) = v["releaseDate"].as_str().or(v["album"]["releaseDate"].as_str()).and_then(release_date) {
        card.subtitle = format!("Выйдет {date}");
    }
    Some(card)
}

/// «Ваш топ месяца»: исполнители, которых слушали дольше всего; в подписи место и время.
pub fn top_artists(token: &str) -> Result<Vec<Card>, String> {
    let v = get("personal/top/artists/month", &[], token)?;
    Ok(parse_top_artists(result(&v)))
}

fn parse_top_artists(v: &Value) -> Vec<Card> {
    v["artists"].as_array().into_iter().flatten().filter_map(|item| {
        let mut card = artist_card(&item["artist"])?;
        let place = item["top"]["position"].as_u64().map(|at| format!("{at} место"));
        let minutes = item["listenTimeSeconds"].as_u64().unwrap_or(0) / 60;
        let time = match minutes {
            0 => None,
            1..60 => Some(format!("{minutes} мин")),
            _ => Some(format!("{} ч", minutes / 60)),
        };
        card.subtitle = place.into_iter().chain(time).collect::<Vec<_>>().join(" · ");
        Some(card)
    }).collect()
}

/// Предсохранённые альбомы, которые ещё не вышли.
pub fn presaves(uid: &str, token: &str) -> Result<Vec<Card>, String> {
    let v = get(&format!("users/{uid}/presaves"), &[("includeReleased", "false"), ("includeUpcoming", "true")], token)?;
    Ok(result(&v)["upcomingAlbums"].as_array().into_iter().flatten().filter_map(upcoming_card).collect())
}

/// Предсохранение: альбом сам попадёт в коллекцию, когда выйдет, как в оригинале.
pub fn set_presaved(uid: &str, id: &str, presaved: bool, token: &str) -> Result<(), String> {
    let path = if presaved { format!("users/{uid}/presaves/add?albumId={id}&likeAfterRelease=true") } else { format!("users/{uid}/presaves/remove?albumId={id}") };
    post(&path, "application/x-www-form-urlencoded", String::new(), token).map(|_| ())
}

/// Тексты предупреждений: просим их, только если пометки есть кроме `explicit`.
/// Ответ — объект вида `{"foreignAgent": {"title": "…"}}`, берём каждый заголовок.
fn disclaimer(kind: &str, id: &str, marks: &Value, token: &str) -> Vec<String> {
    let marked = marks.as_array().into_iter().flatten().any(|mark| mark.as_str().is_some_and(|mark| mark != "explicit"));
    if !marked {
        return Vec::new();
    }
    let Ok(v) = get(&format!("{kind}/{id}/disclaimer"), &[], token) else { return Vec::new() };
    parse_disclaimer(result(&v))
}

/// Предупреждение во весь экран перед страницей: заголовок, текст и ссылка «Подробнее».
#[derive(Clone, Debug, PartialEq)]
pub struct Modal {
    pub title: String,
    pub description: String,
    pub details: Option<(String, String)>,
}

/// Пометка `modal:<номер>` ссылается на словарь предупреждений Яндекса (`disclaimers`).
fn modal(marks: &Value, token: &str) -> Option<Modal> {
    let id = marks.as_array()?.iter().filter_map(Value::as_str).find_map(|mark| mark.strip_prefix("modal:"))?.to_string();
    let v = get("disclaimers", &[], token).ok()?;
    let list = v.as_array().or(result(&v).as_array())?;
    list.iter().find(|item| item["id"].as_str() == Some(id.as_str())).and_then(parse_modal)
}

fn parse_modal(v: &Value) -> Option<Modal> {
    let title = v["title"].as_str()?.trim().to_string();
    let description = v["description"].as_str().unwrap_or_default().replace("\r\n", "\n").trim().to_string();
    let details = v["details"]["url"].as_str().filter(|url| url.starts_with("https://")).map(|url| (v["details"]["text"].as_str().unwrap_or("Подробнее").to_string(), url.to_string()));
    Some(Modal { title, description, details })
}

fn parse_disclaimer(v: &Value) -> Vec<String> {
    v.as_object().into_iter().flatten().filter_map(|(_, notice)| notice["title"].as_str()).map(str::trim).filter(|title| !title.is_empty()).map(str::to_string).collect()
}

/// Сколько знакомых треков просится в каждой части.
const FAMILIAR_LIMIT: usize = 50;

fn parse_familiar(v: &Value) -> (Vec<Track>, Vec<Track>) {
    let tracks = |key: &str| v[key]["tracks"].as_array().into_iter().flatten().filter_map(parse_track).collect();
    (tracks("collection"), tracks("wave"))
}

/// Что нашёл смешанный поиск.
#[derive(Clone, Debug, Default)]
pub struct Found {
    pub tracks: Vec<Track>,
    pub albums: Vec<Card>,
    pub artists: Vec<Card>,
    pub playlists: Vec<Playlist>,
    /// Волны по жанру, настроению или занятию.
    pub waves: Vec<HomeItem>,
    pub clips: Vec<Clip>,
    /// Яндекс исправил опечатку и искал вот это.
    pub corrected: Option<String>,
}

fn parse_found(v: &Value) -> Found {
    let mut found = Found { corrected: v["text"].as_str().filter(|_| v["misspellCorrected"].as_bool() == Some(true)).map(str::to_string), ..Found::default() };
    for item in v["results"].as_array().into_iter().flatten() {
        match item["type"].as_str() {
            Some("track") => found.tracks.extend(parse_track(&item["track"])),
            Some("album") => found.albums.extend(album_card(&item["album"])),
            // Подкаст и книга — тот же альбом, только без исполнителя в подписи.
            Some("podcast") => found.albums.extend(album_card(&item["podcast"]).map(|mut card| {
                if card.subtitle.is_empty() {
                    card.subtitle = if item["podcast"]["type"].as_str() == Some("audiobook") { "Аудиокнига" } else { "Подкаст" }.to_string();
                }
                card
            })),
            Some("podcast_episode") => found.tracks.extend(parse_track(&item["podcast_episode"])),
            Some("wave") => found.waves.extend(parse_home_item(&item["wave"]).filter(|wave| matches!(wave, HomeItem::Wave { .. }))),
            Some("artist") => found.artists.extend(artist_card(&item["artist"])),
            Some("clip") => found.clips.extend(parse_clip(&item["clip"])),
            Some("playlist") => {
                if !is_sync_playlist_json(&item["playlist"]) {
                    let owner = id_text(&item["playlist"]["uid"]).unwrap_or_default();
                    found.playlists.extend(parse_playlist(&item["playlist"], &owner));
                }
            }
            _ => {}
        }
    }
    found
}

/// `types` — что искать через запятую: track, album, artist, playlist, podcast, wave.
/// `filter` — вкладка, как у Яндекса: podcast, book, waves. Без неё ищется по типам.
pub fn search_mixed(text: &str, types: &str, filter: Option<&str>, page_size: u32, token: &str) -> Result<Found, String> {
    let size = page_size.to_string();
    let mut params = vec![("text", text), ("type", types), ("page", "0"), ("pageSize", &size)];
    params.extend(filter.map(|filter| ("filter", filter)));
    let v = get("search/instant/mixed", &params, token)?;
    let mut found = parse_found(result(&v));
    if filter.is_none() {
        let want: std::collections::HashSet<&str> = types.split(',').map(str::trim).collect();
        if want.contains("track") {
            let mut extra: Vec<Track> = crate::uncensor::search_tracks(text).iter().filter_map(parse_track).collect();
            let existing: std::collections::HashSet<String> = extra.iter().map(|t| t.id.clone()).collect();
            extra.extend(found.tracks.into_iter().filter(|t| !existing.contains(&t.id)));
            found.tracks = extra;
        }
        if want.contains("album") {
            let mut extra: Vec<Card> = crate::uncensor::search_albums(text).iter().filter_map(album_card).collect();
            let existing: std::collections::HashSet<String> = extra.iter().map(|c| c.id.clone()).collect();
            extra.extend(found.albums.into_iter().filter(|c| !existing.contains(&c.id)));
            found.albums = extra;
        }
        if want.contains("artist") {
            let mut extra: Vec<Card> = crate::uncensor::search_artists(text).iter().filter_map(artist_card).collect();
            let existing: std::collections::HashSet<String> = extra.iter().map(|c| c.id.clone()).collect();
            extra.extend(found.artists.into_iter().filter(|c| !existing.contains(&c.id)));
            found.artists = extra;
        }
        if want.contains("playlist") {
            let mut extra: Vec<Playlist> = crate::uncensor::search_playlists(text)
                .into_iter()
                .filter_map(|(kind, fields)| {
                    let title = fields.get("title").and_then(Value::as_str)?.to_string();
                    let count = fields.get("tracks").and_then(Value::as_array).map_or(0, Vec::len) as u64;
                    let cover = fields.get("coverUri").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string);
                    Some(Playlist {
                        source: Source::Playlist,
                        owner: crate::uncensor::CATALOG_OWNER.to_string(),
                        kind,
                        title,
                        count,
                        cover,
                    })
                })
                .collect();
            let existing: std::collections::HashSet<String> = extra.iter().map(|p| p.kind.clone()).collect();
            extra.extend(found.playlists.into_iter().filter(|p| p.owner != crate::uncensor::CATALOG_OWNER || !existing.contains(&p.kind)));
            found.playlists = extra;
        }
    }
    Ok(found)
}

/// Альбомы и исполнители, которые нравятся пользователю, и исполнители с дизлайком.
pub fn liked_pages(uid: &str, token: &str) -> Result<(Vec<Card>, Vec<Card>, Vec<Card>), String> {
    let albums = get(&format!("users/{uid}/likes/albums"), &[("rich", "true")], token)?;
    let artists = get(&format!("users/{uid}/likes/artists"), &[("with-timestamps", "false")], token)?;
    let disliked = get(&format!("users/{uid}/dislikes/artists"), &[], token)?;
    // Исполнитель приходит то сам по себе, то внутри artist.
    let artist = |item: &Value| artist_card(item).or_else(|| artist_card(&item["artist"]));

    let local_albums: Vec<Card> = albums_by_ids(&crate::uncensor::local_liked_albums(), token)
        .unwrap_or_default()
        .into_iter()
        .map(|(card, _)| card)
        .collect();
    let local_artists_for = |ids: Vec<String>| -> Vec<Card> {
        ids.into_iter()
            .filter_map(|id| crate::uncensor::catalog_artist_json(&id).and_then(|(raw, _, _)| artist_card(&raw)))
            .collect()
    };

    let merge_cards = |mut first: Vec<Card>, rest: Vec<Card>| -> Vec<Card> {
        let mut seen: HashSet<String> = first.iter().map(|c| c.id.clone()).collect();
        for c in rest {
            if seen.insert(c.id.clone()) {
                first.push(c);
            }
        }
        first
    };

    Ok((
        merge_cards(local_albums, parse_cards(result(&albums), |item| album_card(&item["album"]))),
        merge_cards(local_artists_for(crate::uncensor::local_liked_artists()), parse_cards(result(&artists), artist_card)),
        merge_cards(local_artists_for(crate::uncensor::local_disliked_artists()), parse_cards(result(&disliked), artist)),
    ))
}

/// Дизлайк исполнителя: он больше не появится в рекомендациях. Лайк с него Яндекс снимает сам.
pub fn set_artist_disliked(uid: &str, id: &str, disliked: bool, token: &str) -> Result<(), String> {
    if crate::uncensor::is_synthetic_artist_id(id) {
        return crate::uncensor::set_local_artist_disliked(id, disliked);
    }
    let path = if disliked { format!("users/{uid}/dislikes/artists/add?artist-id={id}") } else { format!("users/{uid}/dislikes/artists/{id}/remove") };
    post(&path, "application/x-www-form-urlencoded", String::new(), token).map(|_| ())
}

/// Клип: в списках приходит то плоским (`clips`, `clips/will/like`), то внутри
/// `{type: clip, data: {clip, artists}}` (блок исполнителя).
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Clip {
    pub id: String,
    pub title: String,
    /// «feat. …», «Closed-Captioned»: пишется рядом с названием.
    pub version: String,
    pub artists: Vec<(String, String)>,
    pub cover: Option<String>,
    /// Номер ролика у видеоплеера Яндекса. В блоке исполнителя его нет — берётся из `clips?clipIds=`.
    pub player: Option<String>,
    pub duration: u32,
    pub explicit: bool,
    /// Треки клипа: по первому видно, что это за песня.
    pub tracks: Vec<String>,
}

impl Clip {
    pub fn artist_names(&self) -> String {
        self.artists.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>().join(", ")
    }

    pub fn full_title(&self) -> String {
        if self.version.is_empty() { self.title.clone() } else { format!("{} ({})", self.title, self.version) }
    }

    pub fn share_link(&self) -> String {
        // Как у оригинала: страница клипов со списком номеров (`/video?ids=…`).
        format!("https://music.yandex.ru/video?ids={}", self.id)
    }
}

fn clip_cover_uri(uri: &str) -> String {
    uri.trim_start_matches("https://").trim_start_matches("//").to_string()
}

fn parse_clip(v: &Value) -> Option<Clip> {
    // Блок исполнителя: клип и исполнители лежат рядом.
    if v["type"].as_str() == Some("clip") || v["data"]["clip"].is_object() {
        let data = &v["data"];
        let mut clip = parse_clip(&data["clip"])?;
        if clip.artists.is_empty() {
            clip.artists = parse_artist_list(&data["artists"]);
        }
        return Some(clip);
    }
    let id = id_text(&v["clipId"]).or_else(|| id_text(&v["id"]))?;
    let title = v["title"].as_str().filter(|t| !t.is_empty())?.to_string();
    let cover = v["thumbnail"].as_str().or(v["cover"]["uri"].as_str()).map(clip_cover_uri);
    let available = v["contentRestrictions"]["available"].as_bool().unwrap_or(true);
    if !available {
        return None;
    }
    Some(Clip {
        id,
        title,
        version: v["version"].as_str().unwrap_or_default().trim().to_string(),
        artists: parse_artist_list(&v["artists"]),
        cover,
        player: v["playerId"].as_str().filter(|p| !p.is_empty()).map(str::to_string),
        duration: v["duration"].as_u64().unwrap_or(0) as u32,
        explicit: v["explicit"].as_bool().unwrap_or(false) || v["disclaimers"].as_array().is_some_and(|list| list.iter().any(|d| d.as_str() == Some("explicit"))),
        tracks: v["trackIds"].as_array().into_iter().flatten().filter_map(id_text).collect(),
    })
}

fn parse_clips(v: &Value) -> Vec<Clip> {
    v.as_array().into_iter().flatten().filter_map(parse_clip).collect()
}

/// «Вам понравится»: клипы по вкусу, как на странице клипов оригинала.
pub fn clips_will_like(token: &str) -> Result<Vec<Clip>, String> {
    let v = get("clips/will/like", &[("page", "0"), ("pageSize", "50")], token)?;
    Ok(parse_clips(&result(&v)["clips"]))
}

/// Клипы в коллекции. Яндекс отдаёт номера, подробности — отдельным запросом.
pub fn liked_clips(uid: &str, token: &str) -> Result<Vec<Clip>, String> {
    let v = get(&format!("users/{uid}/likes/clips"), &[("page", "0"), ("pageSize", "200")], token)?;
    let v = result(&v);
    let list = v["clips"].as_array().or(v["items"].as_array()).cloned().unwrap_or_default();
    let mut found: Vec<Clip> = list.iter().filter_map(parse_clip).collect();
    let ids: Vec<String> = list.iter().filter_map(|item| id_text(&item["clipId"]).or_else(|| id_text(&item["id"])).or_else(|| id_text(item))).collect();
    // Пришли одни номера: подробности одним запросом.
    if found.len() < ids.len() {
        found = clips_by_id(&ids, token)?;
    }
    Ok(found)
}

pub fn clips_by_id(ids: &[String], token: &str) -> Result<Vec<Clip>, String> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let v = get("clips", &[("clipIds", &ids.join(","))], token)?;
    Ok(parse_clips(result(&v)))
}

/// «Время клипов»: лента клипов по вкусу, как новая вкладка волны в оригинале.
#[derive(Clone, Debug, Default)]
pub struct ClipFeed {
    pub title: String,
    pub description: String,
    pub button: String,
    pub clips: Vec<Clip>,
}

const CLIP_FEED_TYPES: &str = r#""supportedTypes":["CLIP","TRACK"],"child":false,"allowExplicit":true"#;

fn feed_clips(v: &Value) -> Vec<Clip> {
    v["list"].as_array().into_iter().flatten().filter(|item| item["type"].as_str().is_some_and(|kind| kind.eq_ignore_ascii_case("clip"))).filter_map(|item| parse_clip(&item["data"])).collect()
}

/// Карточка «Время клипов»: название, описание и первые клипы.
pub fn clip_feed(token: &str) -> Result<ClipFeed, String> {
    let v = post("rotor/combined/session/landing", "application/json", format!("{{{CLIP_FEED_TYPES}}}"), token)?;
    let v = result(&v);
    Ok(ClipFeed {
        title: v["title"].as_str().unwrap_or("Время клипов").to_string(),
        description: v["description"].as_str().unwrap_or_default().to_string(),
        button: v["button"].as_str().unwrap_or("Смотреть").to_string(),
        clips: feed_clips(v),
    })
}

/// Начинает ленту: номер сессии и первые клипы.
pub fn clip_feed_start(token: &str) -> Result<(String, Vec<Clip>), String> {
    let v = post("rotor/combined/session/new", "application/json", format!("{{{CLIP_FEED_TYPES},\"queue\":[]}}"), token)?;
    let v = result(&v);
    let session = v["sessionId"].as_str().ok_or("Яндекс не начал ленту клипов")?.to_string();
    Ok((session, feed_clips(v)))
}

/// Следующие клипы ленты. Показанные уходят в `queue`: без них Яндекс повторяет те же.
pub fn clip_feed_next(session: &str, seen: &[String], token: &str) -> Result<Vec<Clip>, String> {
    let queue: Vec<Value> = seen.iter().map(|id| json!({"type": "CLIP", "id": id.parse::<u64>().map(Value::from).unwrap_or_else(|_| Value::from(id.as_str()))})).collect();
    let v = post(&format!("rotor/combined/session/{session}/next"), "application/json", json!({"queue": queue}).to_string(), token)?;
    Ok(feed_clips(result(&v)))
}

/// «О клипе»: лейбл, режиссёр и прочие авторы.
pub fn clip_credits(id: &str, token: &str) -> Result<Vec<(String, String)>, String> {
    let v = get(&format!("clips/{id}/credits"), &[], token)?;
    Ok(result(&v)["credits"].as_array().into_iter().flatten().filter_map(|c| Some((c["title"].as_str()?.to_string(), c["value"].as_str()?.to_string()))).collect())
}

pub fn set_clip_liked(uid: &str, id: &str, liked: bool, token: &str) -> Result<(), String> {
    set_page_liked(uid, "clips", "clip-id", id, liked, token)
}

/// Качества клипа: высота кадра и адрес потока, от лучшего к худшему. Плееру Яндекса
/// нужен вход: токен Музыки он принимает, если запрос пришёл как из браузера.
pub fn clip_stream(clip: &Clip, token: &str) -> Result<Vec<(u32, String)>, String> {
    let player = match &clip.player {
        Some(player) => player.clone(),
        None => clips_by_id(std::slice::from_ref(&clip.id), token)?.into_iter().find_map(|found| found.player).ok_or("Яндекс не прислал клип")?,
    };
    let url = format!("{VIDEO_PLAYER}/{player}.json");
    let resp = agent()
        .get(&url)
        .query("service", "ya-music")
        .query("from", "ya-music")
        .header("Authorization", &format!("OAuth {token}"))
        .header("User-Agent", BROWSER)
        .header("Referer", "https://music.yandex.ru/")
        .header("Origin", "https://music.yandex.ru")
        .call()
        .map_err(|e| format!("Не удалось связаться с Яндексом: {e}"))?;
    let status = resp.status().as_u16();
    let body = resp.into_body().read_to_string().map_err(|e| e.to_string())?;
    let v: Value = serde_json::from_str(&body).map_err(|_| format!("Видеоплеер Яндекса ответил {status}"))?;
    let master = parse_clip_stream(&v)?;
    // В общем списке каждое качество повторено запасными копиями: плеер открыл бы их все.
    // Берём список сами и отдаём плееру один вариант.
    let resp = agent().get(&master).header("User-Agent", BROWSER).call().map_err(|e| format!("Не удалось связаться с Яндексом: {e}"))?;
    let base = ureq::ResponseExt::get_uri(&resp).to_string();
    let text = resp.into_body().read_to_string().map_err(|e| e.to_string())?;
    let variants = parse_variants(&text, &base);
    if variants.is_empty() {
        return Ok(vec![(0, master)]);
    }
    Ok(variants)
}

/// Варианты из списка HLS: по одному на высоту кадра, с наибольшим битрейтом, без запасных копий.
fn parse_variants(text: &str, base: &str) -> Vec<(u32, String)> {
    let origin = base.find("://").and_then(|at| base[at + 3..].find('/').map(|slash| &base[..at + 3 + slash])).unwrap_or(base);
    let folder = base.split('?').next().unwrap_or(base).rsplit_once('/').map_or(base, |(folder, _)| folder);
    let mut found: Vec<(u32, u64, String)> = Vec::new();
    let mut lines = text.lines().map(str::trim);
    while let Some(line) = lines.next() {
        let Some(info) = line.strip_prefix("#EXT-X-STREAM-INF:") else { continue };
        let Some(uri) = lines.next().filter(|uri| !uri.is_empty() && !uri.starts_with('#')) else { continue };
        if uri.contains("redundant=") {
            continue;
        }
        let field = |name: &str| info.split(',').find_map(|part| part.trim().strip_prefix(name));
        let height = field("RESOLUTION=").and_then(|r| r.split_once('x')).and_then(|(_, h)| h.parse().ok()).unwrap_or(0);
        let bandwidth = field("BANDWIDTH=").and_then(|b| b.parse().ok()).unwrap_or(0);
        let url = if uri.starts_with("http") {
            uri.to_string()
        } else if uri.starts_with('/') {
            format!("{origin}{uri}")
        } else {
            format!("{folder}/{uri}")
        };
        match found.iter_mut().find(|(h, ..)| *h == height) {
            Some(have) if have.1 < bandwidth => *have = (height, bandwidth, url),
            Some(_) => {}
            None => found.push((height, bandwidth, url)),
        }
    }
    found.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)));
    found.into_iter().map(|(height, _, url)| (height, url)).collect()
}

fn parse_clip_stream(v: &Value) -> Result<String, String> {
    let streams = v["content"]["streams"].as_array().cloned().unwrap_or_default();
    let pick = |kind: &str| streams.iter().find(|s| s["stream_type"].as_str() == Some(kind)).and_then(|s| s["url"].as_str()).filter(|url| url.starts_with("https://")).map(str::to_string);
    if let Some(url) = pick("HLS").or_else(|| pick("DASH")) {
        return Ok(url);
    }
    Err(match v["error"].as_str().unwrap_or_default() {
        "no_licenses" => "Клип недоступен: Яндекс не дал на него прав".to_string(),
        "old_browser" => "Видеоплеер Яндекса не принял запрос".to_string(),
        "" => "Яндекс не прислал видео".to_string(),
        other => format!("Клип недоступен: {other}"),
    })
}

#[cfg(test)]
#[test]
fn clip_variants_skip_copies_and_sort() {
    let text = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=394206,CODECS=\"avc1.4D400C,mp4a.40.2\",RESOLUTION=256x144\n/vod/a/index-v1-a4.m3u8?vsid=1\n#EXT-X-STREAM-INF:BANDWIDTH=5085408,RESOLUTION=1920x1080\n/vod/a/index-v7-a4.m3u8?vsid=1\n#EXT-X-STREAM-INF:BANDWIDTH=5085408,RESOLUTION=1920x1080\n/vod/a/index-v7-a4.m3u8?redundant=1&vsid=1\n";
    let found = parse_variants(text, "https://strm.yandex.ru/vod/a/master.m3u8?vsid=1");
    assert_eq!(found, vec![(1080, "https://strm.yandex.ru/vod/a/index-v7-a4.m3u8?vsid=1".to_string()), (144, "https://strm.yandex.ru/vod/a/index-v1-a4.m3u8?vsid=1".to_string())]);
}

/// `kind` — albums или artists, `param` — album-id или artist-id.
fn set_page_liked(uid: &str, kind: &str, param: &str, id: &str, liked: bool, token: &str) -> Result<(), String> {
    let path = if liked { format!("users/{uid}/likes/{kind}/add?{param}={id}") } else { format!("users/{uid}/likes/{kind}/{id}/remove") };
    post(&path, "application/x-www-form-urlencoded", String::new(), token).map(|_| ())
}

pub fn set_album_liked(uid: &str, id: &str, liked: bool, token: &str) -> Result<(), String> {
    if crate::uncensor::is_synthetic_album_id(id) {
        return crate::uncensor::set_local_album_liked(id, liked);
    }
    set_page_liked(uid, "albums", "album-id", id, liked, token)
}

pub fn set_artist_liked(uid: &str, id: &str, liked: bool, token: &str) -> Result<(), String> {
    if crate::uncensor::is_synthetic_artist_id(id) {
        return crate::uncensor::set_local_artist_liked(id, liked);
    }
    set_page_liked(uid, "artists", "artist-id", id, liked, token)
}

/// Элемент блока главной.
#[derive(Clone, Debug)]
pub enum HomeItem {
    Album(Card),
    Artist(Card),
    Playlist(Playlist),
    /// У волны прозрачная картинка: под неё кладётся цвет.
    Wave { title: String, seeds: Vec<String>, cover: Option<String>, color: Option<String> },
    /// Карточки в начале главной: «Мне нравится» со счётчиком и «История» с последними треками.
    Likes { count: u64, cover: Option<String> },
    /// Микс: подборка плейлистов по тегу, например «Осенняя».
    Mix { tag: String, title: String, cover: Option<String> },
    History { subtitle: String, cover: Option<String> },
    /// Другая страница из блоков: «Жанры», жанр, настроение. У пунктов списка жанров обложки нет.
    Landing { page: String, title: String, cover: Option<String> },
    /// Подборка редакции (`/post/<id>`): альбомы, плейлисты и исполнители под одним названием.
    Post { id: String, title: String, cover: Option<String> },
}

#[derive(Clone, Debug, Default)]
pub struct HomeBlock {
    pub title: String,
    pub items: Vec<HomeItem>,
    pub tracks: Vec<Track>,
    /// Вкладки внутри блока («топ», «настроение»…) с их карточками; `items` — выбранная.
    pub tabs: Vec<(String, Vec<HomeItem>)>,
    /// Куда ведёт «Все»: полный список жанра (`/genre/<id>/albums`) или страница из блоков.
    pub more: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Home {
    /// Название страницы у Яндекса: «Жанры», «Русский рок».
    pub title: String,
    pub tabs: Vec<String>,
    pub blocks: Vec<HomeBlock>,
}

fn parse_release(v: &Value) -> Option<HomeItem> {
    let album = &v["album"];
    let names = v["artists"].as_array().into_iter().flatten().filter_map(|a| a["name"].as_str()).collect::<Vec<_>>().join(", ");
    let cover = cover_uri(album).or_else(|| cover_uri(v));
    Some(HomeItem::Album(Card { id: id_text(&album["id"])?, title: album["title"].as_str()?.to_string(), subtitle: names, cover }))
}

fn parse_home_playlist(v: &Value) -> Option<HomeItem> {
    if is_sync_playlist_json(v) {
        return None;
    }
    let owner = id_text(&v["uid"]).or_else(|| id_text(&v["owner"]["uid"]))?;
    let mut list = parse_playlist_loose(v, &owner)?;
    list.owner = owner;
    Some(HomeItem::Playlist(list))
}

/// На главной номер плейлиста приходит и числом, и строкой.
fn parse_playlist_loose(v: &Value, owner: &str) -> Option<Playlist> {
    Some(Playlist {
        source: Source::Playlist,
        owner: owner.to_string(),
        kind: id_text(&v["kind"])?,
        title: v["title"].as_str()?.to_string(),
        count: v["trackCount"].as_u64().unwrap_or(0),
        cover: cover_uri(v).or(v["ogImage"].as_str().filter(|c| !c.is_empty()).map(str::to_string)),
    })
}

fn parse_home_item(v: &Value) -> Option<HomeItem> {
    // В блоках волн и «В стиле» карточка лежит сразу, без обёртки data.
    let data = if v["data"].is_object() { &v["data"] } else { v };
    if data["playlist"].is_object() {
        return parse_home_playlist(&data["playlist"]);
    }
    if data["artist"].is_object() {
        return artist_card(&data["artist"]).map(HomeItem::Artist);
    }
    if data["album"].is_object() {
        return album_card(&data["album"]).map(HomeItem::Album);
    }
    if let Some(tag) = data["action"]["weblink"].as_str().and_then(|link| link.strip_prefix("/tag/")).map(|tag| tag.trim_matches('/')).filter(|tag| !tag.is_empty()) {
        return Some(HomeItem::Mix { tag: tag.to_string(), title: data["title"].as_str()?.to_string(), cover: data["covers"][0]["uri"].as_str().map(str::to_string) });
    }
    // Категория книг и подкастов — своя страница из блоков: «Юмор», «Детективы».
    if let Some(page) = data["action"]["weblink"].as_str().and_then(|link| link.strip_prefix("/landing/")).map(|page| page.trim_matches('/')).filter(|page| page.starts_with("category_")) {
        return Some(HomeItem::Mix { tag: format!("{CATEGORY}{page}"), title: data["title"].as_str()?.to_string(), cover: data["covers"][0]["uri"].as_str().map(str::to_string) });
    }
    // Остальные страницы из блоков: «Жанры», «Настроения» в миксах и пункты списка жанров.
    let link = data["action"]["weblink"].as_str().or(data["viewAllAction"]["weblink"].as_str()).unwrap_or_default();
    let cover = || data["covers"][0]["uri"].as_str().map(str::to_string);
    if let Some(page) = link.strip_prefix("/landing/").map(|page| page.trim_matches('/')).filter(|page| !page.is_empty()) {
        return Some(HomeItem::Landing { page: page.to_string(), title: data["title"].as_str()?.to_string(), cover: cover() });
    }
    if let Some(id) = link.strip_prefix("/post/").map(|id| id.trim_matches('/')).filter(|id| !id.is_empty()) {
        return Some(HomeItem::Post { id: id.to_string(), title: data["title"].as_str()?.to_string(), cover: cover() });
    }
    // В похожем волна лежит глубже: название и зёрна в wave, обложка в agent.
    let wave = &data["wave"];
    let seeds: Vec<String> = data["seeds"].as_array().or(wave["seeds"].as_array())?.iter().filter_map(|x| x.as_str().map(str::to_string)).collect();
    if seeds.is_empty() {
        return None;
    }
    // Фон у волн общий для всех, поэтому сначала своя картинка волны.
    let cover = data["compactImageUrl"].as_str().or(data["agent"]["cover"]["uri"].as_str()).or(data["imageUrl"].as_str()).or(data["backgroundImageUrl"].as_str()).map(str::to_string).or_else(|| cover_uri(data));
    let color = data["colors"]["average"].as_str().or(data["agent"]["cover"]["color"].as_str()).map(str::to_string);
    Some(HomeItem::Wave { title: data["title"].as_str().or(wave["name"].as_str())?.to_string(), seeds, cover, color })
}

impl HomeItem {
    /// Карточка ведёт в раздел приложения, а не на страницу каталога.
    pub fn is_shortcut(&self) -> bool {
        matches!(self, HomeItem::Likes { .. } | HomeItem::History { .. })
    }
}

/// Так помечен микс, который на самом деле категория книг и подкастов.
pub const CATEGORY: &str = "category:";
/// В категории бывает больше тысячи книг: страница показывает самые первые.
const CATEGORY_LIMIT: usize = 100;

/// Карточки категории книг и подкастов: все её блоки подряд, без повторов.
pub fn category(page: &str, token: &str) -> Result<Vec<HomeItem>, String> {
    let landing = landing(page, 0, token)?;
    let mut seen = std::collections::HashSet::new();
    Ok(landing.blocks.into_iter().flat_map(|block| block.items).filter(|item| seen.insert(item_key(item))).take(CATEGORY_LIMIT).collect())
}

/// Чем карточка отличается от других: вид и номер.
fn item_key(item: &HomeItem) -> String {
    match item {
        HomeItem::Album(card) => format!("album:{}", card.id),
        HomeItem::Artist(card) => format!("artist:{}", card.id),
        HomeItem::Playlist(list) => format!("playlist:{}:{}", list.owner, list.kind),
        HomeItem::Wave { seeds, .. } => format!("wave:{}", seeds.join(",")),
        HomeItem::Mix { tag, .. } => format!("mix:{tag}"),
        HomeItem::Likes { .. } => "likes".to_string(),
        HomeItem::History { .. } => "history".to_string(),
        HomeItem::Landing { page, .. } => format!("landing:{page}"),
        HomeItem::Post { id, .. } => format!("post:{id}"),
    }
}

fn promo_item(promo: &Value) -> Option<HomeItem> {
    let link = promo["action"]["weblink"].as_str().filter(|link| link.starts_with('/'))?;
    let title = promo["title"].as_str().map(str::trim).filter(|t| !t.is_empty())?.to_string();
    let subtitle = promo["subtitle"].as_str().unwrap_or_default().trim().to_string();
    let cover = promo["imageUrl"].as_str().map(str::to_string);
    Some(match parse_link(&format!("https://music.yandex.ru{link}"))? {
        Link::Album(id) => HomeItem::Album(Card { id, title, subtitle, cover }),
        Link::Playlist(owner, kind) => HomeItem::Playlist(Playlist { source: Source::Playlist, owner, kind, title, count: 0, cover }),
        Link::Landing(page) => HomeItem::Landing { page, title, cover },
        Link::Tag(tag) => HomeItem::Mix { tag, title, cover },
        Link::Post(id) => HomeItem::Post { id, title, cover },
        Link::Block(path) => HomeItem::Post { id: format!("{BLOCK}{path}"), title, cover },
        _ => return None,
    })
}

/// Подборка из блока (`/entities/…`) или редакции раздела (`/kids/editorial/album/…`):
/// блок приходит карточками, редакция — номерами альбомов или плейлистов.
fn block_page(path: &str, token: &str) -> Result<HomeBlock, String> {
    let v = get(path, &[("page", "0"), ("pageSize", "100")], token)?;
    let v = result(&v);
    let title = v["title"].as_str().unwrap_or_default().to_string();
    let ids: Vec<String> = v["entities"].as_array().into_iter().flatten().filter_map(id_text).collect();
    if ids.is_empty() {
        return Ok(parse_home_block(&title, v));
    }
    let items = if path.contains("/playlist/") {
        let found = get("playlists/list", &[("playlist-ids", &ids.join(","))], token)?;
        parse_tag_playlists(result(&found)).into_iter().map(HomeItem::Playlist).collect()
    } else {
        let found = get("albums", &[("album-ids", &ids.join(","))], token)?;
        result(&found).as_array().into_iter().flatten().filter_map(album_card).map(HomeItem::Album).collect()
    };
    Ok(HomeBlock { title, items, ..HomeBlock::default() })
}

/// Детская коллекция, как в оригинале: любимые песенки и выпуски, альбомы со сказками, плейлисты.
fn kids_favourite(token: &str) -> Vec<HomeBlock> {
    let page = [("page", "0"), ("pageSize", "20")];
    let load = |kind: &str| get(&format!("landing-blocks/collection/kids/{kind}"), &page, token).ok().map(|v| result(&v)["items"].as_array().cloned().unwrap_or_default()).unwrap_or_default();
    let tracks = load("tracks-liked").iter().filter_map(|item| parse_track(&item["data"]["track"])).collect();
    let pick = |entry: &Value, key: &str| if entry[key].is_object() { entry[key].clone() } else { entry.clone() };
    let albums = load("albums-liked").iter().filter_map(|item| album_card(&pick(&item["data"], "album"))).map(HomeItem::Album).collect();
    let lists = load("playlists-liked").iter().filter_map(|item| parse_home_playlist(&pick(&item["data"], "playlist"))).collect();
    [
        HomeBlock { title: "Любимые песенки и выпуски".to_string(), tracks, ..HomeBlock::default() },
        HomeBlock { title: "Альбомы, подкасты и сказки".to_string(), items: albums, ..HomeBlock::default() },
        HomeBlock { title: "Плейлисты".to_string(), items: lists, ..HomeBlock::default() },
    ]
    .into_iter()
    .filter(|block| !block.items.is_empty() || !block.tracks.is_empty())
    .collect()
}

/// Альбомы из ответов полки и новых выпусков: они лежат то списком, то внутри блоков.
fn shelf_albums(v: &Value) -> Vec<HomeItem> {
    let mut found = Vec::new();
    let mut take = |entry: &Value| {
        let album = if entry["album"].is_object() { &entry["album"] } else if entry["data"]["album"].is_object() { &entry["data"]["album"] } else { entry };
        if let Some(card) = album_card(album) {
            found.push(HomeItem::Album(card));
        }
    };
    for key in ["albums", "items", "entities"] {
        v[key].as_array().into_iter().flatten().for_each(&mut take);
    }
    for block in v["blocks"].as_array().into_iter().flatten() {
        block["entities"].as_array().into_iter().flatten().for_each(&mut take);
    }
    let mut seen = std::collections::HashSet::new();
    found.retain(|item| seen.insert(item_key(item)));
    found
}

/// Полка книг и подкастов и новые выпуски: первыми на странице раздела. Пустые не показываются.
fn shelf_blocks(podcasts: bool, token: &str) -> Vec<HomeBlock> {
    let handles: Vec<_> = [("non-music/bookshelf/recently-played", "Продолжить слушать"), ("new-episodes", "Новые выпуски"), ("non-music/bookshelf/liked", "Вы отложили")]
        .into_iter()
        // Новые выпуски бывают только у подкастов.
        .filter(|(path, _)| podcasts || *path != "new-episodes")
        .map(|(path, title)| {
            let token = token.to_string();
            let path = if path == "new-episodes" { "non-music/new-episodes" } else { path };
            std::thread::spawn(move || get(path, &[], &token).ok().map(|v| HomeBlock { title: title.to_string(), items: shelf_albums(result(&v)), ..HomeBlock::default() }))
        })
        .collect();
    handles.into_iter().filter_map(|h| h.join().ok().flatten()).filter(|block| !block.items.is_empty()).collect()
}

/// Название тега и его плейлисты: сначала номера, потом сами плейлисты одним запросом.
pub fn tag_playlists(tag: &str, token: &str) -> Result<(Option<String>, Vec<Playlist>), String> {
    let v = get(&format!("tags/{tag}/playlist-ids"), &[], token)?;
    let name = result(&v)["tag"]["name"].as_str().map(str::to_string);
    let ids: Vec<String> = result(&v)["ids"].as_array().into_iter().flatten().filter_map(|id| Some(format!("{}:{}", id_text(&id["uid"])?, id_text(&id["kind"])?))).collect();
    if ids.is_empty() {
        return Ok((name, Vec::new()));
    }
    let v = get("playlists/list", &[("playlist-ids", &ids.join(","))], token)?;
    Ok((name, parse_tag_playlists(result(&v))))
}

fn parse_tag_playlists(v: &Value) -> Vec<Playlist> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter(|list| !is_sync_playlist_json(list))
        .filter_map(|list| parse_playlist_loose(list, &id_text(&list["uid"]).or_else(|| id_text(&list["owner"]["uid"]))?))
        .collect()
}

/// Куда ведёт ссылка на Яндекс Музыку.
#[derive(Clone, Debug, PartialEq)]
pub enum Link {
    Album(String),
    Track(String),
    Artist(String),
    Playlist(String, String),
    PlaylistUuid(String),
    /// Страница приложения: путь из адреса оригинала, например `collection/albums`.
    Page(String),
    Search(String),
    /// Микс по тегу или категория книг и подкастов.
    Tag(String),
    /// Страница из блоков: «Жанры», жанр (`/genre/rock` — это `tag_rock`).
    Landing(String),
    /// Подборка редакции.
    Post(String),
    /// Приглашение в Мою волну на двоих.
    VibeRoom(String),
    /// Подборка из блока страницы или редакции раздела: путь запроса к Яндексу.
    Block(String),
    /// Клипы по номерам и какой из них открыть (`/video?ids=…&activeIndex=…`).
    Clips(Vec<String>, usize),
}

/// Так помечена подборка из блока среди подборок редакции: в `id` лежит путь запроса.
pub const BLOCK: &str = "block:";
/// Блок «Детям» с детской коллекцией: у него нет адреса, он собирается из трёх запросов.
const KIDS_FAVOURITE: &str = "kids-favourite";

/// Так помечена страница лейбла среди страниц из блоков: у Яндекса это не скелет, а свои запросы.
pub const LABEL: &str = "label:";

/// Разбирает ссылку на music.yandex.*, ссылку протокола `yandexmusic://` и внутреннюю ссылку
/// оригинала `music-application://desktop/…`. Всё остальное не ссылка, а обычный поиск.
pub fn parse_link(text: &str) -> Option<Link> {
    let text = text.trim();
    let address = match text.strip_prefix("yandexmusic://").or_else(|| text.strip_prefix("music-application://desktop")) {
        Some(path) => path,
        None => {
            let rest = text.strip_prefix("https://").or_else(|| text.strip_prefix("http://")).unwrap_or(text);
            let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
            if !host.starts_with("music.yandex.") {
                return None;
            }
            path
        }
    };
    let (path, query) = address.split_once('?').unwrap_or((address, ""));
    let path = path.split('#').next()?;
    let parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
    let number = |id: &str| (!id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())).then(|| id.to_string());
    let page = |parts: &[&str]| Some(Link::Page(parts.join("/")));
    match parts.as_slice() {
        [] | ["home"] => page(&["home"]),
        ["search", ..] => Some(query_text(query).filter(|q| !q.is_empty()).map_or(Link::Page("search".to_string()), Link::Search)),
        ["tag", tag, ..] => Some(Link::Tag(tag.to_string())),
        ["landing", landing, ..] => Some(Link::Landing(landing.to_string())),
        ["genre", genre, ..] => Some(Link::Landing(format!("tag_{genre}"))),
        ["post", post, ..] => Some(Link::Post(post.to_string())),
        ["entities", _, block, ..] => Some(Link::Block(format!("landing/block/{block}/entities"))),
        ["kids", "editorial", kind @ ("album" | "playlist"), id, ..] => Some(Link::Block(format!("children-landing/editorial/{kind}/{id}"))),
        ["non-music", "editorial", kind @ ("album" | "playlist"), id, ..] => Some(Link::Block(format!("non-music/editorial/{kind}/{id}"))),
        ["label", label, ..] => number(label).map(|label| Link::Landing(format!("{LABEL}{label}"))),
        ["non-music", "category", category, ..] => Some(Link::Tag(format!("{CATEGORY}{category}"))),
        [first @ ("collection" | "non-music" | "kids" | "chart"), ..] => page(&parts[..parts.len().min(if *first == "collection" { 2 } else { 1 })]),
        ["multivibe", room, ..] => Some(Link::VibeRoom(room.to_string())),
        ["video", ..] => {
            let value = |key: &str| query.split('&').find_map(|pair| pair.strip_prefix(key)).map(|v| v.replace("%2C", ",").replace("%2c", ","));
            let ids: Vec<String> = value("ids=").unwrap_or_default().split(',').filter_map(number).collect();
            let index = value("activeIndex=").and_then(|v| v.parse().ok()).unwrap_or(0);
            Some(if ids.is_empty() { Link::Page("video".to_string()) } else { Link::Clips(ids, index) })
        }
        ["album", album, ..] => number(album).map(Link::Album),
        ["track", track, ..] => number(track).map(Link::Track),
        ["artist", artist, ..] => number(artist).map(Link::Artist),
        ["users", owner, "playlists", kind, ..] => number(kind).map(|kind| Link::Playlist(owner.to_string(), kind)),
        // В ссылках на плейлисты перед номером бывает приставка.
        ["playlists", id, ..] => Some(Link::PlaylistUuid(id.strip_prefix("lk.").unwrap_or(id).to_string())),
        _ => None,
    }
}

/// Значение `text` из строки запроса: `+` — пробел, `%xx` — байт.
fn query_text(query: &str) -> Option<String> {
    let value = query.split('&').find_map(|pair| pair.strip_prefix("text="))?;
    let mut bytes = Vec::with_capacity(value.len());
    let mut rest = value.bytes();
    while let Some(byte) = rest.next() {
        match byte {
            b'+' => bytes.push(b' '),
            b'%' => {
                let hex: String = rest.by_ref().take(2).map(char::from).collect();
                bytes.push(u8::from_str_radix(&hex, 16).ok()?);
            }
            byte => bytes.push(byte),
        }
    }
    String::from_utf8(bytes).ok()
}

/// Плейлист по ссылке: владелец в ней может быть логином, а приложению нужен номер.
pub fn link_playlist(link: &Link, token: &str) -> Result<Playlist, String> {
    let path = match link {
        Link::Playlist(owner, kind) => format!("users/{owner}/playlists/{kind}"),
        Link::PlaylistUuid(id) => format!("playlist/{id}"),
        _ => return Err("Это не ссылка на плейлист".to_string()),
    };
    let v = get(&path, &[], token)?;
    parse_playlist(result(&v), "").ok_or_else(|| "Не удалось открыть плейлист".to_string())
}

fn parse_similar(v: &Value) -> Vec<HomeItem> {
    result(v)["items"].as_array().into_iter().flatten().filter_map(parse_home_item).collect()
}

/// Похожее на альбом или плейлист: альбомы, плейлисты, исполнители и волны.
pub fn similar(list: &Playlist, token: &str) -> Result<Vec<HomeItem>, String> {
    let path = match list.source {
        Source::Album if crate::uncensor::is_synthetic_album_id(&list.kind) => return Ok(Vec::new()),
        Source::Album => format!("albums/{}/similar-entities", list.kind),
        Source::Artist => return Ok(Vec::new()),
        Source::Playlist if list.owner == crate::uncensor::CATALOG_OWNER => return Ok(Vec::new()),
        Source::Playlist => {
            let v = get(&format!("users/{}/playlists/{}", list.owner, list.kind), &[("rich-tracks", "true")], token)?;
            let Some(uuid) = result(&v)["playlistUuid"].as_str() else { return Ok(Vec::new()) };
            format!("playlist/{uuid}/similar-entities")
        }
    };
    Ok(parse_similar(&get(&path, &[], token)?))
}

/// У блоков главной разные ответы, но элементы в них одни и те же.
fn parse_home_block(title: &str, v: &Value) -> HomeBlock {
    let mut items = Vec::new();
    items.extend(v["newReleases"].as_array().into_iter().flatten().filter_map(parse_release));
    items.extend(v["items"].as_array().into_iter().flatten().filter_map(parse_home_item));
    // Волна жанра приходит одна, без списка.
    if v["seeds"].is_array() {
        items.extend(parse_home_item(v));
    }
    let tabs: Vec<(String, Vec<HomeItem>)> = ["waves", "inStyleTabs"]
        .iter()
        .flat_map(|group| v[*group].as_array().into_iter().flatten())
        .filter_map(|tab| {
            let cards: Vec<HomeItem> = tab["items"].as_array().into_iter().flatten().filter_map(parse_home_item).collect();
            Some((tab["title"].as_str().unwrap_or_default().to_string(), cards)).filter(|(_, cards)| !cards.is_empty())
        })
        .collect();
    if let Some((_, first)) = tabs.first() {
        items.extend(first.iter().cloned());
    }
    // Одна вкладка — это просто блок, а вкладки без названий не на чем показать.
    let tabs = if tabs.len() > 1 && tabs.iter().all(|(title, _)| !title.is_empty()) { tabs } else { Vec::new() };
    if v["playlist"].is_object() {
        items.extend(parse_home_playlist(&v["playlist"]));
    }
    // Промо ведёт на альбом, плейлист, страницу из блоков или подборку. Ссылки наружу пропускаем.
    items.extend(v["promotions"].as_array().into_iter().flatten().filter_map(promo_item));
    let favorites = &v["favorites"];
    if favorites.is_object() {
        items.push(HomeItem::Likes { count: favorites["count"].as_u64().unwrap_or(0), cover: cover_uri(favorites) });
    }
    let history = &v["history"];
    if history.is_object() {
        let subtitle = history["subtitleElements"].as_array().into_iter().flatten().filter_map(Value::as_str).collect::<Vec<_>>().join(", ");
        items.push(HomeItem::History { subtitle, cover: history["trackCovers"][0]["uri"].as_str().map(str::to_string) });
    }
    // Чарт лежит глубже: сам плейлист и его треки внутри chart.
    let chart = &v["chart"];
    if chart.is_object() {
        items.extend(parse_home_playlist(chart));
    }
    let list = v["tracks"].as_array().or(chart["tracks"].as_array());
    let tracks = list.into_iter().flatten().filter_map(|t| parse_track(if t["track"].is_object() { &t["track"] } else { t })).collect();
    HomeBlock { title: title.to_string(), items, tracks, tabs, more: None }
}

/// Страница из блоков: главная (`main`) или книги и подкасты (`non_music`). Скелет страницы
/// и все блоки выбранной вкладки; блоки грузятся одновременно, порядок сохраняется.
pub fn landing(skeleton: &str, tab: usize, token: &str) -> Result<Home, String> {
    if let Some(id) = skeleton.strip_prefix(LABEL) {
        return label(id, token);
    }
    let skeleton_id = skeleton;
    let skeleton = get(&format!("landing/skeleton/{skeleton}"), &[], token)?;
    let skeleton = result(&skeleton);
    // У книг и подкастов вкладки идут не первым блоком.
    let blocks = skeleton["blocks"].as_array().cloned().unwrap_or_default();
    let tabs = blocks.iter().map(|block| &block["data"]["tabs"]).find(|tabs| tabs.is_array()).unwrap_or(&Value::Null);
    let names = tabs.as_array().into_iter().flatten().filter_map(|t| t["title"].as_str().map(str::to_string)).collect();
    let sources: Vec<(String, String, Option<String>)> = tabs[tab]["blocks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|b| {
            let data = &b["data"];
            if b["type"].as_str() == Some("KIDS_FAVOURITE_SECTION") {
                return Some((String::new(), KIDS_FAVOURITE.to_string(), None));
            }
            let more = data["viewAllAction"]["weblink"].as_str().map(str::to_string);
            Some((data["title"].as_str().unwrap_or_default().to_string(), data["source"]["uri"].as_str()?.trim_start_matches('/').to_string(), more))
        })
        .collect();
    let mut blocks = Vec::new();
    for part in sources.chunks(HOME_PARALLEL) {
        let handles: Vec<_> = part
            .iter()
            .cloned()
            .map(|(title, uri, more)| {
                let token = token.to_string();
                std::thread::spawn(move || match uri.as_str() {
                    KIDS_FAVOURITE => kids_favourite(&token),
                    _ => get(&uri, &[], &token).ok().map(|v| HomeBlock { more, ..parse_home_block(&title, result(&v)) }).into_iter().collect(),
                })
            })
            .collect();
        // Без названия показываем только то, что понятно и так: карточки разделов, волну жанра, список жанров.
        let plain = |item: &HomeItem| item.is_shortcut() || matches!(item, HomeItem::Wave { .. } | HomeItem::Landing { cover: None, .. });
        blocks.extend(handles.into_iter().filter_map(|h| h.join().ok()).flatten().filter(|b| (!b.title.is_empty() || b.items.iter().all(plain)) && (!b.items.is_empty() || !b.tracks.is_empty())));
    }
    if skeleton_id == "non_music" {
        let podcasts = tabs[tab]["id"].as_str() == Some("podcasts");
        let mut shelf = shelf_blocks(podcasts, token);
        shelf.append(&mut blocks);
        blocks = shelf;
    }
    Ok(Home { title: skeleton["title"].as_str().unwrap_or_default().to_string(), tabs: names, blocks })
}

/// Страница лейбла: название, альбомы и исполнители — так же, как страница из блоков.
fn label(id: &str, token: &str) -> Result<Home, String> {
    let info = get(&format!("labels/{id}"), &[], token)?;
    let page = [("page", "0"), ("pageSize", "100")];
    let albums = get(&format!("labels/{id}/albums"), &page, token)?;
    let artists = get(&format!("labels/{id}/artists"), &page, token)?;
    let block = |title: &str, items: Vec<HomeItem>| HomeBlock { title: title.to_string(), items, ..HomeBlock::default() };
    let albums = result(&albums)["albums"].as_array().into_iter().flatten().filter_map(album_card).map(HomeItem::Album).collect();
    let artists = result(&artists)["artists"].as_array().into_iter().flatten().filter_map(artist_card).map(HomeItem::Artist).collect();
    let blocks = [block("Альбомы", albums), block("Исполнители", artists)].into_iter().filter(|b| !b.items.is_empty()).collect();
    Ok(Home { title: result(&info)["name"].as_str().unwrap_or_default().to_string(), tabs: Vec::new(), blocks })
}

/// Новые альбомы жанра за неделю, как на странице альбома в оригинале (`top/recent-albums`).
pub fn genre_new_albums(genre: &str, token: &str) -> Result<Vec<Card>, String> {
    let v = get("top/recent-albums", &[("genre", genre), ("period", "week"), ("page", "0"), ("pageSize", "8")], token)?;
    Ok(result(&v)["albums"].as_array().into_iter().flatten().filter_map(album_card).collect())
}

/// Полный список жанра для «Все»: альбомы, плейлисты или исполнители, сначала популярные.
pub fn genre_list(genre: &str, kind: &str, token: &str) -> Result<Vec<HomeItem>, String> {
    let path = format!("metatags/{}/{kind}", encode(genre));
    let v = get(&path, &[("offset", "0"), ("limit", "100"), ("sortBy", "popular"), ("period", "week"), ("tracksPerArtist", "0")], token)?;
    let v = result(&v);
    let items = v[kind].as_array().into_iter().flatten();
    Ok(match kind {
        "albums" => items.filter_map(album_card).map(HomeItem::Album).collect(),
        "artists" => items.filter_map(|a| artist_card(if a["artist"].is_object() { &a["artist"] } else { a })).map(HomeItem::Artist).collect(),
        _ => items.filter_map(parse_home_playlist).collect(),
    })
}

/// Подборка редакции (`feed/promotions/<id>`): название и карточки.
pub fn editorial_post(id: &str, token: &str) -> Result<HomeBlock, String> {
    if let Some(path) = id.strip_prefix(BLOCK) {
        return block_page(path, token);
    }
    let v = get(&format!("feed/promotions/{}", encode(id)), &[], token)?;
    let v = result(&v);
    let mut items: Vec<HomeItem> = v["albums"].as_array().into_iter().flatten().filter_map(album_card).map(HomeItem::Album).collect();
    items.extend(v["playlists"].as_array().into_iter().flatten().filter_map(|p| parse_home_playlist(if p["playlist"].is_object() { &p["playlist"] } else { p })));
    items.extend(v["artists"].as_array().into_iter().flatten().filter_map(artist_card).map(HomeItem::Artist));
    Ok(HomeBlock { title: v["title"].as_str().unwrap_or_default().to_string(), items, ..HomeBlock::default() })
}

/// Где остановились в выпуске подкаста или главе книги. Так же место видят другие устройства.
pub fn save_progress(track: &str, position: f32, length: f32, finished: bool, token: &str) -> Result<(), String> {
    let stamp = now();
    let body = json!({ "lastSyncTimestamp": stamp, "trackStreams": [{ "trackId": track, "positionSec": position, "trackLengthSec": length, "finished": finished, "timestamp": stamp }] });
    post("streams/progress/sync", "application/json", body.to_string(), token).map(|_| ())
}

/// Отмечает выпуск или главу прослушанными либо снова непрослушанными.
pub fn mark_finished(track: &str, finished: bool, token: &str) -> Result<(), String> {
    let path = if finished { "mark-finished" } else { "mark-unfinished" };
    post(&format!("streams/progress/{path}?trackId={}", encode(track)), "application/x-www-form-urlencoded", String::new(), token).map(|_| ())
}

/// То же для подкаста или книги целиком.
pub fn mark_album_finished(album: &str, finished: bool, token: &str) -> Result<(), String> {
    let path = if finished { "mark-album-finished" } else { "mark-album-unfinished" };
    post(&format!("streams/progress/{path}?albumId={}", encode(album)), "application/x-www-form-urlencoded", String::new(), token).map(|_| ())
}

/// Значение для адреса или формы.
fn encode(text: &str) -> String {
    text.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

pub fn create_playlist(uid: &str, title: &str, token: &str) -> Result<Playlist, String> {
    let v = post(&format!("users/{uid}/playlists/create?visibility=private&title={}", encode(title)), "application/x-www-form-urlencoded", String::new(), token)?;
    parse_playlist(result(&v), uid).ok_or_else(|| "Яндекс не создал плейлист".to_string())
}

/// Самая большая картинка, которую Яндекс берёт в обложку: больше — уменьшается здесь.
const COVER_SIDE_MAX: u32 = 2000;
/// Предел размера файла обложки, как в официальном клиенте.
const COVER_BYTES_MAX: usize = 20_000_000;

/// Картинка для обложки: JPEG и PNG как есть, слишком большая — уменьшенная копия в JPEG.
pub fn cover_file(path: &std::path::Path) -> Result<(Vec<u8>, &'static str), String> {
    let bytes = std::fs::read(path).map_err(|_| "Не удалось прочитать картинку".to_string())?;
    let format = image::guess_format(&bytes).map_err(|_| "Это не картинка JPEG или PNG".to_string())?;
    let mime = match format {
        image::ImageFormat::Jpeg => "image/jpeg",
        image::ImageFormat::Png => "image/png",
        _ => return Err("Обложкой может быть только картинка JPEG или PNG".into()),
    };
    let picture = image::load_from_memory(&bytes).map_err(|_| "Картинка повреждена".to_string())?;
    if picture.width().max(picture.height()) <= COVER_SIDE_MAX && bytes.len() <= COVER_BYTES_MAX {
        return Ok((bytes, mime));
    }
    let smaller = picture.resize(COVER_SIDE_MAX, COVER_SIDE_MAX, image::imageops::FilterType::Triangle).to_rgb8();
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 90).encode_image(&smaller).map_err(|e| e.to_string())?;
    Ok((out, "image/jpeg"))
}

/// Ставит картинку обложкой своего плейлиста. Вернёт адрес новой обложки.
pub fn upload_cover(uid: &str, kind: &str, bytes: Vec<u8>, mime: &str, token: &str) -> Result<Option<String>, String> {
    let boundary = format!("----tune{}", random_bits());
    let extension = if mime == "image/png" { "png" } else { "jpg" };
    let mut body = format!("--{boundary}\r\nContent-Disposition: form-data; name=\"image\"; filename=\"cover.{extension}\"\r\nContent-Type: {mime}\r\n\r\n").into_bytes();
    body.extend_from_slice(&bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    forget_cache();
    let resp = agent()
        .post(format!("{API}/users/{uid}/playlists/{kind}/cover/upload"))
        .header("Authorization", &format!("OAuth {token}"))
        .header("X-Yandex-Music-Client", CLIENT)
        .header("Content-Type", &format!("multipart/form-data; boundary={boundary}"))
        .send(&body[..])
        .map_err(|e| format!("Не удалось связаться с Яндексом: {e}"))?;
    let status = resp.status().as_u16();
    if status == 401 {
        return Err(NEED_LOGIN.into());
    }
    let text = resp.into_body().read_to_string().map_err(|e| e.to_string())?;
    if status != 200 {
        return Err(format!("Яндекс ответил {status}"));
    }
    let v: Value = serde_json::from_str(&text).map_err(|_| "Яндекс прислал непонятный ответ".to_string())?;
    Ok(result(&v)["cover"]["uri"].as_str().map(str::to_string))
}

/// Загружает свой файл в свой плейлист, как «Загрузить трек» в оригинале. Вернёт номер трека:
/// после загрузки Яндекс его ещё обрабатывает, готовность проверяет `uploaded_ready`.
pub fn upload_track(uid: &str, kind: &str, path: &std::path::Path, token: &str) -> Result<String, String> {
    let name = path.file_name().and_then(|name| name.to_str()).unwrap_or("track.mp3").to_string();
    let bytes = std::fs::read(path).map_err(|e| format!("Не удалось прочитать «{name}»: {e}"))?;
    let v = post(&format!("loader/upload-url?uid={uid}&playlist-id={uid}%3A{kind}&path={}", encode(&name)), "application/x-www-form-urlencoded", String::new(), token)?;
    if v["result"].as_str() == Some("TOO_MANY_FILES") {
        return Err(TOO_MANY_FILES.into());
    }
    let place = if v["post-target"].is_string() { &v } else { result(&v) };
    let (Some(target), Some(id)) = (place["post-target"].as_str(), id_text(&place["ugc-track-id"])) else { return Err("Яндекс не дал загрузить трек".into()) };
    if !target.starts_with("https://") {
        return Err("Яндекс не дал загрузить трек".into());
    }
    let mime = match path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref() {
        Some("mp3") => "audio/mpeg",
        Some("m4a" | "aac") => "audio/mp4",
        Some("flac") => "audio/flac",
        Some("ogg" | "opus") => "audio/ogg",
        Some("wav") => "audio/wav",
        _ => "application/octet-stream",
    };
    let boundary = format!("----tune{}", random_bits());
    let mut body = format!("--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{}\"\r\nContent-Type: {mime}\r\n\r\n", name.replace('"', "%22")).into_bytes();
    body.extend_from_slice(&bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    // Адрес уже подписан: заголовки входа оригинал сюда не шлёт. Большой файл идёт долго.
    let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(UPLOAD_TIMEOUT)).http_status_as_error(false).build().into();
    let resp = agent
        .post(target)
        .header("Content-Type", &format!("multipart/form-data; boundary={boundary}"))
        .send(&body[..])
        .map_err(|e| format!("Не удалось связаться с Яндексом: {e}"))?;
    match resp.status().as_u16() {
        200..300 => Ok(id),
        413 => Err("Файл слишком большой для загрузки".into()),
        status => Err(format!("Яндекс ответил {status}")),
    }
}

/// Сколько ждать отправки одного файла.
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(600);
pub const TOO_MANY_FILES: &str = "Превышен лимит по количеству загруженных треков";

/// Номера треков плейлиста как есть, со своими загруженными (у них номер не число).
pub fn playlist_track_ids(uid: &str, kind: &str, token: &str) -> Result<Vec<String>, String> {
    let v = get(&format!("users/{uid}/playlists/{kind}"), &[], token)?;
    Ok(result(&v)["tracks"].as_array().into_iter().flatten().filter_map(|item| id_text(&item["id"]).or_else(|| id_text(&item["track"]["id"]))).collect())
}

/// Загруженные треки, которые Яндекс сопоставил с треком каталога: (загруженный, из каталога).
pub fn matched_tracks(ids: &[String], token: &str) -> Result<Vec<(String, String)>, String> {
    let mut out = Vec::new();
    for chunk in ids.chunks(200) {
        let body = format!("track-ids={}", chunk.iter().map(|id| encode(id)).collect::<Vec<_>>().join("%2C"));
        let v = post("tracks", "application/x-www-form-urlencoded", body, token)?;
        out.extend(v["result"].as_array().into_iter().flatten().filter_map(|track| Some((id_text(&track["id"])?, id_text(&track["matchedTrack"]["id"])?))));
    }
    Ok(out)
}

/// Какие из загруженных треков Яндекс уже обработал и их можно слушать.
pub fn uploaded_ready(ids: &[String], token: &str) -> Result<Vec<String>, String> {
    let body = format!("track-ids={}&withProgress=true", ids.join("%2C"));
    let v = post("tracks", "application/x-www-form-urlencoded", body, token)?;
    Ok(v["result"].as_array().into_iter().flatten().filter(|track| track["state"].as_str() == Some("playable")).filter_map(|track| id_text(&track["id"])).collect())
}

/// Фильтры списка треков, как над «Мне нравится» в оригинале: номер, название и треки каждого.
pub fn track_filters(ids: &[String], token: &str) -> Result<Vec<(String, String, Vec<String>)>, String> {
    let body = json!({"trackIds": ids}).to_string();
    let v = post("filters/tracks", "application/json", body, token)?;
    Ok(result(&v)["filters"].as_array().into_iter().flatten().filter_map(|filter| {
        let tracks = filter["tracks"].as_array().into_iter().flatten().filter_map(id_text).collect();
        Some((filter["id"].as_str()?.to_string(), filter["name"].as_str()?.to_string(), tracks))
    }).collect())
}

/// Новые название и исполнитель своего загруженного трека.
pub fn change_uploaded(id: &str, artist: &str, title: &str, token: &str) -> Result<(), String> {
    let body = serde_json::json!({"artist": artist, "title": title}).to_string();
    post(&format!("ugc/tracks/{}/change", encode(id)), "application/json", body, token).map(|_| ())
}

pub fn rename_playlist(uid: &str, kind: &str, title: &str, token: &str) -> Result<(), String> {
    post(&format!("users/{uid}/playlists/{kind}/name?value={}", encode(title)), "application/x-www-form-urlencoded", String::new(), token).map(|_| ())
}

pub fn delete_playlist(uid: &str, kind: &str, token: &str) -> Result<(), String> {
    post(&format!("users/{uid}/playlists/{kind}/delete"), "application/x-www-form-urlencoded", String::new(), token).map(|_| ())?;
    crate::uncensor::clear_local_playlist(uid, kind);
    Ok(())
}

fn change_playlist(uid: &str, kind: &str, diff: &Value, revision: u64, token: &str) -> Result<(), String> {
    let body = format!("diff={}&revision={revision}", encode(&diff.to_string()));
    post(&format!("users/{uid}/playlists/{kind}/change-relative"), "application/x-www-form-urlencoded", body, token).map(|_| ())
}

fn track_ref(id: &str, album: Option<&str>) -> Value {
    match album {
        Some(album) => json!({ "id": id, "albumId": album }),
        None => json!({ "id": id }),
    }
}

/// Плейлист меняют от его последней версии, поэтому она читается перед каждым изменением.
fn playlist_state(uid: &str, kind: &str, token: &str) -> Result<Value, String> {
    let v = get(&format!("users/{uid}/playlists/{kind}"), &[("rich-tracks", "true")], token)?;
    Ok(result(&v).clone())
}

pub fn add_to_playlist(uid: &str, kind: &str, track: &Track, token: &str) -> Result<(), String> {
    if crate::uncensor::is_synthetic_track_id(&track.id) {
        return crate::uncensor::add_local_playlist_track(uid, kind, &track.id);
    }
    let state = playlist_state(uid, kind, token)?;
    let diff = json!([{ "op": "insert", "at": 0, "tracks": [track_ref(&track.id, track.album.as_deref())] }]);
    change_playlist(uid, kind, &diff, state["revision"].as_u64().unwrap_or(0), token)
}

/// Переставляет трек в своём плейлисте. `from` и `to` — места в списке, который видно
/// в окне; на сервере трек ищется по номеру, а сдвиг переносится как есть. `to` — где трек
/// окажется после перестановки.
pub fn move_in_playlist(uid: &str, kind: &str, track: &Track, from: usize, to: usize, token: &str) -> Result<(), String> {
    if crate::uncensor::is_synthetic_track_id(&track.id) {
        return crate::uncensor::move_local_playlist_track(uid, kind, &track.id, from, to);
    }
    let state = playlist_state(uid, kind, token)?;
    let items = state["tracks"].as_array().cloned().unwrap_or_default();
    let at = items.iter().position(|item| id_text(&item["track"]["id"]).or_else(|| id_text(&item["id"])).as_deref() == Some(track.id.as_str())).ok_or("Трека уже нет в плейлисте")?;
    let target = (at as isize + to as isize - from as isize).clamp(0, items.len() as isize - 1) as usize;
    if target == at {
        return Ok(());
    }
    let diff = json!([{ "op": "move", "from": at, "to": target, "tracks": [track_ref(&track.id, track.album.as_deref())] }]);
    change_playlist(uid, kind, &diff, state["revision"].as_u64().unwrap_or(0), token)
}

/// Переносит плейлист в коллекции, как оригинал (`change-position`). Место считается по списку
/// с сервера: в окне могут быть не все плейлисты, а сдвиг тот же.
pub fn move_playlist(uid: &str, kind: &str, from: usize, to: usize, token: &str) -> Result<(), String> {
    let v = get_fresh(&format!("users/{uid}/playlists/list"), &[], token)?;
    let visible: Vec<(String, usize)> = v["result"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .filter(|(_, p)| !is_sync_playlist_json(p))
        .filter_map(|(server_idx, p)| Some((id_text(&p["kind"])?, server_idx)))
        .collect();
    let vis_at = visible.iter().position(|(k, _)| k == kind).ok_or("Плейлиста уже нет")?;
    let vis_target = (vis_at as isize + to as isize - from as isize).clamp(0, visible.len() as isize - 1) as usize;
    let at = visible[vis_at].1;
    let target = visible[vis_target].1;
    if target == at {
        return Ok(());
    }
    post(&format!("users/{uid}/playlists/{kind}/change-position?from={at}&to={target}"), "application/x-www-form-urlencoded", String::new(), token).map(|_| ())
}

pub fn remove_from_playlist(uid: &str, kind: &str, track: &Track, token: &str) -> Result<(), String> {
    if crate::uncensor::is_synthetic_track_id(&track.id) {
        return crate::uncensor::remove_local_playlist_track(uid, kind, &track.id);
    }
    let state = playlist_state(uid, kind, token)?;
    let position = state["tracks"].as_array().into_iter().flatten().position(|item| id_text(&item["track"]["id"]).or_else(|| id_text(&item["id"])).as_deref() == Some(track.id.as_str())).ok_or("Трека уже нет в плейлисте")?;
    let diff = json!([{ "op": "delete", "from": position, "to": position + 1, "tracks": [track_ref(&track.id, track.album.as_deref())] }]);
    change_playlist(uid, kind, &diff, state["revision"].as_u64().unwrap_or(0), token)
}

/// Последние прослушанные треки, новые сначала и без повторов.
/// Откуда слушали треки в истории.
#[derive(Clone, Debug, PartialEq)]
pub enum HistoryFrom {
    /// «Слушали вперемешку».
    Other,
    Search,
    Catalog,
    Wave { title: String, seeds: Vec<String> },
    Playlist(Playlist),
    Album(String),
    Artist(String),
}

/// Подряд прослушанное из одного места за один день. `tracks` — строки общего списка истории.
#[derive(Clone, Debug, PartialEq)]
pub struct HistoryBlock {
    /// «2026-11-03».
    pub date: String,
    pub from: HistoryFrom,
    pub tracks: std::ops::Range<usize>,
}

#[derive(Clone, Debug, Default)]
pub struct History {
    pub tracks: Vec<Track>,
    pub blocks: Vec<HistoryBlock>,
    /// Что ещё не загружено: догружается при прокрутке к концу.
    pub rest: Vec<HistoryPart>,
}

/// День, откуда слушали и номера треков — ещё без сведений о треках.
pub type HistoryPart = (String, HistoryFrom, Vec<String>);

fn parse_history_from(v: &Value) -> HistoryFrom {
    let (id, model) = (&v["data"]["itemId"], &v["data"]["fullModel"]);
    match v["type"].as_str() {
        Some("search") => HistoryFrom::Search,
        Some("wave") => {
            let seeds: Vec<String> = id["seeds"].as_array().into_iter().flatten().filter_map(|x| x.as_str().map(str::to_string)).collect();
            let title = model["wave"]["title"].as_str().unwrap_or("Моя волна").to_string();
            if seeds.is_empty() { HistoryFrom::Other } else { HistoryFrom::Wave { title, seeds } }
        }
        Some("playlist") => {
            let (Some(owner), Some(kind)) = (id_text(&id["uid"]), id_text(&id["kind"])) else { return HistoryFrom::Other };
            let list = &model["playlist"];
            HistoryFrom::Playlist(Playlist {
                source: Source::Playlist,
                owner,
                kind,
                title: list["title"].as_str().unwrap_or("Плейлист").to_string(),
                count: model["tracksCount"].as_u64().unwrap_or(0),
                cover: cover_uri(list),
            })
        }
        Some("album") => id_text(&id["id"]).map_or(HistoryFrom::Other, HistoryFrom::Album),
        Some("artist") => id_text(&id["id"]).map_or(HistoryFrom::Other, HistoryFrom::Artist),
        _ => HistoryFrom::Other,
    }
}

/// Дни истории, новые первыми, и в каждом — откуда слушали и какие треки.
fn parse_history(v: &Value) -> Vec<HistoryPart> {
    let mut blocks = Vec::new();
    for tab in v["historyTabs"].as_array().into_iter().flatten() {
        let date = tab["date"].as_str().unwrap_or_default().to_string();
        for item in tab["items"].as_array().into_iter().flatten() {
            let ids: Vec<String> = item["tracks"].as_array().into_iter().flatten().filter_map(|track| id_text(&track["data"]["itemId"]["trackId"])).collect();
            if !ids.is_empty() {
                blocks.push((date.clone(), parse_history_from(&item["context"]), ids));
            }
        }
    }
    blocks
}

/// Первые `limit` треков истории и остаток; блок на границе делится надвое.
fn split_history(mut parts: Vec<HistoryPart>, limit: usize) -> (Vec<HistoryPart>, Vec<HistoryPart>) {
    let mut left = limit;
    let mut head = Vec::new();
    while left > 0 && !parts.is_empty() {
        let (date, from, mut ids) = parts.remove(0);
        if ids.len() > left {
            let tail = ids.split_off(left);
            parts.insert(0, (date.clone(), from.clone(), tail));
        }
        left -= ids.len();
        head.push((date, from, ids));
    }
    (head, parts)
}

fn epoch_to_local_date(epoch_sec: u64) -> String {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::SystemInformation::GetLocalTime;
        let mut st = windows_sys::Win32::Foundation::SYSTEMTIME {
            wYear: 0, wMonth: 0, wDayOfWeek: 0, wDay: 0,
            wHour: 0, wMinute: 0, wSecond: 0, wMilliseconds: 0,
        };
        // SAFETY: передаём корректный указатель в GetLocalTime.
        unsafe { GetLocalTime(&mut st) };
        if st.wYear > 0 {
            let utc_now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()) as i64;
            let local_now = days_from_civil(st.wYear as i64, st.wMonth as i64, st.wDay as i64) * 86_400
                + st.wHour as i64 * 3600 + st.wMinute as i64 * 60 + st.wSecond as i64;
            let diff = local_now - utc_now;
            let offset_secs = ((diff + if diff >= 0 { 450 } else { -450 }) / 900) * 900;
            let shifted = (epoch_sec as i64).saturating_add(offset_secs).max(0) as u64;
            return timestamp(shifted.saturating_mul(1000)).chars().take(10).collect();
        }
    }
    timestamp(epoch_sec.saturating_mul(1000)).chars().take(10).collect()
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = year - if month <= 2 { 1 } else { 0 };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn history_day_num(date: &str) -> Option<i64> {
    let mut parts = date.split('-').map(|p| p.parse::<i64>().ok());
    let (Some(Some(y)), Some(Some(m)), Some(Some(d))) = (parts.next(), parts.next(), parts.next()) else {
        return None;
    };
    Some(days_from_civil(y, m, d))
}

fn merge_catalog_history(
    remote: Vec<HistoryPart>,
    catalog: &[(String, u64)],
    remote_times: &HashMap<String, u64>,
    to_date: impl Fn(u64) -> String,
) -> Vec<HistoryPart> {
    if catalog.is_empty() && remote_times.is_empty() {
        return remote;
    }

    struct RemoteItem {
        id: String,
        raw_date: String,
        date: String,
        from: HistoryFrom,
        min_ts: Option<u64>,
    }

    let mut effective_remote_times = remote_times.clone();
    let mut remote_raw_days: HashMap<String, Vec<Option<i64>>> = HashMap::new();
    for (raw_date, _, ids) in &remote {
        let day = if raw_date.is_empty() { None } else { history_day_num(raw_date) };
        for id in ids {
            remote_raw_days.entry(id.clone()).or_default().push(day);
        }
    }

    let mut matched_in_remote = HashSet::new();
    for (cat_id, cat_ts) in catalog {
        if let Some(days) = remote_raw_days.get(cat_id) {
            let cat_day = history_day_num(&to_date(*cat_ts));
            let matches_day = days.iter().any(|rd| match (rd, cat_day) {
                (Some(r), Some(c)) => (c - r).abs() <= 1,
                _ => true,
            });
            if matches_day {
                matched_in_remote.insert(cat_id.clone());
                effective_remote_times
                    .entry(cat_id.clone())
                    .and_modify(|cur| *cur = (*cur).max(*cat_ts))
                    .or_insert(*cat_ts);
            }
        }
    }

    let mut items = Vec::new();
    let mut used_ts = HashSet::new();
    for (raw_date, from, ids) in remote {
        for id in ids {
            let local_ts = if used_ts.insert(id.clone()) {
                effective_remote_times.get(&id).copied().filter(|ts| {
                    raw_date.is_empty() || match (history_day_num(&raw_date), history_day_num(&to_date(*ts))) {
                        (Some(rd), Some(ld)) => (ld - rd).abs() <= 1,
                        _ => true,
                    }
                })
            } else {
                None
            };
            let date = match local_ts {
                Some(ts) => to_date(ts),
                None => raw_date.clone(),
            };
            items.push(RemoteItem { id, raw_date: raw_date.clone(), date, from: from.clone(), min_ts: local_ts });
        }
    }

    // В пределах одной серверной вкладки трек выше не мог звучать раньше трека ниже: протягиваем нижнюю оценку времени.
    let mut carry: Option<(String, u64)> = None;
    for item in items.iter_mut().rev() {
        if let Some((ref cur_day, cur_ts)) = carry {
            if !item.raw_date.is_empty() && item.raw_date == *cur_day {
                let best = item.min_ts.map_or(cur_ts, |t| t.max(cur_ts));
                item.min_ts = Some(best);
                if item.date.is_empty() || to_date(best) > item.date {
                    item.date = to_date(best);
                }
            }
        }
        if let Some(t) = item.min_ts {
            carry = Some((item.raw_date.clone(), t));
        } else if carry.as_ref().is_some_and(|(d, _)| d != &item.raw_date) {
            carry = None;
        }
    }

    let mut sorted_cat: Vec<(String, u64, String)> = catalog
        .iter()
        .filter(|(id, _)| !matched_in_remote.contains(id))
        .map(|(id, ts)| (id.clone(), *ts, to_date(*ts)))
        .collect();
    sorted_cat.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    let mut out: Vec<HistoryPart> = Vec::new();
    let mut seen_by_day: HashMap<String, HashSet<String>> = HashMap::new();
    let mut push = |date: String, from: HistoryFrom, id: String| {
        if !seen_by_day.entry(date.clone()).or_default().insert(id.clone()) {
            return;
        }
        if let Some((last_date, last_from, last_ids)) = out.last_mut() {
            if *last_date == date && *last_from == from {
                last_ids.push(id);
                return;
            }
        }
        out.push((date, from, vec![id]));
    };

    let (mut ci, mut ri) = (0usize, 0usize);
    while ci < sorted_cat.len() && ri < items.len() {
        let cat_ts = sorted_cat[ci].1;
        let cat_date = &sorted_cat[ci].2;
        let take_remote = match items[ri].min_ts {
            Some(rt) => rt > cat_ts,
            None => !items[ri].date.is_empty() && items[ri].date.as_str() >= cat_date.as_str(),
        };
        if take_remote {
            let item = &items[ri];
            push(item.date.clone(), item.from.clone(), item.id.clone());
            ri += 1;
        } else {
            push(sorted_cat[ci].2.clone(), HistoryFrom::Catalog, sorted_cat[ci].0.clone());
            ci += 1;
        }
    }
    while ci < sorted_cat.len() {
        push(sorted_cat[ci].2.clone(), HistoryFrom::Catalog, sorted_cat[ci].0.clone());
        ci += 1;
    }
    while ri < items.len() {
        let item = &items[ri];
        push(item.date.clone(), item.from.clone(), item.id.clone());
        ri += 1;
    }
    out
}

/// Вся история за раз: и номера треков, и откуда слушали (`fullModelsCount` — сведения о местах).
/// Сведения о треках — только для первых `limit`, остальное в `rest`.
pub fn history(limit: usize, token: &str) -> Result<History, String> {
    crate::uncensor::seed_synced_play_times();
    sync_pull_if_stale(15);
    let catalog = crate::uncensor::local_history();
    let mut remote_times = crate::uncensor::play_times();
    for (id, ts) in crate::uncensor::synced_play_times() {
        remote_times.entry(id).and_modify(|cur| *cur = (*cur).max(ts)).or_insert(ts);
    }
    let v = get("music-history", &[("fullModelsCount", "400")], token)?;
    let remote = parse_history(result(&v));
    let merged = merge_catalog_history(remote, &catalog, &remote_times, epoch_to_local_date);
    history_more(merged, limit, token)
}

/// Следующие `limit` треков из ещё не загруженного остатка истории.
pub fn history_more(rest: Vec<HistoryPart>, limit: usize, token: &str) -> Result<History, String> {
    let (parsed, rest) = split_history(rest, limit);
    // Сведения о каждом треке просятся один раз, даже если его слушали в разные дни.
    let mut seen = HashSet::new();
    let unique: Vec<String> = parsed.iter().flat_map(|(_, _, ids)| ids.iter()).filter(|id| seen.insert((*id).clone())).cloned().collect();
    let found: HashMap<String, Track> = tracks_by_ids(&unique, token)?.into_iter().map(|track| (track.id.clone(), track)).collect();
    let mut history = History::default();
    for (date, from, ids) in parsed {
        let start = history.tracks.len();
        history.tracks.extend(ids.iter().filter_map(|id| found.get(id).cloned()));
        if history.tracks.len() > start {
            history.blocks.push(HistoryBlock { date, from, tracks: start..history.tracks.len() });
        }
    }
    history.rest = rest;
    Ok(history)
}

/// Что можно закрепить в боковой панели.
#[derive(Clone, Debug, PartialEq)]
pub enum PinRef {
    Album(String),
    Artist(String),
    Playlist(String, String),
    Wave(Vec<String>),
}

impl Pin {
    /// Мою волну Яндекс возвращает всегда, поэтому открепить её нельзя.
    pub fn removable(&self) -> bool {
        self.key() != MY_WAVE
    }

    /// Ссылка на этот закреп для запроса на открепление.
    pub fn reference(&self) -> PinRef {
        match &self.target {
            PinTarget::Wave(seeds) => PinRef::Wave(seeds.clone()),
            PinTarget::List(list) => match list.source {
                Source::Album => PinRef::Album(list.kind.clone()),
                Source::Artist => PinRef::Artist(list.kind.clone()),
                Source::Playlist => PinRef::Playlist(list.owner.clone(), list.kind.clone()),
            },
        }
    }

    /// Постоянное имя обложки: порядок закрепов меняется.
    pub fn key(&self) -> String {
        match &self.target {
            PinTarget::Wave(seeds) => seeds.join(","),
            PinTarget::List(list) => format!("{:?}:{}:{}", list.source, list.owner, list.kind),
        }
    }
}

impl PinRef {
    fn path(&self) -> &'static str {
        match self {
            PinRef::Album(_) => "pin/album",
            PinRef::Artist(_) => "pin/artist",
            PinRef::Playlist(..) => "pin/playlist",
            PinRef::Wave(_) => "pin/wave",
        }
    }

    fn body(&self) -> Value {
        match self {
            PinRef::Album(id) | PinRef::Artist(id) => json!({ "id": id }),
            PinRef::Playlist(uid, kind) => json!({ "uid": uid, "kind": kind }),
            PinRef::Wave(seeds) => json!({ "seeds": seeds }),
        }
    }

    pub fn matches(&self, pin: &Pin) -> bool {
        if let (PinRef::Wave(seeds), PinTarget::Wave(pinned)) = (self, &pin.target) {
            return seeds == pinned;
        }
        let PinTarget::List(list) = &pin.target else { return false };
        match self {
            PinRef::Album(id) => list.source == Source::Album && list.kind == *id,
            PinRef::Artist(id) => list.source == Source::Artist && list.kind == *id,
            PinRef::Playlist(uid, kind) => list.source == Source::Playlist && list.owner == *uid && list.kind == *kind,
            PinRef::Wave(_) => false,
        }
    }
}

fn local_pin_key(target: &PinRef) -> Option<String> {
    match target {
        PinRef::Album(id) if crate::uncensor::is_synthetic_album_id(id) => Some(format!("album:{id}")),
        PinRef::Artist(id) if crate::uncensor::is_synthetic_artist_id(id) => Some(format!("artist:{id}")),
        PinRef::Playlist(owner, kind) if owner == crate::uncensor::CATALOG_OWNER => {
            Some(format!("playlist:{owner}:{kind}"))
        }
        _ => None,
    }
}

/// Закрепляет или открепляет: тело запроса одно, а метод разный.
pub fn set_pinned(target: &PinRef, pinned: bool, token: &str) -> Result<(), String> {
    if let Some(key) = local_pin_key(target) {
        return crate::uncensor::set_local_pin(&key, pinned);
    }
    let url = format!("{API}/{}", target.path());
    let body = target.body().to_string();
    forget_cache();
    let request = if pinned { agent().put(url) } else { agent().delete(url).force_send_body() };
    let resp = request
        .header("Authorization", &format!("OAuth {token}"))
        .header("X-Yandex-Music-Client", CLIENT)
        .header("Content-Type", "application/json")
        .send(body)
        .map_err(|e| format!("Не удалось связаться с Яндексом: {e}"))?;
    match resp.status().as_u16() {
        401 => Err(NEED_LOGIN.into()),
        200..=299 => Ok(()),
        status => Err(format!("Яндекс ответил {status}")),
    }
}

/// Описание и приватность плейлиста: их нет в общем списке треков.
/// Описание, приватность и кто и когда обновил плейлист.
pub fn playlist_meta(uid: &str, kind: &str, token: &str) -> Result<(String, String, Option<Updated>), String> {
    if uid == crate::uncensor::CATALOG_OWNER {
        let (fields, _) = crate::uncensor::catalog_playlist(kind)
            .ok_or_else(|| "Плейлист не найден в каталоге Tune".to_string())?;
        let desc = fields.get("description").and_then(Value::as_str).unwrap_or_default().to_string();
        return Ok((desc, "public".to_string(), None));
    }
    let v = get(&format!("users/{uid}/playlists/{kind}"), &[("rich-tracks", "false")], token)?;
    let v = result(&v);
    Ok((v["description"].as_str().unwrap_or_default().to_string(), v["visibility"].as_str().unwrap_or("public").to_string(), parse_updated(v)))
}

/// Когда обновлён плейлист: день `2026-11-03` и кем.
#[derive(Clone, Debug, PartialEq)]
pub struct Updated {
    pub date: String,
    pub by: UpdatedBy,
}

#[derive(Clone, Debug, PartialEq)]
pub enum UpdatedBy {
    /// Собран Яндексом для пользователя: его имя в родительном падеже, если есть.
    MadeFor(String),
    /// Обновил владелец; без имени — «Плейлист обновлён».
    Owner { name: String, female: bool },
}

fn parse_updated(v: &Value) -> Option<Updated> {
    let date = v["modified"].as_str()?.get(..10)?.to_string();
    let by = if v["madeForUser"].is_object() {
        UpdatedBy::MadeFor(v["madeForUser"]["caseForms"]["genitive"].as_str().unwrap_or_default().to_string())
    } else {
        UpdatedBy::Owner { name: v["owner"]["name"].as_str().unwrap_or_default().to_string(), female: v["owner"]["sex"].as_str() == Some("female") }
    };
    Some(Updated { date, by })
}

pub fn set_description(uid: &str, kind: &str, text: &str, token: &str) -> Result<(), String> {
    post(&format!("users/{uid}/playlists/{kind}/description?value={}", encode(text)), "application/x-www-form-urlencoded", String::new(), token).map(|_| ())
}

pub fn set_visibility(uid: &str, kind: &str, value: &str, token: &str) -> Result<(), String> {
    post(&format!("users/{uid}/playlists/{kind}/visibility?value={value}"), "application/x-www-form-urlencoded", String::new(), token).map(|_| ())
}

fn parse_liked_list(item: &Value) -> Option<Playlist> {
    let v = if item["playlist"].is_object() { &item["playlist"] } else { item };
    if is_sync_playlist_json(v) {
        return None;
    }
    let owner = id_text(&v["uid"]).or_else(|| id_text(&v["owner"]["uid"]))?;
    parse_playlist_loose(v, &owner)
}

pub fn liked_playlists(uid: &str, token: &str) -> Result<Vec<Playlist>, String> {
    let mut out: Vec<Playlist> = crate::uncensor::local_liked_playlists()
        .into_iter()
        .filter_map(|kind| {
            let (fields, tracks) = crate::uncensor::catalog_playlist(&kind)?;
            Some(Playlist {
                source: Source::Playlist,
                owner: crate::uncensor::CATALOG_OWNER.to_string(),
                kind,
                title: fields.get("title").and_then(Value::as_str)?.to_string(),
                count: tracks.len() as u64,
                cover: fields.get("coverUri").and_then(Value::as_str).filter(|c| !c.is_empty()).map(str::to_string),
            })
        })
        .collect();
    let v = get(&format!("users/{uid}/likes/playlists"), &[], token)?;
    let mut seen: HashSet<String> = out.iter().map(|p| format!("{}:{}", p.owner, p.kind)).collect();
    for pl in result(&v).as_array().into_iter().flatten().filter_map(parse_liked_list) {
        if seen.insert(format!("{}:{}", pl.owner, pl.kind)) {
            out.push(pl);
        }
    }
    Ok(out)
}

pub fn set_playlist_liked(uid: &str, owner: &str, kind: &str, liked: bool, token: &str) -> Result<(), String> {
    if owner == crate::uncensor::CATALOG_OWNER {
        return crate::uncensor::set_local_playlist_liked(kind, liked);
    }
    let path = if liked { format!("users/{uid}/likes/playlists/add?owner-uid={owner}&kind={kind}") } else { format!("users/{uid}/likes/playlists/{owner}-{kind}/remove") };
    post(&path, "application/x-www-form-urlencoded", String::new(), token).map(|_| ())
}

pub fn disliked_tracks(uid: &str, limit: usize, token: &str) -> Result<Vec<Track>, String> {
    let mut ids = disliked_ids(uid, token)?;
    ids.truncate(limit);
    tracks_by_ids(&ids, token)
}

pub const MY_WAVE: &str = WAVE_SEED;

static RECENT_SYNTHETIC_WAVE_IDS: std::sync::Mutex<std::collections::VecDeque<String>> =
    std::sync::Mutex::new(std::collections::VecDeque::new());

fn recent_synthetic_wave_queue() -> Vec<String> {
    RECENT_SYNTHETIC_WAVE_IDS
        .lock()
        .map(|q| q.iter().cloned().collect())
        .unwrap_or_default()
}

fn record_synthetic_wave_tracks(tracks: &[Track]) {
    let real_ids: Vec<String> = tracks
        .iter()
        .take(8)
        .filter(|t| !crate::uncensor::is_synthetic_track_id(&t.id))
        .map(|t| t.id.clone())
        .collect();
    if real_ids.is_empty() {
        return;
    }
    if let Ok(mut q) = RECENT_SYNTHETIC_WAVE_IDS.lock() {
        for id in real_ids {
            q.retain(|known| known != &id);
            q.push_back(id);
        }
        while q.len() > 20 {
            q.pop_front();
        }
    }
}

fn wave_new_raw(seeds: &[String], interactive: bool, queue: &[String], token: &str) -> Result<Wave, String> {
    let mut payload = json!({
        "seeds": seeds,
        "includeTracksInResponse": true,
        "allowExplicit": true
    });
    if interactive {
        payload["interactive"] = json!(true);
    }
    if !queue.is_empty() {
        payload["queue"] = json!(queue);
    }
    let v = post("rotor/session/new", "application/json", payload.to_string(), token)?;
    let v = result(&v);
    let session = v["radioSessionId"].as_str().ok_or("Яндекс не запустил волну")?;
    Ok(Wave { session: session.to_string(), tracks: parse_sequence(v), seeds: wave_seeds(v) })
}

pub fn wave_new(seeds: &[String], token: &str) -> Result<Wave, String> {
    let resolved = crate::uncensor::resolve_wave_seeds(seeds);
    let queue = if resolved.synthetic { recent_synthetic_wave_queue() } else { Vec::new() };
    let mut wave = match wave_new_raw(&resolved.seeds, resolved.synthetic, &queue, token) {
        Ok(w) if !w.tracks.is_empty() || !resolved.synthetic => w,
        Ok(w) => {
            if resolved.simple_seeds != resolved.seeds {
                if let Ok(sw) = wave_new_raw(&resolved.simple_seeds, true, &[], token) {
                    if !sw.tracks.is_empty() {
                        return finish_synthetic_wave(sw, &resolved);
                    }
                }
            }
            match wave_new_raw(&resolved.fallback_seeds, true, &[], token) {
                Ok(fw) if !fw.tracks.is_empty() => fw,
                _ => wave_new_raw(&[MY_WAVE.to_string()], true, &[], token).unwrap_or(w),
            }
        }
        Err(_) if resolved.synthetic => {
            if !queue.is_empty() {
                if let Ok(rw) = wave_new_raw(&resolved.seeds, true, &[], token) {
                    if !rw.tracks.is_empty() {
                        return finish_synthetic_wave(rw, &resolved);
                    }
                }
            }
            if resolved.simple_seeds != resolved.seeds {
                if let Ok(sw) = wave_new_raw(&resolved.simple_seeds, true, &[], token) {
                    if !sw.tracks.is_empty() {
                        return finish_synthetic_wave(sw, &resolved);
                    }
                }
            }
            match wave_new_raw(&resolved.fallback_seeds, true, &[], token) {
                Ok(fw) if !fw.tracks.is_empty() => fw,
                _ => wave_new_raw(&[MY_WAVE.to_string()], true, &[], token)?,
            }
        }
        Err(e) => return Err(e),
    };
    if resolved.synthetic {
        wave = finish_synthetic_wave(wave, &resolved)?;
    }
    Ok(wave)
}

fn finish_synthetic_wave(mut wave: Wave, resolved: &crate::uncensor::ResolvedWaveSeeds) -> Result<Wave, String> {
    wave.tracks = crate::uncensor::shape_synthetic_wave_tracks(wave.tracks, resolved);
    record_synthetic_wave_tracks(&wave.tracks);
    Ok(wave)
}

/// Затравки сессии: `acceptedSeeds` — `{type, value}`, вместе `user:onyourwave`.
fn wave_seeds(v: &Value) -> Vec<String> {
    v["acceptedSeeds"].as_array().into_iter().flatten().filter_map(|seed| Some(format!("{}:{}", seed["type"].as_str()?, seed["value"].as_str()?))).collect()
}

/// Моя волна на двоих: комната, в которой вкусы двух людей сводятся в одну волну.
#[derive(Clone, Debug, PartialEq)]
pub struct VibeRoom {
    pub id: String,
    pub name: String,
    pub owner: String,
    pub owner_uid: Option<String>,
    /// Имена участников, кроме владельца.
    pub members: Vec<String>,
    /// `DRAFT` — приглашение ещё не приняли, `ENABLED` — волна готова, `DISABLED` — второй ушёл.
    pub status: String,
    pub seeds: Vec<String>,
    pub cover: Option<String>,
}

impl VibeRoom {
    pub fn link(&self) -> String {
        format!("https://music.yandex.ru/multivibe/{}", self.id)
    }

    pub fn enabled(&self) -> bool {
        self.status == "ENABLED"
    }

    pub fn draft(&self) -> bool {
        self.status == "DRAFT"
    }
}

/// Ошибки комнат, как их называет Яндекс.
pub const ROOM_LIMIT: &str = "Вы создали уже 50 Моих волн для двоих. Чтобы создать новую, покиньте одну из текущих";
pub const ROOM_GONE: &str = "Это приглашение больше не действует. Попросите прислать новое или создайте Мою волну для двоих";

fn parse_vibe_room(v: &Value) -> Option<VibeRoom> {
    let id = id_text(&v["id"])?;
    let wave = if v["wave"]["seeds"].is_array() { &v["wave"] } else { &v["wave"]["wave"] };
    let seeds = wave["seeds"].as_array().into_iter().flatten().filter_map(|seed| seed.as_str().map(str::to_string)).collect();
    let owner = &v["owner"];
    let owner_uid = id_text(&owner["uid"]);
    let members = v["members"].as_array().into_iter().flatten().filter(|member| id_text(&member["uid"]) != owner_uid || owner_uid.is_none()).filter_map(|member| member["name"].as_str().map(str::to_string)).filter(|name| Some(name.as_str()) != owner["name"].as_str()).collect();
    let name = v["name"].as_str().or(wave["name"].as_str()).filter(|name| !name.is_empty()).unwrap_or("Моя волна на двоих").to_string();
    let cover = v["wave"]["agent"]["cover"]["uri"].as_str().or(wave["imageUrl"].as_str()).or(owner["cover"]["uri"].as_str()).map(str::to_string);
    Some(VibeRoom { id, name, owner: owner["name"].as_str().unwrap_or_default().to_string(), owner_uid, members, status: v["status"].as_str().unwrap_or("DRAFT").to_string(), seeds, cover })
}

/// Свои волны на двоих. Список меняется, поэтому мимо общего кэша.
pub fn vibe_rooms(token: &str) -> Result<Vec<VibeRoom>, String> {
    let v = fetch("wave/rooms", &[], token)?;
    Ok(result(&v).as_array().into_iter().flatten().filter_map(parse_vibe_room).collect())
}

pub fn vibe_room(id: &str, token: &str) -> Result<VibeRoom, String> {
    let v = fetch(&format!("wave/rooms/{id}"), &[], token).map_err(room_error)?;
    parse_vibe_room(result(&v)).ok_or_else(|| ROOM_GONE.to_string())
}

/// Новая волна на двоих: пока второй не примет приглашение, она черновик.
pub fn vibe_room_create(token: &str) -> Result<VibeRoom, String> {
    let (status, v) = room_request("POST", "wave/rooms", token)?;
    if status >= 300 {
        return Err(room_error(error_name(&v)));
    }
    parse_vibe_room(result(&v)).ok_or_else(|| "Не удалось создать ссылку. Попробуйте снова".to_string())
}

/// Принять приглашение. Если у двоих уже есть общая волна, Яндекс называет её — входим в неё.
pub fn vibe_room_enter(id: &str, token: &str) -> Result<VibeRoom, String> {
    let (status, v) = room_request("PUT", &format!("wave/rooms/{id}/enter"), token)?;
    if status < 300 {
        return parse_vibe_room(result(&v)).map_or_else(|| vibe_room(id, token), Ok);
    }
    match v["error"]["details"]["correctRoomId"].as_str().or(v["details"]["correctRoomId"].as_str()) {
        Some(other) if error_name(&v).contains("ROOM_DUPLICATION") && other != id => vibe_room_enter(other, token),
        _ => Err(room_error(error_name(&v))),
    }
}

pub fn vibe_room_exit(id: &str, token: &str) -> Result<(), String> {
    let (status, v) = room_request("PUT", &format!("wave/rooms/{id}/exit"), token)?;
    if status >= 300 {
        return Err(room_error(error_name(&v)));
    }
    Ok(())
}

fn error_name(v: &Value) -> String {
    v["error"]["name"].as_str().or(v["error"].as_str()).or(v["result"]["name"].as_str()).unwrap_or("ошибка").to_string()
}

fn room_error(name: String) -> String {
    if name.contains("ROOM_LIMIT_EXCEEDED") {
        ROOM_LIMIT.to_string()
    } else if name.contains("ROOM_NOT_FOUND") || name.contains("404") {
        ROOM_GONE.to_string()
    } else {
        name
    }
}

/// Запрос к комнатам: ответ с ошибкой тоже нужен целиком, в нём бывает номер верной комнаты.
fn room_request(method: &str, path: &str, token: &str) -> Result<(u16, Value), String> {
    forget_cache();
    let url = format!("{API}/{path}");
    let request = if method == "POST" { agent().post(url) } else { agent().put(url) };
    let resp = request
        .header("Authorization", &format!("OAuth {token}"))
        .header("X-Yandex-Music-Client", CLIENT)
        .header("Content-Type", "application/json")
        .config()
        .http_status_as_error(false)
        .build()
        .send("{}")
        .map_err(|e| format!("Не удалось связаться с Яндексом: {e}"))?;
    let status = resp.status().as_u16();
    if status == 401 {
        return Err(NEED_LOGIN.into());
    }
    let body = resp.into_body().read_to_string().unwrap_or_default();
    Ok((status, serde_json::from_str(&body).unwrap_or(Value::Null)))
}

/// Подсказка колеса волны: другая волна, альбом или «Настроить Мою волну».
#[derive(Clone, Debug, PartialEq)]
pub struct WheelItem {
    /// Тип и номер, как их ждёт Яндекс в отзывах: `WAVE` и `mood:sad`.
    pub kind: String,
    pub id: String,
    pub action: WheelAction,
    pub title: String,
    pub subtitle: String,
    pub cover: Option<String>,
    /// Цвет подложки обложки, `#00B2CC`.
    pub color: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum WheelAction {
    Wave(Vec<String>),
    Album(String),
    Setting,
    /// «Моя волна на двоих»: позвать второго по ссылке.
    WaveForTwo,
}

/// Колесо волны, как в оригинале: подсказки к тому, что играет. Отзывы о прошлом колесе
/// (что показали и что нажали) уходят вместе с запросом. Ответ — номер колеса и подсказки.
pub fn wheel(seeds: &[String], feedbacks: &[Value], token: &str) -> Result<(String, Vec<WheelItem>), String> {
    let body = json!({ "context": { "type": "WAVE", "data": { "seeds": seeds } }, "feedbacks": feedbacks }).to_string();
    let v = post("wheel/new", "application/json", body, token)?;
    let v = result(&v);
    let id = v["wheelId"].as_str().ok_or("Яндекс не прислал колесо волны")?.to_string();
    Ok((id, v["items"].as_array().into_iter().flatten().filter_map(parse_wheel_item).collect()))
}

pub fn wheel_feedbacks(feedbacks: &[Value], token: &str) -> Result<(), String> {
    post("wheel/feedbacks", "application/json", json!({ "feedbacks": feedbacks }).to_string(), token).map(|_| ())
}

/// Ссылки, кроме «Моей волны на двоих», не поддерживаются: такие подсказки пропускаются.
fn parse_wheel_item(v: &Value) -> Option<WheelItem> {
    let kind = v["type"].as_str()?.to_string();
    let id = id_text(&v["id"])?;
    let data = &v["data"];
    let (action, title, subtitle, cover, color) = match kind.as_str() {
        "WAVE" => {
            let seeds: Vec<String> = data["wave"]["seeds"].as_array()?.iter().filter_map(|seed| seed.as_str().map(str::to_string)).collect();
            if seeds.is_empty() {
                return None;
            }
            let cover = &data["agent"]["cover"];
            (WheelAction::Wave(seeds), data["wave"]["name"].as_str()?, data["wave"]["description"].as_str().unwrap_or_default().to_string(), cover["uri"].as_str(), cover["color"].as_str())
        }
        "ALBUM" => {
            let album = &data["album"];
            let artists = parse_artist_list(&data["artists"]).into_iter().map(|(name, _)| name).collect::<Vec<_>>().join(", ");
            (WheelAction::Album(id_text(&album["id"])?), album["title"].as_str()?, artists, album["cover"]["uri"].as_str(), album["cover"]["color"].as_str())
        }
        "SETTING" => (WheelAction::Setting, data["title"].as_str()?, String::new(), data["cover"]["uri"].as_str(), None),
        "PROMO_LINK" if id == "waveForTwo" || data["action"]["weblink"].as_str().is_some_and(|link| link.contains("multivibe")) => {
            (WheelAction::WaveForTwo, data["title"].as_str()?, "Слушайте вместе с тем, кого пригласите".to_string(), data["cover"]["uri"].as_str(), data["color"].as_str())
        }
        _ => return None,
    };
    Some(WheelItem { kind, id, action, title: title.to_string(), subtitle, cover: cover.map(str::to_string), color: color.map(str::to_string) })
}

/// Отзыв о подсказке колеса: `VIEW` — показали, `CLICK` — нажали.
pub fn wheel_feedback(wheel: &str, event: &str, item: &WheelItem, position: usize) -> Value {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| time.as_millis() as u64);
    json!({ "wheelId": wheel, "timestamp": now, "eventType": event, "item": { "type": item.kind, "id": item.id }, "position": position })
}

/// Карточка «Слов в волне»: короткий факт о треке и, если есть, рассказ подробнее.
#[derive(Clone, Debug, PartialEq)]
pub struct WordCard {
    pub id: String,
    pub text: String,
    pub big: Option<String>,
    /// `like`, `dislike` или `neutral`.
    pub feedback: String,
}

/// Подробный рассказ к карточке и ссылка «Обсудить с Алисой AI».
#[derive(Clone, Debug, PartialEq)]
pub struct WordBig {
    pub text: String,
    pub action: Option<(String, String)>,
}

/// Карточки к трекам волны, как на экране волны оригинала. Показанные с прошлого раза
/// карточки и рассказы уходят вместе с запросом: Яндекс не повторяет их.
pub fn words_cards(track_ids: &[String], viewed: &[String], viewed_big: &[(String, Vec<String>)], token: &str) -> Result<Vec<(String, WordCard)>, String> {
    let viewed_big: Vec<Value> = viewed_big.iter().map(|(card, big)| json!({ "cardId": card, "bigCardIds": big })).collect();
    let body = json!({ "trackIds": track_ids, "viewedCards": viewed, "viewedBigCards": viewed_big }).to_string();
    Ok(parse_word_cards(result(&post("words/cards", "application/json", body, token)?)))
}

fn parse_word_cards(v: &Value) -> Vec<(String, WordCard)> {
    let card = |track: &Value| -> Option<(String, WordCard)> {
        let item = &track["cards"][0];
        let card = &item["card"];
        let text = card["text"].as_str()?.trim().to_string();
        let big = card["bigCardIds"][0].as_str().map(str::to_string);
        let feedback = item["feedbackState"].as_str().unwrap_or("neutral").to_string();
        Some((id_text(&track["id"])?, WordCard { id: card["id"].as_str()?.to_string(), text, big, feedback }))
    };
    v.as_array().into_iter().flatten().filter_map(card).filter(|(_, card)| !card.text.is_empty()).collect()
}

pub fn words_big(big: &str, track: &str, card: &str, token: &str) -> Result<WordBig, String> {
    let body = json!({ "bigCardIds": [big], "bigCardContexts": [{ "bigCardId": big, "trackId": track, "cardId": card }] }).to_string();
    let v = post("words/big-cards", "application/json", body, token)?;
    parse_word_big(&result(&v)[0]).ok_or_else(|| "Яндекс не рассказал подробнее".to_string())
}

fn parse_word_big(v: &Value) -> Option<WordBig> {
    let text = v["text"].as_str()?.trim().to_string();
    let action = v["actions"].as_array().into_iter().flatten().find_map(|action| {
        let url = action["url"].as_str().filter(|url| url.starts_with("https://"))?;
        Some((action["title"].as_str()?.to_string(), url.to_string()))
    });
    Some(WordBig { text, action })
}

/// Оценка карточки: «Больше такого» — `like`, «Мимо» — `dislike`.
pub fn words_feedback(card: &str, state: &str, token: &str) -> Result<(), String> {
    let body = json!({ "feedback": [{ "id": card, "feedbackState": state }] }).to_string();
    let resp = agent()
        .put(format!("{API}/words/cards/feedback"))
        .header("Authorization", &format!("OAuth {token}"))
        .header("X-Yandex-Music-Client", CLIENT)
        .header("Content-Type", "application/json")
        .send(body)
        .map_err(|e| format!("Не удалось связаться с Яндексом: {e}"))?;
    match resp.status().as_u16() {
        401 => Err(NEED_LOGIN.into()),
        200..=299 => Ok(()),
        status => Err(format!("Яндекс ответил {status}")),
    }
}

/// Продолжает прежнюю сессию волны, как оригинал после перезапуска: копия помнит, что уже
/// звучало и что понравилось. `queue` — уже показанные треки, `id:альбом`.
pub fn wave_clone(session: &str, queue: &[String], token: &str) -> Result<Wave, String> {
    let body = json!({ "queue": queue, "includeTracksInResponse": true, "allowExplicit": true }).to_string();
    let v = post(&format!("rotor/session/{session}/clone"), "application/json", body, token)?;
    let v = result(&v);
    let session = v["radioSessionId"].as_str().ok_or("Яндекс не продолжил волну")?;
    Ok(Wave { session: session.to_string(), tracks: parse_sequence(v), seeds: wave_seeds(v) })
}

/// Разбирает последнюю волну: зёрна без настроек (они выбираются отдельно) и название.
/// У обычной Моей волны названия нет: её подпись и так постоянная.
fn parse_last_wave(v: &Value) -> Option<(Vec<String>, Option<String>)> {
    let seeds: Vec<String> = v["seeds"].as_array()?.iter().filter_map(|seed| seed.as_str()).filter(|seed| !seed.starts_with("setting") && !seed.starts_with("activity:")).map(str::to_string).collect();
    if seeds.is_empty() || seeds == [MY_WAVE] {
        return Some((vec![MY_WAVE.to_string()], None));
    }
    Some((seeds, v["name"].as_str().filter(|name| !name.is_empty()).map(str::to_string)))
}

/// Какая волна играла в прошлый раз.
pub fn wave_last(token: &str) -> Result<(Vec<String>, Option<String>), String> {
    let v = get("rotor/wave/last", &[], token)?;
    parse_last_wave(result(&v)).ok_or_else(|| "Яндекс не вернул последнюю волну".to_string())
}

/// Следующая пачка волны; `queue` — уже показанные треки.
pub fn wave_more(session: &str, queue: &[String], token: &str) -> Result<Vec<Track>, String> {
    let body = json!({ "queue": queue, "allowExplicit": true }).to_string();
    let v = post(&format!("rotor/session/{session}/tracks"), "application/json", body, token)?;
    Ok(parse_sequence(result(&v)))
}

/// Время в UTC, как у toISOString в оригинале.
fn timestamp(unix_ms: u64) -> String {
    let (secs, ms) = (unix_ms / 1000, unix_ms % 1000);
    // Дни от 1970 в дату: алгоритм civil_from_days.
    let z = (secs / 86400) as i64 + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    let rest = secs % 86400;
    format!("{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{ms:03}Z", rest / 3600, rest / 60 % 60, rest % 60)
}

fn now() -> String {
    timestamp(SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64))
}

/// Что волна узнаёт о вкусе: запуск, начало, конец, пропуск, лайк.
pub fn wave_feedback(session: &str, body: &Value, token: &str) -> Result<(), String> {
    post(&format!("rotor/session/{session}/feedback/"), "application/json", body.to_string(), token).map(|_| ())
}

/// Отложенные без сети отзывы пачкой, как у оригинала: по каждой сессии волны её затравки и отзывы.
pub fn wave_feedbacks(sessions: &[(String, Vec<String>, Vec<Value>)], token: &str) -> Result<(), String> {
    let sessions: Vec<Value> = sessions.iter().map(|(session, seeds, feedbacks)| json!({"sessionId": session, "seeds": seeds, "feedbacks": feedbacks})).collect();
    post("rotor/sessions/feedbacks/", "application/json", json!({ "sessions": sessions }).to_string(), token).map(|_| ())
}

/// Отзыв волне с временем, когда он случился: отложенный уйдёт позже с тем же временем.
pub fn feedback_body(kind: &str, track: Option<&Track>, played: Option<f32>) -> Value {
    let mut event = json!({ "type": kind, "timestamp": now() });
    let mut body = json!({ "from": FROM });
    match track {
        Some(track) => {
            event["trackId"] = json!(track.full_id());
            if let Some(batch) = &track.batch {
                body["batchId"] = json!(batch);
            }
            if let Some(played) = played {
                event["totalPlayedSeconds"] = json!(played);
            }
        }
        None => event["from"] = json!(FROM),
    }
    body["event"] = event;
    body
}

/// Одно прослушивание трека для отчёта `plays`: по ним Яндекс ведёт историю и подбирает
/// рекомендации. Поля те же, что шлёт официальный клиент.
#[derive(Clone, Debug)]
pub struct Listen {
    pub id: String,
    pub track: String,
    pub album: Option<String>,
    pub length: f32,
    pub from: String,
    pub context: &'static str,
    pub context_item: Option<String>,
    pub playlist: Option<String>,
    /// Сессия волны и пачка, из которой пришёл трек.
    pub radio: Option<(String, Option<String>)>,
    added: String,
    pub started: Option<String>,
    pub restored: bool,
    pub repeated: bool,
    pub seek: bool,
    pub pause: bool,
    /// Сколько секунд трек действительно звучал, без пауз и перемоток.
    pub played: f32,
}

impl Listen {
    pub fn new(track: &Track, from: String, context: &'static str, context_item: Option<String>) -> Self {
        let secs = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()) + 1;
        Self {
            id: random_id(),
            track: track.id.clone(),
            album: track.album.clone(),
            length: track.duration.as_secs_f32(),
            from,
            context,
            context_item,
            playlist: None,
            radio: None,
            added: format!("{}-{secs}", random_bits() % 10_u64.pow(16)),
            started: None,
            restored: false,
            repeated: false,
            seek: false,
            pause: false,
            played: 0.0,
        }
    }

    /// Запись отчёта. Первая уходит при запуске, без прослушанного времени и причины.
    pub fn report(&self, position: f32, reason: Option<&str>, first: bool) -> Value {
        let round = |value: f32| (value * 1000.0).round() / 1000.0;
        // Почти до конца — значит до конца: так же округляет официальный клиент.
        let snap = |value: f32| if (self.length - value).abs() < 0.5 { self.length } else { value };
        let (played, end) = if first { (0.0, 0.0) } else { (snap(self.played), snap(position)) };
        let mut play = json!({
            "playId": self.id,
            "from": self.from,
            "totalPlayedSeconds": round(played),
            "endPositionSeconds": round(end),
            "trackLengthSeconds": round(self.length),
            "timestamp": now(),
            "context": self.context,
            "contextItem": self.context_item,
            "addTracksToPlayerTime": self.added,
            "fromCache": false,
            "isRestored": self.restored,
            "audioAuto": "none",
            "audioOutputName": "Динамик",
            "audioOutputType": "Speaker",
            "trackId": self.track,
            "seek": self.seek,
            "pause": self.pause,
            "isRepeated": self.repeated,
            "isLivePlayableIndex": self.radio.is_some(),
        });
        if let Some(album) = &self.album {
            play["albumId"] = json!(album);
        }
        if let Some(playlist) = &self.playlist {
            play["playlistId"] = json!(playlist);
        }
        if let Some((session, batch)) = &self.radio {
            play["radioSessionId"] = json!(session);
            if let Some(batch) = batch {
                play["batchId"] = json!(batch);
            }
        }
        if let Some(started) = &self.started {
            play["startTimestamp"] = json!(started);
        }
        if !first {
            play["maxPlayerStage"] = json!("play");
        }
        if let Some(reason) = reason {
            play["changeReason"] = json!(reason);
        }
        play
    }
}

/// Случайные 64 бита: ключи `RandomState` каждый раз новые.
fn random_bits() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u128(SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos()));
    hasher.finish()
}

/// Случайный UUID версии 4.
pub fn random_id() -> String {
    let (a, b) = (random_bits(), random_bits());
    format!("{:08x}-{:04x}-{:04x}-{:04x}-{:012x}", a >> 32, (a >> 16) & 0xffff, (a & 0x0fff) | 0x4000, ((b >> 48) & 0x3fff) | 0x8000, b & 0xffff_ffff_ffff)
}

pub fn now_stamp() -> String {
    now()
}

/// Можно ли сейчас слушать треки: номер трека и ответ.
/// Сырой ответ на запрос чтения: для проверки, что отдаёт сервер.
/// Отладочный POST с телом JSON: только для `--smoke-get post:…`.
pub fn probe_post(path: &str, body: &str, token: &str) -> Result<Value, String> {
    post(path, "application/json", body.to_string(), token)
}

/// Проба чужого адреса Яндекса со входом в Музыку: так видно, что отдаёт видеоплеер.
pub fn probe_url(url: &str, token: &str) -> Result<Value, String> {
    let resp = agent().get(url).header("Authorization", &format!("OAuth {token}")).config().http_status_as_error(false).build().call().map_err(|e| e.to_string())?;
    let status = resp.status().as_u16();
    let body = resp.into_body().read_to_string().map_err(|e| e.to_string())?;
    Ok(serde_json::from_str(&body).unwrap_or_else(|_| json!({"status": status, "body": body.chars().take(3000).collect::<String>()})))
}

pub fn probe(path: &str, query: &[(&str, &str)], token: &str) -> Result<Value, String> {
    fetch(path, query, token)
}

/// Что оригинал вставляет после трека (`after-track`): спрашивает он только рекламу.
pub fn after_track(from: &str, types: &str, prev: &str, next: &str, token: &str) -> Result<Value, String> {
    get("after-track", &[("from", from), ("types", types), ("prevTrackId", prev), ("nextTrackId", next)], token)
}

pub fn availability(ids: &[String], token: &str) -> Result<Vec<(String, bool)>, String> {
    let mut found = Vec::new();
    let mut remote_ids = Vec::new();
    for id in ids {
        if crate::uncensor::file(id).is_some() {
            found.push((id.clone(), true));
        } else if !crate::uncensor::is_synthetic_track_id(id) {
            remote_ids.push(id.as_str());
        }
    }
    for part in remote_ids.chunks(100) {
        let v = post(&format!("availability/tracks?trackIds={}", part.join("%2C")), "application/json", String::new(), token)?;
        found.extend(v["result"]["availabilities"].as_array().into_iter().flatten().filter_map(|item| Some((id_text(&item["trackId"])?, item["available"].as_bool()?))));
    }
    Ok(found)
}

/// Отправляет отчёты о прослушивании.
/// Ошибка из-за сети, а не из-за Яндекса: запрос просто не дошёл.
pub fn network_error(error: &str) -> bool {
    ["Не удалось связаться с Яндексом", "Не удалось получить файл трека", "Не удалось загрузить текст"].iter().any(|prefix| error.starts_with(prefix))
}

pub fn plays(reports: Vec<Value>, token: &str) -> Result<(), String> {
    let filtered: Vec<Value> = reports
        .into_iter()
        .filter(|report| {
            !report["trackId"]
                .as_str()
                .is_some_and(crate::uncensor::is_synthetic_track_id)
        })
        .collect();
    if filtered.is_empty() {
        return Ok(());
    }
    let client_now = now().replace(':', "%3A");
    post(&format!("plays?clientNow={client_now}"), "application/json", json!({ "plays": filtered }).to_string(), token).map(|_| ())
}

/// Текст песни. У синхронного у каждой строки есть время.
#[derive(Clone, Debug, PartialEq)]
pub struct Lyrics {
    pub lines: Vec<(Option<f32>, String)>,
    pub authors: Vec<String>,
    /// Что нужно для отчёта о просмотре текста.
    pub view: Option<LyricView>,
    /// Откуда текст: «Яндекс Музыка», «LRCLIB» или «NetEase».
    pub source: &'static str,
}

/// Пауза без слов, после которой вместо пустоты показываются точки, как у Tune Client.
pub const LYRICS_GAP: f32 = 4.0;

/// Номера текста у Яндекса и правообладателя: с ними уходит отчёт о просмотре.
#[derive(Clone, Debug, PartialEq)]
pub struct LyricView {
    pub lyric: String,
    pub external: String,
    pub major: String,
    pub format: &'static str,
}

/// Текст посмотрели: так Яндекс считает просмотры для правообладателя, как в оригинале.
pub fn lyric_view(track: &str, album: Option<&str>, view: &LyricView, token: &str) -> Result<(), String> {
    let mut item = json!({"id": random_id(), "trackId": track, "majorId": view.major, "lyricId": view.lyric, "externalLyricId": view.external, "lyricFormat": view.format});
    if let Some(album) = album {
        item["albumId"] = json!(album);
    }
    post("lyric-views", "application/json", json!({"lyricViews": [item]}).to_string(), token).map(|_| ())
}

fn parse_lyric_view(v: &Value, format: &'static str) -> Option<LyricView> {
    Some(LyricView { lyric: id_text(&v["lyricId"])?, external: id_text(&v["externalLyricId"])?, major: id_text(&v["major"]["id"])?, format })
}

impl Lyrics {
    pub fn synced(&self) -> bool {
        self.lines.iter().any(|(time, _)| time.is_some())
    }

    /// Строка, которая звучит в момент `position`.
    pub fn line_at(&self, position: f32) -> Option<usize> {
        self.lines.iter().rposition(|(time, _)| time.is_some_and(|time| time <= position))
    }
}

/// Строка LRC: `[01:23.45] текст`. Без метки времени остаётся обычным текстом. Пустая строка
/// со временем — пауза: заметная (от `LYRICS_GAP`) остаётся строкой без слов, на её месте
/// точки. Такая же пауза добавляется перед первой строкой, если петь начинают не сразу.
pub fn parse_lrc(text: &str) -> Vec<(Option<f32>, String)> {
    let lines = parse_lrc_lines(text);
    let mut out: Vec<(Option<f32>, String)> = Vec::new();
    for (index, (time, words)) in lines.iter().enumerate() {
        if words.is_empty() {
            let next = lines[index + 1..].iter().find_map(|(time, words)| time.filter(|_| !words.is_empty()));
            let long = matches!((time, next), (Some(time), Some(next)) if next - time >= LYRICS_GAP);
            if !long || out.last().is_some_and(|(_, words)| words.is_empty()) {
                continue;
            }
        }
        out.push((*time, words.clone()));
    }
    if out.first().is_some_and(|(time, words)| time.is_some_and(|time| time >= LYRICS_GAP) && !words.is_empty()) {
        out.insert(0, (Some(0.0), String::new()));
    }
    out
}

fn parse_lrc_lines(text: &str) -> Vec<(Option<f32>, String)> {
    text.lines()
        .filter_map(|line| {
            let line = line.trim();
            let timed = line.strip_prefix('[').and_then(|rest| rest.split_once(']')).and_then(|(stamp, words)| {
                let (minutes, seconds) = stamp.split_once(':')?;
                Some((minutes.parse::<f32>().ok()? * 60.0 + seconds.parse::<f32>().ok()?, words.trim()))
            });
            match timed {
                Some((time, words)) => Some((Some(time), words.to_string())),
                None if line.is_empty() => None,
                None => Some((None, line.to_string())),
            }
        })
        .collect()
}

fn lyrics_in(id: &str, format: &'static str, token: &str) -> Result<Option<Lyrics>, String> {
    let ts = SystemTime::now().duration_since(UNIX_EPOCH).map_err(|e| e.to_string())?.as_secs().to_string();
    // Текст подписывается целиком, в отличие от запроса файла.
    let signature = sign_full(&format!("{id}{ts}"));
    let v = match get(&format!("tracks/{id}/lyrics"), &[("format", format), ("timeStamp", &ts), ("sign", &signature)], token) {
        // Так Яндекс отвечает, когда текста в этом виде просто нет.
        Err(e) if e.starts_with("Яндекс ответил 404") => return Ok(None),
        other => other?,
    };
    let v = result(&v);
    let Some(url) = v["downloadUrl"].as_str() else { return Ok(None) };
    let text = agent().get(url).call().map_err(|e| format!("Не удалось загрузить текст: {e}"))?.into_body().read_to_string().map_err(|e| e.to_string())?;
    let authors = v["writers"].as_array().into_iter().flatten().filter_map(|a| a.as_str().map(str::to_string)).collect();
    Ok(Some(Lyrics { lines: parse_lrc(&text), authors, view: parse_lyric_view(v, format), source: "Яндекс Музыка" }).filter(|lyrics| lyrics.lines.iter().any(|(_, words)| !words.is_empty())))
}

/// Сначала синхронный текст, потом обычный. У многих треков есть только один из них.
pub fn lyrics(id: &str, token: &str) -> Result<Option<Lyrics>, String> {
    if crate::uncensor::is_synthetic_track_id(id) {
        return Ok(None);
    }
    match lyrics_in(id, "LRC", token)? {
        Some(found) => Ok(Some(found)),
        None => lyrics_in(id, "TEXT", token),
    }
}

fn sign_full(data: &str) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(SIGN_KEY).expect("ключ HMAC любой длины");
    mac.update(data.as_bytes());
    base64::engine::general_purpose::STANDARD.encode(mac.finalize().into_bytes())
}

fn sign(data: &str) -> String {
    let mut s = sign_full(data);
    // Как в оригинале: подпись без последнего символа.
    s.pop();
    s
}

pub fn file_info(track_id: &str, quality: &str, token: &str) -> Result<FileInfo, String> {
    // Без цензуры: файл из списка FckCensor вместо файла Яндекса. Формат узнаётся по самому
    // файлу: в списке бывают и m4a под видом mp3.
    if let Some((url, codec)) = crate::uncensor::file(track_id).filter(|_| quality != "smart_preview") {
        return Ok(FileInfo { url, key: None, codec, bitrate: 0, quality: quality.to_string() });
    }
    let ts = SystemTime::now().duration_since(UNIX_EPOCH).map_err(|e| e.to_string())?.as_secs().to_string();
    // HE-AAC просим только в MP4: его кадры декодирует декодер Windows (см. `heaac`).
    let codecs: Vec<&str> = CODECS.iter().copied().filter(|codec| *codec != "he-aac").collect();
    let signature = sign(&format!("{ts}{track_id}{quality}{}{TRANSPORT}", codecs.concat()));
    let codecs = codecs.join(",");
    let v = get(
        "get-file-info",
        &[("ts", &ts), ("trackId", track_id), ("quality", quality), ("codecs", &codecs), ("transports", TRANSPORT), ("sign", &signature)],
        token,
    )?;
    let info = if v["result"].is_object() { &v["result"]["downloadInfo"] } else { &v["downloadInfo"] };
    let url = info["url"].as_str().or(info["urls"][0].as_str()).ok_or("Яндекс не дал файл трека")?;
    Ok(FileInfo {
        url: url.to_string(),
        key: info["key"].as_str().filter(|k| !k.is_empty()).map(str::to_string),
        codec: info["codec"].as_str().unwrap_or("mp3").to_string(),
        bitrate: info["bitrate"].as_u64().unwrap_or(0),
        quality: info["quality"].as_str().unwrap_or(quality).to_string(),
    })
}

/// Концерт из ленты, со страницы исполнителя или своей страницы.
#[derive(Clone, Debug, PartialEq)]
pub struct Concert {
    pub id: String,
    pub title: String,
    pub city: String,
    pub place: String,
    /// Как прислал Яндекс: `2026-11-29T19:00:00+03:00`, время местное для площадки.
    pub datetime: String,
    pub cover: Option<String>,
    pub rating: String,
    /// `concert`, `festival`, `musical`, `tribute` или что-то своё.
    pub kind: String,
    /// «от 13 000 ₽».
    pub price: Option<String>,
    /// Сеанс Афиши: по нему продаются билеты.
    pub session: Option<String>,
}

impl Concert {
    /// Число и месяц для значка даты: «29» и «нояб».
    pub fn day_month(&self) -> Option<(u32, &'static str)> {
        const SHORT: [&str; 12] = ["янв", "февр", "март", "апр", "мая", "июня", "июля", "авг", "сент", "окт", "нояб", "дек"];
        let month: usize = self.datetime.get(5..7)?.parse().ok()?;
        Some((self.datetime.get(8..10)?.parse().ok()?, SHORT.get(month.checked_sub(1)?)?))
    }

    /// «29 ноября, сб, 19:00».
    pub fn when(&self) -> String {
        const MONTHS: [&str; 12] = ["января", "февраля", "марта", "апреля", "мая", "июня", "июля", "августа", "сентября", "октября", "ноября", "декабря"];
        const DAYS: [&str; 7] = ["пн", "вт", "ср", "чт", "пт", "сб", "вс"];
        let parts = || -> Option<String> {
            let (year, month, day): (i32, usize, u32) = (self.datetime.get(0..4)?.parse().ok()?, self.datetime.get(5..7)?.parse().ok()?, self.datetime.get(8..10)?.parse().ok()?);
            let time = self.datetime.get(11..16)?;
            let weekday = DAYS[weekday(year, month as u32, day)];
            Some(format!("{day} {}, {weekday}, {time}", MONTHS.get(month.checked_sub(1)?)?))
        };
        parts().unwrap_or_default()
    }

    /// «Москва · Duplex (Королёв)».
    pub fn where_(&self) -> String {
        [self.city.as_str(), self.place.as_str()].into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" · ")
    }

    /// «Концерт», «Фестиваль», как подписывает оригинал.
    pub fn kind_name(&self) -> String {
        match self.kind.as_str() {
            "festival" => "Фестиваль".to_string(),
            "musical" => "Мюзикл".to_string(),
            "tribute" => "Трибьют".to_string(),
            "" | "concert" | "unspecified" => "Концерт".to_string(),
            other => other.to_string(),
        }
    }

    /// Страница Афиши с билетами — та же, что оригинал открывает у себя в окне.
    pub fn tickets_url(&self) -> Option<String> {
        self.session.as_ref().map(|session| format!("https://widget.afisha.yandex.ru/w/sessions/{session}?clientKey={AFISHA_CLIENT}"))
    }
}

/// Ключ Афиши у оригинала для Windows.
const AFISHA_CLIENT: &str = "0d8ab1a6-1667-42cb-a98f-2fe7eff4b137";

/// День недели от понедельника (0) до воскресенья (6).
fn weekday(year: i32, month: u32, day: u32) -> usize {
    // Сакамото: 0 — воскресенье.
    const T: [i32; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    let y = if month < 3 { year - 1 } else { year };
    let sunday_first = (y + y / 4 - y / 100 + y / 400 + T[(month as usize - 1) % 12] + day as i32).rem_euclid(7);
    ((sunday_first + 6) % 7) as usize
}

/// «13 000».
fn thousands(value: u64) -> String {
    let digits = value.to_string();
    let mut out = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            out.push('\u{a0}');
        }
        out.push(digit);
    }
    out
}

/// Концерт — объект `{concert, minPrice}`, как в ленте и у исполнителя.
fn parse_concert(v: &Value) -> Option<Concert> {
    let c = &v["concert"];
    let price = &v["minPrice"];
    Some(Concert {
        id: c["id"].as_str()?.to_string(),
        title: c["concertTitle"].as_str().unwrap_or_default().to_string(),
        city: c["city"].as_str().unwrap_or_default().to_string(),
        place: c["place"].as_str().unwrap_or_default().to_string(),
        datetime: c["datetime"].as_str().unwrap_or_default().to_string(),
        cover: c["cover"]["uri"].as_str().map(|uri| uri.trim_start_matches("https://").to_string()),
        rating: c["contentRating"].as_str().unwrap_or_default().to_string(),
        kind: c["eventInfo"]["type"].as_str().unwrap_or_default().to_string(),
        price: price["value"].as_u64().map(|value| format!("от {} {}", thousands(value), price["currencySymbol"].as_str().unwrap_or("₽"))),
        session: c["dataSessionId"].as_str().filter(|s| !s.is_empty()).map(str::to_string),
    })
}

fn locations_query(location: Option<u64>) -> Vec<(&'static str, String)> {
    location.map(|id| ("locations", id.to_string())).into_iter().collect()
}

/// Лента концертов: без города — «рядом», как решит Яндекс.
pub fn concerts_feed(location: Option<u64>, token: &str) -> Result<Vec<Concert>, String> {
    let query = locations_query(location);
    let query: Vec<(&str, &str)> = query.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let v = get("concerts/feed", &query, token)?;
    Ok(result(&v)["items"].as_array().into_iter().flatten().filter(|item| item["type"].as_str() == Some("concert_item")).filter_map(|item| parse_concert(&item["data"])).collect())
}

/// Сколько первых концертов ленты — «Топ для вас» (`concerts/tab-config`).
pub fn concerts_top(token: &str) -> usize {
    get("concerts/tab-config", &[], token).ok().and_then(|v| result(&v)["config"]["top"]["limit"].as_u64()).map_or(5, |limit| limit as usize)
}

/// Города с концертами: номер и название.
pub fn concert_cities(token: &str) -> Result<Vec<(u64, String)>, String> {
    let v = get("concerts/locations", &[], token)?;
    Ok(result(&v)["locations"].as_array().into_iter().flatten().filter_map(|city| Some((city["id"].as_u64()?, city["name"].as_str()?.to_string()))).collect())
}

/// Площадка: адрес, метро с цветом линии и карта.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Venue {
    pub address: String,
    pub metro: Vec<(String, Option<String>)>,
    /// Картинка карты: `%%` — размер, «650,300».
    pub map_image: Option<String>,
    pub map_url: Option<String>,
}

/// Страница концерта.
#[derive(Clone, Debug)]
pub struct ConcertPage {
    pub concert: Concert,
    pub covers: Vec<String>,
    pub about: String,
    pub about_source: String,
    pub artist: Option<String>,
    pub venue: Venue,
    /// Другие концерты исполнителя.
    pub others: Vec<Concert>,
    /// Популярные треки исполнителя.
    pub tracks: Vec<Track>,
    pub artist_name: String,
}

pub fn concert_page(id: &str, location: Option<u64>, token: &str) -> Result<ConcertPage, String> {
    let v = get(&format!("concerts/{id}/info"), &[], token).map_err(|e| if e.contains("404") { NOT_FOUND.to_string() } else { e })?;
    let info = result(&v);
    let concert = parse_concert(info).ok_or_else(|| NOT_FOUND.to_string())?;
    let artist = id_text(&info["leadArtistId"]);
    let mut page = ConcertPage {
        concert,
        covers: info["covers"].as_array().into_iter().flatten().filter_map(|cover| cover["uri"].as_str().map(|uri| uri.trim_start_matches("https://").to_string())).collect(),
        about: info["description"]["text"].as_str().unwrap_or_default().to_string(),
        about_source: info["description"]["source"].as_str().unwrap_or_default().to_string(),
        artist: artist.clone(),
        venue: Venue::default(),
        others: Vec::new(),
        tracks: Vec::new(),
        artist_name: String::new(),
    };
    // Площадка и исполнитель — дополнение: без них страница всё равно откроется.
    if let Ok(v) = get(&format!("concerts/{id}/blocks/place"), &[], token) {
        page.venue = parse_venue(result(&v));
    }
    if let Some(artist) = artist {
        page.others = artist_concerts(&artist, location, token).unwrap_or_default().into_iter().filter(|other| other.id != id).collect();
        if let Ok(v) = get(&format!("artists/{artist}/brief-info"), &[], token) {
            if let Some(found) = parse_artist(result(&v)) {
                page.artist_name = found.name;
                page.tracks = found.popular;
            }
        }
    }
    Ok(page)
}

fn parse_venue(v: &Value) -> Venue {
    Venue {
        address: v["address"].as_str().unwrap_or_default().to_string(),
        metro: v["metroStations"].as_array().into_iter().flatten().filter_map(|station| Some((station["title"].as_str()?.to_string(), station["line-color"].as_str().map(str::to_string)))).collect(),
        map_image: v["map"]["imageUrl"].as_str().filter(|url| url.starts_with("https://")).map(str::to_string),
        map_url: v["map"]["url"].as_str().filter(|url| url.starts_with("https://")).map(str::to_string),
    }
}

/// Концерты исполнителя. Нет концертов — Яндекс отвечает 404, это пустой список.
pub fn artist_concerts(artist: &str, location: Option<u64>, token: &str) -> Result<Vec<Concert>, String> {
    let query = locations_query(location);
    let query: Vec<(&str, &str)> = query.iter().map(|(k, v)| (*k, v.as_str())).collect();
    match get(&format!("artists/{artist}/blocks/artist-concerts"), &query, token) {
        Ok(v) => Ok(result(&v)["concerts"].as_array().into_iter().flatten().filter_map(parse_concert).collect()),
        Err(e) if e.contains("404") => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

/// Важное сообщение Плюса над страницей: текст, надпись кнопки и куда она ведёт.
#[derive(Clone, Debug, PartialEq)]
pub struct RedAlert {
    pub text: String,
    pub button: String,
    pub href: String,
}

/// Оригинал показывает только `music-grace` — подписка не продлилась, идёт льготный период.
pub fn red_alert(token: &str) -> Result<Option<RedAlert>, String> {
    // Для проверки вида: своё сообщение вместо ответа Яндекса.
    if let Ok(text) = std::env::var("TUNE_RED_ALERT") {
        return Ok(Some(RedAlert { text, button: "Продлить".to_string(), href: "https://plus.yandex.ru/".to_string() }));
    }
    let v = get("proxy/plus-red-alert/v1/alerts", &[("service", "music"), ("client", "music-web"), ("platform", "web"), ("language", "ru")], token)?;
    Ok(parse_red_alert(result(&v)))
}

fn parse_red_alert(v: &Value) -> Option<RedAlert> {
    let alert = v["alerts"].as_array()?.iter().find(|alert| alert["id"].as_str() == Some("music-grace"))?;
    Some(RedAlert {
        text: alert["texts"]["bar-text"].as_str()?.to_string(),
        button: alert["texts"]["bar-button-text"].as_str().unwrap_or("Подробнее").to_string(),
        href: alert["clickUrl"].as_str().filter(|url| url.starts_with("https://")).unwrap_or(PLUS_PAGE).to_string(),
    })
}

const PLUS_PAGE: &str = "https://plus.yandex.ru/";

/// Обложка нужного размера, например 100x100. Нет сети — останется заглушка.
pub fn cover(uri: &str, size: &str) -> Option<Vec<u8>> {
    // Своя обложка из окна подмены лежит на диске.
    if let Some(path) = uri.strip_prefix(crate::uncensor::LOCAL) {
        return std::fs::read(path).ok();
    }
    let url = format!("https://{}", uri.trim_start_matches("https://").replace("%%", size));
    let resp = agent().get(url).call().ok()?;
    if resp.status().as_u16() != 200 {
        return None;
    }
    resp.into_body().read_to_vec().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vibe_rooms_parse() {
        let v = json!({"id": "r1", "owner": {"uid": 1, "name": "Егор"}, "members": [{"uid": 1, "name": "Егор"}, {"uid": 2, "name": "Аня", "status": "ACTIVE"}], "status": "ENABLED", "wave": {"name": "Моя волна на двоих", "seeds": ["multivibe:r1"]}});
        let room = parse_vibe_room(&v).unwrap();
        assert_eq!((room.members.clone(), room.seeds.clone(), room.enabled()), (vec!["Аня".to_string()], vec!["multivibe:r1".to_string()], true));
        assert_eq!(room.link(), "https://music.yandex.ru/multivibe/r1");
        let draft = parse_vibe_room(&json!({"id": "r2", "owner": {"name": "Егор"}, "members": [], "status": "DRAFT"})).unwrap();
        assert!(draft.draft() && draft.seeds.is_empty() && draft.name == "Моя волна на двоих");
        assert_eq!(parse_link("https://music.yandex.ru/multivibe/abc"), Some(Link::VibeRoom("abc".to_string())));
        assert_eq!(room_error("Яндекс ответил 400: ROOM_LIMIT_EXCEEDED".to_string()), ROOM_LIMIT);
    }

    #[test]
    fn wheel_items() {
        let wave = json!({"type": "WAVE", "id": "mood:sad", "data": {"agent": {"cover": {"color": "#00B2CC", "uri": "avatars/x/%%"}}, "wave": {"description": "Моя волна по настроению", "name": "Прожить эту грусть", "seeds": ["mood:sad"]}}});
        let item = parse_wheel_item(&wave).unwrap();
        assert_eq!((item.action.clone(), item.title.as_str(), item.color.as_deref()), (WheelAction::Wave(vec!["mood:sad".into()]), "Прожить эту грусть", Some("#00B2CC")));
        let album = json!({"type": "ALBUM", "id": 44474459, "data": {"album": {"id": 44474459, "title": "planett", "cover": {"uri": "a/%%"}}, "artists": [{"id": 1, "name": "brokendaddy?"}]}});
        assert_eq!(parse_wheel_item(&album).unwrap().action, WheelAction::Album("44474459".into()));
        assert!(parse_wheel_item(&json!({"type": "PROMO_LINK", "id": "other", "data": {"title": "Ещё"}})).is_none());
        let two = json!({"type": "PROMO_LINK", "id": "waveForTwo", "data": {"title": "Моя волна на двоих", "cover": {"uri": "a/orig"}, "action": {"weblink": "/collection/multivibes"}}});
        assert_eq!(parse_wheel_item(&two).unwrap().action, WheelAction::WaveForTwo);
        let feedback = wheel_feedback("w", "CLICK", &item, 2);
        assert_eq!((feedback["item"]["type"].as_str(), feedback["position"].as_u64()), (Some("WAVE"), Some(2)));
    }

    #[test]
    fn word_cards() {
        let v = json!([
            {"id": "5", "type": "track", "cards": [{"card": {"id": "fact:1", "text": " Факт ", "bigCardIds": ["big:1"]}, "feedbackState": "like"}]},
            {"id": "6", "type": "track", "cards": []},
        ]);
        let cards = parse_word_cards(&v);
        assert_eq!(cards, vec![("5".to_string(), WordCard { id: "fact:1".into(), text: "Факт".into(), big: Some("big:1".into()), feedback: "like".into() })]);
        let big = parse_word_big(&json!({"id": "big:1", "text": "Долго", "actions": [{"title": "Обсудить с Алисой AI", "url": "https://alice.yandex.ru/"}]})).unwrap();
        assert_eq!(big.action, Some(("Обсудить с Алисой AI".to_string(), "https://alice.yandex.ru/".to_string())));
    }

    #[test]
    fn accepted_seeds() {
        let v = json!({"acceptedSeeds": [{"tag": "onyourwave", "type": "user", "value": "onyourwave"}, {"type": "artist", "value": "3121"}]});
        assert_eq!(wave_seeds(&v), ["user:onyourwave", "artist:3121"]);
    }

    #[test]
    fn trailer_snippets() {
        let v = json!({"title": "Трейлер альбома", "tracks": [{"id": 1, "title": "А", "durationMs": 200000, "smartPreviewParams": {"durationMs": 12300, "fade": {"inStart": 0.0, "inStop": 1.3, "outStart": 11.0, "outStop": 12.3}}}, {"id": 2, "title": "Б"}]});
        let (title, tracks) = parse_trailer(&v).unwrap();
        assert_eq!((title.as_str(), tracks.len(), tracks[0].duration, tracks[0].smart_preview), ("Трейлер альбома", 1, Duration::from_millis(12300), true));
        assert_eq!(tracks[0].fade.map(|fade| fade.out_start), Some(11.0));
        assert!(parse_trailer(&json!({})).is_none());
    }

    #[test]
    fn playlist_updated() {
        let made = parse_updated(&json!({"modified": "2026-11-03T05:00:00+00:00", "madeForUser": {"caseForms": {"genitive": "Егора"}}})).unwrap();
        assert_eq!((made.date.as_str(), made.by), ("2026-11-03", UpdatedBy::MadeFor("Егора".to_string())));
        let own = parse_updated(&json!({"modified": "2026-10-01T05:00:00+00:00", "owner": {"name": "Аня", "sex": "female"}})).unwrap();
        assert_eq!(own.by, UpdatedBy::Owner { name: "Аня".to_string(), female: true });
        assert!(parse_updated(&json!({})).is_none());
    }

    #[test]
    fn top_artists_parse() {
        let v = serde_json::json!({"artists": [{"artist": {"id": 5, "name": "Дора"}, "listenTimeSeconds": 13476, "top": {"position": 4, "progress": "up"}}]});
        let top = parse_top_artists(&v);
        assert_eq!((top[0].title.as_str(), top[0].subtitle.as_str()), ("Дора", "4 место · 3 ч"));
    }

    #[test]
    fn liked_ids_parse() {
        let v = serde_json::json!({"library": {"revision": 5, "tracks": [{"id": "1", "albumId": "2"}, {"id": 3}]}});
        assert_eq!(parse_liked_ids(&v), vec!["1".to_string(), "3".to_string()]);
    }

    #[test]
    fn full_likes_include_hidden_ids_and_accept_empty_lists() {
        let value = json!({"values":{"likedTracks":{"values":{"liked":[
            {"trackId":"110945084"},{"trackId":110945084},{"trackId":"ugc-1"}
        ]}}}});
        assert_eq!(parse_full_liked_ids(&value).unwrap(), vec!["110945084", "ugc-1"]);
        assert!(parse_full_liked_ids(&json!({"values":{"likedTracks":{"values":{"liked":[]}}}})).unwrap().is_empty());
        assert!(parse_full_liked_ids(&json!({})).is_err());
    }

    #[test]
    fn concert_reads_like_original() {
        let v = serde_json::json!({"concert": {"id": "c1", "concertTitle": "madk1d", "city": "Москва", "place": "Duplex", "datetime": "2026-11-29T19:00:00+03:00", "dataSessionId": "S1", "cover": {"uri": "https://avatars.mds.yandex.net/get-afishanew/1/2/%%"}, "contentRating": "16+", "eventInfo": {"type": "festival"}}, "minPrice": {"value": 13000, "currency": "RUB", "currencySymbol": "₽"}});
        let concert = parse_concert(&v).unwrap();
        assert_eq!(concert.price.as_deref(), Some("от 13\u{a0}000 ₽"));
        assert_eq!(concert.when(), "29 ноября, вс, 19:00");
        assert_eq!(concert.day_month(), Some((29, "нояб")));
        assert_eq!((concert.where_(), concert.kind_name()), ("Москва · Duplex".to_string(), "Фестиваль".to_string()));
        assert_eq!(concert.cover.as_deref(), Some("avatars.mds.yandex.net/get-afishanew/1/2/%%"));
        assert_eq!(concert.tickets_url().unwrap(), format!("https://widget.afisha.yandex.ru/w/sessions/S1?clientKey={AFISHA_CLIENT}"));
        assert_eq!(thousands(950), "950");
        let venue = parse_venue(&serde_json::json!({"address": "ул. 1", "metroStations": [{"title": "ЗИЛ", "line-color": "#ff4c4c"}], "map": {"imageUrl": "https://static-maps.yandex.ru/1.x/?size=%%", "url": "https://maps.yandex.ru/?z=16"}}));
        assert_eq!(venue.metro, vec![("ЗИЛ".to_string(), Some("#ff4c4c".to_string()))]);
    }

    #[test]
    fn red_alert_only_grace() {
        let v = serde_json::json!({"alerts": [{"id": "other", "texts": {"bar-text": "x"}}, {"id": "music-grace", "texts": {"bar-text": "Не получилось продлить Плюс", "bar-button-text": "Оплатить"}, "clickUrl": "https://plus.yandex.ru/pay"}]});
        assert_eq!(parse_red_alert(&v), Some(RedAlert { text: "Не получилось продлить Плюс".to_string(), button: "Оплатить".to_string(), href: "https://plus.yandex.ru/pay".to_string() }));
        assert_eq!(parse_red_alert(&serde_json::json!({"alerts": []})), None);
    }

    #[test]
    fn likes_since_keeps_list() {
        // Так Яндекс отвечает, когда лайки не менялись: список трогать нельзя.
        let same = serde_json::json!({"invocationInfo": {}, "result": "no-updates"});
        assert_eq!(parse_likes_since(&same, 436), Ok(None));
        let odd = serde_json::json!({"invocationInfo": {}, "result": {}});
        assert!(parse_likes_since(&odd, 436).is_err());
        let fresh = serde_json::json!({"result": {"library": {"revision": 437, "tracks": [{"id": "1"}]}}});
        assert_eq!(parse_likes_since(&fresh, 436), Ok(Some((vec!["1".to_string()], 437))));
        let empty = serde_json::json!({"result": {"library": {"revision": 438, "tracks": []}}});
        assert_eq!(parse_likes_since(&empty, 437), Ok(Some((vec![], 438))));
    }

    #[test]
    fn upcoming_release_card() {
        let v = serde_json::json!({"album": {"id": 7, "title": "Скоро"}, "artists": [], "releaseDate": "2026-12-05T00:00:00+03:00"});
        let card = upcoming_card(&v).unwrap();
        assert_eq!((card.id.as_str(), card.subtitle.as_str()), ("7", "Выйдет 5 декабря 2026"));
    }

    #[test]
    fn modal_notice() {
        let v = json!({"description": "Строка\r\nвторая\r\n", "details": {"text": "Подробнее", "url": "https://yandex.ru/legal/"}, "id": "1", "title": "Заголовок", "type": "modal"});
        let modal = parse_modal(&v).unwrap();
        assert_eq!((modal.title.as_str(), modal.description.as_str()), ("Заголовок", "Строка\nвторая"));
        assert_eq!(modal.details, Some(("Подробнее".to_string(), "https://yandex.ru/legal/".to_string())));
    }

    #[test]
    fn disclaimer_titles() {
        let v = serde_json::json!({"foreignAgent": {"reason": "policy", "title": "ИСПОЛНИТЕЛЬ ПРИЗНАН ИНОАГЕНТОМ"}, "empty": {"title": " "}});
        assert_eq!(parse_disclaimer(&v), vec!["ИСПОЛНИТЕЛЬ ПРИЗНАН ИНОАГЕНТОМ".to_string()]);
    }

    #[test]
    fn listen_report_has_official_fields() {
        let track = Track { id: "123".into(), album: Some("45".into()), duration: Duration::from_secs(200), ..Track::default() };
        let mut listen = Listen::new(&track, "desktop-album_screen-default".into(), "album", Some("45".into()));
        assert_eq!(listen.id.len(), 36);
        assert_eq!(&listen.id[14..15], "4");
        let start = listen.report(0.0, None, true);
        assert_eq!(start["totalPlayedSeconds"], 0.0);
        assert!(start.get("maxPlayerStage").is_none() && start.get("changeReason").is_none());
        listen.played = 199.7;
        let end = listen.report(199.8, Some("finish"), false);
        assert_eq!(end["totalPlayedSeconds"], 200.0);
        assert_eq!(end["endPositionSeconds"], 200.0);
        assert_eq!(end["changeReason"], "finish");
        assert_eq!(end["albumId"], "45");
        assert_eq!(end["trackId"], "123");
    }

    #[test]
    fn reads_artist_about_and_release_kind() {
        let v = json!({"description":" Группа. ","links":[{"title":"Сайт","subtitle":"q.com","url":"http://q.com/"},{"title":"Плохая","url":"javascript:alert(1)"}]});
        let (about, links) = parse_about(&v);
        assert_eq!(about, "Группа.");
        assert_eq!(links, vec![ArtistLink { title: "Сайт".into(), subtitle: "q.com".into(), url: "http://q.com/".into() }]);
        assert_eq!(album_subtitle(&json!({"year":2020,"type":"single"})), "2020 · Сингл");
        assert_eq!(album_subtitle(&json!({"year":1975})), "1975");
        assert_eq!(album_subtitle(&json!({})), "Альбом");
    }

    #[test]
    fn reads_album_details() {
        assert_eq!(release_date("2011-01-01T00:00:00+03:00").as_deref(), Some("1 января 2011"));
        assert_eq!(release_date("1977-10-28").as_deref(), Some("28 октября 1977"));
        assert_eq!(release_date("2011-13-01"), None);
        assert_eq!(release_date("2011"), None);
        let v = json!({"id":1,"title":"A","version":" Deluxe ","labels":[{"id":1,"name":"Universal"},"EMI"],"duplicates":[{"id":2,"title":"A","year":1977,"version":"Remaster"},{"id":3,"title":"A","year":1980}]});
        let album = parse_album(&v).unwrap();
        assert_eq!(album.version, "Deluxe");
        assert_eq!(album.labels, vec![(Some("1".to_string()), "Universal".to_string()), (None, "EMI".to_string())]);
        assert_eq!(album.versions.iter().map(|c| c.subtitle.as_str()).collect::<Vec<_>>(), vec!["Remaster", "1980"]);
    }

    #[test]
    fn reads_track_details() {
        let genres = json!([{"id":"allrock","title":"Rock","titles":{"ru":{"title":"Рок"}},"subGenres":[{"id":"rock","title":"Рок-музыка"}]}]);
        let full = json!({"track":{"version":"Remastered 2011","albums":[{"genre":"rock","year":1975}]},"similarTracks":[{"id":5,"title":"T"}]});
        let details = parse_details(&full, &genres, vec![("Исполнитель".into(), "Queen".into())]);
        let facts: Vec<(&str, &str)> = details.facts.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
        assert_eq!(facts, vec![("Жанр", "Рок-музыка"), ("Год", "1975"), ("Издание", "Remastered 2011"), ("Исполнитель", "Queen")]);
        assert_eq!(details.similar.len(), 1);
        assert_eq!(genre_title(&genres, "allrock").as_deref(), Some("Рок"));
        assert!(parse_details(&Value::Null, &Value::Null, Vec::new()).facts.is_empty());
    }

    #[test]
    fn parses_sequence_track_parameters_and_genres() {
        let payload = json!({
            "batchId": "b1",
            "sequence": [{
                "type": "track",
                "trackParameters": { "bpm": 128.0, "hue": 210.0, "energy": 0.74 },
                "track": {
                    "id": 777,
                    "title": "Wave Song",
                    "durationMs": 180000,
                    "artists": [{"id": 10, "name": "Band"}],
                    "albums": [{"id": 20, "title": "Alb", "genre": "rusrock", "year": 2022}]
                }
            }]
        });
        let tracks = parse_sequence(&payload);
        assert_eq!(tracks.len(), 1);
        let t = &tracks[0];
        assert_eq!(t.batch.as_deref(), Some("b1"));
        assert_eq!(t.genres, vec!["rusrock".to_string()]);
        assert_eq!(t.year, Some(2022));
        assert_eq!(
            t.wave_params,
            Some(WaveTrackParams { bpm: 128.0, energy: 0.74, hue: Some(210.0) })
        );
    }

    #[test]
    fn reads_home_blocks_with_tabs() {
        let wave = |title: &str| json!({"title": title, "seeds": [format!("mood:{title}")], "backgroundImageUrl": "bg/%%", "compactImageUrl": "own/%%", "colors": {"average": "#d65c5b"}});
        let v = json!({"waves": [{"title": "топ", "items": [wave("a"), wave("b")]}, {"title": "настроение", "items": [wave("c")]}, {"title": "пусто", "items": []}]});
        let block = parse_home_block("Волны", &v);
        assert_eq!(block.tabs.iter().map(|(t, items)| (t.as_str(), items.len())).collect::<Vec<_>>(), vec![("топ", 2), ("настроение", 1)]);
        assert_eq!(block.items.len(), 2);
        assert!(matches!(&block.items[0], HomeItem::Wave { title, cover, color, .. } if title == "a" && cover.as_deref() == Some("own/%%") && color.as_deref() == Some("#d65c5b")));
        let style = json!({"inStyleTabs": [{"title": "Группа", "items": [{"album": {"id": 7, "title": "Альбом", "year": 2020}}]}]});
        let block = parse_home_block("В стиле", &style);
        assert!(block.tabs.is_empty());
        assert!(matches!(&block.items[0], HomeItem::Album(card) if card.id == "7"));
    }

    #[test]
    fn reads_mixes_and_tag_playlists() {
        let v = json!({"items":[{"type":"mix_card_item","data":{"id":"autumn_playlists","title":"Осенняя","action":{"weblink":"/tag/autumn"},"covers":[{"uri":"c/%%"}]}}]});
        let block = parse_home_block("Миксы", &v);
        assert!(matches!(&block.items[0], HomeItem::Mix { tag, title, cover } if tag == "autumn" && title == "Осенняя" && cover.as_deref() == Some("c/%%")));
        let lists = parse_tag_playlists(&json!([{"uid":103372440,"kind":2620,"title":"Лоу-фай","trackCount":247},{"kind":1}]));
        assert_eq!(lists.len(), 1);
        assert_eq!((lists[0].owner.as_str(), lists[0].kind.as_str(), lists[0].count), ("103372440", "2620", 247));
    }

    #[test]
    fn reads_chart_block() {
        let v = json!({"title":"Чарт","chart":{"uid":414787002,"kind":1076,"title":"Чарт","tracks":[{"chartPosition":{"position":1},"track":{"id":"5","title":"Т","durationMs":1}}]}});
        let block = parse_home_block("Чарт", &v);
        assert_eq!(block.tracks.len(), 1);
        assert!(matches!(&block.items[0], HomeItem::Playlist(list) if list.kind == "1076"));
    }

    #[test]
    fn reads_likes_and_history_block() {
        let v = json!({"favorites":{"count":214,"cover":{"uri":"likes/%%"}},"history":{"subtitleElements":["A","B"],"trackCovers":[{"uri":"h/%%"}]}});
        let block = parse_home_block("", &v);
        assert!(matches!(&block.items[0], HomeItem::Likes { count: 214, cover } if cover.as_deref() == Some("likes/%%")));
        assert!(matches!(&block.items[1], HomeItem::History { subtitle, cover } if subtitle == "A, B" && cover.as_deref() == Some("h/%%")));
        assert!(block.items.iter().all(HomeItem::is_shortcut));
    }

    #[test]
    fn labels_sound() {
        let info = |codec: &str, bitrate| FileInfo { url: String::new(), key: None, codec: codec.to_string(), bitrate, quality: "nq".to_string() };
        assert_eq!(info("aac-mp4", 256).label(), "AAC, 256 кбит/с");
        let sound = info("aac-mp4", 192).sound();
        assert!(sound.below("lossless"));
        assert!(!sound.below("nq"));
        assert!(!sound.below("lq"));
        assert_eq!(info("flac-mp4", 0).label(), "FLAC");
        assert_eq!(codec_name("he-aac-mp4"), "HE-AAC");
    }

    #[test]
    fn pin_reference_matches_its_target() {
        let list = |source, owner: &str, kind: &str| Pin { target: PinTarget::List(Playlist { source, owner: owner.to_string(), kind: kind.to_string(), title: String::new(), count: 0, cover: None }), title: String::new(), subtitle: String::new(), cover: None, round: false, color: None };
        assert!(PinRef::Album("1".into()).matches(&list(Source::Album, "", "1")));
        assert!(!PinRef::Album("1".into()).matches(&list(Source::Artist, "", "1")));
        assert!(PinRef::Playlist("5".into(), "7".into()).matches(&list(Source::Playlist, "5", "7")));
        assert!(!PinRef::Playlist("6".into(), "7".into()).matches(&list(Source::Playlist, "5", "7")));
        assert_eq!(PinRef::Playlist("5".into(), "7".into()).body(), json!({"uid":"5","kind":"7"}));
        let v = json!({"playlist":{"uid":5,"kind":7,"title":"П"}});
        assert_eq!(parse_liked_list(&v).unwrap().owner, "5");
        let v = json!({"owner":{"uid":6},"kind":"8","title":"Р"});
        assert_eq!(parse_liked_list(&v).unwrap().kind, "8");
    }

    #[test]
    fn reads_familiar_tracks() {
        let v = json!({"wave":{"tracks":[{"id":"1","title":"А","durationMs":1000},{"id":"2","title":"Б","durationMs":1000}]},"collection":{}});
        let (collection, wave) = parse_familiar(&v);
        assert_eq!((collection.len(), wave.len(), wave[1].title.as_str()), (0, 2, "Б"));
    }

    #[test]
    fn encodes_titles_and_reads_history() {
        assert_eq!(encode("а b&c"), "%D0%B0%20b%26c");
        let v = json!({"historyTabs":[
            {"date":"2026-11-03","items":[
                {"context":{"type":"wave","data":{"itemId":{"seeds":["user:onyourwave"]}}},"tracks":[{"data":{"itemId":{"trackId":"1"}}},{"data":{"itemId":{"trackId":"2"}}}]},
                {"context":{"type":"playlist","data":{"itemId":{"uid":7,"kind":3},"fullModel":{"playlist":{"title":"Мне нравится"},"tracksCount":5}}},"tracks":[{"data":{"itemId":{"trackId":"5"}}}]}]},
            {"date":"2026-11-02","items":[{"context":{"type":"other"},"tracks":[{"data":{"itemId":{"trackId":"1"}}},{"data":{}},{"data":{"itemId":{"trackId":"3"}}}]}]}]});
        let blocks = parse_history(&v);
        assert_eq!(blocks.len(), 3);
        assert!(matches!(&blocks[0].1, HistoryFrom::Wave { title, seeds } if title == "Моя волна" && seeds == &["user:onyourwave"]));
        assert!(matches!(&blocks[1].1, HistoryFrom::Playlist(list) if list.title == "Мне нравится" && list.owner == "7" && list.kind == "3"));
        assert_eq!((blocks[2].0.as_str(), &blocks[2].1, blocks[2].2.as_slice()), ("2026-11-02", &HistoryFrom::Other, ["1".to_string(), "3".to_string()].as_slice()));
        // Сверх предела старое уходит в остаток, блок на границе делится.
        let (head, rest) = split_history(blocks, 4);
        assert_eq!(head.iter().map(|(_, _, ids)| ids.len()).collect::<Vec<_>>(), [2, 1, 1]);
        assert_eq!((rest.len(), rest[0].0.as_str(), rest[0].2.as_slice()), (1, "2026-11-02", ["3".to_string()].as_slice()));
    }

    #[test]
    fn splits_artists_of_uploaded_tracks() {
        let track = |json: &str| parse_track_artists(&serde_json::from_str(json).unwrap());
        let names = |list: Vec<(String, String)>| list.into_iter().map(|(name, id)| format!("{name}={id}")).collect::<Vec<_>>();
        assert_eq!(names(track(r#"{"trackSource":"UGC","artists":[{"id":"1","name":"А, Б"}]}"#)), ["А=", "Б="]);
        assert_eq!(names(track(r#"{"trackSource":"UGC","artists":[{"name":"А, Б, В"}]}"#)), ["А=", "Б=", "В="]);
        assert_eq!(names(track(r#"{"trackSource":"UGC","artists":[{"id":"1","name":"А"}]}"#)), ["А=1"]);
        assert_eq!(names(track(r#"{"trackSource":"UGC","artists":[{"name":"А"}]}"#)), ["А="]);
        // Обычный исполнитель с запятой в имени остаётся целым.
        assert_eq!(names(track(r#"{"artists":[{"id":5,"name":"Tyler, The Creator"}]}"#)), ["Tyler, The Creator=5"]);
    }

    #[test]
    fn cache_keeps_fresh_answers_only() {
        let now = Instant::now();
        let mut cache = Cache::default();
        cache.put("a".to_string(), json!(1), now);
        assert_eq!(cache.get("a", now + CACHE_TIME / 2), Some(json!(1)));
        assert_eq!(cache.get("a", now + CACHE_TIME), None);
        assert_eq!(cache.get("b", now), None);
        for i in 0..CACHE_SIZE + 5 {
            cache.put(format!("k{i}"), json!(i), now + Duration::from_millis(i as u64));
        }
        assert!(cache.entries.len() <= CACHE_SIZE);
        assert_eq!(cache.get("k0", now + CACHE_TIME / 2), None);
        assert_eq!(html_text("Это подкаст &laquo;Время&raquo; &#8212; о деньгах.<br/><br/><br/>Сезон <b>пятый</b>&nbsp;&amp; финал"), "Это подкаст «Время» — о деньгах.\n\nСезон пятый & финал");
        assert!(!cacheable("music-history") && !cacheable("get-file-info") && cacheable("albums/1/with-tracks"));
    }

    #[test]
    fn pin_key_of_my_wave_is_its_seed() {
        let pin = Pin { target: PinTarget::Wave(vec![MY_WAVE.to_string()]), title: String::new(), subtitle: String::new(), cover: None, round: true, color: None };
        assert_eq!(pin.key(), MY_WAVE);
        assert!(!pin.removable());
    }

    #[test]
    fn pinned_wave_keeps_its_color() {
        let v: Value = serde_json::from_str(r##"{"type":"wave_item","data":{"colors":{"average":"#2AA75B"},"seeds":["user:onyourwave"],"title":"Моя волна"}}"##).unwrap();
        assert_eq!(parse_pin(&v).unwrap().color.as_deref(), Some("#2AA75B"));
    }

    #[test]
    fn pinned_wave_round_trip() {
        let v: Value = serde_json::from_str(r#"{"type":"wave_item","data":{"agent":{"cover":{"uri":""}},"backgroundImageUrl":"","header":"Моя волна по альбому","seeds":["album:7"],"title":"Альбом"}}"#).unwrap();
        let pin = parse_pin(&v).unwrap();
        assert_eq!(pin.subtitle, "Моя волна по альбому");
        assert!(pin.removable());
        assert_eq!(pin.color, None);
        assert_eq!(pin.cover, None);
        assert!(pin.reference().matches(&pin));
        assert_eq!(pin.reference().body(), json!({"seeds":["album:7"]}));
        assert!(!PinRef::Wave(vec!["album:8".to_string()]).matches(&pin));
    }

    #[test]
    fn reads_account_details() {
        assert_eq!(avatar_uri("0/0-0"), None);
        assert_eq!(avatar_uri(""), None);
        assert_eq!(avatar_uri("1/ab-c").as_deref(), Some("avatars.mds.yandex.net/get-yapic/1/ab-c/%%"));
        assert_eq!(short_date("2026-11-09T09:01:22+03:00").as_deref(), Some("09.11.2026"));
        assert_eq!(short_date("2026"), None);
    }

    #[test]
    fn parses_links() {
        let link = |text: &str| parse_link(text);
        assert_eq!(link("https://music.yandex.ru/album/3389008"), Some(Link::Album("3389008".to_string())));
        assert_eq!(link(" https://music.yandex.ru/album/1/track/2?utm_source=x "), Some(Link::Album("1".to_string())));
        assert_eq!(link("music.yandex.com/track/5"), Some(Link::Track("5".to_string())));
        assert_eq!(link("https://music.yandex.kz/artist/3121/tracks"), Some(Link::Artist("3121".to_string())));
        assert_eq!(link("https://music.yandex.ru/users/music-blog/playlists/2131"), Some(Link::Playlist("music-blog".to_string(), "2131".to_string())));
        assert_eq!(link("https://music.yandex.ru/playlists/lk.ab-cd"), Some(Link::PlaylistUuid("ab-cd".to_string())));
        assert_eq!(link("https://music.yandex.ru/genre/rusrock/albums"), Some(Link::Landing("tag_rusrock".to_string())));
        assert_eq!(link("yandexmusic://landing/music_genres"), Some(Link::Landing("music_genres".to_string())));
        assert_eq!(link("https://music.yandex.ru/post/5d776caa24c49852264d102d"), Some(Link::Post("5d776caa24c49852264d102d".to_string())));
        let page = |path: &str| Some(Link::Page(path.to_string()));
        assert_eq!(link("https://music.yandex.ru/home"), page("home"));
        assert_eq!(link("https://music.yandex.ru"), page("home"));
        assert_eq!(link("yandexmusic://album/7"), Some(Link::Album("7".to_string())));
        assert_eq!(link("music-application://desktop/collection/albums?from=x"), page("collection/albums"));
        assert_eq!(link("music-application://desktop/collection/playlists/created"), page("collection/playlists"));
        assert_eq!(link("music.yandex.ru/non-music"), page("non-music"));
        assert_eq!(link("https://music.yandex.ru/search?text=%D1%80%D0%BE%D0%BA+%26+roll"), Some(Link::Search("рок & roll".to_string())));
        assert_eq!(link("https://music.yandex.ru/search"), page("search"));
        assert_eq!(link("https://music.yandex.ru/tag/rock"), Some(Link::Tag("rock".to_string())));
        assert_eq!(link("https://music.yandex.ru/non-music/category/kids"), Some(Link::Tag(format!("{CATEGORY}kids"))));
        for other in ["metallica", "https://example.com/album/1", "https://music.yandex.ru/album/abc", "https://music.yandex.ru/settings/x", ""] {
            assert_eq!(link(other), None, "{other}");
        }
    }

    #[test]
    fn parses_similar() {
        let json = r#"{"result":{"items":[
            {"type":"wave_agent_item","data":{"agent":{"cover":{"uri":"a/%%"}},"wave":{"name":"Рок","seeds":["playlist:x_1"]}}},
            {"type":"playlist_item","data":{"playlist":{"kind":2311,"title":"Метал","uid":103372440}}},
            {"type":"unknown","data":{}}
        ]}}"#;
        let items = parse_similar(&serde_json::from_str(json).unwrap());
        assert_eq!(items.len(), 2);
        assert!(matches!(&items[0], HomeItem::Wave { title, seeds, cover, .. } if title == "Рок" && seeds == &["playlist:x_1"] && cover.as_deref() == Some("a/%%")));
        assert!(matches!(&items[1], HomeItem::Playlist(list) if list.owner == "103372440" && list.kind == "2311"));
    }

    #[test]
    fn parses_credits() {
        let credits = |json: &str| parse_credits(&serde_json::from_str(json).unwrap());
        assert_eq!(credits(r#"{"result":{"credits":[{"title":"Лейбл","value":"А"},{"title":"Пусто","value":""}]}}"#), [("Лейбл".to_string(), "А".to_string())]);
        assert!(credits(r#"{"result":{}}"#).is_empty());
    }

    #[test]
    fn parses_filter_ids() {
        let ids = |json: &str| parse_filter_ids(&serde_json::from_str(json).unwrap());
        // Похожие треки из suggestedTrackIds в результат не входят.
        assert_eq!(ids(r#"{"result":{"playlistTrackIds":["1","a-b"],"suggestedTrackIds":["2"]}}"#), ["1", "a-b"]);
        assert!(ids(r#"{"result":{"playlistTrackIds":[]}}"#).is_empty());
    }

    #[test]
    fn parses_last_wave() {
        let last = |json: &str| parse_last_wave(&serde_json::from_str(json).unwrap());
        let mine = Some((vec![MY_WAVE.to_string()], None));
        assert_eq!(last(r#"{"name":"Моя волна","seeds":["user:onyourwave"]}"#), mine);
        // Настройки не считаются источником волны.
        assert_eq!(last(r#"{"seeds":["settingLanguage:russian"]}"#), mine);
        assert_eq!(last(r#"{"name":"Metallica","seeds":["artist:3121","settingLanguage:russian"]}"#), Some((vec!["artist:3121".to_string()], Some("Metallica".to_string()))));
        assert_eq!(last(r#"{}"#), None);
    }

    #[test]
    fn parses_lyrics() {
        let lines = parse_lrc("[00:01.50] раз\n[00:03.00]\n[01:00.00] два\n\nбез времени");
        assert_eq!(lines, [(Some(1.5), "раз".to_string()), (Some(3.0), String::new()), (Some(60.0), "два".to_string()), (None, "без времени".to_string())]);
        // Короткая пауза — без точек; долгое вступление — с точками в начале.
        assert_eq!(parse_lrc("[00:01.00]раз\n[00:02.00]\n[00:03.00]два").len(), 2);
        assert_eq!(parse_lrc("[00:12.00]раз\n[00:14.00]два")[0], (Some(0.0), String::new()));
        let lyrics = Lyrics { lines, authors: Vec::new(), view: None, source: "Яндекс Музыка" };
        let view = parse_lyric_view(&json!({"lyricId": 5, "externalLyricId": "e1", "major": {"id": 9}}), "LRC").unwrap();
        assert_eq!((view.lyric.as_str(), view.external.as_str(), view.major.as_str()), ("5", "e1", "9"));
        assert!(lyrics.synced());
        assert_eq!(lyrics.line_at(0.5), None);
        assert_eq!(lyrics.line_at(2.0), Some(0));
        assert_eq!(lyrics.line_at(90.0), Some(2));
        assert!(!Lyrics { lines: parse_lrc("текст"), authors: Vec::new(), view: None, source: "Яндекс Музыка" }.synced());
    }

    #[test]
    fn parses_home_blocks() {
        let v: Value = serde_json::from_str(r#"{"newReleases":[{"album":{"id":"1","title":"А","coverUri":"a/%%"},"artists":[{"name":"Имя"}]}]}"#).unwrap();
        assert!(matches!(&parse_home_block("Новое", &v).items[0], HomeItem::Album(card) if card.subtitle == "Имя"));
        let v: Value = serde_json::from_str(r#"{"items":[
            {"type":"liked_playlist_item","data":{"playlist":{"uid":"5","kind":"7","title":"П"}}},
            {"type":"artist_item","data":{"artist":{"id":"8","name":"Х"}}},
            {"type":"wave_item","data":{"seeds":["genre:rock"],"title":"Рок"}},
            {"type":"mix_card_item","data":{"id":"x","title":"М"}}]}"#).unwrap();
        let block = parse_home_block("Смесь", &v);
        assert_eq!(block.items.len(), 3);
        assert!(matches!(&block.items[0], HomeItem::Playlist(list) if list.owner == "5" && list.kind == "7"));
        let v: Value = serde_json::from_str(r#"{"waves":[{"items":[{"data":{"seeds":["a"],"title":"В"}}]},{"items":[{"data":{"seeds":["b"],"title":"Г"}}]}],
            "tracks":[{"track":{"id":"1","title":"Т","durationMs":1}},{"id":"2","title":"У","durationMs":1}]}"#).unwrap();
        let block = parse_home_block("Волны", &v);
        assert_eq!((block.items.len(), block.tracks.len()), (1, 2));
    }

    #[test]
    fn parses_mixed_search() {
        let v: Value = serde_json::from_str(r#"{"misspellCorrected":true,"text":"нойз","results":[
            {"type":"artist","artist":{"id":"1","name":"Имя"}},
            {"type":"track","track":{"id":"2","title":"Т","durationMs":1000}},
            {"type":"album","album":{"id":3,"title":"А"}},
            {"type":"playlist","playlist":{"uid":7,"kind":8,"title":"П","trackCount":2}},
            {"type":"clip","clip":{}}]}"#).unwrap();
        let found = parse_found(&v);
        assert_eq!((found.tracks.len(), found.albums.len(), found.artists.len()), (1, 1, 1));
        assert_eq!((found.playlists[0].owner.as_str(), found.playlists[0].kind.as_str()), ("7", "8"));
        assert_eq!(found.corrected.as_deref(), Some("нойз"));
        assert!(parse_found(&serde_json::json!({"misspellCorrected":false,"text":"а"})).corrected.is_none());
        let v: Value = serde_json::from_str(r##"{"results":[
            {"type":"podcast","podcast":{"id":4,"title":"К","type":"audiobook"}},
            {"type":"podcast_episode","podcast_episode":{"id":"5","title":"Глава","durationMs":1000}},
            {"type":"wave","wave":{"seeds":["genre:allrock"],"title":"Рок","agent":{"cover":{"uri":"w/%%","color":"#3779BC"}}}}]}"##).unwrap();
        let found = parse_found(&v);
        assert_eq!((found.albums[0].subtitle.as_str(), found.tracks.len()), ("Аудиокнига", 1));
        assert!(matches!(&found.waves[0], HomeItem::Wave { title, seeds, .. } if title == "Рок" && seeds == &["genre:allrock"]));
    }

    #[test]
    fn parses_artist_page_and_album() {
        let v: Value = serde_json::from_str(r#"{"artist":{"id":1,"name":"Имя","cover":{"uri":"a/%%"}},"stats":{"lastMonthListeners":5},
            "popularTracks":[{"id":"9","title":"Т","durationMs":1000,"artists":[{"id":1,"name":"Имя"}]}],
            "albums":[{"id":2,"title":"А","year":2012,"coverUri":"b/%%"},{"id":3}],
            "alsoAlbums":[{"id":4,"title":"Б"}],"similarArtists":[{"id":5,"name":"Другой"}]}"#).unwrap();
        let artist = parse_artist(&v).unwrap();
        assert_eq!((artist.id.as_str(), artist.listeners, artist.popular.len(), artist.albums.len()), ("1", 5, 1, 1));
        assert_eq!(artist.albums[0].subtitle, "2012");
        assert_eq!(artist.also[0].subtitle, "Альбом");
        assert_eq!(artist.similar[0].title, "Другой");
        assert!(parse_artist(&Value::Null).is_none());

        let v: Value = serde_json::from_str(r#"{"id":7,"title":"Альбом","year":2020,"coverUri":"c/%%","artists":[{"id":1,"name":"А"},{"id":2,"name":"Б"}]}"#).unwrap();
        let album = parse_album(&v).unwrap();
        assert_eq!(album.artists, [("А".to_string(), "1".to_string()), ("Б".to_string(), "2".to_string())]);
        assert_eq!(album.year, Some(2020));
    }

    #[test]
    fn parses_pins_of_each_type() {
        let v: Value = serde_json::from_str(r#"{"pins":[
            {"type":"playlist_item","data":{"kind":3,"uid":5,"title":"Мне нравится","cover":{"uri":"a/%%"}}},
            {"type":"wave_item","data":{"seeds":["user:onyourwave"],"title":"Моя волна","backgroundImageUrl":"b/%%"}},
            {"type":"album_item","data":{"id":7,"title":"Альбом","coverUri":"c/%%"}},
            {"type":"artist_item","data":{"id":8,"name":"Имя","cover":{"uri":"d/%%"}}},
            {"type":"unknown","data":{}}]}"#).unwrap();
        let pins: Vec<Pin> = v["pins"].as_array().unwrap().iter().filter_map(parse_pin).collect();
        assert_eq!(pins.len(), 4);
        assert!(matches!(&pins[1].target, PinTarget::Wave(seeds) if seeds[0] == "user:onyourwave"));
        assert!(matches!(&pins[2].target, PinTarget::List(list) if list.source == Source::Album && list.kind == "7"));
        assert!(pins[3].round);
    }

    #[test]
    fn playlist_uses_owner_and_cover() {
        let v: Value = serde_json::from_str(r#"{"kind":3,"title":"P","trackCount":2,"owner":{"uid":8},"cover":{"itemsUri":["a/%%"]}}"#).unwrap();
        let p = parse_playlist(&v, "1").unwrap();
        assert_eq!((p.owner.as_str(), p.kind.as_str(), p.count, p.cover.as_deref()), ("8", "3", 2, Some("a/%%")));
    }

    #[test]
    fn sync_playlists_are_hidden_everywhere() {
        let sync_pin = json!({"type":"playlist_item","data":{"kind":99,"uid":5,"title":"Tune Sync","description":""}});
        assert!(parse_pin(&sync_pin).is_none());
        let tagged_pin = json!({"type":"playlist_item","data":{"kind":100,"uid":5,"title":"Renamed","description":"hdr\n\n[tune-sync:v1:1/1:L:+1@0]"}});
        assert!(parse_pin(&tagged_pin).is_none());

        let search_v = json!({"results":[
            {"type":"playlist","playlist":{"uid":5,"kind":99,"title":"Tune Sync","trackCount":0}},
            {"type":"playlist","playlist":{"uid":5,"kind":100,"title":"Tune Sync 2","trackCount":0}},
            {"type":"playlist","playlist":{"uid":5,"kind":101,"title":"Обычный","trackCount":3}}
        ]});
        let found = parse_found(&search_v);
        assert_eq!(found.playlists.len(), 1);
        assert_eq!(found.playlists[0].kind, "101");

        let liked_sync = json!({"playlist":{"uid":5,"kind":99,"title":"Tune Sync"}});
        assert!(parse_liked_list(&liked_sync).is_none());
    }

    #[test]
    fn timestamp_is_iso() {
        assert_eq!(timestamp(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(timestamp(1_709_210_096_789), "2024-02-29T12:34:56.789Z");
    }

    #[test]
    fn sequence_keeps_batch_and_album() {
        let v: Value = serde_json::from_str(r#"{"batchId":"b","sequence":[{"track":{"id":"7","title":"T","albums":[{"id":9}]}}]}"#).unwrap();
        let tracks = parse_sequence(&v);
        assert_eq!(tracks[0].full_id(), "7:9");
        assert_eq!(tracks[0].batch.as_deref(), Some("b"));
    }

    #[test]
    fn sign_drops_last_char() {
        // HMAC-SHA256 в base64 — 44 символа, в подписи остаётся 43.
        assert_eq!(sign("data").len(), 43);
    }

    #[test]
    fn parses_numeric_and_string_ids() {
        let v: Value = serde_json::from_str(r#"{"id":5,"title":"T","artists":[{"name":"A"},{"name":"B"}],"durationMs":1000,"coverUri":""}"#).unwrap();
        let t = parse_track(&v).unwrap();
        assert_eq!((t.id.as_str(), t.artists.as_str(), t.cover), ("5", "A, B", None));
        let v: Value = serde_json::from_str(r#"{"id":"abc","title":"T"}"#).unwrap();
        assert_eq!(parse_track(&v).unwrap().id, "abc");
    }

    #[test]
    fn merges_catalog_history_by_date_with_same_day_dedup() {
        let remote = vec![
            ("2026-11-28".to_string(), HistoryFrom::Search, vec!["100".to_string(), "200".to_string()]),
            ("2026-11-27".to_string(), HistoryFrom::Other, vec!["555".to_string(), "300".to_string()]),
        ];
        let catalog = vec![
            ("9000000046".to_string(), 200),
            ("555".to_string(), 190),
            ("200".to_string(), 150),
            ("9000000099".to_string(), 50),
        ];
        let mut remote_times = HashMap::new();
        // Трек 200 слушали позже 9000000046, а 100 стоит выше 200 в том же дне (нижняя оценка протягивается вверх).
        remote_times.insert("200".to_string(), 250);
        let merged = merge_catalog_history(remote, &catalog, &remote_times, |ts| {
            if ts >= 150 { "2026-11-28".to_string() } else { "2026-11-26".to_string() }
        });
        assert_eq!(merged.len(), 5);
        assert_eq!(merged[0], ("2026-11-28".to_string(), HistoryFrom::Search, vec!["100".to_string(), "200".to_string()]));
        assert_eq!(merged[1], ("2026-11-28".to_string(), HistoryFrom::Catalog, vec!["9000000046".to_string()]));
        assert_eq!(merged[2], ("2026-11-28".to_string(), HistoryFrom::Other, vec!["555".to_string()]));
        assert_eq!(merged[3], ("2026-11-27".to_string(), HistoryFrom::Other, vec!["300".to_string()]));
        assert_eq!(merged[4], ("2026-11-26".to_string(), HistoryFrom::Catalog, vec!["9000000099".to_string()]));

        // Кросс-девайсная синхронизация и полуночный сдвиг МСК -> местное время (+05):
        // Без локальных меток того же дня трек Яндекса без времени встаёт выше каталога (tie-breaker >=),
        // а подменённый трек 555 и remote_times сдвигают серую вкладку "2026-11-28" на "2026-11-29".
        let cross_remote = vec![
            ("2026-11-28".to_string(), HistoryFrom::Search, vec!["100".to_string(), "200".to_string()]),
        ];
        let mut synced_times = HashMap::new();
        synced_times.insert("200".to_string(), 400);
        let shifted = merge_catalog_history(
            cross_remote.clone(),
            &[("9000000046".to_string(), 300)],
            &synced_times,
            |ts| if ts >= 300 { "2026-11-29".to_string() } else { "2026-11-28".to_string() },
        );
        assert_eq!(shifted[0], ("2026-11-29".to_string(), HistoryFrom::Search, vec!["100".to_string(), "200".to_string()]));
        assert_eq!(shifted[1], ("2026-11-29".to_string(), HistoryFrom::Catalog, vec!["9000000046".to_string()]));

        // Для одного и того же дня без точной метки Яндекс идёт перед каталогом (>=).
        let tied = merge_catalog_history(
            vec![("2026-11-28".to_string(), HistoryFrom::Search, vec!["100".to_string()])],
            &[("9000000046".to_string(), 200)],
            &HashMap::new(),
            |_| "2026-11-28".to_string(),
        );
        assert_eq!(tied[0].2, vec!["100".to_string()]);
        assert_eq!(tied[1].2, vec!["9000000046".to_string()]);
    }

    #[test]
    fn merges_likes_and_playlists_chronologically_with_timestamps() {
        assert_eq!(parse_iso_epoch_sec(&json!("2026-11-28T10:00:00Z")), Some(1_795_860_000));
        assert_eq!(parse_iso_epoch_sec(&json!("2026-11-28T13:00:00.500+03:00")), Some(1_795_860_000));
        assert_eq!(parse_iso_epoch_sec(&json!("2026-11-28T05:00:00-05:00")), Some(1_795_860_000));
        assert_eq!(parse_iso_epoch_sec(&json!(1_795_860_000_000u64)), Some(1_795_860_000));

        // Новый лайк Яндекса (2000) должен встать ВЫШЕ старого лайка каталога (1000),
        // а старый лайк Яндекса (500) — НИЖЕ.
        let merged_likes = merge_timed_desc(
            vec![("9000000001".to_string(), 1000)],
            vec![
                ("100".to_string(), Some(2000)),
                ("200".to_string(), None),
                ("300".to_string(), Some(500)),
            ],
            |id| id.as_str(),
        );
        assert_eq!(merged_likes, vec!["100", "200", "9000000001", "300"]);

        // Обычный плейлист, где сервер отдаёт треки в хронологическом порядке (от старых к новым).
        let merged_asc = merge_timed_playlist(
            vec![("9000000002".to_string(), 1500), ("9000000001".to_string(), 500)],
            vec![("10".to_string(), Some(1000)), ("20".to_string(), Some(2000))],
            false,
            |id| id.as_str(),
        );
        assert_eq!(merged_asc, vec!["9000000001", "10", "9000000002", "20"]);
    }

    #[test]
    fn keeps_popular_clean_and_appends_extra_in_artist_all_tracks() {
        let mk = |id: &str| parse_track(&json!({ "id": id, "title": id })).unwrap();
        let remote = vec![mk("100"), mk("200")];
        let extra = vec![mk("200"), mk("9000000001"), mk("300")];
        let merged = merge_artist_all_tracks(remote, extra);
        let ids: Vec<&str> = merged.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, vec!["100", "200", "9000000001", "300"]);
    }
}
