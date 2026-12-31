//! the SI5 word-search inverted index (Phase 3b) — the persisted term ->
//! posting-list index over a corpus store's TEXT, built once per store by
//! a resumable job and queried in milliseconds.
//!
//! THE SIGN-OFF (2026-12-31 ~12:10 local, recorded in handoff.md before
//! this code): the line-based sorted posting file `<stem>.si5wordindex`
//! next to the store (NOT a SQLite FTS5 file); BOTH build modes (fast =
//! the namebase text, no decode — the Lumbras answer; full = one decode
//! pass over the extra tags + comments — the annotated-store answer, a
//! LATER commit); AND-default query + OR fallback + match count; a
//! stopword list, stemming out of v1.
//!
//! THE MEASUREMENTS THAT GROUND IT (handoff.md, 2026-12-31 ~12:02): the
//! Lumbras corpus has ZERO comments and ZERO Opening tags; the searchable
//! natural-language text is the tag values (~203 B/game), which the 3a
//! name search already covers. The index exists for the GENERAL case
//! (annotated stores) and is OPTIONAL PER STORE — derived, rebuildable,
//! NEVER a source of truth; the SI5 triple is never touched.
//!
//! THE FILE FORMAT (line-based, term-sorted — the sidecar discipline):
//!
//! ```text
//! pgnreader-si5-wordindex v1
//! games <n>            # the store's game count when built (stale detection)
//! mode <fast|full>     # what was indexed
//! <term>\t<g>[:<tf>] <g>[:<tf>] ...   # one line per term, terms sorted;
//!                                      # g = the DELTA from the previous
//!                                      # game index (the first g is the
//!                                      # absolute index), tf = the term's
//!                                      # occurrences in that game (omitted
//!                                      # when 1)
//! ```
//!
//! The postings are in INCREASING game-index order by construction (the
//! builder walks games in order), delta-encoded so the lines stay compact.
//! The format is text (human-readable, debuggable — the sidecar
//! discipline); the cost vs a binary varint layout is size (~8-15 B per
//! posting vs ~3-4), recorded in handoff.md — the disk has the room and
//! rebuildability makes the trade acceptable.

use std::collections::HashMap;
use std::path::Path;

use crate::si5::Si5Reader;

/// The index file's path for a stem.
pub fn wordindex_path(stem: &str) -> std::path::PathBuf {
    std::path::PathBuf::from(format!("{stem}.si5wordindex"))
}

/// The v1 stopword list (the sign-off's answer 6: a small list YES,
/// stemming out of v1). Lowercase, ASCII — the corpus's stopwords are
/// English function words.
const STOPWORDS: &[&str] = &[
    "the", "a", "an", "and", "or", "of", "in", "on", "at", "to", "for", "with", "vs", "von", "dem",
    "der", "die", "das",
];

/// The tokenizer: lowercase, split on non-alphanumeric characters
/// (Unicode-aware), drop tokens < 2 chars and the stopword list.
/// Stemming is OUT of v1 (the sign-off's answer 6).
pub fn tokenize(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for word in text.split(|c: char| !c.is_alphanumeric()) {
        if word.chars().count() < 2 {
            continue;
        }
        let lower = word.to_lowercase();
        if STOPWORDS.contains(&lower.as_str()) {
            continue;
        }
        out.push(lower);
    }
    out
}

/// One posting: the game index + the term's occurrences in that game.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Posting {
    pub game: u64,
    pub tf: u32,
}

/// The loaded index: term -> the posting list (increasing game order).
#[derive(Debug, Default)]
pub struct WordIndex {
    /// The store's game count when the index was built (the stale check).
    pub built_for_games: u64,
    /// The build mode ("fast" / "full").
    pub mode: String,
    pub terms: HashMap<String, Vec<Posting>>,
}

impl WordIndex {
    /// Load the index sidecar for a stem. `None` when absent; a parse
    /// failure is an error (the file is derived — deleting + rebuilding is
    /// always the recovery, but a corrupt file must not pass as empty).
    pub fn load(stem: &str) -> Result<Option<Self>, String> {
        let path = wordindex_path(stem);
        if !path.exists() {
            return Ok(None);
        }
        Self::load_at(&path).map(Some)
    }

    /// Load from an explicit path.
    pub fn load_at(path: &Path) -> Result<Self, String> {
        let text =
            std::fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
        let mut idx = Self::default();
        let mut seen_header = false;
        for (lineno, line) in text.lines().enumerate() {
            if lineno == 0 {
                if !line.starts_with("pgnreader-si5-wordindex v1") {
                    return Err(format!("{}: not a v1 word index", path.display()));
                }
                seen_header = true;
                continue;
            }
            if let Some(v) = line.strip_prefix("games ") {
                idx.built_for_games = v
                    .trim()
                    .parse()
                    .map_err(|_| format!("{}: bad games header", path.display()))?;
                continue;
            }
            if let Some(v) = line.strip_prefix("mode ") {
                idx.mode = v.trim().to_string();
                continue;
            }
            // A term line: `term<TAB>postings`.
            let Some((term, postings)) = line.split_once('\t') else {
                return Err(format!(
                    "{}:{}: not a term line",
                    path.display(),
                    lineno + 1
                ));
            };
            if term.is_empty() {
                continue;
            }
            let mut list = Vec::new();
            let mut prev = 0u64;
            for p in postings.split(' ') {
                if p.is_empty() {
                    continue;
                }
                let (g, tf) = match p.split_once(':') {
                    Some((g, tf)) => (
                        g.parse::<u64>().map_err(|_| {
                            format!("{}:{}: bad posting", path.display(), lineno + 1)
                        })?,
                        tf.parse::<u32>()
                            .map_err(|_| format!("{}:{}: bad tf", path.display(), lineno + 1))?,
                    ),
                    None => (
                        p.parse::<u64>().map_err(|_| {
                            format!("{}:{}: bad posting", path.display(), lineno + 1)
                        })?,
                        1,
                    ),
                };
                prev += g; // the delta decodes to the absolute index
                list.push(Posting { game: prev, tf });
            }
            idx.terms.insert(term.to_string(), list);
        }
        if !seen_header {
            return Err(format!("{}: missing header", path.display()));
        }
        Ok(idx)
    }

    /// Whether the index is STALE for a store holding `games` games (the
    /// sign-off's invalidation rule: the sidecar records the game count it
    /// was built for; a mismatch = stale).
    pub fn is_stale_for(&self, games: u64) -> bool {
        self.built_for_games != games
    }

    /// The query (the sign-off's answer 3): tokenize, look up each term,
    /// AND-combine by default (every term must match) with an OR fallback
    /// (when AND yields nothing, OR the per-term lists), ranked by the
    /// matched-term count then the total term frequency. Returns up to
    /// `limit` game indices, best first.
    pub fn query(&self, text: &str, limit: usize) -> Vec<u64> {
        let tokens = tokenize(text);
        if tokens.is_empty() {
            return Vec::new();
        }
        // Per-term posting lists (dedup the query's terms).
        let mut seen_terms: std::collections::HashSet<&str> = std::collections::HashSet::new();
        let mut lists: Vec<&Vec<Posting>> = Vec::new();
        for t in &tokens {
            if !seen_terms.insert(t.as_str()) {
                continue;
            }
            if let Some(postings) = self.terms.get(t) {
                lists.push(postings);
            }
        }
        if lists.is_empty() {
            return Vec::new();
        }
        // The score per game: (matched-term count, total tf).
        let mut scores: HashMap<u64, (u32, u32)> = HashMap::new();
        // AND first: intersect the lists (they are sorted — a merge).
        let mut acc: Vec<Posting> = lists[0].clone();
        for list in &lists[1..] {
            let mut next = Vec::new();
            let mut i = 0;
            let mut j = 0;
            while i < acc.len() && j < list.len() {
                if acc[i].game == list[j].game {
                    next.push(Posting {
                        game: acc[i].game,
                        tf: acc[i].tf + list[j].tf,
                    });
                    i += 1;
                    j += 1;
                } else if acc[i].game < list[j].game {
                    i += 1;
                } else {
                    j += 1;
                }
            }
            acc = next;
            if acc.is_empty() {
                break;
            }
        }
        let mut mode = "and";
        if acc.is_empty() {
            // The OR fallback: union the lists.
            mode = "or";
            for list in &lists {
                for p in *list {
                    let e = scores.entry(p.game).or_insert((0, 0));
                    e.0 += 1;
                    e.1 += p.tf;
                }
            }
        } else {
            for p in acc {
                scores.insert(p.game, (lists.len() as u32, p.tf));
            }
        }
        // Rank: matched-term count DESC, total tf DESC, game index ASC.
        let mut ranked: Vec<(u64, (u32, u32))> = scores.into_iter().collect();
        ranked.sort_by(|a, b| {
            b.1 .0
                .cmp(&a.1 .0)
                .then(b.1 .1.cmp(&a.1 .1))
                .then(a.0.cmp(&b.0))
        });
        let _ = mode;
        ranked.into_iter().take(limit).map(|(g, _)| g).collect()
    }
}

/// The build job's progress message (Phase 3b, commit 4 — the worker's
/// channel): the games indexed so far + the mode being built. The frame
/// loop's poll renders it in the progress window.
#[derive(Debug, Clone, Copy)]
pub enum BuildProgress {
    /// `done` games indexed so far (the window boundaries + the end).
    Tick(u64),
    /// The build finished: the game count it was keyed to + the mode.
    Done { games: u64, mode: &'static str },
}

/// The FAST builder (the sign-off's answer 1, fast mode): index ONLY the
/// namebase text (Event / Site / White / Black / Round) — NO blob read,
/// the namebase + the index records suffice. The Lumbras answer (the
/// corpus has no comments/openings; the extra tags are IDs).
///
/// The builder walks the store's games in index order, resolves each
/// game's five names through the namebase (the per-name token lists are
/// computed ONCE and memoised by name id — the namebase is small), counts
/// each term's occurrences per game, and writes the term-sorted posting
/// file. `progress` is polled at window boundaries (the build job's
/// pattern; `None` for the headless CLI). `limit` bounds the games
/// indexed (`None` = the whole store; a prefix build is for tests).
pub fn build_fast(
    reader: &mut Si5Reader,
    stem: &str,
    progress: Option<std::sync::mpsc::Sender<BuildProgress>>,
    limit: Option<u64>,
) -> Result<WordIndex, String> {
    let total = reader.game_count();
    let n = limit.unwrap_or(total).min(total);
    // term -> the postings (game indices in order, tf per game).
    let mut terms: HashMap<String, Vec<Posting>> = HashMap::new();
    let window = 100_000u64;
    for game in 0..n {
        let entry = reader
            .entry(game)
            .map_err(|e| format!("entry {game}: {e}"))?;
        // The five names for this game (the namebase resolves the ids).
        // (The per-name token memo is the full-mode twin's optimisation;
        // the fast mode re-tokenizes per game — the namebase names are
        // short and the memo's clone cost would dominate here.)
        let names = [
            reader.namebase.white(entry.white_id),
            reader.namebase.black(entry.black_id),
            reader.namebase.event(entry.event_id),
            reader.namebase.site(entry.site_id),
            reader.namebase.round(entry.round_id),
        ];
        // Count the terms for this game (a term may occur in several names).
        let mut counts: HashMap<String, u32> = HashMap::new();
        for name in &names {
            for t in tokenize(name) {
                *counts.entry(t).or_insert(0) += 1;
            }
        }
        for (term, tf) in counts {
            terms.entry(term).or_default().push(Posting { game, tf });
        }
        if progress.is_some() && game % window == 0 && game > 0 {
            if let Some(tx) = progress.as_ref() {
                let _ = tx.send(BuildProgress::Tick(game));
            }
        }
    }
    if let Some(tx) = progress.as_ref() {
        let _ = tx.send(BuildProgress::Tick(n));
    }
    let idx = WordIndex {
        built_for_games: total,
        mode: "fast".to_string(),
        terms,
    };
    if let Some(tx) = progress.as_ref() {
        let _ = tx.send(BuildProgress::Done {
            games: total,
            mode: "fast",
        });
    }
    idx.save(stem)?;
    Ok(idx)
}

/// The FULL builder (the sign-off's answer 1, full mode — the
/// annotated-store answer): ONE decode pass per game (`read_game`),
/// indexing the namebase text (Event / Site / White / Black / Round) +
/// the EXTRA blob tags (everything beyond the standard + Elo tags the
/// reader reconstructs — the Opening, Annotator, Source, ...) + the
/// COMMENTS. Same posting-file format (`mode full`); the index is keyed
/// to the FULL game count (a `limit` prefix build is for tests — the
/// sidecar's game count must match the store for freshness).
///
/// The per-name token memo (handoff.md's note) is the optimisation for
/// the repeated namebase strings: the decode re-reads the SAME names
/// game after game (a few thousand distinct players/events/sites in a
/// whole corpus), and the tokenization is memoised by name id — the
/// counts merge the per-name token lists instead of re-tokenizing.
/// `progress` is polled at window boundaries (the build job's pattern;
/// `None` for the headless CLI). `limit` bounds the games indexed
/// (`None` = the whole store).
pub fn build_full(
    reader: &mut Si5Reader,
    stem: &str,
    progress: Option<std::sync::mpsc::Sender<BuildProgress>>,
    limit: Option<u64>,
) -> Result<WordIndex, String> {
    let total = reader.game_count();
    let n = limit.unwrap_or(total).min(total);
    // term -> the postings (game indices in order, tf per game).
    let mut terms: HashMap<String, Vec<Posting>> = HashMap::new();
    // The per-name token memo (handoff.md's note): the decode re-reads
    // the SAME namebase strings game after game (a few thousand distinct
    // players/events/sites across a whole corpus), so each name's tokens
    // are computed ONCE per name id and merged into the game's counts.
    // Keyed (slot, id) — the five slots (white/black/event/site/round)
    // can reuse the same id value.
    let mut memo: HashMap<(u8, u32), Vec<String>> = HashMap::new();
    let window = 100_000u64;
    let mut decode_errors = 0u64;
    for game in 0..n {
        // The decode pass: the extra tags + the comments live in the
        // blob; the standard tags are reconstructed from the index +
        // the namebase.
        let decoded = match reader.read_game(game) {
            Ok(d) => d,
            // A corrupt game is SKIPPED and counted (the reader records
            // the corpus's own damage — the scan measured ~0.05%); the
            // build continues. Recorded, never fatal.
            Err(_e) => {
                decode_errors += 1;
                continue;
            }
        };
        let entry = decoded.entry;
        // The five namebase names, tokenized ONCE per (slot, id) (the
        // memo); the counts merge the per-name token lists.
        let mut counts: HashMap<String, u32> = HashMap::new();
        let ids: [(u8, u32); 5] = [
            (0, entry.white_id),
            (1, entry.black_id),
            (2, entry.event_id),
            (3, entry.site_id),
            (4, entry.round_id),
        ];
        for (slot, id) in ids {
            let tokens = memo.entry((slot, id)).or_insert_with(|| {
                let name = match slot {
                    0 => reader.namebase.white(id),
                    1 => reader.namebase.black(id),
                    2 => reader.namebase.event(id),
                    3 => reader.namebase.site(id),
                    _ => reader.namebase.round(id),
                };
                tokenize(&name)
            });
            for t in tokens {
                *counts.entry(t.clone()).or_insert(0) += 1;
            }
        }
        // The EXTRA blob tags: everything the reader reconstructs beyond
        // the standard + Elo tags (the Opening when present, Annotator,
        // Variation, Source, ...). Index the tag NAME + VALUE (the
        // Opening's name is the fixed "Opening"; the value is the text).
        for (name, value) in &decoded.tags {
            match name.as_str() {
                "Event" | "Site" | "Date" | "Round" | "White" | "Black" | "Result" | "WhiteElo"
                | "BlackElo" => continue,
                _ => {
                    for t in tokenize(value) {
                        *counts.entry(t).or_insert(0) += 1;
                    }
                }
            }
        }
        // The comments (the annotated stores' real payload).
        for c in &decoded.comments {
            for t in tokenize(c) {
                *counts.entry(t).or_insert(0) += 1;
            }
        }
        for (term, tf) in counts {
            terms.entry(term).or_default().push(Posting { game, tf });
        }
        if progress.is_some() && game % window == 0 && game > 0 {
            if let Some(tx) = progress.as_ref() {
                let _ = tx.send(BuildProgress::Tick(game));
            }
        }
    }
    if decode_errors > 0 {
        eprintln!("build_full: skipped {decode_errors} corrupt game(s)");
    }
    if let Some(tx) = progress.as_ref() {
        let _ = tx.send(BuildProgress::Tick(n));
    }
    let idx = WordIndex {
        built_for_games: total,
        mode: "full".to_string(),
        terms,
    };
    if let Some(tx) = progress.as_ref() {
        let _ = tx.send(BuildProgress::Done {
            games: total,
            mode: "full",
        });
    }
    idx.save(stem)?;
    Ok(idx)
}

impl WordIndex {
    /// Write the index to its sidecar (the term-sorted posting file).
    pub fn save(&self, stem: &str) -> Result<(), String> {
        let path = wordindex_path(stem);
        self.save_at(&path)
    }

    /// Write to an explicit path.
    pub fn save_at(&self, path: &Path) -> Result<(), String> {
        let mut out = String::with_capacity(1 << 20);
        out.push_str("pgnreader-si5-wordindex v1\n");
        out.push_str(&format!("games {}\n", self.built_for_games));
        out.push_str(&format!("mode {}\n", self.mode));
        // The terms sorted (the file's contract).
        let mut terms: Vec<(&String, &Vec<Posting>)> = self.terms.iter().collect();
        terms.sort_by(|a, b| a.0.cmp(b.0));
        for (term, postings) in terms {
            out.push_str(term);
            out.push('\t');
            let mut prev = 0u64;
            for (i, p) in postings.iter().enumerate() {
                if i > 0 {
                    out.push(' ');
                }
                let delta = p.game - prev;
                prev = p.game;
                if p.tf > 1 {
                    out.push_str(&format!("{delta}:{}", p.tf));
                } else {
                    out.push_str(&delta.to_string());
                }
            }
            out.push('\n');
        }
        std::fs::write(path, out).map_err(|e| format!("write {}: {e}", path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The temp-dir discipline (the si5_import tests' pattern): unique per
    /// call, PID + nanos + a counter (a PID-only dir under /tmp collided
    /// with the MEGA import's files once).
    fn unique_test_dir(tag: &str) -> std::path::PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("si5-wi-{tag}-{}-{nanos}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// The tokenizer: lowercase, word boundaries, < 2 chars dropped,
    /// stopwords dropped.
    #[test]
    fn tokenizer_rules() {
        let t = tokenize("The 3rd Chennai OPEN — vs. von dem, a1 bC42");
        // "the" + "von" + "dem" + "a" are stopwords; "3rd" -> "3rd" (>= 2);
        // "a1" -> "a1"; "bC42" -> "bc42"; the em-dash splits.
        assert!(t.contains(&"3rd".to_string()));
        assert!(t.contains(&"chennai".to_string()));
        assert!(t.contains(&"open".to_string()));
        assert!(t.contains(&"bc42".to_string()));
        assert!(!t.contains(&"the".to_string()));
        assert!(!t.contains(&"von".to_string()));
        assert!(!t.contains(&"a".to_string()));
        assert!(!t.iter().any(|x| x.len() < 2));
    }

    /// The posting-file round-trip: save -> load == the same terms +
    /// postings (the delta encoding decodes back exactly).
    #[test]
    fn posting_file_roundtrips() {
        let dir = unique_test_dir("roundtrip");
        let stem = dir.join("db").to_string_lossy().to_string();
        let mut terms: HashMap<String, Vec<Posting>> = HashMap::new();
        terms.insert(
            "chennai".into(),
            vec![
                Posting { game: 0, tf: 1 },
                Posting { game: 5, tf: 2 },
                Posting { game: 100, tf: 1 },
            ],
        );
        terms.insert("open".into(), vec![Posting { game: 5, tf: 1 }]);
        terms.insert("zzz".into(), vec![]);
        let idx = WordIndex {
            built_for_games: 13_479_096,
            mode: "fast".into(),
            terms,
        };
        idx.save(&stem).expect("save");
        let loaded = WordIndex::load(&stem).expect("load").expect("present");
        assert_eq!(loaded.built_for_games, 13_479_096);
        assert_eq!(loaded.mode, "fast");
        assert_eq!(loaded.terms.len(), 3);
        assert_eq!(
            loaded.terms["chennai"],
            vec![
                Posting { game: 0, tf: 1 },
                Posting { game: 5, tf: 2 },
                Posting { game: 100, tf: 1 },
            ]
        );
        assert_eq!(loaded.terms["open"], vec![Posting { game: 5, tf: 1 }]);
        assert!(loaded.terms["zzz"].is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The stale check: the index records the game count it was built for;
    /// a mismatch (an import appended games) = stale.
    #[test]
    fn stale_detection() {
        let idx = WordIndex {
            built_for_games: 100,
            mode: "fast".into(),
            terms: HashMap::new(),
        };
        assert!(!idx.is_stale_for(100));
        assert!(idx.is_stale_for(101), "an appended game = stale");
        assert!(idx.is_stale_for(99));
    }

    /// The query: AND by default (every term), the OR fallback when AND is
    /// empty, the ranking (matched-term count, then tf).
    #[test]
    fn query_and_or_ranking() {
        let mut terms: HashMap<String, Vec<Posting>> = HashMap::new();
        terms.insert(
            "chennai".into(),
            vec![
                Posting { game: 1, tf: 1 },
                Posting { game: 2, tf: 1 },
                Posting { game: 3, tf: 1 },
            ],
        );
        terms.insert(
            "open".into(),
            vec![Posting { game: 2, tf: 1 }, Posting { game: 3, tf: 3 }],
        );
        terms.insert("memorial".into(), vec![Posting { game: 9, tf: 1 }]);
        let idx = WordIndex {
            built_for_games: 10,
            mode: "fast".into(),
            terms,
        };
        // AND: chennai + open -> games 2, 3; game 3 ranks first (tf 4 vs 2).
        assert_eq!(idx.query("chennai open", 10), vec![3, 2]);
        // OR fallback: a term AND with a term that shares nothing -> the OR
        // union (chennai + memorial share no game; AND is empty -> OR).
        let r = idx.query("chennai memorial", 10);
        assert!(r.contains(&1) && r.contains(&9), "the OR fallback: {r:?}");
        // A single term.
        assert_eq!(idx.query("memorial", 10), vec![9]);
        // An empty / stopword-only query.
        assert!(idx.query("the and of", 10).is_empty());
        assert!(idx.query("", 10).is_empty());
        // The limit caps the result.
        assert_eq!(idx.query("chennai", 2).len(), 2);
    }

    /// The FULL build over a synthetic store WITH a comment + an extra
    /// tag (the driver stores both — `PgnMove.comment` round-trips through
    /// the writer's comment slot, the extra tags through the blob):
    /// build_full indexes them, the query finds them, the mode header
    /// says "full", and a `limit` prefix build only covers the prefix.
    #[test]
    fn full_build_indexes_comments_and_extra_tags() {
        let text = "[Event \"Chennai Open\"]\n[Site \"Chennai\"]\n[Date \"2026.01.01\"]\n\
                    [Round \"-\"]\n[White \"alice\"]\n[Black \"bob\"]\n\
                    [Annotator \"silman\"]\n[Result \"1-0\"]\n\n\
                    1. e4 e5 {a brilliant save} 2. Nf3 Nc6 1-0\n\n\
                    [Event \"Memorial\"]\n[Site \"Berlin\"]\n[Date \"2026.01.02\"]\n\
                    [Round \"-\"]\n[White \"carol\"]\n[Black \"dave\"]\n[Result \"0-1\"]\n\n\
                    1. d4 d5 0-1\n\n";
        let dir = unique_test_dir("fullbuild");
        let pgn = dir.join("in.pgn");
        std::fs::write(&pgn, text).unwrap();
        let stem = dir.join("db").to_string_lossy().to_string();
        crate::si5_import::import_pgn_to_si5(&pgn, &stem, None).expect("import");

        let mut reader = crate::si5::Si5Reader::open(&stem).expect("open");
        let idx = build_full(&mut reader, &stem, None, None).expect("build");
        assert_eq!(idx.built_for_games, 2);
        assert_eq!(idx.mode, "full");

        // The round-trip through the sidecar: the mode header says full.
        let loaded = WordIndex::load(&stem).expect("load").expect("present");
        assert_eq!(loaded.mode, "full");
        assert_eq!(loaded.terms.len(), idx.terms.len());

        // The COMMENT's text is indexed (the full build's payload).
        assert_eq!(loaded.query("brilliant", 10), vec![0]);
        assert_eq!(loaded.query("save", 10), vec![0]);
        // The EXTRA tag's value is indexed.
        assert_eq!(loaded.query("silman", 10), vec![0]);
        // The namebase text still is (the fast build's text is a subset).
        assert_eq!(loaded.query("chennai", 10), vec![0]);
        assert_eq!(loaded.query("memorial", 10), vec![1]);
        // A term from neither game finds nothing.
        assert!(loaded.query("zzznomatch", 10).is_empty());

        // The LIMIT prefix: a fresh store + a prefix build covers only
        // game 0 (game 1's terms are absent; the index still records the
        // FULL game count so the staleness check stays exact).
        let stem2 = dir.join("db2").to_string_lossy().to_string();
        let pgn2 = dir.join("in2.pgn");
        std::fs::write(&pgn2, text).unwrap();
        crate::si5_import::import_pgn_to_si5(&pgn2, &stem2, None).expect("import2");
        let mut reader2 = crate::si5::Si5Reader::open(&stem2).expect("open2");
        let idx2 = build_full(&mut reader2, &stem2, None, Some(1)).expect("build2");
        assert_eq!(idx2.built_for_games, 2, "keyed to the FULL count");
        assert!(!idx2.is_stale_for(2));
        assert_eq!(idx2.query("brilliant", 10), vec![0]);
        assert!(
            idx2.query("memorial", 10).is_empty(),
            "the prefix build never saw game 1"
        );

        std::fs::remove_dir_all(&dir).ok();
    }

    /// The FAST build over a synthetic store (the driver-built fixture):
    /// the index covers the namebase text, the round-trip holds, and the
    /// query finds the games.
    #[test]
    fn fast_build_over_a_synthetic_store() {
        let text =
            "[Event \"Chennai Open\"]\n[Site \"Chennai\"]\n[Date \"2026.01.01\"]\n[Round \"-\"]\n\
                    [White \"alice\"]\n[Black \"bob\"]\n[Result \"1-0\"]\n\n1. e4 e5 1-0\n\n\
                    [Event \"Memorial\"]\n[Site \"Berlin\"]\n[Date \"2026.01.02\"]\n[Round \"-\"]\n\
                    [White \"carol\"]\n[Black \"dave\"]\n[Result \"0-1\"]\n\n1. d4 d5 0-1\n\n";
        let dir = unique_test_dir("fastbuild");
        let pgn = dir.join("in.pgn");
        std::fs::write(&pgn, text).unwrap();
        let stem = dir.join("db").to_string_lossy().to_string();
        crate::si5_import::import_pgn_to_si5(&pgn, &stem, None).expect("import");

        let mut reader = crate::si5::Si5Reader::open(&stem).expect("open");
        let idx = build_fast(&mut reader, &stem, None, None).expect("build");
        assert_eq!(idx.built_for_games, 2);
        assert_eq!(idx.mode, "fast");

        // The round-trip through the sidecar.
        let loaded = WordIndex::load(&stem).expect("load").expect("present");
        assert_eq!(loaded.terms.len(), idx.terms.len());

        // The query finds the right games.
        let r = loaded.query("chennai", 10);
        assert_eq!(r, vec![0], "chennai is game 0's event + site");
        let r = loaded.query("memorial", 10);
        assert_eq!(r, vec![1]);
        let r = loaded.query("alice", 10);
        assert_eq!(r, vec![0]);
        // AND across games: chennai + alice -> game 0 only.
        assert_eq!(loaded.query("chennai alice", 10), vec![0]);

        std::fs::remove_dir_all(&dir).ok();
    }
}
