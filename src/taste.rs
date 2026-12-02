//! Удалённые, загруженные (UGC) и каталожные треки в «Моей волне» — по вкусу и настроению.
//! Рекомендации Яндекса считаются на его серверах и локальных/удалённых треков не знают.
//! Tune оценивает их по реакциям пользователя, исполнителям (ID и именам), похожим артистам,
//! активным настройкам волны и акустическому профилю (энергия, бас, яркость, темп).

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::audio_profile::{self, AudioProfile, Mood};

const TASTE_MIN: f64 = -10.0;
const TASTE_MAX: f64 = 10.0;
/// Исполнитель или трек с такой оценкой в волну не попадает.
const TASTE_BLOCK: f64 = -3.0;
/// Меньше — трек не подмешиваем.
pub const WAVE_PASS: f64 = 2.0;
const DAY: u64 = 24 * 3600;
/// Старые реакции забываются: половина оценки за столько дней.
const HALF_LIFE: f64 = 60.0;
/// Похожие исполнители перечитываются раз в неделю.
const SIMILAR_DAYS: u64 = 7;
/// Сыгранный подмешанный трек не повторяется неделю, и после перезапуска тоже.
const PLAYED_DAYS: u64 = 7;
/// Сколько похожих запрашивать за раз: волна их не ждёт, они нужны следующим пачкам.
const SIMILAR_BATCH: usize = 3;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Diversity {
    #[default]
    Any,
    Favorite,
    Discover,
    Popular,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaveLanguage {
    Russian,
    Foreign,
    Instrumental,
}

impl WaveLanguage {
    pub fn from_str(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "russian" => Some(Self::Russian),
            "foreign" => Some(Self::Foreign),
            "instrumental" => Some(Self::Instrumental),
            _ => None,
        }
    }
}

pub fn genre_family(code: &str) -> &'static str {
    match code.trim().to_ascii_lowercase().as_str() {
        "rusrock" | "rock" | "allrock" | "punk" | "indie" | "local-indie" | "metal"
        | "alternative" | "postpunk" | "grunge" | "hardrock" | "hard-rock" | "progrock"
        | "folkrock" | "newwave" | "stonerrock" => "rock",
        "rap" | "rusrap" | "foreignrap" | "hiphop" | "hip-hop" | "trap" | "phonk" => "rap",
        "pop" | "ruspop" | "dance" | "disco" | "kpop" | "estrada" | "rusestrada"
        | "shanson" => "pop",
        "electronics" | "electronic" | "house" | "techno" | "edm" | "dnb" | "trance"
        | "dubstep" | "ambient" | "lofi" | "lo-fi" | "synthpop" | "idm" | "breakbeat" => {
            "electronic"
        }
        "jazz" | "blues" | "soul" | "rnb" | "funk" => "jazz_soul",
        "classical" | "neoclassical" | "soundtrack" | "instrumental" | "classic" => "classical",
        "folk" | "rusfolk" | "ethnic" | "bard" => "folk",
        _ => "other",
    }
}

#[derive(Clone, Debug, Default)]
pub struct CandidateMeta<'a> {
    pub genres: &'a [String],
    pub language: Option<&'a str>,
    pub year: Option<u32>,
    pub similar_artists: &'a [String],
}

#[derive(Clone, Debug, Default)]
pub struct WaveContext {
    pub target_mood: Option<Mood>,
    pub diversity: Diversity,
    pub focus_artist: Option<String>,
    pub blocked_wave: bool,
    pub centroid: Option<AudioProfile>,
    pub target_genres: HashSet<String>,
    pub target_language: Option<WaveLanguage>,
    pub target_epoch: Option<(u32, u32)>,
    pub recent_genres: HashMap<String, f32>,
    pub recent_genre_tracks: usize,
    pub yandex_energy: Option<f32>,
    pub yandex_bpm: Option<f32>,
    pub repelled_artists: HashSet<String>,
    pub repelled_genres: HashSet<String>,
}

impl WaveContext {
    pub fn from_wave(seeds: &[String], recent_tracks: &[crate::api::Track]) -> Self {
        let mut ctx = Self::default();
        for seed in seeds {
            match seed.as_str() {
                "settingMoodEnergy:sad" | "mood:sad" => ctx.target_mood = Some(Mood::Sad),
                "settingMoodEnergy:calm" | "activity:fall-asleep" | "activity:work-background" | "mood:calm" | "mood:chill" => {
                    ctx.target_mood = Some(Mood::Calm);
                }
                "settingMoodEnergy:active" | "activity:workout" | "activity:wake-up" | "mood:energetic" | "mood:workout" => {
                    ctx.target_mood = Some(Mood::Active);
                }
                "settingMoodEnergy:fun" | "activity:road-trip" | "mood:happy" | "mood:party" => {
                    ctx.target_mood = Some(Mood::Fun);
                }
                "settingDiversity:favorite" => ctx.diversity = Diversity::Favorite,
                "settingDiversity:discover" => ctx.diversity = Diversity::Discover,
                "settingDiversity:popular" => ctx.diversity = Diversity::Popular,
                "settingLanguage:russian" => ctx.target_language = Some(WaveLanguage::Russian),
                "settingLanguage:not-russian" => ctx.target_language = Some(WaveLanguage::Foreign),
                "settingLanguage:without-words" => ctx.target_language = Some(WaveLanguage::Instrumental),
                "epoch:seventies" => ctx.target_epoch = Some((1970, 1979)),
                "epoch:eighties" => ctx.target_epoch = Some((1980, 1989)),
                "epoch:nineties" => ctx.target_epoch = Some((1990, 1999)),
                "epoch:twothousands" => ctx.target_epoch = Some((2000, 2009)),
                "epoch:twenty-tens" => ctx.target_epoch = Some((2010, 2019)),
                "epoch:twenty-twenties" => ctx.target_epoch = Some((2020, 2029)),
                "epoch:new" => ctx.target_epoch = Some((2023, 2100)),
                _ => {
                    if let Some(artist) = seed.strip_prefix("artist:") {
                        if !artist.is_empty() {
                            ctx.focus_artist = Some(artist.to_string());
                        }
                    } else if let Some(genre) = seed.strip_prefix("genre:") {
                        let g = genre.trim().to_ascii_lowercase();
                        if !g.is_empty() {
                            ctx.target_genres.insert(g);
                        }
                    } else if seed.contains("children") || seed.contains("podcast") || seed.contains("audiobook") {
                        ctx.blocked_wave = true;
                    } else if let Some(mood_part) = seed.strip_prefix("mix-by-mood:") {
                        if mood_part.contains("sad") {
                            ctx.target_mood = Some(Mood::Sad);
                        } else if mood_part.contains("calm") || mood_part.contains("chill") {
                            ctx.target_mood = Some(Mood::Calm);
                        } else if mood_part.contains("fun") || mood_part.contains("happy") {
                            ctx.target_mood = Some(Mood::Fun);
                        } else if mood_part.contains("active") || mood_part.contains("energetic") {
                            ctx.target_mood = Some(Mood::Active);
                        }
                    }
                }
            }
        }
        let profiles: Vec<AudioProfile> = recent_tracks
            .iter()
            .filter_map(|t| audio_profile::get(&t.id))
            .collect();
        ctx.centroid = AudioProfile::average(&profiles);

        let mut e_sum = 0.0f32;
        let mut e_cnt = 0usize;
        let mut b_sum = 0.0f32;
        let mut b_cnt = 0usize;
        for (idx, t) in recent_tracks.iter().enumerate() {
            let recency = 0.6 + 0.4 * ((idx + 1) as f32 / recent_tracks.len().max(1) as f32);
            if !t.genres.is_empty() {
                ctx.recent_genre_tracks += 1;
                for g in &t.genres {
                    let code = g.trim().to_ascii_lowercase();
                    if !code.is_empty() {
                        *ctx.recent_genres.entry(code).or_insert(0.0) += recency;
                    }
                }
            }
            if let Some(wp) = t.wave_params {
                if wp.energy.is_finite() {
                    e_sum += wp.energy;
                    e_cnt += 1;
                }
                if wp.bpm > 30.0 && wp.bpm < 240.0 {
                    b_sum += wp.bpm;
                    b_cnt += 1;
                }
            }
        }
        if e_cnt > 0 {
            ctx.yandex_energy = Some((e_sum / e_cnt as f32).clamp(0.0, 1.0));
        }
        if b_cnt > 0 {
            ctx.yandex_bpm = Some(b_sum / b_cnt as f32);
        }
        ctx
    }
}

#[derive(Default)]
struct Store {
    /// Исполнитель (ID Яндекса) → оценка и когда она менялась (секунды).
    taste: HashMap<String, (f64, u64)>,
    /// Исполнитель (нормализованное имя) → оценка и время (для UGC и синтетических артистов).
    artist_names: HashMap<String, (f64, u64)>,
    /// Конкретный трек → оценка и время (лайки, дизлайки, дослушивания, скипы).
    tracks: HashMap<String, (f64, u64)>,
    similar: HashMap<String, (u64, HashSet<String>)>,
    played: HashMap<String, u64>,
}

static STORE: Mutex<Option<Store>> = Mutex::new(None);
static SIMILAR_BUSY: AtomicBool = AtomicBool::new(false);

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn file(name: &str) -> std::path::PathBuf {
    crate::api::data_dir().join(name)
}

fn read(name: &str) -> Value {
    std::fs::read(file(name)).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or(Value::Null)
}

fn write(name: &str, value: &Value) {
    let _ = std::fs::write(file(name), value.to_string());
}

fn read_taste_map(name: &str) -> HashMap<String, (f64, u64)> {
    let mut out = HashMap::new();
    for (id, entry) in read(name).as_object().into_iter().flatten() {
        if let (Some(score), Some(at)) = (entry[0].as_f64(), entry[1].as_u64()) {
            out.insert(id.clone(), (score, at));
        }
    }
    out
}

fn write_taste_map(name: &str, map: &HashMap<String, (f64, u64)>) {
    let value: serde_json::Map<String, Value> = map.iter().map(|(id, (score, at))| (id.clone(), json!([score, at]))).collect();
    write(name, &Value::Object(value));
}

fn load() -> Store {
    let mut store = Store {
        taste: read_taste_map("wave-taste.json"),
        artist_names: read_taste_map("wave-artist-names.json"),
        tracks: read_taste_map("wave-track-taste.json"),
        ..Store::default()
    };
    for (id, entry) in read("wave-similar.json").as_object().into_iter().flatten() {
        let ids = entry["ids"].as_array().into_iter().flatten().filter_map(|id| id.as_str().map(str::to_string)).collect();
        store.similar.insert(id.clone(), (entry["at"].as_u64().unwrap_or(0), ids));
    }
    for (id, at) in read("wave-played.json").as_object().into_iter().flatten() {
        store.played.insert(id.clone(), at.as_u64().unwrap_or(0));
    }
    store
}

fn with<R>(f: impl FnOnce(&mut Store) -> R) -> R {
    let mut guard = STORE.lock().unwrap();
    f(guard.get_or_insert_with(load))
}

fn decay(score: f64, since: u64, at: u64) -> f64 {
    score * 0.5f64.powf(at.saturating_sub(since) as f64 / (HALF_LIFE * DAY as f64))
}

fn taste_of(store: &Store, id: &str, at: u64) -> f64 {
    store.taste.get(id).map_or(0.0, |(score, since)| decay(*score, *since, at))
}

fn name_taste_of(store: &Store, name: &str, at: u64) -> f64 {
    let norm = norm_name(name);
    if norm.is_empty() {
        return 0.0;
    }
    store.artist_names.get(&norm).map_or(0.0, |(score, since)| decay(*score, *since, at))
}

fn track_taste_of(store: &Store, track_id: &str, at: u64) -> f64 {
    store.tracks.get(track_id).map_or(0.0, |(score, since)| decay(*score, *since, at))
}

fn norm_name(name: &str) -> String {
    name.trim().to_lowercase().replace('ё', "е")
}

/// Сколько событие волны добавляет оценке исполнителя.
fn delta(kind: &str, played: Option<f32>, length: f32) -> f64 {
    match kind {
        "trackFinished" => {
            if length <= 0.0 || played.unwrap_or(length) / length >= 0.7 { 1.0 } else { 0.0 }
        }
        "skip" if played.is_some_and(|played| played < 30.0) => -1.0,
        "like" => 3.0,
        "unlike" => -3.0,
        "dislike" => -5.0,
        "undislike" => 5.0,
        _ => 0.0,
    }
}

/// Сколько событие добавляет оценке конкретного трека.
fn track_delta(kind: &str, played: Option<f32>, length: f32) -> f64 {
    match kind {
        "trackFinished" => {
            if length <= 0.0 || played.unwrap_or(length) / length >= 0.7 { 1.5 } else { 0.0 }
        }
        "skip" if played.is_some_and(|played| played < 30.0) => -2.0,
        "like" => 4.0,
        "unlike" => -3.0,
        "dislike" => -8.0,
        "undislike" => 5.0,
        _ => 0.0,
    }
}

fn bump_map(map: &mut HashMap<String, (f64, u64)>, key: String, change: f64, at: u64) {
    let prev = map.get(&key).map_or(0.0, |(s, since)| decay(*s, *since, at));
    let score = (prev + change).clamp(TASTE_MIN, TASTE_MAX);
    map.insert(key, (score, at));
}

/// Реакция в волне: оценки исполнителей трека меняются и сохраняются.
pub fn react(kind: &str, artists: &[String], played: Option<f32>, length: f32) {
    react_track(kind, "", artists, &[], played, length);
}

/// Полная реакция: учитывает и ID артистов, и их имена, и конкретный трек.
pub fn react_track(
    kind: &str,
    track_id: &str,
    artists: &[String],
    artist_names: &[String],
    played: Option<f32>,
    length: f32,
) {
    let change = delta(kind, played, length);
    let tr_change = track_delta(kind, played, length);
    if (change == 0.0 && tr_change == 0.0) || (track_id.is_empty() && artists.is_empty() && artist_names.is_empty()) {
        return;
    }
    with(|store| {
        let at = now();
        if change != 0.0 && !artists.is_empty() {
            for artist in artists {
                if !artist.is_empty() {
                    bump_map(&mut store.taste, artist.clone(), change, at);
                }
            }
            write_taste_map("wave-taste.json", &store.taste);
        }
        if change != 0.0 && !artist_names.is_empty() {
            let mut touched = false;
            for name in artist_names {
                let norm = norm_name(name);
                if !norm.is_empty() {
                    bump_map(&mut store.artist_names, norm, change, at);
                    touched = true;
                }
            }
            if touched {
                write_taste_map("wave-artist-names.json", &store.artist_names);
            }
        }
        if tr_change != 0.0 && !track_id.is_empty() {
            bump_map(&mut store.tracks, track_id.to_string(), tr_change, at);
            write_taste_map("wave-track-taste.json", &store.tracks);
        }
    });
}

/// Любимые исполнители волны: с оценкой от единицы, двадцать лучших.
pub fn liked_artists() -> Vec<String> {
    with(|store| {
        let at = now();
        let mut liked: Vec<(String, f64)> = store.taste.keys().map(|id| (id.clone(), taste_of(store, id, at))).filter(|(_, score)| *score >= 1.0).collect();
        liked.sort_by(|a, b| b.1.total_cmp(&a.1));
        liked.into_iter().take(20).map(|(id, _)| id).collect()
    })
}

/// Подгружает похожих исполнителей в фоне, понемногу. Ошибка не важна: повторится позже.
pub fn load_similar(seeds: Vec<String>, token: String) {
    let need: Vec<String> = with(|store| {
        let at = now();
        seeds.into_iter().filter(|id| store.similar.get(id).is_none_or(|(since, _)| at.saturating_sub(*since) > SIMILAR_DAYS * DAY)).take(SIMILAR_BATCH).collect()
    });
    if need.is_empty() || SIMILAR_BUSY.swap(true, Ordering::AcqRel) {
        return;
    }
    std::thread::spawn(move || {
        for id in need {
            if let Ok(ids) = crate::api::similar_artist_ids(&id, &token) {
                with(|store| {
                    store.similar.insert(id, (now(), ids.into_iter().collect()));
                    let value: serde_json::Map<String, Value> = store.similar.iter().map(|(id, (at, ids))| (id.clone(), json!({ "at": at, "ids": ids }))).collect();
                    write("wave-similar.json", &Value::Object(value));
                });
            }
        }
        SIMILAR_BUSY.store(false, Ordering::Release);
    });
}

/// Удалённый трек уже был в волне на этой неделе.
pub fn played(id: &str) -> bool {
    with(|store| store.played.get(id).is_some_and(|at| now().saturating_sub(*at) < PLAYED_DAYS * DAY))
}

pub fn mark_played(id: &str) {
    with(|store| {
        let at = now();
        store.played.retain(|_, since| at.saturating_sub(*since) < PLAYED_DAYS * DAY);
        store.played.insert(id.to_string(), at);
        let value: serde_json::Map<String, Value> = store.played.iter().map(|(id, at)| (id.clone(), json!(at))).collect();
        write("wave-played.json", &Value::Object(value));
    });
}

/// Оценка трека по его исполнителям; `None` — в волну он не годится совсем.
/// `recent` — исполнители последних треков волны, `liked` — любимые исполнители волны.
pub fn score(artists: &[String], liked_track: bool, recent: &HashSet<String>, liked: &[String]) -> Option<f64> {
    with(|store| score_in(store, now(), artists, liked_track, recent, liked))
}

/// Расширенная оценка для волны: учитывает настроение и бас трека, настройку/характер волны,
/// жанры, язык, эпоху, параметры Волны Яндекса, тембр, центроид и реакции в текущей сессии.
#[allow(clippy::too_many_arguments)]
pub fn score_wave_candidate(
    track_id: &str,
    artist_ids: &[String],
    artist_names: &[String],
    liked_track: bool,
    in_history: bool,
    is_ugc: bool,
    profile: Option<AudioProfile>,
    meta: &CandidateMeta<'_>,
    ctx: &WaveContext,
    recent_artists: &HashSet<String>,
    recent_names: &HashSet<String>,
    liked_artists: &[String],
) -> Option<f64> {
    with(|store| {
        score_wave_candidate_in(
            store,
            now(),
            track_id,
            artist_ids,
            artist_names,
            liked_track,
            in_history,
            is_ugc,
            profile,
            meta,
            ctx,
            recent_artists,
            recent_names,
            liked_artists,
        )
    })
}

fn genres_match_target(cand_genres: &[String], target_genres: &HashSet<String>) -> bool {
    if cand_genres.is_empty() {
        return false;
    }
    for g in cand_genres {
        let code = g.trim().to_ascii_lowercase();
        if target_genres.contains(&code) {
            return true;
        }
        let fam = genre_family(&code);
        if fam != "other" && target_genres.iter().any(|t| genre_family(t) == fam) {
            return true;
        }
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn score_wave_candidate_in(
    store: &Store,
    at: u64,
    track_id: &str,
    artist_ids: &[String],
    artist_names: &[String],
    liked_track: bool,
    in_history: bool,
    is_ugc: bool,
    profile: Option<AudioProfile>,
    meta: &CandidateMeta<'_>,
    ctx: &WaveContext,
    recent_artists: &HashSet<String>,
    recent_names: &HashSet<String>,
    liked_artists: &[String],
) -> Option<f64> {
    if ctx.blocked_wave {
        return None;
    }
    if ctx.diversity == Diversity::Favorite && !liked_track && !in_history {
        return None;
    }
    if ctx.diversity == Diversity::Discover && (liked_track || in_history) {
        return None;
    }
    if let Some(focus) = &ctx.focus_artist {
        let same_artist = artist_ids.iter().any(|id| id == focus);
        let sim_artist = store
            .similar
            .get(focus)
            .is_some_and(|(_, set)| artist_ids.iter().any(|id| set.contains(id)))
            || meta.similar_artists.iter().any(|id| id == focus);
        if !same_artist && !sim_artist {
            return None;
        }
    }

    if !ctx.target_genres.is_empty() && !genres_match_target(meta.genres, &ctx.target_genres) {
        return None;
    }

    if let Some(target_lang) = ctx.target_language {
        let cand_lang = meta.language.and_then(WaveLanguage::from_str);
        match target_lang {
            WaveLanguage::Instrumental => {
                let acoustic_inst = profile.and_then(|p| p.vocal).is_some_and(|v| v < 0.22);
                if cand_lang != Some(WaveLanguage::Instrumental) && !acoustic_inst {
                    return None;
                }
            }
            WaveLanguage::Russian | WaveLanguage::Foreign => {
                if cand_lang != Some(target_lang) {
                    return None;
                }
            }
        }
    }

    if let Some((min_year, max_year)) = ctx.target_epoch {
        let y = meta.year?;
        if y < min_year || y > max_year {
            return None;
        }
    }

    let tr_taste = track_taste_of(store, track_id, at);
    if tr_taste <= TASTE_BLOCK {
        return None;
    }

    let id_tastes: Vec<f64> = artist_ids.iter().map(|id| taste_of(store, id, at)).collect();
    if id_tastes.iter().any(|t| *t <= TASTE_BLOCK) {
        return None;
    }
    let norm_names: Vec<String> = artist_names.iter().map(|n| norm_name(n)).filter(|n| !n.is_empty()).collect();
    let name_tastes: Vec<f64> = norm_names.iter().map(|n| name_taste_of(store, n, at)).collect();
    if name_tastes.iter().any(|t| *t <= TASTE_BLOCK) {
        return None;
    }

    // Жёсткий контроль настроения и баса волны: в грустной/спокойной волне тяжёлые треки
    // отсекаются, а непроанализированные треки не пролезают в явные волны настроения.
    let mut mood_bonus = 0.0f64;
    if let Some(target_mood) = ctx.target_mood {
        let p = profile?;
        match target_mood {
            Mood::Sad | Mood::Calm => {
                if p.bass > 0.52 || p.energy > 0.58 || p.pulse > 0.68 {
                    return None;
                }
            }
            Mood::Active => {
                if p.energy < 0.35 {
                    return None;
                }
            }
            Mood::Fun => {
                if p.energy < 0.25 {
                    return None;
                }
            }
        }
        let aff = p.mood_affinity(target_mood);
        if aff < 0.45 {
            return None;
        }
        mood_bonus += ((aff - 0.45) * 4.0) as f64;
    }

    if let Some(ye) = ctx.yandex_energy {
        if let Some(p) = profile {
            if (ye < 0.40 && p.energy > 0.72) || (ye > 0.76 && p.energy < 0.25) {
                return None;
            }
            let e_closeness = (1.0 - (p.energy - ye).abs() / 0.45).clamp(0.0, 1.0);
            mood_bonus += e_closeness as f64 * 0.8;
            if let Some(ybpm) = ctx.yandex_bpm {
                let tempo_diff = (p.tempo - ybpm).abs().min((p.tempo - ybpm * 0.5).abs()).min((p.tempo * 0.5 - ybpm).abs());
                let t_closeness = (1.0 - tempo_diff / 35.0).clamp(0.0, 1.0);
                mood_bonus += t_closeness as f64 * 0.4;
            }
        } else if ye < 0.38 {
            return None;
        }
    }

    if let Some(centroid) = ctx.centroid {
        match profile {
            Some(p) => {
                let dist = p.distance(&centroid);
                if dist > 0.46
                    || (centroid.bass < 0.38 && p.bass > 0.62)
                    || (centroid.energy < 0.40 && p.energy > 0.70)
                {
                    return None;
                }
                mood_bonus += (1.0 - (dist / 0.46)).clamp(0.0, 1.0) as f64 * 1.5;
                if let Some(sim) = p.timbre_similarity(&centroid) {
                    mood_bonus += sim.clamp(0.0, 1.0) as f64 * 0.8;
                }
            }
            None => {
                // Если текущая волна явно спокойная, а профиль локального/каталожного трека
                // ещё не посчитан — не рискуем сломать атмосферу.
                if centroid.energy < 0.42 && centroid.bass < 0.42 {
                    return None;
                }
            }
        }
    }

    let same_recent_artist = artist_ids.iter().any(|id| recent_artists.contains(id))
        || norm_names.iter().any(|n| recent_names.contains(n));

    let similar_to_store = |seed: &String| {
        store
            .similar
            .get(seed)
            .is_some_and(|(_, list)| artist_ids.iter().any(|id| list.contains(id)))
    };
    let embedded_sim_recent = meta
        .similar_artists
        .iter()
        .filter(|id| recent_artists.contains(*id))
        .count();
    let embedded_sim_liked = meta
        .similar_artists
        .iter()
        .filter(|id| liked_artists.iter().any(|la| la == *id))
        .count();
    let sim_recent_count = recent_artists.iter().filter(|seed| similar_to_store(seed)).count() + embedded_sim_recent;
    let sim_liked_count = liked_artists.iter().filter(|seed| similar_to_store(seed)).count() + embedded_sim_liked;

    // Жанровая согласованность текущей Волны + отсев чуждого жанра.
    let mut genre_bonus = 0.0f64;
    if !ctx.recent_genres.is_empty() && !meta.genres.is_empty() {
        let total_w: f32 = ctx.recent_genres.values().sum::<f32>().max(1e-3);
        let mut exact_w = 0.0f32;
        let mut fam_w = 0.0f32;
        for g in meta.genres {
            let code = g.trim().to_ascii_lowercase();
            if let Some(&w) = ctx.recent_genres.get(&code) {
                exact_w += w;
            }
            let fam = genre_family(&code);
            if fam != "other" {
                for (rg, &rw) in &ctx.recent_genres {
                    if genre_family(rg) == fam {
                        fam_w += rw;
                    }
                }
            }
        }
        let exact_ratio = (exact_w / total_w).clamp(0.0, 1.0);
        let fam_ratio = (fam_w / total_w).clamp(0.0, 1.0);
        if exact_w == 0.0
            && fam_w == 0.0
            && ctx.recent_genre_tracks >= 3
            && !same_recent_artist
            && sim_recent_count == 0
            && !liked_track
        {
            return None;
        }
        genre_bonus += (exact_ratio as f64) * 1.8 + (fam_ratio as f64) * 0.9;
    }

    let mut score = 0.0f64;
    if liked_track {
        score += 2.0;
    }
    if in_history {
        score += 1.0;
    }
    if is_ugc && liked_track && ctx.target_mood.is_none() && ctx.centroid.is_none() {
        // Пользователь сам загрузил и лайкнул трек; базовый кредит, если не заминусован.
        score += 0.5;
    }
    score += tr_taste.clamp(-3.0, 3.0);

    if same_recent_artist {
        score += 2.0;
    }

    let best_id_taste = id_tastes.iter().copied().fold(f64::MIN, f64::max);
    let best_name_taste = name_tastes.iter().copied().fold(f64::MIN, f64::max);
    let artist_taste = best_id_taste.max(best_name_taste);
    if artist_taste.is_finite() {
        score += artist_taste.clamp(-2.0, 3.0);
    }

    let similar = (sim_liked_count as f64 * 2.0) + (sim_recent_count as f64);
    score += similar.min(2.5);
    score += mood_bonus + genre_bonus;

    // Отталкивание на лету по скипам/дизлайкам в текущей сессии (как TinyML Яндекса).
    if artist_ids.iter().any(|id| ctx.repelled_artists.contains(id)) {
        score -= 2.5;
    }
    if !meta.genres.is_empty()
        && meta
            .genres
            .iter()
            .all(|g| ctx.repelled_genres.contains(&g.trim().to_ascii_lowercase()))
    {
        score -= 1.5;
    }

    Some(score)
}

fn score_in(store: &Store, at: u64, artists: &[String], liked_track: bool, recent: &HashSet<String>, liked: &[String]) -> Option<f64> {
    if artists.is_empty() {
        return None;
    }
    let tastes: Vec<f64> = artists.iter().map(|id| taste_of(store, id, at)).collect();
    if tastes.iter().any(|taste| *taste <= TASTE_BLOCK) {
        return None;
    }
    let mut score = if liked_track { 2.0 } else { 0.0 };
    if artists.iter().any(|id| recent.contains(id)) {
        score += 2.0;
    }
    score += tastes.iter().copied().fold(f64::MIN, f64::max).clamp(-2.0, 3.0);
    // Похожий на исполнителя, которого дослушивают, — сильный довод; на исполнителя из волны —
    // слабый: одного такого совпадения мало, нужны два.
    let similar_to = |seed: &String| store.similar.get(seed).is_some_and(|(_, list)| artists.iter().any(|id| list.contains(id)));
    let similar = liked.iter().filter(|seed| similar_to(seed)).count() as f64 * 2.0 + recent.iter().filter(|seed| similar_to(seed)).count() as f64;
    Some(score + similar.min(2.0))
}

/// Случайный выбор с весом по оценке. `random` — от 0 до 1.
pub fn pick_weighted(scores: &[f64], random: f64) -> Option<usize> {
    let total: f64 = scores.iter().sum();
    if scores.is_empty() || total <= 0.0 {
        return None;
    }
    let mut at = random * total;
    for (index, score) in scores.iter().enumerate() {
        at -= score;
        if at < 0.0 {
            return Some(index);
        }
    }
    Some(scores.len() - 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn taste_and_similar_make_the_score() {
        let mut store = Store::default();
        store.taste.insert("bad".into(), (-4.0, 100));
        store.taste.insert("fan".into(), (5.0, 100));
        store.similar.insert("fan".into(), (100, ["near".to_string()].into()));
        let recent: HashSet<String> = ["wave".to_string()].into();
        let liked = vec!["fan".to_string()];
        let ids = |list: &[&str]| list.iter().map(|id| id.to_string()).collect::<Vec<_>>();
        assert_eq!(score_in(&store, 100, &ids(&["bad", "near"]), false, &recent, &liked), None);
        assert_eq!(score_in(&store, 100, &[], false, &recent, &liked), None);
        // Любимый исполнитель: оценка 5 обрезается до 3.
        assert_eq!(score_in(&store, 100, &ids(&["fan"]), false, &recent, &liked), Some(3.0));
        // Похожий на любимого, в лайках, и его исполнитель уже звучал в волне.
        assert_eq!(score_in(&store, 100, &ids(&["near", "wave"]), true, &recent, &liked), Some(2.0 + 2.0 + 0.0 + 2.0));
        // Через 60 дней оценка вдвое меньше.
        assert!((taste_of(&store, "fan", 100 + 60 * DAY) - 2.5).abs() < 1e-9);
    }

    #[test]
    fn reactions_and_weighted_pick() {
        assert_eq!(delta("trackFinished", Some(100.0), 120.0), 1.0);
        assert_eq!(delta("trackFinished", Some(30.0), 120.0), 0.0);
        assert_eq!(delta("skip", Some(10.0), 120.0), -1.0);
        assert_eq!(delta("skip", Some(60.0), 120.0), 0.0);
        assert_eq!(pick_weighted(&[1.0, 3.0], 0.1), Some(0));
        assert_eq!(pick_weighted(&[1.0, 3.0], 0.5), Some(1));
        assert_eq!(pick_weighted(&[], 0.5), None);
    }

    #[test]
    fn wave_candidate_filters_mood_bass_and_preferences() {
        let mut store = Store::default();
        store.artist_names.insert("любимый артист".into(), (3.0, 100));
        store.tracks.insert("bad_ugc".into(), (-4.0, 100));

        let heavy = AudioProfile {
            energy: 0.88,
            bass: 0.85,
            brightness: 0.50,
            tempo: 138.0,
            pulse: 0.80,
            mood: Mood::Active,
            vocal: Some(0.6),
            timbre: None,
        };
        let sad_song = AudioProfile {
            energy: 0.24,
            bass: 0.20,
            brightness: 0.30,
            tempo: 78.0,
            pulse: 0.15,
            mood: Mood::Sad,
            vocal: Some(0.5),
            timbre: None,
        };

        let sad_ctx = WaveContext {
            target_mood: Some(Mood::Sad),
            centroid: Some(sad_song),
            ..WaveContext::default()
        };
        let recent_ids = HashSet::new();
        let recent_names = HashSet::new();
        let liked_artists = Vec::new();
        let names = vec!["Любимый Артист".to_string()];
        let empty_meta = CandidateMeta::default();

        // Жёсткий бас не проходит в грустную волну даже с лайком и любимым артистом.
        assert_eq!(
            score_wave_candidate_in(
                &store, 100, "9000000010", &["90000010".into()], &names, true, false, false,
                Some(heavy), &empty_meta, &sad_ctx, &recent_ids, &recent_names, &liked_artists,
            ),
            None
        );

        // Непрофилированный трек не рискует попасть в явно грустную волну.
        assert_eq!(
            score_wave_candidate_in(
                &store, 100, "ugc-unprofiled", &[], &names, true, false, true,
                None, &empty_meta, &sad_ctx, &recent_ids, &recent_names, &liked_artists,
            ),
            None
        );

        // Тихий грустный трек из Tune Catalog с синтетическим артистом проходит по имени и настроению.
        let s = score_wave_candidate_in(
            &store, 100, "9000000011", &["90000011".into()], &names, true, true, false,
            Some(sad_song), &empty_meta, &sad_ctx, &recent_ids, &recent_names, &liked_artists,
        );
        assert!(s.is_some_and(|v| v >= WAVE_PASS), "expected pass, got {s:?}");

        // Заминусованный/заскипанный трек блокируется независимо от настроения.
        assert_eq!(
            score_wave_candidate_in(
                &store, 100, "bad_ugc", &[], &names, false, false, true,
                Some(sad_song), &empty_meta, &WaveContext::default(), &recent_ids, &recent_names, &liked_artists,
            ),
            None
        );

        // В режиме «Незнакомое» лайкнутый трек не подмешивается.
        let discover_ctx = WaveContext {
            diversity: Diversity::Discover,
            ..WaveContext::default()
        };
        assert_eq!(
            score_wave_candidate_in(
                &store, 100, "9000000011", &["90000011".into()], &names, true, false, false,
                Some(sad_song), &empty_meta, &discover_ctx, &recent_ids, &recent_names, &liked_artists,
            ),
            None
        );
    }

    #[test]
    fn wave_candidate_matches_yandex_genres_language_epoch_and_repulsion() {
        let store = Store::default();
        let rock_song = AudioProfile {
            energy: 0.68,
            bass: 0.55,
            brightness: 0.48,
            tempo: 126.0,
            pulse: 0.62,
            mood: Mood::Active,
            vocal: Some(0.60),
            timbre: None,
        };
        let inst_song = AudioProfile {
            vocal: Some(0.10),
            ..rock_song
        };

        let mut wave_track = crate::api::Track::default();
        wave_track.id = "100".into();
        wave_track.genres = vec!["rusrock".into()];
        wave_track.wave_params = Some(crate::api::WaveTrackParams {
            bpm: 128.0,
            energy: 0.70,
            hue: None,
        });

        let recent_wave = vec![wave_track.clone(), wave_track.clone(), wave_track];
        let ctx_ru_rock = WaveContext::from_wave(
            &[
                "genre:rusrock".into(),
                "settingLanguage:russian".into(),
                "epoch:twenty-tens".into(),
            ],
            &recent_wave,
        );

        let genres_rock = vec!["rusrock".to_string()];
        let genres_rap = vec!["rusrap".to_string()];
        let sims = vec!["3315646".to_string()];
        let recent_ids: HashSet<String> = ["3315646".to_string()].into();
        let recent_names = HashSet::new();

        // Подходящий русский рок 2013 года с похожим артистом проходит с высоким баллом.
        let ok = score_wave_candidate_in(
            &store,
            100,
            "9000000002",
            &["453589".into()],
            &["Валентин Стрыкало".into()],
            false,
            false,
            false,
            Some(rock_song),
            &CandidateMeta {
                genres: &genres_rock,
                language: Some("russian"),
                year: Some(2013),
                similar_artists: &sims,
            },
            &ctx_ru_rock,
            &recent_ids,
            &recent_names,
            &[],
        );
        assert!(ok.is_some_and(|v| v >= WAVE_PASS), "expected pass, got {ok:?}");

        // Чужой жанр (рэп) в рок-волне отсекается.
        assert_eq!(
            score_wave_candidate_in(
                &store,
                100,
                "9000000003",
                &["4443004".into()],
                &["PHARAOH".into()],
                false,
                false,
                false,
                Some(rock_song),
                &CandidateMeta {
                    genres: &genres_rap,
                    language: Some("russian"),
                    year: Some(2016),
                    similar_artists: &[],
                },
                &ctx_ru_rock,
                &recent_ids,
                &recent_names,
                &[],
            ),
            None
        );

        // В «Без слов» (without-words) вокальный трек отсекается, инструментальный — допускается.
        let ctx_inst = WaveContext::from_wave(&["settingLanguage:without-words".into()], &[]);
        assert_eq!(
            score_wave_candidate_in(
                &store,
                100,
                "9000000002",
                &["453589".into()],
                &["Валентин Стрыкало".into()],
                true,
                false,
                false,
                Some(rock_song),
                &CandidateMeta {
                    genres: &genres_rock,
                    language: Some("russian"),
                    year: Some(2013),
                    similar_artists: &[],
                },
                &ctx_inst,
                &recent_ids,
                &recent_names,
                &[],
            ),
            None
        );
        let inst_ok = score_wave_candidate_in(
            &store,
            100,
            "9000000099",
            &[],
            &["Synth".into()],
            true,
            false,
            false,
            Some(inst_song),
            &CandidateMeta {
                genres: &[],
                language: Some("instrumental"),
                year: Some(2020),
                similar_artists: &[],
            },
            &ctx_inst,
            &recent_ids,
            &recent_names,
            &[],
        );
        assert!(inst_ok.is_some());

        // Несовместимый жанр в обычной волне (3+ треков с жанром в недавней истории) отсекается.
        let unseeded_ctx = WaveContext::from_wave(&["user:onyourwave".into()], &ctx_ru_rock_recent());
        assert_eq!(
            score_wave_candidate_in(
                &store,
                100,
                "9000000004",
                &["999".into()],
                &["Rap".into()],
                false,
                false,
                false,
                Some(rock_song),
                &CandidateMeta {
                    genres: &genres_rap,
                    language: Some("russian"),
                    year: Some(2020),
                    similar_artists: &[],
                },
                &unseeded_ctx,
                &HashSet::new(),
                &HashSet::new(),
                &[],
            ),
            None
        );

        // Отталкивание в текущей сессии снижает оценку.
        let mut repelled_ctx = unseeded_ctx;
        repelled_ctx.repelled_artists.insert("453589".into());
        let before = ok.unwrap();
        let after = score_wave_candidate_in(
            &store,
            100,
            "9000000002",
            &["453589".into()],
            &["Валентин Стрыкало".into()],
            false,
            false,
            false,
            Some(rock_song),
            &CandidateMeta {
                genres: &genres_rock,
                language: Some("russian"),
                year: Some(2013),
                similar_artists: &sims,
            },
            &repelled_ctx,
            &recent_ids,
            &recent_names,
            &[],
        )
        .unwrap();
        assert!(after < before - 2.0);
    }

    fn ctx_ru_rock_recent() -> Vec<crate::api::Track> {
        let mut t = crate::api::Track::default();
        t.id = "100".into();
        t.genres = vec!["rusrock".into()];
        vec![t.clone(), t.clone(), t]
    }
}
