#![cfg_attr(feature = "servidor-dedicado", allow(dead_code, unused_imports, unused_variables))]
//! Show the Lyrics Horizon para Horizon.
//!
//! Plays the songs the player puts in the "Mi Música" resource pack, with their synced lyrics
//! floating on screen (LRC files), a now-playing widget and keys to control it.
//!
//! How songs are found:
//! - The mod's `sounds.json` names 100 slots, `musica:cancion.1` .. `musica:cancion.100`,
//!   each the file `assets/musica/sounds/canciones/<n>.ogg` of any selected resource pack.
//!   Slots with no file are dropped by the game, as vanilla drops missing sounds.
//! - A client reload listener lists which `<n>.ogg` exist, so only real songs are played.
//! - `assets/musica/canciones/nombres.txt` (`<n>=Artista - Título`) names them.
//! - `assets/musica/letras/<n>.lrc` holds a song's synced lyrics (`[mm:ss.xx]line`).
//!
//! Text: every line the player reads comes from `assets/musica/lang` and follows the game's
//! language, English by default (see `lang`).
//!
//! Keys (`KEYS`, rebindable in the menu's Keys tab or Options > Controls): J menu,
//! M play/stop, N next, B previous, K show/hide lyrics, comma/period this song's lyrics
//! sooner/later, Y changes the playlist that plays, O photo.
//!
//! Playlists ("Mis listas", the menu's Listas tab): your own lists of songs, kept in
//! `horizon-mod-data/musica/listas.txt` (see `playlists`). When one is in use, next, previous,
//! shuffle, repeat and the song after each one only take its songs, in its order.
//!
//! License: MIT (see LICENSE).
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use mod_api::*;

#[macro_use]
mod lang;
pub mod playlists;
pub mod servidor;
mod online;
use playlists::Playlists;

const ID: &str = "musica";
/// Song slots declared in sounds.json.
const SLOTS: u32 = 100;

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// 1.19.7: the lock, or `None` when it is already held. Horizon can run one hook of this mod
/// inside another (a host call made from `client_tick_post` may fire the music event, a sound
/// event or a payload handler: "Hook, depth 1"). A nested hook that waited for a lock its
/// caller holds would never get it and would be killed at the 100 ms budget, so every hook
/// that can run nested skips its work instead of waiting.
fn try_lock<T>(m: &Mutex<T>) -> Option<std::sync::MutexGuard<'_, T>> {
    match m.try_lock() {
        Ok(g) => Some(g),
        Err(std::sync::TryLockError::Poisoned(e)) => Some(e.into_inner()),
        Err(std::sync::TryLockError::WouldBlock) => None,
    }
}

/// Whether a song plays, for hooks that must not touch the player's lock (the music event).
static SONG_ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

// ---------------------------------------------------------------- lyrics

/// One timed line of an LRC file.
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    /// When it starts, in milliseconds from the song's start.
    pub at: i64,
    pub text: String,
    /// When each word is sung, in ms from the line's start (enhanced LRC `<mm:ss.xx>` tags);
    /// empty when the file only times lines.
    pub words: Vec<i64>,
}

/// A song's lyrics and the tags its LRC file gives.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Lyrics {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub lines: Vec<Line>,
    /// The file's own `[offset:]`, in ms (already applied to the lines).
    pub offset: i64,
}

/// `mm:ss.xx` (or `mm:ss`, `mm:ss:xx`) in milliseconds.
fn parse_time(t: &str) -> Option<i64> {
    let (m, rest) = t.split_once(':')?;
    let m: i64 = m.trim().parse().ok()?;
    let rest = rest.replace(':', ".");
    let (s, frac) = rest.split_once('.').unwrap_or((&rest, ""));
    let s: i64 = s.trim().parse().ok()?;
    let ms = if frac.is_empty() {
        0
    } else {
        let digits: String = frac.chars().take(3).collect();
        let v: i64 = digits.parse().ok()?;
        match digits.len() {
            1 => v * 100,
            2 => v * 10,
            _ => v,
        }
    };
    Some(m * 60_000 + s * 1000 + ms)
}

/// Reads an LRC file: `[ti:]`, `[ar:]`, `[offset:]` tags and `[mm:ss.xx]` lines (several stamps
/// on one line repeat it). Lines come out in time order.
pub fn parse_lrc(text: &str) -> Lyrics {
    let mut lyrics = Lyrics::default();
    let mut offset = 0i64;
    for raw in text.lines() {
        let mut rest = raw.trim().trim_start_matches('\u{feff}');
        let mut stamps = Vec::new();
        while let Some(body) = rest.strip_prefix('[') {
            let Some(end) = body.find(']') else { break };
            let tag = &body[..end];
            rest = &body[end + 1..];
            if let Some(ms) = parse_time(tag) {
                stamps.push(ms);
            } else if let Some((k, v)) = tag.split_once(':') {
                let v = v.trim().to_string();
                match k.trim().to_ascii_lowercase().as_str() {
                    "ti" if !v.is_empty() => lyrics.title = Some(v),
                    "ar" if !v.is_empty() => lyrics.artist = Some(v),
                    "offset" => offset = v.parse().unwrap_or(0),
                    _ => {}
                }
            }
        }
        let (line, times) = word_times(rest);
        for at in stamps {
            let words = if times.is_empty() { Vec::new() } else { times.iter().map(|t| t - at).collect() };
            lyrics.lines.push(Line { at, text: line.clone(), words });
        }
    }
    // A positive offset shows lyrics sooner, as LRC players read it.
    for l in &mut lyrics.lines {
        l.at -= offset;
    }
    lyrics.offset = offset;
    lyrics.lines.sort_by_key(|l| l.at);
    lyrics
}

/// A line's text without its `<mm:ss.xx>` word tags, and each word's time when every word has one.
fn word_times(rest: &str) -> (String, Vec<i64>) {
    if !rest.contains('<') {
        return (rest.trim().to_string(), Vec::new());
    }
    let mut text = String::new();
    let mut times = Vec::new();
    let mut pending: Option<i64> = None;
    let mut in_word = false;
    let mut s = rest;
    let mut all = true;
    while !s.is_empty() {
        if let Some(body) = s.strip_prefix('<') {
            if let Some(end) = body.find('>') {
                if let Some(ms) = parse_time(&body[..end]) {
                    pending = Some(ms);
                    s = &body[end + 1..];
                    continue;
                }
            }
        }
        let c = s.chars().next().unwrap_or(' ');
        s = &s[c.len_utf8()..];
        if c.is_whitespace() {
            in_word = false;
            if !text.ends_with(' ') && !text.is_empty() {
                text.push(' ');
            }
            continue;
        }
        if !in_word {
            in_word = true;
            match pending.take().or(times.last().copied()) {
                Some(t) => times.push(t),
                None => all = false,
            }
        }
        text.push(c);
    }
    let text = text.trim().to_string();
    if !all || times.len() != text.split_whitespace().count() {
        times.clear();
    }
    (text, times)
}

/// Lines this close together are sung at the same time (a duet, a second voice).
const TOGETHER_MS: i64 = 40;

impl Lyrics {
    /// The index of the line showing at `ms`, if one has started.
    pub fn current(&self, ms: i64) -> Option<usize> {
        let n = self.lines.partition_point(|l| l.at <= ms);
        n.checked_sub(1)
    }

    /// The first and last line sung together with line `i` (same time stamp).
    pub fn group(&self, i: usize) -> (usize, usize) {
        let at = self.lines[i].at;
        let mut a = i;
        while a > 0 && (at - self.lines[a - 1].at).abs() <= TOGETHER_MS && !self.lines[a - 1].text.trim().is_empty() {
            a -= 1;
        }
        let mut b = i;
        while b + 1 < self.lines.len() && (self.lines[b + 1].at - at).abs() <= TOGETHER_MS && !self.lines[b + 1].text.trim().is_empty() {
            b += 1;
        }
        (a, b)
    }

    /// When the line after `i`'s group starts.
    pub fn next_at(&self, i: usize) -> Option<i64> {
        let at = self.lines[i].at;
        self.lines[i + 1..].iter().find(|l| l.at - at > TOGETHER_MS).map(|l| l.at)
    }
}

/// How many syllables a word has (vowel groups; each CJK character is one).
pub fn syllables(w: &str) -> usize {
    let mut n = 0;
    let mut in_vowel = false;
    for c in w.chars().flat_map(|c| c.to_lowercase()) {
        let wide = ('\u{3040}'..='\u{30ff}').contains(&c) || ('\u{4e00}'..='\u{9fff}').contains(&c) || ('\u{ac00}'..='\u{d7af}').contains(&c);
        if wide {
            n += 1;
            in_vowel = false;
            continue;
        }
        let v = "aeiouyáéíóúüàèìòùâêîôûäëïöãõ".contains(c);
        if v && !in_vowel {
            n += 1;
        }
        in_vowel = v;
    }
    n.max(1)
}

/// When each word of a line without word times is sung, in ms from the line's start: the
/// line's singing time shared out by syllables (a pause after a comma), each word then moved
/// onto the nearest jump in the music's loudness, where a syllable usually lands.
pub fn estimate_words(text: &str, span: i64, at: i64, energy: Option<&[u8]>) -> Vec<i64> {
    let words: Vec<&str> = text.split_whitespace().collect();
    if words.is_empty() {
        return Vec::new();
    }
    let weights: Vec<f32> = words
        .iter()
        .map(|w| syllables(w) as f32 + if w.ends_with([',', '.', ';', '?', '!', '…', '、', '。']) { 0.9 } else { 0.25 })
        .collect();
    let total: f32 = weights.iter().sum::<f32>().max(0.1);
    let mut out = Vec::with_capacity(words.len());
    let mut acc = 0.0f32;
    for w in &weights {
        out.push((span as f32 * 0.94 * acc / total) as i64);
        acc += w;
    }
    if let Some(e) = energy.filter(|e| e.len() > 4) {
        for k in 1..out.len() {
            let t = at + out[k];
            if t < 100 {
                continue;
            }
            let f = (t / 50) as usize;
            let mut best: Option<(i32, usize)> = None;
            for g in f.saturating_sub(2)..=(f + 2).min(e.len() - 1) {
                if g == 0 {
                    continue;
                }
                let rise = e[g] as i32 - e[g - 1] as i32;
                let score = rise * 4 - (g as i32 - f as i32).abs();
                if rise >= 2 && best.is_none_or(|(b, _)| score > b) {
                    best = Some((score, g));
                }
            }
            if let Some((_, g)) = best {
                let lo = out[k - 1] + 80;
                let hi = out.get(k + 1).map(|n| n - 80).unwrap_or(span);
                if lo <= hi {
                    out[k] = (g as i64 * 50 - at).clamp(lo, hi);
                }
            }
        }
    }
    for k in 1..out.len() {
        if out[k] < out[k - 1] {
            out[k] = out[k - 1];
        }
    }
    out
}

/// Word times for line `i`: the file's own, or an estimate from the syllables and the beat.
pub fn word_timing(lyrics: &Lyrics, i: usize, energy: Option<&Rhythm>) -> Vec<i64> {
    let line = &lyrics.lines[i];
    if !line.words.is_empty() {
        return line.words.clone();
    }
    estimate_words(&line.text, sung_span(lyrics, i), line.at, energy.map(|r| r.level.as_slice()))
}

// ---------------------------------------------------------------- library

/// How the song was identified, from `info/<n>.txt` (written by AGREGAR / PREPARAR_CANCIONES).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SongInfo {
    /// Where the lyrics came from: lrclib, netease, megalobiz, youtube, ia, manual, "tu .lrc"…
    pub source: String,
    /// 0..100 (100: you chose or wrote it); -1 when unknown.
    pub confidence: i32,
    /// palabra, linea, aproximada, instrumental, ninguna.
    pub kind: String,
    /// auto, revisar, manual, bloqueada, ninguna.
    pub state: String,
    pub locked: bool,
    /// "Artista - Título" as identified.
    pub identified: String,
}

pub fn parse_info(text: &str) -> SongInfo {
    let mut i = SongInfo { confidence: -1, ..Default::default() };
    for l in text.lines() {
        let Some((k, v)) = l.trim().trim_start_matches('\u{feff}').split_once('=') else { continue };
        let v = v.trim().to_string();
        match k.trim() {
            "fuente" => i.source = v,
            "confianza" => i.confidence = v.parse().unwrap_or(-1),
            "tipo" => i.kind = v,
            "estado" => i.state = v,
            "bloqueada" => i.locked = v == "1",
            "identificada" => i.identified = v,
            _ => {}
        }
    }
    i
}

impl SongInfo {
    pub fn instrumental(&self) -> bool {
        self.kind == "instrumental"
    }
    pub fn mine(&self) -> bool {
        self.state == "manual" || self.confidence >= 100
    }
    /// Needs a look in PREPARAR_CANCIONES: little confidence or nothing found.
    pub fn to_check(&self) -> bool {
        !self.instrumental() && !self.mine() && (self.kind == "ninguna" || (0..70).contains(&self.confidence))
    }
}

/// A song the packs supply.
#[derive(Clone, Debug, Default)]
pub struct Song {
    pub slot: u32,
    pub name: String,
    pub lyrics: Option<Lyrics>,
    pub duration: Option<i64>,
    pub energy: Option<Arc<Rhythm>>,
    pub info: Option<SongInfo>,
}

impl Song {
    pub fn instrumental(&self) -> bool {
        self.info.as_ref().is_some_and(|i| i.instrumental())
    }
}

/// What the last resource load found, published by the reload listeners.
#[derive(Default)]
struct Library {
    slots: Vec<u32>,
    names: BTreeMap<u32, String>,
    lyrics: BTreeMap<u32, Lyrics>,
    /// Song lengths in ms, read from the .ogg files.
    durations: BTreeMap<u32, i64>,
    /// Loudness per 50 ms, from `ritmo/<n>.txt`.
    energy: BTreeMap<u32, Arc<Rhythm>>,
    /// How each song was identified.
    info: BTreeMap<u32, SongInfo>,
}

static LIBRARY: Mutex<Library> = Mutex::new(Library {
    slots: Vec::new(),
    names: BTreeMap::new(),
    lyrics: BTreeMap::new(),
    durations: BTreeMap::new(),
    energy: BTreeMap::new(),
    info: BTreeMap::new(),
});

/// `musica:12` (from `canciones/12.ogg`) is slot 12.
fn slot_of(id: &Identifier) -> Option<u32> {
    if id.namespace() != ID {
        return None;
    }
    let n: u32 = id.path().parse().ok()?;
    (1..=SLOTS).contains(&n).then_some(n)
}

/// `nombres.txt`: `12=Artista - Título` per line; `#` starts a comment.
pub fn parse_names(text: &str) -> BTreeMap<u32, String> {
    text.lines()
        .filter_map(|l| {
            let l = l.trim().trim_start_matches('\u{feff}');
            if l.starts_with('#') {
                return None;
            }
            let (n, name) = l.split_once('=')?;
            let n: u32 = n.trim().parse().ok()?;
            let name = name.trim();
            (!name.is_empty()).then(|| (n, name.to_string()))
        })
        .collect()
}

struct NameFiles;
impl ClientReloadListener for NameFiles {
    fn prepare(&self, cx: &ClientReloadContext) -> Result<Box<dyn ReloadApply>, ReloadResourceError> {
        let mut names = BTreeMap::new();
        for id in cx.list() {
            if id.namespace() == ID && id.path() == "nombres" {
                if let Some(bytes) = cx.read(id) {
                    names = parse_names(&String::from_utf8_lossy(bytes));
                }
            }
        }
        Ok(<dyn ReloadApply>::new(move || { let mut lib = lock(&LIBRARY); lib.names = names; lib.refresh_slots(); }))
    }
}

struct LyricFiles;
impl ClientReloadListener for LyricFiles {
    fn prepare(&self, cx: &ClientReloadContext) -> Result<Box<dyn ReloadApply>, ReloadResourceError> {
        let mut lyrics = BTreeMap::new();
        for id in cx.list() {
            if let (Some(n), Some(bytes)) = (slot_of(id), cx.read(id)) {
                let parsed = parse_lrc(&String::from_utf8_lossy(bytes));
                if !parsed.lines.is_empty() || parsed.title.is_some() {
                    lyrics.insert(n, parsed);
                }
            }
        }
        Ok(<dyn ReloadApply>::new(move || { let mut lib = lock(&LIBRARY); lib.lyrics = lyrics; lib.refresh_slots(); }))
    }
}

struct InfoFiles;
impl ClientReloadListener for InfoFiles {
    fn prepare(&self, cx: &ClientReloadContext) -> Result<Box<dyn ReloadApply>, ReloadResourceError> {
        let mut info = BTreeMap::new();
        for id in cx.list() {
            if let (Some(n), Some(bytes)) = (slot_of(id), cx.read(id)) {
                info.insert(n, parse_info(&String::from_utf8_lossy(bytes)));
            }
        }
        Ok(<dyn ReloadApply>::new(move || { let mut lib = lock(&LIBRARY); lib.info = info; lib.refresh_slots(); }))
    }
}

struct RhythmFiles;
impl ClientReloadListener for RhythmFiles {
    fn prepare(&self, cx: &ClientReloadContext) -> Result<Box<dyn ReloadApply>, ReloadResourceError> {
        let mut energy = BTreeMap::new();
        for id in cx.list() {
            if let (Some(n), Some(bytes)) = (slot_of(id), cx.read(id)) {
                let e = Rhythm::parse(bytes);
                if !e.level.is_empty() {
                    energy.insert(n, Arc::new(e));
                }
            }
        }
        Ok(<dyn ReloadApply>::new(move || { let mut lib = lock(&LIBRARY); lib.energy = energy; lib.refresh_slots(); }))
    }
}

impl Library {
    /// The songs are the slots any small file names (nombres, letras, ritmo, info): the
    /// .ogg files themselves are never read, so slow PCs never copy the whole music folder
    /// into the mod's memory. The length comes from the rhythm file (one digit per 50 ms).
    fn refresh_slots(&mut self) {
        let mut slots: Vec<u32> = self
            .names
            .keys()
            .chain(self.lyrics.keys())
            .chain(self.energy.keys())
            .chain(self.info.keys())
            .copied()
            .filter(|n| (1..=SLOTS).contains(n))
            .collect();
        slots.sort_unstable();
        slots.dedup();
        self.slots = slots;
        self.durations = self
            .energy
            .iter()
            .filter(|(_, e)| e.level.len() > 20)
            .map(|(&n, e)| (n, e.level.len() as i64 * 50))
            .collect();
    }
}

fn songs() -> Vec<Song> {
    // 1.17.0: on a server with songs, its songs are the library.
    if servidor::active() {
        return servidor::songs();
    }
    let lib = lock(&LIBRARY);
    lib.slots
        .iter()
        .map(|&slot| {
            let lyrics = lib.lyrics.get(&slot).cloned();
            let name = lib.names.get(&slot).cloned().unwrap_or_else(|| {
                match lyrics.as_ref().map(|l| (l.artist.clone(), l.title.clone())) {
                    Some((Some(a), Some(t))) => format!("{a} - {t}"),
                    Some((None, Some(t))) => t,
                    _ => tr!("musica.ui.song_n", slot),
                }
            });
            let duration = lib.durations.get(&slot).copied();
            let energy = lib.energy.get(&slot).cloned();
            let info = lib.info.get(&slot).cloned();
            // An instrumental keeps no lyrics, even if an old .lrc is left.
            let lyrics = if info.as_ref().is_some_and(|i| i.instrumental()) { None } else { lyrics };
            Song { slot, name, lyrics, duration, energy, info }
        })
        .collect()
}

// ---------------------------------------------------------------- settings

pub fn settings() -> Vec<SettingSpec> {
    let k = |key: &str| format!("musica.setting.{key}");
    let tip = |key: &str| format!("musica.setting.{key}.tooltip");
    vec![
        SettingSpec::range("volume", k("volume"), 0.0, 100.0, 5.0, 100.0).tooltip(tip("volume")),
        SettingSpec::toggle("lyrics", k("lyrics"), true).tooltip(tip("lyrics")),
        SettingSpec::choice(
            "lyrics_style",
            k("lyrics_style"),
            STYLE_KEYS.iter().map(|s| k(&format!("style.{s}"))).collect::<Vec<_>>(),
            1,
        )
        .tooltip(tip("lyrics_style")),
        SettingSpec::range("rhythm", k("rhythm"), 0.0, 100.0, 10.0, 60.0).tooltip(tip("rhythm")),
        SettingSpec::choice("rhythm_fx", k("rhythm_fx"), FX_KEYS.iter().map(|s| k(&format!("fx.{s}"))).collect::<Vec<_>>(), 14)
            .tooltip(tip("rhythm_fx")),
        SettingSpec::choice(
            "rhythm_source",
            k("rhythm_source"),
            SOURCE_KEYS.iter().map(|s| k(&format!("source.{s}"))).collect::<Vec<_>>(),
            0,
        )
        .tooltip(tip("rhythm_source")),
        SettingSpec::choice("visualizer", k("visualizer"), [k("vis.off"), k("vis.top"), k("vis.bottom")], 0)
            .tooltip(tip("visualizer")),
        SettingSpec::toggle("title_no_lyrics", k("title_no_lyrics"), true).tooltip(tip("title_no_lyrics")),
        SettingSpec::choice("lyrics_font", k("lyrics_font"), FONT_KEYS.iter().map(|s| k(&format!("font.{s}"))).collect::<Vec<_>>(), 0)
            .tooltip(tip("lyrics_font")),
        SettingSpec::choice("lyrics_ttf", k("lyrics_ttf"), TTF_KEYS.iter().map(|s| format!("musica.ttf.{s}")).collect::<Vec<_>>(), 0)
            .tooltip(tip("lyrics_ttf")),
        SettingSpec::toggle("banner", k("banner"), true).tooltip(tip("banner")),
        SettingSpec::range("lyrics_offset", k("lyrics_offset"), -2000.0, 2000.0, 50.0, 0.0)
            .tooltip(tip("lyrics_offset")),
        SettingSpec::range("lyrics_distance", k("lyrics_distance"), 2.0, 12.0, 0.5, 5.0)
            .tooltip(tip("lyrics_distance")),
        SettingSpec::range("lyrics_lines", k("lyrics_lines"), 1.0, 6.0, 1.0, 3.0).tooltip(tip("lyrics_lines")),
        SettingSpec::choice(
            "lyrics_place",
            k("lyrics_place"),
            [k("place.top"), k("place.middle"), k("place.bottom")],
            2,
        )
        .tooltip(tip("lyrics_place")),
        SettingSpec::range("lyrics_size", k("lyrics_size"), 0.5, 5.0, 0.25, 2.0).tooltip(tip("lyrics_size")),
        SettingSpec::toggle("lyrics_dodge", k("lyrics_dodge"), true).tooltip(tip("lyrics_dodge")),
        SettingSpec::choice(
            "lyrics_color",
            k("lyrics_color"),
            COLOR_KEYS.iter().map(|s| k(&format!("color.{s}"))).collect::<Vec<_>>(),
            0,
        )
        .tooltip(tip("lyrics_color")),
        SettingSpec::toggle("lyrics_box", k("lyrics_box"), false).tooltip(tip("lyrics_box")),
        SettingSpec::toggle("lyrics_context", k("lyrics_context"), true).tooltip(tip("lyrics_context")),
        SettingSpec::toggle("widget", k("widget"), true).tooltip(tip("widget")),
        SettingSpec::choice("widget_corner", k("widget_corner"), [k("corner.left"), k("corner.right")], 0)
            .tooltip(tip("widget_corner")),
        SettingSpec::toggle("shuffle", k("shuffle"), false).tooltip(tip("shuffle")),
        SettingSpec::choice(
            "repeat",
            k("repeat"),
            [k("repeat.all"), k("repeat.one"), k("repeat.off")],
            0,
        )
        .tooltip(tip("repeat")),
        SettingSpec::toggle("mute_game_music", k("mute_game_music"), true).tooltip(tip("mute_game_music")),
        SettingSpec::toggle("server_mute", k("server_mute"), false).tooltip(tip("server_mute")),
        SettingSpec::toggle("quiet_in_menu", k("quiet_in_menu"), true).tooltip(tip("quiet_in_menu")),
        SettingSpec::range("menu_volume", k("menu_volume"), 0.0, 100.0, 5.0, 10.0).tooltip(tip("menu_volume")),
        SettingSpec::range("widget_x", k("widget_x"), 0.0, 100.0, 5.0, 0.0).tooltip(tip("widget_x")),
        SettingSpec::range("widget_y", k("widget_y"), 0.0, 100.0, 5.0, 0.0).tooltip(tip("widget_y")),
        SettingSpec::range("lyrics_opacity", k("lyrics_opacity"), 10.0, 100.0, 10.0, 100.0).tooltip(tip("lyrics_opacity")),
        SettingSpec::toggle("crossfade", k("crossfade"), true).tooltip(tip("crossfade")),
        SettingSpec::toggle("jukebox_listen", k("jukebox_listen"), true).tooltip(tip("jukebox_listen")),
        SettingSpec::range("jukebox_range", k("jukebox_range"), 8.0, 96.0, 4.0, 24.0).tooltip(tip("jukebox_range")),
        SettingSpec::choice("world_layout", k("world_layout"), LAYOUT_KEYS.iter().map(|s| k(&format!("layout.{s}"))).collect::<Vec<_>>(), 0)
            .tooltip(tip("world_layout")),
        SettingSpec::choice("world_facing", k("world_facing"), FACING_KEYS.iter().map(|s| k(&format!("facing.{s}"))).collect::<Vec<_>>(), 0)
            .tooltip(tip("world_facing")),
        SettingSpec::range("camera_sway", k("camera_sway"), 0.0, 10.0, 1.0, 0.0).tooltip(tip("camera_sway")),
        SettingSpec::toggle("dodge_f3", k("dodge_f3"), true).tooltip(tip("dodge_f3")),
        SettingSpec::toggle("sparks", k("sparks"), false).tooltip(tip("sparks")),
        SettingSpec::choice("menu_theme", k("menu_theme"), THEME_KEYS.iter().map(|s| k(&format!("theme.{s}"))).collect::<Vec<_>>(), 0)
            .tooltip(tip("menu_theme")),
    ]
}

/// Where the floating lines appear around you.
const LAYOUT_KEYS: [&str; 7] = ["front", "left", "right", "ring", "above", "map", "scatter"];
/// Which way they look: at you, or fixed in the world like a sign (seen from the side as you move).
const FACING_KEYS: [&str; 3] = ["you", "fixed", "angled"];
/// The menu's colours (setting "menu_theme").
const THEME_KEYS: [&str; 7] = ["purple", "ocean", "sunset", "forest", "carbon", "candy", "gold"];

const STYLE_KEYS: [&str; 34] = [
    "classic", "karaoke", "bounce", "wave", "neon", "cinema", "typewriter", "fire", "glitch", "rainbow", "outline", "giant",
    "heartbeat", "rain", "disco", "echo", "matrix", "explosion", "retro", "shine", "swing", "hologram", "longshadow",
    "gradient", "bubble", "ice", "gold", "ink", "quake", "spiral", "flyin", "ghost", "sticker", "pulse",
];
const COLOR_KEYS: [&str; 15] = ["white", "gold", "aqua", "pink", "green", "red", "purple", "orange", "lime", "coral", "lavender", "mint", "sky", "magenta", "rainbow"];
/// Plain 0xRRGGBB colours of the "lyrics_color" choice; the last choice is the rainbow.
const COLORS: [u32; 14] = [0xFFFFFF, 0xFFD24A, 0x55FFFF, 0xFF7AD9, 0x6CFF6C, 0xFF5555, 0xC28BFF, 0xFFA040, 0xC6FF3A, 0xFF8A70, 0xD6B8FF, 0x8CFFD0, 0x8CC8FF, 0xFF40C0];

/// The translated name of choice `i` of a setting whose options are `musica.setting.<family>.<key>`.
pub fn option_name(family: &str, keys: &[&str], i: usize) -> &'static str {
    tr!(&format!("musica.setting.{family}.{}", keys[i.min(keys.len() - 1)]))
}

/// The name of real font `i` (TTF_KEYS).
pub fn ttf_name(i: usize) -> &'static str {
    tr!(&format!("musica.ttf.{}", TTF_KEYS[i.min(TTF_KEYS.len() - 1)]))
}

fn hsv(h: f32) -> u32 {
    let h = h.rem_euclid(1.0) * 6.0;
    let x = 1.0 - (h % 2.0 - 1.0).abs();
    let (r, g, b) = match h as u32 {
        0 => (1.0, x, 0.0),
        1 => (x, 1.0, 0.0),
        2 => (0.0, 1.0, x),
        3 => (0.0, x, 1.0),
        4 => (x, 0.0, 1.0),
        _ => (1.0, 0.0, x),
    };
    let c = |v: f32| ((v * 0.55 + 0.45) * 255.0) as u32; // pastel, readable
    (c(r) << 16) | (c(g) << 8) | c(b)
}

fn argb(rgb: u32, alpha: f32) -> u32 {
    // Vanilla draws nothing below alpha 4; keep a fading line visible to the end.
    let a = (alpha.clamp(0.0, 1.0) * 255.0) as u32;
    (a.max(5) << 24) | (rgb & 0xFF_FFFF)
}

/// Mixes two 0xRRGGBB colours, `t` of the way from `a` to `b`.
fn mix(a: u32, b: u32, t: f32) -> u32 {
    let t = t.clamp(0.0, 1.0);
    let ch = |s: u32| {
        let x = ((a >> s) & 0xFF) as f32;
        let y = ((b >> s) & 0xFF) as f32;
        ((x + (y - x) * t) as u32) << s
    };
    ch(16) | ch(8) | ch(0)
}

fn clock(ms: i64) -> String {
    let s = ms.max(0) / 1000;
    format!("{}:{:02}", s / 60, s % 60)
}

// ---------------------------------------------------------------- player

#[derive(Default)]
struct Playing {
    /// 1.26.0: a YouTube video's position as the companion last reported it.
    online_ms: Option<i64>,
    song: Song,
    sound: Option<SoundRef>,
    /// Ticks spent waiting for the sound to start.
    ticks: u64,
    /// `host.millis()` when the sound actually became audible.
    start: Option<u64>,
    /// `host.millis()` when a server PCM sound was submitted to the audio queue.
    queued_at: Option<u64>,
    /// Server songs can begin at a non-zero position; local songs leave this at zero.
    offset_ms: i64,
    /// Milliseconds the game spent paused since then (the sound waits with it).
    paused: u64,
    /// When the current pause began.
    pause_at: Option<u64>,
    /// Turned down while the pause menu shows in multiplayer (the game doesn't pause there).
    quiet: bool,
    /// 1.21.0: the volume it was turned down to (the setting may change meanwhile).
    quiet_vol: f32,
    /// It started quiet and turns up once it plays (smooth change of song).
    fade_in: bool,
    /// The next song already started over its last seconds.
    ending: bool,
    /// 1.22.0: a server song, played through one continuous audio stream.
    stream: Option<servidor::Stream>,
}

impl Playing {
    /// Stops its sound, and the server segment waiting to start if there is one.
    fn stop_all(&mut self, host: &dyn ClientHost) {
        if let Some(s) = self.sound {
            s.stop(host);
        }
        if let Some(st) = self.stream.as_mut() {
            st.stop();
        }
    }

    /// How far into the song we are, by the game's clock, pauses left out.
    fn ms(&self, now: u64) -> i64 {
        // 1.22.0: a server song knows exactly what is heard.
        if let Some(st) = &self.stream {
            return st.ms(now);
        }
        // 1.26.0: a YouTube video: its last reported position, moved on smoothly by the
        // game's clock until the next report (no 200 ms jumps in the lyrics).
        if let Some(ms) = self.online_ms {
            let Some(start) = self.start else { return ms };
            let since = self.pause_at.unwrap_or(now).saturating_sub(start).min(1500) as i64;
            return ms.saturating_add(since);
        }
        let Some(start) = self.start else { return 0 };
        let end = self.pause_at.unwrap_or(now);
        self.offset_ms.saturating_add(end.saturating_sub(start).saturating_sub(self.paused) as i64)
    }
}

#[derive(Default)]
struct Player {
    /// 1.26.0: the YouTube companion session, when one is on.
    online: Option<online::Session>,
    online_counter: u64,
    online_stopped_at: Option<u64>,
    /// A local song waiting for the YouTube player to stop first.
    pending_local: Option<(Song, u64)>,
    now: Option<Playing>,
    /// Position in the play order.
    index: usize,
    order: Vec<u32>,
    seed: u64,
    /// A message shown briefly ("No hay canciones…"), with ticks left.
    toast: Option<(String, u32)>,
    /// 1.23.2: the face shown on the notice (who put the song), if any.
    toast_face: Option<u128>,
    /// Client ticks, for the toast and randomness.
    tick: u64,
    /// Lyric lines floating in the world.
    floating: Vec<Floating>,
    /// The lyric line last put in the world, and of which song.
    placed: Option<(u32, usize)>,
    spawned: u32,
    /// `host.millis()` when the pause menu, or a screen opened from it, was last drawn.
    pause_menu_seen: u64,
    /// 1.20.0: a game screen (pause menu, options, chest, furnace…) is open.
    in_pause_menus: bool,
    /// Songs fading out after a change, stopped for good when the menu closes the game.
    old: Vec<(SoundRef, u64)>,
    /// 1.22.0: server songs' streams fading out after a stop or a change.
    old_streams: Vec<(servidor::Stream, u64)>,
    /// Lyric delay for one song, changed live with the , and . keys (ms, + shows sooner).
    pub song_offset: BTreeMap<u32, i64>,
    /// 1.16.0: those delays as kept between sessions (OFFSETS_FILE), and whether it was read.
    saved_offsets: Vec<SavedOffset>,
    offsets_state: ListsState,
    /// Your playlists, read from their file on the first tick.
    pub lists: Playlists,
    lists_state: ListsState,
    /// The song playing isn't in the play order (a list was just chosen, or a song outside the
    /// list was picked): the next one is the order's first.
    fresh: bool,
    /// What the playlist has to say, shown once the next song starts.
    note: Option<String>,
    /// The last thing said about the list in use (list, songs missing), so it is said once.
    warned: Option<(usize, usize)>,
}

/// Whether the playlists file was read.
#[derive(Default, Clone, Copy, PartialEq)]
enum ListsState {
    #[default]
    Unread,
    Read,
    /// It couldn't be read (at this tick): nothing is saved over it until it is.
    Failed(u64),
}

/// 1.16.0: the , and . delays are kept in this file of the mod's data folder.
const OFFSETS_FILE: &str = "desfases.txt";

/// A song's , / . delay kept between sessions. It is kept apart from the song's .lrc and remembers
/// the `[offset:]` the .lrc had when it was set: once that changes (the delay was saved in
/// PREPARAR_CANCIONES, or the lyrics were replaced) the kept delay is dropped, so it never
/// counts twice.
#[derive(Clone, Debug, PartialEq)]
pub struct SavedOffset {
    pub name: String,
    /// The .lrc's own `[offset:]` (ms) when the delay was set.
    pub lrc: i64,
    /// The delay (ms, + shows sooner).
    pub delta: i64,
}

/// Reads OFFSETS_FILE: `delay<TAB>lrc offset<TAB>song name` lines; `#` lines and anything
/// unreadable are skipped.
pub fn parse_offsets(text: &str) -> Vec<SavedOffset> {
    text.lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .filter_map(|l| {
            let mut it = l.splitn(3, '\t');
            let delta = it.next()?.trim().parse::<i64>().ok()?;
            let lrc = it.next()?.trim().parse::<i64>().ok()?;
            let name = it.next()?.trim().to_string();
            (!name.is_empty() && delta != 0).then_some(SavedOffset { name, lrc, delta: delta.clamp(-10_000, 10_000) })
        })
        .collect()
}

pub fn serialize_offsets(saved: &[SavedOffset]) -> String {
    let mut s = String::from("# Show the Lyrics Horizon: , / . lyric delay per song (ms<TAB>.lrc offset<TAB>name).\n");
    for o in saved {
        s.push_str(&format!("{}\t{}\t{}\n", o.delta, o.lrc, o.name.replace(['\n', '\r', '\t'], " ")));
    }
    s
}

/// The kept delay of song `name` whose .lrc now has `[offset:]` `lrc`: Some(delay) while the
/// .lrc is as it was, Some(0) (drop it) once its offset changed, None when nothing is kept.
pub fn saved_delta(saved: &[SavedOffset], name: &str, lrc: i64) -> Option<i64> {
    let o = saved.iter().find(|o| o.name.trim().eq_ignore_ascii_case(name.trim()))?;
    Some(if o.lrc == lrc { o.delta } else { 0 })
}

/// How long the change of song takes (ticks): the old one fades out as the new one fades in.
const FADE_OUT_TICKS: u32 = 16;
/// 1.26.0: how long a local song waits for the YouTube player to stop (it checks 5 times a second).
const ONLINE_HANDOFF_MS: u64 = 1200;
const FADE_IN_TICKS: u32 = 14;
/// The next song starts this long before the end of the one playing.
const CROSSFADE_MS: i64 = 1600;

/// A lyric line hanging in the world where it appeared.
struct Floating {
    line: usize,
    pos: [f64; 3],
    /// Song time (ms) it appeared at.
    born: i64,
    /// Song time it stopped being the current line.
    replaced: Option<i64>,
    /// Song time it fell out of the lines kept (it fades from then).
    old_since: Option<i64>,
    hue: f32,
    /// Fixed in the world: the direction the line runs along (horizontal, unit length).
    along: Option<[f64; 3]>,
}

#[derive(Default)]
struct Musica {
    player: Mutex<Player>,
    menu: Mutex<menu::Menu>,
}


impl Player {
    fn random(&mut self) -> u64 {
        self.seed = self.seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407 ^ self.tick);
        self.seed >> 33
    }

    /// The play order over the songs that can play (the list in use, or all), shuffled when asked.
    fn rebuild_order(&mut self, all: &[Song], shuffle: bool) {
        let pool = self.pool(all);
        self.order_from(pool, shuffle);
    }

    fn order_from(&mut self, pool: Vec<u32>, shuffle: bool) {
        let current = self.now.as_ref().map(|p| p.song.slot);
        self.order = pool;
        if shuffle {
            let mut order = std::mem::take(&mut self.order);
            playlists::shuffle(&mut order, || self.random());
            self.order = order;
        }
        self.fresh = false;
        if let Some(slot) = current {
            match self.order.iter().position(|&s| s == slot) {
                Some(i) => self.index = i,
                None => {
                    self.index = 0;
                    self.fresh = true;
                }
            }
        }
        if self.index >= self.order.len() {
            self.index = 0;
        }
    }

    /// The slots that can play now: the list in use, in its order, or every song. A list with
    /// none of its songs in the pack falls back to every song, and says so.
    fn pool(&mut self, all: &[Song]) -> Vec<u32> {
        let every = || all.iter().map(|s| s.slot).collect::<Vec<u32>>();
        let Some(i) = self.lists.active else {
            self.warned = None;
            return every();
        };
        let Some(list) = self.lists.lists.get(i) else {
            self.lists.active = None;
            return every();
        };
        let library: Vec<(u32, String)> = all.iter().map(|s| (s.slot, s.name.clone())).collect();
        let (slots, missing) = playlists::pool(list, &library);
        let name = list.name.clone();
        if slots.is_empty() {
            if !all.is_empty() && self.warned != Some((i, usize::MAX)) {
                self.warned = Some((i, usize::MAX));
                self.note = Some(if list.songs.is_empty() {
                    tr!("musica.ui.list_empty_all", name)
                } else {
                    tr!("musica.ui.list_gone_all", name)
                });
            }
            return every();
        }
        if missing > 0 && self.warned != Some((i, missing)) {
            self.note = Some(tr!("musica.ui.list_missing", name, missing));
        }
        self.warned = Some((i, missing));
        slots
    }

    /// Reads the playlists file the first time (and again a while after a failed read).
    fn ensure_lists(&mut self, host: &dyn ClientHost) {
        match self.lists_state {
            ListsState::Read => return,
            ListsState::Failed(at) if self.tick < at + 200 => return,
            _ => {}
        }
        let read = ConfigPath::new(playlists::FILE).and_then(|p| host.data_files().read(&p));
        match read {
            Ok(bytes) => {
                self.lists = Playlists::parse(&String::from_utf8_lossy(&bytes));
                self.lists_state = ListsState::Read;
            }
            Err(ConfigFileError::NotFound) => self.lists_state = ListsState::Read,
            Err(_) => {
                if self.lists_state == ListsState::Unread {
                    self.toast(tr!("musica.ui.lists_read_failed"));
                }
                self.lists_state = ListsState::Failed(self.tick);
            }
        }
    }

    /// Whether the lists can be changed now (their file was read, so nothing is lost).
    fn lists_ready(&mut self, host: &dyn ClientHost) -> bool {
        self.ensure_lists(host);
        if self.lists_state != ListsState::Read {
            self.toast(tr!("musica.ui.lists_not_ready"));
            return false;
        }
        true
    }

    /// Writes the lists to their file; `reorder` makes the play order again from the list in
    /// use (otherwise the next song notices on its own when the list's songs changed).
    fn lists_changed(&mut self, host: &dyn ClientHost, reorder: bool) {
        if self.lists_state == ListsState::Read {
            let text = self.lists.serialize();
            let saved = ConfigPath::new(playlists::FILE).and_then(|p| host.data_files().write(&p, text.as_bytes()));
            if saved.is_err() {
                self.toast(tr!("musica.ui.lists_save_failed"));
            }
        }
        if !reorder {
            return;
        }
        let all = songs();
        self.rebuild_order(&all, host.setting_bool("shuffle").unwrap_or(false));
    }

    /// Plays list `which` (None: all the songs) from now on.
    fn use_list(&mut self, host: &dyn ClientHost, which: Option<usize>) {
        self.lists.active = which.filter(|&i| i < self.lists.lists.len());
        self.warned = None;
        self.lists_changed(host, true);
        let text = match self.lists.active.and_then(|i| self.lists.lists.get(i)) {
            Some(l) => tr!("musica.ui.list_now", l.name),
            None => tr!("musica.ui.list_all").to_string(),
        };
        match self.note.take() {
            Some(n) => self.toast(&n),
            None => self.toast(&text),
        }
    }

    /// The Y key: the next list (all the songs, then each list, round again).
    fn cycle_list(&mut self, host: &dyn ClientHost) {
        if !self.lists_ready(host) {
            return;
        }
        if self.lists.lists.is_empty() {
            let menu = bound_key(host, "menu").map(|k| format!(" ({k})")).unwrap_or_default();
            self.toast(&tr!("musica.ui.no_lists_yet", menu));
            return;
        }
        let next = match self.lists.active {
            None => Some(0),
            Some(i) if i + 1 < self.lists.lists.len() => Some(i + 1),
            Some(_) => None,
        };
        self.use_list(host, next);
    }

    fn stop(&mut self, host: &dyn ClientHost) {
        self.stop_online(host);
        self.pending_local = None;
        self.floating.clear();
        self.placed = None;
        if let Some(mut p) = self.now.take() {
            p.stop_all(host);
        }
        for (s, _) in self.old.drain(..) {
            s.stop(host);
        }
        for (mut st, _) in self.old_streams.drain(..) {
            st.stop();
        }
    }

    /// Lets go of the song playing: fading out over `ticks` when smooth changes are on.
    fn release(&mut self, host: &dyn ClientHost, ticks: u32) {
        self.stop_online(host);
        if !host.setting_bool("crossfade").unwrap_or(true) || ticks == 0 {
            if let Some(mut p) = self.now.take() {
                p.stop_all(host);
            }
        } else if let Some(mut p) = self.now.take() {
            if let Some(st) = p.stream.take() {
                if st.playing() {
                    self.old_streams.push((st, host.millis()));
                } else {
                    let mut st = st;
                    st.stop();
                }
            }
            if let Some(s) = p.sound {
                if p.start.is_some() && p.pause_at.is_none() {
                    s.fade(host, 0.0, ticks);
                    self.old.push((s, host.millis()));
                } else {
                    s.stop(host);
                }
            }
        }
        self.floating.clear();
        self.placed = None;
    }

    /// The live delay of the song playing: the global setting plus this song's own.
    fn offset_of(&self, host: &dyn ClientHost, slot: u32) -> i64 {
        host.setting_f64("lyrics_offset").unwrap_or(0.0) as i64 + self.song_offset.get(&slot).copied().unwrap_or(0)
    }

    /// The , and . keys: the lyrics of this song sooner (+) or later (-). 1.16.0: kept for the
    /// next sessions too (see SavedOffset).
    fn nudge_song(&mut self, host: &dyn ClientHost, by: i64) {
        let Some((slot, name, lrc)) = self.now.as_ref().map(|p| (p.song.slot, p.song.name.clone(), p.song.lyrics.as_ref().map_or(0, |l| l.offset))) else {
            self.toast(tr!("musica.ui.offset_need_song"));
            return;
        };
        // 1.26.0: a video's delay is kept under its video id, not its changing title.
        let name = self.online.as_ref().map(|session| session.offset_name()).unwrap_or(name);
        let v = self.song_offset.entry(slot).or_insert(0);
        *v = (*v + by).clamp(-10_000, 10_000);
        let v = *v;
        let what = if v == 0 { tr!("musica.ui.offset_exact").to_string() } else if v > 0 { tr!("musica.ui.offset_sooner", format!("{:.2}", v as f64 / 1000.0)) } else { tr!("musica.ui.offset_later", format!("{:.2}", -v as f64 / 1000.0)) };
        // What to write in PREPARAR's offset box: the .lrc's own offset with this delay on top.
        self.toast(&tr!("musica.ui.offset_toast", what, format!("{:+}", lrc + v)));
        self.keep_offset(host, &name, lrc, v);
    }

    /// Reads the kept delays the first time (and again a while after a failed read).
    fn ensure_offsets(&mut self, host: &dyn ClientHost) {
        match self.offsets_state {
            ListsState::Read => return,
            ListsState::Failed(at) if self.tick < at + 200 => return,
            _ => {}
        }
        match ConfigPath::new(OFFSETS_FILE).and_then(|p| host.data_files().read(&p)) {
            Ok(bytes) => {
                self.saved_offsets = parse_offsets(&String::from_utf8_lossy(&bytes));
                self.offsets_state = ListsState::Read;
            }
            Err(ConfigFileError::NotFound) => self.offsets_state = ListsState::Read,
            Err(_) => self.offsets_state = ListsState::Failed(self.tick),
        }
    }

    /// Keeps (or with 0 forgets) the delay of song `name` and writes the file.
    fn keep_offset(&mut self, host: &dyn ClientHost, name: &str, lrc: i64, delta: i64) {
        self.ensure_offsets(host);
        if self.offsets_state != ListsState::Read {
            return;
        }
        self.saved_offsets.retain(|o| !o.name.trim().eq_ignore_ascii_case(name.trim()));
        if delta != 0 {
            self.saved_offsets.push(SavedOffset { name: name.trim().to_string(), lrc, delta });
        }
        let text = serialize_offsets(&self.saved_offsets);
        if ConfigPath::new(OFFSETS_FILE).and_then(|p| host.data_files().write(&p, text.as_bytes())).is_err() {
            self.toast(tr!("musica.ui.offset_save_failed"));
        }
    }

    /// A song starts: its kept delay comes back, unless its .lrc changed since (then it goes).
    fn restore_offset(&mut self, host: &dyn ClientHost, song: &Song) {
        if self.song_offset.contains_key(&song.slot) {
            return;
        }
        self.ensure_offsets(host);
        let lrc = song.lyrics.as_ref().map_or(0, |l| l.offset);
        match saved_delta(&self.saved_offsets, &song.name, lrc) {
            Some(0) => self.keep_offset(host, &song.name, lrc, 0),
            Some(d) => {
                self.song_offset.insert(song.slot, d);
            }
            None => {}
        }
    }

    fn toast(&mut self, text: &str) {
        self.toast_face = None;
        self.toast = Some((text.to_string(), 60));
    }

    fn volume(host: &dyn ClientHost) -> f32 {
        ((host.setting_f64("volume").unwrap_or(100.0) / 100.0) as f32).max(0.0)
    }

    /// 1.21.0: how loud the music stays while a menu or an interface is open: the
    /// "volume in menus" setting, as a share of the normal volume.
    fn quiet_volume(host: &dyn ClientHost, volume: f32) -> f32 {
        let share = (host.setting_f64("menu_volume").unwrap_or(10.0) / 100.0).clamp(0.0, 1.0) as f32;
        volume * share
    }

    fn play_index(&mut self, host: &dyn ClientHost, all: &[Song]) {
        self.fresh = false;
        let Some(&slot) = self.order.get(self.index) else {
            self.release(host, FADE_OUT_TICKS);
            self.toast(tr!("musica.ui.no_songs"));
            return;
        };
        let Some(song) = all.iter().find(|s| s.slot == slot).cloned() else {
            self.release(host, FADE_OUT_TICKS);
            return;
        };
        self.play_song(host, song);
    }

    fn play_song(&mut self, host: &dyn ClientHost, song: Song) {
        // 1.17.0: a server song is asked for; the server tells everyone to play it.
        if song.slot >= servidor::BASE {
            servidor::ask_play(host, song.slot);
            return;
        }
        self.release(host, FADE_OUT_TICKS);
        // 1.26.0: just left a YouTube video: give the companion a moment to pause it, so the
        // two never sound together.
        if let Some(stopped) = self.online_stopped_at {
            let deadline = stopped.saturating_add(ONLINE_HANDOFF_MS);
            if host.millis() < deadline {
                self.pending_local = Some((song, deadline));
                self.toast(tr!("musica.ui.youtube_switch"));
                return;
            }
            self.online_stopped_at = None;
        }
        self.pending_local = None;
        // At the listener, on the jukebox mixer: the game's Music slider doesn't touch it
        // (it plays with Music at 0), and the sound engine pauses it with the game when
        // Escape opens the pause menu, then carries on from the same spot.
        self.restore_offset(host, &song);
        let mut play = SoundPlay::ui(&format!("{ID}:cancion.{}", song.slot));
        play.source = SoundSource::Records;
        let smooth = host.setting_bool("crossfade").unwrap_or(true) && !self.old.is_empty();
        play.volume = if smooth { (Self::volume(host) * 0.05).max(0.01) } else { Self::volume(host) };
        let sound = host.play_local_sound(&play, 0);
        self.toast = None;
        let no_lyrics = song.lyrics.is_none();
        let instrumental = song.instrumental();
        self.now = Some(Playing { song, sound, fade_in: smooth, ..Default::default() });
        if no_lyrics && !instrumental && host.setting_bool("lyrics").unwrap_or(true) {
            self.toast(tr!("musica.ui.no_lyrics_toast"));
        }
        if let Some(n) = self.note.take() {
            self.toast(&n);
        }
    }

    fn step(&mut self, host: &dyn ClientHost, by: i64) {
        if servidor::active() {
            servidor::ask_step(host, by);
            return;
        }
        let all = songs();
        let shuffle = host.setting_bool("shuffle").unwrap_or(false);
        // The songs that can play changed (the pack, or the list in use): a new order.
        let pool = self.pool(&all);
        let mut want = pool.clone();
        want.sort_unstable();
        let mut have = self.order.clone();
        have.sort_unstable();
        if want != have {
            self.order_from(pool, shuffle);
        }
        if self.order.is_empty() {
            self.stop(host);
            self.toast(tr!("musica.ui.no_songs"));
            return;
        }
        // Coming from a song outside the order: "next" is its first song.
        let by = if std::mem::take(&mut self.fresh) && by > 0 { 0 } else { by };
        let n = self.order.len() as i64;
        self.index = (((self.index as i64 + by) % n + n) % n) as usize;
        self.play_index(host, &all);
    }

    /// "Previous": back to the start of the song first, the one before when just started.
    fn previous(&mut self, host: &dyn ClientHost) {
        if servidor::active() {
            servidor::ask_queue(host);
            return;
        }
        if self.online.is_some() {
            self.stop(host);
            self.step(host, -1);
            return;
        }
        let now = host.millis();
        // The very song playing starts again, even one picked from outside the list in use.
        if let Some(song) = self.now.as_ref().filter(|p| p.ms(now) > 3000).map(|p| p.song.clone()) {
            self.play_song(host, song);
            return;
        }
        self.step(host, -1);
    }

    /// What plays once `song` is over, as "repeat" says: the same one again (even a song picked
    /// from outside the list in use), nothing after the last one, or the next one.
    fn after_song(&mut self, host: &dyn ClientHost, song: Song) {
        let last = !self.fresh && self.index + 1 >= self.order.len();
        match host.setting_choice("repeat").unwrap_or(0) {
            1 => self.play_song(host, song),
            2 if last => {
                // M starts the list again from its first song.
                self.index = 0;
                self.toast(tr!("musica.ui.end_of_list"));
            }
            _ => self.step(host, 1),
        }
    }

    /// 1.17.0: does what the server said: play its song from where it is, or stop.
    fn follow_server(&mut self, host: &dyn ClientHost) {
        let playing = self.now.as_ref().map(|p| p.song.slot).filter(|&s| s >= servidor::BASE);
        // 1.18.0: on a server with songs, the player's own pack song stops so the two never
        // sound together.
        if servidor::active() && self.now.as_ref().is_some_and(|p| p.song.slot < servidor::BASE) {
            // Server mode must have exactly one music source. A 30-tick fade of the
            // personal track can overlap the shared PCM and sound like an echo.
            self.release(host, 0);
            for (old_sound, _) in self.old.drain(..) {
                old_sound.stop(host);
            }
        }
        // A SoundRef can exist for one or more ticks before Horizon reports Playing.
        // `Playing::ms()` returns 0 before that point; passing that artificial zero to
        // the server synchronizer made it think the song was far behind and repeatedly
        // queue the same PCM clip while the first request was still Waiting.
        // Only expose a local clock once the mixer has actually started the sound.
        let playing_ms = self.now.as_ref()
            .filter(|p| p.song.slot >= servidor::BASE && p.start.is_some())
            .map(|p| p.ms(host.millis()));
        let action = servidor::client_tick(host, playing, playing_ms);
        for n in servidor::take_notices() {
            self.toast(&n);
        }
        // The song on its way from the server: how far it got.
        if let Some(status) = servidor::status() {
            self.toast = Some((status, 20));
        }
        match action {
            servidor::Action::Nothing => {}
            servidor::Action::Pause => {
                // Stop only this listener's sound. The server keeps the shared clock frozen;
                // on resume it sends the exact new position and this client starts there.
                self.release(host, 0);
            }
            servidor::Action::Stop(who) => {
                if self.now.as_ref().is_some_and(|p| p.song.slot >= servidor::BASE) {
                    self.release(host, FADE_OUT_TICKS);
                    if who.is_empty() {
                        self.toast(tr!("musica.ui.music_stopped"));
                    } else {
                        self.toast(&tr!("musica.ui.server_stopped", who));
                    }
                }
            }
            servidor::Action::Play { song, feed, from_ms, who } => {
                // A server song is one continuous PCM sound. The previous implementation
                // split it into 20-second SoundRefs, overlapped the edges and stopped one
                // handle while starting the next. Each PCM request goes through a separate
                // mixer instance, so that stitching can create doubled edges and audible
                // changes in level. Keep one SoundRef for the complete song; download and
                // OGG decoding remain incremental beforehand.
                let same_song = self.now.as_ref().is_some_and(|p| p.song.slot == song.slot);
                self.release(host, 0);
                for (old_sound, _) in self.old.drain(..) {
                    old_sound.stop(host);
                }
                let local_volume = if host.setting_bool("server_mute").unwrap_or(false) { 0.0 } else { Self::volume(host) };
                for (mut st, _) in self.old_streams.drain(..) {
                    st.stop();
                }
                let stream = servidor::Stream::start(host, feed, from_ms, local_volume);
                if stream.is_none() {
                    // The mixer refused it (format or length): say so once instead of
                    // submitting the same PCM again on every tick.
                    servidor::refuse(song.slot);
                    self.toast(&tr!("musica.ui.cant_play", song.name.clone()));
                    return;
                }
                let name = song.name.clone();
                self.now = Some(Playing {
                    song,
                    stream,
                    // `from_ms` already includes the time spent downloading/decoding:
                    // client_tick advances the authoritative server snapshot before
                    // asking the mixer to play from this frame.
                    offset_ms: from_ms.max(0),
                    ..Default::default()
                });
                // A same-song Action::Play is a sync correction, not a new announcement.
                // Do not reset the notification timer every time the server resynchronizes.
                if !same_song {
                    let message = if who.is_empty() {
                        tr!("musica.ui.server_now", name)
                    } else {
                        tr!("musica.ui.server_put", who, name)
                    };
                    self.toast = Some((message, 80));
                    // 1.23.2: the face of who put it, on the notice.
                    self.toast_face = servidor::face_of(&who);
                }
            }
        }
    }

    /// Plays the song in `slot`, chosen from the menu.
    fn play_slot(&mut self, host: &dyn ClientHost, slot: u32) {
        if slot >= servidor::BASE {
            servidor::ask_play(host, slot);
            return;
        }
        let all = songs();
        let shuffle = host.setting_bool("shuffle").unwrap_or(false);
        self.rebuild_order(&all, shuffle);
        if let Some(i) = self.order.iter().position(|&s| s == slot) {
            self.index = i;
            self.play_index(host, &all);
        } else if let Some(song) = all.iter().find(|s| s.slot == slot).cloned() {
            // Not in the list in use: it plays, then the list carries on from its start.
            self.index = 0;
            self.play_song(host, song);
            self.fresh = true;
        }
    }

    /// The volume setting changed: the song playing follows it at once.
    fn apply_volume(&self, host: &dyn ClientHost) {
        if let Some(p) = &self.now {
            if let Some(sound) = p.sound {
                let muted = p.song.slot >= servidor::BASE && host.setting_bool("server_mute").unwrap_or(false);
                let volume = if muted { 0.0 } else if p.quiet { Self::quiet_volume(host, Self::volume(host)) } else { Self::volume(host) };
                sound.fade(host, volume, 2);
            }
        }
    }

    fn toggle(&mut self, host: &dyn ClientHost) {
        if servidor::active() {
            if servidor::current(host).is_some() {
                servidor::ask_pause(host);
            } else {
                let all = songs();
                let shuffle = host.setting_bool("shuffle").unwrap_or(false);
                self.rebuild_order(&all, shuffle);
                let slot = self.order.get(self.index).copied().or(all.first().map(|s| s.slot));
                match slot {
                    Some(slot) => servidor::ask_play(host, slot),
                    None => self.toast(tr!("musica.ui.no_songs")),
                }
            }
            return;
        }
        // 1.26.0: M while a local song waits for YouTube to stop: cancel it.
        if self.pending_local.take().is_some() {
            self.toast(tr!("musica.ui.music_stopped"));
            return;
        }
        if self.now.is_some() {
            self.release(host, FADE_OUT_TICKS);
            self.toast(tr!("musica.ui.music_stopped"));
        } else {
            let all = songs();
            let shuffle = host.setting_bool("shuffle").unwrap_or(false);
            self.rebuild_order(&all, shuffle);
            self.play_index(host, &all);
        }
    }

    /// The lyric clock starts on the frame the sound is first heard (not on the next tick).
    fn follow_start(&mut self, host: &dyn ClientHost) {
        let mut volume = Self::volume(host);
        let Some(p) = &mut self.now else { return };
        if p.song.slot >= servidor::BASE && host.setting_bool("server_mute").unwrap_or(false) {
            volume = 0.0;
        }
        if p.start.is_none() && matches!(p.sound.and_then(|s| s.state(host)), Some(SoundState::Playing)) {
            let started_at = host.millis();
            // The PCM cursor was selected from the server snapshot at submission time.
            // Account for the short wait until the audio engine actually starts it, so
            // the local clock stays aligned with the server's clock.
            if let Some(queued_at) = p.queued_at.take() {
                p.offset_ms = p.offset_ms.saturating_add(started_at.saturating_sub(queued_at) as i64);
            }
            p.start = Some(started_at);
            if p.fade_in {
                p.fade_in = false;
                if let Some(s) = p.sound {
                    s.fade(host, volume, FADE_IN_TICKS);
                }
            }
        }
    }

    /// Follows the game's pause so the lyric clock stops exactly while the sound does.
    fn follow_pause(&mut self, host: &dyn ClientHost) {
        // 1.26.0: YouTube keeps its own clock; the companion reports pauses.
        if self.online.is_some() {
            return;
        }
        let now = host.millis();
        let paused = host.is_paused();
        let Some(p) = &mut self.now else { return };
        if p.start.is_none() {
            return;
        }
        match (paused, p.pause_at) {
            (true, None) => p.pause_at = Some(now),
            (false, Some(at)) => {
                p.paused += now.saturating_sub(at);
                p.pause_at = None;
            }
            _ => {}
        }
    }

    /// Called each client tick: follow the sound and move on when it ends.
    fn tick(&mut self, host: &dyn ClientHost) {
        self.tick += 1;
        if self.pending_local.as_ref().is_some_and(|(_, due)| host.millis() >= *due) {
            if let Some((song, _)) = self.pending_local.take() {
                self.play_song(host, song);
            }
        }
        if let Some(e) = self.now.as_ref().and_then(|p| p.song.energy.as_ref()) {
            e.work(1);
        }
        self.ensure_lists(host);
        if let Some((_, left)) = &mut self.toast {
            *left = left.saturating_sub(1);
            if *left == 0 {
                self.toast = None;
            }
        }
        // 1.26.0: a YouTube video follows the companion only. Server music takes over if the
        // world turns out to be a server with songs.
        if self.online.is_some() {
            if servidor::active() {
                self.stop_online(host);
            } else {
                self.poll_online(host);
                return;
            }
        }
        self.follow_start(host);
        self.follow_pause(host);
        let now = host.millis();
        // Songs fading out: forget them once they're silent (or after a few seconds).
        let mut keep = Vec::new();
        for (s, at) in self.old.drain(..) {
            let over = !matches!(s.state(host), Some(SoundState::Playing) | Some(SoundState::Waiting));
            if over || now.saturating_sub(at) > 4000 {
                if !over {
                    s.stop(host);
                }
            } else {
                keep.push((s, at));
            }
        }
        self.old = keep;
        // 1.22.0: server streams fading out: turned down a little each tick, then stopped.
        let mut keep = Vec::new();
        for (mut st, at) in self.old_streams.drain(..) {
            let _ = st.pump(host, 0.0, now);
            if st.volume() <= 0.001 || now.saturating_sub(at) > 4000 || host.is_paused() {
                st.stop();
            } else {
                keep.push((st, at));
            }
        }
        self.old_streams = keep;
        // Multiplayer doesn't pause: the pause menu turns the song down instead.
        // 1.19.7: off unless the player turns it on; Esc and the game's settings keep the volume.
        // No screen drawn for 300 ms: back in the game, the pause chain is over.
        if now.saturating_sub(self.pause_menu_seen) >= 300 {
            self.in_pause_menus = false;
        }
        let menu_up = host.setting_bool("quiet_in_menu").unwrap_or(true)
            && self.in_pause_menus
            && now.saturating_sub(self.pause_menu_seen) < 300
            && !host.is_paused();
        let mut volume = Self::volume(host);

        // Decide the local-song crossfade before taking a mutable borrow of
        // `self.now`. `release` and `after_song` both mutate `self`, so calling
        // them while `p` is borrowed would fail with E0499 on current Rust.
        // Finish this transition before the rest of the tick processes `p`.
        let crossfade_song = self.now.as_ref().and_then(|p| {
            let active = matches!(
                p.sound.and_then(|sound| sound.state(host)),
                Some(SoundState::Playing) | Some(SoundState::Waiting)
            );
            let left = p.song.duration.map(|duration| duration - p.ms(now));
            (active
                && host.setting_bool("crossfade").unwrap_or(true)
                && !p.ending
                && p.pause_at.is_none()
                && !host.is_paused()
                && p.song.duration.is_some_and(|duration| duration > 20_000)
                && p.song.slot < servidor::BASE
                && left.is_some_and(|remaining| remaining <= CROSSFADE_MS))
                .then(|| p.song.clone())
        });
        if let Some(song) = crossfade_song {
            self.release(host, 30);
            self.after_song(host, song);
            return;
        }

        let Some(p) = &mut self.now else { return };
        if p.song.slot >= servidor::BASE && host.setting_bool("server_mute").unwrap_or(false) {
            volume = 0.0;
        }
        let quiet_to = Self::quiet_volume(host, volume);
        // 1.22.0: a server song's stream: fed, turned up or down, and followed to its end.
        if let Some(st) = p.stream.as_mut() {
            if menu_up {
                p.quiet = true;
                p.quiet_vol = quiet_to;
            } else {
                p.quiet = false;
            }
            let target = if p.quiet { quiet_to } else { volume };
            let result = st.pump(host, target, now);
            if p.start.is_none() && st.playing() {
                p.start = Some(now);
            }
            match result {
                servidor::Pump::Going => {}
                servidor::Pump::Ended => {
                    // The server picks what comes after a server song; on one's own, the
                    // next song of the library plays here.
                    self.now = None;
                    if servidor::solo() {
                        servidor::solo_ended(host);
                    }
                }
                servidor::Pump::Failed => {
                    let name = p.song.name.clone();
                    let slot = p.song.slot;
                    if let Some(mut st) = p.stream.take() {
                        st.stop();
                    }
                    self.now = None;
                    servidor::refuse(slot);
                    self.toast(&tr!("musica.ui.cant_play", name));
                }
            }
            return;
        }
        if let Some(sound) = p.sound {
            if menu_up && (!p.quiet || (p.quiet_vol - quiet_to).abs() > 0.001) {
                p.quiet = true;
                p.quiet_vol = quiet_to;
                sound.fade(host, quiet_to, 4);
            } else if !menu_up && p.quiet {
                p.quiet = false;
                sound.fade(host, volume, 4);
            }
        }
        let state = p.sound.and_then(|s| s.state(host));
        match state {
            Some(SoundState::Waiting) | None if p.start.is_none() => {
                // Still loading; give up on a sound that never starts (no file).
                if !host.is_paused() {
                    p.ticks += 1;
                }
                // A whole server song is a large PCM clip: give the mixer longer to take it.
                let limit = if p.song.slot >= servidor::BASE { 300 } else { 100 };
                if p.ticks > limit {
                    // Stop the handle too, so a late start can't sound over the retry.
                    if let Some(sound) = p.sound {
                        sound.stop(host);
                    }
                    let slot = p.song.slot;
                    self.now = None;
                    self.toast(&tr!("musica.ui.cant_play", slot));
                }
            }
            Some(SoundState::Waiting) => {
                // The audio engine has accepted the handle but has not started rendering
                // it yet. Do not advance the shared song clock or schedule another PCM
                // slice until the current slice is genuinely Playing.
            }
            Some(SoundState::Playing) => {
                if p.start.is_none() {
                    if let Some(queued_at) = p.queued_at.take() {
                        p.offset_ms = p.offset_ms.saturating_add(now.saturating_sub(queued_at) as i64);
                    }
                    p.start = Some(now);
                }
                // The segment plays; `pump` above hands over the next one.
            }
            _ => {
                // It ended on its own: next one, as "repeat" says.
                let song = p.song.clone();
                self.now = None;
                self.floating.clear();
                self.placed = None;
                // 1.17.0: the server picks what comes after a server song.
                if song.slot >= servidor::BASE {
                    return;
                }
                self.after_song(host, song);
            }
        }
    }
}

// ---------------------------------------------------------------- drawing

/// 1.23.0: when the chat screen was last drawn, and where the boss bars ended (and when).
static CHAT_SEEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static BOSS_SEEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static BOSS_BOTTOM: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// 1.23.0: the now-playing box's width as last drawn (0: not shown), as f32 bits.
static WIDGET_W: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

fn set_widget_width(w: f32) {
    WIDGET_W.store(w.to_bits(), std::sync::atomic::Ordering::Relaxed);
}

/// 1.23.0: where the now-playing box is on a screen of `size`, from its settings.
fn widget_rect(host: &dyn ClientHost, size: [f32; 2]) -> Option<[f32; 4]> {
    let tw = f32::from_bits(WIDGET_W.load(std::sync::atomic::Ordering::Relaxed));
    if tw <= 0.0 {
        return None;
    }
    let [w, h] = size;
    let px = (host.setting_f64("widget_x").unwrap_or(0.0) / 100.0).clamp(0.0, 1.0) as f32;
    let py = (host.setting_f64("widget_y").unwrap_or(0.0) / 100.0).clamp(0.0, 1.0) as f32;
    Some([2.0 + (w - tw - 4.0).max(0.0) * px, 2.0 + (h - 32.0).max(0.0) * py, tw, 28.0])
}

/// 1.23.0: the transport icons, drawn with triangles instead of font symbols.
#[derive(Clone, Copy)]
enum Icon {
    Play,
    Pause,
    Prev,
    Next,
}

fn icon(draw: &mut dyn DrawContext, kind: Icon, c: [f32; 2], size: f32, color: u32) {
    let v = |x: f32, y: f32| GuiVertex { pos: [c[0] + x * size, c[1] + y * size], argb: color };
    let tri = |a: (f32, f32), b: (f32, f32), d: (f32, f32)| [v(a.0, a.1), v(b.0, b.1), v(d.0, d.1)];
    let rect = |x0: f32, x1: f32| [tri((x0, -0.5), (x1, -0.5), (x1, 0.5)), tri((x0, -0.5), (x1, 0.5), (x0, 0.5))];
    let mut t: Vec<[GuiVertex; 3]> = Vec::new();
    match kind {
        Icon::Play => t.push(tri((-0.4, -0.5), (0.5, 0.0), (-0.4, 0.5))),
        Icon::Pause => {
            t.extend(rect(-0.45, -0.12));
            t.extend(rect(0.12, 0.45));
        }
        Icon::Next => {
            t.push(tri((-0.6, -0.5), (0.1, 0.0), (-0.6, 0.5)));
            t.push(tri((-0.1, -0.5), (0.6, 0.0), (-0.1, 0.5)));
        }
        Icon::Prev => {
            t.push(tri((0.6, -0.5), (-0.1, 0.0), (0.6, 0.5)));
            t.push(tri((0.1, -0.5), (-0.6, 0.0), (0.1, 0.5)));
        }
    }
    draw.triangles(&t);
}

/// A line of text with its left edge at `x` and top at `y`, scaled by `scale`.
fn paint(draw: &mut dyn DrawContext, text: &str, x: f32, y: f32, scale: f32, color: u32, shadow: bool) {
    if BOLD.load(std::sync::atomic::Ordering::Relaxed) {
        let _ = draw.gui_paint(&[
            GuiDraw::Push(vec![mod_api::client::hud_layout::PoseOp::Translate(x + scale * 0.6, y), mod_api::client::hud_layout::PoseOp::Scale(scale, scale)]),
            GuiDraw::Text { text: lit(text, ttf()), x: 0, y: 0, color, shadow: false },
            GuiDraw::Pop,
        ]);
    }
    let _ = draw.gui_paint(&[
        GuiDraw::Push(vec![mod_api::client::hud_layout::PoseOp::Translate(x, y), mod_api::client::hud_layout::PoseOp::Scale(scale, scale)]),
        GuiDraw::Text { text: lit(text, ttf()), x: 0, y: 0, color, shadow },
        GuiDraw::Pop,
    ]);
}

/// A line of text at `(x, y)` (its centre when `centered`), scaled by `scale`.
fn scaled_text(draw: &mut dyn DrawContext, text: &str, x: f32, y: f32, scale: f32, color: u32, centered: bool) {
    let w = tw(draw, text) * scale;
    let left = if centered { x - w / 2.0 } else { x };
    paint(draw, text, left, y, scale, color, true);
}

/// A song's rhythm file, read: loudness and bass per 50 ms, and its tempo through the song.
#[derive(Clone, Debug, Default)]
pub struct Rhythm {
    pub level: Vec<u8>,
    pub bass: Vec<u8>,
    /// Tempo found in windows of the song: (from frame, beat length in frames, first beat frame).
    pub tempo: TempoCell,
}

/// The tempo windows, worked out a few at a time while the song plays instead of all at
/// once when the packs load (that took too long on slow PCs).
#[derive(Default)]
pub struct TempoCell(Mutex<(Vec<(usize, f32, f32)>, usize, bool)>);
impl TempoCell {
    pub fn done(t: Vec<(usize, f32, f32)>) -> Self {
        TempoCell(Mutex::new((t, 0, true)))
    }
}
impl Clone for TempoCell {
    fn clone(&self) -> Self {
        TempoCell(Mutex::new(lock(&self.0).clone()))
    }
}
impl std::fmt::Debug for TempoCell {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TempoCell")
    }
}

impl Rhythm {
    /// Line one is the loudness, line two (newer files) the bass, one digit per 50 ms.
    pub fn parse(text: &[u8]) -> Self {
        let mut lines = text.split(|c| *c == b'\n').map(parse_energy).filter(|l| !l.is_empty());
        let level = lines.next().unwrap_or_default();
        let bass = lines.next().unwrap_or_default();
        Rhythm { level, bass, tempo: TempoCell::default() }
    }

    /// Work out up to `windows` more tempo windows; cheap enough to call every tick.
    pub fn work(&self, windows: usize) {
        let mut t = lock(&self.tempo.0);
        if t.2 {
            return;
        }
        let e = self.drive();
        for _ in 0..windows {
            let from = t.1;
            if from >= e.len() {
                t.2 = true;
                return;
            }
            let end = (from + 401).min(e.len());
            let o: Vec<f32> = (from..end)
                .map(|i| if i == 0 { 0.0 } else { (e[i] as f32 - e[i - 1] as f32).max(0.0) / 9.0 })
                .collect();
            // Same windows as find_tempo: 400 frames from `from`.
            let win = if from == 0 { &o[..o.len().min(400)] } else { &o[..o.len().min(400)] };
            if let Some((period, first)) = tempo_of(win) {
                t.0.push((from, period, from as f32 + first));
            }
            if from + 400 >= e.len() {
                t.2 = true;
                return;
            }
            t.1 = from + 200;
        }
    }

    /// What beats are found in: the bass when there is one.
    fn drive(&self) -> &[u8] {
        if self.bass.len() * 2 >= self.level.len() && !self.bass.is_empty() { &self.bass } else { &self.level }
    }

    pub fn beat(&self, ms: i64) -> Beat {
        let mut b = beat_at(self.drive(), ms);
        b.level = beat_at(&self.level, ms).level;
        if ms >= 0 {
            let f = ms as f32 / 50.0;
            let i = f as usize;
            let tempo = lock(&self.tempo.0);
            if let Some(&(_, period, first)) = tempo.0.iter().rev().find(|t| t.0 <= i) {
                let x = (f - first) / period;
                b.phase = x - x.floor();
                b.count = x.floor();
                b.bpm = 1200.0 / period;
                b.tempo = (-(b.phase * period * 50.0) / 120.0).exp();
            }
        }
        b
    }
}

/// The beat in a stretch of loudness: the beat length (frames) whose repeats line up
/// best with the jumps, then where its beats fall.
fn tempo_of(o: &[f32]) -> Option<(f32, f32)> {
    let at = |t: f32| -> f32 {
        let i = t as usize;
        let f = t - i as f32;
        o.get(i).copied().unwrap_or(0.0) * (1.0 - f) + o.get(i + 1).copied().unwrap_or(0.0) * f
    };
    let total: f32 = o.iter().sum();
    if total < 0.5 || o.len() < 60 {
        return None;
    }
    let mut best = (0.0f32, 10.0f32);
    let mut lag = 6.0f32;
    while lag <= 24.0 {
        let mut s = 0.0f32;
        let mut n = 0.0f32;
        let mut t = 0usize;
        while (t as f32 + lag) < o.len() as f32 - 1.0 {
            s += o[t] * at(t as f32 + lag);
            n += 1.0;
            t += 1;
        }
        // Tempos near 120 a minute are likelier.
        let pref = (-((lag / 10.0).ln()).powi(2) / 0.5).exp();
        let score = s / n.max(1.0) * (0.6 + 0.4 * pref);
        if score > best.0 {
            best = (score, lag);
        }
        lag += 0.05;
    }
    let period = best.1;
    let mut phase = (0.0f32, 0.0f32);
    let mut p = 0.0f32;
    while p < period {
        let mut s = 0.0;
        let mut t = p;
        while t < o.len() as f32 {
            s += at(t);
            t += period;
        }
        if s > phase.0 {
            phase = (s, p);
        }
        p += 0.25;
    }
    Some((period, phase.1))
}

/// The tempo every 10 s, each from the 20 s around it, so a mashup's tempo changes follow.
pub fn find_tempo(e: &[u8]) -> Vec<(usize, f32, f32)> {
    let o: Vec<f32> = (0..e.len())
        .map(|i| if i == 0 { 0.0 } else { (e[i] as f32 - e[i - 1] as f32).max(0.0) / 9.0 })
        .collect();
    let mut out = Vec::new();
    let mut from = 0usize;
    while from < o.len() {
        let end = (from + 400).min(o.len());
        if let Some((period, first)) = tempo_of(&o[from..end]) {
            out.push((from, period, from as f32 + first));
        }
        if end == o.len() {
            break;
        }
        from += 200;
    }
    out
}

/// Fonts: the line's letters swapped for other Unicode letters (the game draws them).
pub const FONT_KEYS: [&str; 40] = [
    "normal", "bold", "upper", "smallcaps", "wide", "circles", "squares", "serif", "italic", "script",
    "gothic", "double", "mono", "upside", "spaced", "black_circles", "black_squares", "sans_bold",
    "bold_italic", "tiny", "strike", "underline", "hearts", "stars", "lower", "sans", "serif_italic",
    "serif_bold_italic", "fraktur", "paren", "wavy", "slash", "double_under", "overline", "greek",
    "cyrillic", "brackets", "notes", "mirror", "alternate",
];

fn plain_letter(c: char) -> char {
    match c {
        'á' | 'à' | 'ä' | 'â' => 'a',
        'é' | 'è' | 'ë' | 'ê' => 'e',
        'í' | 'ì' | 'ï' | 'î' => 'i',
        'ó' | 'ò' | 'ö' | 'ô' => 'o',
        'ú' | 'ù' | 'ü' | 'û' => 'u',
        'ñ' => 'n',
        'Á' | 'À' | 'Ä' | 'Â' => 'A',
        'É' | 'È' | 'Ë' | 'Ê' => 'E',
        'Í' | 'Ì' | 'Ï' | 'Î' => 'I',
        'Ó' | 'Ò' | 'Ö' | 'Ô' => 'O',
        'Ú' | 'Ù' | 'Ü' | 'Û' => 'U',
        'Ñ' => 'N',
        c => c,
    }
}

fn math(c: char, upper: u32, lower: u32, digit: Option<u32>, holes: &[(char, char)]) -> char {
    if let Some(&(_, h)) = holes.iter().find(|(k, _)| *k == c) {
        return h;
    }
    let off = match c {
        'A'..='Z' => upper + (c as u32 - 'A' as u32),
        'a'..='z' => lower + (c as u32 - 'a' as u32),
        '0'..='9' => match digit {
            Some(d) => d + (c as u32 - '0' as u32),
            None => return c,
        },
        _ => return c,
    };
    char::from_u32(off).unwrap_or(c)
}

/// The letters of `text` in font `font`.
pub fn styled(text: &str, font: usize) -> String {
    const SMALL: &str = "ᴀʙᴄᴅᴇꜰɢʜɪᴊᴋʟᴍɴᴏᴘǫʀꜱᴛᴜᴠᴡxʏᴢ";
    const FLIP_FROM: &str = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789.,!?¡¿'\"()[]{}<>_&;";
    const FLIP_TO: &str = "ɐqɔpǝɟƃɥᴉɾʞlɯuodbɹsʇnʌʍxʎz∀ꓭƆꓷƎℲ⅁HIſꓘ⅂WNOԀΌꓤS⊥∩ΛMX⅄Z0ƖᄅƐㄣϛ9ㄥ86˙'¡¿!¿,„)(][}{><‾⅋؛";
    let double = [('C', 'ℂ'), ('H', 'ℍ'), ('N', 'ℕ'), ('P', 'ℙ'), ('Q', 'ℚ'), ('R', 'ℝ'), ('Z', 'ℤ')];
    let each = |f: &dyn Fn(char) -> char| text.chars().map(|c| f(plain_letter(c))).collect::<String>();
    match font {
        2 => text.to_uppercase(),
        3 => text
            .chars()
            .map(|c| {
                let p = plain_letter(c).to_ascii_lowercase();
                if p.is_ascii_lowercase() && c.is_lowercase() {
                    SMALL.chars().nth((p as u8 - b'a') as usize).unwrap_or(c)
                } else {
                    c
                }
            })
            .collect(),
        4 => each(&|c| if ('!'..='~').contains(&c) { char::from_u32(c as u32 - 0x21 + 0xFF01).unwrap_or(c) } else if c == ' ' { '\u{3000}' } else { c }),
        5 => each(&|c| match c {
            'A'..='Z' => char::from_u32(0x24B6 + c as u32 - 'A' as u32).unwrap_or(c),
            'a'..='z' => char::from_u32(0x24D0 + c as u32 - 'a' as u32).unwrap_or(c),
            '0' => '⓪',
            '1'..='9' => char::from_u32(0x2460 + c as u32 - '1' as u32).unwrap_or(c),
            c => c,
        }),
        6 => each(&|c| match c.to_ascii_uppercase() {
            u @ 'A'..='Z' => char::from_u32(0x1F130 + u as u32 - 'A' as u32).unwrap_or(c),
            _ => c,
        }),
        7 => each(&|c| math(c, 0x1D400, 0x1D41A, Some(0x1D7CE), &[])),
        8 => each(&|c| math(c, 0x1D608, 0x1D622, Some(0x1D7E2), &[])),
        9 => each(&|c| math(c, 0x1D4D0, 0x1D4EA, Some(0x1D7CE), &[])),
        10 => each(&|c| math(c, 0x1D56C, 0x1D586, None, &[])),
        11 => each(&|c| math(c, 0x1D538, 0x1D552, Some(0x1D7D8), &double)),
        12 => each(&|c| math(c, 0x1D670, 0x1D68A, Some(0x1D7F6), &[])),
        13 => text
            .chars()
            .rev()
            .map(|c| {
                let c = plain_letter(c);
                FLIP_FROM.chars().position(|f| f == c).and_then(|i| FLIP_TO.chars().nth(i)).unwrap_or(c)
            })
            .collect(),
        15 => each(&|c| match c.to_ascii_uppercase() {
            u @ 'A'..='Z' => char::from_u32(0x1F150 + u as u32 - 'A' as u32).unwrap_or(c),
            _ => c,
        }),
        16 => each(&|c| match c.to_ascii_uppercase() {
            u @ 'A'..='Z' => char::from_u32(0x1F170 + u as u32 - 'A' as u32).unwrap_or(c),
            _ => c,
        }),
        17 => each(&|c| math(c, 0x1D5D4, 0x1D5EE, Some(0x1D7EC), &[])),
        18 => each(&|c| math(c, 0x1D63C, 0x1D656, None, &[])),
        19 => {
            const TINY: &str = "ᵃᵇᶜᵈᵉᶠᵍʰⁱʲᵏˡᵐⁿᵒᵖqʳˢᵗᵘᵛʷˣʸᶻ";
            const DIG: &str = "⁰¹²³⁴⁵⁶⁷⁸⁹";
            each(&|c| {
                let l = c.to_ascii_lowercase();
                if l.is_ascii_lowercase() {
                    TINY.chars().nth((l as u8 - b'a') as usize).unwrap_or(c)
                } else if c.is_ascii_digit() {
                    DIG.chars().nth((c as u8 - b'0') as usize).unwrap_or(c)
                } else {
                    c
                }
            })
        }
        20 | 21 => {
            let mark = if font == 20 { '\u{0336}' } else { '\u{0332}' };
            let mut s = String::new();
            for c in text.chars() {
                s.push(c);
                if !c.is_whitespace() {
                    s.push(mark);
                }
            }
            s
        }
        25 => each(&|c| math(c, 0x1D5A0, 0x1D5BA, Some(0x1D7E2), &[])),
        26 => each(&|c| math(c, 0x1D434, 0x1D44E, None, &[('h', 'ℎ')])),
        27 => each(&|c| math(c, 0x1D468, 0x1D482, None, &[])),
        28 => each(&|c| math(c, 0x1D504, 0x1D51E, None, &[('C', 'ℭ'), ('H', 'ℌ'), ('I', 'ℑ'), ('R', 'ℜ'), ('Z', 'ℨ')])),
        29 => each(&|c| {
            let l = c.to_ascii_lowercase();
            if l.is_ascii_lowercase() {
                char::from_u32(0x249C + (l as u32 - 'a' as u32)).unwrap_or(c)
            } else if ('1'..='9').contains(&c) {
                char::from_u32(0x2474 + (c as u32 - '1' as u32)).unwrap_or(c)
            } else {
                c
            }
        }),
        30..=33 => {
            let mark = ['\u{0334}', '\u{0338}', '\u{0333}', '\u{0305}'][font - 30];
            let mut s = String::new();
            for c in text.chars() {
                s.push(c);
                if !c.is_whitespace() {
                    s.push(mark);
                }
            }
            s
        }
        34 | 35 => {
            const GREEK: &str = "αβςδεϝγηιϳκλμνορϙρστυνωχψζ";
            const CYR: &str = "абсдэфгніјклмиорҩяѕтцвшжуз";
            let table = if font == 34 { GREEK } else { CYR };
            each(&|c| {
                let l = c.to_ascii_lowercase();
                if l.is_ascii_lowercase() { table.chars().nth((l as u8 - b'a') as usize).unwrap_or(c) } else { c }
            })
        }
        36 => text.split_whitespace().map(|w| format!("【{w}】")).collect::<Vec<_>>().join(""),
        37 => text.split_whitespace().collect::<Vec<_>>().join(" ♪ "),
        38 => text.chars().rev().collect(),
        39 => {
            let mut up = false;
            text.chars()
                .map(|c| {
                    if c.is_alphabetic() {
                        up = !up;
                        if up { c.to_uppercase().next().unwrap_or(c) } else { c.to_lowercase().next().unwrap_or(c) }
                    } else {
                        c
                    }
                })
                .collect()
        }
        22 => text.split_whitespace().map(|w| format!("{w}♥")).collect::<Vec<_>>().join(" "),
        23 => text.split_whitespace().map(|w| format!("✦{w}")).collect::<Vec<_>>().join(" "),
        24 => text.to_lowercase(),
        14 => {
            let mut s = String::new();
            for (i, c) in text.chars().enumerate() {
                if i > 0 && c != ' ' {
                    s.push(' ');
                }
                s.push(if c == ' ' { ' ' } else { c });
            }
            s
        }
        _ => text.to_string(),
    }
}

/// Every lyric line in font `font`.
pub fn styled_lyrics(l: &Lyrics, font: usize) -> Lyrics {
    if font == 0 || font == 1 {
        return l.clone();
    }
    let mut out = l.clone();
    for line in &mut out.lines {
        line.text = styled(&line.text, font);
        // Word times stay only when the words are still the same ones, in order.
        if font == 13 || line.text.split_whitespace().count() != line.words.len() {
            line.words.clear();
        }
    }
    out
}

/// Real fonts shipped with the mod (assets/musica/font): their file names; 0 is Minecraft's own.
pub const TTF_KEYS: [&str; 17] = [
    "minecraft", "poppins", "bebas", "bangers", "press_start", "silkscreen", "orbitron", "audiowide", "lobster",
    "pacifico", "righteous", "marker", "luckiest", "creepster", "cinzel", "special_elite", "comfortaa",
];
/// The real font the lyrics draw with now (TTF_KEYS); 0 outside the lyrics.
static TTF: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
pub fn set_ttf(i: usize) {
    TTF.store(i.min(TTF_KEYS.len() - 1), std::sync::atomic::Ordering::Relaxed);
}
fn ttf() -> usize {
    TTF.load(std::sync::atomic::Ordering::Relaxed)
}
/// The chosen real font (setting "lyrics_ttf").
pub fn ttf_setting(host: &dyn ClientHost) -> usize {
    (host.setting_choice("lyrics_ttf").unwrap_or(0) as usize).min(TTF_KEYS.len() - 1)
}
/// Each letter's width in each real font, measured by the game.
static TTF_WIDTHS: std::sync::Mutex<Option<std::collections::HashMap<(usize, char), f32>>> = std::sync::Mutex::new(None);
/// A text component in the real font `f`.
fn lit(text: &str, f: usize) -> Text {
    let mut t = Text::literal(text);
    if f > 0 {
        t.style.font = Some(format!("musica:{}", TTF_KEYS[f]));
    }
    t
}
/// Measures the letters of `text` in font `f` (once each), so lines can be laid out.
pub fn prepare_ttf(host: &dyn ClientHost, f: usize, text: &str) {
    if f == 0 {
        return;
    }
    let mut guard = TTF_WIDTHS.lock().unwrap_or_else(|e| e.into_inner());
    let map = guard.get_or_insert_with(Default::default);
    for c in text.chars() {
        if c.is_whitespace() && c != ' ' {
            continue;
        }
        if !map.contains_key(&(f, c)) {
            if let Ok(w) = host.text_width(&lit(&c.to_string(), f)) {
                map.insert((f, c), w as f32);
            }
        }
    }
}
/// The width of `text` as the lyrics draw it now (in the real font when one is chosen).
fn tw(draw: &dyn DrawContext, text: &str) -> f32 {
    let f = ttf();
    if f == 0 {
        return draw.text_width(text);
    }
    let guard = TTF_WIDTHS.lock().unwrap_or_else(|e| e.into_inner());
    text.chars()
        .map(|c| guard.as_ref().and_then(|m| m.get(&(f, c)).copied()).unwrap_or_else(|| draw.text_width(&c.to_string())))
        .sum()
}

/// Gruesa: every letter drawn twice, a hair apart.
static BOLD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// 1.14.3: light drawing for slow PCs: whole words instead of letter by letter and no music
/// bars. Turned on by itself when one frame of the HUD takes too long.
static LITE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// 1.14.3: when the HUD was first drawn, and until when it rests (ms, host clock).
static HUD_FIRST: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(-1);
static HUD_REST_UNTIL: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
fn lite() -> bool {
    LITE.load(std::sync::atomic::Ordering::Relaxed)
}
/// How opaque the lyrics are (setting "lyrics_opacity"), as f32 bits.
static LYRIC_ALPHA: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0x3F80_0000);
pub fn set_lyric_alpha(a: f32) {
    LYRIC_ALPHA.store(a.clamp(0.05, 1.0).to_bits(), std::sync::atomic::Ordering::Relaxed);
}
fn lyric_alpha() -> f32 {
    f32::from_bits(LYRIC_ALPHA.load(std::sync::atomic::Ordering::Relaxed))
}
pub fn set_bold(on: bool) {
    BOLD.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// How a lyric line is drawn: the style, the rhythm and its settings.
#[derive(Clone, Copy, Default)]
pub struct Look {
    pub style: usize,
    /// 0..1: how hard words pulse.
    pub rhythm: f32,
    /// What the pulse does (FX_KEYS).
    pub fx: usize,
    /// What drives the pulse: auto, the words, the music.
    pub source: usize,
    pub boxed: bool,
    /// The colour choice (the last one is the rainbow).
    pub color: usize,
    /// Seconds on the game's clock, for animations.
    pub t: f32,
    /// The music's beat now (0..1, a kick that decays) and loudness.
    pub kick: f32,
    pub level: f32,
    /// The song has a rhythm file.
    pub music: bool,
    /// The tempo: a pulse on every beat, where in the beat we are (0..1), beats so far, tempo.
    pub tempo: f32,
    pub phase: f32,
    pub count: f32,
    pub bpm: f32,
}

const FX_KEYS: [&str; 24] = [
    "jump", "zoom", "glow", "shake", "color", "sway", "wave", "flash", "elastic", "heartbeat", "alternate", "stairs", "strobe",
    "float", "all", "soft_bounce", "pendulum", "breathe", "drop", "mirror", "beat_rainbow", "ripple", "kick_side", "double_beat",
];
const FX_ALL: usize = 14;
const SOURCE_KEYS: [&str; 4] = ["auto", "words", "music", "tempo"];

impl Look {
    pub fn from(host: &dyn ClientHost) -> Self {
        Look {
            style: (host.setting_choice("lyrics_style").unwrap_or(1) as usize).min(STYLE_KEYS.len() - 1),
            rhythm: (host.setting_f64("rhythm").unwrap_or(60.0) / 100.0) as f32,
            fx: (host.setting_choice("rhythm_fx").unwrap_or(14) as usize).min(FX_KEYS.len() - 1),
            source: (host.setting_choice("rhythm_source").unwrap_or(0) as usize).min(SOURCE_KEYS.len() - 1),
            boxed: host.setting_bool("lyrics_box").unwrap_or(false),
            color: host.setting_choice("lyrics_color").unwrap_or(0) as usize,
            t: (host.millis() % 3_600_000) as f32 / 1000.0,
            ..Default::default()
        }
    }

    pub fn with_beat(mut self, b: Beat) -> Self {
        self.kick = b.kick;
        self.level = b.level;
        self.tempo = b.tempo;
        self.phase = b.phase;
        self.count = b.count;
        self.bpm = b.bpm;
        self.music = true;
        self
    }

    fn rgb(&self, hue: f32) -> u32 {
        COLORS.get(self.color).copied().unwrap_or_else(|| hsv(self.t / 4.0 + hue))
    }

    /// How hard a word pulses now, from its own kick when sung and the music's beat.
    fn pulse(&self, word: f32) -> f32 {
        let music = if self.music { self.kick } else { 0.0 };
        let tempo = if self.music { self.tempo } else { 0.0 };
        let p = match self.source {
            1 => word,
            2 => music,
            3 if self.bpm > 0.0 => tempo,
            _ if self.music => music.max(tempo * 0.6).max(word * 0.5),
            _ => word,
        };
        p * self.rhythm
    }
}

/// The music's loudness at a moment, from the song's rhythm file.
#[derive(Clone, Copy, Default, Debug)]
pub struct Beat {
    pub level: f32,
    pub kick: f32,
    pub tempo: f32,
    pub phase: f32,
    pub count: f32,
    pub bpm: f32,
}

/// A rhythm file: one digit 0..9 of loudness per 50 ms.
pub fn parse_energy(text: &[u8]) -> Vec<u8> {
    text.iter().filter(|c| c.is_ascii_digit()).map(|c| c - b'0').collect()
}

/// The loudness at `ms` and the kick of a beat: a jump over the last moments' average, fading.
pub fn beat_at(e: &[u8], ms: i64) -> Beat {
    if ms < 0 || e.is_empty() {
        return Beat::default();
    }
    let i = (ms / 50) as usize;
    if i >= e.len() {
        return Beat::default();
    }
    let v = |k: usize| e.get(k).copied().unwrap_or(0) as f32 / 9.0;
    let frac = (ms % 50) as f32 / 50.0;
    let level = v(i) * (1.0 - frac) + v(i + 1) * frac;
    let onset = |k: usize| {
        let n = k.min(8);
        if n == 0 {
            return 0.0;
        }
        let avg = (1..=n).map(|d| v(k - d)).sum::<f32>() / n as f32;
        ((v(k) - avg) * 2.4).clamp(0.0, 1.0)
    };
    let mut kick = 0.0f32;
    for d in 0..6usize {
        if d > i {
            break;
        }
        kick = kick.max(onset(i - d) * (-((d as f32 + frac) * 50.0) / 140.0).exp());
    }
    Beat { level, kick, ..Default::default() }
}

/// What the pulse does to one word.
struct Fx {
    dx: f32,
    dy: f32,
    zoom: f32,
    rgb: u32,
}

fn noise(k: usize, t: f32) -> (f32, f32) {
    let f = |a: f32| {
        let v = a.sin() * 43758.547;
        (v - v.floor()) * 2.0 - 1.0
    };
    let step = (t * 24.0).floor();
    (f(k as f32 * 12.9898 + step * 78.233), f(k as f32 * 39.346 + step * 11.135))
}

fn fx(look: &Look, p: f32, k: usize, scale: f32, rgb: u32) -> Fx {
    let all = look.fx == FX_ALL;
    let mut f = Fx { dx: 0.0, dy: 0.0, zoom: 1.0, rgb };
    if look.fx == 0 || all {
        f.dy = -p * 4.0 * scale;
    }
    if look.fx == 1 || all {
        f.zoom = 1.0 + 0.3 * p;
    }
    if look.fx == 2 || all {
        f.rgb = mix(f.rgb, 0xFFFFFF, p * 0.7);
    }
    if look.fx == 3 || all {
        let (a, b) = noise(k, look.t);
        f.dx = a * p * 2.5 * scale;
        f.dy += b * p * 2.5 * scale;
    }
    if look.fx == 4 || all {
        f.rgb = mix(f.rgb, hsv(look.t * 0.7 + k as f32 * 0.13), p.min(1.0));
    }
    let swing = if look.bpm > 0.0 { look.phase + look.count } else { look.t * 2.0 };
    if look.fx == 5 || all {
        f.dx += (swing * std::f32::consts::PI).sin() * (0.6 + 2.0 * p) * scale * look.rhythm.max(0.2);
    }
    if look.fx == 6 || all {
        f.dy += (look.t * 6.0 + k as f32 * 0.8).sin() * (0.5 + 2.5 * p) * scale * 0.6;
    }
    if look.fx == 7 || all {
        f.rgb = mix(f.rgb, 0xFFFFFF, (p * 1.4).min(1.0));
        f.zoom *= 1.0 + 0.08 * p;
    }
    if look.fx == 8 {
        f.zoom *= 1.0 + 0.45 * p * (p * 9.0).cos();
    }
    let beat = if look.music && look.bpm > 0.0 { look.tempo } else { p };
    if look.fx == 9 || all {
        f.zoom *= 1.0 + 0.18 * beat * look.rhythm;
    }
    if look.fx == 10 {
        let side = if (k + look.count as usize) % 2 == 0 { 1.0 } else { -1.0 };
        f.dy += side * beat.max(p) * 3.5 * scale * look.rhythm.max(0.3);
    }
    if look.fx == 11 {
        f.dy -= (k % 4) as f32 * beat.max(p) * 1.6 * scale * look.rhythm.max(0.3);
    }
    if look.fx == 12 {
        f.rgb = mix(f.rgb, 0x202030, (1.0 - beat) * 0.55 * look.rhythm.max(0.3));
    }
    if look.fx == 13 || all {
        f.dy += (look.t * 1.3 + k as f32 * 1.7).sin() * 1.2 * scale;
        f.dx += (look.t * 0.9 + k as f32 * 2.3).cos() * 0.6 * scale;
    }
    let pi = std::f32::consts::PI;
    let r = look.rhythm.max(0.3);
    let ph = if look.bpm > 0.0 { look.phase } else { (look.t * 2.0).fract() };
    match look.fx {
        15 => f.dy -= (ph * pi).sin().abs() * (1.5 + 3.0 * p) * scale * r,
        16 => f.dx += (swing * pi + k as f32 * 0.9).sin() * (1.0 + 2.5 * p) * scale * 0.7 * r,
        17 => f.zoom *= 1.0 + 0.12 * ((swing * pi * 0.5).sin() * 0.5 + 0.5) * r + 0.1 * p,
        18 => f.dy += beat.max(p) * 4.0 * scale * r,
        19 => f.zoom *= if k % 2 == 0 { 1.0 + 0.25 * beat.max(p) } else { 1.0 - 0.15 * beat.max(p) },
        20 => f.rgb = mix(f.rgb, hsv(look.count * 0.17 + k as f32 * 0.08), 0.85),
        21 => f.dy -= (ph * 2.0 * pi - k as f32 * 0.8).sin() * (0.5 + 3.0 * p) * scale * 0.6 * r,
        22 => f.dx += if (look.count as usize) % 2 == 0 { 1.0 } else { -1.0 } * beat.max(p) * 3.0 * scale * r,
        23 => {
            let hb = if look.bpm > 0.0 { (-((ph * 12.0).powi(2))).exp() + 0.7 * (-(((ph - 0.25) * 12.0).powi(2))).exp() } else { p };
            f.zoom *= 1.0 + 0.22 * hb * r;
        }
        _ => {}
    }
    f
}

/// Text with its left edge at `x` (as at `scale`), zoomed `zoom` around its centre.
#[allow(clippy::too_many_arguments)]
fn paint_zoom(draw: &mut dyn DrawContext, text: &str, x: f32, y: f32, scale: f32, zoom: f32, color: u32, shadow: bool) {
    if (zoom - 1.0).abs() < 0.001 {
        paint(draw, text, x, y, scale, color, shadow);
        return;
    }
    let w = tw(draw, text) * scale;
    let s = scale * zoom;
    paint(draw, text, x - (w * zoom - w) / 2.0, y - (s - scale) * 4.0, s, color, shadow);
}

/// A word letter by letter; `each(i)` gives each letter's lift and colour.
#[allow(clippy::too_many_arguments)]
fn paint_chars(
    draw: &mut dyn DrawContext,
    word: &str,
    x: f32,
    y: f32,
    scale: f32,
    zoom: f32,
    alpha: f32,
    mut each: impl FnMut(usize) -> (f32, u32),
) {
    if lite() {
        let (dy, rgb) = each(0);
        paint_zoom(draw, word, x, y + dy, scale, zoom, argb(rgb, alpha), true);
        return;
    }
    let w = tw(draw, word) * scale;
    let z = scale * zoom;
    let mut lx = x - (w * zoom - w) / 2.0;
    let zy = y - (z - scale) * 4.0;
    for (ci, ch) in word.chars().enumerate() {
        let s = ch.to_string();
        let cw = tw(draw, &s) * z;
        let (dy, rgb) = each(ci);
        paint(draw, &s, lx, zy + dy, z, argb(rgb, alpha), true);
        lx += cw;
    }
}

/// A word letter by letter; `each(i, c)` gives each letter's shift, colour, alpha and
/// maybe another letter to show in its place.
#[allow(clippy::too_many_arguments)]
fn paint_chars4(
    draw: &mut dyn DrawContext,
    word: &str,
    x: f32,
    y: f32,
    scale: f32,
    zoom: f32,
    mut each: impl FnMut(usize, char) -> (f32, f32, u32, f32, Option<char>),
) {
    if lite() {
        let c0 = word.chars().next().unwrap_or(' ');
        let (dx, dy, rgb, a, _) = each(0, c0);
        if a > 0.01 {
            paint_zoom(draw, word, x + dx, y + dy, scale, zoom, argb(rgb, a), true);
        }
        return;
    }
    let w = tw(draw, word) * scale;
    let z = scale * zoom;
    let mut lx = x - (w * zoom - w) / 2.0;
    let zy = y - (z - scale) * 4.0;
    for (ci, ch) in word.chars().enumerate() {
        let s = ch.to_string();
        let cw = tw(draw, &s) * z;
        let (dx, dy, rgb, a, other) = each(ci, ch);
        if a > 0.01 {
            let shown = other.map(|o| o.to_string()).unwrap_or(s);
            paint(draw, &shown, lx + dx, zy + dy, z, argb(rgb, a), true);
        }
        lx += cw;
    }
}

/// When the words of a line are sung: from the line's time to the next line's, at a
/// singing pace, each word getting time for its letters.
pub fn sung_span(lyrics: &Lyrics, i: usize) -> i64 {
    let line = &lyrics.lines[i];
    let next_at = lyrics.next_at(i);
    if let Some(&last) = line.words.last() {
        let next = next_at.map(|n| n - line.at).unwrap_or(last + 800);
        return (last + 450).min(next.max(last + 150)).max(250);
    }
    let chars = line.text.chars().count().max(1) as i64;
    let gap = next_at.map(|n| n - line.at).unwrap_or(chars * 90 + 1500).max(300);
    (gap * 92 / 100).min((chars * 85).max(800)).max(250)
}

/// Sparks thrown from `(cx, cy)` on every beat of the tempo, fading before the next (setting
/// "sparks", off by default). They need no memory: each beat's sparks come from its number.
/// Only for a song with a rhythm file that found a tempo, as the beat drives them.
pub fn sparks(draw: &mut dyn DrawContext, look: &Look, cx: f32, cy: f32, spread: f32, scale: f32) {
    if !look.music || look.bpm <= 0.0 || look.rhythm < 0.01 || lite() {
        return;
    }
    let age = look.phase.clamp(0.0, 1.0);
    let strength = (0.4 + look.level).min(1.0) * look.rhythm.max(0.3) * lyric_alpha();
    let n = 10 + (look.level.clamp(0.0, 1.0) * 10.0) as usize;
    for i in 0..n {
        let (a, b) = noise(i * 7 + 3, look.count);
        let (c, d) = noise(i * 13 + 5, look.count + 0.5);
        let x0 = cx + a * spread * 0.5;
        let vx = c * 40.0 * scale;
        let vy = -(20.0 + (d + 1.0) * 30.0) * scale;
        let t = age * 1.2;
        let x = x0 + vx * t;
        let y = cy + b * 6.0 * scale + vy * t + 45.0 * scale * t * t;
        let alpha = (1.0 - age).powi(2) * strength;
        if alpha < 0.03 {
            continue;
        }
        let sz = (1.0 + (1.0 - age) * 1.5) * scale.max(1.0) * 0.6;
        let rgb = mix(hsv(look.t * 0.2 + i as f32 * 0.09), 0xFFFFFF, 0.35);
        draw.fill([x - sz / 2.0, y - sz / 2.0, sz, sz], argb(rgb, alpha));
    }
}

/// Draws one lyric line centred at `(cx, cy)`, `scale` big, wrapped at `max` GUI pixels.
/// `elapsed` is ms since the line began (None draws it fully sung), `sung` how long its words take.
#[allow(clippy::too_many_arguments)]
pub fn render_line(
    draw: &mut dyn DrawContext,
    text: &str,
    cx: f32,
    cy: f32,
    scale: f32,
    alpha: f32,
    look: &Look,
    hue: f32,
    elapsed: Option<i64>,
    sung: i64,
    max: f32,
    timing: &[i64],
) {
    let alpha = alpha * lyric_alpha();
    let words: Vec<&str> = text.split_whitespace().collect();
    if words.is_empty() || alpha <= 0.01 {
        return;
    }
    let total: usize = words.iter().map(|w| w.chars().count() + 1).sum::<usize>().max(1);
    let space = tw(draw, " ");
    let widths: Vec<f32> = words.iter().map(|w| tw(draw, w)).collect();
    let mut rows: Vec<Vec<usize>> = vec![Vec::new()];
    let mut row_w = 0.0;
    for (k, w) in widths.iter().enumerate() {
        let empty = rows.last().is_none_or(|r| r.is_empty());
        let add = if empty { *w } else { space + w };
        if !empty && (row_w + add) * scale > max {
            rows.push(vec![k]);
            row_w = *w;
        } else if let Some(r) = rows.last_mut() {
            r.push(k);
            row_w += add;
        }
    }
    let row_h = 11.0 * scale;
    let block_h = rows.len() as f32 * row_h;
    let top = cy - block_h / 2.0;

    let mut onsets = Vec::with_capacity(words.len());
    let mut starts = Vec::with_capacity(words.len());
    let mut acc = 0usize;
    for w in &words {
        onsets.push(sung * acc as i64 / total as i64);
        starts.push(acc);
        acc += w.chars().count() + 1;
    }
    let mut lens: Vec<i64> = words.iter().map(|w| (sung * (w.chars().count() + 1) as i64 / total as i64).max(1)).collect();
    // Real word times, when the lyrics have them: each word lights exactly when it's sung.
    if timing.len() == words.len() {
        for k in 0..words.len() {
            onsets[k] = timing[k].max(0);
            let end = timing.get(k + 1).copied().unwrap_or(sung.max(timing[k] + 300));
            lens[k] = (end - timing[k]).clamp(60, 1500);
        }
    }
    let el = elapsed.unwrap_or(i64::MAX / 4);
    let pop_of = |k: usize| {
        let tau = el - onsets[k];
        if tau < 0 || elapsed.is_none() { 0.0 } else { (-(tau as f32) / 170.0).exp() }
    };
    let beat = (0..words.len()).map(pop_of).fold(0.0f32, f32::max);
    let line_alpha = match (look.style, elapsed) {
        (0 | 5 | 11, Some(e)) => alpha * (e as f32 / 250.0).clamp(0.0, 1.0),
        _ => alpha,
    };
    let line_kick = if look.style == 0 { 1.0 + 0.08 * look.pulse(beat) } else { 1.0 };
    let typed = if elapsed.is_none() { usize::MAX } else { (el.max(0) as f64 * total as f64 / sung.max(1) as f64) as usize };
    let blink = (look.t * 2.5).fract() < 0.5;
    let singing = (0..words.len()).rev().find(|&k| el >= onsets[k]);

    if look.boxed || look.style == 5 {
        let widest = rows
            .iter()
            .map(|row| row.iter().map(|&k| widths[k]).sum::<f32>() + space * row.len().saturating_sub(1) as f32)
            .fold(0.0f32, f32::max)
            * scale;
        let pad = 4.0 * scale;
        draw.fill(
            [cx - widest / 2.0 - pad, top - pad * 0.6, widest + pad * 2.0, block_h + pad * 0.8],
            argb(0x000000, 0.55 * line_alpha),
        );
        if look.style == 5 {
            let f = (el.min(sung) as f32 / sung.max(1) as f32).clamp(0.0, 1.0);
            draw.fill(
                [cx - widest / 2.0 - pad, top + block_h + pad * 0.2 - scale, (widest + pad * 2.0) * f, scale.max(1.0)],
                argb(look.rgb(hue), 0.8 * line_alpha),
            );
        }
    }

    // How much each word grows this frame: its neighbours make room, so words never overlap.
    let grow_of = |k: usize| {
        let tau = el - onsets[k];
        let mut p = look.pulse(pop_of(k));
        if tau < 0 {
            p *= 0.4;
        }
        let mut z = fx(look, p, k, scale, 0).zoom;
        if look.style == 2 && tau >= 0 {
            z *= 1.0 + (0.55 * look.rhythm + 0.15) * (-(tau as f32) / 110.0).exp();
        }
        z.max(1.0)
    };
    for (ri, row) in rows.iter().enumerate() {
        let zooms: Vec<f32> = row.iter().map(|&k| grow_of(k)).collect();
        let w: f32 = row.iter().zip(&zooms).map(|(&k, z)| widths[k] * z).sum::<f32>() + space * row.len().saturating_sub(1) as f32;
        let mut x = cx - w * scale * line_kick / 2.0;
        let y = top + ri as f32 * row_h;
        for (j, &k) in row.iter().enumerate() {
            let word = words[k];
            let s = scale * line_kick;
            let ww = widths[k] * s;
            let slot = ww * zooms[j];
            let tau = el - onsets[k];
            let done = ((tau as f32) / lens[k] as f32).clamp(0.0, 1.0);
            let mut p = look.pulse(pop_of(k));
            if tau < 0 {
                p *= 0.4;
            }
            let f = fx(look, p, k, scale, look.rgb(hue + k as f32 * 0.05));
            let nudge = space * s * 0.45;
            let (wx, wy) = (x + (slot - ww) / 2.0 + f.dx.clamp(-nudge, nudge), y + f.dy);
            let lit = if tau >= 0 { 1.0 } else { 0.45 };
            match look.style {
                // Karaoke: the line waits dim, each word fills with colour as it is sung.
                1 => {
                    paint_zoom(draw, word, wx, wy, s, f.zoom, argb(0x8A8A8A, line_alpha * 0.9), true);
                    if done > 0.0 {
                        let zw = ww * f.zoom;
                        let zx = wx - (zw - ww) / 2.0;
                        let clip = draw.push_clip([zx - 1.0, wy - row_h, zw * done + 1.0, row_h * 3.0]).is_ok();
                        paint_zoom(draw, word, wx, wy, s, f.zoom, argb(f.rgb, line_alpha), true);
                        if clip {
                            let _ = draw.pop_clip();
                        }
                    }
                }
                // Bounce: words pop in one by one, jumping as they're sung.
                2 => {
                    if tau >= 0 {
                        let t = tau as f32;
                        let grow = 1.0 + (0.55 * look.rhythm + 0.15) * (-t / 110.0).exp();
                        let hop = (t / 95.0).sin().abs() * (-t / 260.0).exp() * 5.0 * scale * (0.3 + look.rhythm);
                        let a = (t / 90.0).clamp(0.0, 1.0) * line_alpha;
                        paint_zoom(draw, word, wx, wy - hop, s, grow * f.zoom, argb(f.rgb, a), true);
                    }
                }
                // Wave: letters ride a wave that swells with the beat.
                3 => {
                    let rainbow = look.color >= COLORS.len();
                    let amp = (1.2 + 3.0 * p) * scale;
                    paint_chars(draw, word, wx, wy, s, f.zoom, line_alpha * lit, |ci| {
                        let phase = look.t * 5.0 + (k * 7 + ci) as f32 * 0.55;
                        let rgb = if rainbow { hsv(look.t / 3.0 + (k * 7 + ci) as f32 * 0.04) } else { f.rgb };
                        (phase.sin() * amp, rgb)
                    });
                }
                // Neon: a glow around the letters that flares on the beat.
                4 => {
                    let glow = (0.22 + 0.35 * p) * line_alpha * lit;
                    let o = (0.8 + 0.6 * p) * scale.max(1.0) * 0.6;
                    for (gx, gy) in [(-o, 0.0), (o, 0.0), (0.0, -o), (0.0, o)] {
                        paint_zoom(draw, word, wx + gx, wy + gy, s, f.zoom, argb(f.rgb, glow), false);
                    }
                    paint_zoom(draw, word, wx, wy, s, f.zoom, argb(mix(0xFFFFFF, f.rgb, 0.25), line_alpha * lit), false);
                }
                // Cinema: a subtitle; words brighten as they're sung.
                5 => {
                    let a = line_alpha * (0.45 + 0.55 * done);
                    paint_zoom(draw, word, wx, wy, s, f.zoom, argb(mix(0xFFFFFF, f.rgb, 0.35), a), true);
                }
                // Typewriter: letters appear as they're sung, with a blinking cursor.
                6 => {
                    let n = word.chars().count();
                    let vis = typed.saturating_sub(starts[k]).min(n);
                    if vis > 0 {
                        let part: String = word.chars().take(vis).collect();
                        let z = s * f.zoom;
                        let px = wx - (ww * f.zoom - ww) / 2.0;
                        let py = wy - (z - s) * 4.0;
                        paint(draw, &part, px, py, z, argb(f.rgb, line_alpha), true);
                        if blink && typed >= starts[k] && typed < starts[k] + n + 1 && typed < total {
                            let cx2 = px + tw(draw, &part) * z;
                            paint(draw, "_", cx2, py, z, argb(0xFFFFFF, line_alpha), true);
                        }
                    }
                }
                // Fire: flickering flame colours that leap with the beat.
                7 => {
                    paint_chars(draw, word, wx, wy, s, f.zoom, line_alpha * lit, |ci| {
                        let n = (k * 5 + ci) as f32;
                        let heat = (look.t * 7.0 + n * 0.9).sin() * 0.5 + 0.5;
                        let rgb = mix(mix(0xFF3A00, 0xFFE040, heat), 0xFFFFFF, p * 0.5);
                        let lift = -(look.t * 11.0 + n * 1.3).sin().abs() * (0.6 + 2.0 * p) * scale * 0.5;
                        (lift, rgb)
                    });
                }
                // Glitch: split colours that tear apart on the beat.
                8 => {
                    let (nx, ny) = noise(k, look.t);
                    let o = (0.5 + 2.0 * p) * scale * 0.6;
                    let jump = if nx.abs() > 0.85 { nx * 2.0 * scale } else { 0.0 };
                    paint_zoom(draw, word, wx - o + jump, wy, s, f.zoom, argb(0xFF2060, line_alpha * 0.6 * lit), false);
                    paint_zoom(draw, word, wx + o + jump, wy + ny * p * scale, s, f.zoom, argb(0x20E0FF, line_alpha * 0.6 * lit), false);
                    paint_zoom(draw, word, wx + jump, wy, s, f.zoom, argb(mix(f.rgb, 0xFFFFFF, 0.4), line_alpha * lit), false);
                }
                // Rainbow: every letter its own colour, flowing.
                9 => {
                    paint_chars(draw, word, wx, wy, s, f.zoom, line_alpha * lit, |ci| {
                        (0.0, mix(hsv(look.t / 2.0 + (k * 7 + ci) as f32 * 0.06), 0xFFFFFF, p * 0.5))
                    });
                }
                // Outline: a black edge, easy to read anywhere.
                10 => {
                    let o = scale.max(1.0) * 0.5;
                    for (gx, gy) in [(-o, 0.0), (o, 0.0), (0.0, -o), (0.0, o)] {
                        paint_zoom(draw, word, wx + gx, wy + gy, s, f.zoom, argb(0x000000, line_alpha * lit * 0.9), false);
                    }
                    paint_zoom(draw, word, wx, wy, s, f.zoom, argb(f.rgb, line_alpha * lit), false);
                }
                // Giant: the word being sung grows big; sung ones stay, the rest wait dim.
                11 => {
                    if singing == Some(k) && tau < lens[k] + 250 {
                        let grow = 1.1 + 0.35 * (-(tau.max(0) as f32) / 400.0).exp();
                        paint_zoom(draw, word, wx, wy, s, f.zoom * grow, argb(f.rgb, line_alpha), true);
                    } else if tau >= 0 {
                        paint_zoom(draw, word, wx, wy, s, f.zoom, argb(mix(f.rgb, 0xAAAAAA, 0.35), line_alpha * 0.8), true);
                    } else {
                        paint_zoom(draw, word, wx, wy, s, 1.0, argb(0x9A9A9A, line_alpha * 0.45), true);
                    }
                }
                // Heartbeat: every word swells and flushes on the beat.
                12 => {
                    let z = f.zoom * (1.0 + 0.3 * p);
                    paint_zoom(draw, word, wx, wy, s, z, argb(mix(f.rgb, 0xFF5577, p * 0.6), line_alpha * lit), true);
                }
                // Rain: letters fall into place as they're sung.
                13 => {
                    let n = word.chars().count().max(1) as i64;
                    paint_chars4(draw, word, wx, wy, s, f.zoom, |ci, _| {
                        let at = onsets[k] + lens[k] * ci as i64 / n;
                        let age = (el - at) as f32;
                        if age < 0.0 {
                            return (0.0, 0.0, f.rgb, line_alpha * 0.12, None);
                        }
                        let fall = (1.0 - (age / 220.0).min(1.0)).powi(2) * 14.0 * scale;
                        (0.0, -fall, f.rgb, line_alpha * (age / 120.0).min(1.0), None)
                    });
                }
                // Disco: every beat each word gets a new colour.
                14 => {
                    let r = ((k as f32 + look.count * 7.0) * 12.9898).sin() * 43758.547;
                    let hue = r - r.floor();
                    let rgb = mix(hsv(hue), 0xFFFFFF, p * 0.6);
                    paint_zoom(draw, word, wx, wy, s, f.zoom * (1.0 + 0.12 * p), argb(rgb, line_alpha * lit), true);
                }
                // Echo: fading copies trail below, longer on the beat.
                15 => {
                    for e in (1..=3).rev() {
                        let d = e as f32 * (1.2 + 3.0 * p) * scale * 0.6;
                        paint_zoom(draw, word, wx, wy + d, s, f.zoom, argb(f.rgb, line_alpha * lit * 0.32 / e as f32), false);
                    }
                    paint_zoom(draw, word, wx, wy, s, f.zoom, argb(f.rgb, line_alpha * lit), true);
                }
                // Matrix: waiting letters flicker as code, sung ones settle green.
                16 => {
                    const CODE: [char; 12] = ['ｱ', 'ｲ', 'ｳ', 'ｴ', 'ｵ', 'ｶ', 'ｷ', 'ｸ', '0', '1', 'ﾊ', 'ﾐ'];
                    let n = word.chars().count().max(1) as i64;
                    let tick = (look.t * 12.0) as usize;
                    paint_chars4(draw, word, wx, wy, s, f.zoom, |ci, c| {
                        let at = onsets[k] + lens[k] * ci as i64 / n;
                        let age = el - at;
                        if age < 0 {
                            let g = CODE[(tick + k * 5 + ci * 3) % CODE.len()];
                            (0.0, 0.0, 0x22AA44, line_alpha * 0.45, if c == ' ' { None } else { Some(g) })
                        } else {
                            let rgb = mix(0xFFFFFF, 0x44FF77, (age as f32 / 300.0).min(1.0));
                            (0.0, 0.0, mix(rgb, 0xFFFFFF, p * 0.4), line_alpha, None)
                        }
                    });
                }
                // Explosion: letters fly apart on the beat and snap back.
                17 => {
                    let n = word.chars().count() as f32;
                    paint_chars4(draw, word, wx, wy, s, f.zoom, |ci, _| {
                        let (a, b) = noise(k * 31 + ci, look.count);
                        let dx = (ci as f32 - n / 2.0) * p * 1.6 * scale + a * p * 2.0 * scale;
                        (dx, b * p * 4.0 * scale, f.rgb, line_alpha * lit, None)
                    });
                }
                // Retro: an arcade 3D block shadow.
                18 => {
                    let depth = 3 + (p * 2.0) as i32;
                    for d in (1..=depth).rev() {
                        let o = d as f32 * 0.6 * scale.max(1.0) * 0.6;
                        paint_zoom(draw, word, wx + o, wy + o, s, f.zoom, argb(mix(f.rgb, 0x000000, 0.35 + 0.1 * d as f32), line_alpha * lit), false);
                    }
                    paint_zoom(draw, word, wx, wy, s, f.zoom, argb(mix(f.rgb, 0xFFFFFF, 0.3), line_alpha * lit), false);
                }
                // Shine: a light sweeps across the line.
                19 => {
                    let sweep = (look.t * 0.45).fract() * 1.6 - 0.3;
                    paint_chars4(draw, word, wx, wy, s, f.zoom, |ci, _| {
                        let at = (starts[k] + ci) as f32 / total as f32;
                        let b = (-((sweep - at) * 9.0).powi(2)).exp();
                        (0.0, 0.0, mix(f.rgb, 0xFFFFFF, b.max(p * 0.5)), line_alpha * lit, None)
                    });
                }
                // Swing: words rock side to side with the tempo.
                20 => {
                    let swing = if look.bpm > 0.0 { look.phase + look.count } else { look.t * 2.0 };
                    let a = (swing * std::f32::consts::PI + k as f32 * 0.7).sin();
                    let dx = a * (1.0 + 2.5 * look.rhythm) * scale;
                    let dy = -a.abs() * (0.5 + 2.0 * p) * scale;
                    paint_zoom(draw, word, wx + dx, wy + dy, s, f.zoom, argb(f.rgb, line_alpha * lit), true);
                }
                // Hologram: see-through cyan that flickers, with a ghost copy and a scan line.
                21 => {
                    let rgb = mix(0x66E0FF, f.rgb, 0.3);
                    let flick = 0.72 + 0.28 * (look.t * 31.0 + ri as f32 * 3.0 + k as f32).sin().abs();
                    let tear = if (look.t * 0.7).fract() < 0.04 { 2.0 * scale } else { 0.0 };
                    paint_zoom(draw, word, wx + 0.7 * scale + tear, wy, s, f.zoom, argb(0x3399FF, line_alpha * 0.28 * lit), false);
                    paint_zoom(draw, word, wx + tear, wy, s, f.zoom, argb(mix(rgb, 0xFFFFFF, p * 0.5), line_alpha * flick * lit * 0.85), false);
                    draw.fill([wx, wy + 8.6 * s, ww, (0.5 * scale).max(0.5)], argb(rgb, 0.22 * line_alpha));
                }
                // Long shadow: a long diagonal shadow behind the letters.
                22 => {
                    for d in (1..=8).rev() {
                        let o = d as f32 * 0.45 * scale.max(1.0) * 0.6;
                        paint_zoom(draw, word, wx + o, wy + o, s, f.zoom, argb(mix(f.rgb, 0x000000, 0.65), line_alpha * lit * 0.5 * (1.0 - d as f32 / 9.0)), false);
                    }
                    paint_zoom(draw, word, wx, wy, s, f.zoom, argb(f.rgb, line_alpha * lit), false);
                }
                // Gradient: the colour flows from one end of the line to the other.
                23 => {
                    let other = hsv(look.t * 0.08 + hue + 0.45);
                    paint_chars4(draw, word, wx, wy, s, f.zoom, |ci, _| {
                        let at = (starts[k] + ci) as f32 / total as f32;
                        (0.0, 0.0, mix(mix(f.rgb, other, at), 0xFFFFFF, p * 0.4), line_alpha * lit, None)
                    });
                }
                // Bubbles: every word in its own little pill that lights up when sung.
                24 => {
                    let pad = 1.6 * scale;
                    let (bx, by, bw, bh) = (wx - pad, wy - pad * 0.7, ww * f.zoom + pad * 2.0, 8.0 * s + pad * 1.4);
                    let col = if tau >= 0 { argb(f.rgb, 0.42 * line_alpha) } else { argb(0x000000, 0.38 * line_alpha) };
                    draw.fill([bx + pad * 0.5, by, bw - pad, bh], col);
                    draw.fill([bx, by + pad * 0.5, pad * 0.5, bh - pad], col);
                    draw.fill([bx + bw - pad * 0.5, by + pad * 0.5, pad * 0.5, bh - pad], col);
                    let txt = if tau >= 0 { mix(0xFFFFFF, f.rgb, 0.15) } else { 0xD8D8D8 };
                    paint_zoom(draw, word, wx, wy, s, f.zoom * (1.0 + 0.1 * p), argb(txt, line_alpha), true);
                }
                // Ice: frosty blue letters that twinkle.
                25 => {
                    let o = scale.max(1.0) * 0.45;
                    for (gx, gy) in [(-o, 0.0), (o, 0.0), (0.0, o)] {
                        paint_zoom(draw, word, wx + gx, wy + gy, s, f.zoom, argb(0x1F4E8C, line_alpha * lit * 0.6), false);
                    }
                    paint_chars4(draw, word, wx, wy, s, f.zoom, |ci, _| {
                        let b = (look.t * 4.0 + (k * 7 + ci) as f32 * 2.3).sin().max(0.0).powi(8);
                        (0.0, 0.0, mix(mix(0x9FDFFF, f.rgb, 0.15), 0xFFFFFF, b.max(p * 0.5)), line_alpha * lit, None)
                    });
                }
                // Gold: shining gold letters with a dark edge.
                26 => {
                    let o = scale.max(1.0) * 0.5;
                    for (gx, gy) in [(-o, 0.0), (o, 0.0), (0.0, -o), (0.0, o)] {
                        paint_zoom(draw, word, wx + gx, wy + gy, s, f.zoom, argb(0x3A2200, line_alpha * lit * 0.85), false);
                    }
                    paint_chars4(draw, word, wx, wy, s, f.zoom, |ci, _| {
                        let at = (starts[k] + ci) as f32 / total as f32;
                        let sh = ((look.t * 3.0 - at * 8.0).sin() + 1.0) / 2.0;
                        (0.0, 0.0, mix(mix(0xB8860B, 0xFFE38A, sh), 0xFFFFFF, p * 0.5), line_alpha * lit, None)
                    });
                }
                // Ink: copies of each word come together as it's sung.
                27 => {
                    if tau < 0 {
                        paint_zoom(draw, word, wx, wy, s, f.zoom, argb(f.rgb, line_alpha * 0.12), false);
                    } else {
                        let age = tau as f32;
                        let spread = (1.0 - age / 420.0).max(0.0).powi(2) * 6.0 * scale;
                        if spread > 0.05 {
                            for (gx, gy) in [(-1.0, -0.5), (1.0, 0.4), (-0.4, 1.0), (0.5, -1.0)] {
                                paint_zoom(draw, word, wx + gx * spread, wy + gy * spread, s, f.zoom, argb(f.rgb, line_alpha * 0.25), false);
                            }
                        }
                        paint_zoom(draw, word, wx, wy, s, f.zoom, argb(f.rgb, line_alpha * (age / 300.0).min(1.0)), true);
                    }
                }
                // Earthquake: the whole line shakes with the beat.
                28 => {
                    let (nx, ny) = noise(1000 + ri, look.t * 2.0);
                    let amp = (0.4 + 3.2 * look.pulse(beat).max(p)) * scale;
                    paint_zoom(draw, word, wx + nx * amp, wy + ny * amp, s, f.zoom, argb(f.rgb, line_alpha * lit), true);
                }
                // Spiral: letters spin into place as they're sung.
                29 => {
                    let n = word.chars().count().max(1) as i64;
                    paint_chars4(draw, word, wx, wy, s, f.zoom, |ci, _| {
                        let at = onsets[k] + lens[k] * ci as i64 / n;
                        let age = (el - at) as f32;
                        if age < 0.0 {
                            return (0.0, 0.0, f.rgb, line_alpha * 0.12, None);
                        }
                        let r = (1.0 - age / 520.0).max(0.0).powi(2) * 11.0 * scale;
                        let a = age / 70.0 + ci as f32;
                        (a.cos() * r, a.sin() * r, f.rgb, line_alpha * (age / 160.0).min(1.0), None)
                    });
                }
                // Fly in: each word arrives big and settles when it's sung.
                30 => {
                    if tau >= 0 {
                        let age = tau as f32;
                        let grow = 1.0 + 2.2 * (1.0 - age / 260.0).max(0.0).powi(2);
                        paint_zoom(draw, word, wx, wy, s, f.zoom * grow, argb(f.rgb, line_alpha * (age / 140.0).min(1.0)), true);
                    } else {
                        paint_zoom(draw, word, wx, wy, s, f.zoom, argb(f.rgb, line_alpha * 0.1), false);
                    }
                }
                // Ghost: sung words leave a ghost that floats up.
                31 => {
                    if tau >= 0 {
                        let age = tau as f32;
                        let rise = (age / 1000.0).min(1.5) * 6.0 * scale;
                        let ga = 0.4 * (1.0 - age / 1500.0).max(0.0);
                        if ga > 0.01 {
                            paint_zoom(draw, word, wx, wy - rise, s, f.zoom * (1.0 + age / 3000.0), argb(mix(f.rgb, 0xFFFFFF, 0.6), line_alpha * ga), false);
                        }
                    }
                    paint_zoom(draw, word, wx, wy, s, f.zoom, argb(mix(f.rgb, 0xFFFFFF, 0.3), line_alpha * lit * 0.9), true);
                }
                // Sticker: a thick white border like a sticker.
                32 => {
                    let o = scale.max(1.0) * 0.6;
                    for (gx, gy) in [(-o, 0.0), (o, 0.0), (0.0, -o), (0.0, o), (-o, -o), (o, -o), (-o, o), (o, o)] {
                        paint_zoom(draw, word, wx + gx, wy + gy, s, f.zoom, argb(0xFFFFFF, line_alpha * lit), false);
                    }
                    paint_zoom(draw, word, wx + o * 0.7, wy + o * 1.6, s, f.zoom, argb(0x000000, line_alpha * lit * 0.25), false);
                    paint_zoom(draw, word, wx, wy, s, f.zoom, argb(mix(f.rgb, 0x000000, 0.25), line_alpha * lit), false);
                }
                // Pulse: the whole line changes colour on every beat.
                33 => {
                    let rgb = mix(hsv(look.count * 0.13 + hue), 0xFFFFFF, look.tempo.max(p) * 0.5);
                    paint_zoom(draw, word, wx, wy, s, f.zoom * (1.0 + 0.1 * look.tempo * look.rhythm.max(0.3)), argb(rgb, line_alpha * lit), true);
                }
                // Classic: the whole line, gently pulsing.
                _ => {
                    paint_zoom(draw, word, wx, wy, s, f.zoom, argb(f.rgb, line_alpha), true);
                }
            }
            x += slot + space * s;
        }
    }
}

/// A line fixed in the world like a sign: each word sits at its own point along `along`, so
/// seen from the side the far words are smaller and closer together.
#[allow(clippy::too_many_arguments)]
fn render_fixed(
    host: &dyn ClientHost,
    draw: &mut dyn DrawContext,
    text: &str,
    centre: [f64; 3],
    along: [f64; 3],
    scale: f32,
    alpha: f32,
    look: &Look,
    hue: f32,
    elapsed: Option<i64>,
    sung: i64,
    timing: &[i64],
    [w, h]: [f32; 2],
    eye: [f64; 3],
) {
    let words: Vec<&str> = text.split_whitespace().collect();
    if words.is_empty() {
        return;
    }
    let widths: Vec<f32> = words.iter().map(|x| tw(draw, x)).collect();
    let space = tw(draw, " ");
    let total_w: f32 = widths.iter().sum::<f32>() + space * (words.len() - 1) as f32;
    // How many blocks one text pixel takes, so words on screen are as big as their spacing: from
    // how many screen pixels half a block takes where the line hangs.
    let dc = ((centre[0] - eye[0]).powi(2) + (centre[1] - eye[1]).powi(2) + (centre[2] - eye[2]).powi(2)).sqrt().max(0.5);
    let ppb = match (host.project(centre), host.project([centre[0], centre[1] + 0.5, centre[2]])) {
        (Some(a), Some(b)) => (((a[1] - b[1]) / 2.0 * h) as f64 / 0.5).abs(),
        _ => 0.0,
    };
    let unit = if ppb > 1.0 { (scale as f64 * 4.0 / dc) / ppb } else { scale as f64 * 0.0125 };
    let chars: usize = words.iter().map(|x| x.chars().count() + 1).sum::<usize>().max(1);
    let mut acc = 0usize;
    let mut x = -total_w / 2.0;
    let el = elapsed.unwrap_or(i64::MAX / 4);
    for (k, word) in words.iter().enumerate() {
        let mid = (x + widths[k] / 2.0) as f64 * unit;
        x += widths[k] + space;
        let onset = if timing.len() == words.len() { timing[k].max(0) } else { sung * acc as i64 / chars as i64 };
        let next = if timing.len() == words.len() {
            timing.get(k + 1).copied().unwrap_or(sung.max(onset + 300))
        } else {
            sung * (acc + word.chars().count() + 1) as i64 / chars as i64
        };
        acc += word.chars().count() + 1;
        let p = [centre[0] + along[0] * mid, centre[1], centre[2] + along[2] * mid];
        let Some([px, py, pz]) = host.project(p) else { continue };
        if !(-1.0..=1.0).contains(&pz) {
            continue;
        }
        let d = ((p[0] - eye[0]).powi(2) + (p[1] - eye[1]).powi(2) + (p[2] - eye[2]).powi(2)).sqrt().max(0.5);
        let s = (scale * 4.0 / d as f32).clamp(0.2, 10.0);
        let sx = (px + 1.0) / 2.0 * w;
        let sy = (1.0 - py) / 2.0 * h;
        if sx < -w * 0.5 || sx > w * 1.5 || sy < -h * 0.5 || sy > h * 1.5 {
            continue;
        }
        // Each word keeps its own karaoke timing.
        let e = elapsed.map(|_| el - onset);
        render_line(draw, word, sx, sy, s, alpha, look, hue + k as f32 * 0.05, e, (next - onset).max(120), w * 4.0, &[0]);
    }
}

impl Musica {
    fn my_screen(&self, host: &dyn ClientHost, screen: &ScreenView<'_>) -> bool {
        screen.id == "mod" && host.mod_screen() == Some(ID)
    }

    fn draw(&self, host: &dyn ClientHost, draw: &mut dyn DrawContext) {
        let Some(mut player) = try_lock(&self.player) else { return };
        player.follow_start(host);
        player.follow_pause(host);
        let [w, h] = draw.size();
        set_bold(false);
        set_ttf(0);
        set_lyric_alpha((host.setting_f64("lyrics_opacity").unwrap_or(100.0) / 100.0) as f32);

        if let Some((text, left)) = &player.toast {
            // 1.23.2: the mod's own notice, opposite the now-playing box. It keeps one size
            // (no more shrinking): a long song name is cut with "…" so it never leaves the
            // card, and a server song shows the face of who put it.
            let a = (*left as f32 / 12.0).min(1.0);
            let card_w = (w * 0.42).clamp(120.0, 280.0).min((w - 16.0).max(80.0));
            let face = player.toast_face;
            let lead = if face.is_some() { 12.0 } else { 0.0 };
            let line = menu::fit_parts(&|t: &str| draw.text_width(t), "", text, "", card_w - 12.0 - lead);
            let used = draw.text_width(&line) + 12.0 + lead;
            let cw = used.min(card_w).max(60.0);
            let widget_left = host.setting_f64("widget_x").unwrap_or(0.0) < 50.0;
            let x = if widget_left { w - cw - 6.0 } else { 6.0 };
            let y = 34.0;
            draw.fill_gradient([x, y, cw, 18.0], argb(0x201030, a * 0.9), argb(0x100818, a * 0.9));
            draw.fill([x, y, 2.0, 18.0], argb(0xB36BFF, a));
            draw.fill([x, y + 17.0, cw, 1.0], argb(0xB36BFF, a * 0.5));
            if let Some(uuid) = face.filter(|_| a > 0.3) {
                let _ = draw.gui_paint(&[GuiDraw::PlayerFace { uuid, x: (x + 6.0) as i32, y: (y + 5.0) as i32, size: 8, hat: true, flip: false, color: 0xFFFFFFFF }]);
            }
            draw.text(&line, [x + 6.0 + lead, y + 5.0], argb(0xFFFFFF, a), true);
        }
        let Some(p) = &player.now else {
            set_widget_width(0.0);
            return;
        };
        if !host.setting_bool("widget").unwrap_or(true) {
            set_widget_width(0.0);
        }
        let now = host.millis();
        let raw = p.ms(now);
        let paused = p.pause_at.is_some();
        let waiting = p.start.is_none();
        let duration = p.song.duration;
        let name = p.song.name.clone();
        let energy = p.song.energy.clone();
        let beat = energy.as_ref().map(|r| r.beat(raw));
        let ttf_pick = ttf_setting(host);
        // A real font has no fancy Unicode letters: the letter style is left plain with it.
        let font = if ttf_pick > 0 { 0 } else { (host.setting_choice("lyrics_font").unwrap_or(0) as usize).min(FONT_KEYS.len() - 1) };
        let make_look = |host: &dyn ClientHost| match beat {
            Some(b) => Look::from(host).with_beat(b),
            None => Look::from(host),
        };

        // Now playing: a small box in a top corner, with a progress bar (and little bars only
        // when the music bars are turned on).
        let beat_now = energy.as_deref().map(|e| (e.level.as_slice(), (raw / 50) as usize));
        let vis = if lite() { 0 } else { host.setting_choice("visualizer").unwrap_or(0) };
        if host.setting_bool("widget").unwrap_or(true) {
            // 1.23.0: a drawn play/pause icon, and the face of who put a server song.
            let who_face = if p.song.slot >= servidor::BASE { servidor::current_who().and_then(|w| servidor::face_of(&w)) } else { None };
            let lead = if who_face.is_some() { 22.0 } else { 11.0 };
            let title = name.clone();
            let time = if waiting {
                tr!("musica.ui.loading").to_string()
            } else {
                let t = match duration {
                    Some(d) => format!("{} / {}", clock(raw), clock(d)),
                    None => clock(raw),
                };
                match beat.filter(|b| b.bpm > 0.0 && !paused) {
                    Some(b) => format!("{t}  {:.0} BPM", b.bpm),
                    None => t,
                }
            };
            let bars_w = if vis > 0 && beat_now.is_some() && !waiting && !paused { 30.0 } else { 0.0 };
            // 1.23.2: one steady size: it never grows with a long name. The name that
            // doesn't fit slides slowly across the box instead.
            let max_w = (w * 0.34).clamp(110.0, 170.0).min((w - 4.0).max(90.0));
            let tw = (tw(draw, &title) + lead).max(tw(draw, &time) + bars_w) + 10.0;
            let tw = tw.clamp(110.0_f32.min(max_w), max_w);
            // 1.21.0: the box goes where the player moved it (from the menu's arrows).
            let mut px = (host.setting_f64("widget_x").unwrap_or(0.0) / 100.0).clamp(0.0, 1.0) as f32;
            let py = (host.setting_f64("widget_y").unwrap_or(0.0) / 100.0).clamp(0.0, 1.0) as f32;
            let mut hidden = false;
            // Near the top it keeps clear of the F3 screen's text, as before.
            if py < 0.15 && host.setting_bool("dodge_f3").unwrap_or(true) {
                let right = px >= 0.5;
                let corner = |r: bool| if r { mod_api::Corner::TopRight } else { mod_api::Corner::TopLeft };
                if !host.native_corner_shown(corner(right)) {
                    if host.native_corner_shown(corner(!right)) { px = 1.0 - px } else { hidden = true }
                }
            }
            let x = 2.0 + (w - tw - 4.0).max(0.0) * px;
            let wy = 2.0 + (h - 32.0).max(0.0) * py;
            // A long song name is cut with "…" so it stays inside the box.
            let room = tw - 8.0 - lead;
            let full_w = draw.text_width(&title);
            set_widget_width(if hidden { 0.0 } else { tw });
            if !hidden {
                draw.fill_gradient([x, wy, tw, 28.0], 0xC0201030, 0xC0100818);
                draw.fill([x, wy, 2.0, 28.0], 0xFFB36BFF);
                icon(draw, if paused { Icon::Pause } else { Icon::Play }, [x + 8.5, wy + 7.0], 6.0, 0xFFFFFFFF);
                if let Some(uuid) = who_face {
                    let _ = draw.gui_paint(&[GuiDraw::PlayerFace { uuid, x: (x + 14.0) as i32, y: (wy + 3.0) as i32, size: 8, hat: true, flip: false, color: 0xFFFFFFFF }]);
                }
                let tx = x + 3.0 + lead;
                if full_w <= room {
                    draw.text(&title, [tx, wy + 3.0], 0xFFFFFFFF, true);
                } else if draw.push_clip([tx, wy + 1.0, room, 11.0]).is_ok() {
                    // Pauses a moment at the start, then slides, and starts over.
                    let gap = 24.0;
                    let span = full_w + gap;
                    let t = (now % 1_000_000) as f32 / 1000.0;
                    let cycle = span / 22.0 + 1.5;
                    let phase = t % cycle;
                    let off = if phase < 1.5 { 0.0 } else { (phase - 1.5) * 22.0 };
                    draw.text(&title, [tx - off, wy + 3.0], 0xFFFFFFFF, true);
                    draw.text(&title, [tx - off + span, wy + 3.0], 0xFFFFFFFF, true);
                    let _ = draw.pop_clip();
                } else {
                    let cut = menu::fit_parts(&|t: &str| draw.text_width(t), "", &title, "", room);
                    draw.text(&cut, [tx, wy + 3.0], 0xFFFFFFFF, true);
                }
                let time = menu::fit_parts(&|t: &str| draw.text_width(t), "", &time, "", tw - 10.0 - bars_w);
                draw.text(&time, [x + 5.0, wy + 13.0], 0xFFBBAADD, true);
                if let Some(d) = duration.filter(|d| *d > 0) {
                    let f = (raw as f32 / d as f32).clamp(0.0, 1.0);
                    draw.fill([x + 5.0, wy + 23.0, tw - 10.0, 2.0], 0x60FFFFFF);
                    draw.fill([x + 5.0, wy + 23.0, (tw - 10.0) * f, 2.0], 0xFFB36BFF);
                }
                if let Some((e, i)) = beat_now.filter(|_| bars_w > 0.0) {
                    for b in 0..7usize {
                        let v = e.get(i.saturating_sub(b * 2)).copied().unwrap_or(0) as f32 / 9.0;
                        let bh = 1.0 + v * 8.0;
                        let col = hsv(b as f32 * 0.08 + now as f32 / 6000.0);
                        draw.fill([x + tw - 6.0 - (b as f32 + 1.0) * 3.5, wy + 21.0 - bh, 2.5, bh], argb(col, 0.9));
                    }
                }
            }
        }
        // The big bars: a ripple from the middle, the music's loudness spreading out.
        if let Some((e, i)) = beat_now.filter(|_| vis > 0 && !waiting) {
            let n = 25usize;
            let bw = 4.0;
            let total = n as f32 * (bw + 1.0);
            let x0 = w / 2.0 - total / 2.0;
            let look = Look::from(host);
            for b in 0..n {
                let d = (b as f32 - (n as f32 - 1.0) / 2.0).abs() as usize;
                let v = e.get(i.saturating_sub(d)).copied().unwrap_or(0) as f32 / 9.0;
                let bh = 1.0 + v * 14.0;
                let y = if vis == 1 { 4.0 } else { h - 58.0 - bh };
                draw.fill([x0 + b as f32 * (bw + 1.0), y, bw, bh], argb(look.rgb(b as f32 * 0.03), 0.75));
            }
        }

        // A banner with the song's name when it starts, and how sure we are it's the right song.
        // On a server the song announcement is already shown in the side notification;
        // do not place a second large banner over the middle of the screen.
        if p.song.slot < servidor::BASE && host.setting_bool("banner").unwrap_or(true) && !waiting && raw < 4200 {
            let a = (raw as f32 / 400.0).min(1.0).min(((4200 - raw) as f32 / 700.0).clamp(0.0, 1.0));
            set_bold(font == 1);
            let look = make_look(host);
            scaled_text(draw, tr!("musica.ui.now_playing_banner"), w / 2.0, h * 0.16, 1.0, argb(0xCCBBEE, a), true);
            prepare_ttf(host, ttf_pick, &name);
            set_ttf(ttf_pick);
            render_line(draw, &styled(&name, font), w / 2.0, h * 0.16 + 20.0, 2.0, a, &look, 0.0, Some(raw), 1600, w * 0.9, &[]);
            set_ttf(0);
            set_bold(false);
        }
        if !host.setting_bool("lyrics").unwrap_or(true) || waiting {
            player.floating.clear();
            player.placed = None;
            return;
        }
        // A song without lyrics shows its name instead, moving to the music.
        let lyrics = match p.song.lyrics.clone() {
            Some(l) => l,
            None if host.setting_bool("title_no_lyrics").unwrap_or(true) => {
                let text = if p.song.instrumental() { format!("♪ {name} · {} ♪", tr!("musica.ui.instrumental")) } else { format!("♪ {name} ♪") };
                Lyrics { lines: vec![Line { at: 0, text, words: Vec::new() }], ..Default::default() }
            }
            None => return,
        };
        let slot = p.song.slot;
        // The offset settings: positive shows the words sooner.
        let ms = raw + player.offset_of(host, slot);
        let scale = host.setting_f64("lyrics_size").unwrap_or(2.0) as f32;
        let look = make_look(host);
        let lyrics = styled_lyrics(&lyrics, font);
        set_bold(font == 1);
        if ttf_pick > 0 {
            if let Some(i) = lyrics.current(ms) {
                let (g0, g1) = lyrics.group(i);
                for k in g0.saturating_sub(1)..=(g1 + 1).min(lyrics.lines.len().saturating_sub(1)) {
                    prepare_ttf(host, ttf_pick, &lyrics.lines[k].text);
                }
            }
            for f in &player.floating {
                if let Some(l) = lyrics.lines.get(f.line) {
                    prepare_ttf(host, ttf_pick, &l.text);
                }
            }
            prepare_ttf(host, ttf_pick, " ");
        }
        set_ttf(ttf_pick);
        let current = lyrics.current(ms);
        // 1.21.0: lyrics are always on screen; the floating lines in the world are gone.
        let world = false;
        let camera = if world { host.camera() } else { None };

        if let Some(camera) = camera {
            self.draw_world(host, draw, &mut player, &camera, &lyrics, slot, current, ms, scale, &look, energy.as_deref());
            return;
        }
        player.floating.clear();
        player.placed = None;

        // On screen: the current line (all of them when several are sung together), with the
        // last and next small around it.
        let Some(i) = current else { return };
        let (g0, g1) = lyrics.group(i);
        let line = &lyrics.lines[g0];
        if line.text.trim().is_empty() {
            return;
        }
        let since = ms - line.at;
        let rise = (1.0 - (since as f32 / 300.0).clamp(0.0, 1.0)) * 6.0;
        let rows_of = |draw: &mut dyn DrawContext, t: &str| ((tw(draw, t) * scale) / (w * 0.9)).ceil().max(1.0);
        let mut heights = Vec::new();
        for k in g0..=g1 {
            heights.push(rows_of(draw, &lyrics.lines[k].text) * 11.0 * scale);
        }
        let gap = 3.0 * scale;
        let block = heights.iter().sum::<f32>() + gap * (heights.len() as f32 - 1.0);
        // 1.23.0: lyrics keep clear of boss bars (top) and the open chat (bottom).
        let dodge = host.setting_bool("lyrics_dodge").unwrap_or(true);
        let now_ms = host.millis();
        let top = if dodge && now_ms.saturating_sub(BOSS_SEEN.load(std::sync::atomic::Ordering::Relaxed)) < 250 {
            (BOSS_BOTTOM.load(std::sync::atomic::Ordering::Relaxed) as f32 + 6.0).max(36.0)
        } else {
            36.0
        };
        let chat_up = if dodge && now_ms.saturating_sub(CHAT_SEEN.load(std::sync::atomic::Ordering::Relaxed)) < 250 { 34.0 } else { 0.0 };
        let centre = match host.setting_choice("lyrics_place").unwrap_or(2) {
            0 => top + block / 2.0,
            1 => h / 2.0 - 20.0,
            _ => h - 66.0 - chat_up - block / 2.0,
        };
        let context = host.setting_bool("lyrics_context").unwrap_or(true);
        if context && g0 > 0 && !lyrics.lines[g0 - 1].text.trim().is_empty() {
            scaled_text(draw, &lyrics.lines[g0 - 1].text, w / 2.0, centre - block / 2.0 - 13.0, 1.0, argb(0xBBBBBB, 0.5 * lyric_alpha()), true);
        }
        let mut y = centre - block / 2.0;
        for (n, k) in (g0..=g1).enumerate() {
            let l = &lyrics.lines[k];
            let timing = word_timing(&lyrics, k, energy.as_deref());
            let hh = heights[n];
            // A second voice: another hue so you can tell who sings.
            render_line(draw, &l.text, w / 2.0, y + hh / 2.0 + rise, scale, 1.0, &look, n as f32 * 0.33, Some(ms - l.at), sung_span(&lyrics, k), w * 0.9, &timing);
            y += hh + gap;
        }
        if host.setting_bool("sparks").unwrap_or(false) {
            let spread = (tw(draw, &line.text) * scale).min(w * 0.9);
            sparks(draw, &look, w / 2.0, centre, spread, scale.min(2.0));
        }
        if context {
            if let Some(next) = lyrics.lines.get(g1 + 1).filter(|l| !l.text.trim().is_empty()) {
                scaled_text(draw, &next.text, w / 2.0, centre + block / 2.0 + 4.0, 1.0, argb(0xBBBBBB, 0.45 * lyric_alpha()), true);
            }
        }
    }

    /// Lyrics hanging in the world: each line appears in front of where you look, a few
    /// blocks away, stays where it appeared (it gets bigger as you walk up to it), rises
    /// slowly and fades out after the next lines come.
    #[allow(clippy::too_many_arguments)]
    fn draw_world(
        &self,
        host: &dyn ClientHost,
        draw: &mut dyn DrawContext,
        player: &mut Player,
        camera: &Camera,
        lyrics: &Lyrics,
        slot: u32,
        current: Option<usize>,
        ms: i64,
        scale: f32,
        look: &Look,
        energy: Option<&Rhythm>,
    ) {
        let [w, h] = draw.size();
        let keep = host.setting_f64("lyrics_lines").unwrap_or(3.0).clamp(1.0, 6.0) as usize;
        // A new line: retire the old ones and place it in front of the camera.
        if let Some(i) = current {
            if player.placed != Some((slot, i)) {
                player.placed = Some((slot, i));
                for f in &mut player.floating {
                    f.replaced.get_or_insert(ms);
                }
                let (g0, g1) = lyrics.group(i);
                if !lyrics.lines[i].text.trim().is_empty() {
                    let distance = host.setting_f64("lyrics_distance").unwrap_or(5.0);
                    let layout = host.setting_choice("world_layout").unwrap_or(0) as usize;
                    let facing = host.setting_choice("world_facing").unwrap_or(0) as usize;
                    let yaw = (camera.yaw as f64).to_radians();
                    let forward = [-yaw.sin(), 0.0, yaw.cos()];
                    let right = [-yaw.cos(), 0.0, -yaw.sin()];
                    let n = player.spawned;
                    player.spawned = player.spawned.wrapping_add(1);
                    let r1 = (player.random() % 1000) as f64 / 1000.0;
                    let r2 = (player.random() % 1000) as f64 / 1000.0;
                    let r3 = (player.random() % 1000) as f64 / 1000.0;
                    let c = camera.position;
                    // A point around you: `angle` radians from where you look (+ to the right).
                    let around = |angle: f64, d: f64, up: f64| {
                        let (sa, ca) = angle.sin_cos();
                        let dir = [forward[0] * ca + right[0] * sa, 0.0, forward[2] * ca + right[2] * sa];
                        ([c[0] + dir[0] * d, c[1] + up, c[2] + dir[2] * d], dir)
                    };
                    let d = distance * (0.9 + r1 * 0.2);
                    // Each line kept on screen gets its own height, so lines never land on each other.
                    let row = (scale as f64 * 0.5 + 0.3) * d / 5.0;
                    let slot_up = 0.7 - (n % keep.max(1) as u32) as f64 * row;
                    let (mut pos, mut dir) = match layout {
                        // To one side: you see it turning your head a little.
                        1 | 2 => {
                            let sign = if layout == 1 { -1.0 } else { 1.0 };
                            around(sign * (0.70 + r1 * 0.12), d, slot_up + r2 * 0.1)
                        }
                        // All around you, as if the lines circled you.
                        3 => around(n as f64 * 2.399 + r1 * 0.5, d, -0.2 + r2 * 0.9),
                        // High up, like a sky banner.
                        4 => around((r1 - 0.5) * 0.9, d * 0.8, 2.2 + r2 * 1.2),
                        // Anywhere around: in front, beside, behind, up or down.
                        6 => around(r1 * std::f64::consts::TAU, d * (0.7 + r3 * 0.6), -0.6 + r2 * 2.6),
                        // In front: centre, left, right in turn, a little up or down, near or far.
                        _ => {
                            let side = if keep == 1 { 0.0 } else { [0.0, -1.0, 1.0][(n % 3) as usize] * (0.8 + r1 * 1.2) * distance / 5.0 };
                            let up = if keep == 1 { -0.1 + r2 * 0.8 } else { slot_up + r2 * 0.1 };
                            ([c[0] + forward[0] * d + right[0] * side, c[1] + up, c[2] + forward[2] * d + right[2] * side], forward)
                        }
                    };
                    // The line runs across your view (it faces you from where it appeared).
                    let mut along = [-dir[2], 0.0, dir[0]];
                    if along[0] * right[0] + along[2] * right[2] < 0.0 {
                        along = [-along[0], 0.0, -along[2]];
                    }
                    // On the map: on the wall, the ground or whatever block you look at.
                    if layout == 5 {
                        if let Some(hit) = host.raycast((distance * 3.0).clamp(8.0, 40.0) as f32) {
                            let fx = hit.x - hit.block_x as f64;
                            let fy = hit.y - hit.block_y as f64;
                            let fz = hit.z - hit.block_z as f64;
                            let e = 0.002;
                            let normal = if fx < e {
                                [-1.0, 0.0, 0.0]
                            } else if fx > 1.0 - e {
                                [1.0, 0.0, 0.0]
                            } else if fz < e {
                                [0.0, 0.0, -1.0]
                            } else if fz > 1.0 - e {
                                [0.0, 0.0, 1.0]
                            } else if fy > 1.0 - e {
                                [0.0, 1.0, 0.0]
                            } else {
                                [0.0, -1.0, 0.0]
                            };
                            let stack = (n % keep.max(1) as u32) as f64 * 0.55 * scale as f64 / 2.0;
                            if normal[1] == 0.0 {
                                // A wall: like a sign stuck on it, the newest on top.
                                pos = [hit.x + normal[0] * 0.08, hit.y + 0.3 - stack, hit.z + normal[2] * 0.08];
                                along = [-normal[2], 0.0, normal[0]];
                                if along[0] * right[0] + along[2] * right[2] < 0.0 {
                                    along = [-along[0], 0.0, -along[2]];
                                }
                            } else if normal[1] > 0.0 {
                                // The ground: standing on it.
                                pos = [hit.x, hit.y + 0.55 + stack, hit.z];
                            } else {
                                pos = [hit.x, hit.y - 0.5 - stack, hit.z];
                            }
                            dir = [0.0; 3];
                        }
                    }
                    let _ = dir;
                    // Seen from the side: the line turns away from you.
                    if facing == 2 {
                        let a: f64 = if n % 2 == 0 { 0.95 } else { -0.95 };
                        let (sa, ca) = a.sin_cos();
                        along = [along[0] * ca - along[2] * sa, 0.0, along[0] * sa + along[2] * ca];
                    }
                    let fixed = (facing != 0 || layout == 5).then_some(along);
                    // Lines sung together hang one under the other.
                    for (m, k) in (g0..=g1).enumerate() {
                        let p2 = [pos[0], pos[1] - m as f64 * 0.5 * scale as f64 / 2.0, pos[2]];
                        player.floating.push(Floating {
                            line: k,
                            pos: p2,
                            born: ms,
                            replaced: None,
                            old_since: None,
                            hue: n as f32 * 0.17 + m as f32 * 0.33,
                            along: fixed,
                        });
                    }
                }
            }
        }
        // An old line leaves quickly, so it never sits under the new one.
        const FADE_OUT: i64 = 350;
        // The last `keep` lines stay; older ones fade out.
        let len = player.floating.len();
        for (k, f) in player.floating.iter_mut().enumerate() {
            if len - k > keep {
                f.old_since.get_or_insert(ms);
            }
        }
        player
            .floating
            .retain(|f| !f.old_since.is_some_and(|o| ms - o > FADE_OUT) && ms >= f.born - 100 && f.line < lyrics.lines.len());
        if player.floating.len() > keep + 4 {
            let extra = player.floating.len() - keep - 4;
            player.floating.drain(..extra);
        }

        // Farthest first, so nearer lines draw over them.
        let c = camera.position;
        let dist = |p: [f64; 3]| ((p[0] - c[0]).powi(2) + (p[1] - c[1]).powi(2) + (p[2] - c[2]).powi(2)).sqrt();
        let len = player.floating.len();
        let mut order: Vec<usize> = (0..len).collect();
        order.sort_by(|&a, &b| dist(player.floating[b].pos).total_cmp(&dist(player.floating[a].pos)));
        for k in order {
            let f = &player.floating[k];
            let age = (ms - f.born).max(0) as f64 / 1000.0;
            let sway = (age * 1.3 + f.hue as f64 * 9.0).sin() * 0.05;
            let pos = [f.pos[0], f.pos[1] + age.min(15.0) * 0.06 + sway, f.pos[2]];
            let d = dist(pos).max(0.5);
            let Some([x, y, z]) = host.project(pos) else { continue };
            if !(-1.0..=1.0).contains(&z) {
                continue;
            }
            let sx = (x + 1.0) / 2.0 * w;
            let sy = (1.0 - y) / 2.0 * h;
            if sx < -w || sx > 2.0 * w || sy < -h || sy > 2.0 * h {
                continue;
            }
            // Perspective: as big as `scale` at 4 blocks.
            let s = (scale * 4.0 / d as f32).clamp(0.25, 10.0);
            let fade_in = ((ms - f.born) as f32 / 250.0).clamp(0.0, 1.0);
            let alpha = match (f.replaced, f.old_since) {
                (None, None) => fade_in,
                (_, Some(o)) => 0.7 * (1.0 - (ms - o) as f32 / FADE_OUT as f32).clamp(0.0, 1.0),
                (Some(_), None) => 0.7,
            };
            let line = &lyrics.lines[f.line];
            let elapsed = if f.replaced.is_some() { None } else { Some(ms - line.at) };
            let timing = word_timing(lyrics, f.line, energy);
            if let Some(along) = f.along {
                render_fixed(host, draw, &line.text, pos, along, scale, alpha, look, f.hue, elapsed, sung_span(lyrics, f.line), &timing, [w, h], c);
            } else {
                // Kept whole on the screen: a long word makes the line smaller, and a line that
                // would run past an edge is pushed back in.
                let edge = 6.0;
                let room = (w - edge * 2.0).max(40.0);
                let longest = line.text.split_whitespace().map(|x| tw(draw, x)).fold(0.0f32, f32::max).max(1.0);
                let s = s.min(room / longest);
                let max = (230.0 * s).min(room);
                let bw = (tw(draw, &line.text) * s).min(max);
                // To one side: the line starts at its point and runs inward (left side to the right,
                // right side to the left), so it reads from where it sits and never leaves the screen.
                let sx = match host.setting_choice("world_layout").unwrap_or(0) {
                    1 => sx + bw / 2.0,
                    2 => sx - bw / 2.0,
                    _ => sx,
                };
                let sx = if sx + bw / 2.0 > 0.0 && sx - bw / 2.0 < w { sx.clamp(edge + bw / 2.0, w - edge - bw / 2.0) } else { sx };
                render_line(draw, &line.text, sx, sy, s, alpha, look, f.hue, elapsed, sung_span(lyrics, f.line), max, &timing);
                if f.replaced.is_none() && f.old_since.is_none() && host.setting_bool("sparks").unwrap_or(false) {
                    sparks(draw, look, sx, sy, bw, s.min(2.0));
                }
            }
        }
    }
}

// ---------------------------------------------------------------- menu

mod menu {
    use super::*;
    use mod_api::client::widgets::{Button, Outcome, TextField, WidgetId, Widgets};

    /// What a button of the menu does.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Act {
        /// The song in row `n` of the list (from the scroll).
        Row(usize),
        Up,
        Down,
        Prev,
        Toggle,
        Next,
        Tab(usize),
        // Música
        VolDown,
        VolUp,
        SyncDown,
        SyncUp,
        SongSyncDown,
        SongSyncUp,
        Shuffle,
        Repeat,
        Widget,
        Corner,
        Crossfade,
        Banner,
        MuteGame,
        // Server playback controls (local mute never changes the shared server state).
        ServerPause,
        ServerSkip,
        QueueRefresh,
        ServerMute,
        /// 1.19.7: this player's own volume, from the server view (nobody else hears a change).
        ServerVolDown,
        ServerVolUp,
        /// 1.19.7: move the shared song 10 s back or ahead, for everyone.
        ServerBack,
        ServerForward,
        /// 1.21.0: how loud the music stays in menus and interfaces (chests, furnaces…).
        MenuVolDown,
        MenuVolUp,
        /// 1.21.0: move the now-playing box around the screen.
        ServerWidget,
        /// 1.24.0: listen on my own / back to the shared music.
        Solo,
        /// 1.23.0: the jukebox where I stand, or none.
        JukeboxHere,
        JukeboxClear,
        WidgetLeft,
        WidgetRight,
        WidgetUp,
        WidgetDown,
        /// 1.21.0: the ✖ at the end of row `n` of the queue: take my song out.
        QueueDel(usize),
        // Letras
        Lyrics,
        Mode,
        SizeDown,
        SizeUp,
        AlphaDown,
        AlphaUp,
        DistDown,
        DistUp,
        LinesDown,
        LinesUp,
        Place,
        Context,
        Layout,
        Facing,
        // Estilo
        StyleDown,
        StyleUp,
        ColorDown,
        ColorUp,
        FontDown,
        FontUp,
        TtfDown,
        TtfUp,
        Boxed,
        // Ritmo
        FxDown,
        FxUp,
        SourceDown,
        SourceUp,
        RhythmDown,
        RhythmUp,
        Visualizer,
        Sparks,
        Theme,
        // Teclas
        /// The key in place `n` of KEY_ORDER: click it, then press the new key.
        Bind(usize),
        // Listas
        /// The "+" (or "✓") at the end of row `n` of the song list: in or out of the list.
        AddRow(usize),
        ListPrev,
        ListNext,
        NewList,
        RenameList,
        UseList,
        UseAll,
        DeleteList,
        /// Row `n` of the list's songs (from its scroll): plays it from the list.
        PlRow(usize),
        PlUp(usize),
        PlDown(usize),
        PlDel(usize),
        Reset,
        Close,
    }

    impl Act {
        /// The tab it lives on, or None when it always shows.
        fn tab(self) -> Option<usize> {
            use Act::*;
            match self {
                VolDown | VolUp | SyncDown | SyncUp | SongSyncDown | SongSyncUp | Shuffle | Repeat | Widget | Corner | Crossfade | Banner | MuteGame => Some(0),
                ServerPause | ServerSkip | QueueRefresh | ServerMute | ServerVolDown | ServerVolUp | ServerBack | ServerForward | MenuVolDown | MenuVolUp | ServerWidget | WidgetLeft | WidgetRight | WidgetUp | WidgetDown | JukeboxHere | JukeboxClear | Solo | QueueDel(_) => Some(SERVER_TAB),
                Lyrics | Mode | SizeDown | SizeUp | AlphaDown | AlphaUp | DistDown | DistUp | LinesDown | LinesUp | Place | Context | Layout | Facing => Some(1),
                StyleDown | StyleUp | ColorDown | ColorUp | FontDown | FontUp | TtfDown | TtfUp | Boxed | Theme => Some(2),
                FxDown | FxUp | SourceDown | SourceUp | RhythmDown | RhythmUp | Visualizer | Sparks => Some(3),
                Bind(_) => Some(KEYS_TAB),
                AddRow(_) | ListPrev | ListNext | NewList | RenameList | UseList | UseAll | DeleteList | PlRow(_) | PlUp(_) | PlDown(_) | PlDel(_) => Some(LISTS),
                _ => None,
            }
        }
    }

    const ROW_H: f32 = 18.0;
    /// 1.23.2: the server queue's rows are closer together so more songs fit.
    const QROW: f32 = 14.0;
    const GAP: f32 = 2.0;
    const OFF: [f32; 4] = [-5000.0, -5000.0, 1.0, 1.0];
    const TABS: [&str; 7] = ["musica.ui.tab.music", "musica.ui.tab.lyrics", "musica.ui.tab.style", "musica.ui.tab.rhythm", "musica.ui.tab.lists", "musica.ui.tab.keys", "musica.ui.tab.server"];
    const NTABS: usize = 7;
    const TAB_ICONS: [&str; 7] = ["♫", "✎", "✦", "♥", "☰", "⌨", "◉"];
    /// The playlists tab.
    const LISTS: usize = 4;
    /// The keys tab: the mod's keys, rebound with a click and a key press.
    const KEYS_TAB: usize = 5;
    /// Server-only queue and shared playback controls.
    const SERVER_TAB: usize = 6;
    /// The order the keys show in on the keys tab (two columns, read down).
    const KEY_ORDER: [&str; 9] = ["play", "next", "previous", "lyrics", "menu", "sooner", "later", "playlist", "photo"];
    /// The little "+" button at the end of each song row on the playlists tab.
    const ADD_W: f32 = 16.0;

    /// The menu's colours: border, background top and bottom, header top and
    /// bottom, accent, title text, soft text.
    #[derive(Clone, Copy)]
    struct Theme {
        border: u32,
        top: u32,
        bottom: u32,
        head_top: u32,
        head_bottom: u32,
        accent: u32,
        title: u32,
        soft: u32,
        back: u32,
    }
    /// The menu's colours (THEME_KEYS, setting "menu_theme"); the first, purple, is the default.
    const THEMES: [Theme; 7] = [
        Theme { border: 0xFF5A3A86, top: 0xE81A1029, bottom: 0xE80C0814, head_top: 0xFF5B3490, head_bottom: 0xFF2E1A4A, accent: 0xFFB36BFF, title: 0xFFFFE9A8, soft: 0xFFBBAADD, back: 0x140A28 },
        Theme { border: 0xFF2A5F8F, top: 0xE80B1C2E, bottom: 0xE8050C16, head_top: 0xFF1F6FA8, head_bottom: 0xFF0F3556, accent: 0xFF4FD2FF, title: 0xFFD8F6FF, soft: 0xFF9CC4DD, back: 0x061A2C },
        Theme { border: 0xFF8F4A2A, top: 0xE82A1410, bottom: 0xE8140808, head_top: 0xFFC2562F, head_bottom: 0xFF6A2A1A, accent: 0xFFFFA04A, title: 0xFFFFF0C8, soft: 0xFFE8B9A0, back: 0x2A1008 },
        Theme { border: 0xFF3D7A3A, top: 0xE8102214, bottom: 0xE8060E08, head_top: 0xFF3E8E3A, head_bottom: 0xFF1D4A1C, accent: 0xFF7CFF6B, title: 0xFFE8FFD8, soft: 0xFFA9D6A0, back: 0x0A1E0C },
        Theme { border: 0xFF555555, top: 0xF01A1A1A, bottom: 0xF00A0A0A, head_top: 0xFF3A3A3A, head_bottom: 0xFF222222, accent: 0xFFE6E6E6, title: 0xFFFFFFFF, soft: 0xFFB0B0B0, back: 0x101010 },
        Theme { border: 0xFFB0508A, top: 0xE82A1024, bottom: 0xE8140812, head_top: 0xFFE0609E, head_bottom: 0xFF7A2E62, accent: 0xFFFF8AD8, title: 0xFFFFE6F6, soft: 0xFFF0B6DA, back: 0x2A0C22 },
        Theme { border: 0xFF8F7A2A, top: 0xE8231C0A, bottom: 0xE8100C04, head_top: 0xFFB8922E, head_bottom: 0xFF5E4914, accent: 0xFFFFD24A, title: 0xFFFFF6D0, soft: 0xFFE0CE96, back: 0x221A06 },
    ];
    /// The theme chosen, set from the setting each time the menu draws.
    static THEME: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    fn theme() -> Theme {
        THEMES[THEME.load(std::sync::atomic::Ordering::Relaxed).min(THEMES.len() - 1)]
    }

    #[derive(Default)]
    pub struct Menu {
        /// 1.23.0: the now-playing box being dragged: where the mouse grabbed it, inside it.
        pub dragging: Option<[f32; 2]>,
        pub widgets: Widgets,
        acts: Vec<(WidgetId, Act, [f32; 4])>,
        search: Option<WidgetId>,
        /// The screen size the widgets were laid out for.
        size: [f32; 2],
        rows: usize,
        scroll: usize,
        /// Slots shown in the list now (after the search), in order.
        shown: Vec<u32>,
        /// Ask the tick to close the screen (it needs the mutable host).
        pub close: bool,
        tab: usize,
        /// Value labels between a pair of - / + buttons: (centre x, y, the "-" button).
        labels: Vec<(f32, f32, Act)>,
        left: [f32; 4],
        right: [f32; 4],
        list_top: f32,
        progress_y: f32,
        tabs_y: f32,
        /// Where the style preview draws.
        preview: [[f32; 4]; 4],
        /// Listas: the name box, the list being edited, its scroll, its rows and where they start.
        name_field: Option<WidgetId>,
        sel: usize,
        pl_scroll: usize,
        pl_rows: usize,
        pl_top: f32,
        /// The list "Borrar" was pressed once for (a second press deletes it).
        confirm_delete: Option<usize>,
        /// Songs in the list being edited, as last drawn (for the scroll).
        pl_len: usize,
        /// The pitch of the right panel's rows (20, closer on short screens).
        step: f32,
        /// Where the list's name box sits on the Listas tab.
        name_rect: [f32; 4],
        /// Server queue list area in the dedicated server tab.
        server_queue_y: f32,
        server_queue_rows: usize,
        server_queue_scroll: usize,
        /// Each shown button's whole label, when what fits on it is shorter (for its tooltip).
        full_labels: Vec<([f32; 4], String)>,
        /// The keys as the player has them bound (read once each time the menu opens).
        keys: Option<Vec<(String, &'static str)>>,
        /// Which slot each song of the list being edited is now (worked out once a frame).
        resolved: Vec<Option<u32>>,
        /// Teclas: the key waiting for its new key press (KEY_ORDER place).
        binding: Option<usize>,
        /// Key changes for the tick to make (it needs the mutable host): the key's id, the new
        /// key's name and its modifiers; an empty id puts every key back to its default.
        pub rebind: Vec<(&'static str, String, u32)>,
        /// The bindings as the game has them (read once, again after a change).
        bound: Option<Vec<RegisteredKeyBind>>,
        /// Where the hint under the keys sits.
        keys_hint_y: f32,
    }

    /// Each song's slot and name, for finding a list's songs.
    fn library(all: &[Song]) -> Vec<(u32, String)> {
        all.iter().map(|s| (s.slot, s.name.clone())).collect()
    }

    /// In a button label: splits the part that may be shortened from what is always kept
    /// before it (a number) and after it (the ♫ marks): `prefix SEP body SEP suffix`.
    pub const SEP: char = '\u{1}';
    /// At the start of a button label: the row is the one playing (a ▶ drawn at its left edge).
    pub const PLAYING: char = '\u{3}';

    /// `prefix + body + suffix`, with `body` cut from the right and "…" put in its place until
    /// it is at most `max` wide as `width` measures it (pixels, any script). The prefix (a
    /// number) is always kept; the suffix only while some of the body still shows.
    pub fn fit_parts(width: &dyn Fn(&str) -> f32, prefix: &str, body: &str, suffix: &str, max: f32) -> String {
        let full = format!("{prefix}{body}{suffix}");
        if width(&full) <= max {
            return full;
        }
        let chars: Vec<char> = body.chars().collect();
        for keep_suffix in [true, false] {
            let end = if keep_suffix { suffix } else { "" };
            for n in (1..chars.len()).rev() {
                let cut: String = chars[..n].iter().collect();
                let t = format!("{prefix}{}…{end}", cut.trim_end());
                if width(&t) <= max {
                    return t;
                }
            }
        }
        // Not even one letter fits: the prefix, cut itself if it must.
        let p: Vec<char> = format!("{prefix}…").chars().collect();
        for n in (0..=p.len()).rev() {
            let t: String = p[..n].iter().collect();
            if width(&t) <= max {
                return t;
            }
        }
        String::new()
    }

    /// `text` fitted into `max` pixels. A label made with [`SEP`] keeps its prefix and suffix.
    pub fn fit_label(width: &dyn Fn(&str) -> f32, text: &str, max: f32) -> String {
        let parts: Vec<&str> = text.split(SEP).collect();
        match parts.as_slice() {
            [p, b, s] => fit_parts(width, p, b, s, max),
            [p, b] => fit_parts(width, p, b, "", max),
            _ => fit_parts(width, "", text, "", max),
        }
    }

    /// `text` with the label markers taken out.
    pub fn plain_label(text: &str) -> String {
        text.chars().filter(|c| *c != SEP && *c != PLAYING).collect()
    }

    /// Lower case without accents, for searching.
    pub fn fold(s: &str) -> String {
        s.chars()
            .flat_map(|c| c.to_lowercase())
            .map(|c| match c {
                'á' | 'à' | 'â' | 'ä' | 'ã' => 'a',
                'é' | 'è' | 'ê' | 'ë' => 'e',
                'í' | 'ì' | 'î' | 'ï' => 'i',
                'ó' | 'ò' | 'ô' | 'ö' | 'õ' => 'o',
                'ú' | 'ù' | 'û' | 'ü' => 'u',
                'ñ' => 'n',
                'ç' => 'c',
                c => c,
            })
            .collect()
    }

    fn yes(on: bool) -> &'static str {
        if on { tr!("musica.ui.yes") } else { tr!("musica.ui.no") }
    }

    const REPEAT_NAMES: [&str; 3] = ["musica.ui.repeat.all", "musica.ui.repeat.one", "musica.ui.repeat.off"];

    /// A panel: soft shadow, rounded corners, a header with its title and a glowing accent line.
    fn panel(draw: &mut dyn DrawContext, rect: [f32; 4], title: &str) {
        let th = theme();
        let [x, y, w, h] = rect;
        // Shadow.
        draw.fill([x + 3.0, y + 4.0, w, h], 0x50000000);
        draw.fill([x + 1.0, y + 2.0, w + 1.0, h + 1.0], 0x30000000);
        // Border with the corners cut, so it looks rounded.
        draw.fill([x, y - 1.0, w, h + 2.0], th.border);
        draw.fill([x - 1.0, y, w + 2.0, h], th.border);
        draw.fill_gradient([x, y, w, h], th.top, th.bottom);
        draw.fill_gradient([x, y, w, 15.0], th.head_top, th.head_bottom);
        draw.fill([x, y, w, 1.0], 0x30FFFFFF);
        draw.fill([x, y + 15.0, w, 1.0], th.accent);
        draw.fill_gradient([x, y + 16.0, w, 4.0], (th.accent & 0x00FF_FFFF) | 0x40000000, th.accent & 0x00FF_FFFF);
        draw.text(title, [x + 6.0, y + 4.0], th.title, true);
    }

    /// A rounded little chip with a key and what it does.
    fn chip(draw: &mut dyn DrawContext, x: f32, y: f32, key: &str, what: &str) -> f32 {
        let th = theme();
        let kw = draw.text_width(key) + 6.0;
        let ww = draw.text_width(what) + 4.0;
        draw.fill([x + 1.0, y, kw - 2.0, 11.0], th.accent);
        draw.fill([x, y + 1.0, kw, 9.0], th.accent);
        draw.text(key, [x + 3.0, y + 2.0], 0xFF101010, false);
        draw.text(what, [x + kw + 2.0, y + 2.0], th.soft, true);
        kw + ww + 6.0
    }

    #[cfg(test)]
    mod layout_tests {
        use super::*;

        fn overlap(a: [f32; 4], b: [f32; 4]) -> bool {
            a[0] < b[0] + b[2] - 0.01 && b[0] < a[0] + a[2] - 0.01 && a[1] < b[1] + b[3] - 0.01 && b[1] < a[1] + a[3] - 0.01
        }

        /// Never shown at once: the world rows and the screen rows share a line.
        fn exclusive(a: Act, b: Act) -> bool {
            use Act::*;
            let world = |x: Act| matches!(x, DistDown | DistUp | LinesDown | LinesUp);
            let screen = |x: Act| matches!(x, Place | Context);
            (world(a) && screen(b)) || (world(b) && screen(a))
        }

        #[test]
        fn nothing_overlaps_at_common_gui_sizes() {
            // GUI sizes: 1920x1080 at scale 2, 3 and 4; 1366x768 at 3; 1280x720 at 2 and 3; 1600x900 at 3.
            for size in [[960.0, 540.0], [640.0, 360.0], [480.0, 270.0], [455.0, 256.0], [640.0, 360.0], [426.0, 240.0], [533.0, 300.0]] {
                let mut m = Menu::default();
                m.layout(size);
                let [w, h] = size;
                assert!(m.left[1] - 14.0 >= 3.0, "title off the top at {size:?}");
                assert!(m.left[1] + m.left[3] + 14.0 <= h, "key chips off the bottom at {size:?}");
                assert!(m.right[0] + m.right[2] <= w);
                let right: Vec<(Act, [f32; 4])> = m.acts.iter().filter(|(_, _, r)| r[0] >= m.right[0]).map(|(_, a, r)| (*a, *r)).collect();
                for (i, (a, ra)) in right.iter().enumerate() {
                    assert!(ra[1] + ra[3] <= m.right[1] + m.right[3], "{a:?} below the panel at {size:?}");
                    assert!(ra[0] + ra[2] <= m.right[0] + m.right[2] + 0.01, "{a:?} past the panel at {size:?}");
                    for (b, rb) in &right[i + 1..] {
                        let same_tab = a.tab().is_none() || b.tab().is_none() || a.tab() == b.tab();
                        if same_tab && !exclusive(*a, *b) && !(matches!(a, Act::Reset) && matches!(b, Act::Close)) {
                            assert!(!overlap(*ra, *rb), "{a:?} {ra:?} overlaps {b:?} {rb:?} at {size:?}");
                        }
                    }
                }
                // The name box sits in the grid, clear of its buttons.
                for (_, a, r) in &m.acts {
                    if matches!(a, Act::NewList | Act::RenameList) {
                        assert!(!overlap(m.name_rect, *r), "name box overlaps {a:?} at {size:?}");
                    }
                }
            }
        }
    }

    impl Menu {
        /// The menu opens: from the top, with the song list fresh.
        pub fn opened(&mut self) {
            self.size = [0.0, 0.0];
            self.scroll = 0;
            self.tab = if servidor::active() { SERVER_TAB } else { 0 };
            self.server_queue_scroll = 0;
            self.close = false;
            self.keys = None;
            self.bound = None;
            self.binding = None;
        }

        /// The key chips and key labels are read again (after a key change or a new language).
        pub fn keys_changed(&mut self) {
            self.keys = None;
            self.bound = None;
        }

        /// How the mod's key `id` reads now (None: unbound).
        fn bound_label(&self, host: &dyn ClientHost, id: &str) -> Option<String> {
            let k = match &self.bound {
                Some(all) => all.iter().find(|k| k.owner == ID && k.id == id).cloned(),
                None => host.all_keybinds().into_iter().find(|k| k.owner == ID && k.id == id),
            };
            match k {
                Some(k) => key_label(&k.key, k.modifiers),
                None => key_label(KEYS.iter().find(|(k, _)| *k == id).map(|(_, d)| *d).unwrap_or(""), 0),
            }
        }

        pub fn scroll_by(&mut self, by: i64) {
            let max = self.shown.len().saturating_sub(self.rows) as i64;
            self.scroll = (self.scroll as i64 + by).clamp(0, max.max(0)) as usize;
        }

        /// The mouse wheel: the list's songs when it is over them, else the song list.
        pub fn scroll_at(&mut self, at: [f32; 2], by: i64) {
            if self.tab == SERVER_TAB && at[0] >= self.right[0] {
                let max = servidor::queue().len().saturating_sub(self.server_queue_rows) as i64;
                self.server_queue_scroll = (self.server_queue_scroll as i64 + by).clamp(0, max.max(0)) as usize;
            } else if self.tab == LISTS && at[0] >= self.right[0] {
                self.pl_scroll_by(by);
            } else {
                self.scroll_by(by);
            }
        }

        fn pl_scroll_by(&mut self, by: i64) {
            let max = self.pl_len.saturating_sub(self.pl_rows) as i64;
            self.pl_scroll = (self.pl_scroll as i64 + by).clamp(0, max.max(0)) as usize;
        }

        /// The Listas buttons in thirds are too narrow for words: icons, with tooltips.
        fn narrow_lists(&self) -> bool {
            (self.right[2] - 12.0 - GAP * 2.0) / 3.0 < 62.0
        }

        /// Adding to a list: the Listas tab with a list chosen.
        fn adding(&self, player: &Player) -> bool {
            self.tab == LISTS && self.sel < player.lists.lists.len()
        }

        fn add(&mut self, rect: [f32; 4], act: Act) {
            let id = self.widgets.add_button(Button::new(rect, Text::literal("")));
            self.acts.push((id, act, rect));
        }

        /// A "- value +" row.
        fn pair(&mut self, x: f32, y: f32, col: f32, down: Act, up: Act) {
            let rh = self.step - 2.0;
            self.add([x, y, 20.0, rh], down);
            self.add([x + col - 20.0, y, 20.0, rh], up);
            self.labels.push((x + col / 2.0, y + (rh - 8.0) / 2.0, down));
        }

        /// Lays the buttons out for a screen of `[w, h]` GUI pixels.
        fn layout(&mut self, [w, h]: [f32; 2]) {
            let search = self.search.and_then(|id| self.widgets.text_field(id)).map(|f| f.value().to_string());
            let typed_name = self.name_field.and_then(|id| self.widgets.text_field(id)).map(|f| f.value().to_string());
            self.widgets = Widgets::new();
            self.acts.clear();
            self.labels.clear();
            self.size = [w, h];

            let col = 200.0f32.min((w - 40.0) / 2.0);
            let pad = 6.0;
            let cx = w / 2.0;
            // Room above the panels for the title tab (12 high) with a margin.
            let top = (h * 0.07).clamp(19.0, 30.0);
            let panel_h = (h - top - 18.0).min(272.0);
            let lx = cx - col - 8.0;
            let rx = cx + 8.0;
            self.left = [lx - pad, top, col + pad * 2.0, panel_h];
            self.right = [rx - pad, top, col + pad * 2.0, panel_h];

            // Left: search, the song list, and the scroll arrows.
            let field = self.widgets.add_text_field(TextField::new([lx, top + 19.0, col, 16.0], 512));
            if let Some(text) = search {
                if let Some(f) = self.widgets.text_field_mut(field) {
                    f.set_value(&text);
                }
            }
            self.search = Some(field);
            self.list_top = top + 39.0;
            let rows = (((top + panel_h - 26.0 - self.list_top) / ROW_H).floor() as usize).clamp(3, 18);
            self.rows = rows;
            for r in 0..rows {
                self.add([lx, self.list_top + r as f32 * ROW_H, col, ROW_H - 1.0], Act::Row(r));
            }
            let arrows = top + panel_h - 22.0;
            let half = (col - GAP) / 2.0;
            self.add([lx, arrows, half, ROW_H], Act::Up);
            self.add([lx + half + GAP, arrows, half, ROW_H], Act::Down);

            // Dedicated server view: only the shared library, global transport, local mute
            // and queue. Personal playback/settings widgets are not created in this mode.
            if servidor::active() {
                self.tab = SERVER_TAB;
                self.name_field = None;
                self.name_rect = OFF;
                self.progress_y = top + 40.0;
                let close_y = top + panel_h - 22.0;
                let mut step = 20.0f32;
                // 1.23.2: the buttons start right under the song (no empty gap) and the
                // now-playing box's switch and arrows share one row, to leave the queue room.
                let start = top + 52.0;
                while step > 14.0 && start + 8.0 * step + 26.0 > close_y - 2.0 {
                    step -= 1.0;
                }
                let rh = step - 2.0;
                self.step = step;
                self.tabs_y = start - 20.0; // retained only as an internal layout anchor
                // ⏪ pause ⏩: the jumps sit at both ends of the shared pause.
                let jump = 46.0f32.min(col / 4.0);
                self.add([rx, start, jump, rh], Act::ServerBack);
                self.add([rx + jump + GAP, start, col - 2.0 * (jump + GAP), rh], Act::ServerPause);
                self.add([rx + col - jump, start, jump, rh], Act::ServerForward);
                self.add([rx, start + step, half, rh], Act::ServerSkip);
                self.add([rx + half + GAP, start + step, half, rh], Act::ServerMute);
                // Local volume: only this player's speakers, the others keep theirs.
                self.pair(rx, start + 2.0 * step, col, Act::ServerVolDown, Act::ServerVolUp);
                // 1.21.0: how loud it stays in menus, and the now-playing box: on/off and where.
                self.pair(rx, start + 3.0 * step, col, Act::MenuVolDown, Act::MenuVolUp);
                self.add([rx, start + 4.0 * step, half, rh], Act::ServerWidget);
                let arrow = (half - 3.0 * GAP) / 4.0;
                for (i, a) in [Act::WidgetLeft, Act::WidgetUp, Act::WidgetDown, Act::WidgetRight].into_iter().enumerate() {
                    self.add([rx + half + GAP + i as f32 * (arrow + GAP), start + 4.0 * step, arrow, rh], a);
                }
                // 1.23.0: the jukebox: where I stand, or none.
                self.add([rx, start + 5.0 * step, half, rh], Act::JukeboxHere);
                self.add([rx + half + GAP, start + 5.0 * step, half, rh], Act::JukeboxClear);
                // 1.24.0: on my own, or with everyone.
                self.add([rx, start + 6.0 * step, col, rh], Act::Solo);
                self.server_queue_y = start + 7.0 * step + 4.0;
                // The vote count is shown on the skip button; leave room for the queue title.
                self.server_queue_rows = ((close_y - self.server_queue_y - 25.0) / QROW).floor().max(0.0) as usize;
                for r in 0..self.server_queue_rows {
                    let y = self.server_queue_y + 12.0 + r as f32 * QROW - 2.0;
                    self.add([rx + col - ADD_W - 4.0, y, ADD_W, QROW - 1.0], Act::QueueDel(r));
                }
                self.add([rx, close_y, col, ROW_H], Act::Close);
                return;
            }

            // Personal mode: what plays, transport, tabs and individual settings.
            self.progress_y = top + 40.0;
            let y = top + 46.0;
            let close_y = top + panel_h - 22.0;
            // The rows' pitch: 20 when there is room, closer on short screens (GUI scale 4 at
            // 1080p) so the longest tab (Música, 7 rows) still ends above «Listo».
            let mut step = 20.0f32;
            while step > 14.0 && y + (step - 2.0) + 4.0 + 20.0 + 6.0 * step + (step - 2.0) > close_y - 2.0 {
                step -= 1.0;
            }
            let rh = step - 2.0;
            self.step = step;
            self.add([rx, y, 40.0, rh], Act::Prev);
            self.add([rx + 40.0 + GAP, y, col - 80.0 - GAP * 2.0, rh], Act::Toggle);
            self.add([rx + col - 40.0, y, 40.0, rh], Act::Next);
            self.tabs_y = y + rh + 4.0;
            let quarter = (col - GAP * (NTABS as f32 - 1.0)) / NTABS as f32;
            for t in 0..NTABS {
                self.add([rx + t as f32 * (quarter + GAP), self.tabs_y, quarter, 16.0], Act::Tab(t));
            }
            let start = self.tabs_y + 20.0;

            // Música
            let mut y = start;
            self.pair(rx, y, col, Act::VolDown, Act::VolUp);
            y += step;
            self.pair(rx, y, col, Act::SyncDown, Act::SyncUp);
            y += step;
            self.pair(rx, y, col, Act::SongSyncDown, Act::SongSyncUp);
            y += step;
            for (a, b) in [(Act::Shuffle, Act::Repeat), (Act::Widget, Act::Corner), (Act::Crossfade, Act::Banner)] {
                self.add([rx, y, half, rh], a);
                self.add([rx + half + GAP, y, half, rh], b);
                y += step;
            }
            self.add([rx, y, col, rh], Act::MuteGame);

            // Letras
            let mut y = start;
            self.add([rx, y, col, rh], Act::Lyrics);
            y += step;
            self.pair(rx, y, col, Act::SizeDown, Act::SizeUp);
            y += step;
            self.pair(rx, y, col, Act::AlphaDown, Act::AlphaUp);
            y += step;
            // World: distance, lines and where. Screen: place and context, in the same rows.
            self.pair(rx, y, col, Act::DistDown, Act::DistUp);
            self.add([rx, y, col, rh], Act::Place);
            y += step;
            self.pair(rx, y, col, Act::LinesDown, Act::LinesUp);
            self.add([rx, y, col, rh], Act::Context);
            y += step;
            self.add([rx, y, half, rh], Act::Layout);
            self.add([rx + half + GAP, y, half, rh], Act::Facing);

            // Estilo
            let mut y = start;
            self.pair(rx, y, col, Act::StyleDown, Act::StyleUp);
            y += step;
            self.pair(rx, y, col, Act::ColorDown, Act::ColorUp);
            y += step;
            self.pair(rx, y, col, Act::TtfDown, Act::TtfUp);
            y += step;
            self.pair(rx, y, col, Act::FontDown, Act::FontUp);
            y += step;
            self.add([rx, y, col, rh], Act::Boxed);
            y += step;
            self.add([rx, y, col, rh], Act::Theme);
            y += step + 2.0;
            self.preview[2] = [rx, y, col, (close_y - y - 4.0).max(0.0)];

            // Ritmo
            let mut y = start;
            self.pair(rx, y, col, Act::FxDown, Act::FxUp);
            y += step;
            self.pair(rx, y, col, Act::SourceDown, Act::SourceUp);
            y += step;
            self.pair(rx, y, col, Act::RhythmDown, Act::RhythmUp);
            y += step;
            self.add([rx, y, col, rh], Act::Visualizer);
            y += step;
            self.add([rx, y, col, rh], Act::Sparks);
            y += step + 2.0;
            self.preview[3] = [rx, y, col, (close_y - y - 4.0).max(0.0)];

            // Servidor: controls that affect everyone, plus a separate local mute.
            let mut y = start;
            self.add([rx, y, col, rh], Act::ServerPause);
            y += step;
            self.add([rx, y, half, rh], Act::ServerSkip);
            self.add([rx + half + GAP, y, half, rh], Act::QueueRefresh);
            y += step;
            self.add([rx, y, col, rh], Act::ServerMute);
            y += step + 3.0;
            self.server_queue_y = y;
            // Reserve space for the vote and queue headings plus the bottom action row.
            self.server_queue_rows = ((close_y - y - 32.0) / ROW_H).floor().max(0.0) as usize;

            // Listas: which list, its name, use it, then its songs.
            for r in 0..rows {
                self.add([lx + col - ADD_W, self.list_top + r as f32 * ROW_H, ADD_W, ROW_H - 1.0], Act::AddRow(r));
            }
            let mut y = start;
            self.pair(rx, y, col, Act::ListPrev, Act::ListNext);
            y += step;
            // The name row and the row under it share one grid of thirds.
            let third = (col - GAP * 2.0) / 3.0;
            let fh = rh.min(16.0);
            self.name_rect = [rx, y + (rh - fh) / 2.0, third, fh];
            let field = self.widgets.add_text_field(TextField::new(self.name_rect, playlists::MAX_NAME));
            if let Some(text) = typed_name {
                if let Some(f) = self.widgets.text_field_mut(field) {
                    f.set_value(&text);
                }
            }
            self.name_field = Some(field);
            self.add([rx + third + GAP, y, third, rh], Act::NewList);
            self.add([rx + (third + GAP) * 2.0, y, third, rh], Act::RenameList);
            y += step;
            self.add([rx, y, third, rh], Act::UseList);
            self.add([rx + third + GAP, y, third, rh], Act::UseAll);
            self.add([rx + (third + GAP) * 2.0, y, third, rh], Act::DeleteList);
            y += step + 2.0;
            self.pl_top = y;
            self.pl_rows = (((close_y - 2.0 - y) / step).floor() as usize).clamp(1, 12);
            let small = 16.0;
            let name_w = col - (small + GAP) * 3.0;
            for r in 0..self.pl_rows {
                let ry = y + r as f32 * step;
                self.add([rx, ry, name_w, step - 1.0], Act::PlRow(r));
                self.add([rx + name_w + GAP, ry, small, step - 1.0], Act::PlUp(r));
                self.add([rx + name_w + GAP + small + GAP, ry, small, step - 1.0], Act::PlDown(r));
                self.add([rx + name_w + (GAP + small) * 2.0 + GAP, ry, small, step - 1.0], Act::PlDel(r));
            }

            // Teclas: the mod's keys in two columns, read down; a hint under them.
            let per_col = KEY_ORDER.len().div_ceil(2);
            for i in 0..KEY_ORDER.len() {
                let (column, row) = (i / per_col, i % per_col);
                self.add([rx + column as f32 * (half + GAP), start + row as f32 * step, half, rh], Act::Bind(i));
            }
            self.keys_hint_y = start + per_col as f32 * step + 4.0;

            self.add([rx, close_y, half, ROW_H], Act::Reset);
            self.add([rx + half + GAP, close_y, half, ROW_H], Act::Close);
        }

        /// The songs the search leaves, in their numbered order. It looks in the name, the
        /// identified artist and title and the lyrics' tags, without caring for accents; every
        /// word typed must be there. "?" lists the songs to check, "♪" the instrumentals.
        fn filter(&mut self, all: &[Song]) {
            let query = self.search.and_then(|id| self.widgets.text_field(id)).map(|f| fold(f.value())).unwrap_or_default();
            let words: Vec<&str> = query.split_whitespace().collect();
            self.shown = all
                .iter()
                .filter(|s| {
                    if words.is_empty() {
                        return true;
                    }
                    let mut hay = s.name.clone();
                    if let Some(i) = &s.info {
                        hay.push(' ');
                        hay.push_str(&i.identified);
                    }
                    if let Some(l) = &s.lyrics {
                        for t in [&l.artist, &l.title].into_iter().flatten() {
                            hay.push(' ');
                            hay.push_str(t);
                        }
                    }
                    let hay = fold(&hay);
                    words.iter().all(|w| match *w {
                        "♪" => s.instrumental(),
                        // "?": the songs to look at in PREPARAR_CANCIONES (no lyrics, or unsure ones).
                        "?" => !s.instrumental() && (s.lyrics.is_none() || s.info.as_ref().is_some_and(|i| i.to_check())),
                        w => hay.contains(w) || s.slot.to_string() == w,
                    })
                })
                .map(|s| s.slot)
                .collect();
            self.scroll_by(0);
        }

        /// A button's label and whether it can be pressed; None hides it.
        fn label(&self, host: &dyn ClientHost, act: Act, player: &Player, all: &[Song]) -> Option<(String, bool)> {
            if act.tab().is_some_and(|t| t != self.tab) {
                return None;
            }
            let b = |k: &str, d: bool| host.setting_bool(k).unwrap_or(d);
            let c = |k: &str, d: u32| host.setting_choice(k).unwrap_or(d) as usize;
            let playing = player.now.as_ref().map(|p| p.song.slot);
            let world = false;
            Some(match act {
                Act::Row(r) => {
                    let slot = *self.shown.get(self.scroll + r)?;
                    let song = all.iter().find(|s| s.slot == slot)?;
                    let mark = match &song.lyrics {
                        Some(l) if l.lines.iter().any(|x| !x.words.is_empty()) => " ♫✦".to_string(),
                        Some(_) => " ♫".to_string(),
                        None if song.instrumental() => " ♪".to_string(),
                        None => String::new(),
                    };
                    let lead = if playing == Some(slot) { PLAYING.to_string() } else if servidor::active() { "+ ".to_string() } else { String::new() };
                    (format!("{lead}{SEP}{}{SEP}{mark}", song.name), true)
                }
                Act::Up => ("▲".into(), self.scroll > 0),
                Act::Down => ("▼".into(), self.scroll + self.rows < self.shown.len()),
                // 1.23.0: drawn as icons over the button (see `icons`).
                Act::Prev => ((if servidor::active() { "↻" } else { " " }).into(), !all.is_empty()),
                Act::Next => (" ".into(), !all.is_empty()),
                Act::Toggle if servidor::active() => {
                    let current = servidor::current(host);
                    let enabled = current.is_some() || !all.is_empty();
                    let label = match current.as_ref() {
                        Some((_, _, _, true)) => tr!("musica.ui.server_resume"),
                        Some(_) => tr!("musica.ui.server_pause"),
                        None => tr!("musica.ui.play"),
                    };
                    (label.into(), enabled)
                }
                Act::Toggle => ((if playing.is_some() { tr!("musica.ui.stop") } else { tr!("musica.ui.play") }).into(), !all.is_empty()),
                Act::Tab(t) => {
                    if t == SERVER_TAB && !servidor::active() {
                        return None;
                    }
                    // Icons always; the name too when the tabs are wide enough.
                    let wide = (self.right[2] - 12.0 - GAP * (NTABS as f32 - 1.0)) / NTABS as f32 >= 52.0;
                    (if wide { format!("{} {}", TAB_ICONS[t], tr!(TABS[t])) } else { TAB_ICONS[t].to_string() }, true)
                }
                Act::VolDown | Act::ServerVolDown | Act::SyncDown | Act::SizeDown | Act::RhythmDown | Act::AlphaDown => ("-".into(), true),
                Act::VolUp | Act::ServerVolUp | Act::SyncUp | Act::SizeUp | Act::RhythmUp | Act::AlphaUp => ("+".into(), true),
                Act::SongSyncDown => ("-".into(), playing.is_some()),
                Act::SongSyncUp => ("+".into(), playing.is_some()),
                Act::Crossfade => (tr!("musica.ui.crossfade", yes(b("crossfade", true))), true),
                Act::Layout if world => (tr!("musica.ui.layout", option_name("layout", &LAYOUT_KEYS, c("world_layout", 0))), true),
                Act::Facing if world => (tr!("musica.ui.facing", option_name("facing", &FACING_KEYS, c("world_facing", 0))), true),
                Act::Layout | Act::Facing => return None,
                Act::FxDown | Act::SourceDown => ("◀".into(), true),
                Act::FxUp | Act::SourceUp => ("▶".into(), true),
                Act::Visualizer => (tr!("musica.ui.visualizer", option_name("vis", &["off", "top", "bottom"], c("visualizer", 0))), true),
                Act::Sparks => (tr!("musica.ui.sparks", yes(b("sparks", false))), true),
                Act::Theme => (tr!("musica.ui.theme", option_name("theme", &THEME_KEYS, c("menu_theme", 0))), true),
                Act::StyleDown | Act::ColorDown | Act::TtfDown => ("◀".into(), true),
                Act::StyleUp | Act::ColorUp | Act::TtfUp => ("▶".into(), true),
                Act::FontDown => ("◀".into(), c("lyrics_ttf", 0) == 0),
                Act::FontUp => ("▶".into(), c("lyrics_ttf", 0) == 0),
                Act::Banner => (tr!("musica.ui.banner", yes(b("banner", true))), true),
                Act::DistDown | Act::LinesDown if world => ("-".into(), true),
                Act::DistUp | Act::LinesUp if world => ("+".into(), true),
                Act::DistDown | Act::LinesDown | Act::DistUp | Act::LinesUp => return None,
                Act::Place if !world => (tr!("musica.ui.place", option_name("place", &["top", "middle", "bottom"], c("lyrics_place", 2))), true),
                Act::Context if !world => (tr!("musica.ui.context", yes(b("lyrics_context", true))), true),
                Act::Place | Act::Context => return None,
                Act::Mode => return None,
                Act::Lyrics => (tr!("musica.ui.lyrics", yes(b("lyrics", true))), true),
                Act::Shuffle => (tr!("musica.ui.shuffle", yes(b("shuffle", false))), true),
                Act::Repeat => (tr!(REPEAT_NAMES[c("repeat", 0).min(2)]).to_string(), true),
                Act::Widget => (tr!("musica.ui.widget", yes(b("widget", true))), true),
                Act::Corner => ((if host.setting_f64("widget_x").unwrap_or(0.0) >= 50.0 { tr!("musica.ui.corner.right") } else { tr!("musica.ui.corner.left") }).into(), b("widget", true)),
                Act::MuteGame => (tr!("musica.ui.mute_game", yes(b("mute_game_music", true))), true),
                Act::ServerPause => {
                    let paused = servidor::current(host).is_some_and(|(_, _, _, paused)| paused);
                    let key = match (servidor::solo(), paused) {
                        (true, true) => "musica.ui.solo_resume",
                        (true, false) => "musica.ui.solo_pause",
                        (false, true) => "musica.ui.server_resume",
                        (false, false) => "musica.ui.server_pause",
                    };
                    (tr!(key).to_string(), servidor::current(host).is_some())
                }
                Act::ServerSkip if servidor::solo() => (tr!("musica.ui.solo_next").to_string(), true),
                Act::ServerSkip => {
                    let (votes, need) = servidor::vote_status();
                    (tr!("musica.ui.server_vote_skip", votes, need).to_string(), servidor::current(host).is_some())
                }
                Act::QueueRefresh => (tr!("musica.ui.server_refresh").to_string(), servidor::active()),
                Act::ServerBack => ("⏪ 10s".to_string(), servidor::current(host).is_some()),
                Act::MenuVolDown => ("-".into(), true),
                Act::MenuVolUp => ("+".into(), true),
                Act::ServerWidget => (tr!("musica.ui.server_widget", yes(b("widget", true))), true),
                Act::WidgetLeft => ("◀".into(), b("widget", true)),
                Act::JukeboxHere => (tr!("musica.ui.jukebox_here").to_string(), servidor::active()),
                Act::Solo => (tr!(if servidor::solo() { "musica.ui.solo_on" } else { "musica.ui.solo_off" }).to_string(), servidor::active()),
                Act::JukeboxClear => (tr!("musica.ui.jukebox_clear").to_string(), servidor::jukebox_set()),
                Act::WidgetRight => ("▶".into(), b("widget", true)),
                Act::WidgetUp => ("▲".into(), b("widget", true)),
                Act::WidgetDown => ("▼".into(), b("widget", true)),
                Act::QueueDel(r) => {
                    let queue = servidor::queue();
                    let item = queue.get(self.server_queue_scroll + r)?;
                    if !servidor::is_mine(item) {
                        return None;
                    }
                    ("✖".into(), true)
                }
                Act::ServerForward => ("10s ⏩".to_string(), servidor::current(host).is_some()),
                Act::ServerMute => (tr!("musica.ui.server_mute", yes(b("server_mute", false))).to_string(), servidor::active()),
                Act::Boxed => (tr!("musica.ui.boxed", yes(b("lyrics_box", false))), true),
                Act::Reset if self.tab == LISTS => return None,
                Act::Reset => (tr!("musica.ui.reset", tr!(TABS[self.tab]).to_lowercase()), true),
                Act::Bind(i) => {
                    let id = KEY_ORDER[i];
                    let name = tr!(&format!("musica.ui.chip.{id}"));
                    if self.binding == Some(i) {
                        (format!("{name}: {}", tr!("musica.ui.keys.press")), true)
                    } else {
                        let key = self.bound_label(host, id).unwrap_or_else(|| tr!("musica.ui.keys.none").to_string());
                        (format!("{name}: {SEP}{key}{SEP}"), true)
                    }
                }
                Act::AddRow(r) => {
                    let list = player.lists.lists.get(self.sel)?;
                    let slot = *self.shown.get(self.scroll + r)?;
                    let song = all.iter().find(|s| s.slot == slot)?;
                    let inside = player.lists.position(self.sel, slot, &song.name).is_some();
                    ((if inside { "✓" } else { "+" }).into(), inside || list.songs.len() < playlists::MAX_SONGS)
                }
                Act::ListPrev => ("◀".into(), player.lists.lists.len() > 1),
                Act::ListNext => ("▶".into(), player.lists.lists.len() > 1),
                Act::NewList => ((if self.narrow_lists() { "+" } else { tr!("musica.ui.list.new") }).into(), player.lists.lists.len() < playlists::MAX_LISTS),
                Act::RenameList => {
                    let typed = self.name_field.and_then(|id| self.widgets.text_field(id)).map(|f| playlists::clean_name(f.value())).unwrap_or_default();
                    let ok = player.lists.lists.get(self.sel).is_some_and(|l| !typed.is_empty() && typed != l.name);
                    ((if self.narrow_lists() { "✎" } else { tr!("musica.ui.list.rename") }).into(), ok)
                }
                Act::UseList => {
                    let (play, used) = if self.narrow_lists() { ("▶", "✓") } else { (tr!("musica.ui.list.use"), tr!("musica.ui.list.in_use")) };
                    match player.lists.lists.get(self.sel) {
                        None => (play.into(), false),
                        Some(_) if player.lists.active == Some(self.sel) => (used.into(), false),
                        Some(l) => (play.into(), !l.songs.is_empty()),
                    }
                }
                Act::UseAll => ((if self.narrow_lists() { "♫" } else { tr!("musica.ui.list.all") }).into(), player.lists.active.is_some()),
                Act::DeleteList => {
                    let exists = self.sel < player.lists.lists.len();
                    let sure = self.confirm_delete == Some(self.sel) && exists;
                    ((match (sure, self.narrow_lists()) { (true, false) => tr!("musica.ui.list.sure"), (true, true) => tr!("musica.ui.list.sure_short"), (false, false) => tr!("musica.ui.list.delete"), (false, true) => "✕" }).into(), exists)
                }
                Act::PlRow(r) => {
                    let list = player.lists.lists.get(self.sel)?;
                    let pos = self.pl_scroll + r;
                    let e = list.songs.get(pos)?;
                    let found = self.resolved.get(pos).copied().flatten();
                    match found.and_then(|s| all.iter().find(|x| x.slot == s)) {
                        Some(song) => {
                            let here = playing == Some(song.slot) && player.lists.active == Some(self.sel);
                            let lead = if here { PLAYING.to_string() } else { String::new() };
                            (format!("{lead}{}. {SEP}{}{SEP}", pos + 1, song.name), true)
                        }
                        None => (format!("{}. {} {SEP}{}{SEP}", pos + 1, tr!("musica.ui.list.missing"), e.name), false),
                    }
                }
                Act::PlUp(r) => {
                    let len = player.lists.lists.get(self.sel)?.songs.len();
                    let pos = self.pl_scroll + r;
                    if pos >= len {
                        return None;
                    }
                    ("▲".into(), pos > 0)
                }
                Act::PlDown(r) => {
                    let len = player.lists.lists.get(self.sel)?.songs.len();
                    let pos = self.pl_scroll + r;
                    if pos >= len {
                        return None;
                    }
                    ("▼".into(), pos + 1 < len)
                }
                Act::PlDel(r) => {
                    let len = player.lists.lists.get(self.sel)?.songs.len();
                    if self.pl_scroll + r >= len {
                        return None;
                    }
                    ("✕".into(), true)
                }
                Act::Close => (tr!("musica.ui.done").into(), true),
            })
        }

        pub fn render(&mut self, host: &dyn ClientHost, draw: &mut dyn DrawContext, mouse: [f32; 2], player: &Player) {
            let size = draw.size();
            let server_mode = servidor::active();
            let wanted_tab = if server_mode { SERVER_TAB } else { 0 };
            if size != self.size || (server_mode && self.tab != SERVER_TAB) || (!server_mode && self.tab == SERVER_TAB) {
                self.tab = wanted_tab;
                self.layout(size);
            }
            THEME.store(host.setting_choice("menu_theme").unwrap_or(0) as usize, std::sync::atomic::Ordering::Relaxed);
            if !server_mode && self.bound.is_none() {
                self.bound = Some(host.all_keybinds());
            }
            let all = songs();
            self.filter(&all);
            if !server_mode {
                let nlists = player.lists.lists.len();
                if self.sel >= nlists {
                    self.sel = nlists.saturating_sub(1);
                }
                self.pl_len = player.lists.lists.get(self.sel).map_or(0, |l| l.songs.len());
                self.resolved = match player.lists.lists.get(self.sel) {
                    Some(l) if self.tab == LISTS => playlists::resolve(l, &library(&all)),
                    _ => Vec::new(),
                };
                self.pl_scroll_by(0);
            }
            let adding = !server_mode && self.adding(player);
            if let Some(f) = self.name_field.and_then(|id| self.widgets.text_field_mut(id)) {
                f.active = !server_mode && self.tab == LISTS;
                f.rect = if f.active { self.name_rect } else { OFF };
            }
            self.full_labels.clear();
            // Rows marked as playing: a ▶ drawn at their left edge, outside the centred label.
            let mut markers: Vec<[f32; 4]> = Vec::new();
            let marker_w = draw.text_width("▶") + 3.0;
            for (id, act, rect) in self.acts.clone() {
                let label = self.label(host, act, player, &all);
                // On the Listas tab each song row leaves room for its "+".
                let rect = if adding && matches!(act, Act::Row(_)) { [rect[0], rect[1], rect[2] - ADD_W - 1.0, rect[3]] } else { rect };
                let label = label.map(|(text, active)| {
                    let mark = text.starts_with(PLAYING);
                    let text = text.trim_start_matches(PLAYING);
                    // The label is centred: a row with a ▶ keeps it clear on both sides.
                    let room = rect[2] - 6.0 - if mark { marker_w * 2.0 } else { 0.0 };
                    let width = |t: &str| draw.text_width(t);
                    let shown = fit_label(&width, text, room);
                    let whole = plain_label(text);
                    if shown != whole {
                        self.full_labels.push((rect, whole));
                    }
                    if mark {
                        markers.push(rect);
                    }
                    (shown, active)
                });
                if let Some(button) = self.widgets.button_mut(id) {
                    match label {
                        Some((text, active)) => {
                            button.label = Text::literal(text);
                            button.active = active;
                            button.rect = rect;
                        }
                        None => {
                            button.active = false;
                            button.rect = OFF;
                        }
                    }
                }
            }

            let [w, h] = size;
            let th = theme();
            // The world behind the menu blurs (by the player's menu blur option), as game menus do.
            draw.blur_behind();
            draw.fill_gradient([0.0, 0.0, w, h], argb(th.back, 0.66), 0xC8000000);
            let t = (host.millis() % 100_000) as f32 / 1000.0;
            // Music notes drifting up behind the panels, brighter on the beat.
            let kick = player
                .now
                .as_ref()
                .filter(|p| p.start.is_some() && p.pause_at.is_none())
                .and_then(|p| p.song.energy.as_ref().map(|r| r.beat(p.ms(host.millis())).kick))
                .unwrap_or(0.0);
            if !server_mode {
                for n in 0..14u32 {
                    let seed = (n as f32 * 12.9898).sin() * 43758.547;
                    let r = seed - seed.floor();
                    let speed = 8.0 + r * 14.0;
                    let ny = h + 10.0 - ((t * speed + r * 900.0) % (h + 30.0));
                    let nx = (r * 997.0 % 1.0) * w + (t * 0.6 + n as f32).sin() * 12.0;
                    let note = ["♪", "♫", "♬", "♩"][(n % 4) as usize];
                    draw.text(note, [nx, ny], argb(mix(th.accent & 0xFFFFFF, 0xFFFFFF, kick * 0.5), 0.10 + 0.25 * kick + 0.08 * r), false);
                }
            }
            let title = if servidor::active() {
                tr!("musica.ui.server_app_title").to_string()
            } else {
                "♪ Show the Lyrics Horizon ♪".to_string()
            };
            let tw = draw.text_width(&title);
            // Its tab sits just above the panels, never above the screen's top edge.
            let ty = (self.left[1] - 14.0).max(4.0);
            draw.fill_gradient([w / 2.0 - tw / 2.0 - 16.0, ty - 2.0, tw / 2.0 + 16.0, 12.0], th.accent & 0x00FF_FFFF, (th.accent & 0x00FF_FFFF) | 0x50000000);
            draw.fill_gradient([w / 2.0, ty - 2.0, tw / 2.0 + 16.0, 12.0], (th.accent & 0x00FF_FFFF) | 0x50000000, th.accent & 0x00FF_FFFF);
            draw.text(&title, [w / 2.0 - tw / 2.0, ty], argb(mix(hsv(t / 6.0), th.title & 0xFFFFFF, 0.35), 1.0), true);
            if !server_mode {
                // The keys, as little chips under the panels.
                let [_, ly0, _, lh0] = self.left;
                // As the player has them bound in Controls; an unbound key has no chip, and when they
                // don't all fit the last ones are left out.
                let keys = self.keys.get_or_insert_with(|| {
                    let bound = host.all_keybinds();
                    let what = ["play", "next", "previous", "lyrics", "sooner", "later", "playlist", "photo", "menu"];
                    what.iter()
                        .filter_map(|&id| {
                            let x = tr!(&format!("musica.ui.chip.{id}"));
                            let default = KEYS.iter().find(|(k, _)| *k == id).map(|(_, d)| *d).unwrap_or("");
                            let label = match bound.iter().find(|k| k.owner == ID && k.id == id) {
                                Some(k) => key_label(&k.key, k.modifiers),
                                None => key_label(default, 0),
                            };
                            label.map(|l| (l, x))
                        })
                        .collect()
                });
                let mut keys: Vec<(String, &str)> = keys.clone();
                let chip_w = |draw: &dyn DrawContext, (k, x): &(String, &str)| draw.text_width(k) + 6.0 + draw.text_width(x) + 4.0 + 6.0;
                while !keys.is_empty() && keys.iter().map(|c| chip_w(draw, c)).sum::<f32>() >= w - 8.0 {
                    keys.pop();
                }
                let total: f32 = keys.iter().map(|c| chip_w(draw, c)).sum();
                let mut kx = w / 2.0 - total / 2.0;
                for (k, x) in &keys {
                    kx += chip(draw, kx, ly0 + lh0 + 3.0, k, x);
                }
            }
            let with_lyrics = all.iter().filter(|s| s.lyrics.is_some()).count();
            let left_title = if servidor::active() {
                tr!("musica.ui.server_library_title", all.len()).to_string()
            } else {
                tr!("musica.ui.songs_count", all.len()).to_string()
            };
            panel(draw, self.left, &left_title);
            if self.tab == SERVER_TAB && servidor::active() {
                panel(draw, self.right, tr!("musica.ui.server_queue_panel"));
            } else {
                match player.lists.active.and_then(|i| player.lists.lists.get(i)) {
                Some(l) => {
                    let width = |t: &str| draw.text_width(t);
                    let head = fit_parts(&width, tr!("musica.ui.now_playing_list"), &l.name, "", self.right[2] - 12.0);
                    panel(draw, self.right, &head);
                }
                None => panel(draw, self.right, tr!("musica.ui.now_playing")),
                }
            }
            // How many have lyrics, at the header's right; shorter, or left out, when tight.
            let [lx, ly, lw, _] = self.left;
            if !server_mode {
                let room = lw - 18.0 - draw.text_width(&left_title);
                let count = [tr!("musica.ui.with_lyrics", with_lyrics), format!("{with_lyrics} ♫")].into_iter().find(|c| draw.text_width(c) <= room);
                if let Some(count) = count {
                    draw.text(&count, [lx + lw - 6.0 - draw.text_width(&count), ly + 4.0], 0xFFC8B8EE, true);
                }
            }

            // Stripes behind the list rows and the playing one highlighted.
            let playing = player.now.as_ref().map(|p| p.song.slot);
            for r in 0..self.rows {
                let Some(slot) = self.shown.get(self.scroll + r) else { break };
                let y = self.list_top + r as f32 * ROW_H - 1.0;
                let colour = if playing == Some(*slot) { (th.accent & 0x00FF_FFFF) | 0x80000000 } else if r % 2 == 0 { 0x18FFFFFF } else { 0 };
                if colour != 0 {
                    draw.fill([lx + 3.0, y, lw - 6.0, ROW_H], colour);
                }
            }
            let [rx, ry, rw, _] = self.right;
            if !server_mode {
                // Personal-mode tab underline and selected-tab tint.
                let quarter = (rw - 12.0 - GAP * (NTABS as f32 - 1.0)) / NTABS as f32;
                draw.fill([rx + 6.0 + self.tab as f32 * (quarter + GAP), self.tabs_y + 16.0, quarter, 2.0], th.accent);
                draw.fill_gradient([rx + 6.0 + self.tab as f32 * (quarter + GAP), self.tabs_y + 18.0, quarter, 2.0], (th.accent & 0x00FF_FFFF) | 0x60000000, th.accent & 0x00FF_FFFF);
            }

            let _ = self.widgets.draw(draw, host, mouse);
            // 1.23.0: the transport buttons' icons, drawn with real shapes.
            for &(_, act, [bx, by, bw, bh]) in &self.acts {
                let c = [bx + bw / 2.0, by + bh / 2.0];
                let size = (bh * 0.55).min(10.0);
                match act {
                    Act::Prev if !server_mode => super::icon(draw, super::Icon::Prev, c, size, 0xFFFFFFFF),
                    Act::Next => super::icon(draw, super::Icon::Next, c, size, 0xFFFFFFFF),
                    _ => {}
                }
            }
            // 1.23.0: the now-playing box can be dragged from here with the mouse.
            if host.setting_bool("widget").unwrap_or(true) {
                if let Some([x, y, ww, wh]) = super::widget_rect(host, self.size) {
                    let over = mouse[0] >= x && mouse[0] <= x + ww && mouse[1] >= y && mouse[1] <= y + wh;
                    let a = if self.dragging.is_some() { 0.9 } else if over { 0.7 } else { 0.4 };
                    draw.fill([x, y, ww, wh], argb(0x6040A0, a * 0.5));
                    draw.fill([x, y, ww, 1.0], argb(0xFFFFFF, a));
                    draw.fill([x, y + wh - 1.0, ww, 1.0], argb(0xFFFFFF, a));
                    draw.fill([x, y, 1.0, wh], argb(0xFFFFFF, a));
                    draw.fill([x + ww - 1.0, y, 1.0, wh], argb(0xFFFFFF, a));
                    let hint = tr!("musica.ui.drag_widget");
                    let hint = fit_label(&|t: &str| draw.text_width(t), &hint, ww - 6.0);
                    draw.text(&hint, [x + 4.0, y + wh / 2.0 - 4.0], argb(0xFFFFFF, a.max(0.6)), true);
                }
            }
            // 1.23.0: a server without the mod: say so, instead of waiting for it.
            // 1.23.1: inside the song list's panel, above its arrows, so it never lands on
            // the key chips under the panels.
            if servidor::absent() {
                let [lx, ly, lw, lh] = self.left;
                let line = tr!("musica.ui.server_no_mod");
                let line = fit_label(&|t: &str| draw.text_width(t), &line, lw - 12.0);
                let tw = draw.text_width(&line);
                let y = ly + lh - 36.0;
                draw.fill([lx + 4.0, y - 3.0, lw - 8.0, 13.0], 0x90000000);
                draw.text(&line, [lx + lw / 2.0 - tw / 2.0, y], argb(0xFFCC66, 1.0), true);
            }
            if !server_mode {
                let quarter = (rw - 12.0 - GAP * (NTABS as f32 - 1.0)) / NTABS as f32;
                let tab_x = rx + 6.0 + self.tab as f32 * (quarter + GAP);
                draw.fill([tab_x, self.tabs_y, quarter, 16.0], (th.accent & 0x00FF_FFFF) | 0x38000000);
            }
            // Buttons that can't be pressed now: dimmed further than the game's grey.
            for (id, act, _) in &self.acts {
                if matches!(act, Act::Tab(_)) {
                    continue;
                }
                if let Some(b) = self.widgets.button(*id) {
                    if !b.active && b.rect != OFF {
                        draw.fill(b.rect, 0x66000000);
                    }
                }
            }
            // The playing row's ▶, at the left edge where it never pushes the name off centre.
            for r in &markers {
                draw.text("▶", [r[0] + 4.0, r[1] + (r[3] - 8.0) / 2.0], th.title, true);
            }

            let centre = lx + lw / 2.0;
            if all.is_empty() {
                if server_mode {
                    let line = tr!("musica.ui.server_library_empty");
                    let line = fit_label(&|t: &str| draw.text_width(t), line, lw - 18.0);
                    draw.text(&line, [centre - draw.text_width(&line) / 2.0, self.list_top + 8.0], 0xFFFFFF55, true);
                } else {
                    for (i, line) in ["musica.ui.empty.1", "musica.ui.empty.2", "musica.ui.empty.3", "musica.ui.empty.4"].map(|k| tr!(k)).iter().enumerate() {
                        draw.text(line, [centre - draw.text_width(line) / 2.0, self.list_top + 8.0 + i as f32 * 11.0], 0xFFFFFF55, true);
                    }
                }
            } else if self.shown.is_empty() {
                let line = tr!("musica.ui.no_match");
                draw.text(line, [centre - draw.text_width(line) / 2.0, self.list_top + 8.0], 0xFFAAAAAA, true);
            }
            if self.search.and_then(|id| self.widgets.text_field(id)).is_some_and(|f| f.value().is_empty())
                && self.widgets.focused() != self.search
            {
                if let Some(f) = self.search.and_then(|id| self.widgets.text_field(id)) {
                    let [fx, fy, fw, fh] = f.rect;
                    let width = |t: &str| draw.text_width(t);
                    let hint = fit_parts(&width, "", tr!("musica.ui.search_hint"), "", fw - 8.0);
                    draw.text(&hint, [fx + 4.0, fy + (fh - 8.0) / 2.0], 0xFF777777, false);
                }
            }
            if self.tab == LISTS {
                let [rx, _, rw, _] = self.right;
                if let Some(f) = self.name_field.and_then(|id| self.widgets.text_field(id)) {
                    if f.value().is_empty() && self.widgets.focused() != self.name_field {
                        let [fx, fy, fw, fh] = f.rect;
                        let width = |t: &str| draw.text_width(t);
                        let hint = [tr!("musica.ui.list_name_hint"), tr!("musica.ui.name_hint")].into_iter().find(|t| width(t) <= fw - 8.0).map(str::to_string).unwrap_or_else(|| fit_parts(&width, "", tr!("musica.ui.name_hint"), "", fw - 8.0));
                        draw.text(&hint, [fx + 4.0, fy + (fh - 8.0) / 2.0], 0xFF777777, false);
                    }
                }
                let hint: &[&str] = match player.lists.lists.get(self.sel) {
                    None => &["musica.ui.hint.first.1", "musica.ui.hint.first.2", "musica.ui.hint.first.3"],
                    Some(l) if l.songs.is_empty() => &["musica.ui.hint.empty.1", "musica.ui.hint.empty.2", "musica.ui.hint.empty.3"],
                    Some(_) => &[],
                };
                for (i, line) in hint.iter().map(|k| tr!(k)).enumerate() {
                    draw.text(line, [rx + rw / 2.0 - draw.text_width(line) / 2.0, self.pl_top + 6.0 + i as f32 * 11.0], th.soft, true);
                }
                // More songs than rows: which ones show, in the free left half of the bottom row
                // (beside «Listo», never over it).
                if self.pl_len > self.pl_rows {
                    let span = tr!("musica.ui.span", self.pl_scroll + 1, (self.pl_scroll + self.pl_rows).min(self.pl_len), self.pl_len);
                    let half = (rw - 12.0 - GAP) / 2.0;
                    let my = self.right[1] + self.right[3] - 22.0 + (ROW_H - 8.0) / 2.0;
                    let more = [tr!("musica.ui.span_wheel", span), span.clone()].into_iter().find(|m| draw.text_width(m) <= half - 4.0).unwrap_or(span);
                    draw.text(&more, [rx + 6.0 + half / 2.0 - draw.text_width(&more) / 2.0, my], th.soft, false);
                }
            }

            if self.tab == KEYS_TAB {
                let [rx, _, rw, _] = self.right;
                for (i, k) in ["musica.ui.keys.hint", "musica.ui.keys.hint2"].iter().enumerate() {
                    let line = fit_parts(&|t: &str| draw.text_width(t), "", tr!(k), "", rw - 12.0);
                    draw.text(&line, [rx + rw / 2.0 - draw.text_width(&line) / 2.0, self.keys_hint_y + i as f32 * 11.0], th.soft, true);
                }
            }

            // What plays, with its progress.
            let inner = rw - 12.0;
            let now_ms = host.millis();
            let (now, time, progress) = match &player.now {
                Some(p) if p.start.is_none() => (p.song.name.clone(), tr!("musica.ui.loading").to_string(), None),
                Some(p) => {
                    let ms = p.ms(now_ms);
                    match p.song.duration {
                        Some(d) if d > 0 => (p.song.name.clone(), format!("{} / {}", clock(ms), clock(d)), Some((ms as f32 / d as f32).clamp(0.0, 1.0))),
                        _ => (p.song.name.clone(), clock(ms), None),
                    }
                }
                None => match servidor::current(host) {
                    // The song is still downloading, decoding or waiting for the others:
                    // say so instead of a clock that seems to run.
                    Some((name, _, _, _)) if servidor::status().is_some() => (name, servidor::status().unwrap_or_default(), None),
                    Some((name, ms, duration, paused)) => {
                        let time = if paused { format!("{} · {}", clock(ms), tr!("musica.ui.server_paused")) } else { clock(ms) };
                        let progress = (duration > 0).then_some((ms as f32 / duration as f32).clamp(0.0, 1.0));
                        (name, time, progress)
                    }
                    None => (tr!("musica.ui.nothing_playing").to_string(), tr!("musica.ui.pick_song").to_string(), None),
                },
            };
            let time = match player.now.as_ref() {
                Some(p) if p.song.instrumental() => format!("{time}  · {}", tr!("musica.ui.instrumental")),
                Some(p) if p.song.lyrics.is_none() => format!("{time}  · {}", tr!("musica.ui.no_lyrics_short")),
                _ => time,
            };
            // A cover: a square in the song's own colours with a note that beats with the music.
            let cover = 20.0;
            let cx0 = rx + 6.0;
            let cy0 = ry + 19.0;
            let slot_seed = player.now.as_ref().map(|p| p.song.slot as f32).unwrap_or(0.0);
            let h1 = (slot_seed * 0.618).fract();
            draw.fill([cx0 - 1.0, cy0 - 1.0, cover + 2.0, cover + 2.0], th.border);
            draw.fill_gradient([cx0, cy0, cover, cover], argb(hsv(h1), 1.0), argb(mix(hsv(h1 + 0.3), 0x000000, 0.4), 1.0));
            let pulse = 1.0 + 0.25 * kick;
            // 1.23.0: on a server, the cover is the face of who put the song.
            let cover_face = if server_mode { servidor::current_who().and_then(|w| servidor::face_of(&w)) } else { None };
            if let Some(uuid) = cover_face {
                let fs = (cover * (0.85 + 0.1 * kick)).round() as i32;
                let off = (cover - fs as f32) / 2.0;
                let _ = draw.gui_paint(&[GuiDraw::PlayerFace { uuid, x: (cx0 + off) as i32, y: (cy0 + off) as i32, size: fs, hat: true, flip: false, color: 0xFFFFFFFF }]);
            } else {
                let ns = 1.4 * pulse;
                let nw = draw.text_width("♫") * ns;
                paint(draw, "♫", cx0 + cover / 2.0 - nw / 2.0, cy0 + cover / 2.0 - 4.0 * ns, ns, 0xFFFFFFFF, true);
            }
            let tx = cx0 + cover + 5.0;
            let inner_t = rx + rw - 6.0 - tx;
            let width = |t: &str| draw.text_width(t);
            let now = fit_parts(&width, "", &now, "", inner_t);
            draw.text(&now, [tx, ry + 19.0], 0xFFFFFFFF, true);
            // The tempo at the right of the time line, only when both fit side by side.
            let mut time_room = inner_t;
            if let Some(p) = player.now.as_ref().filter(|p| p.start.is_some() && p.pause_at.is_none()) {
                if let Some(r) = &p.song.energy {
                    let beat = r.beat(p.ms(now_ms));
                    let bt = format!("♥ {:.0} BPM", beat.bpm);
                    let bw = draw.text_width(&bt);
                    if beat.bpm > 0.0 && draw.text_width(&time) + 8.0 + bw <= inner_t {
                        let col = argb(mix(0xBBAADD, 0xFF6688, beat.tempo), 1.0);
                        draw.text(&bt, [rx + rw - 6.0 - bw, ry + 29.0], col, true);
                        time_room = inner_t - bw - 8.0;
                    }
                }
            }
            let width = |t: &str| draw.text_width(t);
            let time = fit_parts(&width, "", &time, "", time_room);
            draw.text(&time, [tx, ry + 29.0], th.soft, true);
            draw.fill([rx + 6.0, self.progress_y, inner, 3.0], 0x40FFFFFF);
            if let Some(f) = progress {
                draw.fill_gradient([rx + 6.0, self.progress_y, inner * f, 3.0], th.accent, (th.title & 0x00FF_FFFF) | 0xFF00_0000);
                draw.fill([rx + 4.0 + inner * f, self.progress_y - 2.0, 4.0, 7.0], 0x60FFFFFF);
                draw.fill([rx + 5.0 + inner * f, self.progress_y - 1.0, 2.0, 5.0], 0xFFFFFFFF);
            }

            // Server tab: compact transport controls at the top, then an always-visible queue.
            if self.tab == SERVER_TAB && servidor::active() {
                let queue = servidor::queue();
                self.server_queue_scroll = self.server_queue_scroll.min(queue.len().saturating_sub(self.server_queue_rows));
                let mut qy = self.server_queue_y;
                let queue_head = tr!("musica.ui.server_queue_title", queue.len());
                draw.text(&queue_head, [rx + 6.0, qy], th.title, true);
                qy += 12.0;
                if queue.is_empty() {
                    let hint = tr!("musica.ui.server_queue_empty_ui");
                    let hint = fit_label(&|t: &str| draw.text_width(t), &hint, rw - 18.0);
                    draw.text(&hint, [rx + 6.0, qy + 2.0], th.soft, false);
                } else {
                    for (i, item) in queue.iter().skip(self.server_queue_scroll).take(self.server_queue_rows).enumerate() {
                        if qy + QROW > self.right[1] + self.right[3] - 24.0 { break; }
                        if i % 2 == 0 {
                            draw.fill([rx + 4.0, qy - 2.0, rw - 8.0, QROW], 0x14FFFFFF);
                        }
                        // 1.23.2: who put it, with their face, at the row's right; the song's
                        // name takes the rest of the row and is cut with "…" when long.
                        let face = servidor::face_of(&item.who);
                        let right_edge = rx + rw - 10.0 - ADD_W;
                        let who = fit_label(&|t: &str| draw.text_width(t), &item.who, (rw * 0.35).max(30.0));
                        let who_w = if who.is_empty() { 0.0 } else { draw.text_width(&who) };
                        let face_w = if face.is_some() { 10.0 } else { 0.0 };
                        let who_x = right_edge - who_w;
                        if !who.is_empty() {
                            draw.text(&who, [who_x, qy + 1.0], th.title, false);
                        }
                        if let Some(uuid) = face {
                            let _ = draw.gui_paint(&[GuiDraw::PlayerFace { uuid, x: (who_x - face_w) as i32, y: qy as i32, size: 8, hat: true, flip: false, color: 0xFFFFFFFF }]);
                        }
                        let name_room = (who_x - face_w - 6.0) - (rx + 8.0);
                        let line = format!("{}. {}", self.server_queue_scroll + i + 1, item.name);
                        let line = fit_label(&|t: &str| draw.text_width(t), &line, name_room.max(20.0));
                        draw.text(&line, [rx + 8.0, qy + 1.0], th.soft, false);
                        qy += QROW;
                    }
                    if queue.len() > self.server_queue_rows {
                        let from = self.server_queue_scroll + 1;
                        let to = (self.server_queue_scroll + self.server_queue_rows).min(queue.len());
                        let more = format!("{}–{} / {}  ·  ↕", from, to, queue.len());
                        draw.text(&more, [rx + 8.0, qy + 1.0], th.soft, false);
                    }
                }
            }

            for (x, y, act) in self.labels.clone() {
                if act.tab() != Some(self.tab) {
                    continue;
                }
                let world = false;
                let text = match act {
                    Act::VolDown => tr!("musica.ui.volume", host.setting_f64("volume").unwrap_or(100.0).round()),
                    Act::ServerVolDown => tr!("musica.ui.server_my_volume", host.setting_f64("volume").unwrap_or(100.0).round()),
                    Act::MenuVolDown => tr!("musica.ui.menu_volume", host.setting_f64("menu_volume").unwrap_or(10.0).round()),
                    Act::SyncDown => {
                        let o = host.setting_f64("lyrics_offset").unwrap_or(0.0) / 1000.0;
                        if o.abs() < 0.001 { tr!("musica.ui.sync_exact").to_string() } else if o > 0.0 { tr!("musica.ui.sync_sooner", format!("{o:.2}")) } else { tr!("musica.ui.sync_later", format!("{:.2}", -o)) }
                    }
                    Act::SizeDown => tr!("musica.ui.size", format!("{:.2}", host.setting_f64("lyrics_size").unwrap_or(2.0)).trim_end_matches('0').trim_end_matches('.').to_string()),
                    Act::SongSyncDown => {
                        let o = player.now.as_ref().and_then(|p| player.song_offset.get(&p.song.slot)).copied().unwrap_or(0) as f64 / 1000.0;
                        if player.now.is_none() { tr!("musica.ui.song_sync_none").to_string() } else if o.abs() < 0.001 { tr!("musica.ui.song_sync_exact").to_string() } else if o > 0.0 { tr!("musica.ui.song_sync_sooner", format!("{o:.2}")) } else { tr!("musica.ui.song_sync_later", format!("{:.2}", -o)) }
                    }
                    Act::AlphaDown => tr!("musica.ui.opacity", host.setting_f64("lyrics_opacity").unwrap_or(100.0).round()),
                    Act::DistDown if world => tr!("musica.ui.distance", format!("{:.1}", host.setting_f64("lyrics_distance").unwrap_or(5.0))),
                    Act::LinesDown if world => tr!("musica.ui.lines", host.setting_f64("lyrics_lines").unwrap_or(3.0) as i64),
                    Act::StyleDown => tr!("musica.ui.style", option_name("style", &STYLE_KEYS, host.setting_choice("lyrics_style").unwrap_or(1) as usize)),
                    Act::ColorDown => tr!("musica.ui.color", option_name("color", &COLOR_KEYS, host.setting_choice("lyrics_color").unwrap_or(0) as usize)),
                    Act::FxDown => tr!("musica.ui.fx", option_name("fx", &FX_KEYS, host.setting_choice("rhythm_fx").unwrap_or(14) as usize)),
                    Act::SourceDown => tr!("musica.ui.source", option_name("source", &SOURCE_KEYS, host.setting_choice("rhythm_source").unwrap_or(0) as usize)),
                    Act::TtfDown => tr!("musica.ui.ttf", ttf_name(ttf_setting(host))),
                    Act::FontDown if ttf_setting(host) > 0 => tr!("musica.ui.font_only_mc").to_string(),
                    Act::FontDown => tr!("musica.ui.font", option_name("font", &FONT_KEYS, host.setting_choice("lyrics_font").unwrap_or(0) as usize)),
                    Act::ListPrev => match player.lists.lists.get(self.sel) {
                        Some(l) => {
                            let width = |t: &str| draw.text_width(t);
                            let head = format!("{}/{}: ", self.sel + 1, player.lists.lists.len());
                            let tail = format!(" ({})", l.songs.len());
                            fit_parts(&width, &head, &l.name, &tail, (self.right[2] - 12.0) - 40.0 - 8.0)
                        }
                        None => tr!("musica.ui.no_lists").to_string(),
                    },
                    Act::RhythmDown => {
                        let r = host.setting_f64("rhythm").unwrap_or(60.0);
                        if r < 1.0 { tr!("musica.ui.rhythm_off").to_string() } else { tr!("musica.ui.rhythm", r.round()) }
                    }
                    _ => continue,
                };
                let width = |t: &str| draw.text_width(t);
                let text = fit_parts(&width, "", &text, "", (self.right[2] - 12.0) - 40.0 - 8.0);
                draw.text(&text, [x - draw.text_width(&text) / 2.0, y], th.title, true);
            }

            // The style tab shows the chosen look, sung over and over.
            if (self.tab == 2 || self.tab == 3) && self.preview[self.tab][3] >= 16.0 {
                let [px, py, pw, ph] = self.preview[self.tab];
                draw.fill([px, py, pw, ph], 0x60000000);
                draw.fill([px, py, pw, 1.0], 0x40FFFFFF);
                draw.text(tr!("musica.ui.preview"), [px + 3.0, py + 2.0], th.soft, false);
                // A pretend beat (120 per minute) so the rhythm shows too.
                let ph2 = (host.millis() % 500) as f32 / 500.0;
                let beat = match player.now.as_ref().and_then(|p| p.song.energy.as_ref().map(|r| r.beat(p.ms(host.millis())))) {
                    Some(b) if player.now.as_ref().is_some_and(|p| p.start.is_some()) => b,
                    _ => Beat { kick: (-ph2 / 0.12).exp(), level: 0.6, tempo: (-ph2 / 0.12).exp(), phase: ph2, count: (host.millis() / 500) as f32, bpm: 120.0 },
                };
                let look = Look::from(host).with_beat(beat);
                let cycle = 3800i64;
                let e = (host.millis() % cycle as u64) as i64;
                let ttf_pick = ttf_setting(host);
                let font = if ttf_pick > 0 { 0 } else { (host.setting_choice("lyrics_font").unwrap_or(0) as usize).min(FONT_KEYS.len() - 1) };
                let sample_s = styled(tr!("musica.ui.preview_text"), font);
                let sample = sample_s.as_str();
                set_bold(font == 1);
                prepare_ttf(host, ttf_pick, sample);
                prepare_ttf(host, ttf_pick, " ");
                set_ttf(ttf_pick);
                let scale = (host.setting_f64("lyrics_size").unwrap_or(2.0) as f32).min((pw * 0.9) / super::tw(draw, sample).max(1.0)).min((ph - 12.0) / 11.0).max(0.5);
                let _ = draw.push_clip([px, py, pw, ph]);
                let cy = py + 6.0 + ph / 2.0;
                render_line(draw, sample, px + pw / 2.0, cy, scale, 1.0, &look, 0.0, Some(e - 300), 2200, pw * 0.95, &[]);
                if host.setting_bool("sparks").unwrap_or(false) {
                    sparks(draw, &look, px + pw / 2.0, cy, pw * 0.7, scale.min(1.5));
                }
                let _ = draw.pop_clip();
                set_ttf(0);
                if look.bpm > 0.0 {
                    let t = format!("{:.0} BPM", look.bpm);
                    let on = if look.tempo > 0.5 { 0xFFFFE08A } else { 0xFF9988BB };
                    draw.text(&t, [px + pw - 3.0 - draw.text_width(&t), py + 2.0], on, false);
                }
                set_bold(false);
            }

            // Tooltips, drawn last so nothing covers them: each tab's name, and the whole
            // label of a button whose text had to be shortened.
            let over = |r: [f32; 4]| mouse[0] >= r[0] && mouse[0] < r[0] + r[2] && mouse[1] >= r[1] && mouse[1] < r[1] + r[3];
            let mut tip: Option<String> = None;
            for (id, act, _) in &self.acts {
                if let Act::Tab(t) = act {
                    if self.widgets.button(*id).is_some_and(|b| b.rect != OFF && over(b.rect)) {
                        tip = Some(tr!(TABS[*t]).to_string());
                    }
                }
            }
            if tip.is_none() {
                tip = self.full_labels.iter().find(|(r, _)| over(*r)).map(|(_, t)| t.clone());
            }
            if let Some(t) = tip {
                let _ = draw.gui_tooltip(&[Text::literal(t)], mouse);
            }
        }

        pub fn pressed(&mut self, host: &dyn ClientHost, at: [f32; 2], button: i32, modifiers: u32, player: &mut Player) -> bool {
            // A click while a key waits for its new key leaves it as it was.
            self.binding = None;
            // 1.23.0: a click on the now-playing box (outside the panels) starts moving it.
            if button == 0 && host.setting_bool("widget").unwrap_or(true) {
                if let Some([x, y, ww, wh]) = super::widget_rect(host, self.size) {
                    let inside = at[0] >= x && at[0] <= x + ww && at[1] >= y && at[1] <= y + wh;
                    let on_button = self.acts.iter().any(|(_, _, [bx, by, bw, bh])| at[0] >= *bx && at[0] <= bx + bw && at[1] >= *by && at[1] <= by + bh);
                    if inside && !on_button {
                        self.dragging = Some([at[0] - x, at[1] - y]);
                        return true;
                    }
                }
            }
            // 1.19.7: a click on the shared song's progress bar moves it there for everyone.
            if button == 0 && servidor::active() && self.tab == SERVER_TAB {
                let [rx, _, rw, _] = self.right;
                let inner = rw - 12.0;
                let over_bar = at[0] >= rx + 6.0 && at[0] <= rx + 6.0 + inner && (at[1] - self.progress_y - 1.5).abs() <= 5.0;
                if over_bar && inner > 0.0 {
                    if let Some((_, _, duration, _)) = servidor::current(host).filter(|c| c.2 > 0) {
                        let f = ((at[0] - rx - 6.0) / inner).clamp(0.0, 1.0);
                        servidor::ask_seek(host, (f as f64 * duration as f64) as i64);
                        return true;
                    }
                }
            }
            let outcome = self.widgets.mouse_pressed(host, at, button, modifiers);
            if let Outcome::Pressed(id) = outcome {
                if let Some(&(_, act, _)) = self.acts.iter().find(|(w, _, _)| *w == id) {
                    self.act(host, act, player);
                }
            }
            outcome.handled()
        }

        /// 1.23.0: the now-playing box follows the mouse; its place is saved as it moves.
        pub fn drag_widget(&mut self, host: &dyn ClientHost, at: [f32; 2]) -> bool {
            let Some([gx, gy]) = self.dragging else { return false };
            let Some([_, _, ww, wh]) = super::widget_rect(host, self.size) else { return true };
            let [w, h] = self.size;
            let room_x = (w - ww - 4.0).max(1.0);
            let room_y = (h - wh - 4.0).max(1.0);
            let px = ((at[0] - gx - 2.0) / room_x).clamp(0.0, 1.0);
            let py = ((at[1] - gy - 2.0) / room_y).clamp(0.0, 1.0);
            let (nx, ny) = ((px * 100.0).round(), (py * 100.0).round());
            if (host.setting_f64("widget_x").unwrap_or(0.0) - nx as f64).abs() >= 1.0 {
                host.set_setting(ID, "widget_x", &format!("{nx}"));
            }
            if (host.setting_f64("widget_y").unwrap_or(0.0) - ny as f64).abs() >= 1.0 {
                host.set_setting(ID, "widget_y", &format!("{ny}"));
            }
            true
        }

        pub fn key(&mut self, host: &dyn ClientHost, key: &str, modifiers: u32, player: &mut Player) -> bool {
            // Teclas: the key pressed becomes the new one; Escape leaves it as it was (and
            // doesn't close the menu). Shift, Ctrl and Alt alone wait for the key they go with.
            if let Some(i) = self.binding {
                if key == "key.keyboard.escape" {
                    self.binding = None;
                    player.toast(tr!("musica.ui.keys.cancelled"));
                } else if !is_modifier_key(key) && key != "key.keyboard.unknown" {
                    self.binding = None;
                    self.rebind.push((KEY_ORDER[i], key.to_string(), modifiers & 7));
                }
                return true;
            }
            let focused = self.focused_search();
            // 1.26.0: WASM can't read the system clipboard. Ctrl+V in the search box takes the
            // link the player sent from the visible companion (mod data folder) instead.
            if cfg!(target_arch = "wasm32") && focused && modifiers & 2 != 0 && key == "key.keyboard.v" {
                if let Some(url) = online::staged_url(host) {
                    if let Some(field) = self.search.and_then(|id| self.widgets.text_field_mut(id)) {
                        field.set_value(&url);
                        self.scroll = 0;
                    }
                } else {
                    player.toast(tr!("musica.ui.youtube_paste_empty"));
                }
                return true;
            }
            let naming = self.name_field.is_some() && self.widgets.focused() == self.name_field;
            let outcome = self.widgets.key_pressed(host, key, modifiers);
            // 1.26.0: a YouTube link + Enter in the search box plays it with the companion.
            if focused && matches!(outcome, Outcome::Submitted(_)) {
                let value = self.search.and_then(|id| self.widgets.text_field(id)).map(|f| f.value().to_string()).unwrap_or_default();
                if value.contains("://") || value.contains("youtu") {
                    player.start_online(host, &value);
                    if let Some(f) = self.search.and_then(|id| self.widgets.text_field_mut(id)) {
                        f.set_value("");
                    }
                    self.scroll = 0;
                    return true;
                }
            }
            if naming {
                // Enter in the name box makes the list.
                if let Outcome::Submitted(_) = outcome {
                    self.act(host, Act::NewList, player);
                }
            } else if let Outcome::Pressed(id) = outcome {
                if let Some(&(_, act, _)) = self.acts.iter().find(|(w, _, _)| *w == id) {
                    self.act(host, act, player);
                }
                return true;
            } else if outcome.handled() && focused {
                self.scroll = 0;
            }
            if outcome.handled() {
                return true;
            }
            // While typing a search or a name, letters don't reach the game's keys.
            (focused || naming) && key != "key.keyboard.escape"
        }

        pub fn typed(&mut self, host: &dyn ClientHost, c: char) -> bool {
            let focused = self.focused_search();
            let outcome = self.widgets.char_typed(host, c);
            if outcome.handled() && focused {
                self.scroll = 0;
            }
            outcome.handled()
        }

        fn focused_search(&self) -> bool {
            self.search.is_some() && self.widgets.focused() == self.search
        }

        /// The name typed in the Listas box.
        fn typed_name(&self) -> String {
            self.name_field.and_then(|id| self.widgets.text_field(id)).map(|f| f.value().to_string()).unwrap_or_default()
        }

        fn clear_name(&mut self) {
            if let Some(f) = self.name_field.and_then(|id| self.widgets.text_field_mut(id)) {
                f.set_value("");
            }
        }

        /// The Listas tab's buttons.
        fn list_act(&mut self, host: &dyn ClientHost, act: Act, player: &mut Player) {
            if act != Act::DeleteList {
                self.confirm_delete = None;
            }
            let n = player.lists.lists.len();
            let name_of = |p: &Player, i: usize| p.lists.lists.get(i).map(|l| l.name.clone()).unwrap_or_default();
            match act {
                Act::ListPrev | Act::ListNext if n > 0 => {
                    let by = if act == Act::ListNext { 1 } else { n - 1 };
                    self.sel = (self.sel + by) % n;
                    self.pl_scroll = 0;
                }
                Act::ListPrev | Act::ListNext => {}
                Act::NewList => {
                    if !player.lists_ready(host) {
                        return;
                    }
                    // An empty name becomes "My list N" in the player's language.
                    let typed = playlists::clean_name(&self.typed_name());
                    let name = if typed.is_empty() { tr!("musica.ui.list.default_name", n + 1) } else { typed };
                    match player.lists.create(&name) {
                        Some(i) => {
                            self.sel = i;
                            self.pl_scroll = 0;
                            self.clear_name();
                            self.widgets.set_focus(host, None);
                            player.lists_changed(host, false);
                            player.toast(&tr!("musica.ui.list.created", name_of(player, i)));
                        }
                        None => player.toast(&tr!("musica.ui.list.max", playlists::MAX_LISTS)),
                    }
                }
                Act::RenameList => {
                    if !player.lists_ready(host) {
                        return;
                    }
                    if player.lists.rename(self.sel, &self.typed_name()) {
                        self.clear_name();
                        self.widgets.set_focus(host, None);
                        player.lists_changed(host, false);
                        player.toast(&tr!("musica.ui.list.renamed", name_of(player, self.sel)));
                    } else {
                        player.toast(tr!("musica.ui.list.bad_name"));
                    }
                }
                Act::UseList => {
                    if player.lists_ready(host) {
                        player.use_list(host, Some(self.sel));
                    }
                }
                Act::UseAll => player.use_list(host, None),
                Act::DeleteList => {
                    if self.sel >= n {
                        return;
                    }
                    if self.confirm_delete != Some(self.sel) {
                        self.confirm_delete = Some(self.sel);
                        player.toast(&tr!("musica.ui.list.confirm", name_of(player, self.sel)));
                        return;
                    }
                    self.confirm_delete = None;
                    if !player.lists_ready(host) {
                        return;
                    }
                    let name = name_of(player, self.sel);
                    player.lists.delete(self.sel);
                    self.sel = self.sel.min(player.lists.lists.len().saturating_sub(1));
                    self.pl_scroll = 0;
                    player.lists_changed(host, true);
                    player.toast(&tr!("musica.ui.list.deleted", name));
                }
                Act::AddRow(r) => {
                    let Some(&slot) = self.shown.get(self.scroll + r) else { return };
                    let all = songs();
                    let Some(song) = all.iter().find(|s| s.slot == slot) else { return };
                    if self.sel >= n || !player.lists_ready(host) {
                        return;
                    }
                    let list = name_of(player, self.sel);
                    if let Some(pos) = player.lists.position(self.sel, slot, &song.name) {
                        player.lists.remove(self.sel, pos);
                        player.toast(&tr!("musica.ui.list.removed", list, song.name));
                    } else if player.lists.add(self.sel, slot, &song.name) {
                        player.toast(&tr!("musica.ui.list.added", list, song.name));
                        // Show the song just added at the end of the list.
                        let len = player.lists.lists[self.sel].songs.len();
                        self.pl_scroll = len.saturating_sub(self.pl_rows);
                    } else {
                        player.toast(&tr!("musica.ui.list.full", playlists::MAX_SONGS));
                        return;
                    }
                    player.lists_changed(host, false);
                }
                Act::PlRow(r) => {
                    let pos = self.pl_scroll + r;
                    let all = songs();
                    let Some(list) = player.lists.lists.get(self.sel) else { return };
                    match playlists::resolve(list, &library(&all)).get(pos).copied().flatten() {
                        Some(slot) => {
                            if player.lists.active != Some(self.sel) {
                                if !player.lists_ready(host) {
                                    return;
                                }
                                player.lists.active = Some(self.sel);
                                player.warned = None;
                                player.lists_changed(host, true);
                            }
                            player.play_slot(host, slot);
                        }
                        None => player.toast(tr!("musica.ui.list.song_gone")),
                    }
                }
                Act::PlUp(r) | Act::PlDown(r) => {
                    if !player.lists_ready(host) {
                        return;
                    }
                    let by = if matches!(act, Act::PlUp(_)) { -1 } else { 1 };
                    if let Some(to) = player.lists.move_song(self.sel, self.pl_scroll + r, by) {
                        if to < self.pl_scroll {
                            self.pl_scroll = to;
                        } else if to >= self.pl_scroll + self.pl_rows {
                            self.pl_scroll = to + 1 - self.pl_rows;
                        }
                        // The new order plays at once, unless it is shuffled anyway.
                        let reorder = player.lists.active == Some(self.sel) && !host.setting_bool("shuffle").unwrap_or(false);
                        player.lists_changed(host, reorder);
                    }
                }
                Act::PlDel(r) => {
                    if !player.lists_ready(host) {
                        return;
                    }
                    if player.lists.remove(self.sel, self.pl_scroll + r) {
                        player.lists_changed(host, false);
                    }
                }
                _ => {}
            }
        }

        fn act(&mut self, host: &dyn ClientHost, act: Act, player: &mut Player) {
            let flip = |k: &str, d: bool| {
                let on = host.setting_bool(k).unwrap_or(d);
                host.set_setting(ID, k, if on { "false" } else { "true" });
            };
            let cycle = |k: &str, d: u32, n: u32, by: i32| {
                let v = (host.setting_choice(k).unwrap_or(d) as i32 + by).rem_euclid(n as i32);
                host.set_setting(ID, k, &v.to_string());
            };
            let nudge = |k: &str, d: f64, by: f64, lo: f64, hi: f64| {
                let v = (host.setting_f64(k).unwrap_or(d) + by).clamp(lo, hi);
                host.set_setting(ID, k, &v.to_string());
            };
            match act {
                Act::Row(r) => {
                    if let Some(&slot) = self.shown.get(self.scroll + r) {
                        player.play_slot(host, slot);
                    }
                }
                Act::Up => self.scroll_by(-(self.rows as i64 - 1).max(1)),
                Act::Down => self.scroll_by((self.rows as i64 - 1).max(1)),
                Act::Prev => player.previous(host),
                Act::Toggle => player.toggle(host),
                Act::Next => player.step(host, 1),
                Act::Tab(t) => {
                    self.tab = t;
                    self.binding = None;
                    self.confirm_delete = None;
                    if t != LISTS && self.name_field.is_some() && self.widgets.focused() == self.name_field {
                        self.widgets.set_focus(host, None);
                    }
                }
                Act::AddRow(_) | Act::ListPrev | Act::ListNext | Act::NewList | Act::RenameList | Act::UseList | Act::UseAll | Act::DeleteList | Act::PlRow(_) | Act::PlUp(_) | Act::PlDown(_) | Act::PlDel(_) => {
                    self.list_act(host, act, player)
                }
                Act::VolDown | Act::VolUp | Act::ServerVolDown | Act::ServerVolUp => {
                    // A client setting: it changes what this player hears and nothing else.
                    let up = matches!(act, Act::VolUp | Act::ServerVolUp);
                    nudge("volume", 100.0, if up { 5.0 } else { -5.0 }, 0.0, 100.0);
                    player.apply_volume(host);
                }
                Act::SyncDown | Act::SyncUp => {
                    nudge("lyrics_offset", 0.0, if act == Act::SyncUp { 50.0 } else { -50.0 }, -2000.0, 2000.0)
                }
                Act::SongSyncDown | Act::SongSyncUp => player.nudge_song(host, if act == Act::SongSyncUp { 50 } else { -50 }),
                Act::AlphaDown | Act::AlphaUp => {
                    nudge("lyrics_opacity", 100.0, if act == Act::AlphaUp { 10.0 } else { -10.0 }, 10.0, 100.0)
                }
                Act::Crossfade => flip("crossfade", true),
                Act::Layout => cycle("world_layout", 0, LAYOUT_KEYS.len() as u32, 1),
                Act::Facing => cycle("world_facing", 0, FACING_KEYS.len() as u32, 1),
                Act::SizeDown | Act::SizeUp => {
                    nudge("lyrics_size", 2.0, if act == Act::SizeUp { 0.25 } else { -0.25 }, 0.5, 5.0)
                }
                Act::DistDown | Act::DistUp => {
                    nudge("lyrics_distance", 5.0, if act == Act::DistUp { 0.5 } else { -0.5 }, 2.0, 12.0)
                }
                Act::LinesDown | Act::LinesUp => {
                    nudge("lyrics_lines", 3.0, if act == Act::LinesUp { 1.0 } else { -1.0 }, 1.0, 6.0)
                }
                Act::RhythmDown | Act::RhythmUp => {
                    nudge("rhythm", 60.0, if act == Act::RhythmUp { 10.0 } else { -10.0 }, 0.0, 100.0)
                }
                Act::StyleDown | Act::StyleUp => cycle("lyrics_style", 1, STYLE_KEYS.len() as u32, if act == Act::StyleUp { 1 } else { -1 }),
                Act::ColorDown | Act::ColorUp => cycle("lyrics_color", 0, COLOR_KEYS.len() as u32, if act == Act::ColorUp { 1 } else { -1 }),
                Act::Mode => {}
                Act::Place => cycle("lyrics_place", 2, 3, 1),
                Act::Corner => {
                    let right = host.setting_f64("widget_x").unwrap_or(0.0) >= 50.0;
                    host.set_setting(ID, "widget_x", if right { "0" } else { "100" });
                }
                Act::MenuVolDown | Act::MenuVolUp => {
                    nudge("menu_volume", 10.0, if act == Act::MenuVolUp { 5.0 } else { -5.0 }, 0.0, 100.0);
                    player.apply_volume(host);
                }
                Act::WidgetLeft | Act::WidgetRight => {
                    nudge("widget_x", 0.0, if act == Act::WidgetRight { 5.0 } else { -5.0 }, 0.0, 100.0)
                }
                Act::WidgetUp | Act::WidgetDown => {
                    nudge("widget_y", 0.0, if act == Act::WidgetDown { 5.0 } else { -5.0 }, 0.0, 100.0)
                }
                Act::QueueDel(r) => {
                    let at = self.server_queue_scroll + r;
                    if let Some(item) = servidor::queue().get(at).filter(|q| servidor::is_mine(q)) {
                        servidor::ask_unqueue(host, at, item.id);
                    }
                }
                Act::Lyrics => flip("lyrics", true),
                Act::Context => flip("lyrics_context", true),
                Act::Boxed => flip("lyrics_box", false),
                Act::FxDown | Act::FxUp => cycle("rhythm_fx", 14, FX_KEYS.len() as u32, if act == Act::FxUp { 1 } else { -1 }),
                Act::SourceDown | Act::SourceUp => cycle("rhythm_source", 0, SOURCE_KEYS.len() as u32, if act == Act::SourceUp { 1 } else { -1 }),
                Act::TtfDown | Act::TtfUp => cycle("lyrics_ttf", 0, TTF_KEYS.len() as u32, if act == Act::TtfUp { 1 } else { -1 }),
                Act::FontDown | Act::FontUp => cycle("lyrics_font", 0, FONT_KEYS.len() as u32, if act == Act::FontUp { 1 } else { -1 }),
                Act::Banner => flip("banner", true),
                Act::Visualizer => cycle("visualizer", 0, 3, 1),
                Act::Sparks => flip("sparks", false),
                Act::Theme => cycle("menu_theme", 0, THEME_KEYS.len() as u32, 1),
                Act::Bind(i) => {
                    self.widgets.set_focus(host, None);
                    self.binding = Some(i);
                }
                Act::Reset if self.tab == KEYS_TAB => {
                    self.binding = None;
                    self.rebind.push(("", String::new(), 0));
                }
                Act::Shuffle => {
                    flip("shuffle", false);
                    let all = songs();
                    player.rebuild_order(&all, host.setting_bool("shuffle").unwrap_or(false));
                }
                Act::Repeat => cycle("repeat", 0, 3, 1),
                Act::Widget | Act::ServerWidget => flip("widget", true),
                Act::JukeboxHere => servidor::ask_jukebox(host, true),
                Act::Solo => servidor::set_solo(host, !servidor::solo()),
                Act::JukeboxClear => servidor::ask_jukebox(host, false),
                Act::MuteGame => flip("mute_game_music", true),
                Act::ServerPause => servidor::ask_pause(host),
                Act::ServerSkip => servidor::ask_step(host, 1),
                Act::ServerBack | Act::ServerForward => {
                    if let Some((_, pos, _, _)) = servidor::current(host) {
                        servidor::ask_seek(host, pos + if act == Act::ServerForward { 10_000 } else { -10_000 });
                    }
                }
                Act::QueueRefresh => {
                    self.server_queue_scroll = 0;
                    servidor::ask_queue(host);
                }
                Act::ServerMute => {
                    flip("server_mute", false);
                    player.apply_volume(host);
                }
                Act::Reset if self.tab == LISTS => {}
                Act::Reset => {
                    let defaults: &[(&str, &str)] = match self.tab {
                        0 => &[("volume", "100"), ("lyrics_offset", "0"), ("shuffle", "false"), ("repeat", "0"), ("widget", "true"), ("widget_corner", "0"), ("widget_x", "0"), ("widget_y", "0"), ("menu_volume", "10"), ("crossfade", "true"), ("banner", "true"), ("mute_game_music", "true"), ("server_mute", "false")],
                        1 => &[("lyrics", "true"), ("lyrics_size", "2"), ("lyrics_opacity", "100"), ("lyrics_distance", "5"), ("lyrics_lines", "3"), ("lyrics_place", "2"), ("lyrics_context", "true"), ("world_layout", "0"), ("world_facing", "0")],
                        2 => &[("lyrics_style", "1"), ("lyrics_color", "0"), ("lyrics_ttf", "0"), ("lyrics_font", "0"), ("lyrics_box", "false"), ("menu_theme", "0")],
                        SERVER_TAB => &[],
                        _ => &[("rhythm_fx", "14"), ("rhythm_source", "0"), ("rhythm", "60"), ("visualizer", "0"), ("sparks", "false")],
                    };
                    for (k, v) in defaults {
                        host.set_setting(ID, k, v);
                    }
                    if self.tab == 0 {
                        player.apply_volume(host);
                        let all = songs();
                        player.rebuild_order(&all, false);
                    }
                }
                Act::Close => self.close = true,
            }
        }
    }
}

// ---------------------------------------------------------------- hooks

/// The mod's keys (rebindable in Options > Controls) and their default keys.
pub const KEYS: [(&str, &str); 9] = [
    ("play", "key.keyboard.m"),
    ("next", "key.keyboard.n"),
    ("previous", "key.keyboard.b"),
    ("lyrics", "key.keyboard.k"),
    ("menu", "key.keyboard.j"),
    ("sooner", "key.keyboard.comma"),
    ("later", "key.keyboard.period"),
    ("photo", "key.keyboard.o"),
    ("playlist", "key.keyboard.y"),
];

/// How a key name (`key.keyboard.m`, `key.keyboard.comma`, `key.mouse.4`) reads on a chip or
/// in a message: `M`, `,`, `Ratón 4`; None when the key is unbound. Shift, Ctrl and Alt
/// (`modifiers` 1, 2, 4) go in front.
pub fn key_label(name: &str, modifiers: u32) -> Option<String> {
    let base = if let Some(k) = name.strip_prefix("key.keyboard.") {
        match k {
            "unknown" | "" => return None,
            "comma" => ",".to_string(),
            "period" => ".".to_string(),
            "minus" => "-".to_string(),
            "equal" => "=".to_string(),
            "slash" => "/".to_string(),
            "semicolon" => ";".to_string(),
            "apostrophe" => "'".to_string(),
            "grave.accent" => "`".to_string(),
            "left.bracket" => "[".to_string(),
            "right.bracket" => "]".to_string(),
            "backslash" => "\\".to_string(),
            "space" => tr!("musica.ui.key.space").to_string(),
            "tab" => tr!("musica.ui.key.tab").to_string(),
            "enter" => tr!("musica.ui.key.enter").to_string(),
            "backspace" => tr!("musica.ui.key.backspace").to_string(),
            "delete" => tr!("musica.ui.key.delete").to_string(),
            "insert" => tr!("musica.ui.key.insert").to_string(),
            "home" => tr!("musica.ui.key.home").to_string(),
            "end" => tr!("musica.ui.key.end").to_string(),
            "page.up" => tr!("musica.ui.key.page_up").to_string(),
            "page.down" => tr!("musica.ui.key.page_down").to_string(),
            "up" => "↑".to_string(),
            "down" => "↓".to_string(),
            "left" => "←".to_string(),
            "right" => "→".to_string(),
            k => match k.strip_prefix("keypad.") {
                Some(n) => tr!("musica.ui.key.keypad", n.to_uppercase()),
                None => k.replace('.', " ").to_uppercase(),
            },
        }
    } else if let Some(m) = name.strip_prefix("key.mouse.") {
        match m {
            "left" => tr!("musica.ui.key.mouse_left").to_string(),
            "right" => tr!("musica.ui.key.mouse_right").to_string(),
            "middle" => tr!("musica.ui.key.mouse_middle").to_string(),
            m => tr!("musica.ui.key.mouse_n", m),
        }
    } else {
        return None;
    };
    let mut out = String::new();
    for (bit, name) in [(2, tr!("musica.ui.key.ctrl")), (1, tr!("musica.ui.key.shift")), (4, tr!("musica.ui.key.alt"))] {
        if modifiers & bit != 0 {
            out.push_str(name);
        }
    }
    out.push_str(&base);
    Some(out)
}

/// A key that only goes with another (Shift, Ctrl, Alt, the system key): not a key of its own
/// when rebinding in the menu.
pub fn is_modifier_key(name: &str) -> bool {
    matches!(
        name.strip_prefix("key.keyboard."),
        Some("left.shift" | "right.shift" | "left.control" | "right.control" | "left.alt" | "right.alt" | "left.win" | "right.win" | "left.super" | "right.super")
    )
}

/// The key the player has for the mod's key `id` now, as it reads (`J` by default for the menu).
pub fn bound_key(host: &dyn ClientHost, id: &str) -> Option<String> {
    let all = host.all_keybinds();
    let k = all.iter().find(|k| k.owner == ID && k.id == id)?;
    key_label(&k.key, k.modifiers)
}

/// Makes the menu's key changes (`(id, key, modifiers)`; an empty id: every key back to its
/// default) and says how it went.
fn rebind_keys(host: &mut dyn ClientHost, changes: &[(&'static str, String, u32)]) -> Option<String> {
    let mut msg = None;
    for (id, key, mods) in changes {
        if id.is_empty() {
            let ok = KEYS.iter().all(|(k, default)| host.set_keybind(ID, k, default, 0));
            msg = Some(if ok { tr!("musica.ui.keys.reset_done") } else { tr!("musica.ui.keys.failed") }.to_string());
            continue;
        }
        if !host.set_keybind(ID, id, key, *mods) {
            msg = Some(tr!("musica.ui.keys.failed").to_string());
            continue;
        }
        let name = tr!(&format!("musica.ui.chip.{id}"));
        let label = key_label(key, *mods).unwrap_or_else(|| key.clone());
        // Another binding on the same key: said, so the player knows both will act.
        let others: Vec<String> = host
            .all_keybinds()
            .into_iter()
            .filter(|k| k.key == *key && k.modifiers == *mods && !(k.owner == ID && k.id == *id))
            .map(|k| k.label)
            .collect();
        msg = Some(if others.is_empty() { tr!("musica.ui.keys.changed", name, label) } else { tr!("musica.ui.keys.conflict", name, label, others.join(", ")) });
    }
    msg
}

fn key(id: &str, default: &str) -> KeyRegistration {
    let mut k = KeyRegistration::new(id, default);
    k.label = format!("musica.key.{id}");
    k.category = "musica.key.category".into();
    k.context(KeyConflictContext::InGame)
}

#[mod_api::horizon_mod]
impl Hooks for Musica {
    fn register(&self, r: &mut dyn Registrar, _: &RegistrationContext) {
        servidor::register(r);
        // 1.25.0: the dedicated server's build has no settings, keys or client hooks:
        // Horizon refuses a server-side mod that carries what a client must have.
        #[cfg(not(feature = "servidor-dedicado"))]
        {
            for s in settings() {
                let _ = r.register_setting(s);
            }
            for (id, default) in KEYS {
                r.register_key_mapping(key(id, default));
            }
        }
    }

    #[cfg(not(feature = "servidor-dedicado"))]
    fn add_client_reload_listeners(&self, _: &dyn ClientHost, event: &mut AddClientReloadListenersEvent<'_>) {
        let add = |l: &mut dyn ClientReloadListeners, name: &str, dir: &str, ext: &str, it: Arc<dyn ClientReloadListener>| {
            if let (Ok(id), Ok(conv)) = (Identifier::parse(&format!("{ID}:{name}")), FileToIdConverter::new(dir, ext)) {
                let _ = l.add_listener(id, conv, it);
            }
        };
        add(&mut *event.listeners, "names", "canciones", ".txt", Arc::new(NameFiles));
        add(&mut *event.listeners, "lyrics", "letras", ".lrc", Arc::new(LyricFiles));
        add(&mut *event.listeners, "rhythm", "ritmo", ".txt", Arc::new(RhythmFiles));
        add(&mut *event.listeners, "info", "info", ".txt", Arc::new(InfoFiles));
    }

    #[cfg(not(feature = "servidor-dedicado"))]
    fn client_tick_post(&self, host: &mut dyn ClientHost, _: &mut ClientTickPostEvent) {
        // The mod's text follows the game's language; the key names read again when it changes.
        if lang::sync(&*host) {
            lock(&self.menu).keys_changed();
        }
        let rebind = std::mem::take(&mut lock(&self.menu).rebind);
        if !rebind.is_empty() {
            let msg = rebind_keys(host, &rebind);
            lock(&self.menu).keys_changed();
            if let Some(msg) = msg {
                lock(&self.player).toast(&msg);
            }
        }
        let play = host.consume_click(ID, "play");
        let next = host.consume_click(ID, "next");
        let prev = host.consume_click(ID, "previous");
        let lyr = host.consume_click(ID, "lyrics");
        let sooner = host.consume_click(ID, "sooner");
        let later = host.consume_click(ID, "later");
        let list = host.consume_click(ID, "playlist");
        if host.consume_click(ID, "photo") {
            let msg = match host.request_screenshot() {
                Ok(()) => tr!("musica.ui.photo.saved"),
                Err(mod_api::ScreenshotError::Busy) => tr!("musica.ui.photo.busy"),
                Err(mod_api::ScreenshotError::BudgetExhausted) => tr!("musica.ui.photo.budget"),
                Err(_) => tr!("musica.ui.photo.failed"),
            };
            lock(&self.player).toast(msg);
        }
        if host.consume_click(ID, "menu") {
            // Fuerza la apertura también si Horizon conserva un estado de pantalla
            // anterior; de lo contrario la tecla se consume y la interfaz no vuelve.
            lock(&self.menu).opened();
            host.mod_screen_open(ID);
        }
        if std::mem::take(&mut lock(&self.menu).close) {
            host.mod_screen_close(ID);
        }
        if lyr {
            let on = host.setting_bool("lyrics").unwrap_or(true);
            host.set_setting(ID, "lyrics", if on { "false" } else { "true" });
        }
        let Some(mut player) = try_lock(&self.player) else { return };
        if lyr {
            let on = host.setting_bool("lyrics").unwrap_or(true);
            player.toast(if on { tr!("musica.ui.lyrics_shown") } else { tr!("musica.ui.lyrics_hidden") });
        }
        if sooner {
            player.nudge_song(&*host, 100);
        }
        if later {
            player.nudge_song(&*host, -100);
        }
        if list {
            player.cycle_list(&*host);
        }
        if play {
            player.toggle(&*host);
        } else if next {
            player.step(&*host, 1);
        } else if prev {
            player.previous(&*host);
        }
        player.follow_server(&*host);
        player.tick(&*host);
        SONG_ON.store(player.now.is_some(), std::sync::atomic::Ordering::Relaxed);
    }

    // 1.17.0: the server's clock for the shared songs, and the next one when one ends.
    fn server_tick(&self, host: &mut dyn ServerHost, event: &mut ServerTickEvent<'_>) {
        if matches!(event.phase, ServerTickPhase::ServerTickEnd { .. }) && host.on(ID) {
            servidor::server_tick(host);
        }
    }

    // The camera sways side to side with the beat, if the player wants it.
    #[cfg(not(feature = "servidor-dedicado"))]
    fn camera_roll(&self, host: &dyn ClientHost, event: &mut CameraRollEvent) {
        let amp = host.setting_f64("camera_sway").unwrap_or(0.0) as f32;
        if amp <= 0.0 {
            return;
        }
        let Some(player) = try_lock(&self.player) else { return };
        let Some(p) = &player.now else { return };
        if p.pause_at.is_some() || p.start.is_none() {
            return;
        }
        let Some(e) = p.song.energy.as_ref() else { return };
        let b = e.beat(p.ms(host.millis()));
        let side = if (b.count as i64) % 2 == 0 { 1.0 } else { -1.0 };
        let swing = if b.bpm > 0.0 { (b.phase * std::f32::consts::PI).sin() * side * (0.4 + 0.6 * b.level) } else { b.kick * side };
        event.roll += amp * swing;
    }

    // The game's own music stays quiet while a song plays.
    #[cfg(not(feature = "servidor-dedicado"))]
    fn music(&self, host: &dyn ClientHost, event: &mut MusicEvent<'_>) {
        // Read from a flag, not the player: this event can fire while client_tick_post holds it.
        if host.setting_bool("mute_game_music").unwrap_or(true) && SONG_ON.load(std::sync::atomic::Ordering::Relaxed) {
            *event.music = None;
        }
    }

    #[cfg(not(feature = "servidor-dedicado"))]
    fn render_gui_post(&self, host: &dyn ClientHost, event: &mut RenderGuiPostEvent<'_>) {
        // 1.14.3: the game stops a mod whose hook takes 100 ms. On slow PCs the first seconds
        // in a world stutter a lot, so the HUD waits 10 s; afterwards a frame that takes too
        // long switches to light drawing and rests the HUD for a moment.
        use std::sync::atomic::Ordering::Relaxed;
        let t0 = host.millis() as i64;
        let first = HUD_FIRST.load(Relaxed);
        if first < 0 || t0 < first {
            HUD_FIRST.store(t0, Relaxed);
            return;
        }
        if t0 - first < 10_000 || t0 < HUD_REST_UNTIL.load(Relaxed) {
            return;
        }
        self.draw(host, &mut *event.draw);
        let took = host.millis() as i64 - t0;
        if took > 30 {
            LITE.store(true, Relaxed);
            HUD_REST_UNTIL.store(host.millis() as i64 + if took > 50 { 3_000 } else { 500 }, Relaxed);
        }
    }

    // ---- the menu (J): its own screen, drawn and clicked through these hooks.

    #[cfg(not(feature = "servidor-dedicado"))]
    fn screen_render_post(&self, host: &dyn ClientHost, event: &mut ScreenRenderPostEvent<'_>) {
        // 1.20.0: the music goes down while a screen of the game is open: the pause menu and
        // everything opened from it (options, video, controls…), chests, furnaces, the
        // inventory and other interfaces. The chat and this mod's own menu leave it as it is.
        let quiet_here = !self.my_screen(host, event.screen) && !event.screen.id.contains("chat");
        if event.screen.id.contains("chat") {
            CHAT_SEEN.store(host.millis(), std::sync::atomic::Ordering::Relaxed);
        }
        if quiet_here {
            if let Some(mut player) = try_lock(&self.player) {
                player.in_pause_menus = true;
                player.pause_menu_seen = host.millis();
            }
        }
        if !self.my_screen(host, event.screen) {
            return;
        }
        let (Some(player), Some(mut menu)) = (try_lock(&self.player), try_lock(&self.menu)) else { return };
        menu.render(host, &mut *event.draw, event.screen.mouse, &player);
    }

    /// 1.23.0: where the boss bars end, so lyrics at the top of the screen sit below them.
    #[cfg(not(feature = "servidor-dedicado"))]
    fn customize_boss_event_progress(&self, host: &dyn ClientHost, event: &mut CustomizeBossEventProgressEvent<'_>) -> Flow {
        use std::sync::atomic::Ordering::Relaxed;
        let now = host.millis();
        let bottom = (event.y + event.increment.max(10)).max(0) as u64;
        // A new frame starts from the first bar; later bars only push the bottom down.
        let seen = BOSS_SEEN.swap(now, Relaxed);
        if now != seen || bottom > BOSS_BOTTOM.load(Relaxed) {
            BOSS_BOTTOM.store(bottom, Relaxed);
        }
        Flow::Continue
    }

    #[cfg(not(feature = "servidor-dedicado"))]
    fn screen_mouse_button_pressed_pre(&self, host: &dyn ClientHost, event: &mut ScreenMouseButtonPressedPreEvent<'_>) -> Flow {
        if self.my_screen(host, event.screen) {
            let (Some(mut player), Some(mut menu)) = (try_lock(&self.player), try_lock(&self.menu)) else { return Flow::Continue };
            if menu.pressed(host, event.screen.mouse, event.button, event.modifiers, &mut player) {
                event.cancelled = true;
            }
        }
        Flow::Continue
    }

    #[cfg(not(feature = "servidor-dedicado"))]
    fn screen_mouse_button_released_pre(&self, host: &dyn ClientHost, event: &mut ScreenMouseButtonReleasedPreEvent<'_>) -> Flow {
        if self.my_screen(host, event.screen) {
            if let Some(mut m) = try_lock(&self.menu) {
                if m.dragging.take().is_some() {
                    event.cancelled = true;
                    return Flow::Continue;
                }
            }
        }
        if self.my_screen(host, event.screen) && try_lock(&self.menu).is_some_and(|mut m| m.widgets.mouse_released(event.button).handled()) {
            event.cancelled = true;
        }
        Flow::Continue
    }

    #[cfg(not(feature = "servidor-dedicado"))]
    fn screen_mouse_dragged_pre(&self, host: &dyn ClientHost, event: &mut ScreenMouseDraggedPreEvent<'_>) -> Flow {
        if self.my_screen(host, event.screen) && try_lock(&self.menu).is_some_and(|mut m| m.drag_widget(host, event.screen.mouse)) {
            event.cancelled = true;
            return Flow::Continue;
        }
        if self.my_screen(host, event.screen)
            && try_lock(&self.menu).is_some_and(|mut m| m.widgets.mouse_dragged(host, event.screen.mouse, event.button).handled())
        {
            event.cancelled = true;
        }
        Flow::Continue
    }

    #[cfg(not(feature = "servidor-dedicado"))]
    fn screen_mouse_scrolled_pre(&self, host: &dyn ClientHost, event: &mut ScreenMouseScrolledPreEvent<'_>) -> Flow {
        if self.my_screen(host, event.screen) {
            if let Some(mut menu) = try_lock(&self.menu) {
                menu.scroll_at(event.screen.mouse, -event.scroll[1].signum() as i64 * 2);
            }
            event.cancelled = true;
        }
        Flow::Continue
    }

    #[cfg(not(feature = "servidor-dedicado"))]
    fn screen_key_pressed_pre(&self, host: &dyn ClientHost, event: &mut ScreenKeyPressedPreEvent<'_>) -> Flow {
        if self.my_screen(host, event.screen) {
            let (Some(mut player), Some(mut menu)) = (try_lock(&self.player), try_lock(&self.menu)) else { return Flow::Continue };
            if menu.key(host, event.key, event.modifiers, &mut player) {
                event.cancelled = true;
            }
        }
        Flow::Continue
    }

    #[cfg(not(feature = "servidor-dedicado"))]
    fn screen_char_typed_pre(&self, host: &dyn ClientHost, event: &mut ScreenCharTypedPreEvent<'_>) -> Flow {
        if self.my_screen(host, event.screen) && try_lock(&self.menu).is_some_and(|mut m| m.typed(host, event.c)) {
            event.cancelled = true;
        }
        Flow::Continue
    }

    // Leaving the world: stop the song.
    #[cfg(not(feature = "servidor-dedicado"))]
    fn client_player_logging_out(&self, host: &mut dyn ClientHost, _: &mut ClientPlayerLoggingOutEvent) {
        if let Some(mut player) = try_lock(&self.player) {
            player.stop(&*host);
        }
        SONG_ON.store(false, std::sync::atomic::Ordering::Relaxed);
        servidor::reset();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lrc_reads_tags_stamps_and_offset() {
        let l = parse_lrc("[ti:Hola]\n[ar:Yo]\n[offset:500]\n[00:01.50][00:10.00]uno\n[00:05.2]dos\n");
        assert_eq!(l.title.as_deref(), Some("Hola"));
        assert_eq!(l.artist.as_deref(), Some("Yo"));
        assert_eq!(l.lines.iter().map(|x| x.at).collect::<Vec<_>>(), vec![1000, 4700, 9500]);
        assert_eq!(l.current(0), None);
        assert_eq!(l.current(5000), Some(1));
    }

    #[test]
    fn lrc_tolerates_windows_files_and_odd_tags() {
        let l = parse_lrc("\u{feff}[ti:Canción: remix]\r\n[length: 03:25]\r\n[offset:+250]\r\n[00:02.00]uno\r\n[xx:yy]nada\r\n[00:04.000]\r\nsin tiempo\r\n");
        assert_eq!(l.title.as_deref(), Some("Canción: remix"));
        assert_eq!(l.offset, 250);
        assert_eq!(l.lines.iter().map(|x| (x.at, x.text.as_str())).collect::<Vec<_>>(), vec![(1750, "uno"), (3750, "")]);
        assert_eq!(parse_lrc("").lines.len(), 0);
        assert_eq!(parse_lrc("[ti:Solo título]").title.as_deref(), Some("Solo título"));
    }

    #[test]
    fn every_translation_is_used_and_every_label_translated() {
        fn keys(json: &str) -> std::collections::BTreeSet<String> {
            json.lines().filter_map(|l| l.trim().strip_prefix('"')?.split_once("\":").map(|(k, _)| k.to_string())).collect()
        }
        let mut used = std::collections::BTreeSet::new();
        used.insert("musica.key.category".to_string());
        // Every `musica.*` key written out in the code (the menu's and messages' lines)...
        for src in [include_str!("lib.rs"), include_str!("lang.rs"), include_str!("servidor.rs"), include_str!("online.rs")] {
            for (at, _) in src.match_indices("\"musica.") {
                let rest = &src[at + 1..];
                let part = &rest[..rest.find('"').unwrap_or(0)];
                if part.len() > 7 && part.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_') && !part.ends_with('.') {
                    used.insert(part.to_string());
                }
            }
        }
        // ...and those made from a name: each key's chip, the settings' options (below).
        for (id, _) in KEYS {
            used.insert(format!("musica.ui.chip.{id}"));
        }
        for (id, _) in KEYS {
            used.insert(format!("musica.key.{id}"));
        }
        for s in settings() {
            used.insert(s.label.clone());
            used.extend(s.tooltip.clone());
            if let SettingKind::Choice { options, .. } = &s.kind {
                used.extend(options.iter().cloned());
            }
        }
        for (name, json) in [
            ("en_us", include_str!("../assets/musica/lang/en_us.json")),
            ("es_es", include_str!("../assets/musica/lang/es_es.json")),
            ("es_mx", include_str!("../assets/musica/lang/es_mx.json")),
        ] {
            let have = keys(json);
            let missing: Vec<_> = used.difference(&have).collect();
            let unused: Vec<_> = have.difference(&used).collect();
            assert!(missing.is_empty(), "{name} lacks {missing:?}");
            assert!(unused.is_empty(), "{name} has unused {unused:?}");
        }
    }

    /// 1.16.0: the text the player reads comes from the lang files, so no Spanish line is left
    /// in the code (outside the tests and comments): no accented letter, ¿ ¡ « », or common
    /// Spanish word in a string. Letter tables and search folding are not text to read.
    #[test]
    fn no_spanish_text_left_in_the_code() {
        let src = include_str!("lib.rs");
        let code = &src[..src.find("#[cfg(test)]\nmod tests").unwrap()];
        // The vowels syllables are counted by, and the pack's folder of song names.
        let allowed = ["aeiouyáéíóúüàèìòùâêîôûäëïöãõ", "canciones"];
        let words = ["el", "la", "los", "las", "de", "del", "una", "con", "sin", "para", "pulsa", "canción", "canciones", "letra", "lista", "listas", "música", "ahora", "todas", "tus", "aún", "esta", "esa"];
        let mut found = Vec::new();
        for line in code.lines() {
            let t = line.trim_start();
            if t.starts_with("//") {
                continue;
            }
            // A '"' character is not the start of a string.
            let line = line.replace("'\"'", "' '");
            for (k, part) in line.split('"').enumerate() {
                if k % 2 == 0 || allowed.contains(&part) || part.contains("ɐqɔ") || part.starts_with("abcdefghijklmnopqrstuvwxyz") {
                    continue;
                }
                let accent = part.chars().any(|c| "áéíóúÁÉÍÓÚñÑ¿¡«»".contains(c));
                let lower = part.to_lowercase();
                let word = lower.split(|c: char| !c.is_alphabetic()).any(|w| words.contains(&w));
                if accent || word {
                    found.push(part.to_string());
                }
            }
        }
        assert!(found.is_empty(), "Spanish text in the code: {found:?}");
    }

    #[test]
    fn offsets_kept_apart_from_the_lrc() {
        let saved = vec![SavedOffset { name: "Artista - Canción".into(), lrc: 250, delta: -300 }, SavedOffset { name: "Otra".into(), lrc: 0, delta: 100 }];
        let text = serialize_offsets(&saved);
        assert_eq!(parse_offsets(&text), saved);
        // The .lrc as it was: the delay comes back.
        assert_eq!(saved_delta(&saved, "artista - canción", 250), Some(-300));
        // The .lrc's offset changed (saved in PREPARAR): the delay goes, never counted twice.
        assert_eq!(saved_delta(&saved, "Artista - Canción", -50), Some(0));
        assert_eq!(saved_delta(&saved, "Nadie", 0), None);
        assert!(parse_offsets("# hola\nbasura\n0\t0\tcero\nx\t1\tmal\n").is_empty());
    }

    #[test]
    fn menu_names_come_from_the_settings() {
        assert_eq!(option_name("style", &STYLE_KEYS, 1), "Karaoke");
        assert_eq!(option_name("color", &COLOR_KEYS, 999), "Rainbow");
        assert_eq!(option_name("theme", &THEME_KEYS, 0), "Purple");
        assert_eq!(ttf_name(11), "Permanent Marker");
        assert_eq!(tr!("musica.ui.list.added", "Rock", "Song"), "Added to «Rock»: Song");
    }

    #[test]
    fn key_names_read_well() {
        assert_eq!(key_label("key.keyboard.j", 0).as_deref(), Some("J"));
        assert_eq!(key_label("key.keyboard.comma", 0).as_deref(), Some(","));
        assert_eq!(key_label("key.keyboard.period", 0).as_deref(), Some("."));
        assert_eq!(key_label("key.keyboard.keypad.5", 0).as_deref(), Some("Num 5"));
        assert_eq!(key_label("key.keyboard.f6", 3).as_deref(), Some("Ctrl+Shift+F6"));
        assert_eq!(key_label("key.mouse.4", 0).as_deref(), Some("Mouse 4"));
        assert_eq!(key_label("key.keyboard.space", 0).as_deref(), Some("Space"));
        assert!(is_modifier_key("key.keyboard.left.shift") && !is_modifier_key("key.keyboard.m"));
        assert_eq!(key_label("key.keyboard.unknown", 0), None);
        assert_eq!(key_label("nada", 0), None);
        for (_, default) in KEYS {
            assert!(key_label(default, 0).is_some_and(|k| k.chars().count() == 1), "{default}");
        }
    }

    #[test]
    fn beat_kicks_on_a_jump() {
        let e = parse_energy(b"1111111119999");
        assert_eq!(e.len(), 13);
        assert!(beat_at(&e, 9 * 50).kick > 0.9);
        assert!(beat_at(&e, 3 * 50).kick < 0.01);
        assert_eq!(beat_at(&e, 99_999).level, 0.0);
    }

    #[test]
    fn tempo_found_at_120() {
        // A beat every 10 frames (500 ms) for 30 s.
        let e: Vec<u8> = (0..600).map(|i| if i % 10 == 3 { 9 } else { 1 }).collect();
        let t = find_tempo(&e);
        assert!(!t.is_empty());
        assert!((t[0].1 - 10.0).abs() < 0.3, "period {}", t[0].1);
        let r = Rhythm { level: e.clone(), bass: Vec::new(), tempo: TempoCell::done(t) };
        assert!((r.beat(2000).bpm - 120.0).abs() < 4.0);
    }

    #[test]
    fn fonts_change_letters() {
        assert_eq!(styled("Hola", 2), "HOLA");
        assert_eq!(styled("ab", 5), "ⓐⓑ");
        assert_eq!(styled("ab", 13), "qɐ");
        assert_eq!(styled("a1", 4), "ａ１");
        assert_eq!(styled("Cz", 11), "ℂ𝕫");
    }

    #[test]
    fn word_times_read() {
        let l = parse_lrc("[00:10.00]<00:10.00>Hola <00:10.50>mundo <00:11.20>bonito");
        assert_eq!(l.lines[0].text, "Hola mundo bonito");
        assert_eq!(l.lines[0].words, vec![0, 500, 1200]);
        let plain = parse_lrc("[00:01.00]sin tiempos");
        assert!(plain.lines[0].words.is_empty());
    }

    #[test]
    fn names_read_numbers_and_skip_comments() {
        let n = parse_names("# hola\n1=Bad Bunny - Monaco\n2 = Otra\nx=no\n");
        assert_eq!(n.get(&1).map(String::as_str), Some("Bad Bunny - Monaco"));
        assert_eq!(n.get(&2).map(String::as_str), Some("Otra"));
        assert_eq!(n.len(), 2);
    }

    #[test]
    fn info_reads_and_judges() {
        let i = parse_info("fuente=lrclib\nconfianza=92\ntipo=linea\nestado=auto\nbloqueada=1\nidentificada=A - B\n");
        assert_eq!(i.source, "lrclib");
        assert_eq!(i.confidence, 92);
        assert!(i.locked && !i.to_check() && !i.instrumental());
        assert!(parse_info("confianza=55\ntipo=linea").to_check());
        assert!(parse_info("tipo=instrumental").instrumental());
    }

    #[test]
    fn lines_together_and_estimated_words() {
        let l = parse_lrc("[00:01.00]uno\n[00:05.00]voz uno\n[00:05.00]voz dos\n[00:09.00]tres");
        assert_eq!(l.group(2), (1, 2));
        assert_eq!(l.group(0), (0, 0));
        assert_eq!(l.next_at(1), Some(9000));
        let t = estimate_words("hola mundo, bonito día", 2000, 0, None);
        assert_eq!(t.len(), 4);
        assert!(t.windows(2).all(|w| w[0] <= w[1]));
        assert_eq!(syllables("bonito"), 3);
    }

    #[test]
    fn every_font_writes_something() {
        for f in 0..FONT_KEYS.len() {
            let out = styled("Hola Mundo 123", f);
            assert!(!out.trim().is_empty(), "font {f}");
        }
        assert_eq!(styled("abc", 34), "αβς");
        assert_eq!(styled("ab", 38), "ba");
        assert_eq!(styled("hola", 39), "HoLa");
        assert_eq!(COLOR_KEYS.len(), COLORS.len() + 1);
    }

    struct Rec;
    impl DrawContext for Rec {
        fn size(&self) -> [f32; 2] { [480.0, 270.0] }
        fn fill(&mut self, _: [f32; 4], _: u32) {}
        fn quad(&mut self, _: [[f32; 2]; 4], _: u32) {}
        fn text(&mut self, _: &str, _: [f32; 2], _: u32, _: bool) {}
        fn gui_paint(&mut self, _: &[GuiDraw]) -> Result<(), TextFormError> { Ok(()) }
        fn text_width(&self, t: &str) -> f32 { 6.0 * t.chars().count() as f32 }
        fn push_clip(&mut self, _: [f32; 4]) -> Result<(), GuiClipRefusal> { Ok(()) }
        fn pop_clip(&mut self) -> Result<(), GuiClipRefusal> { Ok(()) }
    }
    #[test]
    fn every_style_draws_without_panic() {
        let mut d = Rec;
        assert_eq!(tw(&d, "abc"), 18.0);
        for style in 0..STYLE_KEYS.len() {
            for fxi in 0..FX_KEYS.len() {
                for &(bpm, music) in &[(0.0f32, false), (120.0, true)] {
                    let look = Look { style, fx: fxi, rhythm: 0.8, bpm, music, tempo: 0.7, phase: 0.3, count: 5.0, t: 3.3, kick: 0.9, level: 0.5, ..Default::default() };
                    for &e in &[None, Some(-500i64), Some(0), Some(150), Some(900), Some(5000)] {
                        for txt in ["DAKARA BAKIBAKI PAWAACHIISANA YUME WO MAMORINUKUTAME NI", "a", "♪ hola ♪", ""] {
                            render_line(&mut d, txt, 240.0, 130.0, 2.0, 1.0, &look, 0.2, e, 2400, 400.0, &[]);
                            render_line(&mut d, txt, 240.0, 130.0, 0.3, 1.0, &look, 0.2, e, 0, 10.0, &[0, 100]);
                            sparks(&mut d, &look, 240.0, 130.0, 200.0, 2.0);
                        }
                    }
                }
            }
        }
    }

    /// Wider glyphs for CJK, as the game's font draws them.
    fn px(t: &str) -> f32 {
        t.chars().map(|c| if (c as u32) >= 0x3000 { 9.0 } else { 6.0 }).sum()
    }

    #[test]
    fn fit_keeps_short_labels() {
        assert_eq!(menu::fit_parts(&px, "2. ", "Flow - Hero", "", 200.0), "2. Flow - Hero");
        assert_eq!(menu::fit_label(&px, "Listo", 50.0), "Listo");
    }

    #[test]
    fn fit_cuts_any_script_and_keeps_the_number() {
        for name in ["きくお, 初音ミク − 愛して愛して愛して", "JUAN VOY A SER TU JEFFRY DAHMER", "Sergio García - Color Rosa"] {
            for max in [40.0, 70.0, 100.0, 130.0] {
                let t = menu::fit_parts(&px, "4. ", name, "", max);
                assert!(px(&t) <= max, "{t} is {} wide, over {max}", px(&t));
                assert!(t.starts_with("4. "), "{t} lost its number");
                assert!(t.ends_with('…'), "{t} was not marked as cut");
            }
        }
    }

    #[test]
    fn fit_keeps_the_marks_while_it_can() {
        let label = format!("{}Pham Nhat Minh - Mashup Disco{}{}", menu::SEP, menu::SEP, " ♫✦");
        let t = menu::fit_label(&px, &label, 120.0);
        assert!(px(&t) <= 120.0);
        assert!(t.ends_with("… ♫✦"), "{t}");
        // Too narrow even for one letter and the marks: the marks go first.
        let t = menu::fit_label(&px, &label, 20.0);
        assert!(px(&t) <= 20.0, "{t}");
        assert_eq!(menu::plain_label(&format!("{}{label}", menu::PLAYING)), "Pham Nhat Minh - Mashup Disco ♫✦");
    }
}
