//! the SI5 subset position index (the sidecar) — a persisted position index
//! over a FILTERED SUBSET of a corpus store, built once per named filter by a
//! resumable job and queried in milliseconds (a binary search over sorted keys
//! instead of a replay scan).
//!
//! THE SIGN-OFF (2026-12-31 ~20:35 local, recorded in handoff.md before this
//! code): the subset is defined by a NAMED PERSISTED FILTER (the 3a `Si5Filter`
//! spec, serialized into the sidecar's header); ONE SIDECAR PER NAMED FILTER
//! (`<stem>.<filtername>.si5posindex` — they compose, delete-one is safe); the
//! granularity is a SUBSET (100 MB - 1 GB), NOT the whole corpus (the 33 GB
//! whole-corpus projection was the user's rejection reason). The four decisions:
//! (1) EVERY position the game reaches is stored (the complete index);
//! (2) the build uses the v2.1 FULL-TREE walk with the earliest-ply prune OFF
//! (the sidecar wants every position — `si5_position::emit_all_positions`);
//! (3) the query falls back to the replay scan SILENTLY when the sidecar is
//! absent/stale (the replay is always correct — the sidecar is just faster);
//! (4) the filter name is USER-PICKED (a collision = overwrite-with-warning).
//!
//! THE FILE FORMAT (line-based, key-sorted — the word-index pattern; the
//! sidecar discipline: derived, rebuildable, delete-safe, NEVER inside the SI5
//! triple):
//!
//! ```text
//! pgnreader-si5-posindex v1
//! filter <spec>          # the Si5Filter's canonical spec (the identity key)
//! games <n>              # the store's game count when built (stale detection)
//! <key>\t<game>\t<ply>   # one line per position, sorted by key (then game,
//!                        # then ply); key = the normalized FEN (first four
//!                        # fields — the Build-2 identity the search uses)
//! ```
//!
//! The positions are SORTED BY KEY so a query is a BINARY SEARCH over the key
//! (the word index's dictionary pattern). The key is the SEARCH identity
//! (`si5_position::normalize_position_fen`), so a sidecar hit and a replay hit
//! are the SAME position by construction — no second normalization to drift.
//!
//! THIS MODULE IS THE CORE (the format + the build + the query). The CLI flags
//! and the App integration are LATER commits (the sign-off's commit series).

use std::path::Path;

use crate::si5::Si5Reader;
use crate::si5_library::Si5Filter;
use crate::si5_position::{emit_all_positions, PositionQuery};

/// The sidecar file's path for a stem + a filter name.
pub fn posindex_path(stem: &str, filter_name: &str) -> std::path::PathBuf {
    std::path::PathBuf::from(format!("{stem}.{filter_name}.si5posindex"))
}

/// Parse one position line (`<key>\t<game>\t<ply>`) — None when malformed
/// (the key empty, or the game/ply not integers). Shared by the loader.
fn parse_position_line(line: &str) -> Option<(String, u64, u32)> {
    let mut it = line.split('\t');
    let key = it.next().unwrap_or("");
    let game = it.next().and_then(|g| g.parse().ok());
    let ply = it.next().and_then(|p| p.parse().ok());
    match (key.is_empty(), game, ply) {
        (false, Some(g), Some(p)) => Some((key.to_string(), g, p)),
        _ => None,
    }
}

/// The format tag (the first line — the reader rejects anything else).
const FORMAT_TAG: &str = "pgnreader-si5-posindex v1";

/// One sidecar position: the normalized key + the game index + the ply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PosEntry {
    pub key: String,
    pub game: u64,
    pub ply: u32,
}

/// The loaded sidecar: the header (the filter spec + the game count) + the
/// sorted position entries.
#[derive(Debug, Clone)]
pub struct PosIndex {
    /// The filter spec the sidecar was built for (its identity).
    pub filter_spec: String,
    /// The store's game count when built (the staleness key).
    pub games: u64,
    /// The positions, SORTED by (key, game, ply) — the binary-search order.
    pub entries: Vec<PosEntry>,
}

impl PosIndex {
    /// Whether the sidecar is STALE for a store whose game count is now
    /// `current` (the word index's exact mechanism: the count changed -> an
    /// import appended games -> the sidecar predates them).
    pub fn is_stale_for(&self, current: u64) -> bool {
        self.games != current
    }

    /// The positions matching a query key (the binary search over the sorted
    /// entries — every (game, ply) the subset reaches that position at). Empty
    /// when the key is absent.
    pub fn query(&self, key: &str) -> Vec<(u64, u32)> {
        // The entries are sorted by (key, game, ply); find the run of entries
        // with this exact key. A linear scan would be O(n); the binary search
        // finds the first entry >= key, then walks the equal-key run.
        let start = self.entries.partition_point(|e| e.key.as_str() < key);
        let mut out = Vec::new();
        for e in &self.entries[start..] {
            if e.key != key {
                break;
            }
            out.push((e.game, e.ply));
        }
        out
    }

    /// Query by a position FEN (the normalized key — the SAME identity the
    /// search uses). Returns the (game, ply) hits.
    pub fn query_fen(&self, fen: &str) -> Vec<(u64, u32)> {
        match PositionQuery::new(fen) {
            Some(q) => self.query(q.key()),
            None => Vec::new(),
        }
    }

    /// Load a sidecar from disk. Returns Err when the file is absent / the
    /// format tag is wrong / a line is malformed (the caller treats any Err as
    /// "no usable sidecar" and falls back to the replay — decision 3).
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("read: {e}"))?;
        // Collect the lines into a vec and index through them — an iterator
        // with a `break` in the header loop would CONSUME the first position
        // line (the break eats it), losing the first entry (the round-trip
        // bug this fixes). Indexing keeps every line reachable.
        let lines: Vec<&str> = text.lines().collect();
        let tag = lines.first().copied().unwrap_or("");
        if tag != FORMAT_TAG {
            return Err(format!("bad format tag: {tag:?}"));
        }
        let mut i = 1; // the header starts after the format tag
        let mut filter_spec = None;
        let mut games = None;
        while i < lines.len() {
            let line = lines[i];
            if let Some(spec) = line.strip_prefix("filter ") {
                filter_spec = Some(spec.to_string());
                i += 1;
            } else if let Some(n) = line.strip_prefix("games ") {
                games = Some(n.parse::<u64>().map_err(|e| format!("games: {e}"))?);
                i += 1;
            } else {
                break; // the first position line — the header is done
            }
        }
        let filter_spec = filter_spec.ok_or("missing filter spec")?;
        let games = games.ok_or("missing games count")?;
        let mut entries = Vec::new();
        for &line in &lines[i..] {
            if line.is_empty() {
                continue;
            }
            match parse_position_line(line) {
                Some((key, game, ply)) => entries.push(PosEntry { key, game, ply }),
                None => return Err(format!("malformed position line: {line:?}")),
            }
        }
        Ok(PosIndex {
            filter_spec,
            games,
            entries,
        })
    }

    /// Save the sidecar to disk (the entries are written in their sorted
    /// order). The header carries the filter spec + the game count.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        use std::io::Write;
        let mut f = std::io::BufWriter::new(
            std::fs::File::create(path).map_err(|e| format!("create: {e}"))?,
        );
        writeln!(f, "{FORMAT_TAG}").map_err(|e| format!("write: {e}"))?;
        writeln!(f, "filter {}", self.filter_spec).map_err(|e| format!("write: {e}"))?;
        writeln!(f, "games {}", self.games).map_err(|e| format!("write: {e}"))?;
        for e in &self.entries {
            writeln!(f, "{}\t{}\t{}", e.key, e.game, e.ply).map_err(|e| format!("write: {e}"))?;
        }
        f.flush().map_err(|e| format!("flush: {e}"))
    }
}

/// Build the sidecar for a filtered subset: select the subset's games with the
/// 3a filter (the index scan — seconds, no blob reads), then for each game run
/// the full-tree all-positions walk (`emit_all_positions`) and collect every
/// position. The result is SORTED by (key, game, ply) (the query's binary-search
/// order) and keyed to the store's game count (the staleness key).
///
/// `progress` (optional) is called with (games_done, games_total) every
/// `progress_every` games — the job pattern's tick. ONE TIME per filter.
pub fn build_posindex(
    reader: &mut Si5Reader,
    store_games: u64,
    filter: &Si5Filter,
    subset: &[u64],
    progress: Option<&(dyn Fn(u64, u64) + Sync)>,
    progress_every: u64,
) -> Result<PosIndex, String> {
    let filter_spec = serialize_filter_spec(filter);
    let mut all: Vec<PosEntry> = Vec::new();
    let total = subset.len() as u64;
    let mut done = 0u64;
    // The corrupt-game skip (the replay engine's discipline — the corpus
    // carries ~0.05% damage): a game that cannot be decoded / replayed is
    // SKIPPED + COUNTED, never fatal — one corrupt game must not abort a
    // corpus-scale build (the real-store measurement caught this: an
    // eco=B9 build died on game 204076's "piece index 0 not on the board").
    let mut corrupt = 0u64;
    for &game in subset {
        match reader.read_game(game) {
            Ok(d) => {
                let mut positions: Vec<(String, u32)> = Vec::new();
                emit_all_positions(&d, &mut positions);
                for (key, ply) in positions {
                    all.push(PosEntry { key, game, ply });
                }
            }
            Err(_) => corrupt += 1, // the corpus's own damage — skip + count
        }
        done += 1;
        if let Some(p) = progress {
            if progress_every != 0 && done.is_multiple_of(progress_every) {
                p(done, total);
            }
        }
    }
    if let Some(p) = progress {
        p(done, total);
    }
    if corrupt > 0 {
        eprintln!("posindex: skipped {corrupt} corrupt game(s) (the corpus's own damage)");
    }
    // The sort: (key, game, ply) — the query's binary-search order.
    all.sort_by(|a, b| {
        a.key
            .cmp(&b.key)
            .then(a.game.cmp(&b.game))
            .then(a.ply.cmp(&b.ply))
    });
    Ok(PosIndex {
        filter_spec,
        games: store_games,
        entries: all,
    })
}

/// The human date form of a packed date (year<<9 | month<<5 | day) — the
/// SAME shape `parse_filter_spec`'s `pack_date_spec` reads back ("YYYY" /
/// "YYYY.MM" / "YYYY.MM.DD"), so the sidecar's header round-trips through the
/// filter parser EXACTLY. The trailing ".0" month/day parts are dropped (the
/// parser treats them as 0, so "YYYY" == "YYYY.0" == "YYYY.0.0").
fn unpack_date_spec(packed: u32) -> String {
    let y = packed >> 9;
    let m = (packed >> 5) & 0xF;
    let d = packed & 0x1F;
    if d != 0 {
        format!("{y}.{m}.{d}")
    } else if m != 0 {
        format!("{y}.{m}")
    } else {
        format!("{y}")
    }
}

/// The canonical serialization of a `Si5Filter` (the sidecar's identity key —
/// the same key/value shape `parse_filter_spec` reads back, so a sidecar's
/// header round-trips through the filter parser). The fields are written in a
/// FIXED order (result, eco, from, to, var, cmt) so two equal filters serialize
/// identically; an absent field is omitted. The dates are written in the HUMAN
/// form (see `unpack_date_spec`) — writing the packed integer would re-parse as
/// a different date (the round-trip bug this fixes).
pub fn serialize_filter_spec(f: &Si5Filter) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(r) = f.result {
        parts.push(format!("result={r}"));
    }
    if let Some(eco) = f.eco_prefix.as_deref() {
        if !eco.is_empty() {
            parts.push(format!("eco={eco}"));
        }
    }
    if let Some(from) = f.date_from {
        parts.push(format!("from={}", unpack_date_spec(from)));
    }
    if let Some(to) = f.date_to {
        parts.push(format!("to={}", unpack_date_spec(to)));
    }
    if let Some(v) = f.has_variations {
        parts.push(format!("var={}", if v { 1 } else { 0 }));
    }
    if let Some(c) = f.has_comments {
        parts.push(format!("cmt={}", if c { 1 } else { 0 }));
    }
    parts.join(",")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::si5_library::{parse_filter_spec, Si5Store};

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
            "si5-posidx-{tag}-{}-{nanos}-{n}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// The filter spec round-trips through the serializer + the parser (the
    /// sidecar's identity key must survive a save/load — decision: the header
    /// carries the spec so the sidecar knows its own identity).
    #[test]
    fn filter_spec_round_trips() {
        let f = parse_filter_spec("result=1,eco=B9,from=2010,to=2012,var=1,cmt=0");
        let spec = serialize_filter_spec(&f);
        let back = parse_filter_spec(&spec);
        assert_eq!(f, back, "the filter spec round-trips: {spec}");
        // An empty filter serializes to "" and parses back to the default.
        let empty = Si5Filter::default();
        assert_eq!(serialize_filter_spec(&empty), "");
        assert_eq!(parse_filter_spec(""), Si5Filter::default());
    }

    /// The format round-trip: a built sidecar saves + loads, the entries come
    /// back sorted, and the binary-search query finds the right (game, ply).
    #[test]
    fn sidecar_format_round_trips() {
        let mut entries = vec![
            PosEntry {
                key: "b".into(),
                game: 5,
                ply: 3,
            },
            PosEntry {
                key: "a".into(),
                game: 2,
                ply: 1,
            },
            PosEntry {
                key: "a".into(),
                game: 1,
                ply: 4,
            },
            PosEntry {
                key: "c".into(),
                game: 9,
                ply: 2,
            },
        ];
        entries.sort_by(|a, b| {
            a.key
                .cmp(&b.key)
                .then(a.game.cmp(&b.game))
                .then(a.ply.cmp(&b.ply))
        });
        let idx = PosIndex {
            filter_spec: "eco=B9".into(),
            games: 100,
            entries,
        };
        let dir = unique_test_dir("roundtrip");
        let path = dir.join("db.test.si5posindex");
        idx.save(&path).expect("save");
        let loaded = PosIndex::load(&path).expect("load");
        assert_eq!(loaded.filter_spec, "eco=B9");
        assert_eq!(loaded.games, 100);
        assert_eq!(loaded.entries.len(), 4);
        // The sort order survived: a < b < c, and within "a" game 1 < game 2.
        assert_eq!(loaded.entries[0].key, "a");
        assert_eq!(loaded.entries[0].game, 1);
        assert_eq!(loaded.entries[3].key, "c");
        // The binary-search query finds the "a" run (game 1 ply 4, game 2 ply 1).
        let hits = loaded.query("a");
        assert_eq!(hits, vec![(1, 4), (2, 1)]);
        // An absent key returns nothing.
        assert!(loaded.query("z").is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The staleness detection: a sidecar built for `games` N is stale when the
    /// store now has a different count (the word index's mechanism).
    #[test]
    fn staleness_detection() {
        let idx = PosIndex {
            filter_spec: String::new(),
            games: 51,
            entries: vec![],
        };
        assert!(!idx.is_stale_for(51), "the same count is fresh");
        assert!(idx.is_stale_for(52), "an appended game is stale");
        assert!(idx.is_stale_for(0), "a different count is stale");
    }

    /// The build over a SYNTHETIC store: import a tiny PGN, build the sidecar
    /// for an empty filter (the whole store), query a position the game contains
    /// -> the hit; query one it does not -> no hit. AND the sidecar hit == the
    /// replay hit on the same position (the identity guarantee — decision: the
    /// key is the search identity, so both answer the same).
    #[test]
    fn build_and_query_a_synthetic_store() {
        let text = "[Event \"T\"]\n[Site \"S\"]\n[Date \"2026.01.01\"]\n[Round \"-\"]\n\
                    [White \"W\"]\n[Black \"B\"]\n[Result \"*\"]\n\n1. e4 e5 2. Nf3 *\n\n";
        let dir = unique_test_dir("synth");
        let pgn = dir.join("in.pgn");
        std::fs::write(&pgn, text).unwrap();
        let stem = dir.join("db").to_string_lossy().to_string();
        crate::si5_import::import_pgn_to_si5(&pgn, &stem, None).expect("import");

        let mut store = Si5Store::open(&stem).expect("open");
        let filter = Si5Filter::default();
        let subset = store.matching_indices(&filter);
        // Re-open a reader for the build (the store owns one).
        let mut reader = Si5Reader::open(&stem).expect("reader");
        let idx =
            build_posindex(&mut reader, store.count(), &filter, &subset, None, 0).expect("build");
        assert_eq!(idx.games, store.count());
        assert!(!idx.entries.is_empty(), "the build emitted positions");

        // The position after 1.e4 (ply 1) — the game contains it.
        let e4 = "rnbqkbnr/pppppppp/8/8/4P3/8/PPPP1PPP/RNBQKBNR b KQkq e3 0 1";
        let hits = idx.query_fen(e4);
        assert!(
            hits.contains(&(0, 1)),
            "the sidecar finds 1.e4 at game 0 ply 1: {hits:?}"
        );

        // The identity guarantee: the REPLAY agrees on the same position.
        let q = PositionQuery::new(e4).expect("query");
        let mut reader2 = Si5Reader::open(&stem).expect("reader2");
        let replay = crate::si5_position::replay_mainline(&mut reader2, 0, &q)
            .expect("replay")
            .expect("the replay finds 1.e4");
        assert_eq!(replay, 1, "the replay agrees: ply 1");

        // A position the game does NOT contain.
        let absent = "8/8/8/8/8/8/8/K6k w KQkq - 0 1";
        assert!(
            idx.query_fen(absent).is_empty(),
            "an absent position hits nothing"
        );

        std::fs::remove_dir_all(&dir).ok();
    }

    /// The corrupt-game skip (the real-store measurement caught it: a build
    /// over a subset containing a corrupt game must SKIP + COUNT it, never
    /// abort — the replay engine's discipline). A synthetic store with a
    /// corrupt game (a smashed blob) still builds the GOOD games' positions.
    #[test]
    fn build_skips_corrupt_games() {
        // Two good games (the build must collect their positions).
        let text = "[Event \"T\"]\n[Site \"S\"]\n[Date \"2026.01.01\"]\n[Round \"-\"]\n\
                    [White \"W\"]\n[Black \"B\"]\n[Result \"*\"]\n\n1. e4 e5 2. Nf3 *\n\n\
                    [Event \"T2\"]\n[Site \"S\"]\n[Date \"2026.01.02\"]\n[Round \"-\"]\n\
                    [White \"W\"]\n[Black \"B\"]\n[Result \"*\"]\n\n1. d4 d5 2. c4 *\n\n";
        let dir = unique_test_dir("corrupt-skip");
        let pgn = dir.join("in.pgn");
        std::fs::write(&pgn, text).unwrap();
        let stem = dir.join("db").to_string_lossy().to_string();
        crate::si5_import::import_pgn_to_si5(&pgn, &stem, None).expect("import");
        // Smash game 1's blob (the .sg5 at its offset) to make it corrupt —
        // the same discipline as the patch test's blob smash (hit the
        // TAG-LENGTH byte at the blob's start; the blob begins with the
        // 0-terminated extra-tag section, NOT moves).
        let mut reader = Si5Reader::open(&stem).expect("open");
        let entry = reader.entry(1).expect("entry 1");
        let off = entry.offset as usize;
        // The .sg5: overwrite the first bytes of game 1's blob with 0xFF (the
        // extra-tag length becomes huge -> the decode fails).
        {
            use std::io::{Seek, SeekFrom, Write};
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .open(format!("{stem}.sg5"))
                .expect("open sg5");
            f.seek(SeekFrom::Start(off as u64)).expect("seek");
            f.write_all(&[0xFF; 16]).expect("smash");
        }
        drop(reader);
        // The build must NOT abort: it skips the corrupt game 1 and builds
        // game 0's positions.
        let mut reader = Si5Reader::open(&stem).expect("open2");
        let mut store = Si5Store::open(&stem).expect("store");
        let filter = Si5Filter::default();
        let subset = store.matching_indices(&filter);
        let idx = build_posindex(&mut reader, store.count(), &filter, &subset, None, 0)
            .expect("the build survives a corrupt game");
        // Game 0's positions are present (1.e4 at ply 1); game 1's are not.
        let e4 = "rnbqkbnr/pppppppp/8/8/4P3/8/PPPP1PPP/RNBQKBNR b KQkq e3 0 1";
        let hits = idx.query_fen(e4);
        assert!(
            hits.contains(&(0, 1)),
            "game 0's position survived the corrupt skip: {hits:?}"
        );
        assert!(
            !hits.iter().any(|(g, _)| *g == 1),
            "the corrupt game 1 contributed nothing"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The 51-game fixture (skip-if-missing): build for an empty filter (the
    /// whole 51), query the position after 1.e4 -> game 0 ply 1, matching the
    /// replay's answer (the real-corpus companion).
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
        let mut store = Si5Store::open(&stem).expect("open");
        let filter = Si5Filter::default();
        let subset = store.matching_indices(&filter);
        let mut reader = Si5Reader::open(&stem).expect("reader");
        let idx =
            build_posindex(&mut reader, store.count(), &filter, &subset, None, 0).expect("build");
        // Game 0 opens 1.e4 c6 — the position after 1.e4 is at ply 1.
        let e4 = "rnbqkbnr/pppppppp/8/8/4P3/8/PPPP1PPP/RNBQKBNR b KQkq e3 0 1";
        let hits = idx.query_fen(e4);
        assert!(
            hits.contains(&(0, 1)),
            "game 0 reaches 1.e4 at ply 1: {:?}",
            &hits[..hits.len().min(5)]
        );
        std::fs::remove_dir_all(&dir).ok();
    }
}
