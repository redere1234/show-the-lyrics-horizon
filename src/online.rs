//! File bridge to the explicitly launched, visible YouTube companion.
use super::*;

const REQUEST: &str = "youtube-request.txt";
const STATE: &str = "youtube-state.txt";
const STAGED_URL: &str = "youtube-paste.txt";
/// Below the server songs' numbers (servidor::BASE), so server logic never mistakes it for one.
const SLOT: u32 = servidor::BASE - 1;

pub(super) struct Session {
    key: String,
    video: String,
    sequence: u64,
    seen: u64,
    lrc: String,
}

impl Session {
    pub(super) fn offset_name(&self) -> String { format!("youtube:{}", self.video) }
}

fn video_id(url: &str) -> Option<&str> {
    let (scheme, address) = url.trim().split_once("://")?;
    if scheme != "https" && scheme != "http" { return None; }
    let (host, rest) = address.split_once('/')?;
    let id = match host.to_ascii_lowercase().as_str() {
        "youtu.be" => rest.split(['?', '#']).next()?,
        "youtube.com" | "www.youtube.com" | "m.youtube.com" | "music.youtube.com" => {
            let (path, query) = rest.split_once('?')?;
            if path != "watch" { return None; }
            query.split('#').next()?.split('&').find_map(|pair| pair.strip_prefix("v="))?
        }
        _ => return None,
    };
    (id.len() == 11 && id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')).then_some(id)
}

/// The companion stores only a validated URL that the user explicitly submitted.
pub(super) fn staged_url(host: &dyn ClientHost) -> Option<String> {
    let path = ConfigPath::new(STAGED_URL).ok()?;
    if host.data_files().stat(&path).ok()??.len > 512 { return None; }
    let bytes = host.data_files().read(&path).ok()?;
    let url = std::str::from_utf8(&bytes).ok()?.trim();
    video_id(url)?;
    Some(url.to_owned())
}

fn write_request(host: &dyn ClientHost, key: &str, video: &str) -> bool {
    let request = format!("1\t{key}\t{video}\n");
    ConfigPath::new(REQUEST).and_then(|p| host.data_files().write(&p, request.as_bytes())).is_ok()
}

impl Player {
    pub(super) fn start_online(&mut self, host: &dyn ClientHost, url: &str) {
        // Server music is shared: a personal video would fight it.
        if servidor::active() {
            self.toast(tr!("musica.ui.youtube_server"));
            return;
        }
        let url = if url.contains("://") { url.trim().to_owned() } else { format!("https://{}", url.trim()) };
        let Some(video) = video_id(&url) else {
            self.toast(tr!("musica.ui.youtube_invalid"));
            return;
        };
        self.stop(host);
        self.online_counter += 1;
        let now = host.millis();
        let key = format!("{now}-{}", self.online_counter);
        if !write_request(host, &key, video) {
            self.toast(tr!("musica.ui.youtube_unavailable"));
            return;
        }
        self.online = Some(Session { key, video: video.into(), sequence: 0, seen: now, lrc: String::new() });
        self.song_offset.remove(&SLOT);
        self.ensure_offsets(host);
        self.now = Some(Playing { song: Song { slot: SLOT, name: format!("YouTube {video}"), ..Default::default() }, online_ms: Some(0), ..Default::default() });
        self.toast(tr!("musica.ui.youtube_start"));
    }

    pub(super) fn stop_online(&mut self, host: &dyn ClientHost) {
        if self.online.take().is_some() {
            write_request(host, "stop", "-");
            self.online_stopped_at = Some(host.millis());
            self.now = None;
            self.song_offset.remove(&SLOT);
        }
    }

    pub(super) fn poll_online(&mut self, host: &dyn ClientHost) {
        if self.tick % 4 != 0 { return; }
        let Some(session) = self.online.as_mut() else { return };
        let now = host.millis();
        if self.tick % 20 == 0 { write_request(host, &session.key, &session.video); }
        let data = ConfigPath::new(STATE).and_then(|p| host.data_files().read(&p));
        let Some(p) = self.now.as_mut() else { return };
        if let Ok(bytes) = data && bytes.len() <= 256 * 1024 {
            if let Ok(text) = std::str::from_utf8(&bytes) && let Some((header, lrc)) = text.split_once('\n') {
                let mut fields = header.split('\t');
                if let (Some("1"), Some(key), Some(seq), Some(position), Some(duration), Some(state), Some(title)) =
                    (fields.next(), fields.next(), fields.next(), fields.next(), fields.next(), fields.next(), fields.next())
                    && key == session.key
                    && let (Ok(seq), Ok(position), Ok(duration)) = (seq.parse::<u64>(), position.parse::<i64>(), duration.parse::<i64>())
                    && seq > session.sequence && position >= 0 && duration >= 0
                {
                    session.sequence = seq;
                    session.seen = now;
                    let previous = p.online_ms.unwrap_or(0);
                    if position < previous || position.abs_diff(previous) > 1800 || session.lrc != lrc {
                        self.floating.clear();
                        self.placed = None;
                    }
                    p.online_ms = Some(position);
                    p.start = Some(now);
                    p.pause_at = (state != "playing").then_some(now);
                    if state == "ended" {
                        self.floating.clear();
                    }
                    p.song.duration = (duration > 0).then_some(duration);
                    p.song.name = title.chars().take(120).collect();
                    if session.lrc != lrc {
                        let offset_name = session.offset_name();
                        let lyrics = parse_lrc(lrc);
                        let offset = lyrics.offset;
                        if let Some(delta) = saved_delta(&self.saved_offsets, &offset_name, offset) {
                            self.song_offset.insert(SLOT, delta);
                        }
                        session.lrc = lrc.to_owned();
                        p.song.lyrics = (!lyrics.lines.is_empty()).then_some(lyrics);
                    }
                    return;
                }
            }
        }
        if now.saturating_sub(session.seen) > 2500 {
            p.pause_at = Some(now);
            p.song.name = tr!("musica.ui.youtube_disconnected").into();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn accepts_only_video_links() {
        for url in ["https://youtu.be/abcdefghijk", "https://www.youtube.com/watch?v=abcdefghijk&list=PLx", "https://music.youtube.com/watch?v=abcdefghijk", "https://m.youtube.com/watch?v=abcdefghijk"] {
            assert_eq!(video_id(url), Some("abcdefghijk"));
        }
        for url in ["https://youtube.com.evil/watch?v=abcdefghijk", "https://youtube.com/playlist?list=PL", "https://youtu.be/abc", "https://youtube.com@evil/watch?v=abcdefghijk"] {
            assert_eq!(video_id(url), None);
        }
    }
}
