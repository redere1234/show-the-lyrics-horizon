//! 1.16.0: the mod's text follows the game's language, with English as the default.
//!
//! Every line the player reads lives in `assets/musica/lang/*.json` under a `musica.*` key.
//! [`sync`] (called each client tick) asks the game for each key in the selected language when
//! that language changes, and once a minute in case a resource pack changed a line; [`tr!`]
//! reads the answers, falling back to the English file built into the mod (so English is what
//! shows before the game answers, in tests, and for a language the mod has no file for).

use std::collections::HashMap;
use std::sync::Mutex;

use mod_api::ClientHost;

/// The English lines, built into the mod: the fallback for any key the game does not give.
pub const EN_US: &str = include_str!("../assets/musica/lang/en_us.json");

/// How often (client ticks) the language is checked again.
const RECHECK_TICKS: u32 = 20;
/// How often (client ticks) every line is asked again, for a resource pack reload.
const REFILL_TICKS: u32 = 1200;

struct State {
    /// The English lines (`musica.*` keys only), leaked once.
    en: HashMap<&'static str, &'static str>,
    /// The selected language's lines, as the game gave them.
    cur: HashMap<&'static str, &'static str>,
    /// The language `cur` was filled for.
    lang: Option<String>,
    /// Translation keys still waiting to be queried. Processing is incremental so
    /// the first client tick never performs hundreds of host calls at once.
    pending: Vec<&'static str>,
    ticks: u32,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let s = g.get_or_insert_with(|| State {
        en: parse_lang(EN_US).into_iter().filter(|(k, _)| k.starts_with("musica.")).map(|(k, v)| (leak(k), leak(v))).collect(),
        cur: HashMap::new(),
        lang: None,
        pending: Vec::new(),
        ticks: 0,
    });
    f(s)
}

fn leak(s: String) -> &'static str {
    Box::leak(s.into_boxed_str())
}

/// Refills the lines when the player's language changed (checked every second), and every
/// minute in case a resource pack changed them. Returns true when the language changed.
pub fn sync(host: &dyn ClientHost) -> bool {
    // Keep each hook invocation comfortably below Horizon's epoch budget.
    const BATCH: usize = 12;
    let due = with(|s| {
        s.ticks = s.ticks.wrapping_add(1);
        !s.pending.is_empty() || s.lang.is_none() || s.ticks % RECHECK_TICKS == 0
    });
    if !due {
        return false;
    }

    let Some(lang) = host.client_session().client_language() else { return false };
    let (changed, refill, keys) = with(|s| {
        let changed = s.lang.as_deref() != Some(lang.as_str());
        let refill = changed || s.ticks % REFILL_TICKS == 0;
        if refill && s.pending.is_empty() {
            s.pending = s.en.keys().copied().collect();
            if changed {
                s.cur.clear();
            }
            s.lang = Some(lang.clone());
        }
        let n = s.pending.len().min(BATCH);
        let keys = s.pending.drain(..n).collect::<Vec<_>>();
        (changed, refill, keys)
    });
    if !refill && keys.is_empty() {
        return false;
    }
    let got: Vec<(&'static str, String)> = keys
        .into_iter()
        .filter_map(|k| host.translate(k).filter(|v| v != k).map(|v| (k, v)))
        .collect();
    with(|s| {
        for (k, v) in got {
            if s.cur.get(k).is_none_or(|old| *old != v) {
                s.cur.insert(k, leak(v));
            }
        }
    });
    changed
}

/// The line of `key` in the player's language (English until the game answers; the key itself
/// for a key no file has).
pub fn get(key: &str) -> &'static str {
    with(|s| match s.cur.get(key).or_else(|| s.en.get(key)) {
        Some(v) => *v,
        None => {
            // Leaked once: a missing key is shown as itself, and found here next time.
            let k = leak(key.to_string());
            s.en.insert(k, k);
            k
        }
    })
}

/// The line of `key` with its `%s` / `%1$s` filled from `args`.
pub fn fmt(key: &str, args: &[String]) -> String {
    format_line(get(key), args)
}

/// Fills a line's `%s`, `%N$s` and `%%`, as the game's translatable text does.
pub fn format_line(line: &str, args: &[String]) -> String {
    let mut out = String::with_capacity(line.len() + 16);
    let mut next = 0usize;
    let mut it = line.char_indices().peekable();
    while let Some((i, c)) = it.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        let rest = &line[i + 1..];
        if rest.starts_with('%') {
            out.push('%');
            it.next();
        } else if rest.starts_with('s') || rest.starts_with('d') {
            out.push_str(args.get(next).map_or("", String::as_str));
            next += 1;
            it.next();
        } else {
            let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
            let after = &rest[digits.len()..];
            if !digits.is_empty() && (after.starts_with("$s") || after.starts_with("$d")) {
                let n: usize = digits.parse().unwrap_or(0);
                out.push_str(args.get(n.wrapping_sub(1)).map_or("", String::as_str));
                for _ in 0..digits.len() + 2 {
                    it.next();
                }
            } else {
                out.push('%');
            }
        }
    }
    out
}

/// A flat `"key": "value"` JSON object, as the lang files are.
pub fn parse_lang(src: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let b: Vec<char> = src.chars().collect();
    let mut i = 0;
    let mut strings: Vec<String> = Vec::new();
    while i < b.len() {
        if b[i] != '"' {
            i += 1;
            continue;
        }
        i += 1;
        let mut s = String::new();
        while i < b.len() && b[i] != '"' {
            if b[i] == '\\' && i + 1 < b.len() {
                i += 1;
                match b[i] {
                    'n' => s.push('\n'),
                    't' => s.push('\t'),
                    'r' => s.push('\r'),
                    'b' => s.push('\u{8}'),
                    'f' => s.push('\u{c}'),
                    'u' => {
                        let hex: String = b[i + 1..(i + 5).min(b.len())].iter().collect();
                        let mut code = u32::from_str_radix(&hex, 16).unwrap_or(0xFFFD);
                        i += 4;
                        // A surrogate pair.
                        if (0xD800..0xDC00).contains(&code) && i + 6 < b.len() && b[i + 1] == '\\' && b[i + 2] == 'u' {
                            let lo: String = b[i + 3..i + 7].iter().collect();
                            if let Ok(lo) = u32::from_str_radix(&lo, 16) {
                                code = 0x10000 + ((code - 0xD800) << 10) + (lo.wrapping_sub(0xDC00) & 0x3FF);
                                i += 6;
                            }
                        }
                        s.push(char::from_u32(code).unwrap_or('\u{FFFD}'));
                    }
                    c => s.push(c),
                }
            } else {
                s.push(b[i]);
            }
            i += 1;
        }
        i += 1;
        strings.push(s);
        if strings.len() == 2 {
            let v = strings.pop().unwrap_or_default();
            let k = strings.pop().unwrap_or_default();
            out.push((k, v));
        }
    }
    out
}

/// A line of the mod in the player's language: `tr!(key)` is a `&'static str`, `tr!(key, a, b)`
/// a `String` with its `%s` filled.
macro_rules! tr {
    ($k:expr) => {
        $crate::lang::get($k)
    };
    ($k:expr, $($a:expr),+ $(,)?) => {
        $crate::lang::fmt($k, &[$(::std::string::ToString::to_string(&$a)),+])
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_like_the_game() {
        assert_eq!(format_line("%s / %s", &["1".into(), "2".into()]), "1 / 2");
        assert_eq!(format_line("%2$s: %1$s", &["a".into(), "b".into()]), "b: a");
        assert_eq!(format_line("100%% %s", &["x".into()]), "100% x");
    }

    #[test]
    fn english_by_default() {
        assert_eq!(tr!("musica.ui.tab.music"), "Music");
        assert_eq!(tr!("musica.ui.volume", 80), "Volume: 80%");
    }
}
