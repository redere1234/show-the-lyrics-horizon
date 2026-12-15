//! Your own playlists ("Mis listas"): what they hold, the file they are kept in, and the play
//! order they give. Nothing here touches the game, so it is all tested below.
//!
//! The file is `horizon-mod-data/musica/listas.txt`, plain text that can be edited by hand:
//!
//! ```text
//! # Show the Lyrics Horizon: tus listas de canciones
//! listas v1
//! activa=Para minar
//! lista=Para minar
//! 12=Artista - Título
//! 5=Otro artista - Otra
//! lista=Fiesta
//! 7=...
//! ```
//!
//! Each song is kept by its slot (the number of its `.ogg`) and its name, so a song still
//! comes back when the pack is renumbered (found by name) or renamed (found by number).

/// The file, in the mod's own data folder.
pub const FILE: &str = "listas.txt";
/// The newest version of the file this mod writes.
pub const VERSION: u32 = 1;
/// At most this many lists, songs in one list, and characters in a list's name.
pub const MAX_LISTS: usize = 50;
pub const MAX_SONGS: usize = 500;
pub const MAX_NAME: usize = 32;

/// A song in a list: its slot and the name it had when it was added.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub slot: u32,
    pub name: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Playlist {
    pub name: String,
    pub songs: Vec<Entry>,
}

/// Every list, and which one plays (None: all the songs, as before lists existed).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Playlists {
    pub lists: Vec<Playlist>,
    pub active: Option<usize>,
}

/// A name with no line breaks or control characters, single spaces, at most `MAX_NAME` long.
pub fn clean_name(s: &str) -> String {
    let s: String = s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    s.chars().take(MAX_NAME).collect::<String>().trim().to_string()
}

/// Two song names the same, whatever the case and the spaces around them.
fn same_name(a: &str, b: &str) -> bool {
    a.trim().to_lowercase() == b.trim().to_lowercase()
}

impl Playlists {
    /// Reads the file. Damaged lines are skipped; a song line before any `lista=` is dropped.
    pub fn parse(text: &str) -> Self {
        let mut out = Playlists::default();
        let mut active_name: Option<String> = None;
        for raw in text.lines() {
            let line = raw.trim().trim_start_matches('\u{feff}');
            if line.is_empty() || line.starts_with('#') || line.starts_with("listas v") {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else { continue };
            let (k, v) = (k.trim(), v.trim());
            if k.eq_ignore_ascii_case("lista") {
                if out.lists.len() >= MAX_LISTS {
                    break;
                }
                let name = clean_name(v);
                let name = if name.is_empty() { format!("Mi lista {}", out.lists.len() + 1) } else { name };
                let name = out.unique_name(&name);
                out.lists.push(Playlist { name, songs: Vec::new() });
            } else if k.eq_ignore_ascii_case("activa") {
                active_name = (!v.is_empty()).then(|| v.to_string());
            } else if let Ok(slot) = k.parse::<u32>() {
                if let Some(list) = out.lists.last_mut() {
                    if slot > 0 && list.songs.len() < MAX_SONGS {
                        list.songs.push(Entry { slot, name: v.to_string() });
                    }
                }
            }
        }
        out.active = active_name.and_then(|n| out.lists.iter().position(|l| l.name == clean_name(&n)));
        out
    }

    pub fn serialize(&self) -> String {
        let mut s = String::from("# Show the Lyrics Horizon: tus listas de canciones.\n");
        s.push_str("# lista=Nombre empieza una lista; cada canción es numero=nombre, como en nombres.txt.\n");
        s.push_str(&format!("listas v{VERSION}\n"));
        if let Some(l) = self.active.and_then(|i| self.lists.get(i)) {
            s.push_str(&format!("activa={}\n", l.name));
        }
        for l in &self.lists {
            s.push_str(&format!("lista={}\n", l.name));
            for e in &l.songs {
                let name: String = e.name.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
                s.push_str(&format!("{}={}\n", e.slot, name.trim()));
            }
        }
        s
    }

    /// `name`, or `name 2`, `name 3`… when a list already has it.
    pub fn unique_name(&self, name: &str) -> String {
        let taken = |n: &str| self.lists.iter().any(|l| same_name(&l.name, n));
        if !taken(name) {
            return name.to_string();
        }
        (2..)
            .map(|i| {
                let suffix = format!(" {i}");
                let room = MAX_NAME.saturating_sub(suffix.chars().count());
                format!("{}{suffix}", name.chars().take(room).collect::<String>().trim_end())
            })
            .find(|n| !taken(n))
            .unwrap_or_default()
    }

    /// A new empty list (an empty name becomes "Mi lista N"); its index, or None when full.
    pub fn create(&mut self, name: &str) -> Option<usize> {
        if self.lists.len() >= MAX_LISTS {
            return None;
        }
        let name = clean_name(name);
        let name = if name.is_empty() { format!("Mi lista {}", self.lists.len() + 1) } else { name };
        let name = self.unique_name(&name);
        self.lists.push(Playlist { name, songs: Vec::new() });
        Some(self.lists.len() - 1)
    }

    /// Renames list `i`; false when the name is empty or another list has it.
    pub fn rename(&mut self, i: usize, name: &str) -> bool {
        let name = clean_name(name);
        if name.is_empty() || i >= self.lists.len() {
            return false;
        }
        if self.lists.iter().enumerate().any(|(j, l)| j != i && same_name(&l.name, &name)) {
            return false;
        }
        self.lists[i].name = name;
        true
    }

    /// Deletes list `i`; the one playing moves with it, or goes back to all the songs.
    pub fn delete(&mut self, i: usize) -> bool {
        if i >= self.lists.len() {
            return false;
        }
        self.lists.remove(i);
        self.active = match self.active {
            Some(a) if a == i => None,
            Some(a) if a > i => Some(a - 1),
            a => a,
        };
        true
    }

    /// Where the song (`slot`, `name`) is in list `i`.
    pub fn position(&self, i: usize, slot: u32, name: &str) -> Option<usize> {
        self.lists.get(i)?.songs.iter().position(|e| e.slot == slot && same_name(&e.name, name))
    }

    /// Adds the song to the end of list `i`; false when it is there already or the list is full.
    pub fn add(&mut self, i: usize, slot: u32, name: &str) -> bool {
        if self.position(i, slot, name).is_some() {
            return false;
        }
        let Some(l) = self.lists.get_mut(i) else { return false };
        if l.songs.len() >= MAX_SONGS {
            return false;
        }
        l.songs.push(Entry { slot, name: name.trim().to_string() });
        true
    }

    /// Takes the song at `pos` out of list `i`.
    pub fn remove(&mut self, i: usize, pos: usize) -> bool {
        match self.lists.get_mut(i) {
            Some(l) if pos < l.songs.len() => {
                l.songs.remove(pos);
                true
            }
            _ => false,
        }
    }

    /// Moves the song at `pos` one place up (-1) or down (+1); its new place.
    pub fn move_song(&mut self, i: usize, pos: usize, by: i64) -> Option<usize> {
        let l = self.lists.get_mut(i)?;
        let to = pos as i64 + by;
        if pos >= l.songs.len() || to < 0 || to as usize >= l.songs.len() {
            return None;
        }
        l.songs.swap(pos, to as usize);
        Some(to as usize)
    }
}

/// Which slot each song of `list` is now, from the songs the pack has (`library`: slot and
/// name), or None when it is gone. Same slot and name first, then the same name anywhere (the
/// pack was renumbered), then the same slot (the song was renamed). A slot is used once.
pub fn resolve(list: &Playlist, library: &[(u32, String)]) -> Vec<Option<u32>> {
    use std::collections::{HashMap, HashSet};
    let key = |n: &str| n.trim().to_lowercase();
    // The pack's name for each slot, and each entry's name with the slots it was added from:
    // worked out once, so a list of hundreds of songs is resolved in a blink every frame.
    let lib_keys: Vec<(u32, String)> = library.iter().map(|(s, n)| (*s, key(n))).collect();
    let lib_name: HashMap<u32, String> = lib_keys.iter().cloned().collect();
    let mut entry_slots: HashMap<String, Vec<u32>> = HashMap::new();
    for e in &list.songs {
        entry_slots.entry(key(&e.name)).or_default().push(e.slot);
    }
    let mut used: HashSet<u32> = HashSet::new();
    let mut out = vec![None; list.songs.len()];
    // Exact matches first, so a renamed song can't steal another entry's slot.
    for (k, e) in list.songs.iter().enumerate() {
        if lib_name.get(&e.slot) == Some(&key(&e.name)) && used.insert(e.slot) {
            out[k] = Some(e.slot);
        }
    }
    for (k, e) in list.songs.iter().enumerate() {
        if out[k].is_some() {
            continue;
        }
        let name = key(&e.name);
        let by_name = lib_keys.iter().find(|(s, n)| *n == name && !used.contains(s)).map(|(s, _)| *s);
        let by_slot = || {
            // The pack's song in this slot is another entry's (it was renumbered): not this one.
            let named_elsewhere = lib_name
                .get(&e.slot)
                .and_then(|n| entry_slots.get(n))
                .is_some_and(|slots| slots.iter().any(|&s| s != e.slot));
            (!named_elsewhere && lib_name.contains_key(&e.slot) && !used.contains(&e.slot)).then_some(e.slot)
        };
        if let Some(s) = by_name.or_else(by_slot) {
            used.insert(s);
            out[k] = Some(s);
        }
    }
    out
}

/// The songs of `list` that can play, in the list's order, and how many are missing.
pub fn pool(list: &Playlist, library: &[(u32, String)]) -> (Vec<u32>, usize) {
    let r = resolve(list, library);
    let missing = r.iter().filter(|s| s.is_none()).count();
    (r.into_iter().flatten().collect(), missing)
}

/// Shuffles `order` in place with `random` (Fisher–Yates).
pub fn shuffle(order: &mut [u32], mut random: impl FnMut() -> u64) {
    for i in (1..order.len()).rev() {
        let j = (random() % (i as u64 + 1)) as usize;
        order.swap(i, j);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lib(items: &[(u32, &str)]) -> Vec<(u32, String)> {
        items.iter().map(|(s, n)| (*s, n.to_string())).collect()
    }

    #[test]
    fn round_trip_keeps_lists_order_and_active() {
        let mut p = Playlists::default();
        let a = p.create("Para minar").unwrap();
        let b = p.create("Fiesta").unwrap();
        assert!(p.add(a, 12, "Artista - Título"));
        assert!(p.add(a, 5, "Otro = con igual"));
        assert!(p.add(b, 7, "Siete"));
        p.active = Some(b);
        let text = p.serialize();
        assert!(text.contains("listas v1"));
        let back = Playlists::parse(&text);
        assert_eq!(back, p);
        assert_eq!(back.lists[0].songs[1].name, "Otro = con igual");
    }

    #[test]
    fn damaged_file_and_unknown_lines_are_skipped() {
        let text = "\u{feff}# hola\nlistas v9\n3=sin lista\nlista=\nbasura\n0=cero\nx=1\n4=Cuatro\nactiva=nadie\nlista=Mi lista 1\n";
        let p = Playlists::parse(text);
        assert_eq!(p.lists.len(), 2);
        assert_eq!(p.lists[0].name, "Mi lista 1");
        assert_eq!(p.lists[0].songs, vec![Entry { slot: 4, name: "Cuatro".into() }]);
        assert_eq!(p.lists[1].name, "Mi lista 1 2");
        assert_eq!(p.active, None);
        assert_eq!(Playlists::parse(""), Playlists::default());
    }

    #[test]
    fn create_rename_delete() {
        let mut p = Playlists::default();
        assert_eq!(p.create("  "), Some(0));
        assert_eq!(p.lists[0].name, "Mi lista 1");
        p.create("Rock").unwrap();
        p.create("rock").unwrap();
        assert_eq!(p.lists[2].name, "rock 2");
        assert!(!p.rename(2, "ROCK"));
        assert!(p.rename(2, "Pop\n\tlatino"));
        assert_eq!(p.lists[2].name, "Pop latino");
        assert!(p.rename(2, &"x".repeat(80)));
        assert_eq!(p.lists[2].name.chars().count(), MAX_NAME);
        p.active = Some(2);
        assert!(p.delete(0));
        assert_eq!(p.active, Some(1));
        assert!(p.delete(1));
        assert_eq!(p.active, None);
        assert!(!p.delete(5));
        for i in 0..MAX_LISTS {
            p.create(&format!("L{i}"));
        }
        assert_eq!(p.lists.len(), MAX_LISTS);
        assert_eq!(p.create("una más"), None);
    }

    #[test]
    fn add_remove_and_move() {
        let mut p = Playlists::default();
        let i = p.create("A").unwrap();
        assert!(p.add(i, 1, "Uno"));
        assert!(!p.add(i, 1, "uno "));
        assert!(p.add(i, 2, "Dos"));
        assert!(p.add(i, 3, "Tres"));
        assert_eq!(p.move_song(i, 2, -1), Some(1));
        assert_eq!(p.lists[i].songs.iter().map(|e| e.slot).collect::<Vec<_>>(), vec![1, 3, 2]);
        assert_eq!(p.move_song(i, 0, -1), None);
        assert_eq!(p.move_song(i, 2, 1), None);
        assert_eq!(p.position(i, 2, "Dos"), Some(2));
        assert!(p.remove(i, 0));
        assert!(!p.remove(i, 9));
        assert_eq!(p.lists[i].songs.len(), 2);
    }

    #[test]
    fn resolve_follows_renumbering_and_renaming() {
        let list = Playlist {
            name: "A".into(),
            songs: vec![
                Entry { slot: 1, name: "Uno".into() },
                Entry { slot: 2, name: "Dos".into() },
                Entry { slot: 3, name: "Tres".into() },
                Entry { slot: 9, name: "Nueve".into() },
            ],
        };
        // "Dos" moved to slot 5, "Tres" was renamed, "Nueve" is gone, "Uno" is where it was.
        let library = lib(&[(1, "Uno"), (3, "Tres (remix)"), (5, "dos")]);
        assert_eq!(resolve(&list, &library), vec![Some(1), Some(5), Some(3), None]);
        assert_eq!(pool(&list, &library), (vec![1, 5, 3], 1));
        // Slot 2 now holds "Uno" moved there; the entry for slot 1 follows it by name and the
        // old "Dos" entry does not take slot 2 by number.
        let swapped = lib(&[(2, "Uno"), (7, "Dos")]);
        let two = Playlist { name: "B".into(), songs: list.songs[..2].to_vec() };
        assert_eq!(resolve(&two, &swapped), vec![Some(2), Some(7)]);
        assert_eq!(pool(&two, &[]), (vec![], 2));
    }

    #[test]
    fn resolve_keeps_up_with_a_full_list() {
        let songs: Vec<Entry> = (1..=MAX_SONGS as u32).map(|i| Entry { slot: i, name: format!("Canción {i}") }).collect();
        let list = Playlist { name: "Grande".into(), songs };
        // Every song moved one slot along, and half of them are gone.
        let library: Vec<(u32, String)> = (1..=MAX_SONGS as u32 / 2).map(|i| (i + 1, format!("canción {i}"))).collect();
        let t = std::time::Instant::now();
        let r = resolve(&list, &library);
        assert!(t.elapsed().as_millis() < 500, "resolve took {:?}", t.elapsed());
        assert_eq!(r[0], Some(2));
        assert_eq!(r[MAX_SONGS / 2 - 1], Some(MAX_SONGS as u32 / 2 + 1));
        assert_eq!(r.iter().flatten().count(), MAX_SONGS / 2);
    }

    #[test]
    fn shuffle_keeps_every_song() {
        let mut order = vec![1, 2, 3, 4, 5, 6];
        let mut seed = 7u64;
        shuffle(&mut order, || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            seed >> 33
        });
        let mut sorted = order.clone();
        sorted.sort();
        assert_eq!(sorted, vec![1, 2, 3, 4, 5, 6]);
        let mut empty: Vec<u32> = vec![];
        shuffle(&mut empty, || 0);
    }
}
