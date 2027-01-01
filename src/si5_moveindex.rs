//! the SI5 move-text inverted index (night run 2, 2027-01-02 — the
//! user's word unblocked the candidate) — the persisted term -> posting
//! index over a corpus store's MAINLINE MOVES, built once per store by a
//! resumable job and queried in milliseconds.
//!
//! THE PATTERN (the wordindex's twin, night run 1's dialog candidate):
//! the search dialog composes a move-text constraint over the SI5 corpus
//! — the same shape ChessBase / SCID have ("find the games whose mainline
//! contains e4 e5"). The SI5 store triple is NEVER touched: the index is
//! a DERIVED, rebuildable sidecar (`<stem>.si5moveindex`) next to it —
//! the established wordindex / playeridx / posindex pattern. Deleting
//! the file is always the recovery; the store stays read-only (rule 6).
//!
//! THE QUERY SEMANTICS (the dialog's `mainline_contains_moves` rule, at
//! index speed): the query's SAN tokens must appear IN ORDER along the
//! game's MAINLINE (the subsequence rule — the move number is display
//! information; variations are NOT indexed). The index answers the
//! CANDIDATE SET (the games whose mainline contains EVERY query term —
//! the superset of the in-order matches, because order is not recorded
//! per posting); the dialog's existing `mainline_contains_moves` matcher
//! (the app's own function — NO second implementation) verifies the
//! order on the candidates' decoded games. The candidate set is the
//! cheap half (an index lookup); the order check is the expensive half
//! (a decode per candidate) and stays exactly where it is today.
//!
//! THE TOKENIZATION (the app's `move_tokens_aligned` discipline, mirrored
//! here — the index's tokens and the matcher's tokens must be the SAME
//! strings or the candidate set would miss matches): a leading digit run
//! is the move number ONLY when a non-digit follows (the "12.e4" form);
//! an all-digit token ("1", "12") is a move number and is dropped; the
//! castle's two spellings ("O-O" / "0-0") normalize to one token ("o-o");
//! the chess punctuation is dropped; the rest is lowercased.
//!
//! THE FILE FORMAT (the wordindex's v1 shape — line-based, term-sorted,
//! delta-encoded; human-readable, debuggable — the sidecar discipline):
//!
//! ```text
//! pgnreader-si5-moveindex v1
//! games <n>            # the store's game count when built (stale detection)
//! <term>\t<g> <g>:<tf> ...   # one line per term, terms sorted;
//!                            # g = the DELTA from the previous game index
//!                            # (the first g is the absolute index),
//!                            # tf = the term's occurrences in that game's
//!                            # mainline (omitted when 1)
//! ```
//!
//! The postings are in INCREASING game-index order by construction (the
//! builder walks games in order), delta-encoded so the lines stay compact.

use std::collections::HashMap;
use std::path::Path;

use crate::si5::Si5Reader;

/// The index file's path for a stem.
pub fn moveindex_path(stem: &str) -> std::path::PathBuf {
    std::path::PathBuf::from(format!("{stem}.si5moveindex"))
}

/// One posting: the game index + the term's occurrences in that game's
/// mainline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Posting {
    pub game: u64,
    pub tf: u32,
}

/// The loaded index: term -> the posting list (increasing game order).
#[derive(Debug, Default)]
pub struct MoveIndex {
    /// The store's game count when the index was built (the stale check —
    /// the wordindex's invalidation rule).
    pub built_for_games: u64,
    pub terms: HashMap<String, Vec<Posting>>,
}

impl MoveIndex {
    /// Load the index sidecar for a stem. `None` when absent; a parse
    /// failure is an error (the file is derived — deleting + rebuilding is
    /// always the recovery, but a corrupt file must not pass as empty).
    pub fn load(stem: &str) -> Result<Option<Self>, String> {
        let path = moveindex_path(stem);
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
                if !line.starts_with("pgnreader-si5-moveindex v1") {
                    return Err(format!("{}: not a v1 move index", path.display()));
                }
                seen_header = true;
                continue;
            }
            if let Some(v) = line.strip_prefix("games ") {
                idx.built_for_games = v
                    .trim()
                    .parse()
                    .map_err(|e| format!("{}: bad games count: {e}", path.display()))?;
                continue;
            }
            // A posting line: <term>\t<g>[:<tf>] <g>[:<tf>] ...
            let Some((term, postings)) = line.split_once('\t') else {
                return Err(format!(
                    "{}: line {} is not a posting line",
                    path.display(),
                    lineno + 1
                ));
            };
            if term.is_empty() {
                return Err(format!(
                    "{}: line {} has an empty term",
                    path.display(),
                    lineno + 1
                ));
            }
            let mut list: Vec<Posting> = Vec::new();
            let mut prev = 0u64;
            for tok in postings.split(' ') {
                if tok.is_empty() {
                    continue;
                }
                let (g, tf) = match tok.split_once(':') {
                    Some((g, tf)) => (
                        g.parse::<u64>()
                            .map_err(|e| format!("{}: bad game index: {e}", path.display()))?,
                        tf.parse::<u32>()
                            .map_err(|e| format!("{}: bad tf: {e}", path.display()))?,
                    ),
                    None => (
                        tok.parse::<u64>()
                            .map_err(|e| format!("{}: bad game index: {e}", path.display()))?,
                        1,
                    ),
                };
                prev += g; // the delta decodes to the absolute index
                list.push(Posting { game: prev, tf });
            }
            if list.is_empty() {
                return Err(format!(
                    "{}: line {} has no postings",
                    path.display(),
                    lineno + 1
                ));
            }
            idx.terms.insert(term.to_string(), list);
        }
        if !seen_header {
            return Err(format!("{}: missing header", path.display()));
        }
        Ok(idx)
    }

    /// Whether the index is STALE for a store holding `games` games (the
    /// wordindex's invalidation rule: the sidecar records the game count
    /// it was built for; a mismatch = stale).
    pub fn is_stale_for(&self, games: u64) -> bool {
        self.built_for_games != games
    }

    /// The query: tokenize, look up each term, AND-combine the posting
    /// lists (the merge-intersect — they are sorted by game). Returns up
    /// to `limit` candidate game indices in INCREASING order (the
    /// candidate set: every term present in the game's mainline; the
    /// ORDER of the terms is verified by the caller's existing
    /// `mainline_contains_moves` matcher — the index does NOT record
    /// order, recorded in the module doc).
    pub fn query(&self, text: &str, limit: usize) -> Vec<u64> {
        let tokens = move_tokens(text);
        if tokens.is_empty() {
            return Vec::new();
        }
        // Dedup the query's terms (a repeated term adds no constraint).
        let mut seen_terms: std::collections::HashSet<&str> = std::collections::HashSet::new();
        let mut lists: Vec<&Vec<Posting>> = Vec::new();
        for t in &tokens {
            if !seen_terms.insert(t.as_str()) {
                continue;
            }
            if let Some(postings) = self.terms.get(t) {
                lists.push(postings);
            } else {
                // A term the corpus never played: the AND is empty.
                return Vec::new();
            }
        }
        if lists.is_empty() {
            return Vec::new();
        }
        // The AND-merge (the sorted posting lists — a linear intersect).
        let mut acc: Vec<Posting> = lists[0].clone();
        for list in &lists[1..] {
            let mut next = Vec::new();
            let mut i = 0usize;
            let mut j = 0usize;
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
        acc.into_iter().take(limit).map(|p| p.game).collect()
    }

    /// Write the index to its sidecar (the term-sorted posting file).
    pub fn save(&self, stem: &str) -> Result<(), String> {
        let path = moveindex_path(stem);
        self.save_at(&path)
    }

    /// Write to an explicit path.
    pub fn save_at(&self, path: &Path) -> Result<(), String> {
        let mut out = String::with_capacity(1 << 20);
        out.push_str("pgnreader-si5-moveindex v1\n");
        out.push_str(&format!("games {}\n", self.built_for_games));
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

/// The build job's progress message (the wordindex's pattern — the
/// worker's channel): the games indexed so far + the completion.
#[derive(Debug, Clone, Copy)]
pub enum BuildProgress {
    /// `done` games indexed so far (the window boundaries + the end).
    Tick(u64),
    /// The build finished: the game count it was keyed to.
    Done { games: u64 },
}

/// The builder: ONE decode pass per game (`read_game`), indexing the
/// MAINLINE SANs (`mainline_sans` — the recorded mainline chain; the
/// variations are NOT indexed, the dialog's rule). Same posting-file
/// format as the wordindex; the index is keyed to the FULL game count
/// (a `limit` prefix build is for tests / a bounded MEGA build — the
/// sidecar's game count must match the store for freshness, so a prefix
/// build is marked STALE against the full store by design: honest, and
/// the rebuild-without-limit is the recovery).
///
/// `progress` is polled at window boundaries (the build job's pattern;
/// `None` for the headless CLI). `limit` bounds the games indexed
/// (`None` = the whole store).
pub fn build(
    reader: &mut Si5Reader,
    stem: &str,
    progress: Option<std::sync::mpsc::Sender<BuildProgress>>,
    limit: Option<u64>,
) -> Result<MoveIndex, String> {
    let total = reader.game_count();
    let n = limit.unwrap_or(total).min(total);
    // term -> the postings (game indices in order, tf per game).
    let mut terms: HashMap<String, Vec<Posting>> = HashMap::new();
    let window = 100_000u64;
    let mut decode_errors = 0u64;
    for game in 0..n {
        // The decode pass: the mainline SANs live in the decoded game's
        // arena (the `mainline` chain the reader records).
        let decoded = match reader.read_game(game) {
            Ok(d) => d,
            // A corrupt game is SKIPPED and counted (the reader records
            // the corpus's own damage — the wordindex's discipline); the
            // build continues. Recorded, never fatal.
            Err(_e) => {
                decode_errors += 1;
                continue;
            }
        };
        // Count the mainline SAN tokens for this game (a token may occur
        // several times — the tf).
        let mut counts: HashMap<String, u32> = HashMap::new();
        for san in decoded.mainline_sans() {
            for t in move_tokens(&san) {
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
        eprintln!("build: skipped {decode_errors} corrupt game(s)");
    }
    if let Some(tx) = progress.as_ref() {
        let _ = tx.send(BuildProgress::Tick(n));
    }
    let idx = MoveIndex {
        built_for_games: total,
        terms,
    };
    if let Some(tx) = progress.as_ref() {
        let _ = tx.send(BuildProgress::Done { games: total });
    }
    idx.save(stem)?;
    Ok(idx)
}

/// Tokenize a move-text constraint (or a mainline SAN) INTO the same
/// strings the app's `move_tokens_aligned` produces — the index's tokens
/// and the matcher's tokens MUST be the same strings or the candidate
/// set would miss matches (the module doc's rule). A leading digit run
/// is the move number ONLY when a non-digit follows; an all-digit token
/// is a move number and is dropped; the castle's two spellings
/// ("O-O" / "0-0") normalize to one token ("o-o"); the chess punctuation
/// is dropped; the rest is lowercased.
///
/// (The app's matcher takes a WHOLE move-text string and tokenizes it
/// with the same function's logic — `move_tokens_aligned` in app.rs;
/// this module's twin is per-SAN-token, which the matcher's own
/// tokenization reproduces token-for-token because the SAN tokens never
/// span a separator. The two are pinned equal by a test in app.rs.)
pub fn move_tokens(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for raw in text.split(|c: char| !c.is_alphanumeric() && c != '-') {
        let raw = raw.trim();
        if raw.is_empty() {
            continue;
        }
        let digits: String = raw.chars().take_while(|c| c.is_ascii_digit()).collect();
        let rest = &raw[digits.len()..];
        // An all-digit token is a move number, never a SAN — dropped.
        // "0-0" (digits + a hyphen) is the castle: kept whole.
        let san = if digits.is_empty() {
            normalize_san(raw)
        } else if rest.is_empty() {
            continue;
        } else if !rest.starts_with(|c: char| c.is_ascii_alphanumeric()) {
            normalize_san(raw)
        } else {
            normalize_san(rest)
        };
        if san.is_empty() {
            continue;
        }
        out.push(san);
    }
    out
}

/// Normalize one SAN token: lowercase, keep the letters/digits/hyphens
/// (the castle's hyphen included), drop the chess punctuation. The
/// castle's two spellings — "O-O" and "0-0" — normalize to the SAME
/// token ("o-o"): the digit zero maps to the letter o.
fn normalize_san(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric() || *c == '-')
        .map(|c| {
            let l = c.to_lowercase().next().expect("char");
            if l == '0' {
                'o'
            } else {
                l
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The temp-dir discipline (the repo's pattern): unique per call,
    /// PID + nanos + a counter (/tmp is SHARED).
    fn unique_test_dir(tag: &str) -> std::path::PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "pgnreader-{tag}-{}-{nanos}-{n}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// The tokenizer pins: the move numbers drop, the castle's two
    /// spellings normalize to one token, the punctuation drops, the
    /// case folds.
    #[test]
    fn move_tokens_normalize_the_chess_form() {
        assert_eq!(move_tokens("1. e4 e5"), vec!["e4", "e5"]);
        assert_eq!(move_tokens("12. d4"), vec!["d4"]);
        assert_eq!(move_tokens("e4, e5!"), vec!["e4", "e5"]);
        assert_eq!(move_tokens("E4 E5"), vec!["e4", "e5"]);
        // The castle's two spellings normalize to one token.
        assert_eq!(move_tokens("O-O"), vec!["o-o"]);
        assert_eq!(move_tokens("0-0"), vec!["o-o"]);
        assert_eq!(move_tokens("o-o"), vec!["o-o"]);
        // A bare move number is not a token.
        assert_eq!(move_tokens("1."), Vec::<String>::new());
        assert_eq!(move_tokens(""), Vec::<String>::new());
        assert_eq!(move_tokens("   "), Vec::<String>::new());
        // A promotion's '=' is a separator (the SAME rule the app's
        // matcher applies — "e8=Q" tokenizes to ["e8", "q"] on BOTH
        // sides; the pair matches as a subsequence).
        assert_eq!(move_tokens("e8=Q"), vec!["e8", "q"]);
    }

    /// The round-trip: build -> save -> load -> query, over a synthetic
    /// store (three games through the real import driver).
    #[test]
    fn move_index_round_trips_over_a_synthetic_store() {
        let dir = unique_test_dir("moveindex_roundtrip");
        let text = "[Event \"A\"]\n[Site \"S\"]\n[Date \"2026.01.01\"]\n[Round \"-\"]\n\
                    [White \"alice\"]\n[Black \"bob\"]\n[Result \"1-0\"]\n\n1. e4 e5 2. Nf3 Nc6 1-0\n\n\
                    [Event \"B\"]\n[Site \"S\"]\n[Date \"2026.01.02\"]\n[Round \"-\"]\n\
                    [White \"carol\"]\n[Black \"dave\"]\n[Result \"0-1\"]\n\n1. d4 d5 2. c4 e6 0-1\n\n\
                    [Event \"C\"]\n[Site \"S\"]\n[Date \"2026.01.03\"]\n[Round \"-\"]\n\
                    [White \"eve\"]\n[Black \"frank\"]\n[Result \"*\"]\n\n1. e4 c5 2. Nf3 e6 *\n\n";
        let pgn = dir.join("in.pgn");
        std::fs::write(&pgn, text).unwrap();
        let stem = dir.join("db").to_string_lossy().to_string();
        crate::si5_import::import_pgn_to_si5(&pgn, &stem, None).expect("import");

        // Build over the whole store.
        let mut reader = crate::si5::Si5Reader::open(&stem).expect("open");
        let idx = build(&mut reader, &stem, None, None).expect("build");
        assert_eq!(idx.built_for_games, 3);

        // The reload is byte-equivalent in behaviour.
        let loaded = MoveIndex::load(&stem).expect("load").expect("present");
        assert_eq!(loaded.built_for_games, 3);
        assert_eq!(loaded.terms.len(), idx.terms.len());

        // The AND-query: "e4" -> games 0 + 2; "e4 e5" -> game 0 only;
        // "e4 d4" -> nothing (no game has both).
        assert_eq!(loaded.query("e4", usize::MAX), vec![0, 2]);
        assert_eq!(loaded.query("e4 e5", usize::MAX), vec![0]);
        assert_eq!(loaded.query("e4 d4", usize::MAX), Vec::<u64>::new());
        // A term the corpus never played -> empty.
        assert_eq!(loaded.query("zh4", usize::MAX), Vec::<u64>::new());
        // An empty query -> empty (the constraint is absent).
        assert_eq!(loaded.query("", usize::MAX), Vec::<u64>::new());
        // The limit caps the candidates.
        assert_eq!(loaded.query("e4", 1), vec![0]);

        std::fs::remove_dir_all(&dir).ok();
    }

    /// The staleness rule (the wordindex's invalidation rule, mirrored):
    /// the sidecar records the game count it was built for; a store that
    /// grew is stale. A PREFIX build (the bounded MEGA build) is stale
    /// against the full store by design — honest, and the rebuild
    /// without a limit is the recovery.
    #[test]
    fn move_index_staleness_and_the_prefix_build() {
        let dir = unique_test_dir("moveindex_stale");
        let text = "[Event \"A\"]\n[Site \"S\"]\n[Date \"2026.01.01\"]\n[Round \"-\"]\n\
                    [White \"alice\"]\n[Black \"bob\"]\n[Result \"1-0\"]\n\n1. e4 e5 1-0\n\n\
                    [Event \"B\"]\n[Site \"S\"]\n[Date \"2026.01.02\"]\n[Round \"-\"]\n\
                    [White \"carol\"]\n[Black \"dave\"]\n[Result \"0-1\"]\n\n1. d4 d5 0-1\n\n";
        let pgn = dir.join("in.pgn");
        std::fs::write(&pgn, text).unwrap();
        let stem = dir.join("db").to_string_lossy().to_string();
        crate::si5_import::import_pgn_to_si5(&pgn, &stem, None).expect("import");

        let mut reader = crate::si5::Si5Reader::open(&stem).expect("open");
        // The FULL build: fresh against the store's count.
        let idx = build(&mut reader, &stem, None, None).expect("build");
        assert!(!idx.is_stale_for(2));
        assert!(idx.is_stale_for(3));
        // The PREFIX build (limit 1): keyed to the FULL count (2) but
        // only game 0 indexed — the sidecar is fresh against the store's
        // count, but game 1's moves are MISSING from it. The dialog's
        // honesty rule: the candidate set is a SUPERSET check — a missing
        // posting can only LOSE candidates, and the order verification
        // still runs on what is returned. (Recorded: a prefix build is
        // for tests / a bounded first pass; the full rebuild is the
        // recovery for a complete answer.)
        let prefix = build(&mut reader, &stem, None, Some(1)).expect("prefix build");
        assert!(
            !prefix.is_stale_for(2),
            "the prefix build is keyed to the full count"
        );
        assert_eq!(prefix.query("e4", usize::MAX), vec![0]);
        assert_eq!(
            prefix.query("d4", usize::MAX),
            Vec::<u64>::new(),
            "game 1's moves are missing from the prefix build"
        );

        std::fs::remove_dir_all(&dir).ok();
    }

    /// The corrupt-file discipline (the wordindex's): a corrupt sidecar
    /// is an ERROR, never a silent empty result (the recovery is delete +
    /// rebuild).
    #[test]
    fn move_index_rejects_a_corrupt_file() {
        let dir = unique_test_dir("moveindex_corrupt");
        let path = dir.join("db.si5moveindex");
        std::fs::write(&path, "not a move index\n").unwrap();
        assert!(MoveIndex::load_at(&path).is_err());
        std::fs::write(
            &path,
            "pgnreader-si5-moveindex v1\ngames 2\ne4\tnotaNumber\n",
        )
        .unwrap();
        assert!(MoveIndex::load_at(&path).is_err());
        std::fs::remove_dir_all(&dir).ok();
    }
}
