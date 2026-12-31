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

        // The name search: a known player resolves.
        let white0 = games[0].white().to_string();
        let hits = store.find_by_name(NameField::Player, &white0, 0);
        assert!(!hits.is_empty(), "the player search finds game 0");
        assert!(hits.contains(&0));

        std::fs::remove_dir_all(&dir).ok();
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
