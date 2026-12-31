//! the SI5 player-search index — the two sidecars that turn the name search
//! from O(corpus) into O(log n + matches) (the player-search speedup, signed
//! off 2026-12-31 ~21:55 local, recorded in handoff.md before this code).
//!
//! THE PROBLEM (the read-only probe over the real MEGA store, query
//! "carlsen"): the name search is TWO phases — (a) the namebase scan (the
//! case-insensitive substring filter over the 860,773 player names) = 108 ms;
//! (b) the index scan (walking ALL 13,478,791 index records checking
//! white_id/black_id against a HashSet) = 5.56 s. THE BOTTLENECK IS (b):
//! O(corpus) per search no matter how selective the name is.
//!
//! THE FIX (the two sidecars, the user's "borrow from scid" + "build an index
//! on the names"):
//!
//! (A) THE SORTED-NAME INDEX `<stem>.si5nameidx` — SCid's trick (spellchk.h:
//!     the sorted `Idx { alias, idx }` + the `lower_bound` binary search): the
//!     player/event/site/round names SORTED by their normalized (lowercased)
//!     form + the original id. A search is a binary search for the prefix + a
//!     walk of the contiguous matching run — O(log n), not O(corpus). Built
//!     once per store (~1 s for 860k players).
//!
//! (B) THE POSTING-LIST SIDECAR `<stem>.si5playeridx` — a one-time pass over
//!     the index records builds, per name id, the SORTED list of game indices
//!     where that id is white OR black (delta-varint encoded, the word index's
//!     posting pattern). A search: binary-search the name index -> the
//!     matching ids -> read their posting lists -> UNION (sorted merge) -> the
//!     game indices (capped at NAME_SEARCH_CAP as today).
//!
//! Together the search becomes O(log n + matches) instead of O(corpus):
//! milliseconds. Both sidecars are DERIVED + REBUILDABLE (delete-safe, never
//! inside the SI5 triple), keyed to the store's game count (the staleness
//! story — an import marks them stale, the rebuild prompt handles it, the word
//! index's exact mechanism). The QUERY path falls back to the current scan
//! when a sidecar is absent/stale (the scan is always correct — the sidecars
//! are just faster).
//!
//! THE SURNAME-REORDER NICETY (SCid's `idxFindPlayer`, decision 3): when a
//! player query finds NO match, SCid retries with the text after the last
//! space moved to the front ("Carlsen Magnus" -> "Magnus Carlsen" — the
//! surname-last correction). Included here (cheap + SCid-proven).

use std::path::Path;

use crate::si5::Si5Reader;

/// The sorted-name index file's path for a stem.
pub fn nameidx_path(stem: &str) -> std::path::PathBuf {
    std::path::PathBuf::from(format!("{stem}.si5nameidx"))
}

/// The posting-list sidecar file's path for a stem.
pub fn playeridx_path(stem: &str) -> std::path::PathBuf {
    std::path::PathBuf::from(format!("{stem}.si5playeridx"))
}

/// The format tags (the first line — the reader rejects anything else).
const NAMEIDX_TAG: &str = "pgnreader-si5-nameidx v1";
const PLAYERIDX_TAG: &str = "pgnreader-si5-playeridx v1";

// ---------------------------------------------------------------------------
// (A) The sorted-name index
// ---------------------------------------------------------------------------

/// One sorted-name entry: the normalized (lowercased) name + the original
/// namebase id. The entries are sorted by the normalized name (SCid's `Idx`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NameEntry {
    pub normalized: String,
    pub id: u32,
}

/// The sorted-name index for one store: the four name types, each a Vec of
/// NameEntry sorted by the normalized name (the binary-search order).
#[derive(Debug, Clone)]
pub struct NameIndex {
    /// The store's game count when built (the staleness key).
    pub games: u64,
    /// [player, event, site, round] — each sorted by the normalized name.
    pub names: [Vec<NameEntry>; 4],
}

impl NameIndex {
    /// Whether the index is STALE for a store whose game count is now
    /// `current` (the word index's mechanism).
    pub fn is_stale_for(&self, current: u64) -> bool {
        self.games != current
    }

    /// The binary-search prefix lookup (SCid's `idxFind`): the ids of every
    /// name in `kind` whose normalized form STARTS WITH `prefix` (the
    /// prefix is lowercased by the caller). Returns the ids in sorted-name
    /// order. An empty result when nothing matches.
    pub fn prefix_ids(&self, kind: usize, prefix: &str) -> Vec<u32> {
        let entries = &self.names[kind];
        // The binary search: the first entry >= prefix.
        let start = entries.partition_point(|e| e.normalized.as_str() < prefix);
        let mut out = Vec::new();
        for e in &entries[start..] {
            if !e.normalized.starts_with(prefix) {
                break; // the run ended — the entries are sorted
            }
            out.push(e.id);
        }
        out
    }

    /// The SUBSTRING lookup (the current search's semantics — a name matches
    /// when the query is a case-insensitive SUBSTRING, not just a prefix).
    /// The sorted index makes the PREFIX fast; the substring case still needs
    /// a scan of the whole type, BUT the scan is over the 860k NAMES (108 ms),
    /// not the 13.5M index records (5.5 s) — the bottleneck is already gone.
    /// The prefix path is the fast path for the common "search by surname
    /// prefix" case.
    pub fn substring_ids(&self, kind: usize, query_lower: &str) -> Vec<u32> {
        self.names[kind]
            .iter()
            .filter(|e| e.normalized.contains(query_lower))
            .map(|e| e.id)
            .collect()
    }

    /// Load a sorted-name index from disk. Err when absent / bad tag /
    /// malformed (the caller falls back to the scan).
    pub fn load(path: &Path) -> Result<Self, String> {
        let bytes = std::fs::read(path).map_err(|e| format!("read: {e}"))?;
        let mut r = Reader::new(&bytes);
        let tag = r.read_str();
        if tag != NAMEIDX_TAG {
            return Err(format!("bad format tag: {tag:?}"));
        }
        let games = r.read_u64();
        let mut names = [Vec::new(), Vec::new(), Vec::new(), Vec::new()];
        for slot in names.iter_mut() {
            let n = r.read_u64() as usize;
            let mut v = Vec::with_capacity(n.min(1_000_000));
            for _ in 0..n {
                let normalized = r.read_str();
                let id = r.read_u32();
                v.push(NameEntry { normalized, id });
            }
            *slot = v;
        }
        Ok(NameIndex { games, names })
    }

    /// Save the sorted-name index to disk.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        let mut w = Writer::new();
        w.write_str(NAMEIDX_TAG);
        w.write_u64(self.games);
        for names in self.names.iter() {
            w.write_u64(names.len() as u64);
            for e in names {
                w.write_str(&e.normalized);
                w.write_u32(e.id);
            }
        }
        std::fs::write(path, w.finish()).map_err(|e| format!("write: {e}"))
    }
}

/// Build the sorted-name index from a store's namebase (the four name types,
/// each sorted by the normalized lowercased form). ONE TIME per store (~1 s
/// for 860k players). The store is READ-ONLY.
pub fn build_nameidx(reader: &Si5Reader, store_games: u64) -> NameIndex {
    let mut names: [Vec<NameEntry>; 4] = Default::default();
    for kind in 0..4 {
        let mut v: Vec<NameEntry> = reader.namebase.names[kind]
            .iter()
            .enumerate()
            .map(|(id, name)| NameEntry {
                normalized: name.to_lowercase(),
                id: id as u32,
            })
            .collect();
        // The sort: by the normalized name (SCid's Idx ordering), ties broken
        // by id (deterministic).
        v.sort_by(|a, b| a.normalized.cmp(&b.normalized).then(a.id.cmp(&b.id)));
        names[kind] = v;
    }
    NameIndex {
        games: store_games,
        names,
    }
}

// ---------------------------------------------------------------------------
// (B) The posting-list sidecar
// ---------------------------------------------------------------------------

/// The posting-list sidecar: per name id (of the PLAYER type — the search's
/// target), the SORTED list of game indices where that id is white OR black.
/// The lists are delta-varint encoded (the word index's posting pattern) for
/// compactness. Keyed to the store's game count (the staleness key).
#[derive(Debug, Clone)]
pub struct PlayerIndex {
    /// The store's game count when built (the staleness key).
    pub games: u64,
    /// Per player name id, the sorted game indices (white OR black). Ids with
    /// no games are ABSENT (the Vec is sparse-indexed by id — a
    /// `Vec<Vec<u64>>` where the index IS the id; an empty inner Vec = no
    /// games).
    pub postings: Vec<Vec<u64>>,
}

impl PlayerIndex {
    /// Whether the index is STALE for a store whose game count is now
    /// `current`.
    pub fn is_stale_for(&self, current: u64) -> bool {
        self.games != current
    }

    /// The game indices for a player id (empty when the id has no games).
    pub fn games_for(&self, id: u32) -> &[u64] {
        self.postings
            .get(id as usize)
            .map(|v| v.as_slice())
            .unwrap_or(&[])
    }

    /// Load a posting-list sidecar from disk. Err when absent / bad tag /
    /// malformed (the caller falls back to the scan).
    pub fn load(path: &Path) -> Result<Self, String> {
        let bytes = std::fs::read(path).map_err(|e| format!("read: {e}"))?;
        let mut r = Reader::new(&bytes);
        let tag = r.read_str();
        if tag != PLAYERIDX_TAG {
            return Err(format!("bad format tag: {tag:?}"));
        }
        let games = r.read_u64();
        let n_ids = r.read_u64();
        let mut postings = Vec::with_capacity((n_ids as usize).min(2_000_000));
        for _ in 0..n_ids {
            let len = r.read_u64() as usize;
            // The delta-varint decode: the first is absolute, the rest are
            // deltas (the word index's pattern).
            let mut list = Vec::with_capacity(len.min(100_000));
            let mut prev = 0u64;
            for _ in 0..len {
                let delta = r.read_varint();
                prev += delta;
                list.push(prev);
            }
            postings.push(list);
        }
        Ok(PlayerIndex { games, postings })
    }

    /// Save the posting-list sidecar to disk.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        let mut w = Writer::new();
        w.write_str(PLAYERIDX_TAG);
        w.write_u64(self.games);
        w.write_u64(self.postings.len() as u64);
        for list in &self.postings {
            w.write_u64(list.len() as u64);
            let mut prev = 0u64;
            for &g in list {
                w.write_varint(g - prev);
                prev = g;
            }
        }
        std::fs::write(path, w.finish()).map_err(|e| format!("write: {e}"))
    }
}

/// Build the posting-list sidecar: ONE pass over the store's index records,
/// appending each game index to the white id's AND the black id's posting
/// list. The lists come out sorted by construction (the pass walks games in
/// index order). Corrupt records are skipped + counted (the replay engine's
/// discipline). ONE TIME per store.
pub fn build_playeridx(reader: &mut Si5Reader, store_games: u64) -> Result<PlayerIndex, String> {
    let n = reader.game_count();
    // The number of player ids (the namebase's player count) — the postings
    // are sparse-indexed by id.
    let n_players = reader.namebase.names[0].len();
    let mut postings: Vec<Vec<u64>> = vec![Vec::new(); n_players];
    let mut corrupt = 0u64;
    for g in 0..n {
        match reader.entry(g) {
            Ok(entry) => {
                let w = entry.white_id as usize;
                let b = entry.black_id as usize;
                if w < postings.len() {
                    postings[w].push(g);
                }
                if b < postings.len() && b != w {
                    postings[b].push(g);
                }
            }
            Err(_) => corrupt += 1, // the corpus's own damage — skip + count
        }
    }
    if corrupt > 0 {
        eprintln!("playeridx: skipped {corrupt} corrupt record(s)");
    }
    Ok(PlayerIndex {
        games: store_games,
        postings,
    })
}

// ---------------------------------------------------------------------------
// The combined query: the name search over the two sidecars
// ---------------------------------------------------------------------------

/// The name search over the sidecars (the fast path): the name index resolves
/// the query to matching player ids (the substring semantics — the current
/// search's), the posting index maps each id to its game indices, the union
/// (sorted merge) is capped at `cap`. Returns the game indices in increasing
/// order. `surname_retry` applies SCid's surname-last correction when the
/// query finds no match (decision 3).
pub fn search_players(
    name_idx: &NameIndex,
    player_idx: &PlayerIndex,
    query: &str,
    cap: u64,
    surname_retry: bool,
) -> Vec<u64> {
    let query_lower = query.trim().to_lowercase();
    if query_lower.is_empty() {
        return Vec::new();
    }
    let mut ids = name_idx.substring_ids(0, &query_lower);
    // The surname-reorder nicety (SCid's idxFindPlayer): a no-match retries
    // with the text after the last space moved to the front.
    if ids.is_empty() && surname_retry {
        if let Some(pos) = query_lower.rfind(' ') {
            let reordered = format!("{} {}", &query_lower[pos + 1..], &query_lower[..pos]);
            ids = name_idx.substring_ids(0, &reordered);
        }
    }
    if ids.is_empty() {
        return Vec::new();
    }
    // The union of the posting lists (each already sorted) — a k-way merge
    // would be ideal, but the id count is small (the substring run), so a
    // sort-after-collect is simpler and fast enough.
    let mut merged: Vec<u64> = Vec::new();
    for &id in &ids {
        merged.extend_from_slice(player_idx.games_for(id));
    }
    merged.sort_unstable();
    merged.dedup();
    merged.truncate(cap as usize);
    merged
}

// ---------------------------------------------------------------------------
// The binary reader/writer (the varint + string + integer primitives)
// ---------------------------------------------------------------------------

/// A little-endian binary reader over a byte slice (the sidecar's decode).
struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }
    fn read_u32(&mut self) -> u32 {
        let v = u32::from_le_bytes([
            self.buf[self.pos],
            self.buf[self.pos + 1],
            self.buf[self.pos + 2],
            self.buf[self.pos + 3],
        ]);
        self.pos += 4;
        v
    }
    fn read_u64(&mut self) -> u64 {
        let v = u64::from_le_bytes([
            self.buf[self.pos],
            self.buf[self.pos + 1],
            self.buf[self.pos + 2],
            self.buf[self.pos + 3],
            self.buf[self.pos + 4],
            self.buf[self.pos + 5],
            self.buf[self.pos + 6],
            self.buf[self.pos + 7],
        ]);
        self.pos += 8;
        v
    }
    fn read_varint(&mut self) -> u64 {
        let mut result = 0u64;
        let mut shift = 0;
        loop {
            let b = self.buf[self.pos];
            self.pos += 1;
            result |= u64::from(b & 0x7F) << shift;
            if b & 0x80 == 0 {
                break;
            }
            shift += 7;
        }
        result
    }
    fn read_str(&mut self) -> String {
        let len = self.read_u32() as usize;
        let s = String::from_utf8_lossy(&self.buf[self.pos..self.pos + len]).into_owned();
        self.pos += len;
        s
    }
}

/// A little-endian binary writer (the sidecar's encode).
struct Writer {
    buf: Vec<u8>,
}

impl Writer {
    fn new() -> Self {
        Self { buf: Vec::new() }
    }
    fn write_u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    fn write_u64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    fn write_varint(&mut self, mut v: u64) {
        loop {
            let mut b = (v & 0x7F) as u8;
            v >>= 7;
            if v != 0 {
                b |= 0x80;
            }
            self.buf.push(b);
            if v == 0 {
                break;
            }
        }
    }
    fn write_str(&mut self, s: &str) {
        self.write_u32(s.len() as u32);
        self.buf.extend_from_slice(s.as_bytes());
    }
    fn finish(self) -> Vec<u8> {
        self.buf
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::si5_library::{Si5Store, NAME_SEARCH_CAP};

    /// The unique test dir (the repo's discipline — /tmp is SHARED; PID +
    /// nanos + a counter, the si5_import.rs pattern).
    fn unique_test_dir(tag: &str) -> std::path::PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "si5-playridx-{tag}-{}-{nanos}-{n}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// The sorted-name index round-trip + the binary-search prefix lookup
    /// finds the right ids (case-insensitive).
    #[test]
    fn nameidx_round_trips_and_prefix_search() {
        let mut idx = NameIndex {
            games: 100,
            names: Default::default(),
        };
        idx.names[0] = vec![
            NameEntry {
                normalized: "carlsen magnus".into(),
                id: 5,
            },
            NameEntry {
                normalized: "carlsen j.".into(),
                id: 2,
            },
            NameEntry {
                normalized: "andersen nora".into(),
                id: 9,
            },
        ];
        // The sort order (by normalized name, ties by id) — the SAME order
        // `build_nameidx` produces (the prefix search relies on it).
        idx.names[0].sort_by(|a, b| a.normalized.cmp(&b.normalized).then(a.id.cmp(&b.id)));
        let dir = unique_test_dir("nameidx");
        let path = dir.join("db.si5nameidx");
        idx.save(&path).expect("save");
        let loaded = NameIndex::load(&path).expect("load");
        assert_eq!(loaded.games, 100);
        // The prefix search "carlsen" finds both Carlsen ids (sorted order).
        let ids = loaded.prefix_ids(0, "carlsen");
        assert_eq!(ids, vec![2, 5], "the prefix run, sorted");
        // The substring search finds the same.
        let sub = loaded.substring_ids(0, "carlsen");
        assert_eq!(sub, vec![2, 5]);
        // A no-match prefix returns nothing.
        assert!(loaded.prefix_ids(0, "zzz").is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The staleness detection (the word index's mechanism).
    #[test]
    fn staleness_detection() {
        let idx = NameIndex {
            games: 51,
            names: Default::default(),
        };
        assert!(!idx.is_stale_for(51));
        assert!(idx.is_stale_for(52));
        let pidx = PlayerIndex {
            games: 51,
            postings: vec![],
        };
        assert!(!pidx.is_stale_for(51));
        assert!(pidx.is_stale_for(52));
    }

    /// The posting-list build over a SYNTHETIC store + the combined query:
    /// import a tiny PGN, build both sidecars, query a player -> the right
    /// game indices. AND the sidecar hit == the scan hit on the same query
    /// (the identity guarantee).
    #[test]
    fn build_and_query_a_synthetic_store() {
        let text = "[Event \"T\"]\n[Site \"S\"]\n[Date \"2026.01.01\"]\n[Round \"-\"]\n\
                    [White \"alice smith\"]\n[Black \"bob jones\"]\n[Result \"*\"]\n\n1. e4 e5 *\n\n\
                    [Event \"T\"]\n[Site \"S\"]\n[Date \"2026.01.02\"]\n[Round \"-\"]\n\
                    [White \"carol smith\"]\n[Black \"dave\"]\n[Result \"*\"]\n\n1. d4 d5 *\n\n";
        let dir = unique_test_dir("synth");
        let pgn = dir.join("in.pgn");
        std::fs::write(&pgn, text).unwrap();
        let stem = dir.join("db").to_string_lossy().to_string();
        crate::si5_import::import_pgn_to_si5(&pgn, &stem, None).expect("import");

        let mut reader = Si5Reader::open(&stem).expect("open");
        let store = Si5Store::open(&stem).expect("store");
        let total = store.count();

        // Build both sidecars.
        let name_idx = build_nameidx(&reader, total);
        let player_idx = build_playeridx(&mut reader, total).expect("build playeridx");

        // The query "smith" matches alice (game 0) + carol (game 1) — both
        // have the surname smith.
        let hits = search_players(&name_idx, &player_idx, "smith", NAME_SEARCH_CAP, false);
        assert_eq!(hits, vec![0, 1], "smith matches games 0 + 1");

        // The query "alice" matches game 0 only.
        let hits2 = search_players(&name_idx, &player_idx, "alice", NAME_SEARCH_CAP, false);
        assert_eq!(hits2, vec![0]);

        // The IDENTITY guarantee: the sidecar hit == the scan hit.
        let mut store2 = Si5Store::open(&stem).expect("store2");
        let scan = store2.find_by_name(crate::si5_library::NameField::Player, "smith", 0);
        let _ = &mut store2;
        assert_eq!(hits, scan, "the sidecar == the scan");

        std::fs::remove_dir_all(&dir).ok();
    }

    /// The surname-reorder nicety (SCid's idxFindPlayer): a no-match query
    /// retries with the text after the last space moved to the front.
    #[test]
    fn surname_reorder_retry() {
        let mut idx = NameIndex {
            games: 1,
            names: Default::default(),
        };
        // The name's id is 0 (the postings are sparse-indexed by id — the
        // name id MUST match the posting list's index; the first cut used id 1
        // with postings at index 0, so the retry found the id but no games).
        idx.names[0] = vec![NameEntry {
            normalized: "magnus carlsen".into(),
            id: 0,
        }];
        idx.names[0].sort_by(|a, b| a.normalized.cmp(&b.normalized).then(a.id.cmp(&b.id)));
        let pidx = PlayerIndex {
            games: 1,
            postings: vec![vec![0]],
        };
        // "carlsen magnus" (surname-last) finds nothing on a plain search...
        let plain = search_players(&idx, &pidx, "carlsen magnus", NAME_SEARCH_CAP, false);
        assert!(plain.is_empty(), "the plain search misses surname-last");
        // ...but the retry (move the text after the last space to the front:
        // "magnus carlsen") finds it.
        let retry = search_players(&idx, &pidx, "carlsen magnus", NAME_SEARCH_CAP, true);
        assert_eq!(retry, vec![0], "the surname-reorder retry finds it");
    }

    /// The 51-game fixture (skip-if-missing): build both sidecars, query a
    /// player in game 0 -> the hit (the real-corpus companion).
    #[test]
    fn build_over_the_first51_fixture() {
        let fixture = "/Users/chris.pykagmail.com/chess-data/si5-fixtures/lumbras_first51.pgn";
        if !std::path::Path::new(fixture).exists() {
            eprintln!("skip: fixture not present");
            return;
        }
        let dir = unique_test_dir("fix51");
        let stem = dir.join("db").to_string_lossy().to_string();
        crate::si5_import::import_pgn_to_si5(std::path::Path::new(fixture), &stem, None)
            .expect("import fixture");
        let mut reader = Si5Reader::open(&stem).expect("open");
        let mut store = Si5Store::open(&stem).expect("store");
        let total = store.count();
        let name_idx = build_nameidx(&reader, total);
        let player_idx = build_playeridx(&mut reader, total).expect("build");
        // Game 0's white player — query a distinctive substring of the name.
        let row = store.row(0).expect("row 0");
        let surname = row.white.split(' ').next_back().unwrap_or("");
        if surname.len() >= 4 {
            let hits = search_players(&name_idx, &player_idx, surname, NAME_SEARCH_CAP, false);
            assert!(
                hits.contains(&0),
                "game 0's white player ({surname}) is found: {hits:?}"
            );
        }
        std::fs::remove_dir_all(&dir).ok();
    }
}
