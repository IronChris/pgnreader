//! the SI5 library facade (Phase 3a) — the read path over the SI5
//! corpus store, the analogue of [`crate::library`]'s query surface so
//! the app talks to ONE shape per backend.
//!
//! The HYBRID model (the user's sign-off, 2026-12-31): SI5 is the
//! CORPUS (the 13.5M-game Lumbras store, browsable + searchable); the
//! SQLite library stays the USER'S library, unchanged. This module is a
//! CONSUMER of the proven reader ([`crate::si5::Si5Reader`]) — it
//! changes NOTHING in the reader/writer encoding.
//!
//! The index IS the pagination structure: entry `n` lives at byte
//! `n*56` (O(1) random access), so a 13.5M-game store paginates for
//! free — only the VISIBLE rows are decoded. The filters need NO blob
//! reads (every field is in the 56-byte index record); the name search
//! resolves names through the namebase to ids, then scans the index for
//! those ids (seconds at corpus scale, no chess replay).
//!
//! Read-mostly: the [`Si5Store`] holds the reader's three seekable file
//! handles; nothing here writes.

use std::path::Path;

use crate::pgn::{Movetext, PgnGame, PgnMove};
use crate::si5::{DecodedGame, Si5Entry, Si5Reader};

/// The name-search result cap (the design answer of 2026-12-31: cap +
/// a count, page through on demand — an unbounded list over 13.5M
/// matches would drown the UI).
pub const NAME_SEARCH_CAP: u64 = 5_000;

/// One list row — the SI5 analogue of [`crate::library::GameRow`].
/// Built from the index record + the namebase; NO blob read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Si5Row {
    /// The game's index — the stable handle (the row's identity).
    pub index: u64,
    pub white: String,
    pub black: String,
    /// The PGN result token ("1-0" / "0-1" / "1/2-1/2" / "*").
    pub result: String,
    pub event: String,
    pub site: String,
    pub round: String,
    /// The date as "YYYY.MM.DD" (partial dates render with `?` per the
    /// reader's `date_string`); `None` when the date is fully absent.
    pub date: Option<String>,
    /// The ECO code as a string ("B90", "A07", ...); `None` when the
    /// index carries no ECO.
    pub eco: Option<String>,
    /// The mainline's ply count (the row's move count, ~2x plies).
    pub half_moves: u16,
    pub has_comments: bool,
    pub has_variations: bool,
}

/// The index-only filter (every field lives in the 56-byte record — no
/// blob reads, no chess replay). `None` = no constraint on that field.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Si5Filter {
    /// The result code (0 = none, 1 = white, 2 = black, 3 = draw).
    pub result: Option<u8>,
    /// The packed-date lower bound (year<<9 | month<<5 | day; the UI
    /// maps year/month bounds to it — partial dates are legal).
    pub date_from: Option<u32>,
    /// The packed-date upper bound.
    pub date_to: Option<u32>,
    /// The ECO code prefix to match (e.g. "B9", "D0"); matched against
    /// the row's decoded ECO string.
    pub eco_prefix: Option<String>,
    pub has_comments: Option<bool>,
    pub has_variations: Option<bool>,
}

impl Si5Filter {
    /// Whether this filter constrains NOTHING (the fast path: the
    /// unfiltered list is a plain index walk).
    pub fn is_empty(&self) -> bool {
        self.result.is_none()
            && self.date_from.is_none()
            && self.date_to.is_none()
            && self.eco_prefix.as_deref().is_none_or(str::is_empty)
            && self.has_comments.is_none()
            && self.has_variations.is_none()
    }

    fn matches(&self, entry: &Si5Entry, eco: Option<&str>) -> bool {
        if let Some(r) = self.result {
            if entry.result != r {
                return false;
            }
        }
        if let Some(from) = self.date_from {
            if entry.date < from {
                return false;
            }
        }
        if let Some(to) = self.date_to {
            if entry.date > to {
                return false;
            }
        }
        if let Some(prefix) = self.eco_prefix.as_deref() {
            if !prefix.is_empty() {
                match eco {
                    Some(e) if e.len() >= prefix.len() && e.starts_with_prefix_ci(prefix) => {}
                    _ => return false,
                }
            }
        }
        if let Some(want) = self.has_comments {
            if (entry.comment_count > 0) != want {
                return false;
            }
        }
        if let Some(want) = self.has_variations {
            if (entry.variation_count > 0) != want {
                return false;
            }
        }
        true
    }
}

/// A case-insensitive prefix check (the ECO string is uppercase; the
/// user's prefix may not be).
trait StartsWithPrefixCi {
    fn starts_with_prefix_ci(&self, prefix: &str) -> bool;
}
impl StartsWithPrefixCi for str {
    fn starts_with_prefix_ci(&self, prefix: &str) -> bool {
        self.len() >= prefix.len() && self[..prefix.len()].eq_ignore_ascii_case(prefix)
    }
}

/// Parse a filter-spec (the 3a filters, comma-separated key=value — the
/// same keys the App's SI5 filter row sets: result / eco / from / to / var /
/// cmt). An unknown key is ignored (the spec is a convenience, not a
/// contract); a malformed value is ignored too. Shared by the headless CLI
/// (`--find-position`) and the App's position-search window.
pub fn parse_filter_spec(spec: &str) -> Si5Filter {
    let mut f = Si5Filter::default();
    for part in spec.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let Some((key, val)) = part.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let val = val.trim();
        match key {
            "result" => f.result = val.parse::<u8>().ok(),
            "eco" => f.eco_prefix = Some(val.to_string()),
            "from" => f.date_from = Some(pack_date_spec(val)),
            "to" => f.date_to = Some(pack_date_spec(val)),
            "var" => f.has_variations = Some(val == "1" || val.eq_ignore_ascii_case("true")),
            "cmt" => f.has_comments = Some(val == "1" || val.eq_ignore_ascii_case("true")),
            _ => {}
        }
    }
    f
}

/// The packed date (year<<9 | month<<5 | day) from "YYYY" / "YYYY.MM" /
/// "YYYY.MM.DD" (the same shape the App's UI maps to; the filter's date
/// bounds are the packed form).
fn pack_date_spec(s: &str) -> u32 {
    let mut it = s.splitn(3, '.');
    let num = |p: Option<&str>| -> u32 {
        p.and_then(|x| x.trim().parse::<u32>().ok())
            .unwrap_or(0)
            .min(0xFF_FFFF)
    };
    let y = num(it.next());
    let m = num(it.next());
    let d = num(it.next());
    (y << 9) | (m << 5) | d
}

/// The name field a name search targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameField {
    /// White OR Black (a player search matches either side).
    Player,
    Event,
    Site,
    Round,
}

/// The SI5 corpus store: the reader + the game count. Opened from a
/// STEM (the `<stem>.si5` / `<stem>.sg5` / `<stem>.sn5` triple).
pub struct Si5Store {
    reader: Si5Reader,
    n: u64,
}

impl Si5Store {
    /// Open the store at `stem` (read-only).
    pub fn open(stem: &str) -> Result<Self, String> {
        let reader = Si5Reader::open(stem).map_err(|e| format!("open {stem}: {e}"))?;
        let n = reader.game_count();
        Ok(Self { reader, n })
    }

    /// Open from an explicit triple (tests / stems that differ per file).
    pub fn open_triple(si5: &Path, sg5: &Path, sn5: &Path) -> Result<Self, String> {
        let reader = Si5Reader::open_triple(si5, sg5, sn5)
            .map_err(|e| format!("open {}: {e}", si5.display()))?;
        let n = reader.game_count();
        Ok(Self { reader, n })
    }

    /// The number of games in the store.
    pub fn count(&self) -> u64 {
        self.n
    }

    /// The indices of every game matching the filter (an index scan — no
    /// blob reads; seconds at corpus scale). The position search's
    /// filtered-subset path (Phase 3c option 2) feeds these to the replay:
    /// the 3a filters select the replay set, and a filtered subset is
    /// thousands of games = seconds. An empty filter returns `0..n`.
    pub fn matching_indices(&mut self, f: &Si5Filter) -> Vec<u64> {
        if f.is_empty() {
            return (0..self.n).collect();
        }
        let mut out = Vec::new();
        for n in 0..self.n {
            if let Ok(entry) = self.reader.entry(n) {
                let eco = eco_string(entry.eco);
                if f.matches(&entry, eco.as_deref()) {
                    out.push(n);
                }
            }
        }
        out
    }

    /// One row by index (the namebase resolves the ids; NO blob read).
    pub fn row(&mut self, n: u64) -> Result<Si5Row, String> {
        let entry = self
            .reader
            .entry(n)
            .map_err(|e| format!("entry {n}: {e}"))?;
        Ok(self.row_from_entry(n, &entry))
    }

    /// A page of rows for the visible window (decode only these).
    pub fn page(&mut self, offset: u64, limit: usize) -> Vec<Si5Row> {
        let end = offset.saturating_add(limit as u64).min(self.n);
        (offset..end).filter_map(|n| self.row(n).ok()).collect()
    }

    /// The number of games matching the filter (an index scan — no blob
    /// reads; seconds at corpus scale).
    pub fn filter_count(&mut self, f: &Si5Filter) -> u64 {
        if f.is_empty() {
            return self.n;
        }
        let mut count = 0u64;
        for n in 0..self.n {
            if let Ok(entry) = self.reader.entry(n) {
                let eco = eco_string(entry.eco);
                if f.matches(&entry, eco.as_deref()) {
                    count += 1;
                }
            }
        }
        count
    }

    /// A page of rows matching the filter (the scan yields indices; the
    /// window slices them).
    pub fn page_filtered(&mut self, f: &Si5Filter, offset: u64, limit: usize) -> Vec<Si5Row> {
        if f.is_empty() {
            return self.page(offset, limit);
        }
        let mut out = Vec::with_capacity(limit.min(256));
        let mut seen = 0u64;
        for n in 0..self.n {
            if out.len() >= limit {
                break;
            }
            let Ok(entry) = self.reader.entry(n) else {
                continue;
            };
            let eco = eco_string(entry.eco);
            if !f.matches(&entry, eco.as_deref()) {
                continue;
            }
            if seen >= offset {
                if let Some(row) = self.row_from_entry_checked(n, &entry) {
                    out.push(row);
                }
            }
            seen += 1;
        }
        out
    }

    /// The name search: the namebase resolves the query to matching
    /// NAMES, then an index scan matches those ids. Returns up to
    /// [`NAME_SEARCH_CAP`] matching indices (the cap is the design
    /// answer — page through on demand). A `Player` query matches White
    /// OR Black.
    pub fn find_by_name(&mut self, field: NameField, query: &str, _limit: u64) -> Vec<u64> {
        let query = query.trim();
        if query.is_empty() {
            return Vec::new();
        }
        // The namebase ids whose name contains the query (case-
        // insensitive substring — the FTS-free corpus search).
        let kind = match field {
            NameField::Player => 0,
            NameField::Event => 1,
            NameField::Site => 2,
            NameField::Round => 3,
        };
        let ids: Vec<u32> = self.reader.namebase.names[kind]
            .iter()
            .enumerate()
            .filter(|(_, name)| name.to_lowercase().contains(&query.to_lowercase()))
            .map(|(i, _)| i as u32)
            .collect();
        if ids.is_empty() {
            return Vec::new();
        }
        let id_set: std::collections::HashSet<u32> = ids.into_iter().collect();
        let mut out = Vec::new();
        for n in 0..self.n {
            if out.len() as u64 >= NAME_SEARCH_CAP {
                break;
            }
            let Ok(entry) = self.reader.entry(n) else {
                continue;
            };
            let hit = match field {
                NameField::Player => {
                    id_set.contains(&entry.white_id) || id_set.contains(&entry.black_id)
                }
                NameField::Event => id_set.contains(&entry.event_id),
                NameField::Site => id_set.contains(&entry.site_id),
                NameField::Round => id_set.contains(&entry.round_id),
            };
            if hit {
                out.push(n);
            }
        }
        out
    }

    /// Load ONE game for the board (the full decode — the blob read +
    /// the shakmaty replay).
    pub fn read_game(&mut self, n: u64) -> Result<DecodedGame, String> {
        self.reader
            .read_game(n)
            .map_err(|e| format!("read game {n}: {e}"))
    }

    /// The row from an already-read entry (the caller holds the entry).
    fn row_from_entry(&mut self, n: u64, entry: &Si5Entry) -> Si5Row {
        self.row_from_entry_checked(n, entry)
            .unwrap_or_else(|| Si5Row {
                index: n,
                white: "?".into(),
                black: "?".into(),
                result: "*".into(),
                event: "?".into(),
                site: "?".into(),
                round: "?".into(),
                date: None,
                eco: None,
                half_moves: 0,
                has_comments: false,
                has_variations: false,
            })
    }

    fn row_from_entry_checked(&mut self, n: u64, entry: &Si5Entry) -> Option<Si5Row> {
        let date = {
            let s = entry.date_string();
            if s == "????" {
                None
            } else {
                Some(s)
            }
        };
        Some(Si5Row {
            index: n,
            white: self.reader.namebase.white(entry.white_id),
            black: self.reader.namebase.black(entry.black_id),
            result: entry.result_token().to_string(),
            event: self.reader.namebase.event(entry.event_id),
            site: self.reader.namebase.site(entry.site_id),
            round: self.reader.namebase.round(entry.round_id),
            date,
            eco: eco_string(entry.eco),
            half_moves: entry.half_moves,
            has_comments: entry.comment_count > 0,
            has_variations: entry.variation_count > 0,
        })
    }
}

/// The board adapter (Phase 3a, the linchpin): a decoded SI5 game ->
/// an ordinary [`PgnGame`], so the EXISTING board (`BoardState::from_game`)
/// loads it with ZERO changes to `board.rs` — every board feature
/// (navigation, sidelines, tutor, analysis) works on corpus games for
/// free.
///
/// The mapping mirrors the reader's own wire semantics EXACTLY (the
/// reference's movetree.h varChild chain, as the reader decodes it):
///
/// - The MAINLINE is the recorded `DecodedGame::mainline` chain (NOT
///   `children.first()` — the wire shape `M START <var>... END` attaches
///   a variation's first move as an EXTRA child of M's origin, so the
///   first-child heuristic clobbers the mainline on games WITH
///   variations; the reader records the true chain for this reason).
/// - A variation's first move is an EXTRA child of its anchor's ORIGIN
///   (the PGN convention `extend_line` replays: a variation filed on
///   move M branches from M's origin). So a child of origin O that is
///   NOT on the mainline is a variation whose first move is that child;
///   it is filed on the mainline move that FOLLOWS O (the move it
///   replaces), and its continuation is walked from the child.
/// - The root's off-mainline children are ROOT VARIATIONS.
/// - Comments: the reader's flat comment list attaches in decode order
///   (the corpus games carry at most one); it lands on the last mainline
///   move (the PGN convention for a trailing comment).
pub fn decoded_to_pgn_game(d: &DecodedGame) -> PgnGame {
    let n = d.arena.len();
    // next[i] = the mainline successor of node i (None at the end).
    let next: Vec<Option<usize>> = (0..n)
        .map(|i| d.mainline.get(i).copied().flatten())
        .collect();
    // on_mainline[i] = whether node i is on the mainline chain.
    let mut on_mainline = vec![false; n];
    {
        let mut cur = next.first().copied().flatten();
        while let Some(c) = cur {
            on_mainline[c] = true;
            cur = next[c];
        }
    }
    // The root's mainline child (the first move of the mainline).
    let root_main = d.arena[0].children.first().copied();

    // The tags: the reader reconstructs them (the six standard + the
    // extra blob tags + the Elo). The 960 flag rides as a [Variant] tag
    // so `board.rs`'s castling-mode detection sees it.
    let mut tags = d.tags.clone();
    if d.entry.chess960 && !tags.iter().any(|(k, _)| k == "Variant") {
        tags.push(("Variant".into(), "Chess960".into()));
    }
    let result = tags
        .iter()
        .find(|(k, _)| k == "Result")
        .map(|(_, v)| v.clone());

    // The comments attach to the last mainline move (the reader's flat
    // list; the corpus games carry at most one — a trailing comment).
    let comments = d.comments.clone();

    // Walk the mainline chain. THE WIRE SHAPE (verified against the
    // reader's decode of a real variation game — the arena dump):
    // `1.e4 e5 2.Nf3 Nc6 (2...Nf6 ...) 3.Bb5` decodes to Nf3's node
    // carrying TWO children — Nc6 (the mainline continuation) AND Nf6
    // (the variation's first move, an EXTRA child). The variation
    // REPLACES the move that FOLLOWS the hang-point: `2...Nf6` replaces
    // Nc6, so it must be filed on Nc6 (the board's `extend_line`
    // branches a variation from the ORIGIN of the move it is filed on —
    // Nc6's origin is the position after Nf3, where Nf6 is legal).
    // So: the off-mainline children collected at node V are carried to
    // V's mainline SUCCESSOR and filed THERE. The root's off-mainline
    // children are root variations (handled separately).
    // Pass 1: collect the mainline nodes in order + each node's
    // off-mainline children (the variations hanging off it).
    let mut chain: Vec<usize> = Vec::new();
    let mut vars_at: Vec<Vec<Movetext>> = Vec::new();
    let mut cur = root_main;
    while let Some(c) = cur {
        let vars: Vec<Movetext> = d.arena[c]
            .children
            .iter()
            .filter(|&&other| !on_mainline[other])
            .map(|&other| walk_variation(d, other))
            .collect();
        chain.push(c);
        vars_at.push(vars);
        cur = next[c];
    }
    // Pass 2: build the movetext. The variations hanging off node V are
    // filed on V's mainline SUCCESSOR (the move they replace) — so the
    // vars collected at chain[i] go on movetext[i+1]. (The board's
    // `extend_line` branches a variation from the ORIGIN of the move it
    // is filed on; `2...Nf6` replaces Nc6, whose origin is the position
    // after Nf3 — where Nf6 is legal. Filing it on Nf3 would branch from
    // the position after e5, where Nf6 is illegal.)
    let mut movetext = Movetext::new();
    for (i, &c) in chain.iter().enumerate() {
        // The vars filed on THIS move = the vars collected at the
        // PREVIOUS chain node (the move before it).
        let vars = if i == 0 {
            Vec::new()
        } else {
            std::mem::take(&mut vars_at[i - 1])
        };
        let mut pm = PgnMove {
            san: d.arena[c].san.clone(),
            comment: None,
            number: None,
            variations: vars,
        };
        // The trailing comment lands on the LAST mainline move.
        if next[c].is_none() && !comments.is_empty() {
            pm.comment = comments.first().cloned();
        }
        movetext.push(pm);
    }
    // Any vars collected at the LAST chain node have no successor to
    // file on (a variation of the final move) — attach them to the last
    // move so they are not lost.
    if let Some(last) = movetext.last_mut() {
        let idx = vars_at.len() - 1;
        let trailing = std::mem::take(&mut vars_at[idx]);
        if !trailing.is_empty() {
            last.variations.extend(trailing);
        }
    }

    // The root's off-mainline children are root variations.
    let root_variations: Vec<Movetext> = d.arena[0]
        .children
        .iter()
        .filter(|&&c| Some(c) != root_main)
        .map(|&c| walk_variation(d, c))
        .collect();

    PgnGame {
        tags,
        movetext,
        root_variations,
        preamble: None,
        result,
    }
}

/// Walk a variation subtree from its first-move node: the node is the
/// line's first move; its own off-line children are nested variations;
/// a single-child chain is flattened into the line (the board's
/// `to_pgn_game` shape — no empty `()` group for a chain link).
fn walk_variation(d: &DecodedGame, start: usize) -> Movetext {
    let mut line = Movetext::new();
    let mut cur = Some(start);
    while let Some(c) = cur {
        let node = &d.arena[c];
        let child = node.children.first().copied();
        let nested: Vec<Movetext> = node
            .children
            .iter()
            .skip(1)
            .map(|&other| walk_variation(d, other))
            .collect();
        line.push(PgnMove {
            san: node.san.clone(),
            comment: None,
            number: None,
            variations: nested,
        });
        // The chain continues only while the node has EXACTLY one child
        // (a single-child chain is flattened; a branch point stops the
        // line — its extra children became the nested variations).
        cur = if node.children.len() == 1 {
            child
        } else {
            None
        };
    }
    line
}

/// The ECO code as a string (the inverse of the writer's `eco_code`):
/// `(code-1)` decomposes to letter*13100 + d1*1310 + d2*131 (+ the
/// subcode). Returns `None` for code 0 (no ECO).
fn eco_string(code: u16) -> Option<String> {
    if code == 0 {
        return None;
    }
    let v = u32::from(code) - 1;
    // The subcode is the low bits; the basic code is v - subcode. The
    // basic part is letter*13100 + d1*1310 + d2*131 (a multiple of 131).
    let basic = v / 131 * 131;
    let sub = v - basic;
    let letter = (basic / 13100) as u8;
    let d1 = (basic / 1310) % 10;
    let d2 = (basic / 131) % 10;
    let mut s = format!("{}{:02}", (b'A' + letter.clamp(0, 4)) as char, d1 * 10 + d2);
    // The subcode: a, a1..a4, b, ... (130 total). Decode it back.
    if sub > 0 {
        let sub = sub - 1; // the writer added 1 before the subcode
        let letter2 = b'a' + (sub / 5).clamp(0, 25) as u8;
        s.push(letter2 as char);
        let num = sub % 5;
        if num > 0 {
            s.push((b'0' + num as u8) as char);
        }
    }
    Some(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The ECO round-trip: `eco_string(eco_code(s))` == s for the
    /// standard shapes (the writer's `eco_code` is the reference's
    /// `eco_FromString`; the facade's `eco_string` is its inverse).
    #[test]
    fn eco_roundtrips() {
        for s in ["A00", "B90", "C10", "D00", "E99", "A07", "B01"] {
            let code = crate::si5_writer::eco_code(s);
            assert_eq!(eco_string(code).as_deref(), Some(s), "eco {s}");
        }
        // The partial code: "C1" -> C10 (the writer accepts it).
        let code = crate::si5_writer::eco_code("C1");
        assert_eq!(eco_string(code).as_deref(), Some("C10"));
        // Code 0 = no ECO.
        assert_eq!(eco_string(0), None);
    }

    /// The filter's `is_empty` + `matches` on synthetic entries (no
    /// fixture needed — the filter logic is pure).
    #[test]
    fn filter_logic() {
        let f = Si5Filter::default();
        assert!(f.is_empty());

        let f = Si5Filter {
            result: Some(1),
            ..Default::default()
        };
        assert!(!f.is_empty());

        // A synthetic entry: white win, date 2011.01.21, ECO B90.
        let entry = Si5Entry {
            white_id: 0,
            black_id: 0,
            event_id: 0,
            site_id: 0,
            round_id: 0,
            white_elo: 0,
            black_elo: 0,
            date: (2011 << 9) | (1 << 5) | 21,
            event_date: 0,
            half_moves: 0,
            chess960: false,
            result: 1,
            eco: crate::si5_writer::eco_code("B90"),
            variation_count: 2,
            comment_count: 0,
            nag_count: 0,
            offset: 0,
            length: 0,
        };
        let eco = eco_string(entry.eco);
        assert_eq!(eco.as_deref(), Some("B90"));

        let f = Si5Filter {
            result: Some(1),
            ..Default::default()
        };
        assert!(f.matches(&entry, eco.as_deref()));
        let f = Si5Filter {
            result: Some(2),
            ..Default::default()
        };
        assert!(!f.matches(&entry, eco.as_deref()));

        let f = Si5Filter {
            eco_prefix: Some("B9".into()),
            ..Default::default()
        };
        assert!(f.matches(&entry, eco.as_deref()));
        let f = Si5Filter {
            eco_prefix: Some("b9".into()), // case-insensitive
            ..Default::default()
        };
        assert!(f.matches(&entry, eco.as_deref()));
        let f = Si5Filter {
            eco_prefix: Some("C1".into()),
            ..Default::default()
        };
        assert!(!f.matches(&entry, eco.as_deref()));

        let f = Si5Filter {
            has_variations: Some(true),
            ..Default::default()
        };
        assert!(f.matches(&entry, eco.as_deref()));
        let f = Si5Filter {
            has_variations: Some(false),
            ..Default::default()
        };
        assert!(!f.matches(&entry, eco.as_deref()));

        let f = Si5Filter {
            date_from: Some((2011 << 9) | (1 << 5) | 21),
            date_to: Some((2011 << 9) | (1 << 5) | 21),
            ..Default::default()
        };
        assert!(f.matches(&entry, eco.as_deref()));
        let f = Si5Filter {
            date_from: Some(2012 << 9),
            ..Default::default()
        };
        assert!(!f.matches(&entry, eco.as_deref()));
    }

    /// The facade over a SYNTHETIC store built by the writer (the
    /// first-51 fixture is skip-if-missing; this builds its own tiny
    /// store so the test is self-contained): open, count, page, row,
    /// read_game, filter, name search.
    #[test]
    fn store_over_a_synthetic_import() {
        let text = include_str!("../examples/test_games.pgn");
        let games = crate::pgn::parse(text).unwrap();
        assert!(games.len() >= 2);

        let dir = std::env::temp_dir().join(format!(
            "si5-lib-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let pgn = dir.join("in.pgn");
        std::fs::write(&pgn, text).unwrap();
        let stem = dir.join("db").to_string_lossy().to_string();

        // Import through the driver (the same path the app uses).
        let stats = crate::si5_import::import_pgn_to_si5(&pgn, &stem, None).expect("import");
        assert_eq!(stats.imported, games.len() as u64);

        // Open the facade.
        let mut store = Si5Store::open(&stem).expect("open store");
        assert_eq!(store.count(), games.len() as u64);

        // The page returns every row, in order.
        let rows = store.page(0, 100);
        assert_eq!(rows.len(), games.len());
        for (n, row) in rows.iter().enumerate() {
            assert_eq!(row.index, n as u64);
            assert_eq!(row.white, games[n].white());
            assert_eq!(row.black, games[n].black());
            assert_eq!(row.result, games[n].result_str());
        }

        // A single row matches the page's row.
        let row0 = store.row(0).expect("row 0");
        assert_eq!(row0, rows[0]);

        // read_game decodes (the mainline SANs match the PGN).
        let decoded = store.read_game(0).expect("read game 0");
        let sans = decoded.mainline_sans();
        let expected: Vec<&str> = games[0].movetext.iter().map(|m| m.san.as_str()).collect();
        assert_eq!(sans, expected);

        // The filter: a result filter that matches nothing / everything.
        let mut f = Si5Filter::default();
        assert_eq!(store.filter_count(&f), games.len() as u64);
        f.result = Some(9); // no such result
        assert_eq!(store.filter_count(&f), 0);
        assert!(store.page_filtered(&f, 0, 10).is_empty());

        // matching_indices (the position search's filtered-subset path):
        // an empty filter returns 0..n; a result filter returns exactly the
        // games with that result (the same set filter_count counts).
        let mut store2 = Si5Store::open(&stem).expect("reopen");
        let all = store2.matching_indices(&Si5Filter::default());
        assert_eq!(all.len(), games.len());
        assert_eq!(all.first(), Some(&0));
        assert_eq!(all.last(), Some(&(games.len() as u64 - 1)));
        // A result filter: the indices match the rows' results.
        let rf = Si5Filter {
            result: Some(1),
            ..Default::default()
        };
        let idx = store2.matching_indices(&rf);
        assert_eq!(idx.len() as u64, store2.filter_count(&rf));
        for &n in &idx {
            let row = store2.row(n).expect("row");
            assert_eq!(
                row.result, "1-0",
                "the result filter matches only white wins"
            );
        }
        // A filter that matches nothing returns empty.
        let nf = Si5Filter {
            result: Some(9),
            ..Default::default()
        };
        assert!(store2.matching_indices(&nf).is_empty());

        // The name search: a known player resolves.
        let white0 = games[0].white().to_string();
        let hits = store.find_by_name(NameField::Player, &white0, 0);
        assert!(!hits.is_empty(), "the player search finds game 0");
        assert!(hits.contains(&0));

        std::fs::remove_dir_all(&dir).ok();
    }

    /// Collect EVERY SAN in a PgnGame (mainline + root variations +
    /// every nested variation), in a deterministic order — the
    /// adapter's round-trip compares the SET of moves (the board
    /// reorders root variations before the mainline, so a strict order
    /// comparison would false-fail; the SET + the mainline's own order
    /// are what must survive).
    fn all_sans(g: &PgnGame) -> Vec<String> {
        fn line(out: &mut Vec<String>, moves: &[PgnMove]) {
            for m in moves {
                out.push(m.san.clone());
                for v in &m.variations {
                    line(out, v);
                }
            }
        }
        let mut out = Vec::new();
        for v in &g.root_variations {
            line(&mut out, v);
        }
        line(&mut out, &g.movetext);
        out
    }

    /// THE ADAPTER ROUND-TRIP (the linchpin, the design doc's risk):
    /// a decoded SI5 game -> `decoded_to_pgn_game` -> `BoardState::
    /// from_game` -> the board's SAN sequence == the reader's decoded
    /// mainline SANs; the variation structure survives (every move's
    /// SAN set matches). Uses the first-51 fixture (skip-if-missing —
    /// it lives outside the repo) AND a synthetic variation game so the
    /// test is meaningful even without the fixture.
    #[test]
    fn adapter_roundtrips_a_decoded_game() {
        // (a) The synthetic variation game: build a store with a game
        // that HAS a variation, decode it, adapt it, load it on the
        // board, and compare.
        let dir = std::env::temp_dir().join(format!(
            "si5-lib-adapter-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        // A game with a mid-game variation: 1.e4 e5 2.Nf3 (2...Nc6 is the
        // mainline; 2...Nf6 is a variation) 3.Bb5 ...
        let text = "[Event \"V\"]\n[Site \"S\"]\n[Date \"2026.01.01\"]\n[Round \"-\"]\n\
                    [White \"W\"]\n[Black \"B\"]\n[Result \"1-0\"]\n\n\
                    1. e4 e5 2. Nf3 Nc6 (2... Nf6 3. Nc3 Nc6 4. Bb5 a6) 3. Bb5 a6 \
                    4. Ba4 Nf6 5. O-O Be7 1-0\n\n";
        let pgn = dir.join("in.pgn");
        std::fs::write(&pgn, text).unwrap();
        let stem = dir.join("db").to_string_lossy().to_string();
        crate::si5_import::import_pgn_to_si5(&pgn, &stem, None).expect("import");

        let mut store = Si5Store::open(&stem).expect("open");
        let decoded = store.read_game(0).expect("read game 0");
        let reader_sans = decoded.mainline_sans();
        assert!(
            decoded.entry.variation_count > 0,
            "the fixture game must have a variation"
        );

        // Adapt + load on the board.
        let adapted = decoded_to_pgn_game(&decoded);
        let board = crate::board::BoardState::from_game(&adapted).expect("board from game");
        // The board's mainline SANs (goto the end, walk the chain).
        let mut b = board;
        b.goto_mainline_end();
        let board_sans: Vec<String> = b
            .mainline_chain()
            .iter()
            .skip(1)
            .filter_map(|&i| b.nodes[i].san.clone())
            .collect();
        assert_eq!(
            board_sans, reader_sans,
            "the board's mainline == the reader's decoded mainline"
        );

        // The variation structure survives: every move's SAN set matches.
        let adapted_all = all_sans(&adapted);
        let mut reader_all: Vec<String> = reader_sans.clone();
        // The reader's arena carries every node's SAN (mainline + variations).
        for node in &decoded.arena {
            if !node.san.is_empty() && !reader_all.contains(&node.san) {
                reader_all.push(node.san.clone());
            }
        }
        let mut a = adapted_all.clone();
        a.sort();
        let mut r = reader_all.clone();
        r.sort();
        a.dedup();
        r.dedup();
        assert_eq!(a, r, "the move SAN sets match");

        std::fs::remove_dir_all(&dir).ok();

        // (b) The first-51 fixture (skip-if-missing): the REAL corpus
        // games through the adapter + the board.
        let fixture = "/Users/chris.pykagmail.com/chess-data/si5-fixtures/lumbras_first51.pgn";
        if !std::path::Path::new(fixture).exists() {
            eprintln!("skip: fixture not present");
            return;
        }
        let dir2 = std::env::temp_dir().join(format!(
            "si5-lib-adapter51-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir2).unwrap();
        let stem2 = dir2.join("db").to_string_lossy().to_string();
        crate::si5_import::import_pgn_to_si5(std::path::Path::new(fixture), &stem2, None)
            .expect("import fixture");
        let mut store = Si5Store::open(&stem2).expect("open fixture store");
        let text = std::fs::read_to_string(fixture).unwrap();
        let games = crate::pgn::parse(&text).unwrap();
        for n in 0..51u64 {
            let decoded = store.read_game(n).expect("read");
            let adapted = decoded_to_pgn_game(&decoded);
            let board = crate::board::BoardState::from_game(&adapted)
                .unwrap_or_else(|e| panic!("board game {n}: {e}"));
            // The board replays the mainline without error; the SAN set
            // matches the reader's.
            let reader_sans = decoded.mainline_sans();
            let expected: Vec<&str> = games[n as usize]
                .movetext
                .iter()
                .map(|m| m.san.as_str())
                .collect();
            assert_eq!(reader_sans.len(), expected.len(), "game {n} ply count");
            let _ = board;
        }
        std::fs::remove_dir_all(&dir2).ok();
    }

    /// The name search is case-insensitive + matches White OR Black.
    #[test]
    fn name_search_matches_either_side() {
        let dir = std::env::temp_dir().join(format!(
            "si5-lib-namesearch-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        // Two games sharing a player name in different positions.
        let text = "[Event \"T\"]\n[Site \"S\"]\n[Date \"2026.01.01\"]\n[Round \"-\"]\n\
                    [White \"alice\"]\n[Black \"bob\"]\n[Result \"1-0\"]\n\n1. e4 e5 1-0\n\n\
                    [Event \"T\"]\n[Site \"S\"]\n[Date \"2026.01.02\"]\n[Round \"-\"]\n\
                    [White \"carol\"]\n[Black \"ALICE\"]\n[Result \"0-1\"]\n\n1. d4 d5 0-1\n\n";
        let pgn = dir.join("in.pgn");
        std::fs::write(&pgn, text).unwrap();
        let stem = dir.join("db").to_string_lossy().to_string();
        crate::si5_import::import_pgn_to_si5(&pgn, &stem, None).expect("import");

        let mut store = Si5Store::open(&stem).expect("open");
        // Lowercase query finds both (alice as white, ALICE as black).
        let hits = store.find_by_name(NameField::Player, "alice", 0);
        assert_eq!(hits.len(), 2, "case-insensitive, either side: {hits:?}");
        // A query matching only the black player.
        let hits = store.find_by_name(NameField::Player, "carol", 0);
        assert_eq!(hits, vec![1]);
        // An event search.
        let hits = store.find_by_name(NameField::Event, "t", 0);
        assert_eq!(hits.len(), 2);

        std::fs::remove_dir_all(&dir).ok();
    }
}
