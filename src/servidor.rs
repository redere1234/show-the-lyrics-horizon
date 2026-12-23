//! 1.17.0: music shared on a server.
//!
//! The server (a dedicated one, or the world of whoever opens it to LAN) keeps the songs in its
//! own folder, `horizon-mod-data/musica/servidor/` (`.ogg` or `.mp3` files, up to 64 MB, each with an optional `.lrc` of
//! the same name beside it). When a player connects, the server sends them that list and the song
//! playing; from then on the menu and the keys (M, N, B) work on the server's songs, and whatever
//! anyone puts on, everyone hears, from the same spot of the song. A player joining later comes in
//! at the point the song is at.
//!
//! The players need nothing but the mod: each song is transferred from the server in pieces.
//! Each client keeps the pieces in a versioned local cache and reuses them on later plays.
//! 1.21.0: a song is decoded only a few seconds ahead of where it plays (never whole), so long
//! songs (an hour or more) start and move as fast as short ones. Server snapshots keep all
//! listeners aligned to the same track and playback position.
//!
//! With no songs in that folder (or a server without the mod) everything is as before: each
//! player hears their own Mi Música pack.
use std::collections::{BTreeMap, VecDeque};
use std::io::Cursor;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use mod_api::*;

use crate::{lock, parse_lrc, try_lock, Song, ID};

/// Server songs take slots from here on, so they never mix with the pack's 1..=100.
pub const BASE: u32 = 10_000;
/// The server's song folder, inside the mod's data folder.
pub const FOLDER: &str = "servidor";
/// One piece of a song (the clientbound limit is 1 MiB). 1.19.7: smaller pieces keep every
/// payload decode, cache read and cache write well inside the 100 ms hook budget; several
/// pieces travel at once (`WINDOW`) so the transfer is not slower than before.
const PIECE: usize = 256 * 1024;
/// Pieces asked for at the same time.
const WINDOW: usize = 4;
/// A piece that has not arrived after this long is asked for again.
const PIECE_TIMEOUT_MS: u64 = 10_000;
/// Cached pieces read from disk per tick, at most.
const CACHE_READS_PER_TICK: usize = 3;
/// Soft time budget for the heavy part of one client tick (ms). The hook limit is 100 ms;
/// the rest of the mod (menu, HUD, lyrics) needs its share too.
const TICK_BUDGET_MS: u64 = 6;
/// Packets decoded per tick, at most. `host.millis()` can stand still inside one hook,
/// so the decoder never relies on the clock alone to stop.
const DECODE_PACKETS_PER_TICK: usize = 64;
/// `.lrc` files larger than this are ignored (a payload carries at most 1 MiB).
const MAX_LRC_BYTES: u64 = 512 * 1024;
/// Ignore small clock differences instead of restarting an already-playing PCM stream.
/// A restart is audible and can sound like an echo if the old handle is still draining.
const SYNC_TOLERANCE_MS: i64 = 1_200;
/// Horizon's bulk-file service refuses files over 64 MiB.
const MAX_SONG_BYTES: u64 = 64 * 1024 * 1024;
/// Largest valid number of pieces for a server song.
const MAX_PIECES: usize = (MAX_SONG_BYTES as usize).div_ceil(PIECE);
/// The server reads its folder again at most this often (ticks).
const RESCAN_TICKS: u64 = 20 * 20;

// ------------------------------------------------------------------ messages

/// Client → server.
#[derive(Clone, Debug, PartialEq)]
pub struct Up {
    /// 0 hello, 1 queue song, 2 stop / 3 vote to skip, 4 request queue,
    /// 5 request piece `b` of song `a`, 6 toggle shared pause, 7 report decoded song length,
    /// 8 song `a` is downloaded and decoded here, ready to start,
    /// 9 move the song playing to `a` ms, for everyone,
    /// 10 take song `b` (at place `a`) out of the queue: only the player who put it.
    pub kind: u8,
    pub a: i64,
    pub b: i64,
}

/// Server → client.
#[derive(Clone, Debug, PartialEq)]
pub struct Down {
    /// 0 list (`id<TAB>bytes<TAB>modified<TAB>ms<TAB>name`), 1 now playing (`a` id, `b` ms,
    /// `c` paused, `text` who put it, `data` .lrc), 2 stopped, 3 file piece,
    /// 4 translated notice, 5 queue snapshot (`a` votes, `b` needed, `text` rows),
    /// 10 the player's own name (`text`), as the queue shows it.
    pub kind: u8,
    pub a: i64,
    pub b: i64,
    pub c: i64,
    pub text: Vec<u8>,
    pub data: Vec<u8>,
}

impl PayloadCodec for Up {
    fn encode(&self, out: &mut PayloadWriter) {
        out.u8(self.kind);
        out.var_long(self.a);
        out.var_long(self.b);
    }
    fn decode(input: &mut PayloadReader<'_>) -> Result<Self, PayloadDecodeError> {
        Ok(Self { kind: input.u8()?, a: input.var_long()?, b: input.var_long()? })
    }
    fn schema(_: &mut Vec<std::any::TypeId>) -> u64 {
        payload_schema_leaf("musica:servidor_up/1")
    }
}

impl PayloadCodec for Down {
    fn encode(&self, out: &mut PayloadWriter) {
        out.u8(self.kind);
        out.var_long(self.a);
        out.var_long(self.b);
        out.var_long(self.c);
        out.bytes(&self.text, 1 << 20);
        out.bytes(&self.data, 1 << 20);
    }
    fn decode(input: &mut PayloadReader<'_>) -> Result<Self, PayloadDecodeError> {
        Ok(Self {
            kind: input.u8()?,
            a: input.var_long()?,
            b: input.var_long()?,
            c: input.var_long()?,
            text: input.bytes(1 << 20)?.to_vec(),
            data: input.bytes(1 << 20)?.to_vec(),
        })
    }
    fn schema(_: &mut Vec<std::any::TypeId>) -> u64 {
        payload_schema_leaf("musica:servidor_down/1")
    }
}

fn up_id() -> PayloadId {
    PayloadId(format!("{ID}:servidor_pedir"))
}

static DOWN: Mutex<Option<ToClient<Down>>> = Mutex::new(None);

/// Declares the two channels. Optional: a server or a player without the mod still connects.
pub fn register(r: &mut dyn Registrar) {
    let mut payloads = r.payload_handlers();
    let mut view = payloads.registrar("1").optional();
    let _up = view.play_to_server_typed::<Up>(up_id(), serve);
    let down = view.play_to_client_typed::<Down>(PayloadId(format!("{ID}:servidor_musica")), |msg, _| {
        receive(msg);
        Ok(())
    });
    *lock(&DOWN) = Some(down);
}

// ------------------------------------------------------------------ ogg

/// Sample rate and channels from a Vorbis file's first header.
fn ogg_format(bytes: &[u8]) -> Option<(u32, u8)> {
    let at = bytes.windows(7).take(4096).position(|w| w == b"\x01vorbis")?;
    let h = bytes.get(at + 7..at + 16)?;
    let channels = h[4];
    let rate = u32::from_le_bytes([h[5], h[6], h[7], h[8]]);
    (rate > 0 && channels > 0).then_some((rate, channels))
}

/// A Vorbis file's length in ms: the last page's granule position over the rate.
pub fn ogg_length_ms(bytes: &[u8]) -> Option<i64> {
    let (rate, _) = ogg_format(bytes)?;
    let from = bytes.len().saturating_sub(256 * 1024);
    let tail = &bytes[from..];
    let at = tail.windows(4).rposition(|w| w == b"OggS")?;
    let g = tail.get(at + 6..at + 14)?;
    let granule = i64::from_le_bytes([g[0], g[1], g[2], g[3], g[4], g[5], g[6], g[7]]);
    (granule > 0).then(|| granule * 1000 / rate as i64)
}

// ------------------------------------------------------------------ server

struct SrvSong {
    id: u32,
    name: String,
    file: String,
    len: u64,
    modified: u64,
    ms: i64,
    lrc: Vec<u8>,
    /// Size and modification time of the `.lrc` read, so a rescan only rereads changed ones.
    lrc_stamp: Option<(u64, u64)>,
}

#[derive(Default)]
struct Server {
    songs: Vec<SrvSong>,
    scanned_at: Option<u64>,
    ticks: u64,
    /// Last periodic playback-position broadcast.
    sync_at: u64,
    /// Song playing, its start tick, and who put it.
    now: Option<(u32, u64, String)>,
    /// A shared pause freezes the server clock for everyone.
    paused_at: Option<u64>,
    paused_total: u64,
    /// 1.18.0: songs asked for, waiting their turn: (song, who asked).
    queue: Vec<(u32, String)>,
    /// Who voted to skip the song playing.
    votes: Vec<String>,
    /// Last files read for pieces.
    files: Vec<(String, Arc<Vec<u8>>)>,
    /// 1.19.7: the song put on waits (clock at 0) until every listener has it ready, so
    /// nobody joins it seconds in. Holds the tick the wait began.
    preparing: Option<u64>,
    /// Players whose client has the mod (they said hello).
    listeners: Vec<String>,
    /// Listeners that have the song being prepared ready.
    ready: Vec<String>,
    /// Where the clock counts from (ms) after someone moved the song.
    seek_base: i64,
    /// 1.23.0: each player's name and UUID, so the clients can draw their faces.
    faces: Vec<(String, u128)>,
    /// 1.23.0: the jukebox: the music comes from this spot (dimension, position) when set.
    jukebox: Option<(String, [f64; 3])>,
}

static SERVER: Mutex<Server> = Mutex::new(Server {
    songs: Vec::new(),
    scanned_at: None,
    ticks: 0,
    sync_at: 0,
    now: None,
    paused_at: None,
    paused_total: 0,
    queue: Vec::new(),
    votes: Vec::new(),
    files: Vec::new(),
    preparing: None,
    listeners: Vec::new(),
    ready: Vec::new(),
    seek_base: 0,
    faces: Vec::new(),
    jukebox: None,
});

/// The longest a song waits for slow listeners before it starts anyway (ticks).
const PREPARE_TIMEOUT_TICKS: u64 = 45 * 20;

/// 1.18.0: how many songs one player may have waiting.
const MAX_QUEUED: usize = 5;

/// A line for the players, in their own language: a lang key and its arguments.
fn notice(key: &str, args: &[String]) -> Down {
    Down { kind: 4, a: 0, b: 0, c: 0, text: key.as_bytes().to_vec(), data: args.join("\u{1f}").into_bytes() }
}

fn path(p: &str) -> Option<ConfigPath> {
    ConfigPath::new(p).ok()
}

impl Server {
    /// Reads the song folder (at most every RESCAN_TICKS).
    fn scan(&mut self, host: &dyn Host, force: bool) {
        if !force && self.scanned_at.is_some_and(|t| self.ticks.saturating_sub(t) < RESCAN_TICKS) {
            return;
        }
        self.scanned_at = Some(self.ticks);
        let files = host.data_files();
        let Some(folder) = path(FOLDER) else { return };
        if !matches!(files.stat(&folder), Ok(Some(_))) {
            // Made empty once so the owner finds where to put the songs.
            if let Some(p) = path(&format!("{FOLDER}/PON_AQUI_TUS_CANCIONES_OGG.txt")) {
                let _ = files.write(&p, "Put .ogg or .mp3 songs here (each with an optional .lrc of the same name). / Pon aquí canciones .ogg o .mp3 (cada una con su .lrc del mismo nombre si quieres).\n".as_bytes());
            }
            self.songs.clear();
            self.files.clear();
            return;
        }
        let mut entries = Vec::new();
        let mut after: Option<String> = None;
        loop {
            let Ok(page) = files.list(&folder, after.as_deref(), 512) else { break };
            if page.is_empty() {
                break;
            }
            after = page.last().map(|e| e.name.clone());
            entries.extend(page);
        }
        let mut names: Vec<_> = entries
            .iter()
            .filter(|e| {
                let lower = e.name.to_ascii_lowercase();
                (lower.ends_with(".ogg") || lower.ends_with(".mp3")) && e.stat.len > 0
            })
            .map(|e| (e.name.clone(), e.stat.len, e.stat.modified_millis))
            .collect();
        // The `.lrc` files beside them, by name, with the stamp the listing already gives:
        // a rescan reads only the lyrics that are new or changed, never all of them.
        let lrcs: BTreeMap<String, (u64, u64)> = entries
            .iter()
            .filter(|e| e.name.to_ascii_lowercase().ends_with(".lrc"))
            .map(|e| (e.name.clone(), (e.stat.len, e.stat.modified_millis)))
            .collect();
        names.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()));
        // Ids stay with the file across rescans.
        let mut next = self.songs.iter().map(|s| s.id).max().unwrap_or(0) + 1;
        let mut songs = Vec::new();
        for (file, len, modified) in names {
            // No leas el OGG completo dentro del escaneo: esta ruta se ejecuta
            // desde hooks de servidor y puede superar el presupuesto de WASM.
            // La duración se calcula cuando se solicita por primera vez el archivo.
            let ms = self.songs.iter()
                .find(|s| s.file == file && s.len == len && s.modified == modified)
                .map(|s| s.ms)
                .unwrap_or(0);
            let stem = file[..file.len() - 4].to_string();
            let lrc_name = format!("{stem}.lrc");
            let lrc_stamp = lrcs.get(&lrc_name).copied().filter(|(len, _)| *len <= MAX_LRC_BYTES);
            let old = self.songs.iter().find(|s| s.file == file);
            let lrc = match (lrc_stamp, old) {
                (None, _) => Vec::new(),
                (Some(stamp), Some(old)) if old.lrc_stamp == Some(stamp) => old.lrc.clone(),
                (Some(_), _) => path(&format!("{FOLDER}/{lrc_name}")).and_then(|p| files.read(&p).ok()).unwrap_or_default(),
            };
            let id = match self.songs.iter().find(|s| s.file == file) {
                Some(s) => s.id,
                None => {
                    next += 1;
                    next - 1
                }
            };
            songs.push(SrvSong { id, name: stem, file, len, modified, ms, lrc, lrc_stamp });
        }
        // Keep cached bytes only for songs whose file metadata is unchanged.
        // There are at most three cache entries, so this check stays small.
        let stale: Vec<String> = self.files.iter().filter_map(|(file, _)| {
            let unchanged = self.songs.iter().find(|old| old.file == *file)
                .zip(songs.iter().find(|new| new.file == *file))
                .is_some_and(|(old, new)| old.len == new.len && old.modified == new.modified);
            (!unchanged).then(|| file.clone())
        }).collect();
        self.files.retain(|(file, _)| !stale.iter().any(|name| name == file));
        self.songs = songs;
    }

    fn list(&self) -> Down {
        let mut text = String::new();
        for s in &self.songs {
            text.push_str(&format!("{}\t{}\t{}\t{}\t{}\n", s.id, s.len, s.modified, s.ms, s.name.replace(['\t', '\n', '\r'], " ")));
        }
        Down { kind: 0, a: self.songs.len() as i64, b: 0, c: 0, text: text.into_bytes(), data: Vec::new() }
    }

    /// The song playing and where it is. `c` bit 0: paused; bit 1: the lyrics were left out
    /// because the listeners already have them (the periodic clock sync).
    fn now_msg(&self) -> Down {
        self.now_msg_with(true)
    }

    fn now_msg_with(&self, with_lrc: bool) -> Down {
        match &self.now {
            Some((id, at, who)) => {
                let _ = at;
                let lrc = if with_lrc { self.songs.iter().find(|s| s.id == *id).map(|s| s.lrc.clone()).unwrap_or_default() } else { Vec::new() };
                // Bit 2: waiting for everyone to have the song ready (the clock stays at 0).
                let flags = i64::from(self.paused_at.is_some()) | if with_lrc { 0 } else { 2 } | if self.preparing.is_some() { 4 } else { 0 };
                Down { kind: 1, a: *id as i64, b: self.elapsed_ms(), c: flags, text: who.clone().into_bytes(), data: lrc }
            }
            None => Down { kind: 2, a: 0, b: 0, c: 0, text: Vec::new(), data: Vec::new() },
        }
    }

    fn play(&mut self, id: u32, who: String) -> bool {
        if self.songs.iter().any(|s| s.id == id) {
            self.now = Some((id, self.ticks, who));
            self.sync_at = self.ticks;
            self.paused_at = None;
            self.paused_total = 0;
            self.votes.clear();
            self.preparing = Some(self.ticks);
            self.ready.clear();
            self.seek_base = 0;
            true
        } else {
            false
        }
    }

    /// Starts the clock of a prepared song once everyone has it (or the wait ran out).
    /// Returns true when it started now.
    fn try_start(&mut self, players: usize) -> bool {
        let Some(since) = self.preparing else { return false };
        let needed = self.listeners.len().min(players);
        let everyone = self.ready.len() >= needed;
        if everyone || self.ticks.saturating_sub(since) >= PREPARE_TIMEOUT_TICKS {
            self.preparing = None;
            self.ready.clear();
            if let Some(now) = self.now.as_mut() {
                now.1 = self.ticks;
            }
            self.paused_at = None;
            self.paused_total = 0;
            self.seek_base = 0;
            self.sync_at = self.ticks;
            return true;
        }
        false
    }

    fn elapsed_ms(&self) -> i64 {
        if self.preparing.is_some() {
            return 0;
        }
        self.now.as_ref().map_or(0, |(_, at, _)| {
            let end = self.paused_at.unwrap_or(self.ticks);
            self.seek_base + (end.saturating_sub(*at).saturating_sub(self.paused_total) * 50) as i64
        })
    }

    /// Moves the song playing to `ms` for everyone, keeping a shared pause as it is.
    fn seek(&mut self, ms: i64) -> bool {
        if self.preparing.is_some() {
            return false;
        }
        let Some(id) = self.now.as_ref().map(|n| n.0) else { return false };
        let len = self.songs.iter().find(|s| s.id == id).map_or(0, |s| s.ms);
        let max = if len > 0 { (len - 1_000).max(0) } else { i64::MAX };
        let end = self.paused_at.unwrap_or(self.ticks);
        if let Some(now) = self.now.as_mut() {
            now.1 = end;
        }
        self.paused_total = 0;
        self.seek_base = ms.clamp(0, max);
        self.sync_at = self.ticks;
        true
    }

    /// 1.23.0: every known player's name and UUID (for their faces in the menu).
    fn faces_msg(&self) -> Down {
        let mut text = String::new();
        for (name, uuid) in &self.faces {
            text.push_str(&format!("{}\t{:032x}\n", name.replace(['\t', '\n', '\r'], " "), uuid));
        }
        Down { kind: 12, a: 0, b: 0, c: 0, text: text.into_bytes(), data: Vec::new() }
    }

    /// 1.23.0: where the jukebox is (an empty dimension: there is none).
    fn jukebox_msg(&self) -> Down {
        match &self.jukebox {
            Some((dim, p)) => Down {
                kind: 11,
                a: (p[0] * 1000.0) as i64,
                b: (p[1] * 1000.0) as i64,
                c: (p[2] * 1000.0) as i64,
                text: dim.clone().into_bytes(),
                data: Vec::new(),
            },
            None => Down { kind: 11, a: 0, b: 0, c: 0, text: Vec::new(), data: Vec::new() },
        }
    }

    /// 1.26.2: how many players online have the mod and listen together. Votes and the wait
    /// before a song count only them: a player without the mod (plain Java, Bedrock through
    /// Geyser…) or one who left can't hold the music up.
    fn listening(&mut self, online: &[String]) -> usize {
        self.listeners.retain(|n| online.contains(n));
        self.ready.retain(|n| self.listeners.contains(n));
        let listeners = self.listeners.clone();
        self.votes.retain(|n| listeners.contains(n));
        self.listeners.len()
    }

    fn queue_msg(&self, players: usize) -> Down {
        let needed = players.max(1) / 2 + 1;
        let mut text = String::new();
        for (id, who) in &self.queue {
            text.push_str(&format!("{}\t{}\t{}\n", id, self.name_of(*id).replace(['\t', '\n', '\r'], " "), who.replace(['\t', '\n', '\r'], " ")));
        }
        Down { kind: 5, a: self.votes.len() as i64, b: needed as i64, c: self.queue.len() as i64, text: text.into_bytes(), data: Vec::new() }
    }

    fn name_of(&self, id: u32) -> String {
        self.songs.iter().find(|s| s.id == id).map(|s| s.name.clone()).unwrap_or_default()
    }

    /// 1.18.0: puts `id` in the queue by turns: each player's n-th song goes after everyone's
    /// (n-1)-th, so nobody fills the queue ahead of the others. Returns its place (1 = next).
    fn enqueue(&mut self, id: u32, who: &str) -> usize {
        let round = |q: &[(u32, String)], i: usize| q[..i].iter().filter(|(_, w)| *w == q[i].1).count();
        let mine = self.queue.iter().filter(|(_, w)| w == who).count();
        let at = (0..self.queue.len()).find(|&i| round(&self.queue, i) > mine).unwrap_or(self.queue.len());
        self.queue.insert(at, (id, who.to_string()));
        at + 1
    }

    /// What plays after the song playing: the queue's first, else the folder's next song.
    fn advance(&mut self) -> bool {
        if !self.queue.is_empty() {
            let (id, who) = self.queue.remove(0);
            if self.play(id, who) {
                return true;
            }
        }
        if self.songs.is_empty() {
            self.now = None;
            return false;
        }
        self.step(1, String::new())
    }

    fn step(&mut self, by: i64, who: String) -> bool {
        if self.songs.is_empty() {
            return false;
        }
        let n = self.songs.len() as i64;
        let at = self.now.as_ref().and_then(|(id, _, _)| self.songs.iter().position(|s| s.id == *id));
        let i = match at {
            Some(i) => ((i as i64 + by) % n + n) % n,
            None => 0,
        } as usize;
        let id = self.songs[i].id;
        self.play(id, who)
    }

    fn file(&mut self, host: &dyn Host, file: &str) -> Option<Arc<Vec<u8>>> {
        if let Some((_, b)) = self.files.iter().find(|(f, _)| f == file) {
            return Some(b.clone());
        }
        // Horizon reads files of up to 64 MB; the players are told, nothing is read.
        if self.songs.iter().any(|s| s.file == file && s.len > MAX_SONG_BYTES) {
            return None;
        }
        let data = host.data_files().read(&path(&format!("{FOLDER}/{file}"))?).ok()?;
        // Compute duration on the first actual request, not while scanning every song.
        // The OGG parser only inspects its headers and tail for this calculation.
        let ms = ogg_length_ms(&data).unwrap_or(0);
        if let Some(song) = self.songs.iter_mut().find(|s| s.file == file) {
            song.ms = ms;
        }
        let bytes = Arc::new(data);
        self.files.insert(0, (file.to_string(), bytes.clone()));
        // A few songs in memory for the pieces, never more than ~128 MB of them.
        let mut total = 0;
        let keep = self.files.iter().take_while(|(_, b)| {
            total += b.len();
            total <= 128 * 1024 * 1024
        }).count().max(1);
        self.files.truncate(keep.min(3));
        Some(bytes)
    }
}

fn down() -> Option<ToClient<Down>> {
    lock(&DOWN).clone()
}

/// 1.26.2: the names of the players online now.
fn online_names(host: &dyn ServerHost) -> Vec<String> {
    host.players().server_players().iter().map(|p| p.name(host).unwrap_or_default()).filter(|n| !n.is_empty()).collect()
}

fn broadcast(host: &mut dyn ServerHost, msg: &Down) {
    if let Some(t) = down() {
        let _ = t.send_to_all(host, msg);
    }
}

/// What a player asks.
fn serve(req: Up, cx: &mut dyn IPayloadContext) -> Result<(), String> {
    let player = cx.player().map_err(|e| format!("{e:?}"))?;
    let host = cx.server_host().map_err(|e| format!("{e:?}"))?;
    let who = player.name(&*host).unwrap_or_default();
    let Some(t) = down() else { return Ok(()) };
    // 1.23.0: learn this player's face (UUID) and tell everyone when it is new.
    let faces = {
        let mut srv = lock(&SERVER);
        let uuid = player.uuid();
        if who.is_empty() || srv.faces.iter().any(|(n, u)| *n == who && *u == uuid) {
            None
        } else {
            srv.faces.retain(|(n, _)| *n != who);
            srv.faces.push((who.clone(), uuid));
            if srv.faces.len() > 200 {
                srv.faces.remove(0);
            }
            Some(srv.faces_msg())
        }
    };
    if let Some(msg) = faces {
        broadcast(host, &msg);
    }
    let mut srv = lock(&SERVER);
    match req.kind {
        // 1.24.0: a world of one's own (not open to LAN) isn't a server: the mod stays in its
        // original mode there, with the player's own songs.
        0 if !host.server_is_published() => {
            drop(srv);
            let _ = t.send(host, player, &Down { kind: 14, a: 0, b: 0, c: 0, text: Vec::new(), data: Vec::new() });
        }
        0 => {
            if !srv.listeners.contains(&who) {
                srv.listeners.push(who.clone());
            }
            srv.scan(&*host, true);
            let list = srv.list();
            let now = srv.now_msg();
            let listening = srv.listening(&online_names(&*host));
            let queue = srv.queue_msg(listening);
            let faces = srv.faces_msg();
            let jukebox = srv.jukebox_msg();
            drop(srv);
            let _ = t.send(host, player, &list);
            let _ = t.send(host, player, &now);
            let _ = t.send(host, player, &queue);
            let _ = t.send(host, player, &faces);
            let _ = t.send(host, player, &jukebox);
            let _ = t.send(host, player, &Down { kind: 10, a: 0, b: 0, c: 0, text: who.into_bytes(), data: Vec::new() });
        }
        1 => {
            srv.scan(&*host, false);
            let id = req.a as u32;
            if !srv.songs.iter().any(|s| s.id == id) {
                return Ok(());
            }
            let name = srv.name_of(id);
            if srv.now.is_none() {
                // Nothing playing: it starts now.
                srv.play(id, who.clone());
                let msg = srv.now_msg();
                drop(srv);
                broadcast(host, &msg);
            } else if srv.queue.iter().any(|(q, _)| *q == id) || srv.now.as_ref().is_some_and(|(n, _, _)| *n == id) {
                drop(srv);
                let _ = t.send(host, player, &notice("musica.ui.server_already", &[name]));
            } else if srv.queue.iter().filter(|(_, w)| *w == who).count() >= MAX_QUEUED {
                drop(srv);
                let _ = t.send(host, player, &notice("musica.ui.server_queue_full", &[MAX_QUEUED.to_string()]));
            } else {
                let place = srv.enqueue(id, &who);
                let listening = srv.listening(&online_names(&*host));
                let queue = srv.queue_msg(listening);
                drop(srv);
                broadcast(host, &notice("musica.ui.server_queued", &[who, name, place.to_string()]));
                broadcast(host, &queue);
            }
        }
        2 | 3 => {
            // Stop (M) or next (N): the one who put the song skips it at once; anyone else
            // votes, and it goes once more than half the players want it gone.
            let Some((id, _, owner)) = srv.now.clone() else { return Ok(()) };
            let name = srv.name_of(id);
            let players = srv.listening(&online_names(&*host)).max(1);
            if !srv.votes.contains(&who) {
                srv.votes.push(who.clone());
            }
            let need = players / 2 + 1;
            let skip = owner == who || owner.is_empty() && players == 1 || srv.votes.len() >= need;
            if skip {
                if req.kind == 2 && owner == who && srv.queue.is_empty() {
                    srv.now = None;
                    srv.paused_at = None;
                    srv.paused_total = 0;
                    srv.votes.clear();
                    let queue = srv.queue_msg(players);
                    drop(srv);
                    broadcast(host, &Down { kind: 2, a: 0, b: 0, c: 0, text: who.into_bytes(), data: Vec::new() });
                    broadcast(host, &queue);
                } else {
                    srv.advance();
                    let msg = srv.now_msg();
                    let queue = srv.queue_msg(players);
                    drop(srv);
                    broadcast(host, &notice("musica.ui.server_skipped", &[name]));
                    broadcast(host, &msg);
                    broadcast(host, &queue);
                }
            } else {
                let have = srv.votes.len();
                let queue = srv.queue_msg(players);
                drop(srv);
                broadcast(host, &notice("musica.ui.server_vote", &[who, name, have.to_string(), need.to_string()]));
                broadcast(host, &queue);
            }
        }
        4 => {
            let listening = srv.listening(&online_names(&*host));
            let queue = srv.queue_msg(listening);
            drop(srv);
            let _ = t.send(host, player, &queue);
        }
        5 => {
            let Some((file, old_ms)) = srv.songs.iter()
                .find(|s| s.id as i64 == req.a)
                .map(|s| (s.file.clone(), s.ms)) else { return Ok(()) };
            let Some(bytes) = srv.file(&*host, &file) else { return Ok(()) };
            let new_ms = srv.songs.iter().find(|s| s.file == file).map(|s| s.ms).unwrap_or(0);
            let updated_list = (old_ms == 0 && new_ms > 0).then(|| srv.list());
            drop(srv);
            // Send the measured duration so the client can display the correct time
            // and the server can advance at the actual end of the song.
            if let Some(list) = updated_list {
                broadcast(host, &list);
            }
            let total = bytes.len().div_ceil(PIECE).max(1);
            let i = usize::try_from(req.b).unwrap_or(usize::MAX);
            if i < total {
                let piece = bytes[i * PIECE..((i + 1) * PIECE).min(bytes.len())].to_vec();
                let _ = t.send(host, player, &Down { kind: 3, a: req.a, b: i as i64, c: total as i64, text: Vec::new(), data: piece });
            }
        }
        6 => {
            if srv.now.is_none() || srv.preparing.is_some() {
                return Ok(());
            }
            if let Some(at) = srv.paused_at.take() {
                srv.paused_total = srv.paused_total.saturating_add(srv.ticks.saturating_sub(at));
            } else {
                srv.paused_at = Some(srv.ticks);
            }
            let msg = srv.now_msg();
            drop(srv);
            broadcast(host, &msg);
        }
        9 => {
            if !srv.seek(req.a) {
                return Ok(());
            }
            let to = crate::clock(srv.elapsed_ms());
            let msg = srv.now_msg_with(false);
            drop(srv);
            broadcast(host, &msg);
            broadcast(host, &notice("musica.ui.server_seeked", &[who, to]));
        }
        8 => {
            let ready_for = u32::try_from(req.a).ok();
            if srv.preparing.is_none() || srv.now.as_ref().map(|(id, _, _)| *id) != ready_for {
                return Ok(());
            }
            if !srv.listeners.contains(&who) {
                srv.listeners.push(who.clone());
            }
            if !srv.ready.contains(&who) {
                srv.ready.push(who.clone());
            }
            let listening = srv.listening(&online_names(&*host));
            if srv.try_start(listening) {
                let msg = srv.now_msg();
                drop(srv);
                broadcast(host, &msg);
            }
        }
        13 => {
            // 1.24.0: a player listens on their own (a = 1) or comes back (a = 0). On their
            // own, nobody waits for them before a song starts.
            if req.a == 1 {
                srv.listeners.retain(|n| *n != who);
                srv.ready.retain(|n| *n != who);
                let listening = srv.listening(&online_names(&*host));
                if srv.try_start(listening) {
                    let msg = srv.now_msg();
                    drop(srv);
                    broadcast(host, &msg);
                }
            } else {
                if !srv.listeners.contains(&who) {
                    srv.listeners.push(who.clone());
                }
                let msg = srv.now_msg();
                drop(srv);
                let _ = t.send(host, player, &msg);
            }
        }
        14 => {
            // 1.24.0: the lyrics of a song a player plays on their own.
            let id = u32::try_from(req.a).unwrap_or(0);
            let lrc = srv.songs.iter().find(|s| s.id == id).map(|s| s.lrc.clone()).unwrap_or_default();
            drop(srv);
            let _ = t.send(host, player, &Down { kind: 13, a: id as i64, b: 0, c: 0, text: Vec::new(), data: lrc });
        }
        11 => {
            // 1.23.0: the jukebox: put where this player stands (a = 1), or taken away.
            if req.a == 1 {
                let entity = player.entity();
                let (Some(pos), Some(level)) = (entity.position(&*host), entity.level(&*host)) else { return Ok(()) };
                srv.jukebox = Some((level.dimension_id().to_string(), pos));
            } else {
                srv.jukebox = None;
            }
            let msg = srv.jukebox_msg();
            let set = srv.jukebox.is_some();
            drop(srv);
            broadcast(host, &msg);
            let key = if set { "musica.ui.server_jukebox_set" } else { "musica.ui.server_jukebox_off" };
            broadcast(host, &notice(key, &[who]));
        }
        10 => {
            // 1.21.0: a player takes one of their own songs out of the queue.
            let id = u32::try_from(req.b).unwrap_or(0);
            let i = usize::try_from(req.a).unwrap_or(usize::MAX);
            let mine = |(q, w): &(u32, String)| *q == id && *w == who;
            let at = if srv.queue.get(i).is_some_and(mine) { Some(i) } else { srv.queue.iter().position(mine) };
            let Some(at) = at else {
                drop(srv);
                let _ = t.send(host, player, &notice("musica.ui.server_unqueue_not_yours", &[]));
                return Ok(());
            };
            srv.queue.remove(at);
            let name = srv.name_of(id);
            let listening = srv.listening(&online_names(&*host));
            let queue = srv.queue_msg(listening);
            drop(srv);
            broadcast(host, &queue);
            let _ = t.send(host, player, &notice("musica.ui.server_unqueued", &[name]));
        }
        7 => {
            // A client that read this song from its local cache can report its measured
            // duration. This avoids forcing the server to reread a complete OGG just to
            // initialize the shared playback clock.
            let id = u32::try_from(req.a).unwrap_or(0);
            let ms = req.b;
            if ms <= 0 || ms > 86_400_000 {
                return Ok(());
            }
            let changed = match srv.songs.iter_mut().find(|s| s.id == id) {
                Some(song) if song.ms != ms => {
                    song.ms = ms;
                    true
                }
                Some(_) => false,
                None => return Ok(()),
            };
            if changed {
                let list = srv.list();
                drop(srv);
                broadcast(host, &list);
            }
        }
        _ => {}
    }
    Ok(())
}

/// Each server tick: the clock, and the next song when one ends.
pub fn server_tick(host: &mut dyn ServerHost) {
    let mut srv = lock(&SERVER);
    srv.ticks += 1;
    if srv.scanned_at.is_none() {
        srv.scan(&*host, true);
    }
    if srv.paused_at.is_some() {
        return;
    }
    let Some((id, _, _)) = srv.now.clone() else { return };
    if srv.preparing.is_some() {
        // Counting at most as many listeners as players online, those who left don't hold it.
        let players = srv.listening(&online_names(&*host));
        if srv.try_start(players) {
            let msg = srv.now_msg();
            drop(srv);
            broadcast(host, &msg);
        }
        return;
    }
    // Send the authoritative playback clock every five seconds so clients correct
    // small differences in scheduling and network arrival time.
    if srv.ticks.saturating_sub(srv.sync_at) >= 100 {
        srv.sync_at = srv.ticks;
        // Only the clock: the lyrics went out with the song and would be resent every 5 s.
        let msg = srv.now_msg_with(false);
        drop(srv);
        broadcast(host, &msg);
        return;
    }
    let ms = srv.songs.iter().find(|s| s.id == id).map(|s| s.ms).unwrap_or(0);
    // A song whose length is unknown plays 10 minutes at most.
    let ms = if ms > 0 { ms } else { 600_000 };
    if srv.elapsed_ms() > ms + 1500 {
        srv.scan(&*host, false);
        srv.advance();
        let msg = srv.now_msg();
        let listening = srv.listening(&online_names(&*host));
        let queue = srv.queue_msg(listening);
        drop(srv);
        broadcast(host, &msg);
        broadcast(host, &queue);
    }
}

// ------------------------------------------------------------------ client

#[derive(Clone)]
pub struct Entry {
    pub id: u32,
    pub name: String,
    pub len: u64,
    pub modified: u64,
    pub ms: i64,
}

#[derive(Clone, Debug, Default)]
pub struct QueueEntry {
    pub id: u32,
    pub name: String,
    pub who: String,
}

/// What the server asked this client to play.
#[derive(Clone)]
struct Want {
    id: u32,
    /// Where the song was when the message came.
    pos: i64,
    /// `host.millis()` when it came (0: not seen by a tick yet).
    seen: u64,
    who: String,
    lrc: Vec<u8>,
    paused: bool,
    /// The server waits for every listener to have it ready before its clock starts.
    preparing: bool,
    /// 1.24.0: a song played on one's own: its lyrics were asked for and haven't come yet.
    lrc_wait: bool,
}

/// 1.21.0: a song's bytes, shared and read from `at` on (a decoder can start mid-file).
struct Bytes(Arc<Vec<u8>>, usize);

impl AsRef<[u8]> for Bytes {
    fn as_ref(&self) -> &[u8] {
        self.0.get(self.1..).unwrap_or(&[])
    }
}

/// 1.19.7: the server's songs can be OGG Vorbis or MP3.
enum Source {
    Ogg(Box<lewton::inside_ogg::OggStreamReader<Cursor<Bytes>>>),
    Mp3(Box<Mp3>),
}

struct Mp3 {
    format: Box<dyn symphonia::core::formats::FormatReader>,
    decoder: Box<dyn symphonia::core::codecs::Decoder>,
    track: u32,
    buf: Option<symphonia::core::audio::SampleBuffer<i16>>,
}

fn is_ogg(bytes: &[u8]) -> bool {
    bytes.starts_with(b"OggS")
}

impl Source {
    /// Opens the song's bytes from byte `at` (0 for an OGG): `(decoder, rate, channels)`.
    fn open(bytes: Arc<Vec<u8>>, at: usize) -> Option<(Source, u32, u16)> {
        if is_ogg(&bytes) {
            let reader = lewton::inside_ogg::OggStreamReader::new(Cursor::new(Bytes(bytes, 0))).ok()?;
            let rate = reader.ident_hdr.audio_sample_rate;
            let channels = reader.ident_hdr.audio_channels as u16;
            return Some((Source::Ogg(Box::new(reader)), rate, channels));
        }
        use symphonia::core::{codecs::{DecoderOptions, CODEC_TYPE_NULL}, formats::FormatOptions, io::MediaSourceStream, meta::MetadataOptions, probe::Hint};
        let stream = MediaSourceStream::new(Box::new(Cursor::new(Bytes(bytes, at))), Default::default());
        let mut hint = Hint::new();
        hint.with_extension("mp3");
        let probed = symphonia::default::get_probe().format(&hint, stream, &FormatOptions::default(), &MetadataOptions::default()).ok()?;
        let format = probed.format;
        let track = format.tracks().iter().find(|t| t.codec_params.codec != CODEC_TYPE_NULL)?;
        let params = track.codec_params.clone();
        let decoder = symphonia::default::get_codecs().make(&params, &DecoderOptions::default()).ok()?;
        let rate = params.sample_rate?;
        let channels = params.channels.map(|c| c.count() as u16)?;
        let id = track.id;
        Some((Source::Mp3(Box::new(Mp3 { format, decoder, track: id, buf: None })), rate, channels))
    }

    /// The next interleaved samples, with the packet's frame when the format says it;
    /// `Ok(None)` at the end of the song.
    fn next(&mut self) -> Result<Option<(Option<u64>, Vec<i16>)>, ()> {
        match self {
            Source::Ogg(reader) => reader.read_dec_packet_itl().map(|p| p.map(|s| (None, s))).map_err(|_| ()),
            Source::Mp3(m) => loop {
                let packet = match m.format.next_packet() {
                    Ok(p) => p,
                    Err(_) => return Ok(None),
                };
                if packet.track_id() != m.track {
                    continue;
                }
                match m.decoder.decode(&packet) {
                    Ok(decoded) => {
                        let spec = *decoded.spec();
                        let frames = decoded.capacity() as u64;
                        let needed = frames * spec.channels.count() as u64;
                        if m.buf.as_ref().is_none_or(|b| (b.capacity() as u64) < needed) {
                            m.buf = Some(symphonia::core::audio::SampleBuffer::<i16>::new(frames, spec));
                        }
                        let Some(buf) = m.buf.as_mut() else { return Ok(None) };
                        buf.copy_interleaved_ref(decoded);
                        return Ok(Some((Some(packet.ts()), buf.samples().to_vec())));
                    }
                    // A damaged frame (or the first ones after a jump): skip it, as players do.
                    Err(symphonia::core::errors::Error::DecodeError(_)) => continue,
                    Err(_) => return Ok(None),
                }
            },
        }
    }
}

// ------------------------------------------------------------------ mp3 index

/// One MPEG audio frame header: `(frame bytes, frames of audio, sample rate)`.
fn mp3_frame(h: &[u8]) -> Option<(usize, u64, u32)> {
    if h.len() < 4 || h[0] != 0xFF || h[1] & 0xE0 != 0xE0 {
        return None;
    }
    let version = (h[1] >> 3) & 3; // 3: MPEG-1, 2: MPEG-2, 0: MPEG-2.5
    let layer = (h[1] >> 1) & 3; // 1: III, 2: II, 3: I
    if version == 1 || layer == 0 {
        return None;
    }
    let bi = (h[2] >> 4) as usize;
    let si = ((h[2] >> 2) & 3) as usize;
    if bi == 0 || bi == 15 || si == 3 {
        return None;
    }
    let pad = ((h[2] >> 1) & 1) as usize;
    const V1L1: [u32; 15] = [0, 32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448];
    const V1L2: [u32; 15] = [0, 32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384];
    const V1L3: [u32; 15] = [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320];
    const V2L1: [u32; 15] = [0, 32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256];
    const V2L23: [u32; 15] = [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];
    let v1 = version == 3;
    let kbps = match (v1, layer) {
        (true, 3) => V1L1[bi],
        (true, 2) => V1L2[bi],
        (true, _) => V1L3[bi],
        (false, 3) => V2L1[bi],
        (false, _) => V2L23[bi],
    } as usize;
    let rate = [[44_100u32, 48_000, 32_000], [22_050, 24_000, 16_000], [11_025, 12_000, 8_000]][match version { 3 => 0, 2 => 1, _ => 2 }][si];
    let (size, frames) = match layer {
        3 => ((12 * kbps * 1000 / rate as usize + pad) * 4, 384),
        2 => (144 * kbps * 1000 / rate as usize + pad, 1152),
        _ if v1 => (144 * kbps * 1000 / rate as usize + pad, 1152),
        _ => (72 * kbps * 1000 / rate as usize + pad, 576),
    };
    (size >= 4).then_some((size, frames, rate))
}

/// Where audio starts: after an ID3v2 tag, if there is one.
fn mp3_audio_start(b: &[u8]) -> usize {
    if b.len() >= 10 && &b[..3] == b"ID3" {
        let size = b[6..10].iter().fold(0usize, |s, &x| (s << 7) | (x & 0x7F) as usize);
        let footer = if b[5] & 0x10 != 0 { 10 } else { 0 };
        return (10 + size + footer).min(b.len());
    }
    0
}

/// Frames between two entries of the jump table (~0.4 s).
const MP3_INDEX_EVERY: u64 = 16;
/// Headers read per tick while measuring an MP3 (no decoding: cheap).
const MP3_SCAN_PER_TICK: usize = 30_000;

/// 1.21.0: an MP3 measured frame by frame without decoding it: its exact length and a jump
/// table, so a long song starts (or moves) anywhere at once instead of being decoded whole.
struct Mp3Scan {
    id: u32,
    bytes: Arc<Vec<u8>>,
    pos: usize,
    frames: u64,
    rate: u32,
    index: Vec<(u64, u64)>,
    /// Audio frames counted (MPEG frames, not samples).
    count: u64,
    first: bool,
}

impl Mp3Scan {
    /// Reads up to `MP3_SCAN_PER_TICK` headers. True once the whole file is measured.
    fn step(&mut self) -> bool {
        let b = &self.bytes;
        for _ in 0..MP3_SCAN_PER_TICK {
            if self.pos + 4 > b.len() || &b[self.pos..self.pos + 3] == b"TAG" || b[self.pos..].starts_with(b"APETAGEX") {
                return true;
            }
            match mp3_frame(&b[self.pos..self.pos + 4]) {
                Some((size, frames, _)) => {
                    let body = &b[self.pos..(self.pos + size).min(b.len())];
                    // The first frame of most MP3s only describes the file (Xing/Info/VBRI).
                    let tag = self.first && body.windows(4).take(48).any(|w| w == b"Xing" || w == b"Info" || w == b"VBRI");
                    self.first = false;
                    if !tag {
                        if self.count % MP3_INDEX_EVERY == 0 {
                            self.index.push((self.pos as u64, self.frames));
                        }
                        self.count += 1;
                        self.frames += frames;
                    }
                    self.pos += size;
                }
                // Not a header: look for the next one, a byte further.
                None => self.pos += 1,
            }
        }
        false
    }
}

// ------------------------------------------------------------------ feed

/// 1.21.0: a song decoded a little ahead of where it plays, never whole. An hour-long song
/// used to be decoded into memory first (hundreds of MB, and minutes of work); now only the
/// next seconds exist as PCM at any time.
pub struct Feed {
    id: u32,
    src: Source,
    rate: u32,
    in_ch: u16,
    out_ch: u16,
    buf: Vec<i16>,
    /// Frame of `buf[0]`; unknown for a moment after an OGG jump.
    start: Option<usize>,
    /// Frame the MP3 decoder's timestamps count from (it may open mid-file).
    base: usize,
    done: bool,
    /// The song's whole length was reported already.
    told: bool,
}

impl Feed {
    /// A decoder for `r`, placed at (or a little before) frame `at`.
    fn open(r: &Ready, at: usize) -> Option<Feed> {
        let (src, rate, in_ch, base, start) = if is_ogg(&r.bytes) {
            let (mut src, rate, ch) = Source::open(r.bytes.clone(), 0)?;
            let mut start = Some(0);
            if at > rate as usize {
                if let Source::Ogg(reader) = &mut src {
                    reader.seek_absgp_pg(at as u64).ok()?;
                    start = None;
                }
            }
            (src, rate, ch, 0, start)
        } else {
            // A few frames before the spot: the first ones after a jump may not decode.
            let goal = at.saturating_sub(r.rate as usize / 5) as u64;
            let (byte, frame) = r.index.iter().rev().find(|(_, f)| *f <= goal).copied().unwrap_or((0, 0));
            let (src, rate, ch) = Source::open(r.bytes.clone(), byte as usize)?;
            (src, rate, ch, frame as usize, None)
        };
        if !(1..=8).contains(&in_ch) || !(8_000..=192_000).contains(&rate) {
            return None;
        }
        // Horizon's PCM API takes mono or stereo: surround is mixed down to mono.
        let out_ch = if in_ch > 2 { 1 } else { in_ch };
        Some(Feed { id: r.id, src, rate, in_ch, out_ch, buf: Vec::new(), start, base, done: false, told: false })
    }

    fn ch(&self) -> usize {
        self.out_ch.max(1) as usize
    }

    /// The frame after the last one decoded.
    fn end(&self) -> Option<usize> {
        self.start.map(|s| s + self.buf.len() / self.ch())
    }

    /// Whether `[at, at + ahead)` is decoded (or the song ends before that).
    fn covers(&self, at: usize, ahead: usize) -> bool {
        match (self.start, self.end()) {
            (Some(s), Some(e)) => s <= at && (e >= at + ahead || self.done && e > at),
            _ => false,
        }
    }

    /// Decodes up to `packets` packets, stopping once frame `until` is decoded.
    fn fill(&mut self, until: usize, packets: usize) {
        for _ in 0..packets {
            if self.done || self.end().is_some_and(|e| e >= until) {
                return;
            }
            match self.src.next() {
                Ok(Some((ts, pcm))) => {
                    if let Some(ts) = ts {
                        let at = self.base + ts as usize;
                        match self.end() {
                            None => self.start = Some(at),
                            // A frame that did not decode: silence in its place keeps the clock.
                            Some(e) if at > e => {
                                let gap = (at - e).min(self.rate as usize) * self.ch();
                                self.buf.resize(self.buf.len() + gap, 0);
                            }
                            _ => {}
                        }
                    }
                    if self.in_ch > 2 {
                        let ch = self.in_ch as usize;
                        self.buf.extend(pcm.chunks_exact(ch).map(|f| (f.iter().map(|&s| s as i32).sum::<i32>() / ch as i32) as i16));
                    } else {
                        self.buf.extend_from_slice(&pcm);
                    }
                    if self.start.is_none() {
                        // After an OGG jump the place is known at the end of the first page.
                        if let Source::Ogg(reader) = &self.src {
                            if let Some(g) = reader.get_last_absgp() {
                                self.start = Some((g as usize).saturating_sub(self.buf.len() / self.ch()));
                            }
                        }
                        if self.buf.len() > self.rate as usize * self.ch() * 20 {
                            self.done = true;
                        }
                    }
                }
                Ok(None) | Err(_) => self.done = true,
            }
        }
    }

    /// Forgets what is before frame `at`.
    fn trim(&mut self, at: usize) {
        if let Some(s) = self.start.filter(|&s| at > s) {
            let n = ((at - s) * self.ch()).min(self.buf.len());
            self.buf.drain(..n);
            self.start = Some(s + n / self.ch());
        }
    }

    fn slice(&self, from: usize, to: usize) -> &[i16] {
        let s = self.start.unwrap_or(0);
        let a = (from.saturating_sub(s) * self.ch()).min(self.buf.len());
        let b = (to.saturating_sub(s) * self.ch()).min(self.buf.len());
        &self.buf[a..b.max(a)]
    }
}

#[derive(Clone)]
pub struct Ready {
    pub id: u32,
    pub len: u64,
    pub modified: u64,
    pub ms: i64,
    /// The song as it came (OGG or MP3), decoded only while it plays.
    bytes: Arc<Vec<u8>>,
    rate: u32,
    /// MP3 jump table: `(byte, frame)`; empty for an OGG.
    index: Arc<Vec<(u64, u64)>>,
}

/// Songs kept ready in memory (as they came, not decoded), at most this many bytes.
const READY_CACHE_BYTES: usize = 160 * 1024 * 1024;

#[derive(Default)]
struct Client {
    /// The server has songs: the menu and keys use them.
    active: bool,
    list: Vec<Entry>,
    hello_at: Option<u64>,
    hellos: u32,
    /// The server doesn't have the mod.
    absent: bool,
    want: Option<Want>,
    /// A stop came in (with who stopped it).
    stopped: Option<String>,
    /// Short notices and the live queue snapshot sent by the server.
    notices: Vec<String>,
    queue: Vec<QueueEntry>,
    votes: usize,
    votes_needed: usize,
    /// Emit one local stop when the shared server enters its paused state.
    pause_pending: bool,
    /// Bytes are appended as each ordered piece arrives. Keeping one buffer avoids
    /// collecting/copying the entire OGG in a single client_tick hook.
    download: Vec<u8>,
    download_next: usize,
    download_total: usize,
    piece_of: Option<u32>,
    piece_version: Option<(u32, u64, u64)>,
    /// The name of the song being transferred (part of its cache file names).
    piece_name: String,
    cache_lookup_failed: bool,
    cache_writes: VecDeque<(String, Vec<u8>)>,
    /// Pieces asked for and not yet received: index and when it was asked.
    inflight: BTreeMap<usize, u64>,
    /// Pieces that arrived ahead of the next one expected (at most `2 * WINDOW`).
    parked: BTreeMap<usize, Vec<u8>>,
    /// A song the mixer refused to play: not offered again until the server moves on.
    refused: Option<u32>,
    /// The song this client already told the server it has ready.
    ready_sent: Option<u32>,
    /// 1.21.0: an MP3 being measured (length and jump table) before it plays.
    scan: Option<Mp3Scan>,
    /// 1.21.0: a decoder getting ready at the song's position before it is handed over.
    priming: Option<Feed>,
    /// 1.21.0: this player's name as the server knows it (to tell their queued songs).
    me: String,
    /// 1.24.0: listening on one's own: the server's songs, at one's own pace, heard by
    /// nobody else. The server's shared song keeps going meanwhile (its latest message and
    /// when it came, and its lyrics), to go back to it.
    solo: bool,
    /// 1.24.0: a world of one's own: the server mode is off here.
    local: bool,
    shared_msg: Option<(Down, u64)>,
    shared_lrc: Option<(u32, Vec<u8>)>,
    ready: Option<Ready>,
    recent_ready: Vec<Ready>,
    /// The download/decoding stage shown to the player.
    pub status: Option<String>,
}

static CLIENT: Mutex<Option<Client>> = Mutex::new(None);
/// 1.19.7: messages from the server wait here until the next client tick.
///
/// The payload handler can run *inside* another hook of this mod (Horizon reports it as
/// "Hook, depth 1"): for example while `client_tick` holds `CLIENT` and asks the host to send
/// a payload or play a sound. If the handler then waited for `CLIENT` it would never get it,
/// the call would run past its 100 ms budget and Horizon would stop the mod and disconnect.
/// So the handler only pushes into this inbox, which is never held across a host call.
static INBOX: Mutex<Vec<Down>> = Mutex::new(Vec::new());
/// Whether the server has the mod; readable from any hook without touching `CLIENT`.
static ACTIVE: AtomicBool = AtomicBool::new(false);
/// 1.23.0: connected to a server that doesn't have the mod (its channel isn't there).
static ABSENT: AtomicBool = AtomicBool::new(false);
/// 1.23.0: players' faces (name, UUID) and the jukebox, readable from any hook.
static FACES: Mutex<Vec<(String, u128)>> = Mutex::new(Vec::new());
static JUKEBOX: Mutex<Option<(String, [f64; 3])>> = Mutex::new(None);


/// The local cache file of one piece. 1.19.7: the piece size is part of the name, so pieces
/// cut with another size are never mistaken for these.
fn cache_piece_name(name: &str, (id, len, modified): (u32, u64, u64), piece: usize) -> String {
    let name_hash = name.bytes().fold(0xcbf29ce484222325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3));
    format!("musica-cache2-{name_hash:016x}-{id}-{len}-{modified}-{}k-{piece}.part", PIECE / 1024)
}

impl Client {
    /// Forgets a transfer in progress and starts it again from the first piece.
    fn restart_download(&mut self, total: usize) {
        self.download.clear();
        self.download_next = 0;
        self.download_total = total;
        self.inflight.clear();
        self.parked.clear();
    }

    /// Size the piece `index` must have for the song being transferred.
    fn piece_len(&self, index: usize) -> Option<usize> {
        let (_, len, _) = self.piece_version?;
        let start = index.checked_mul(PIECE)?;
        (start < len as usize).then(|| (len as usize - start).min(PIECE))
    }

    /// A piece from the server. Pieces may come in any order; they are joined in order and
    /// each one is queued once for the local cache (moved, not copied).
    fn take_piece(&mut self, id: u32, index: usize, total: usize, data: Vec<u8>) {
        if self.piece_of != Some(id) {
            return;
        }
        self.inflight.remove(&index);
        if total == 0 || total > MAX_PIECES || index >= total || data.len() > PIECE {
            return;
        }
        if total != self.download_total {
            // The file changed on the server: from the start, and from the server only.
            self.restart_download(total);
            self.cache_lookup_failed = true;
            return;
        }
        if index < self.download_next || index >= self.download_next + 2 * WINDOW || self.parked.contains_key(&index) {
            return;
        }
        if self.piece_len(index) != Some(data.len()) {
            // Damaged piece: it is asked for again on the next tick.
            return;
        }
        self.parked.insert(index, data);
        while let Some(bytes) = self.parked.remove(&self.download_next) {
            self.download.extend_from_slice(&bytes);
            if let Some(version) = self.piece_version {
                self.cache_writes.push_back((cache_piece_name(&self.piece_name, version, self.download_next), bytes));
            }
            self.download_next += 1;
        }
    }
}

/// A message from the server.

fn receive(msg: Down) {
    lock(&INBOX).push(msg);
}

/// Applies one server message; only `client_tick` calls this, with `CLIENT` held.
fn apply(c: &mut Client, msg: Down, now: u64) {
    // 1.24.0: a world of one's own answers the hello with this: original mode.
    if msg.kind == 14 {
        c.local = true;
        c.active = false;
        c.want = None;
        ACTIVE.store(false, Ordering::Relaxed);
        return;
    }
    if c.local {
        return;
    }
    // 1.24.0: on one's own, the shared song's news is kept for later, not followed.
    if c.solo && (msg.kind == 1 || msg.kind == 2) {
        if msg.kind == 1 && msg.c & 2 == 0 {
            c.shared_lrc = Some((msg.a as u32, msg.data.clone()));
        }
        c.shared_msg = Some((msg, now));
        return;
    }
    if msg.kind == 1 && msg.c & 2 == 0 {
        c.shared_lrc = Some((msg.a as u32, msg.data.clone()));
    }
    match msg.kind {
        0 => {
            c.list = String::from_utf8_lossy(&msg.text)
                .lines()
                .filter_map(|l| {
                    let mut it = l.splitn(5, '\t');
                    let id = it.next()?.parse().ok()?;
                    let len = it.next()?.parse().ok()?;
                    let modified = it.next()?.parse().ok()?;
                    let ms = it.next()?.parse().ok()?;
                    let name = it.next()?.to_string();
                    Some(Entry { id, name, len, modified, ms })
                })
                .collect();
            // A reply proves that the server has the mod even when its library is empty.
            c.active = true;
            ACTIVE.store(true, Ordering::Relaxed);
        }
        1 => {
            let id = msg.a as u32;
            let paused = msg.c & 1 != 0;
            let lrc_left_out = msg.c & 2 != 0;
            let had_want = c.want.is_some();
            let was_paused = c.want.as_ref().is_some_and(|w| w.paused);
            if paused && had_want && !was_paused {
                c.pause_pending = true;
            }
            // The periodic sync carries no lyrics: keep the ones that came with the song.
            let lrc = match c.want.take() {
                Some(old) if lrc_left_out && old.id == id => old.lrc,
                _ => msg.data,
            };
            if c.refused.is_some_and(|r| r != id) {
                c.refused = None;
            }
            let preparing = msg.c & 4 != 0;
            if !preparing {
                // Started (or never waited): the next wait for this song asks again.
                c.ready_sent = None;
            }
            c.want = Some(Want { id, pos: msg.b, seen: 0, who: String::from_utf8_lossy(&msg.text).into_owned(), lrc, paused, preparing, lrc_wait: false });
            c.stopped = None;
        }
        2 => {
            c.want = None;
            c.pause_pending = false;
            c.stopped = Some(String::from_utf8_lossy(&msg.text).into_owned());
        }
        4 => {
            let key = String::from_utf8_lossy(&msg.text).into_owned();
            if key.starts_with(&format!("{ID}.ui.server")) {
                let args: Vec<String> = String::from_utf8_lossy(&msg.data).split('\u{1f}').filter(|a| !a.is_empty()).map(str::to_string).collect();
                c.notices.push(crate::lang::fmt(&key, &args));
            }
        }
        5 => {
            c.votes = usize::try_from(msg.a).unwrap_or(0);
            c.votes_needed = usize::try_from(msg.b).unwrap_or(1).max(1);
            c.queue = String::from_utf8_lossy(&msg.text)
                .lines()
                .filter_map(|line| {
                    let mut it = line.splitn(3, '\t');
                    Some(QueueEntry {
                        id: it.next()?.parse().ok()?,
                        name: it.next()?.to_string(),
                        who: it.next().unwrap_or_default().to_string(),
                    })
                })
                .collect();
        }
        10 => c.me = String::from_utf8_lossy(&msg.text).into_owned(),
        13 => {
            // 1.24.0: the lyrics of a song played on one's own.
            if let Some(w) = c.want.as_mut().filter(|w| c.solo && w.id == msg.a as u32) {
                w.lrc = msg.data;
                w.lrc_wait = false;
            }
        }
        11 => {
            let dim = String::from_utf8_lossy(&msg.text).into_owned();
            let spot = (!dim.is_empty()).then(|| (dim, [msg.a as f64 / 1000.0, msg.b as f64 / 1000.0, msg.c as f64 / 1000.0]));
            *lock(&JUKEBOX) = spot;
        }
        12 => {
            let faces = String::from_utf8_lossy(&msg.text)
                .lines()
                .filter_map(|l| {
                    let (name, hex) = l.split_once('\t')?;
                    Some((name.to_string(), u128::from_str_radix(hex.trim(), 16).ok()?))
                })
                .collect();
            *lock(&FACES) = faces;
        }
        3 => {
            let total = usize::try_from(msg.c).unwrap_or(0);
            let index = usize::try_from(msg.b).unwrap_or(usize::MAX);
            c.take_piece(msg.a as u32, index, total, msg.data);
        }
        _ => {}
    }
}

/// Reads the client state without ever waiting: a hook nested inside another one of this
/// mod gets `fallback` instead of blocking on a lock its caller holds.
fn peek<R>(fallback: R, f: impl FnOnce(&Client) -> R) -> R {
    match try_lock(&CLIENT) {
        Some(g) => g.as_ref().map_or(fallback, f),
        None => fallback,
    }
}

/// Whether the menu and keys play the server's songs.
pub fn active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

/// 1.23.0: on a server without the mod (only the player's own songs play there).
pub fn absent() -> bool {
    ABSENT.load(Ordering::Relaxed)
}

/// 1.23.0: a player's UUID by name, for drawing their face.
pub fn face_of(name: &str) -> Option<u128> {
    if name.is_empty() {
        return None;
    }
    try_lock(&FACES)?.iter().find(|(n, _)| n == name).map(|(_, u)| *u)
}

/// 1.23.0: who put the server's song playing now.
pub fn current_who() -> Option<String> {
    peek(None, |c| c.want.as_ref().map(|w| w.who.clone()).filter(|w| !w.is_empty()))
}

/// 1.23.0: whether there is a jukebox on this server.
pub fn jukebox_set() -> bool {
    try_lock(&JUKEBOX).is_some_and(|j| j.is_some())
}

/// 1.23.0: asks for the jukebox where this player stands (`here`), or for none.
pub fn ask_jukebox(host: &dyn ClientHost, here: bool) {
    send(host, Up { kind: 11, a: i64::from(here), b: 0 });
}

/// 1.23.0: where the stream of a server song is heard from: the jukebox (fading with the
/// distance) when there is one in this dimension and the player listens to it, otherwise
/// everywhere at full volume.
fn wanted_place(host: &dyn ClientHost) -> StreamPlacement {
    if !host.setting_bool("jukebox_listen").unwrap_or(true) {
        return StreamPlacement::Flat;
    }
    let spot = try_lock(&JUKEBOX).and_then(|j| j.clone());
    match spot {
        Some((dim, position)) if dim == host.dimension() => {
            let range = host.setting_f64("jukebox_range").unwrap_or(24.0).clamp(4.0, 128.0) as f32;
            StreamPlacement::At { position, range }
        }
        _ => StreamPlacement::Flat,
    }
}

/// The server's songs, as the menu lists them.
pub fn songs() -> Vec<Song> {
    peek(Vec::new(), |c| {
        c.list
            .iter()
            .map(|e| Song { slot: BASE + e.id, name: e.name.clone(), duration: (e.ms > 0).then_some(e.ms), ..Default::default() })
            .collect()
    })
}

/// 1.18.0: the server's lines waiting to be shown.
pub fn take_notices() -> Vec<String> {
    match try_lock(&CLIENT) {
        Some(mut g) => g.as_mut().map(|c| std::mem::take(&mut c.notices)).unwrap_or_default(),
        None => Vec::new(),
    }
}

/// The current shared queue, in playback order.
pub fn queue() -> Vec<QueueEntry> {
    peek(Vec::new(), |c| c.queue.clone())
}

/// Current vote count and the majority needed to skip.
pub fn vote_status() -> (usize, usize) {
    peek((0, 1), |c| (c.votes, c.votes_needed))
}

/// Current server song for the menu, even while its audio is locally paused.
pub fn current(host: &dyn ClientHost) -> Option<(String, i64, i64, bool)> {
    let now = host.millis();
    peek(None, |c| {
        let want = c.want.as_ref()?;
        let entry = c.list.iter().find(|e| e.id == want.id)?;
        let pos = want.pos + if want.paused || want.seen == 0 { 0 } else { now.saturating_sub(want.seen) as i64 };
        Some((entry.name.clone(), pos.max(0), entry.ms, want.paused))
    })
}

/// The download or decoding under way, for the now-playing box.
pub fn status() -> Option<String> {
    peek(None, |c| c.status.clone())
}

fn send(host: &dyn ClientHost, up: Up) -> bool {
    match encode_payload(&up, PAYLOAD_DECODE_BUDGET) {
        Ok(body) => host.queue_payload_to_server(&up_id(), PayloadBytes(body)).is_ok(),
        Err(_) => false,
    }
}

/// The keys and the menu, on a server with songs.
pub fn ask_play(host: &dyn ClientHost, slot: u32) {
    if slot >= BASE {
        if solo_do(host, |c, now| solo_start(host, c, slot - BASE, now)) {
            return;
        }
        send(host, Up { kind: 1, a: (slot - BASE) as i64, b: 0 });
    }
}
pub fn ask_stop(host: &dyn ClientHost) {
    if solo_do(host, |c, _| {
        c.want = None;
        c.stopped = Some(String::new());
    }) {
        return;
    }
    send(host, Up { kind: 2, a: 0, b: 0 });
}
/// N: skip the song (or vote to, when someone else put it).
pub fn ask_step(host: &dyn ClientHost, by: i64) {
    if solo_do(host, |c, now| solo_next(host, c, by, now)) {
        return;
    }
    send(host, Up { kind: 3, a: 0, b: 0 });
}

/// 1.24.0: runs `f` on the client state when listening on one's own; false otherwise.
fn solo_do(host: &dyn ClientHost, f: impl FnOnce(&mut Client, u64)) -> bool {
    let now = host.millis();
    let Some(mut g) = try_lock(&CLIENT) else { return false };
    match g.as_mut() {
        Some(c) if c.solo => {
            f(c, now);
            true
        }
        _ => false,
    }
}

/// 1.24.0: plays song `id` on one's own, from its start, and asks the server for its lyrics.
fn solo_start(host: &dyn ClientHost, c: &mut Client, id: u32, now: u64) {
    let me = c.me.clone();
    c.want = Some(Want { id, pos: 0, seen: now.max(1), who: me, lrc: Vec::new(), paused: false, preparing: false, lrc_wait: true });
    c.stopped = None;
    c.pause_pending = false;
    if c.refused.is_some_and(|r| r != id) {
        c.refused = None;
    }
    send(host, Up { kind: 14, a: id as i64, b: 0 });
}

/// 1.24.0: the next (or previous) song of the server's library, on one's own; at random
/// when "shuffle" is on.
fn solo_next(host: &dyn ClientHost, c: &mut Client, by: i64, now: u64) {
    if c.list.is_empty() {
        return;
    }
    let n = c.list.len();
    let here = c.want.as_ref().and_then(|w| c.list.iter().position(|e| e.id == w.id));
    let i = if host.setting_bool("shuffle").unwrap_or(false) && n > 1 {
        let mut r = (now.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407) >> 33) as usize % n;
        if Some(r) == here {
            r = (r + 1) % n;
        }
        r
    } else {
        match here {
            Some(h) => (h as i64 + if by < 0 { -1 } else { 1 }).rem_euclid(n as i64) as usize,
            None => 0,
        }
    };
    let id = c.list[i].id;
    solo_start(host, c, id, now);
}

/// 1.24.0: whether this player listens on their own.
pub fn solo() -> bool {
    peek(false, |c| c.solo)
}

/// 1.24.0: a song played on one's own ended: the next one plays.
pub fn solo_ended(host: &dyn ClientHost) {
    solo_do(host, |c, now| solo_next(host, c, 1, now));
}

/// 1.24.0: leaves the server's shared music to listen on one's own (`on`), carrying on with
/// the same song from the same spot; or goes back to it, joining wherever it is now.
pub fn set_solo(host: &dyn ClientHost, on: bool) {
    let now = host.millis();
    let Some(mut g) = try_lock(&CLIENT) else { return };
    let Some(c) = g.as_mut() else { return };
    if c.solo == on {
        return;
    }
    if on {
        // What the server plays now, kept to go back to.
        c.shared_msg = c.want.as_ref().map(|w| {
            let pos = w.pos + if w.paused || w.preparing || w.seen == 0 { 0 } else { now.saturating_sub(w.seen) as i64 };
            let flags = i64::from(w.paused) | if w.preparing { 4 } else { 0 };
            (Down { kind: 1, a: w.id as i64, b: pos, c: flags, text: w.who.clone().into_bytes(), data: w.lrc.clone() }, now)
        });
        c.solo = true;
        if let Some(w) = c.want.as_mut() {
            w.pos = w.pos + if w.paused || w.preparing || w.seen == 0 { 0 } else { now.saturating_sub(w.seen) as i64 };
            w.seen = now.max(1);
            w.preparing = false;
        }
        send(host, Up { kind: 13, a: 1, b: 0 });
    } else {
        c.solo = false;
        c.want = None;
        match c.shared_msg.take() {
            Some((mut msg, at)) => {
                if msg.kind == 1 {
                    if msg.c & 1 == 0 && msg.c & 4 == 0 {
                        msg.b += now.saturating_sub(at) as i64;
                    }
                    if msg.c & 2 != 0 {
                        if let Some((id, lrc)) = c.shared_lrc.as_ref().filter(|(id, _)| *id == msg.a as u32) {
                            let _ = id;
                            msg.data = lrc.clone();
                            msg.c &= !2;
                        }
                    }
                }
                apply(c, msg, now);
            }
            None => c.stopped = Some(String::new()),
        }
        send(host, Up { kind: 13, a: 0, b: 0 });
    }
}
/// B: what's waiting in the queue.
pub fn ask_queue(host: &dyn ClientHost) {
    send(host, Up { kind: 4, a: 0, b: 0 });
}
/// Move the song to `ms` for every player (on one's own: only here).
pub fn ask_seek(host: &dyn ClientHost, ms: i64) {
    if solo_do(host, |c, now| {
        if let Some(w) = c.want.as_mut() {
            w.pos = ms.max(0);
            w.seen = now.max(1);
        }
    }) {
        return;
    }
    send(host, Up { kind: 9, a: ms.max(0), b: 0 });
}
/// 1.21.0: takes one of this player's songs out of the queue (`at`: its place, from 0).
pub fn ask_unqueue(host: &dyn ClientHost, at: usize, id: u32) {
    send(host, Up { kind: 10, a: at as i64, b: id as i64 });
}

/// Whether a queued song was put by this player.
pub fn is_mine(entry: &QueueEntry) -> bool {
    peek(false, |c| !c.me.is_empty() && c.me == entry.who)
}

/// Pause or resume the song for every player.
pub fn ask_pause(host: &dyn ClientHost) {
    if solo_do(host, |c, now| {
        if let Some(w) = c.want.as_mut() {
            if w.paused {
                w.paused = false;
                w.seen = now.max(1);
            } else {
                w.pos += now.saturating_sub(w.seen) as i64;
                w.seen = now.max(1);
                w.paused = true;
                c.pause_pending = true;
            }
        }
    }) {
        return;
    }
    send(host, Up { kind: 6, a: 0, b: 0 });
}

/// The mixer would not take this server song: stop offering it until the server moves on.
pub fn refuse(slot: u32) {
    if slot >= BASE {
        if let Some(mut g) = try_lock(&CLIENT) {
            let c = g.get_or_insert_with(Client::default);
            c.refused = Some(slot - BASE);
            c.status = None;
        }
    }
}

/// Left the server: back to the player's own songs.
pub fn reset() {
    ACTIVE.store(false, Ordering::Relaxed);
    // (the whole client state, "on one's own" included, starts over below)
    ABSENT.store(false, Ordering::Relaxed);
    *lock(&JUKEBOX) = None;
    lock(&FACES).clear();
    lock(&INBOX).clear();
    if let Some(mut g) = try_lock(&CLIENT) {
        *g = None;
    }
}

/// What the client tick has to do with the song the server wants.
pub enum Action {
    Nothing,
    /// Play these samples from `from_ms`, said by `who`, with its lyrics.
    Play { song: Song, feed: Feed, from_ms: i64, who: String },
    /// Someone stopped it (`who`, may be empty).
    Stop(String),
    /// The shared server paused; stop only this client's audio, keeping cached PCM.
    Pause,
}

/// Each client tick, in a world. `playing` is the server song this client plays now.
pub fn client_tick(host: &dyn ClientHost, playing: Option<u32>, playing_ms: Option<i64>) -> Action {
    let now = host.millis();
    // Never wait here: if this tick runs nested inside another hook of the mod that holds
    // the client state, skip the tick instead of blocking until the 100 ms budget ends.
    let Some(mut g) = try_lock(&CLIENT) else { return Action::Nothing };
    let c = g.get_or_insert_with(Client::default);
    // What the server sent since the last tick (see `INBOX`).
    let inbox = std::mem::take(&mut *lock(&INBOX));
    for msg in inbox {
        apply(c, msg, now);
    }
    // Persist at most one small OGG piece per tick; never write a whole song in a hook.
    if let Some((name, bytes)) = c.cache_writes.pop_front() {
        if let Ok(p) = ConfigPath::new(&name) {
            let _ = host.data_files().write(&p, &bytes);
        }
    }
    // 1.23.1: "no mod on this server" only once the server never answered (or refused the
    // channel). 1.23.0 trusted `has_channel`, which reads false for this mod's typed channel
    // on servers that do have it: the hello was never sent and the server's music never came.
    let gave_up = c.hellos >= 6 && c.hello_at.is_some_and(|t| now.saturating_sub(t) > 5000);
    ABSENT.store(!c.active && !c.local && (c.absent || gave_up), Ordering::Relaxed);
    // Ask the server for its list, a few times (it may not have the mod).
    if !c.active && !c.absent && !c.local && c.hellos < 6 && c.hello_at.is_none_or(|t| now.saturating_sub(t) > 5000) {
        c.hello_at = Some(now);
        match encode_payload(&Up { kind: 0, a: 0, b: 0 }, PAYLOAD_DECODE_BUDGET) {
            Ok(body) => match host.queue_payload_to_server(&up_id(), PayloadBytes(body)) {
                Ok(_) => c.hellos += 1,
                Err(PayloadSendError::UnsupportedPeer(_)) | Err(PayloadSendError::UnknownPayload(_)) => c.absent = true,
                Err(_) => {}
            },
            Err(_) => c.absent = true,
        }
    }
    if let Some(who) = c.stopped.take() {
        c.status = None;
        return Action::Stop(who);
    }
    if std::mem::take(&mut c.pause_pending) {
        c.status = None;
        return Action::Pause;
    }
    let Some(want) = c.want.as_mut() else {
        c.status = None;
        return Action::Nothing;
    };
    if want.seen == 0 {
        want.seen = now.max(1);
    }
    let want = want.clone();
    if want.paused {
        c.status = None;
        return Action::Nothing;
    }
    // 1.24.0: a song on one's own waits a moment for its lyrics (asked when it was picked).
    if c.solo && want.lrc_wait && now.saturating_sub(want.seen) < 2_000 && playing != Some(BASE + want.id) {
        return Action::Nothing;
    }
    if want.preparing && playing.is_some_and(|p| p != BASE + want.id) {
        // The server moved on and waits for everyone: the old song stops here, quietly.
        return Action::Pause;
    }
    if c.refused == Some(want.id) {
        // The mixer refused this song's PCM: don't submit it again on every tick.
        return Action::Nothing;
    }
    if playing == Some(BASE + want.id) {
        // Same song and its SoundRef has already been submitted. While the mixer is
        // still Waiting, there is no meaningful local playback position yet: do not
        // treat that as 0 ms and enqueue/restart the PCM clip on every client tick.
        let Some(local_ms) = playing_ms else {
            c.status = None;
            return Action::Nothing;
        };
        let target_ms = want.pos + now.saturating_sub(want.seen) as i64;
        let drift = (target_ms - local_ms).abs();
        if drift <= SYNC_TOLERANCE_MS {
            c.status = None;
            return Action::Nothing;
        }
        // Only a substantial drift falls through to the cached PCM below and restarts
        // at the authoritative position. The tolerance avoids audible resets from jitter.
    }
    let Some(mut entry) = c.list.iter().find(|e| e.id == want.id).cloned() else { return Action::Nothing };
    let same = |r: &Ready| r.id == want.id && r.len == entry.len && r.modified == entry.modified;
    let ready = c.ready.iter().chain(c.recent_ready.iter()).find(|r| same(r)).cloned();
    let Some(ready) = ready else {
        // 1b. An MP3 that just arrived is measured (length and jump table), a slice per tick.
        if let Some(scan) = c.scan.as_mut().filter(|s| s.id == want.id) {
            if !scan.step() {
                let pct = (scan.pos as u64 * 100 / scan.bytes.len().max(1) as u64).min(99);
                c.status = Some(tr!("musica.ui.server_prepare", entry.name.clone(), pct.to_string()).to_string());
                return Action::Nothing;
            }
            let Some(scan) = c.scan.take() else { return Action::Nothing };
            if scan.frames == 0 || scan.index.is_empty() {
                give_up(c, host, want.id, tr!("musica.ui.server_bad_file", entry.name.clone()).to_string());
                return Action::Nothing;
            }
            let ms = (scan.frames * 1000 / scan.rate.max(1) as u64) as i64;
            report_length(c, host, want.id, ms);
            store_ready(c, Ready { id: want.id, len: entry.len, modified: entry.modified, ms, bytes: scan.bytes, rate: scan.rate, index: Arc::new(scan.index) });
            return Action::Nothing;
        }
        if entry.len == 0 {
            give_up(c, host, want.id, tr!("musica.ui.server_bad_file", entry.name.clone()).to_string());
            return Action::Nothing;
        }
        if entry.len > MAX_SONG_BYTES {
            // Horizon reads files of up to 64 MB: say so once, and don't hold the others.
            let mb = format!("{:.1}", entry.len as f64 / 1_048_576.0);
            give_up(c, host, want.id, tr!("musica.ui.server_too_big", entry.name.clone(), mb).to_string());
            return Action::Nothing;
        }
        // 1. The song's bytes: from the local cache, else piece by piece from the server.
        let version = (want.id, entry.len, entry.modified);
        if c.piece_version != Some(version) || c.piece_of != Some(want.id) {
            c.piece_of = Some(want.id);
            c.piece_version = Some(version);
            c.piece_name = entry.name.clone();
            c.scan = None;
            c.restart_download(entry.len.div_ceil(PIECE as u64) as usize);
            // Reserve the advertised size once; pieces are then appended without reallocating.
            if c.download.try_reserve_exact(entry.len as usize).is_err() {
                give_up(c, host, want.id, tr!("musica.ui.server_bad_file", entry.name.clone()).to_string());
                return Action::Nothing;
            }
            c.cache_lookup_failed = false;
        }
        // A few cached pieces per tick, within the tick's time budget. The first missing
        // or damaged piece switches the rest of this transfer to the server.
        if !c.cache_lookup_failed && c.download_next < c.download_total {
            let mut read = 0;
            while read < CACHE_READS_PER_TICK
                && c.download_next < c.download_total
                && host.millis().saturating_sub(now) < TICK_BUDGET_MS
            {
                let index = c.download_next;
                let cached = ConfigPath::new(&cache_piece_name(&entry.name, version, index)).ok().and_then(|p| host.data_files().read(&p).ok());
                match cached {
                    Some(bytes) if Some(bytes.len()) == c.piece_len(index) => {
                        c.download.extend_from_slice(&bytes);
                        c.download_next += 1;
                        read += 1;
                    }
                    _ => {
                        c.cache_lookup_failed = true;
                        break;
                    }
                }
            }
            if read > 0 && c.download_next < c.download_total {
                c.status = Some(tr!("musica.ui.server_cache", entry.name.clone(), (c.download_next * 100 / c.download_total.max(1)).to_string()).to_string());
                return Action::Nothing;
            }
        }
        let mut done = c.download_total > 0 && c.download_next >= c.download_total;
        if done && c.download.len() as u64 != entry.len {
            // A partial/corrupt or changed transfer: start over cleanly, from the server.
            c.restart_download(entry.len.div_ceil(PIECE as u64) as usize);
            c.cache_lookup_failed = true;
            done = false;
        }
        if !done {
            // Keep up to WINDOW pieces on their way; one lost or slow is asked for again.
            c.inflight.retain(|_, at| now.saturating_sub(*at) <= PIECE_TIMEOUT_MS);
            let limit = (c.download_next + 2 * WINDOW).min(c.download_total);
            let mut index = c.download_next;
            while c.inflight.len() < WINDOW && index < limit {
                if !c.inflight.contains_key(&index) && !c.parked.contains_key(&index) {
                    if !send(host, Up { kind: 5, a: want.id as i64, b: index as i64 }) {
                        break;
                    }
                    c.inflight.insert(index, now);
                }
                index += 1;
            }
            let pct = if c.download_total == 0 { 0 } else { (c.download_next * 100 / c.download_total).min(99) };
            c.status = Some(tr!("musica.ui.server_download", entry.name.clone(), pct.to_string()).to_string());
            return Action::Nothing;
        }
        // Taking the assembled buffer is O(1): no copy of the whole song inside a hook.
        let bytes = Arc::new(std::mem::take(&mut c.download));
        c.restart_download(0);
        c.piece_of = None;
        match Source::open(bytes.clone(), 0) {
            Some((_, rate, channels)) if (1..=8).contains(&channels) && (8_000..=192_000).contains(&rate) => {
                if is_ogg(&bytes) {
                    let ms = ogg_length_ms(&bytes).unwrap_or(0);
                    if ms > 0 {
                        report_length(c, host, want.id, ms);
                    }
                    store_ready(c, Ready { id: want.id, len: entry.len, modified: entry.modified, ms, bytes, rate, index: Arc::new(Vec::new()) });
                } else {
                    let pos = mp3_audio_start(&bytes);
                    c.scan = Some(Mp3Scan { id: want.id, bytes, pos, frames: 0, rate, index: Vec::new(), count: 0, first: true });
                }
                c.status = Some(tr!("musica.ui.server_prepare", entry.name.clone(), "0".to_string()).to_string());
            }
            _ => give_up(c, host, want.id, tr!("musica.ui.server_bad_file", entry.name.clone()).to_string()),
        }
        return Action::Nothing;
    };
    // A song kept in memory can outlive a server restart: give the server its length again.
    if entry.ms <= 0 && ready.ms > 0 {
        entry.ms = ready.ms;
        report_length(c, host, want.id, ready.ms);
    }
    // 2. A decoder placed where the song is, a couple of seconds decoded ahead. 1.21.0: the
    // song is never decoded whole, so an hour-long one starts as fast as a short one.
    let target_ms = if want.preparing { 0 } else { want.pos + now.saturating_sub(want.seen) as i64 };
    if entry.ms > 0 && target_ms >= entry.ms - 300 {
        // Its end: nothing left to start here, the server moves on.
        c.priming = None;
        c.status = None;
        return Action::Nothing;
    }
    let rate = ready.rate as usize;
    let at = (target_ms.max(0) as u64 * rate as u64 / 1000) as usize;
    let fresh = c.priming.as_ref().is_none_or(|f| {
        f.id != want.id || f.start.is_some_and(|s| s > at) || f.end().is_some_and(|e| e + rate * 4 < at)
    });
    if fresh {
        match Feed::open(&ready, at) {
            Some(f) => c.priming = Some(f),
            None => {
                give_up(c, host, want.id, tr!("musica.ui.server_bad_file", entry.name.clone()).to_string());
                return Action::Nothing;
            }
        }
    }
    let Some(f) = c.priming.as_mut() else { return Action::Nothing };
    f.fill(at + rate * 2, DECODE_PACKETS_PER_TICK);
    let primed = f.covers(at, rate * 3 / 2);
    if want.preparing {
        // Ready here: say so once and wait, so the song starts from 0 for everyone.
        if primed && !c.solo && c.ready_sent != Some(want.id) && send(host, Up { kind: 8, a: want.id as i64, b: 0 }) {
            c.ready_sent = Some(want.id);
        }
        c.status = Some(tr!("musica.ui.server_waiting", entry.name.clone()).to_string());
        return Action::Nothing;
    }
    if !primed {
        if f.done && f.end().is_none_or(|e| e <= at) {
            c.priming = None;
            c.status = None;
            return Action::Nothing;
        }
        if playing != Some(BASE + want.id) {
            c.status = Some(tr!("musica.ui.server_prepare", entry.name.clone(), "99".to_string()).to_string());
        }
        return Action::Nothing;
    }
    // 3. Play, from where the song is now on the server.
    let Some(feed) = c.priming.take() else { return Action::Nothing };
    c.status = None;
    let lyrics = {
        let l = parse_lrc(&String::from_utf8_lossy(&want.lrc));
        (!l.lines.is_empty()).then_some(l)
    };
    let song = Song { slot: BASE + want.id, name: entry.name.clone(), lyrics, duration: (entry.ms > 0).then_some(entry.ms), ..Default::default() };
    Action::Play { song, feed, from_ms: target_ms, who: want.who }
}

/// 1.21.0: this song can't be played here. Said once; and the server is told it is "ready"
/// so the others don't wait 45 s for this player. The menu stays usable meanwhile.
fn give_up(c: &mut Client, host: &dyn ClientHost, id: u32, text: String) {
    c.refused = Some(id);
    c.status = None;
    c.priming = None;
    c.scan = None;
    c.notices.push(text);
    if !c.solo {
        let _ = send(host, Up { kind: 8, a: id as i64, b: 0 });
    }
}

/// The song's real length, for the menu here and for the server (so it ends on time).
fn report_length(c: &mut Client, host: &dyn ClientHost, id: u32, ms: i64) {
    if ms <= 0 {
        return;
    }
    let known = c.list.iter().find(|e| e.id == id).map_or(0, |e| e.ms);
    if (known - ms).abs() > 1_000 {
        if let Some(e) = c.list.iter_mut().find(|e| e.id == id) {
            e.ms = ms;
        }
        let _ = send(host, Up { kind: 7, a: id as i64, b: ms });
    }
}

/// Keeps a song ready in memory (as it came), forgetting the oldest ones past the cap.
fn store_ready(c: &mut Client, r: Ready) {
    if let Some(old) = c.ready.take().filter(|old| old.id != r.id) {
        c.recent_ready.retain(|x| x.id != old.id);
        c.recent_ready.insert(0, old);
    }
    c.recent_ready.retain(|x| x.id != r.id);
    let mut total = r.bytes.len() + c.recent_ready.iter().map(|x| x.bytes.len()).sum::<usize>();
    while total > READY_CACHE_BYTES && !c.recent_ready.is_empty() {
        if let Some(old) = c.recent_ready.pop() {
            total = total.saturating_sub(old.bytes.len());
        }
    }
    c.ready = Some(r);
}

/// 1.22.0: how much music is kept in the game's mixer ahead of what is heard (ms).
const STREAM_AHEAD_MS: u32 = 1_200;
/// What the mixer gathers before it starts (or starts again after running dry), ms.
const STREAM_PREBUFFER_MS: u32 = 250;
/// How much the volume moves each tick (a quick fade, no clicks).
const STREAM_VOLUME_STEP: f32 = 0.08;

/// What a server song's stream did this tick.
pub enum Pump {
    /// It plays, or waits for the decoder or the mixer.
    Going,
    /// The song is over: everything was heard.
    Ended,
    /// The game's mixer won't take it (no audio output, or too many streams).
    Failed,
}

/// A server song played through one continuous audio stream of the game's mixer.
///
/// 1.22.0: Horizon (Nightly 2026-12-20) lets a mod push PCM into the mixer as it plays
/// (`open_audio_stream`). The song used to be handed over as 3 to 30 second clips stitched
/// end to end; now it is one stream fed a little at a time by the decoder (`Feed`), so there
/// are no seams, no large copies in a hook and no length limit. What is heard is known
/// exactly (pushed minus buffered), which keeps the lyrics and the server's clock together.
pub struct Stream {
    feed: Feed,
    out: Option<AudioStreamRef>,
    /// Next frame to hand to the mixer.
    pushed: usize,
    /// The volume the stream has now (it glides toward the one asked for).
    vol: f32,
    /// Frame heard at `heard_at` (`host.millis()`), and whether it was playing then.
    heard: usize,
    heard_at: u64,
    playing: bool,
    /// Ticks the mixer refused to open a stream in a row.
    fails: u32,
    /// Ticks spent buffering after the whole song was handed over.
    tail: u32,
    /// 1.23.0: where it is heard from (everywhere, or the jukebox).
    place: StreamPlacement,
    ticks: u32,
}

impl Stream {
    fn rate(&self) -> usize {
        (self.feed.rate as usize).max(1)
    }

    fn open(host: &dyn ClientHost, feed: &Feed, vol: f32, place: StreamPlacement) -> Option<AudioStreamRef> {
        let spec = StreamSpec::new(feed.rate, feed.out_ch, SoundSource::Records)
            .with_placement(place)
            .with_volume(vol.clamp(0.0, StreamSpec::MAX_VOLUME))
            .with_prebuffer_ms(STREAM_PREBUFFER_MS);
        host.open_audio_stream(&spec).ok()
    }

    /// Starts the song at `from_ms`.
    pub fn start(host: &dyn ClientHost, mut feed: Feed, from_ms: i64, volume: f32) -> Option<Stream> {
        let rate = feed.rate as u64;
        let from = ((from_ms.max(0) as u64).saturating_mul(rate) / 1000) as usize;
        let from = from.max(feed.start?);
        feed.trim(from);
        let place = wanted_place(host);
        let out = Self::open(host, &feed, volume, place)?;
        let mut s = Stream { feed, out: Some(out), pushed: from, vol: volume, heard: from, heard_at: host.millis(), playing: false, fails: 0, tail: 0, place, ticks: 0 };
        s.push_ahead();
        Some(s)
    }

    /// Whether the music is being heard (not still gathering its first moments).
    pub fn playing(&self) -> bool {
        self.playing
    }

    /// Where the song is (ms), as heard, at `now` (`host.millis()`).
    pub fn ms(&self, now: u64) -> i64 {
        let base = (self.heard as u64).saturating_mul(1000) / self.rate() as u64;
        let since = if self.playing { now.saturating_sub(self.heard_at).min(100) } else { 0 };
        (base + since) as i64
    }

    fn push_ahead(&mut self) {
        let Some(out) = self.out.as_ref() else { return };
        let rate = self.rate();
        for _ in 0..8 {
            if out.buffered_ms() >= STREAM_AHEAD_MS {
                break;
            }
            let Some(end) = self.feed.end() else { break };
            if self.pushed >= end {
                break;
            }
            let to = end.min(self.pushed + rate / 4);
            let n = out.push(self.feed.slice(self.pushed, to)) as usize;
            if n == 0 {
                break;
            }
            self.pushed += n;
        }
    }

    /// Each tick while the song plays. `volume` is the one it should have now (the menus,
    /// the mute and the volume setting already counted).
    pub fn pump(&mut self, host: &dyn ClientHost, volume: f32, now: u64) -> Pump {
        let rate = self.rate();
        // Keep decoding ahead of what the mixer holds: quick when behind, a few packets a
        // tick otherwise (the music needs about two per tick).
        let want = self.pushed + rate * 3;
        let behind = self.feed.end().map_or(want, |e| want.saturating_sub(e));
        self.feed.fill(want, if behind > rate * 2 { DECODE_PACKETS_PER_TICK / 2 } else { 12 });
        if self.feed.done && !self.feed.told {
            self.feed.told = true;
            if let Some(e) = self.feed.end() {
                let ms = (e as u64 * 1000 / rate as u64) as i64;
                if let Some(mut g) = try_lock(&CLIENT) {
                    if let Some(c) = g.as_mut() {
                        report_length(c, host, self.feed.id, ms);
                    }
                }
            }
        }
        // The game paused (single player): the stream stops where it is heard and starts
        // again from there, so nothing is lost or skipped.
        if host.is_paused() {
            if let Some(out) = self.out.take() {
                out.stop();
                self.pushed = self.heard;
                self.playing = false;
            }
            return Pump::Going;
        }
        // The mixer let it go (F3+T reloads the sound engine, or the output device changed):
        // open it again at the spot last heard. No jump ahead, no repeat.
        if self.out.as_ref().is_some_and(|o| o.state() == AudioStreamState::Stopped) {
            self.out = None;
            self.pushed = self.heard;
            self.playing = false;
        }
        if self.out.is_none() {
            self.place = wanted_place(host);
            match Self::open(host, &self.feed, self.vol, self.place) {
                Some(o) => {
                    self.out = Some(o);
                    self.fails = 0;
                }
                None => {
                    self.fails += 1;
                    return if self.fails > 100 { Pump::Failed } else { Pump::Going };
                }
            }
        }
        // 1.23.0: the jukebox was put, moved or taken away (or the player changed dimension).
        self.ticks = self.ticks.wrapping_add(1);
        if self.ticks % 10 == 0 {
            let place = wanted_place(host);
            if place != self.place {
                if let Some(o) = self.out.as_ref() {
                    if o.set_placement(place) {
                        self.place = place;
                    }
                }
            }
        }
        // Volume: glide to the one asked for.
        let target = volume.clamp(0.0, StreamSpec::MAX_VOLUME);
        if (target - self.vol).abs() > 0.0005 {
            let step = (target - self.vol).clamp(-STREAM_VOLUME_STEP, STREAM_VOLUME_STEP);
            self.vol = if (target - self.vol).abs() <= STREAM_VOLUME_STEP { target } else { self.vol + step };
            if let Some(o) = self.out.as_ref() {
                o.set_volume(self.vol);
            }
        }
        // The decoder is a little behind: hand over what there is.
        self.push_ahead();
        let Some(out) = self.out.as_ref() else { return Pump::Going };
        let buffered = out.buffered_ms() as usize;
        let state = out.state();
        self.heard = self.pushed.saturating_sub(buffered * rate / 1000);
        self.heard_at = now;
        self.playing = state == AudioStreamState::Playing;
        // What was heard a second ago won't be needed again.
        self.feed.trim(self.heard.saturating_sub(rate));
        let all_in = self.feed.done && self.feed.end().is_none_or(|e| self.pushed >= e);
        if all_in {
            if buffered == 0 {
                return Pump::Ended;
            }
            // A last sliver shorter than the prebuffer may never start: don't wait forever.
            if state == AudioStreamState::Buffering {
                self.tail += 1;
                if self.tail > 30 {
                    return Pump::Ended;
                }
            }
        }
        Pump::Going
    }

    /// Stops the stream for good.
    pub fn stop(&mut self) {
        if let Some(o) = self.out.take() {
            o.stop();
        }
        self.playing = false;
    }

    /// The volume it has now (for a fade out).
    pub fn volume(&self) -> f32 {
        self.vol
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_round_trip() {
        let d = Down { kind: 3, a: 7, b: 2, c: 9, text: b"hola".to_vec(), data: vec![0u8; PIECE] };
        let body = encode_payload(&d, PAYLOAD_DECODE_BUDGET).unwrap();
        assert!(body.len() < 1_048_576);
        let back: Down = decode_payload(&body).unwrap();
        assert_eq!(back, d);
        let u = Up { kind: 5, a: 3, b: 1 };
        let body = encode_payload(&u, PAYLOAD_DECODE_BUDGET).unwrap();
        assert_eq!(decode_payload::<Up>(&body).unwrap(), u);
    }
}

#[cfg(test)]
mod ogg_tests {
    #[test]
    fn real_ogg_length_and_decode() {
        let Ok(bytes) = std::fs::read("/tmp/t.ogg") else { return };
        let ms = super::ogg_length_ms(&bytes).unwrap();
        assert!((6900..7100).contains(&ms), "{ms}");
        let mut r = lewton::inside_ogg::OggStreamReader::new(std::io::Cursor::new(bytes)).unwrap();
        let mut n = 0;
        while let Ok(Some(p)) = r.read_dec_packet_itl() { n += p.len(); }
        assert!(n > 600_000, "{n}");
    }
}

#[cfg(test)]
mod piece_tests {
    use super::*;

    fn client(len: u64) -> Client {
        let mut c = Client::default();
        c.piece_of = Some(1);
        c.piece_version = Some((1, len, 0));
        c.restart_download(len.div_ceil(PIECE as u64) as usize);
        c
    }

    #[test]
    fn pieces_join_in_order_whatever_order_they_come() {
        let len = (PIECE * 2 + 10) as u64;
        let mut c = client(len);
        c.take_piece(1, 2, 3, vec![3; 10]);
        c.take_piece(1, 1, 3, vec![2; PIECE]);
        assert_eq!(c.download_next, 0);
        c.take_piece(1, 0, 3, vec![1; PIECE]);
        assert_eq!(c.download_next, 3);
        assert_eq!(c.download.len() as u64, len);
        assert_eq!(c.download[0], 1);
        assert_eq!(c.download[PIECE], 2);
        assert_eq!(c.download[2 * PIECE], 3);
        assert_eq!(c.cache_writes.len(), 3);
        assert!(c.parked.is_empty());
    }

    #[test]
    fn wrong_sizes_and_duplicates_are_dropped() {
        let mut c = client((PIECE + 5) as u64);
        c.take_piece(1, 1, 2, vec![0; 4]);
        assert!(c.parked.is_empty());
        c.take_piece(1, 0, 2, vec![0; PIECE]);
        c.take_piece(1, 0, 2, vec![0; PIECE]);
        assert_eq!(c.download.len(), PIECE);
        c.take_piece(9, 1, 2, vec![0; 5]);
        assert_eq!(c.download_next, 1);
    }
}

#[cfg(test)]
mod queue_tests {
    use super::*;

    #[test]
    fn queue_takes_turns() {
        let mut s = Server::default();
        for id in 1..=3 {
            s.enqueue(id, "ana");
        }
        assert_eq!(s.enqueue(10, "beto"), 2);
        assert_eq!(s.enqueue(11, "beto"), 4);
        s.enqueue(20, "caro");
        let order: Vec<u32> = s.queue.iter().map(|(id, _)| *id).collect();
        assert_eq!(order, vec![1, 10, 20, 2, 11, 3]);
    }
}
