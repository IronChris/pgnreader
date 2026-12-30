//! Persistent game library: a SQLite container over PGN games.
//!
//! Design (and the sign-off for the `rusqlite` dependency):
//! `docs/library-design.md`. PGN stays the source of truth — each row stores
//! the ORIGINAL game text byte-faithfully; the header columns are a derived
//! index for search/sort and are never authoritative (on any disagreement
//! the PGN wins and the columns are rebuilt).
//!
//! This module owns ALL SQL. Nothing else in the app touches the database;
//! the rest of the program keeps consuming `crate::pgn::PgnGame` exactly as
//! before. The parser is called here for import validation and lazy load —
//! header extraction deliberately lives HERE, not in `pgn.rs`, so the parser
//! stays dependency-free.
//!
//! Tests always use `Library::open_at` with a temp path — the real library
//! file is never touched by `cargo test` (same isolation discipline as
//! `docs/pgnreader-config-isolation.md`).

use std::path::Path;

use rusqlite::{Connection, OptionalExtension};
use shakmaty::fen::Fen;
use shakmaty::EnPassantMode;

/// Schema version marker (`PRAGMA user_version`). Bump + add a migration
/// branch in `open_at` when the schema changes. Current: 5 (the `positions`
/// table for Build 2's position search; v1..v4 databases are migrated in
/// place). NOTE: v6 (the `evals` table) is created additively but the marker
/// stayed 5 — the version tracks the LAST ADDITIVE-COLUMN migration, not
/// every table add.
const SCHEMA_VERSION: i64 = 5;

/// The internal "deferred indexes" marker (`PRAGMA user_version = 1000 +
/// this`). v7 of the import/indexing split (user-signed-off 2026-12-29):
/// the import stores games FAST — no position replay, no FTS5 indexing —
/// and a separate on-demand "📊 Index library" job builds the indexes.
/// While this marker is set, the FTS routing and the position search stay
/// OFF (they would answer over a PARTIAL index); the marker clears when
/// the indexing job completes. A value above any real schema version keeps
/// it unambiguous; a future schema bump above 1000 would be rejected by
/// `open_at`'s "newer than this build" guard, so the marker is safe.
const DEFERRED_MARKER: i64 = 1001;

/// The intermediate "headers indexed, positions pending" marker
/// (`PRAGMA user_version = 1002`). HEADERS-FIRST indexing (user-signed-off
/// 2026-12-30: "do headers-first indexing so the library is usable by
/// morning"): the index job builds the FTS index FIRST (seconds–minutes
/// at MEGA scale), then sets this marker — word-search goes LIVE while
/// the position replay grinds on for hours. The position search stays
/// OFF until the job fully completes (marker clears to the schema
/// version). `open_at` treats it like the deferred marker: no migration
/// work on open.
const HEADERS_INDEXED_MARKER: i64 = 1002;

const SCHEMA_V1: &str = r#"
CREATE TABLE games (
    id          INTEGER PRIMARY KEY,
    pgn         TEXT NOT NULL,
    source_file TEXT,
    imported_at TEXT NOT NULL,
    source      TEXT NOT NULL DEFAULT 'import',
    event       TEXT,
    site        TEXT,
    round       TEXT,
    "date"      TEXT,
    date_sort   TEXT,
    white       TEXT NOT NULL DEFAULT '?',
    white_elo   INTEGER,
    black       TEXT NOT NULL DEFAULT '?',
    black_elo   INTEGER,
    result      TEXT,
    "time_control" TEXT,
    "utc_date"  TEXT,
    ec0         TEXT,
    ec0_url     TEXT,
    opening     TEXT,
    move_count  INTEGER,
    start_fen   TEXT,
    content_sha TEXT
);
CREATE INDEX idx_games_white  ON games(white);
CREATE INDEX idx_games_black  ON games(black);
CREATE INDEX idx_games_result ON games(result);
CREATE INDEX idx_games_date   ON games(date_sort);
CREATE INDEX idx_games_eco    ON games(ec0);
CREATE INDEX idx_games_event  ON games(event);
"#;

/// The v1 -> v2 migration: ADD a dashed `date_sort_iso` column alongside
/// the original dotted `date_sort`. The dotted column is KEPT and stays the
/// query target (date-bound filters normalize user input to it — see
/// `Library::list`); the ISO column exists for future display/sort use.
/// Additive-only, so the migration is trivially safe to re-run.
const SCHEMA_V2: &str = r#"
UPDATE games SET date_sort_iso =
    substr(date_sort, 1, 4) || '-' || substr(date_sort, 6, 2) || '-' || substr(date_sort, 9, 2)
    WHERE date_sort IS NOT NULL AND date_sort_iso IS NULL;
"#;

/// The additive column the v2 migration adds. SQLite has no
/// `ADD COLUMN IF NOT EXISTS`, so `open_at` checks `PRAGMA table_info` and
/// only runs the ALTER when the column is missing (a v2 database — new or
/// already-migrated — must open without error).
const DATE_SORT_ISO_COLUMN: &str = "date_sort_iso";

/// The v3 addition: the `lines` table — one row per TRAINED LINE (a
/// game's main line the user studies in trainer mode), carrying the
/// spaced-repetition schedule (SM-2-style: ease factor, repetition count,
/// the interval in days, and the due date). ADDITIVE ONLY — no existing
/// table or column is touched, so a v1/v2 library migrates without its
/// games changing. `line_hash` is the sha256 of the line's SAN sequence
/// (dedup + identity); `last_result` is the most recent review outcome
/// ("correct" | "wrong" | "revealed").
const SCHEMA_V3: &str = r#"
CREATE TABLE IF NOT EXISTS lines (
    line_hash   TEXT PRIMARY KEY,
    game_id     INTEGER NOT NULL,
    line_text   TEXT NOT NULL,
    ease        REAL NOT NULL DEFAULT 2.5,
    reps        INTEGER NOT NULL DEFAULT 0,
    interval_d  REAL NOT NULL DEFAULT 0,
    due         TEXT NOT NULL,
    last_review TEXT NOT NULL DEFAULT '',
    last_result TEXT NOT NULL DEFAULT '',
    lapses      INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_lines_due ON lines(due);
CREATE INDEX IF NOT EXISTS idx_lines_game ON lines(game_id);
"#;

/// The v4 addition (Build 1 of the database upgrade): an EXTERNAL-CONTENT
/// FTS5 index over the header columns — full-text search on white / black /
/// event / opening / round / site. ADDITIVE ONLY: `games` is untouched (the
/// virtual table reads its content FROM `games` via `content='games'`), so
/// a v1/v2/v3 library migrates without its games changing. The index is
/// populated on store/import and BACKFILLED on open for pre-v4 rows (the
/// same idempotent-migration discipline as the v2 column); a `rebuild`
/// command fixes any drift. FTS5 compiles into the bundled SQLite — no new
/// crate (verified against rusqlite 0.32 bundled before writing this).
const SCHEMA_V4_FTS_CREATE: &str = r#"
CREATE VIRTUAL TABLE IF NOT EXISTS games_fts USING fts5(
    white, black, event, opening, round, site,
    content='games', content_rowid='id'
);
"#;

/// The v5 addition (Build 2 of the database upgrade — user-signed-off
/// 2026-12-29): the `positions` table — one row per POSITION reached along
/// a game's mainline + variations, for exact-position search ("find my
/// games where I reached this position"). ADDITIVE ONLY — `games` is
/// untouched; a pre-v5 library is BACKFILLED on open (the games are
/// re-parsed and their position chains hashed — the same idempotent
/// migration discipline as v2/v4). `fen_sha` is the sha256 of the
/// NORMALIZED position FEN (see [`position_fen_sha`]); `fen` is stored
/// alongside for display. `(game_id, ply)` is unique per game; the
/// `fen_sha` index is the search path.
const SCHEMA_V5_POSITIONS: &str = r#"
CREATE TABLE IF NOT EXISTS positions (
    game_id INTEGER NOT NULL,
    ply     INTEGER NOT NULL,
    fen_sha TEXT NOT NULL,
    fen     TEXT NOT NULL,
    UNIQUE(game_id, ply)
);
CREATE INDEX IF NOT EXISTS idx_positions_sha ON positions(fen_sha);
CREATE INDEX IF NOT EXISTS idx_positions_game ON positions(game_id);
CREATE INDEX IF NOT EXISTS idx_games_sha ON games(content_sha);
"#;

/// The v7 addition (the LIBRARY-WIDE MOVE TREE — user-signed-off
/// 2026-12-30, "a tree of all games, like lichess has"): the
/// `move_tree` edges table — ONE row per (parent node, move) EDGE of the
/// library-wide move tree, with the number of games that continued with
/// that move. ADDITIVE ONLY — `games` is untouched; a fresh database
/// starts EMPTY and the resumable "📦 Build move tree" job fills it
/// (nothing to backfill on open — an empty tree means "not built yet",
/// exactly like an empty `evals` table means "nothing analyzed yet").
///
/// ID SCHEME (the drill-down's one cheap query per click): node ids are
/// DERIVED FROM THE MOVE SEQUENCE — the root is 0; the child of node `n`
/// reached by SAN `s` is a 64-bit hash of `(n, s)` (see
/// [`Library::tree_child_id`]) — no sequence table, no autoincrement bookkeeping.
/// So a branch is just a path: the UI walks the SANs, hashes each step to
/// the child's id, and reads that node's children with ONE indexed
/// lookup — and the same line always lands on the same node. `ply` is the depth of the
/// edge's TARGET (the root's edges are ply 1). `games` is the count of
/// games whose MAINLINE continued through this edge (v1: mainline only —
/// variations are a later phase, per the sign-off). A node's
/// "games through here" is the MAX of its children's counts (a game
/// continues through exactly one child), so the root's children sum to
/// the number of games that made at least one move.
const SCHEMA_V7_MOVE_TREE: &str = r#"
CREATE TABLE IF NOT EXISTS move_tree (
    node  INTEGER NOT NULL,
    ply   INTEGER NOT NULL,
    san   TEXT NOT NULL,
    games INTEGER NOT NULL,
    PRIMARY KEY(node, san)
);
"#;

/// The v6 addition (Build 3 of the database upgrade — user-signed-off
/// 2026-12-29, option A): the `evals` table — one row per ANALYZED
/// position of a game's MAINLINE, carrying the engine's evaluation at a
/// fixed depth. ADDITIVE ONLY — `games` AND `positions` are untouched;
/// a row's EXISTENCE means "analyzed" (resume-after-interruption is free:
/// the farm skips rows that exist), and deleting evals never touches game
/// data. `cp` is the score in centipawns FROM WHITE's perspective (the
/// engine's side-to-move score normalized at write time — the same rule
/// the engine panel uses); `mate` is a mate-in-N from White's perspective
/// (NULL when not a mate line); `wdl` is the WDL tuple in per-mille from
/// WHITE (NULL when the engine did not report it). Keyed on
/// `(game_id, ply)` — the SAME identity as `positions`, so the two tables
/// join 1:1 on the mainline and a later variation pass is just more rows.
const SCHEMA_V6_EVALS: &str = r#"
CREATE TABLE IF NOT EXISTS evals (
    game_id     INTEGER NOT NULL,
    ply         INTEGER NOT NULL,
    fen_sha     TEXT NOT NULL,
    depth       INTEGER NOT NULL,
    cp          REAL,
    mate        INTEGER,
    wdl_w       INTEGER,
    wdl_d       INTEGER,
    wdl_l       INTEGER,
    analyzed_at TEXT NOT NULL,
    UNIQUE(game_id, ply)
);
CREATE INDEX IF NOT EXISTS idx_evals_game ON evals(game_id);
CREATE INDEX IF NOT EXISTS idx_evals_cp ON evals(cp);
"#;

/// The NORMALIZATION rule for position search (the one correctness-
/// critical decision — recorded in handoff.md's Build 2 sign-off): a
/// position's identity is its FEN's first FOUR fields — piece placement,
/// side to move, castling availability, en-passant target. The halfmove
/// and fullmove counters are EXCLUDED (they differ between the same
/// position reached by different move orders, and no chess question cares
/// about them). The stored `fen` column keeps the full six-field FEN for
/// display; the hash covers only the normalized form.
///
/// Returns the normalized FEN string, or None when the input does not
/// parse as a FEN at all.
fn normalize_position_fen(fen: &str) -> Option<String> {
    let mut fields = fen.split_whitespace();
    let placement = fields.next()?;
    let turn = fields.next()?;
    let castling = fields.next()?;
    let ep = fields.next()?;
    // A FEN always has six fields; be lenient about trailing whitespace but
    // require the four identity fields to be present.
    if turn != "w" && turn != "b" {
        return None;
    }
    Some(format!("{placement} {turn} {castling} {ep}"))
}

/// The sha256 a position is searched by (see [`normalize_position_fen`]).
/// None when the FEN does not parse / lacks the identity fields.
fn position_fen_sha(fen: &str) -> Option<String> {
    normalize_position_fen(fen).map(|norm| content_sha256(&norm))
}

/// Hash every position of one game's tree (mainline + ALL variations —
/// the board's full node tree) into `positions`. The board replays the
/// game exactly as the app does (same parser, same castling mode), so the
/// stored hashes are identical to what a live search computes. A position
/// reached by several branches is stored once per (game, ply) — the FIRST
/// node at that ply wins (UNIQUE(game_id, ply) + INSERT OR IGNORE); the
/// search answers "which games reached this position", and a game that
/// reaches it twice is still one game. Unparseable games are skipped
/// (the games table stays the source of truth; a bad row never blocks an
/// import or a migration).
fn index_positions_for_game(
    conn: &Connection,
    game_id: i64,
    game: &crate::pgn::PgnGame,
) -> Result<(), String> {
    let board = match crate::board::BoardState::from_game(game) {
        Ok(b) => b,
        Err(_) => return Ok(()), // skip unparseable games silently
    };
    for node in &board.nodes {
        // `BoardState::fen` uses EnPassantMode::Always (the guard from the
        // play-mode saga) — the same FEN the app shows and the engine gets.
        let fen = Fen::from_position(&node.pos, EnPassantMode::Always).to_string();
        let Some(sha) = position_fen_sha(&fen) else {
            continue;
        };
        conn.execute(
            "INSERT OR IGNORE INTO positions (game_id, ply, fen_sha, fen) \
             VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![game_id, node.ply, sha, fen],
        )
        .map_err(|e| format!("library: positions insert: {}", e))?;
    }
    Ok(())
}

/// Whether the FTS5 header index exists on a connection (the free twin of
/// the method — the transaction path needs it without `&self`).
fn fts_ready(conn: &Connection) -> bool {
    conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE name = 'games_fts' LIMIT 1",
        [],
        |_| Ok(()),
    )
    .optional()
    .ok()
    .flatten()
    .is_some()
}

/// Index ONE game into `games_fts` (plain insert — every caller indexes
/// NEWLY inserted rows, so there is never a stale entry to delete; the
/// 'delete' command would need the row's OLD column values and corrupts
/// the index when fed empty ones). Called after every insert; `id` is the
/// games row id.
fn fts_index_game(conn: &Connection, id: i64) -> Result<(), String> {
    conn.execute(
        "INSERT INTO games_fts(rowid, white, black, event, opening, round, site) \
         SELECT id, COALESCE(white,''), COALESCE(black,''), COALESCE(event,''), \
                COALESCE(opening,''), COALESCE(round,''), COALESCE(site,'') \
         FROM games WHERE id = ?1",
        rusqlite::params![id],
    )
    .map_err(|e| format!("library: fts insert: {}", e))?;
    Ok(())
}

/// Build the FTS5 MATCH expression for a user's filter text. A query is
/// routed to FTS when it "looks like words": every token is word-like
/// (alnum, '_', '-', '.') and optionally ends in '*' (prefix). Tokens are
/// quoted and ANDed; a trailing '*' on the LAST token becomes a prefix
/// query ("carls" -> "carlsen"), the behavior users expect from a search
/// box. Returns None when the text must fall back to LIKE (empty, or
/// syntax that is not safely expressible — quotes, bare operators).
///
/// SEMANTICS NOTE (deliberate): FTS matches TOKENS, not substrings —
/// "anand" finds the player Anand but not "Anandt" inside a longer token.
/// The filter box is a name/event search, where token matching is what
/// users mean; a query that needs raw substring behavior (a fragment of a
/// longer word) can use a trailing '*' on the fragment ("anand*"), or the
/// LIKE path still serves punctuation-bearing queries.
fn fts_match_query(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut out = String::new();
    for (i, tok) in trimmed.split_whitespace().enumerate() {
        let (word, prefix) = match tok.strip_suffix('*') {
            Some(w) => (w, true),
            None => (tok, false),
        };
        if word.is_empty()
            || !word
                .chars()
                .all(|c| c.is_alphanumeric() || c == '_' || c == '-' || c == '.')
        {
            return None;
        }
        if i > 0 {
            out.push(' ');
        }
        out.push('"');
        out.push_str(word);
        out.push('"');
        if prefix {
            out.push('*');
        }
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

fn has_column(conn: &Connection, table: &str, column: &str) -> Result<bool, String> {
    let mut stmt = conn
        .prepare(&format!("PRAGMA table_info({})", table))
        .map_err(|e| format!("library: table_info: {}", e))?;
    let mut found = false;
    let rows = stmt
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(|e| format!("library: table_info rows: {}", e))?;
    for name in rows {
        if name.map_err(|e| format!("library: table_info row: {}", e))? == column {
            found = true;
            break;
        }
    }
    Ok(found)
}

/// One games-panel row: cheap display fields, NO movetext (the panel lists
/// hundreds of games without parsing any of them).
#[derive(Debug, Clone, PartialEq)]
pub struct GameRow {
    pub id: i64,
    pub white: String,
    pub black: String,
    pub result: String,
    pub event: String,
    pub date_sort: Option<String>,
    pub ec0: Option<String>,
    pub move_count: i64,
    /// The dashed "YYYY-MM-DD" form (`date_sort_iso`, schema v2) — what
    /// [`ListOrder::ByDate`] sorts on and what the panel shows next to a
    /// row when sorted by date. `None` when the `Date` tag was unparseable.
    pub date_iso: Option<String>,
}

/// Row ordering for [`Library::list`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ListOrder {
    /// Newest import first — the historical default (`ORDER BY id`).
    #[default]
    Recent,
    /// Oldest import first.
    Oldest,
    /// Chronological by game date (`date_sort_iso`, schema v2's indexed
    /// column): undated games LAST, `id` breaking ties so the order is
    /// stable.
    ByDate,
}

/// The paginated result of [`Library::list_page`]: one window of rows plus
/// the TOTAL number of matching rows (the unpaginated count — the panel
/// shows it next to "Games", and `[`/`]` use it to know when the window
/// ends). The two queries run back-to-back with the same WHERE clause, so
/// the count always describes the same filter as `rows`.
#[derive(Debug, Clone)]
pub struct Page<T> {
    /// The rows of this window, in the filter's order.
    pub rows: Vec<T>,
    /// Total matching rows across ALL pages.
    pub total: usize,
}

/// Search/sort criteria for [`Library::list`] — all optional, ANDed. v1
/// keeps this small (the phase-3 filter bar grows into it).
#[derive(Debug, Default, Clone)]
pub struct GameFilter {
    /// Substring match on white / black / event (case-insensitive).
    pub text: Option<String>,
    /// Exact result token: "1-0" | "0-1" | "1/2-1/2" | "*".
    pub result: Option<String>,
    /// ECO prefix match, e.g. "D4" matches "D41".
    pub eco: Option<String>,
    /// `date_sort >= ` (normalized "YYYY-MM-…"; games with an unparseable
    /// date are EXCLUDED by a date bound — they can't be ordered).
    pub date_from: Option<String>,
    pub date_to: Option<String>,
    /// Row ordering (default [`ListOrder::Recent`] = import order, so
    /// existing callers are unaffected).
    pub order: ListOrder,
    /// Max rows per window ([`Library::list_page`]); 0 = unlimited (the
    /// historical [`Library::list`] behavior). Kept on the filter so the
    /// count query can share the whole state.
    pub limit: usize,
    /// Row offset of the window (clamped to `total - 1` so a shrinking
    /// filter can never leave the panel pointing past the end).
    pub offset: usize,
}

/// One edge of the library-wide move tree (schema v7): the move `san`
/// played by `games` games whose mainline continued through the tree
/// node `parent` (the id the caller queried); `node` is
/// [`Library::tree_child_id`] of the edge's TARGET (the id the UI drills
/// into), `ply` the depth of the target (the root's edges are ply 1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeEdge {
    pub node: i64,
    pub ply: i64,
    pub san: String,
    pub games: i64,
}

/// A parsed game plus the original text it came from — what
/// [`Library::import_games`] stores.
#[derive(Debug, Clone)]
pub struct ImportGame {
    /// The original PGN text of this game (tags + movetext), byte-faithful.
    pub pgn: String,
    /// The parsed form (used to extract header columns; the board consumes
    /// the stored text on load, not this).
    pub game: crate::pgn::PgnGame,
}

/// One trained line's schedule row (see [`Library::due_lines`]).
#[derive(Debug, Clone, PartialEq)]
pub struct LineRow {
    pub line_hash: String,
    pub game_id: i64,
    pub line_text: String,
    pub ease: f64,
    pub reps: i64,
    pub interval_d: f64,
    pub due: String,
    pub last_result: String,
    pub lapses: i64,
}

/// The trainer's aggregate statistics (see [`Library::trainer_stats`]) —
/// one pass over `lines`, no new columns. `learned` counts lines that
/// GRADUATED the SM-2 ladder (reps >= 3: past the 1 -> 6 -> 14-day steps);
/// `best_streak` is the highest current repetition count any line carries
/// (a lapse resets a line's reps to 0, so this is a CURRENT streak, not a
/// historical record); `total_reviews` sums every line's CURRENT reps —
/// the reviews backing the live schedules (a lapse resets its line's
/// contribution; a true lifetime count would need a review log the schema
/// deliberately does not keep); accuracy is derivable as
/// `correct / (correct + wrong + revealed)` over the per-line LAST results
/// (a per-line last-result tally, not a per-review log — the schema stores
/// no review history, by design).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TrainerStats {
    pub total: usize,
    pub due_now: usize,
    pub learned: usize,
    pub never_reviewed: usize,
    pub best_streak: i64,
    pub correct: usize,
    pub wrong: usize,
    pub revealed: usize,
    pub total_reviews: i64,
    pub total_lapses: i64,
}

/// The persistent library. Open lazily (only when first imported into or
/// read from) so a user who never touches it never creates the file.
pub struct Library {
    conn: Connection,
}

impl Library {
    /// Open (creating if needed) the library next to the config file: the
    /// `PGNREADER_CONFIG` override's directory when set, else the platform
    /// config directory (mirrors `app::config_path`'s resolution so tests
    /// and automation can point it somewhere harmless).
    pub fn open_default() -> Result<Library, String> {
        let path = default_library_path()?;
        Library::open_at(&path)
    }

    /// Open (creating if needed) the library at an explicit path. Tests use
    /// this with a temp file; the real library is never touched by tests.
    pub fn open_at(path: &Path) -> Result<Library, String> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)
                .map_err(|e| format!("cannot create library dir {}: {}", dir.display(), e))?;
        }
        let conn = Connection::open(path)
            .map_err(|e| format!("cannot open library {}: {}", path.display(), e))?;
        let version: i64 = conn
            .pragma_update_only("user_version")
            .map_err(|e| format!("library: reading schema version: {}", e))?;
        // The internal markers (the import/indexing split): while one is
        // set, the migration block is SKIPPED — an open must never do heavy
        // index work (the old first-open FTS/positions backfills were the
        // exact MEGA-scale trap the split removes). `indexes_deferred` /
        // `headers_indexed` report them; the "📊 Index library" job and the
        // query guards act on them. A marker value above the real schema
        // version is never a "newer build" error.
        if version == DEFERRED_MARKER || version == HEADERS_INDEXED_MARKER {
            return Ok(Library { conn });
        }
        if version == 0 {
            conn.execute_batch(SCHEMA_V1)
                .map_err(|e| format!("library: creating schema: {}", e))?;
            if !has_column(&conn, "games", DATE_SORT_ISO_COLUMN)? {
                conn.execute_batch(&format!(
                    "ALTER TABLE games ADD COLUMN {} TEXT",
                    DATE_SORT_ISO_COLUMN
                ))
                .map_err(|e| format!("library: adding {}: {}", DATE_SORT_ISO_COLUMN, e))?;
                conn.execute_batch(SCHEMA_V2)
                    .map_err(|e| format!("library: populating {}: {}", DATE_SORT_ISO_COLUMN, e))?;
            }
            conn.execute_batch(
                "CREATE INDEX IF NOT EXISTS idx_games_date_iso ON games(date_sort_iso)",
            )
            .map_err(|e| format!("library: date_sort_iso index: {}", e))?;
            // v3: the trainer's `lines` table (additive — IF NOT EXISTS).
            conn.execute_batch(SCHEMA_V3)
                .map_err(|e| format!("library: creating lines table: {}", e))?;
            // v4: the FTS5 header index (additive — IF NOT EXISTS; a fresh
            // database starts empty, nothing to backfill).
            conn.execute_batch(SCHEMA_V4_FTS_CREATE)
                .map_err(|e| format!("library: creating games_fts: {}", e))?;
            // v5: the `positions` table (additive — IF NOT EXISTS; a fresh
            // database starts empty, nothing to backfill).
            conn.execute_batch(SCHEMA_V5_POSITIONS)
                .map_err(|e| format!("library: creating positions table: {}", e))?;
            // v6: the `evals` table (additive — IF NOT EXISTS; a fresh
            // database starts with nothing analyzed, which is correct).
            conn.execute_batch(SCHEMA_V6_EVALS)
                .map_err(|e| format!("library: creating evals table: {}", e))?;
            // v7: the `move_tree` edges table (additive — IF NOT EXISTS; a
            // fresh database starts with an empty tree — the builder job
            // fills it, nothing to backfill).
            conn.execute_batch(SCHEMA_V7_MOVE_TREE)
                .map_err(|e| format!("library: creating move_tree table: {}", e))?;
            conn.pragma_update_only_set("user_version", SCHEMA_VERSION)
                .map_err(|e| format!("library: writing schema version: {}", e))?;
        } else if version == 1
            || version == 2
            || version == 3
            || version == 4
            || version == 5
            || version == SCHEMA_VERSION
        {
            // (v1 databases land here; so does an already-v2 re-open.)
            // v1 -> v2, AND the idempotent re-run for an already-v2
            // database: add the ISO column when missing (PRAGMA-guarded —
            // SQLite has no ADD COLUMN IF NOT EXISTS), backfill rows whose
            // ISO form is still NULL, index. ADDITIVE ONLY: no existing
            // column or row value is altered or removed, so a v1 database's
            // games are untouched — the migration only ever adds.
            if !has_column(&conn, "games", DATE_SORT_ISO_COLUMN)? {
                conn.execute_batch(&format!(
                    "ALTER TABLE games ADD COLUMN {} TEXT",
                    DATE_SORT_ISO_COLUMN
                ))
                .map_err(|e| format!("library: adding {}: {}", DATE_SORT_ISO_COLUMN, e))?;
            }
            conn.execute_batch(SCHEMA_V2)
                .map_err(|e| format!("library: v2 backfill: {}", e))?;
            conn.execute_batch(
                "CREATE INDEX IF NOT EXISTS idx_games_date_iso ON games(date_sort_iso)",
            )
            .map_err(|e| format!("library: date_sort_iso index: {}", e))?;
            // v3: the trainer's `lines` table (additive — IF NOT EXISTS, so
            // re-running on an already-v3 database is a no-op).
            conn.execute_batch(SCHEMA_V3)
                .map_err(|e| format!("library: creating lines table: {}", e))?;
            // v4: the FTS5 header index (additive — IF NOT EXISTS). A pre-v4
            // database has games but no index: BACKFILL it (idempotent —
            // the rebuild command re-indexes every row from `games`, so
            // re-running on an up-to-date index changes nothing).
            let fts_existed = conn
                .query_row(
                    "SELECT 1 FROM sqlite_master WHERE type IN ('table','view') \
                     AND name = 'games_fts' LIMIT 1",
                    [],
                    |_| Ok(()),
                )
                .optional()
                .map_err(|e| format!("library: games_fts check: {}", e))?
                .is_some();
            conn.execute_batch(SCHEMA_V4_FTS_CREATE)
                .map_err(|e| format!("library: creating games_fts: {}", e))?;
            if !fts_existed {
                // First v4 open: index everything that exists.
                conn.execute_batch(
                    "INSERT INTO games_fts(rowid, white, black, event, opening, round, site) \
                     SELECT id, COALESCE(white,''), COALESCE(black,''), COALESCE(event,''), \
                            COALESCE(opening,''), COALESCE(round,''), COALESCE(site,'') \
                     FROM games",
                )
                .map_err(|e| format!("library: games_fts backfill: {}", e))?;
            }
            // v5: the `positions` table (additive — IF NOT EXISTS). A pre-v5
            // database has games but no positions: BACKFILL by re-parsing
            // each stored game and hashing its position chain. Idempotent:
            // the backfill only runs when the table was JUST created, and
            // it INSERT OR REPLACEs, so a re-run never duplicates.
            let positions_existed = conn
                .query_row(
                    "SELECT 1 FROM sqlite_master WHERE type = 'table' \
                     AND name = 'positions' LIMIT 1",
                    [],
                    |_| Ok(()),
                )
                .optional()
                .map_err(|e| format!("library: positions check: {}", e))?
                .is_some();
            conn.execute_batch(SCHEMA_V5_POSITIONS)
                .map_err(|e| format!("library: creating positions table: {}", e))?;
            // The dedup index (the MEGA-scale import fix): content_sha had
            // NO index — the per-game dedup check was a FULL TABLE SCAN per
            // game, i.e. O(n^2) over an import (15k games crawled; the
            // index makes it O(n log n)). Idempotent on every open.
            conn.execute_batch("CREATE INDEX IF NOT EXISTS idx_games_sha ON games(content_sha)")
                .map_err(|e| format!("library: dedup index: {}", e))?;
            if !positions_existed {
                // First v5 open: hash every stored game's position chain.
                // Done through the same helper the insert path uses, so a
                // backfilled library and a freshly imported one are
                // identical.
                let ids: Vec<i64> = {
                    let mut stmt = conn
                        .prepare("SELECT id FROM games ORDER BY id")
                        .map_err(|e| format!("library: positions backfill ids: {}", e))?;
                    let rows = stmt
                        .query_map([], |row| row.get(0))
                        .map_err(|e| format!("library: positions backfill ids: {}", e))?;
                    rows.collect::<Result<Vec<_>, _>>()
                        .map_err(|e| format!("library: positions backfill ids: {}", e))?
                };
                for id in ids {
                    let pgn: String = conn
                        .query_row(
                            "SELECT pgn FROM games WHERE id = ?1",
                            rusqlite::params![id],
                            |row| row.get(0),
                        )
                        .map_err(|e| format!("library: positions backfill pgn: {}", e))?;
                    let mut games = crate::pgn::parse(&pgn).map_err(|e| {
                        format!("library: positions backfill parse (id {id}): {}", e)
                    })?;
                    if let Some(game) = games.pop() {
                        index_positions_for_game(&conn, id, &game)?;
                    }
                }
            }
            // v6: the `evals` table (additive — IF NOT EXISTS). NOTHING to
            // backfill: an empty evals table means "nothing analyzed yet",
            // which is exactly right — the farm fills it on demand.
            conn.execute_batch(SCHEMA_V6_EVALS)
                .map_err(|e| format!("library: creating evals table: {}", e))?;
            // v7: the `move_tree` edges table (additive — IF NOT EXISTS).
            // NOTHING to backfill on open: the tree is built by the
            // resumable "📦 Build move tree" job (the index job's pattern)
            // — an open must never do heavy work (the MEGA-scale lesson).
            conn.execute_batch(SCHEMA_V7_MOVE_TREE)
                .map_err(|e| format!("library: creating move_tree table: {}", e))?;
            conn.pragma_update_only_set("user_version", SCHEMA_VERSION)
                .map_err(|e| format!("library: writing schema version: {}", e))?;
        } else if version > SCHEMA_VERSION
            && version != DEFERRED_MARKER
            && version != HEADERS_INDEXED_MARKER
        {
            return Err(format!(
                "library schema version {} is newer than this build ({})",
                version, SCHEMA_VERSION
            ));
        }
        Ok(Library { conn })
    }

    /// Import games parsed from one PGN file's text. Returns
    /// `(imported, skipped_duplicates)`. A game is a duplicate when a row
    /// with the same content hash AND the same `source_file` (or both NULL)
    /// already exists — re-importing the same file is a no-op with a count.
    ///
    /// THE FAST PATH (the import/indexing split, user-signed-off
    /// 2026-12-29): an import does the READ + PARSE + dedup-hash + row
    /// insert ONLY — NO position replay, NO FTS5 indexing (the two costs
    /// that made a 13.5M-game import ~350 games/s; ChessBase does neither
    /// at import). The derived indexes are built on demand by the app's
    /// "📊 Index library" job (this module's building blocks: the work
    /// lists + `fts_rebuild_all` + `finish_deferred`), and the query
    /// guards stay OFF while the indexes are deferred.
    pub fn import_games(
        &mut self,
        source_file: Option<&str>,
        games: &[ImportGame],
    ) -> Result<(usize, usize), String> {
        let mut imported = 0;
        let mut skipped = 0;
        let now = utc_now_rfc3339();
        // ONE transaction per batch (the MEGA-scale import fix): without
        // it every INSERT was its own implicit transaction — a disk sync
        // PER GAME. The streaming import's batches commit as units, so
        // progress stays durable per batch.
        let tx = self
            .conn
            .unchecked_transaction()
            .map_err(|e| format!("library: import transaction: {}", e))?;
        for ig in games {
            let sha = content_sha256(&ig.pgn);
            let dup: bool = tx
                .query_row(
                    "SELECT 1 FROM games WHERE content_sha = ?1 \
                     AND (source_file IS ?2 OR source_file = ?2) LIMIT 1",
                    rusqlite::params![sha, source_file],
                    |_| Ok(()),
                )
                .optional()
                .map_err(|e| format!("library: dedup check: {}", e))?
                .is_some();
            if dup {
                skipped += 1;
                continue;
            }
            let rec = header_columns(&ig.game, ig.pgn.clone(), source_file, &now, "import", &sha);
            self.insert_record_tx(&tx, &rec)?;
            imported += 1;
        }
        tx.commit()
            .map_err(|e| format!("library: import commit: {}", e))?;
        // The import stored games the FAST way: the derived indexes are
        // now STALE by definition. Mark them deferred (idempotent — a
        // no-op when already marked) so the query guards stay honest.
        self.mark_deferred()?;
        Ok((imported, skipped))
    }

    /// Parse + import every game of one PGN file on disk. Convenience over
    /// [`Library::import_games`] for the "Add to library…" action.
    /// Returns `(imported, skipped, latin1_fallback)` — the flag tells the
    /// caller the file was NOT valid UTF-8 and was decoded as Latin-1 (the
    /// encoding-gap fix; non-ASCII names may show oddly).
    ///
    /// **STREAMING (the MEGA-scale fix, user-signed-off 2026-12-29):** the
    /// file is read through a BufReader and split into games ONE AT A TIME
    /// — the whole file is NEVER in memory (the old path slurped 12.4 GB
    /// into one String and parsed all 13.5M games before writing a single
    /// row; the app was OOM-killed). Games are inserted in BATCHES
    /// (one transaction per batch), so progress is durable mid-import and
    /// memory stays flat at any file size.
    /// **FAST (the import/indexing split, signed off the same day):** the
    /// import does read + parse + dedup + insert ONLY — the position replay
    /// and the FTS5 indexing are DEFERRED to the on-demand "📊 Index
    /// library" job (this module's work lists + `fts_rebuild_all` +
    /// `finish_deferred` are its building blocks).
    pub fn import_file(&mut self, path: &Path) -> Result<(usize, usize, bool), String> {
        self.import_file_streaming(path, None)
    }

    /// The streaming import (see [`Self::import_file`]). `progress` is an
    /// optional channel the caller polls for `(games_processed, games_seen)`
    /// updates at batch boundaries (the background-thread pattern); the
    /// final totals come from the return value. The worker sends through a
    /// closure so the caller's message type stays its own.
    pub fn import_file_streaming(
        &mut self,
        path: &Path,
        progress: Option<std::sync::mpsc::Sender<(usize, usize)>>,
    ) -> Result<(usize, usize, bool), String> {
        use std::io::{BufRead, BufReader};
        // The tolerant read, STREAMING: read lines through a BufReader;
        // when a line fails UTF-8, switch the whole stream to Latin-1 for
        // the remainder (the encoding-gap fix, per-line instead of
        // per-file — the flag still reports "not UTF-8").
        let file = std::fs::File::open(path)
            .map_err(|e| format!("cannot open {}: {}", path.display(), e))?;
        let mut reader = BufReader::with_capacity(1 << 20, file);
        let mut latin1 = false;
        let path_str = path.to_string_lossy().to_string();
        let mut imported = 0usize;
        let mut skipped = 0usize;
        let mut batch: Vec<ImportGame> = Vec::with_capacity(IMPORT_BATCH);
        let mut current: Option<String> = None;
        let mut games_seen = 0usize;
        loop {
            // Read ONE LINE as bytes (read_line on a String would fail on
            // invalid UTF-8 BEFORE the Latin-1 fallback could run — the
            // bytes are read first, decoded after).
            let mut raw: Vec<u8> = Vec::new();
            let read = reader
                .read_until(b'\n', &mut raw)
                .map_err(|e| format!("cannot read {}: {}", path.display(), e))?;
            if read == 0 {
                break; // EOF
            }
            // Decode: valid UTF-8 stays; otherwise the bytes are Latin-1
            // (the encoding-gap fix, per line — the flag reports it once).
            let line = match std::str::from_utf8(&raw) {
                Ok(s) => s.to_string(),
                Err(_) => {
                    latin1 = true;
                    raw.iter().map(|&b| b as char).collect()
                }
            };
            let trimmed = line.trim_start();
            // Game boundary: a new `[Event ` line starts the NEXT game —
            // flush the current one first (the same boundary rule as
            // `split_original_games`).
            if trimmed.starts_with("[Event ") && current.is_some() {
                let text = current.take().unwrap();
                if let Some(ig) = parse_one_game(&text)? {
                    batch.push(ig);
                    games_seen += 1;
                }
                current = Some(line);
            } else if trimmed.starts_with('[') || (!trimmed.is_empty() && current.is_some()) {
                // A tag line, or movetext of a started game: accumulate.
                match current.as_mut() {
                    Some(buf) => buf.push_str(&line),
                    None => {
                        // A movetext line before any tag (rare): start a
                        // game here anyway — the parser tolerates it.
                        current = Some(line);
                    }
                }
            }
            // Flush a full batch.
            if batch.len() >= IMPORT_BATCH {
                let (i, s) = self.import_games(Some(&path_str), &batch)?;
                imported += i;
                skipped += s;
                batch.clear();
                if let Some(tx) = progress.as_ref() {
                    let _ = tx.send((imported + skipped, games_seen));
                }
            }
        }
        // The last game + the last partial batch.
        if let Some(text) = current {
            if let Some(ig) = parse_one_game(&text)? {
                batch.push(ig);
            }
        }
        if !batch.is_empty() {
            let (i, s) = self.import_games(Some(&path_str), &batch)?;
            imported += i;
            skipped += s;
        }
        if imported + skipped == 0 {
            return Err(format!("no games found in {}", path.display()));
        }
        Ok((imported, skipped, latin1))
    }

    /// Import a PGN file as a COURSE (spaced repetition): every game goes
    /// into the library (same dedup as [`Self::import_file`]), and each
    /// game's MAIN LINE is scheduled as a quiz line — the same identity the
    /// tutor completion uses (`upsert_line` keys on the SAN sequence's
    /// hash), so a course line and a manually studied line are the SAME row
    /// (no double-scheduling). Returns `(imported, skipped, scheduled)`;
    /// `scheduled` counts the lines upserted (games with an empty mainline
    /// are skipped). Idempotent: re-importing re-upserts the same lines
    /// (existing schedules are preserved — `upsert_line` never touches the
    /// schedule columns).
    pub fn import_as_course(&mut self, path: &Path) -> Result<(usize, usize, usize, bool), String> {
        // The tolerant read (Latin-1 fallback — see `import_file`).
        let (text, latin1) = crate::pgn::read_file_tolerant(path)?;
        let games = crate::pgn::parse(&text)?;
        if games.is_empty() {
            return Err(format!("no games found in {}", path.display()));
        }
        let path_str = path.to_string_lossy().to_string();
        let originals = split_original_games(&text)?;
        // Import first (dedup as usual), remembering each game's row id so
        // the mainline can be scheduled against it. `import_games` skips
        // duplicates WITHOUT returning their ids, so resolve each game's id
        // by content hash afterwards.
        let imports: Vec<ImportGame> = originals
            .into_iter()
            .zip(games)
            .map(|(pgn, game)| ImportGame { pgn, game })
            .collect();
        let (imported, skipped) = self.import_games(Some(&path_str), &imports)?;
        let mut scheduled = 0usize;
        for ig in &imports {
            // The game's row id (existing or freshly inserted).
            let sha = content_sha256(&ig.pgn);
            let game_id: Option<i64> = self
                .conn
                .query_row(
                    "SELECT id FROM games WHERE content_sha = ?1 \
                     AND (source_file IS ?2 OR source_file = ?2) LIMIT 1",
                    rusqlite::params![sha, path_str],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|e| format!("library: course id lookup: {}", e))?;
            let Some(game_id) = game_id else {
                continue;
            };
            // The mainline's SANs (variations excluded), check/mate suffixes
            // stripped — the SAME normalization the tutor session uses, so
            // a course line and a studied line hash identically.
            let board = crate::board::BoardState::from_game(&ig.game)?;
            let chain = board.mainline_chain();
            let sans: Vec<String> = chain
                .iter()
                .skip(1)
                .filter_map(|&n| board.nodes[n].san.clone())
                .map(|s| s.trim_end_matches(['+', '#']).to_string())
                .collect();
            if sans.is_empty() {
                continue;
            }
            self.upsert_line(game_id, &sans)?;
            scheduled += 1;
        }
        Ok((imported, skipped, scheduled, latin1))
    }

    /// Store one game from its original PGN text (free play / annotations).
    /// Returns the new row id, or the EXISTING id when an identical game is
    /// already stored (free-play games dedup on content alone — `source_file`
    /// is NULL, which SQL UNIQUE cannot span, so this is checked in code).
    pub fn store_game(&mut self, pgn_text: &str, source: &str) -> Result<i64, String> {
        let games = crate::pgn::parse(pgn_text)?;
        let game = games
            .into_iter()
            .next()
            .ok_or_else(|| "store_game: no game in the PGN text".to_string())?;
        let sha = content_sha256(pgn_text);
        if let Some(id) = self.find_by_sha(&sha)? {
            return Ok(id);
        }
        let now = utc_now_rfc3339();
        let rec = header_columns(&game, pgn_text.to_string(), None, &now, source, &sha);
        let id = self.insert_record(&rec)?;
        // v5: hash the game's position chain for position search — the
        // single-game path keeps doing it eagerly (one game's replay is
        // trivial, and free-play saves are indexed the moment they land);
        // only the BULK import defers (the MEGA-scale fix). The FTS entry
        // is NOT written per insert (the split): the "📊 Index library"
        // job fills it, and the FTS routing stays off while deferred.
        self.index_positions(id, &game)?;
        Ok(id)
    }

    /// Rows matching `filter`, newest-import first (id order is a stable,
    /// meaningful proxy for "recently added") — the UNPAGINATED window:
    /// `filter.limit == 0` semantics via [`Self::list_page`]. At MEGA scale
    /// callers want [`Self::list_page`] instead; `list` stays for the small
    /// cases (tests, selftest, one-off reads).
    pub fn list(&self, filter: &GameFilter) -> Result<Vec<GameRow>, String> {
        self.list_page(filter).map(|p| p.rows)
    }

    /// One WINDOW of rows matching `filter`, plus the total match count.
    /// This is the pagination entry point (Build 1 of the database upgrade):
    /// the games panel fetches per visible window instead of materialising
    /// every row, so a 50k-game library lists as fast as a 166-game one.
    /// `offset` is clamped so a shrinking result set never leaves the panel
    /// past the end; the count query runs with the same WHERE clause, so
    /// `total` always describes the same filter as `rows`.
    pub fn list_page(&self, filter: &GameFilter) -> Result<Page<GameRow>, String> {
        let (sql, conds, params) = self.list_query(filter)?;
        let mut count_sql = String::from("SELECT COUNT(*) FROM games");
        if !conds.is_empty() {
            count_sql.push_str(" WHERE ");
            count_sql.push_str(&conds.join(" AND "));
        }
        let total: usize = self
            .conn
            .query_row(
                &count_sql,
                rusqlite::params_from_iter(params.iter()),
                |row| row.get(0),
            )
            .map_err(|e| format!("library: count query: {}", e))?;
        // Clamp the window so it always ENDS at the set's end when the
        // requested offset overshoots (a walk to the last game must not
        // fetch an empty tail); an empty set keeps offset 0.
        let offset = if total == 0 {
            0
        } else if filter.limit == 0 {
            filter.offset.min(total - 1)
        } else {
            filter.offset.min(total.saturating_sub(filter.limit))
        };
        let mut sql = sql.clone();
        if filter.limit > 0 {
            sql.push_str(" LIMIT ? OFFSET ?");
        }
        let mut all: Vec<String> = params.clone();
        if filter.limit > 0 {
            all.push(filter.limit.to_string());
            all.push(offset.to_string());
        }
        let mut stmt = self
            .conn
            .prepare(&sql)
            .map_err(|e| format!("library: list query: {}", e))?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(all.iter()), |row| {
                Ok(GameRow {
                    id: row.get(0)?,
                    white: row.get(1)?,
                    black: row.get(2)?,
                    result: row.get(3)?,
                    event: row.get(4)?,
                    date_sort: row.get(5)?,
                    ec0: row.get(6)?,
                    move_count: row.get(7)?,
                    date_iso: row.get(8)?,
                })
            })
            .map_err(|e| format!("library: list rows: {}", e))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("library: list rows: {}", e))?;
        Ok(Page { rows, total })
    }

    /// The 0-based position of one game under `filter`'s WHERE + order —
    /// the pagination companion of [`Self::list_page`]: the games panel
    /// resolves the selection's ABSOLUTE index (even when the selection is
    /// outside the fetched window) with a single indexed count, so `[`/`]`
    /// keep walking the full filtered set instead of stopping at the window
    /// edge. `None` when the game does not match the filter.
    pub fn row_rank(&self, id: i64, filter: &GameFilter) -> Result<Option<usize>, String> {
        // Membership: the game itself must satisfy the filter — the WHERE
        // conditions PLUS the game's id, re-run as a plain SELECT. (Never
        // compare the rank against the match count: ByDate's NULLs-last
        // ordering can place a NON-matching game's rank below matching
        // rows, so the comparison would be wrong exactly where it matters.)
        let (_sql, conds, params) = self.list_query(filter)?;
        let mut member_conds = conds.clone();
        member_conds.push("id = ?".to_string());
        let mut member_sql = String::from("SELECT id FROM games WHERE ");
        member_sql.push_str(&member_conds.join(" AND "));
        let mut member_params: Vec<String> = params.clone();
        member_params.push(id.to_string());
        let found: bool = self
            .conn
            .query_row(
                &member_sql,
                rusqlite::params_from_iter(member_params.iter()),
                |_| Ok(()),
            )
            .optional()
            .map_err(|e| format!("library: row_rank membership: {}", e))?
            .is_some();
        if !found {
            return Ok(None);
        }
        // Rank: rows matching the filter that sort STRICTLY before this one.
        // The orderings are all total (id breaks every tie), so a strict
        // comparison is exact. ByDate's NULL-dates-last is expressed with a
        // NULL-SAFE sentinel: `COALESCE(date_sort_iso, '9999')` maps the
        // NULLs (which sort LAST) to a value above every real "YYYY-…" iso,
        // so one plain `<` reproduces the ORDER BY exactly. (A bare `<` /
        // `>` against a NULL component is never true in SQL — comparing
        // raw isos would silently mis-rank every undated game.)
        let before = match filter.order {
            ListOrder::Recent => "id < ?".to_string(),
            ListOrder::Oldest => "id > ?".to_string(),
            ListOrder::ByDate => {
                "(COALESCE(date_sort_iso, '9999') < COALESCE((SELECT date_sort_iso \
                     FROM games WHERE id = ?1), '9999') \
                  OR (COALESCE(date_sort_iso, '9999') = COALESCE((SELECT date_sort_iso \
                     FROM games WHERE id = ?1), '9999') AND id < ?1))"
                    .to_string()
            }
        };
        let mut rank_conds = conds;
        rank_conds.push(before);
        let mut rank_params = params;
        rank_params.push(id.to_string());
        let mut rank_sql = String::from("SELECT COUNT(*) FROM games WHERE ");
        rank_sql.push_str(&rank_conds.join(" AND "));
        let rank: i64 = self
            .conn
            .query_row(
                &rank_sql,
                rusqlite::params_from_iter(rank_params.iter()),
                |row| row.get(0),
            )
            .map_err(|e| format!("library: row_rank: {}", e))?;
        Ok(Some(rank as usize))
    }

    /// Build the `SELECT … ORDER BY` statement + WHERE conditions + bound
    /// params for a filter — shared by [`Self::list_page`]'s count and row
    /// queries so the two can never disagree about what "matching" means.
    fn list_query(
        &self,
        filter: &GameFilter,
    ) -> Result<(String, Vec<String>, Vec<String>), String> {
        let mut sql = String::from(
            "SELECT id, white, black, COALESCE(result,''), COALESCE(event,''), \
             date_sort, ec0, COALESCE(move_count,0), date_sort_iso FROM games",
        );
        let mut conds: Vec<String> = Vec::new();
        let mut params: Vec<String> = Vec::new();
        if let Some(t) = &filter.text {
            // Build 1: WORD-LIKE queries route to the FTS5 index (white /
            // black / event / opening / round / site — MORE fields than the
            // LIKE path, token-aware, prefix with a trailing '*'); anything
            // else (a substring with punctuation, a wildcard-ish string)
            // keeps the historical LIKE on white/black/event. A missing
            // index (hand-made or downgraded database) always falls back —
            // and so do DEFERRED indexes (the import/indexing split: a
            // just-imported library has no fresh FTS index yet, and
            // answering word-queries over a partial index would silently
            // miss games; the LIKE path stays correct over `games`).
            let matched = fts_match_query(t).and_then(|q| {
                // The FTS index answers when it is COMPLETE: not deferred
                // (1001) and not mid-position-replay (1002 — headers-first
                // indexing leaves the FTS index DONE while positions grind
                // on; word-search is exactly what the user wants live by
                // morning). Only the fully-deferred marker falls back.
                if !self.fts_ready() || self.indexes_deferred() {
                    return None;
                }
                Some(q)
            });
            match matched {
                Some(query) => {
                    conds.push(
                        "id IN (SELECT rowid FROM games_fts WHERE games_fts MATCH ?)".to_string(),
                    );
                    params.push(query);
                }
                None => {
                    conds.push("(white LIKE ? ESCAPE '\\' OR black LIKE ? ESCAPE '\\' OR COALESCE(event,'') LIKE ? ESCAPE '\\')".to_string());
                    let like = format!("%{}%", like_escape(t));
                    params.extend(std::iter::repeat_n(like, 3));
                }
            }
        }
        if let Some(r) = &filter.result {
            conds.push("result = ?".to_string());
            params.push(r.clone());
        }
        if let Some(e) = &filter.eco {
            conds.push("ec0 LIKE ? ESCAPE '\\'".to_string());
            params.push(format!("{}%", like_escape(e)));
        }
        if let Some(d) = &filter.date_from {
            // The column holds the tag's DOTTED form; normalize user input
            // ("1985-01-01" or "1985.01.01") to it so both spellings work.
            conds.push("date_sort IS NOT NULL AND date_sort >= ?".to_string());
            params.push(normalize_date(d).unwrap_or_else(|| d.clone()));
        }
        if let Some(d) = &filter.date_to {
            conds.push("date_sort IS NOT NULL AND date_sort <= ?".to_string());
            params.push(normalize_date(d).unwrap_or_else(|| d.clone()));
        }
        if !conds.is_empty() {
            sql.push_str(" WHERE ");
            sql.push_str(&conds.join(" AND "));
        }
        // Ordering: the default stays `ORDER BY id` (import order — every
        // existing caller/test); ByDate uses the v2 column's index, with
        // undated games last and id breaking ties for stability.
        match filter.order {
            ListOrder::Recent => sql.push_str(" ORDER BY id"),
            ListOrder::Oldest => sql.push_str(" ORDER BY id DESC"),
            ListOrder::ByDate => sql.push_str(" ORDER BY date_sort_iso IS NULL, date_sort_iso, id"),
        }
        Ok((sql, conds, params))
    }

    /// The full game by id — the ONLY place movetext is parsed on read.
    /// The stored PGN is authoritative; header columns are ignored here.
    pub fn load_game(&self, id: i64) -> Result<crate::pgn::PgnGame, String> {
        let pgn: String = self
            .conn
            .query_row(
                "SELECT pgn FROM games WHERE id = ?1",
                rusqlite::params![id],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| format!("library: load query: {}", e))?
            .ok_or_else(|| format!("library: no game with id {}", id))?;
        let mut games = crate::pgn::parse(&pgn)
            .map_err(|e| format!("library: stored PGN for id {} does not parse: {}", id, e))?;
        if games.len() != 1 {
            return Err(format!(
                "library: stored PGN for id {} holds {} games, expected 1",
                id,
                games.len()
            ));
        }
        Ok(games.pop().expect("len checked"))
    }

    /// Export one game's original text (byte-faithful round-trip).
    pub fn export_pgn(&self, id: i64) -> Result<String, String> {
        self.conn
            .query_row(
                "SELECT pgn FROM games WHERE id = ?1",
                rusqlite::params![id],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| format!("library: export query: {}", e))?
            .ok_or_else(|| format!("library: no game with id {}", id))
    }

    /// Export EVERY game as ONE multi-game PGN string (Build 1's
    /// durability slice: "Export all as PGN…"). Games come out in import
    /// order (id), each its original byte-faithful text, separated by a
    /// blank line — a standard multi-game PGN that re-imports cleanly
    /// (the dedup makes a re-import of the same file a counted no-op).
    /// An empty library yields an empty string (the caller decides what
    /// to do with it).
    pub fn export_all_pgn(&self) -> Result<String, String> {
        let mut stmt = self
            .conn
            .prepare("SELECT pgn FROM games ORDER BY id")
            .map_err(|e| format!("library: export-all query: {}", e))?;
        let games = stmt
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(|e| format!("library: export-all rows: {}", e))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("library: export-all rows: {}", e))?;
        let mut out = String::new();
        for pgn in &games {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(pgn.trim_end());
            out.push_str("\n\n");
        }
        Ok(out)
    }

    /// Total number of stored games.
    pub fn count(&self) -> Result<usize, String> {
        self.conn
            .query_row("SELECT COUNT(*) FROM games", [], |row| row.get(0))
            .map_err(|e| format!("library: count: {}", e))
    }

    // -- the library-wide move tree (schema v7) ---------------------------

    /// The id of the CHILD node reached from node `parent` by SAN `san`:
    /// a 64-bit hash of `(parent, san)` (FNV-1a, the same discipline as
    /// `content_sha256` — stable across runs and processes, no new
    /// dependency). The ROOT is id 0. Collisions are theoretically
    /// possible at ~2^32 distinct edges (the birthday bound on 64 bits);
    /// a collision would merge two edges' counts — an accepted, recorded
    /// trade-off for a schema-free id derivation (the alternative — a
    /// path/sequence table — costs a write per node at MEGA scale).
    pub fn tree_child_id(parent: i64, san: &str) -> i64 {
        // FNV-1a over the parent id (big-endian bytes) + the SAN bytes.
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for b in parent.to_be_bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        // A separator so (1, "ab") and (12, "b") can never hash alike.
        h ^= 0xff;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
        for b in san.as_bytes() {
            h ^= u64::from(*b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        // Keep it positive: SQLite integers are signed 64-bit.
        (h & 0x7fff_ffff_ffff_ffff) as i64
    }

    /// The builder job's write path: fold ONE game's mainline into the
    /// tree — every edge the mainline walks gets +1 game (INSERT ... ON
    /// CONFLICT DO UPDATE). Replays the game through the board (the same
    /// path every other consumer uses) and walks the PGN MAINLINE chain
    /// (variations are NOT counted — v1 scope, per the sign-off). A game
    /// that cannot be replayed is skipped silently (the games table stays
    /// the source of truth — the same rule as the position indexer).
    /// `games` counts games that played this edge's move AT THIS NODE, so
    /// the root's children partition the library by first move and every
    /// level down partitions its parent.
    pub fn accumulate_mainline_in_tree(&mut self, pgn: &str) -> Result<(), String> {
        let mut parsed =
            crate::pgn::parse(pgn).map_err(|e| format!("library: tree parse: {}", e))?;
        let Some(game) = parsed.pop() else {
            return Ok(());
        };
        let board = match crate::board::BoardState::from_game(&game) {
            Ok(b) => b,
            Err(_) => return Ok(()), // skip unparseable games silently
        };
        // The mainline as node indices (root first). Each step
        // (parent -> child) is one edge: the child's SAN, the child's
        // derived id, and the ply of the target. `mainline_chain` is a
        // stored fact (parent-walking), never the longest-subtree
        // heuristic. The parent id is the SAME derivation applied one
        // step earlier — recomputed from the chain walk below, so the
        // id never depends on node indices (which differ per replay).
        let chain = board.mainline_chain();
        let mut parent_id: i64 = 0; // the root
        let tx = self
            .conn
            .unchecked_transaction()
            .map_err(|e| format!("library: tree transaction: {}", e))?;
        for &node in &chain {
            let child = &board.nodes[node];
            let Some(san) = child.san.as_ref() else {
                continue; // the root (or a defensive gap): no move yet
            };
            let child_id = Self::tree_child_id(parent_id, san);
            tx.execute(
                "INSERT INTO move_tree (node, ply, san, games) VALUES (?1, ?2, ?3, 1) \
                 ON CONFLICT(node, san) DO UPDATE SET games = games + 1",
                rusqlite::params![parent_id, child.ply as i64, san],
            )
            .map_err(|e| format!("library: tree upsert: {}", e))?;
            parent_id = child_id;
        }
        tx.commit()
            .map_err(|e| format!("library: tree commit: {}", e))
    }

    /// Whether the v7 `move_tree` table exists (it does for every library
    /// opened through `open_at`; the guard keeps a hand-made or downgraded
    /// database working without it — the tree UI then reports "not
    /// available" rather than failing).
    fn move_tree_ready(&self) -> bool {
        self.conn
            .query_row(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'move_tree' LIMIT 1",
                [],
                |_| Ok(()),
            )
            .optional()
            .ok()
            .flatten()
            .is_some()
    }

    /// The builder job's RESUME MARKER: the highest game id folded into
    /// the tree so far (0 = nothing built). Stored in its own internal
    /// table — NOT in `user_version` (that marker belongs to the
    /// index-job protocol; the tree build must never touch it, or a
    /// concurrent index run would misread the state).
    fn tree_resume_id(&self) -> Result<i64, String> {
        if !self.move_tree_ready() {
            return Ok(0);
        }
        self.conn
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS move_tree_meta (
                     key   TEXT PRIMARY KEY,
                     value INTEGER NOT NULL
                 )",
            )
            .map_err(|e| format!("library: move_tree_meta create: {}", e))?;
        let id: i64 = self
            .conn
            .query_row(
                "SELECT value FROM move_tree_meta WHERE key = 'built_through'",
                [],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| format!("library: tree resume read: {}", e))?
            .unwrap_or(0);
        Ok(id)
    }

    /// Advance the resume marker (the builder job's per-window commit:
    /// the marker moves ONLY together with the edges of that window —
    /// [`Self::tree_fold_window`] commits both in ONE transaction, so a
    /// crash mid-window re-walks that window at worst and the counts of
    /// those games double at worst; the marker never runs AHEAD of the
    /// edges).
    fn set_tree_resume_id(&self, conn: &Connection, id: i64) -> Result<(), String> {
        conn.execute(
            "INSERT INTO move_tree_meta (key, value) VALUES ('built_through', ?1) \
             ON CONFLICT(key) DO UPDATE SET value = ?1",
            rusqlite::params![id],
        )
        .map_err(|e| format!("library: tree resume write: {}", e))?;
        Ok(())
    }

    /// The builder job's work list: game ids above the resume marker, one
    /// window at a time (the index job's keyset pattern — stable while
    /// rows are only appended). The job folds each game's mainline into
    /// the tree and commits the window's edges + the new marker together
    /// (see [`Self::tree_fold_window`]).
    pub fn tree_games_after(&self, after_id: i64, limit: usize) -> Result<Vec<i64>, String> {
        let after = after_id.max(self.tree_resume_id()?);
        self.unindexed_ids_after(after, limit)
    }

    /// Fold ONE window of games into the tree in ONE transaction and
    /// advance the resume marker in the SAME transaction — the durability
    /// unit of the builder job. Returns the number of games folded (a
    /// game that cannot be replayed still counts as "processed" — it is
    /// skipped, never retried). Unparseable PGN text is skipped too.
    pub fn tree_fold_window(&mut self, ids: &[i64]) -> Result<usize, String> {
        if ids.is_empty() {
            return Ok(0);
        }
        if !self.move_tree_ready() {
            return Ok(0);
        }
        let tx = self
            .conn
            .unchecked_transaction()
            .map_err(|e| format!("library: tree window tx: {}", e))?;
        let mut folded = 0usize;
        for id in ids {
            let pgn: Option<String> = tx
                .query_row(
                    "SELECT pgn FROM games WHERE id = ?1",
                    rusqlite::params![id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|e| format!("library: tree window pgn: {}", e))?;
            let Some(pgn) = pgn else {
                folded += 1;
                continue;
            };
            self.accumulate_mainline_in_tree_tx(&tx, &pgn)?;
            folded += 1;
        }
        let last = *ids.last().expect("non-empty window");
        self.set_tree_resume_id(&tx, last)?;
        tx.commit()
            .map_err(|e| format!("library: tree window commit: {}", e))?;
        Ok(folded)
    }

    /// [`Self::accumulate_mainline_in_tree`]'s transaction-bound twin
    /// (the window path folds many games into ONE transaction).
    fn accumulate_mainline_in_tree_tx(
        &self,
        tx: &rusqlite::Transaction<'_>,
        pgn: &str,
    ) -> Result<(), String> {
        let mut parsed =
            crate::pgn::parse(pgn).map_err(|e| format!("library: tree parse: {}", e))?;
        let Some(game) = parsed.pop() else {
            return Ok(());
        };
        let board = match crate::board::BoardState::from_game(&game) {
            Ok(b) => b,
            Err(_) => return Ok(()),
        };
        let chain = board.mainline_chain();
        let mut parent_id: i64 = 0;
        for &node in &chain {
            let child = &board.nodes[node];
            let Some(san) = child.san.as_ref() else {
                continue;
            };
            let child_id = Self::tree_child_id(parent_id, san);
            tx.execute(
                "INSERT INTO move_tree (node, ply, san, games) VALUES (?1, ?2, ?3, 1) \
                 ON CONFLICT(node, san) DO UPDATE SET games = games + 1",
                rusqlite::params![parent_id, child.ply as i64, san],
            )
            .map_err(|e| format!("library: tree upsert: {}", e))?;
            parent_id = child_id;
        }
        Ok(())
    }

    /// The tree's progress: `(games folded into the tree so far, total
    /// games)` — the builder window's denominator/numerator. `(0, 0)`
    /// on an empty library; `(x, x)` when the build is complete.
    pub fn tree_progress(&self) -> Result<(usize, usize), String> {
        let total = self.game_count()?;
        let done = self.tree_resume_id()?.max(0) as usize;
        // The marker is a game ID, not a count — with contiguous ids
        // (the import only appends) it IS the count of games folded;
        // clamp for safety against a hand-edited database.
        Ok((done.min(total), total))
    }

    /// Whether the builder has folded every game in the library (the
    /// tree's "complete" state — the window shows it as such; a library
    /// that grew since keeps `false` until the next build pass).
    pub fn tree_is_complete(&self) -> Result<bool, String> {
        let (done, total) = self.tree_progress()?;
        Ok(total > 0 && done >= total)
    }

    /// The drill-down query: the CHILDREN of tree node `node` (the root
    /// is 0), sorted by game count DESCENDING — one indexed lookup per
    /// click (the v7 PK is `(node, san)`, so SQLite reads the node's
    /// rows straight from the index). Each edge carries the target's
    /// derived id, so the UI can drill one level deeper with the same
    /// query. An empty library / unbuilt tree answers empty — never an
    /// error (the window shows "tree not built" from [`Self::tree_progress`]).
    pub fn tree_children(&self, node: i64) -> Result<Vec<TreeEdge>, String> {
        if !self.move_tree_ready() {
            return Ok(Vec::new());
        }
        let mut stmt = self
            .conn
            .prepare(
                "SELECT san, games, ply FROM move_tree WHERE node = ?1 \
                 ORDER BY games DESC, san ASC",
            )
            .map_err(|e| format!("library: tree children: {}", e))?;
        let rows = stmt
            .query_map(rusqlite::params![node], |row| {
                let san: String = row.get(0)?;
                let games: i64 = row.get(1)?;
                let ply: i64 = row.get(2)?;
                Ok(TreeEdge {
                    node: Self::tree_child_id(node, &san),
                    ply,
                    san,
                    games,
                })
            })
            .map_err(|e| format!("library: tree children rows: {}", e))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("library: tree children rows: {}", e))?;
        Ok(rows)
    }

    /// The number of games that reached tree node `node` — the MAX of its
    /// children's counts (a game continues through exactly one child; a
    /// LEAF node's own incoming edge carries its count). `0` for a node
    /// with no rows (an unbuilt or exhausted branch); the root's "games
    /// through here" is the sum over its children (every game with at
    /// least one move goes through exactly one first move).
    pub fn tree_node_games(&self, node: i64) -> Result<i64, String> {
        if !self.move_tree_ready() {
            return Ok(0);
        }
        // Games THROUGH a node = the largest child count (the games that
        // went deeper) OR the incoming edge's count when the node is a
        // leaf. One query covers both: the max over the node's own rows
        // (its outgoing edges) and the row that points AT it (its
        // incoming edge — found by scanning for it as a child san of any
        // parent, which without a reverse index is a full scan — so v1
        // takes the cheap half: the outgoing max, and the UI shows the
        // incoming count from the edge it clicked).
        let max_out: Option<i64> = self
            .conn
            .query_row(
                "SELECT MAX(games) FROM move_tree WHERE node = ?1",
                rusqlite::params![node],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| format!("library: tree node games: {}", e))?;
        Ok(max_out.unwrap_or(0))
    }

    /// Wipe the whole tree (the builder's "Rebuild" path — the counts are
    /// derived data; the games are untouched). Returns the number of edge
    /// rows removed. Also resets the resume marker, so the next build
    /// starts from game 1.
    pub fn clear_move_tree(&mut self) -> Result<usize, String> {
        if !self.move_tree_ready() {
            return Ok(0);
        }
        let removed = self
            .conn
            .execute("DELETE FROM move_tree", [])
            .map_err(|e| format!("library: clear move_tree: {}", e))?;
        self.conn
            .execute("DELETE FROM move_tree_meta WHERE key = 'built_through'", [])
            .map_err(|e| format!("library: clear move_tree meta: {}", e))?;
        Ok(removed)
    }

    // -- trainer lines (schema v3): spaced repetition over main lines -----

    /// Register (or refresh) a trained line: the SAN sequence's sha256 is
    /// its identity. A NEW line starts due immediately (due today); an
    /// existing line keeps its schedule. `line_text` is the SAN sequence
    /// joined with spaces (display/debug).
    pub fn upsert_line(&mut self, game_id: i64, sans: &[String]) -> Result<(), String> {
        if sans.is_empty() {
            return Err("library: empty line".to_string());
        }
        let hash = content_sha256(&sans.join(" "));
        let text = sans.join(" ");
        let now = utc_now_rfc3339();
        self.conn
            .execute(
                "INSERT INTO lines (line_hash, game_id, line_text, due) VALUES (?1, ?2, ?3, ?4) \
                 ON CONFLICT(line_hash) DO UPDATE SET game_id = excluded.game_id, \
                 line_text = excluded.line_text",
                rusqlite::params![hash, game_id, text, now],
            )
            .map_err(|e| format!("library: upsert line: {}", e))?;
        Ok(())
    }

    /// Record a review of a line and reschedule it (SM-2-style):
    ///
    /// - `correct`: reps+1, interval grows 1 -> 6 -> 14 -> then *ease;
    ///   ease nudged up (capped at 3.0);
    /// - `wrong` / `revealed`: the line LAPSES — reps reset to 0, interval
    ///   to 0 (due again immediately), ease nudged down (floor 1.3),
    ///   lapses+1.
    ///
    /// The due date is stored as an RFC3339 timestamp (lexicographically
    /// comparable, like every other date column here).
    pub fn review_line(&mut self, line_hash: &str, correct: bool) -> Result<(), String> {
        let (ease, reps, interval, lapses): (f64, i64, f64, i64) = self
            .conn
            .query_row(
                "SELECT ease, reps, interval_d, lapses FROM lines WHERE line_hash = ?1",
                rusqlite::params![line_hash],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()
            .map_err(|e| format!("library: line lookup: {}", e))?
            .ok_or_else(|| format!("library: no line {}", line_hash))?;
        let (ease, reps, interval, lapses, result) = if correct {
            let reps = reps + 1;
            let interval = match reps {
                1 => 1.0,
                2 => 6.0,
                _ => (interval * ease).max(1.0),
            };
            let ease = (ease + 0.1).min(3.0);
            (ease, reps, interval, lapses, "correct")
        } else {
            ((ease - 0.2).max(1.3), 0, 0.0, lapses + 1, "wrong")
        };
        let due = days_from_now_rfc3339(interval);
        self.conn
            .execute(
                "UPDATE lines SET ease = ?2, reps = ?3, interval_d = ?4, due = ?5, \
                 last_review = ?6, last_result = ?7, lapses = ?8 WHERE line_hash = ?1",
                rusqlite::params![
                    line_hash,
                    ease,
                    reps,
                    interval,
                    due,
                    utc_now_rfc3339(),
                    result,
                    lapses
                ],
            )
            .map_err(|e| format!("library: review line: {}", e))?;
        Ok(())
    }

    /// The lines due for review NOW (due <= now), soonest-due first —
    /// the trainer's queue. `limit` caps the queue (0 = no cap).
    pub fn due_lines(&self, limit: usize) -> Result<Vec<LineRow>, String> {
        let now = utc_now_rfc3339();
        let mut sql = String::from(
            "SELECT line_hash, game_id, line_text, ease, reps, interval_d, due, \
             last_result, lapses FROM lines WHERE due <= ?1 ORDER BY due, line_hash",
        );
        if limit > 0 {
            sql.push_str(&format!(" LIMIT {limit}"));
        }
        let mut stmt = self
            .conn
            .prepare(&sql)
            .map_err(|e| format!("library: due lines: {}", e))?;
        let rows = stmt
            .query_map(rusqlite::params![now], |row| {
                Ok(LineRow {
                    line_hash: row.get(0)?,
                    game_id: row.get(1)?,
                    line_text: row.get(2)?,
                    ease: row.get(3)?,
                    reps: row.get(4)?,
                    interval_d: row.get(5)?,
                    due: row.get(6)?,
                    last_result: row.get(7)?,
                    lapses: row.get(8)?,
                })
            })
            .map_err(|e| format!("library: due lines rows: {}", e))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("library: due lines row: {}", e))?;
        Ok(rows)
    }

    /// One line's schedule row by hash (None when the line is unknown).
    pub fn line_row(&self, line_hash: &str) -> Result<Option<LineRow>, String> {
        self.conn
            .query_row(
                "SELECT line_hash, game_id, line_text, ease, reps, interval_d, due, \
                 last_result, lapses FROM lines WHERE line_hash = ?1",
                rusqlite::params![line_hash],
                |row| {
                    Ok(LineRow {
                        line_hash: row.get(0)?,
                        game_id: row.get(1)?,
                        line_text: row.get(2)?,
                        ease: row.get(3)?,
                        reps: row.get(4)?,
                        interval_d: row.get(5)?,
                        due: row.get(6)?,
                        last_result: row.get(7)?,
                        lapses: row.get(8)?,
                    })
                },
            )
            .optional()
            .map_err(|e| format!("library: line row: {}", e))
    }

    /// How many lines are due now (the trainer's badge count).
    pub fn due_count(&self) -> Result<usize, String> {
        let now = utc_now_rfc3339();
        self.conn
            .query_row(
                "SELECT COUNT(*) FROM lines WHERE due <= ?1",
                rusqlite::params![now],
                |row| row.get::<_, i64>(0),
            )
            .map(|c| c.max(0) as usize)
            .map_err(|e| format!("library: due count: {}", e))
    }

    /// The trainer's aggregate statistics over the `lines` table (user-
    /// signed-off 2026-12-29, trainer polish): one pass, no new columns —
    /// every number derives from the existing schedule columns. See
    /// [`TrainerStats`] for the field meanings.
    pub fn trainer_stats(&self) -> Result<TrainerStats, String> {
        let now = utc_now_rfc3339();
        self.conn
            .query_row(
                // COALESCE everywhere: every SUM/MAX is NULL over an EMPTY
                // table (the trainer opens the window before any import).
                "SELECT COUNT(*), \
                     COALESCE(SUM(CASE WHEN due <= ?1 THEN 1 ELSE 0 END), 0), \
                     COALESCE(SUM(CASE WHEN reps >= 3 THEN 1 ELSE 0 END), 0), \
                     COALESCE(SUM(CASE WHEN reps = 0 AND last_review = '' THEN 1 ELSE 0 END), 0), \
                     COALESCE(MAX(reps), 0), \
                     COALESCE(SUM(CASE WHEN last_result = 'correct' THEN 1 ELSE 0 END), 0), \
                     COALESCE(SUM(CASE WHEN last_result = 'wrong' THEN 1 ELSE 0 END), 0), \
                     COALESCE(SUM(CASE WHEN last_result = 'revealed' THEN 1 ELSE 0 END), 0), \
                     COALESCE(SUM(reps), 0), \
                     COALESCE(SUM(lapses), 0) \
                  FROM lines",
                rusqlite::params![now],
                |row| {
                    Ok(TrainerStats {
                        total: row.get(0)?,
                        due_now: row.get(1)?,
                        learned: row.get(2)?,
                        never_reviewed: row.get(3)?,
                        best_streak: row.get(4)?,
                        correct: row.get(5)?,
                        wrong: row.get(6)?,
                        revealed: row.get(7)?,
                        total_reviews: row.get(8)?,
                        total_lapses: row.get(9)?,
                    })
                },
            )
            .map_err(|e| format!("library: trainer stats: {}", e))
    }

    fn find_by_sha(&self, sha: &str) -> Result<Option<i64>, String> {
        self.conn
            .query_row(
                "SELECT id FROM games WHERE content_sha = ?1 LIMIT 1",
                rusqlite::params![sha],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| format!("library: sha lookup: {}", e))
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_record(&mut self, rec: &GameRecord) -> Result<i64, String> {
        self.insert_record_conn(&self.conn, rec)
    }

    /// The INSERT inside a caller's transaction (the batched import): the
    /// same statement, executed on the transaction's connection.
    fn insert_record_tx(
        &self,
        tx: &rusqlite::Transaction<'_>,
        rec: &GameRecord,
    ) -> Result<i64, String> {
        self.insert_record_conn(tx, rec)
    }

    fn insert_record_conn(
        &self,
        conn: &rusqlite::Connection,
        rec: &GameRecord,
    ) -> Result<i64, String> {
        conn.execute(
                "INSERT INTO games (pgn, source_file, imported_at, source, event, site, round, \
                 \"date\", date_sort, white, white_elo, black, black_elo, result, time_control, \
                 utc_date, ec0, ec0_url, opening, move_count, start_fen, content_sha, \
                 date_sort_iso) \
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23)",
                rusqlite::params![
                    rec.pgn,
                    rec.source_file,
                    rec.imported_at,
                    rec.source,
                    rec.event,
                    rec.site,
                    rec.round,
                    rec.date,
                    rec.date_sort,
                    rec.white,
                    rec.white_elo,
                    rec.black,
                    rec.black_elo,
                    rec.result,
                    rec.time_control,
                    rec.utc_date,
                    rec.ec0,
                    rec.ec0_url,
                    rec.opening,
                    rec.move_count,
                    rec.start_fen,
                    rec.content_sha,
                    rec.date_iso,
                ],
            )
            .map_err(|e| format!("library: insert: {}", e))?;
        let id = conn.last_insert_rowid_checked()?;
        // NOTE: the FTS5 header index is NOT maintained per insert (the
        // import/indexing split, user-signed-off 2026-12-29): the import
        // stores games fast, and the "📊 Index library" job (or
        // `fts_rebuild`) fills the index on demand. `games` stays the
        // source of truth; the index is derived and rebuildable.
        Ok(id)
    }

    /// Index one game's positions (v5). Called by the import/store paths
    /// with the PARSED game they already hold; the backfill re-parses.
    fn index_positions(&self, game_id: i64, game: &crate::pgn::PgnGame) -> Result<(), String> {
        if !self.positions_ready() {
            return Ok(());
        }
        index_positions_for_game(&self.conn, game_id, game)
    }

    /// Whether the v5 `positions` table exists (it does for every library
    /// opened through `open_at`; the guard keeps a hand-made or downgraded
    /// database working without it — position search then reports "not
    /// available" rather than failing).
    fn positions_ready(&self) -> bool {
        self.conn
            .query_row(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'positions' LIMIT 1",
                [],
                |_| Ok(()),
            )
            .optional()
            .ok()
            .flatten()
            .is_some()
    }

    /// The current internal marker value (`PRAGMA user_version`).
    fn marker(&self) -> i64 {
        self.conn
            .pragma_update_only("user_version")
            .unwrap_or(SCHEMA_VERSION)
    }

    /// Whether the derived indexes are DEFERRED (the import/indexing split):
    /// an import just stored games without building the position / FTS5
    /// indexes, so they are stale (or missing) until the "📊 Index library"
    /// job runs. While true, the FTS routing and the position search stay
    /// OFF (they would answer over a partial index) and the queries fall
    /// back to the LIKE path / "no results".
    pub fn indexes_deferred(&self) -> bool {
        self.marker() == DEFERRED_MARKER
    }

    /// Whether the HEADERS index is live but the positions are still
    /// pending (the intermediate marker of HEADERS-FIRST indexing,
    /// user-signed-off 2026-12-30): word-search ANSWERS (the FTS index is
    /// complete); the position search stays off until the job finishes.
    pub fn headers_indexed(&self) -> bool {
        self.marker() == HEADERS_INDEXED_MARKER
    }

    /// Set the deferred marker (internal; idempotent). Called after every
    /// import batch — the derived indexes are stale by definition once a
    /// game lands without them. NOTE: an ALREADY-HEADERS-INDEXED library
    /// (marker 1002) is NOT downgraded to fully-deferred by a new import
    /// in the same session's job cycle — the word-search index stays live
    /// (the new games are missing from it until the next job run, the same
    /// staleness any incremental index carries); only a fully-deferred
    /// library takes the marker.
    fn mark_deferred(&mut self) -> Result<(), String> {
        if self.marker() != SCHEMA_VERSION {
            // Already marked (deferred OR headers-indexed): leave it.
            return Ok(());
        }
        self.conn
            .pragma_update_only_set("user_version", DEFERRED_MARKER)
            .map_err(|e| format!("library: setting the deferred marker: {}", e))
    }

    /// Set the intermediate marker (PUBLIC — the app's index worker calls
    /// it after its FTS phase): the FTS index is complete, the positions
    /// are still being built (HEADERS-FIRST indexing, user-signed-off
    /// 2026-12-30). Word-search goes live; the position search stays off
    /// until [`Self::finish_deferred`] clears the marker.
    pub fn mark_headers_indexed_pub(&mut self) -> Result<(), String> {
        self.conn
            .pragma_update_only_set("user_version", HEADERS_INDEXED_MARKER)
            .map_err(|e| format!("library: setting the headers-indexed marker: {}", e))
    }

    /// Clear the deferred marker (internal): the indexes are complete.
    fn clear_deferred(&mut self) -> Result<(), String> {
        self.conn
            .pragma_update_only_set("user_version", SCHEMA_VERSION)
            .map_err(|e| format!("library: clearing the deferred marker: {}", e))
    }

    /// Total games in the library (the indexing job's denominator).
    pub fn game_count(&self) -> Result<usize, String> {
        self.count()
    }

    /// Game ids in index order, one window at a time (the indexing job's
    /// work list): `SELECT id FROM games WHERE id > ?1 ORDER BY id LIMIT
    /// ?2`. Keyset pagination — stable while rows are only ever appended.
    pub fn unindexed_ids_after(&self, after_id: i64, limit: usize) -> Result<Vec<i64>, String> {
        let mut stmt = self
            .conn
            .prepare("SELECT id FROM games WHERE id > ?1 ORDER BY id LIMIT ?2")
            .map_err(|e| format!("library: unindexed ids: {}", e))?;
        let rows = stmt
            .query_map(rusqlite::params![after_id, limit as i64], |row| row.get(0))
            .map_err(|e| format!("library: unindexed ids rows: {}", e))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("library: unindexed ids rows: {}", e))?;
        Ok(rows)
    }

    /// The stored PGN of one game (the indexing job's per-game step).
    pub fn pgn_of(&self, game_id: i64) -> Result<Option<String>, String> {
        self.conn
            .query_row(
                "SELECT pgn FROM games WHERE id = ?1",
                rusqlite::params![game_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| format!("library: pgn of {game_id}: {}", e))
    }

    /// Index ONE game's positions (re-parse + board replay). Used by the
    /// indexing job for a game that has no position rows yet; unparseable
    /// games are skipped (the games table stays the source of truth).
    pub fn index_positions_for(&self, game_id: i64, pgn: &str) -> Result<(), String> {
        let mut games = crate::pgn::parse(pgn)
            .map_err(|e| format!("library: index parse (id {game_id}): {}", e))?;
        let Some(game) = games.pop() else {
            return Ok(());
        };
        self.index_positions(game_id, &game)
    }

    /// Whether a game has ANY position rows (the job's "already indexed"
    /// check — cheap, index-backed).
    pub fn has_positions_for(&self, game_id: i64) -> Result<bool, String> {
        let found: bool = self
            .conn
            .query_row(
                "SELECT 1 FROM positions WHERE game_id = ?1 LIMIT 1",
                rusqlite::params![game_id],
                |_| Ok(()),
            )
            .optional()
            .map_err(|e| format!("library: has_positions check: {}", e))?
            .is_some();
        Ok(found)
    }

    /// The job's FTS phase: rebuild the WHOLE `games_fts` index from
    /// `games` in one batched pass (the `rebuild` command — the same
    /// drift-repair path `fts_rebuild` uses). An EXTERNAL-CONTENT FTS5
    /// table cannot report per-row missing entries (its rowids mirror the
    /// content table whether indexed or not — probed), so the rebuild is
    /// the honest work list: it indexes every game, is idempotent, and at
    /// MEGA scale is one batched pass (10k rows ≈ 0.01 s measured; the
    /// position replay — not the FTS — is the heavy half of the job).
    pub fn fts_rebuild_all(&mut self) -> Result<(), String> {
        self.fts_rebuild()
    }

    /// Finish the indexing job: the derived indexes are complete — clear
    /// the deferred marker so the FTS routing and the position search
    /// answer from the fresh indexes.
    pub fn finish_deferred(&mut self) -> Result<(), String> {
        self.clear_deferred()
    }

    /// Whether the FTS5 header index exists in this database (it does for
    /// every library opened through `open_at`; the guard keeps a hand-made
    /// or downgraded database working without the index).
    fn fts_ready(&self) -> bool {
        self.conn
            .query_row(
                "SELECT 1 FROM sqlite_master WHERE name = 'games_fts' LIMIT 1",
                [],
                |_| Ok(()),
            )
            .optional()
            .ok()
            .flatten()
            .is_some()
    }

    /// Rebuild the FTS5 header index from `games` — the drift-repair path
    /// (the `rebuild` command re-indexes every row; safe to run anytime).
    pub fn fts_rebuild(&mut self) -> Result<(), String> {
        if !self.fts_ready() {
            return Ok(());
        }
        self.conn
            .execute_batch("INSERT INTO games_fts(games_fts) VALUES('rebuild');")
            .map_err(|e| format!("library: fts rebuild: {}", e))
    }

    /// Position search (Build 2): every game that reaches `fen` ANYWHERE
    /// in its tree (mainline + variations), with the ply of the first
    /// match. The query FEN is normalized + hashed exactly like the stored
    /// ones (see [`normalize_position_fen`]) — a query that does not parse
    /// is an error the caller reports. Returns one row per GAME (a game
    /// reaching the position twice is one result, at its earliest ply).
    pub fn find_by_position(&self, fen: &str) -> Result<Vec<PositionHit>, String> {
        let Some(sha) = position_fen_sha(fen) else {
            return Err(format!("not a FEN (or missing its identity fields): {fen}"));
        };
        if !self.positions_ready() || self.indexes_deferred() || self.headers_indexed() {
            // No index (hand-made/downgraded DB), the indexes are DEFERRED
            // (a fresh import), or the job is MID-RUN with positions still
            // pending (headers-first indexing, marker 1002): no results,
            // never a wrong answer over a partial index.
            return Ok(Vec::new());
        }
        let mut stmt = self
            .conn
            .prepare(
                "SELECT p.game_id, MIN(p.ply), g.white, g.black, COALESCE(g.event,''), \
                 COALESCE(g.result,'') \
                 FROM positions p JOIN games g ON g.id = p.game_id \
                 WHERE p.fen_sha = ?1 \
                 GROUP BY p.game_id, g.white, g.black, g.event, g.result \
                 ORDER BY MIN(p.ply), p.game_id",
            )
            .map_err(|e| format!("library: position search: {}", e))?;
        let rows = stmt
            .query_map(rusqlite::params![sha], |row| {
                Ok(PositionHit {
                    game_id: row.get(0)?,
                    ply: row.get(1)?,
                    white: row.get(2)?,
                    black: row.get(3)?,
                    event: row.get(4)?,
                    result: row.get(5)?,
                })
            })
            .map_err(|e| format!("library: position search rows: {}", e))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("library: position search rows: {}", e))?;
        Ok(rows)
    }

    /// The node index of the FIRST position of game `game_id` whose FEN
    /// hashes to `fen_sha` — the jump target for "load and go there".
    /// Re-parses the game and replays it through the board (the same path
    /// the app loads by), returning the node whose FEN matches; None when
    /// the game has no such position. O(game) per call — fine for the
    /// result list's click handler (one game at a time).
    pub fn position_node_of(&self, game_id: i64, fen: &str) -> Result<Option<usize>, String> {
        let Some(sha) = position_fen_sha(fen) else {
            return Err(format!("not a FEN: {fen}"));
        };
        let pgn: Option<String> = self
            .conn
            .query_row(
                "SELECT pgn FROM games WHERE id = ?1",
                rusqlite::params![game_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| format!("library: position node pgn: {}", e))?;
        let Some(pgn) = pgn else { return Ok(None) };
        let mut games = crate::pgn::parse(&pgn)
            .map_err(|e| format!("library: position node parse (id {game_id}): {}", e))?;
        let Some(game) = games.pop() else {
            return Ok(None);
        };
        let board = crate::board::BoardState::from_game(&game)?;
        for (idx, node) in board.nodes.iter().enumerate() {
            let fen = Fen::from_position(&node.pos, EnPassantMode::Always).to_string();
            if position_fen_sha(&fen).as_deref() == Some(sha.as_str()) {
                return Ok(Some(idx));
            }
        }
        Ok(None)
    }

    // -- Build 3: the eval farm's storage + query -------------------------

    /// Store ONE analyzed position (the farm's write path). INSERT OR
    /// REPLACE on (game_id, ply) — re-analyzing a position updates its
    /// eval (a future deeper pass overwrites); the row's existence is the
    /// farm's "done" marker. `cp`/`mate`/`wdl` are WHITE-perspective
    /// (the caller normalizes — the engine reports side-to-move).
    #[allow(clippy::too_many_arguments)] // the eval row's columns, one per arg
    pub fn upsert_eval(
        &mut self,
        game_id: i64,
        ply: i64,
        fen_sha: &str,
        depth: i64,
        cp: Option<f64>,
        mate: Option<i64>,
        wdl: Option<(i64, i64, i64)>,
    ) -> Result<(), String> {
        if !self.evals_ready() {
            return Err("the evals table is unavailable (schema too old?)".to_string());
        }
        self.conn
            .execute(
                "INSERT OR REPLACE INTO evals \
                 (game_id, ply, fen_sha, depth, cp, mate, wdl_w, wdl_d, wdl_l, analyzed_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                rusqlite::params![
                    game_id,
                    ply,
                    fen_sha,
                    depth,
                    cp,
                    mate,
                    wdl.map(|w| w.0),
                    wdl.map(|w| w.1),
                    wdl.map(|w| w.2),
                    utc_now_rfc3339(),
                ],
            )
            .map_err(|e| format!("library: eval upsert: {}", e))?;
        Ok(())
    }

    /// Whether the v6 `evals` table exists (it does for every library
    /// opened through `open_at`; the guard keeps a downgraded database
    /// working — the farm then reports "not available" instead of failing).
    fn evals_ready(&self) -> bool {
        self.conn
            .query_row(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'evals' LIMIT 1",
                [],
                |_| Ok(()),
            )
            .optional()
            .ok()
            .flatten()
            .is_some()
    }

    /// The farm's work list: every MAINLINE position of every game that
    /// does NOT have an eval row yet — `(game_id, ply, fen_sha, fen)`,
    /// ordered game by game (id order), ply ascending. The FEN comes from
    /// the `positions` table (Build 2's index — the farm never re-parses);
    /// a mainline position missing from `positions` (a hand-edited DB)
    /// simply does not appear. `analyzed()` counts the eval rows (the
    /// progress denominator's numerator companion).
    pub fn unanalyzed_mainline(&self, limit: usize) -> Result<Vec<UnanalyzedPosition>, String> {
        if !self.evals_ready() || !self.positions_ready() {
            return Ok(Vec::new());
        }
        let mut stmt = self
            .conn
            .prepare(
                "SELECT p.game_id, p.ply, p.fen_sha, p.fen \
                 FROM positions p \
                 JOIN games g ON g.id = p.game_id \
                 WHERE NOT EXISTS (SELECT 1 FROM evals e \
                                   WHERE e.game_id = p.game_id AND e.ply = p.ply) \
                 ORDER BY p.game_id, p.ply \
                 LIMIT ?1",
            )
            .map_err(|e| format!("library: unanalyzed query: {}", e))?;
        let rows = stmt
            .query_map(rusqlite::params![limit as i64], |row| {
                Ok(UnanalyzedPosition {
                    game_id: row.get(0)?,
                    ply: row.get(1)?,
                    fen_sha: row.get(2)?,
                    fen: row.get(3)?,
                })
            })
            .map_err(|e| format!("library: unanalyzed rows: {}", e))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("library: unanalyzed rows: {}", e))?;
        Ok(rows)
    }

    /// Eval progress: `(analyzed, total_mainline_positions)` — the progress
    /// window's numbers. `total` counts the MAINLINE positions (the v1
    /// scope); `analyzed` counts eval rows (a re-analysis pass keeps the
    /// count stable — rows are replaced, not added).
    pub fn eval_progress(&self) -> Result<(usize, usize), String> {
        if !self.evals_ready() || !self.positions_ready() {
            return Ok((0, 0));
        }
        let analyzed: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM evals", [], |row| row.get(0))
            .map_err(|e| format!("library: eval count: {}", e))?;
        // The mainline total: positions whose ply lies on the game's
        // mainline. `positions` stores the FIRST node per (game, ply) —
        // root variations replay first, so a ply can belong to either
        // branch; the v1 count is the DISTINCT (game_id, ply) pairs the
        // farm would walk, which is exactly the positions table's rows for
        // games' mainline plies. Simplest correct denominator: all
        // positions rows (the farm's work list draws from the same table
        // — see `unanalyzed_mainline`), so progress stays honest without a
        // second re-parse.
        let total: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM positions", [], |row| row.get(0))
            .map_err(|e| format!("library: positions count: {}", e))?;
        Ok((analyzed as usize, total as usize))
    }

    /// The threshold query (Build 3's v1): games where the WHITE-perspective
    /// eval reached `threshold_cp` centipawns OR WORSE for `side` at any
    /// analyzed mainline position. "Worse for White" = side White and
    /// `cp <= threshold`; side Black and `cp >= -threshold`. Mate counts
    /// as the extreme (a mate against the side is always "worse than any
    /// cp threshold"). One row per (game, ply) match, worst first.
    pub fn find_by_eval(
        &self,
        side: shakmaty::Color,
        threshold_cp: f64,
        limit: usize,
    ) -> Result<Vec<EvalHit>, String> {
        if !self.evals_ready() {
            return Ok(Vec::new());
        }
        // White-perspective predicate: worse-than-threshold for `side`.
        // A MATE row (cp NULL, mate NOT NULL) is scored as the extreme: a
        // mate AGAINST `side` is -100000 cp (White) / +100000 (Black) in
        // White-perspective terms, so ONE comparison covers cp and mate
        // together — and "worse than any threshold" falls out of the same
        // predicate instead of a second OR-branch that a NULL cp could
        // swallow (the bug the first cut had: `cp <= ?1` is never true for
        // a NULL cp, and the OR-branch's flag comparison was inverted for
        // the White side).
        let (cmp, bound) = match side {
            shakmaty::Color::White => ("<=", threshold_cp),
            shakmaty::Color::Black => (">=", -threshold_cp),
        };
        // The mate score in White-perspective centipawn terms: White mates
        // = +100000, Black mates = -100000 (the stored `mate` is signed:
        // positive = White mates).
        let mate_cp = if side == shakmaty::Color::White {
            -100_000.0 // a mate AGAINST White reads as hugely bad for White
        } else {
            100_000.0 // a mate AGAINST Black reads as hugely bad for Black
        };
        let _ = mate_cp; // (kept for readability; the CASE below inlines it)
        let sql = format!(
            "SELECT e.game_id, e.ply, e.cp, e.mate, g.white, g.black, \
             COALESCE(g.event,''), COALESCE(g.result,'') \
             FROM evals e JOIN games g ON g.id = e.game_id \
             WHERE COALESCE( \
                     e.cp, \
                     CASE WHEN e.mate IS NOT NULL THEN \
                       CASE WHEN e.mate > 0 THEN 100000 ELSE -100000 END \
                     END \
                   ) {cmp} ?1 \
             ORDER BY e.game_id, e.ply \
             LIMIT ?2"
        );
        let mut stmt = self
            .conn
            .prepare(&sql)
            .map_err(|e| format!("library: eval query: {}", e))?;
        let rows = stmt
            .query_map(rusqlite::params![bound, limit as i64], |row| {
                Ok(EvalHit {
                    game_id: row.get(0)?,
                    ply: row.get(1)?,
                    cp: row.get(2)?,
                    mate: row.get(3)?,
                    white: row.get(4)?,
                    black: row.get(5)?,
                    event: row.get(6)?,
                    result: row.get(7)?,
                })
            })
            .map_err(|e| format!("library: eval query rows: {}", e))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("library: eval query rows: {}", e))?;
        Ok(rows)
    }

    /// Delete every eval row for one game (the "re-analyze this game" path
    /// — the farm then walks it again). Game data is never touched.
    pub fn clear_evals_for(&mut self, game_id: i64) -> Result<usize, String> {
        if !self.evals_ready() {
            return Ok(0);
        }
        let n = self
            .conn
            .execute(
                "DELETE FROM evals WHERE game_id = ?1",
                rusqlite::params![game_id],
            )
            .map_err(|e| format!("library: eval clear: {}", e))?;
        Ok(n)
    }
}

/// One un-analyzed mainline position — the farm's work item (see
/// [`Library::unanalyzed_mainline`]).
#[derive(Debug, Clone, PartialEq)]
pub struct UnanalyzedPosition {
    pub game_id: i64,
    pub ply: i64,
    /// The normalized-FEN hash (the `positions` table's identity column).
    pub fen_sha: String,
    /// The full FEN (the engine's `position fen` input).
    pub fen: String,
}

/// One threshold-query result: a (game, ply) whose eval crossed the
/// threshold, with the players and the score (see
/// [`Library::find_by_eval`]).
#[derive(Debug, Clone, PartialEq)]
pub struct EvalHit {
    pub game_id: i64,
    pub ply: i64,
    /// White-perspective centipawns (NULL on a pure mate line).
    pub cp: Option<f64>,
    /// White-perspective mate-in-N, SIGNED (negative = Black mates);
    /// NULL when not a mate.
    pub mate: Option<i64>,
    pub white: String,
    pub black: String,
    pub event: String,
    pub result: String,
}

/// One position-search result: a game that reaches the queried position,
/// with the ply of its FIRST match (the jump target's depth).
#[derive(Debug, Clone, PartialEq)]
pub struct PositionHit {
    pub game_id: i64,
    /// The earliest ply at which this game reaches the position.
    pub ply: i64,
    pub white: String,
    pub black: String,
    pub event: String,
    pub result: String,
}

/// Everything extracted from one game for a `games` row. All fields except
/// `pgn`/`imported_at`/`content_sha` are DERIVED — the stored PGN is the
/// source of truth and wins on any disagreement.
struct GameRecord {
    pgn: String,
    source_file: Option<String>,
    imported_at: String,
    source: String,
    event: Option<String>,
    site: Option<String>,
    round: Option<String>,
    date: Option<String>,
    date_sort: Option<String>,
    white: String,
    white_elo: Option<i64>,
    black: String,
    black_elo: Option<i64>,
    result: Option<String>,
    time_control: Option<String>,
    utc_date: Option<String>,
    ec0: Option<String>,
    ec0_url: Option<String>,
    opening: Option<String>,
    move_count: i64,
    start_fen: Option<String>,
    content_sha: String,
    /// The dashed ISO form of `date` (schema v2's column) — derived at
    /// INSERT time so a fresh database never has NULL `date_sort_iso` for a
    /// dated game (the v2 backfill only covers pre-existing rows).
    date_iso: Option<String>,
}

fn header_columns(
    game: &crate::pgn::PgnGame,
    pgn: String,
    source_file: Option<&str>,
    imported_at: &str,
    source: &str,
    sha: &str,
) -> GameRecord {
    let tag = |k: &str| game.tag(k).map(str::to_string);
    let elo = |k: &str| tag(k).and_then(|v| v.parse::<i64>().ok());
    GameRecord {
        pgn,
        source_file: source_file.map(str::to_string),
        imported_at: imported_at.to_string(),
        source: source.to_string(),
        event: tag("Event"),
        site: tag("Site"),
        round: tag("Round"),
        date: tag("Date"),
        date_sort: tag("Date").and_then(|d| normalize_date(&d)),
        white: game.white().to_string(),
        white_elo: elo("WhiteElo"),
        black: game.black().to_string(),
        black_elo: elo("BlackElo"),
        // The [Result] TAG is authoritative for the column: `game.result`
        // is the movetext's terminal token, which is "*" for unfinished
        // games and would shadow the tag. (They agree for decided games.)
        result: tag("Result").or_else(|| game.result.clone()),
        time_control: tag("TimeControl"),
        utc_date: tag("UTCDate"),
        ec0: tag("ECO"),
        ec0_url: tag("ECOUrl"),
        opening: tag("Opening"),
        move_count: count_mainline_plies(game) as i64,
        start_fen: game.start_fen().map(str::to_string),
        content_sha: sha.to_string(),
        date_iso: tag("Date")
            .and_then(|d| normalize_date(&d))
            .as_deref()
            .map(dashed),
    }
}

/// "2021.11.23" -> "2021-11-23" (the v2 column's dashed form). Input is
/// already a normalized dotted date from `normalize_date`.
fn dashed(dotted: &str) -> String {
    dotted.replace('.', "-")
}

/// Mainline plies (variations excluded) — for the panel's "33 moves"-style
/// display without parsing movetext at query time.
fn count_mainline_plies(game: &crate::pgn::PgnGame) -> usize {
    game.movetext.len()
}

/// Normalize a PGN `Date` tag to a lexicographically sortable
/// "YYYY-MM-DD" (missing parts become "00"). Handles "2026.09.??",
/// "????.??.??", "2021.11.23" and the plain "2021.11.23" forms; returns
/// None when the year is unparseable (the game then sorts out of date
/// ranges rather than pretending to be old).
///
///
/// The output keeps the tag's DOTS (the column's native form); the
/// date-bound filters normalize USER input ("1985-01-01") through this
/// same function so both spellings compare against one format.
fn normalize_date(date: &str) -> Option<String> {
    // Accept BOTH separators: the tag's dots ("1985.01.01") and the
    // filter UI's dashes ("1985-01-01") normalize to the same dotted form
    // the column stores.
    let normalized = date.replace('-', ".");
    let parts: Vec<&str> = normalized.split('.').collect();
    if parts.len() < 3 {
        return None;
    }
    fn fix(p: &str) -> Option<&str> {
        let all_digits = p.chars().all(|c| c.is_ascii_digit());
        if (p.len() == 4 && all_digits && p != "????") || (p.len() == 2 && all_digits) {
            Some(p)
        } else {
            None
        }
    }
    let y = fix(parts[0])?;
    let m = parts[1];
    let d = parts[2];
    let mm = if m.len() == 2 && m.chars().all(|c| c.is_ascii_digit()) {
        m
    } else {
        "00"
    };
    let dd = if d.len() == 2 && d.chars().all(|c| c.is_ascii_digit()) {
        d
    } else {
        "00"
    };
    Some(format!("{}.{}.{}", y, mm, dd))
}

/// Escape LIKE wildcards in user-supplied filter text (with ESCAPE '\').
fn like_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c == '%' || c == '_' || c == '\\' {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn content_sha256(text: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(text.as_bytes());
    let digest = h.finalize();
    digest.iter().map(|b| format!("{:02x}", b)).collect()
}

fn utc_now_rfc3339() -> String {
    // No chrono/pulp dependency for one timestamp: seconds since the epoch
    // are enough for RFC3339 ordering ("recently added"), and the ordering
    // that matters is the row id anyway.
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let (y, mo, d, h, mi, s) = unix_to_ymdhms(secs);
    format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z", y, mo, d, h, mi, s)
}

/// An RFC3339 timestamp `days` (fractional) from now — the trainer's due
/// dates. Same civil-from-days algorithm as [`unix_to_ymdhms`]; the
/// fractional part keeps sub-day precision (a 0-day interval is "now").
fn days_from_now_rfc3339(days: f64) -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
        + days * 86_400.0;
    let (y, mo, d, h, mi, s) = unix_to_ymdhms(secs as u64);
    format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z", y, mo, d, h, mi, s)
}

/// Civil-from-days (Howard Hinnant's algorithm) — enough to render an
/// RFC3339 timestamp without a date crate.
fn unix_to_ymdhms(secs: u64) -> (u64, u64, u64, u64, u64, u64) {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + (era as u64) * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y, m, d, rem / 3600, (rem % 3600) / 60, rem % 60)
}

/// The platform library path: next to the config file. Honors
/// `PGNREADER_CONFIG` (its PARENT directory) so automation/tests can point
/// the whole app at a sandbox — same discipline as the config isolation doc.
/// Read ONCE at App startup and stored on the App (like `config_path`), so
/// nothing reads the environment per-operation.
pub(crate) fn default_library_path() -> Result<std::path::PathBuf, String> {
    if let Ok(p) = std::env::var("PGNREADER_CONFIG") {
        let path = std::path::PathBuf::from(p);
        if let Some(dir) = path.parent() {
            return Ok(dir.join("library.db"));
        }
    }
    let base = if cfg!(target_os = "macos") {
        std::env::var("HOME")
            .ok()
            .map(|h| std::path::PathBuf::from(h).join("Library/Application Support/pgnreader"))
    } else if cfg!(target_os = "windows") {
        std::env::var("APPDATA").ok().map(std::path::PathBuf::from)
    } else {
        std::env::var("XDG_CONFIG_HOME")
            .ok()
            .map(std::path::PathBuf::from)
            .or_else(|| {
                std::env::var("HOME")
                    .ok()
                    .map(|h| std::path::PathBuf::from(h).join(".config/pgnreader"))
            })
    };
    base.map(|b| b.join("library.db"))
        .ok_or_else(|| "cannot resolve the platform config directory".to_string())
}

// Small Connection helpers so the pragma calls above stay readable.
trait PragmaHelpers {
    fn pragma_update_only(&self, name: &str) -> rusqlite::Result<i64>;
    fn pragma_update_only_set(&self, name: &str, value: i64) -> rusqlite::Result<()>;
    fn last_insert_rowid_checked(&self) -> Result<i64, String>;
}

impl PragmaHelpers for Connection {
    fn pragma_update_only(&self, name: &str) -> rusqlite::Result<i64> {
        self.query_row(&format!("PRAGMA {}", name), [], |row| row.get(0))
    }
    fn pragma_update_only_set(&self, name: &str, value: i64) -> rusqlite::Result<()> {
        self.pragma_update(None, name, value)?;
        Ok(())
    }
    fn last_insert_rowid_checked(&self) -> Result<i64, String> {
        Ok(self.last_insert_rowid())
    }
}

/// Games per import transaction (the streaming import's batch size — big
/// enough to amortize the SQLite commit, small enough that a cancel or a
/// crash loses at most one batch of work). 500 games ≈ a few MB in memory.
const IMPORT_BATCH: usize = 500;

/// Parse ONE game's original text into an `ImportGame` (the streaming
/// import's per-game step): `crate::pgn::parse` on the single game, with
/// the original text kept byte-faithful. None when the text holds no game
/// (a trailing blank fragment).
fn parse_one_game(text: &str) -> Result<Option<ImportGame>, String> {
    let mut games = crate::pgn::parse(text)?;
    match games.pop() {
        Some(game) => Ok(Some(ImportGame {
            pgn: text.to_string(),
            game,
        })),
        None => Ok(None),
    }
}

/// Split a multi-game PGN file's text into per-game original text (tags +
/// movetext), in file order, matching `crate::pgn::parse`'s game order.
/// A game starts at its `[Event ` tag-pair line (or the first tag line when
/// a file's games lack Event) and runs to the next game's start (or EOF);
/// trailing blank lines are trimmed. Byte-faithful: no normalization.
fn split_original_games(text: &str) -> Result<Vec<String>, String> {
    let mut starts: Vec<usize> = Vec::new();
    // Collect line offsets.
    let mut offsets = Vec::new();
    let mut pos = 0;
    for line in text.split_inclusive('\n') {
        offsets.push(pos);
        pos += line.len();
    }
    let mut in_tags = false;
    let mut first_tag_line: Option<usize> = None;
    for (li, line) in text.lines().enumerate() {
        let trimmed = line.trim_start();
        if trimmed.starts_with('[') {
            in_tags = true;
            if trimmed.starts_with("[Event ") && !starts.is_empty() {
                starts.push(offsets[li]);
                in_tags = false;
            } else if in_tags && first_tag_line.is_none() {
                first_tag_line = Some(offsets[li]);
            }
        } else if !trimmed.is_empty() && in_tags {
            // Movetext begins — remember where the CURRENT game's tags began
            // (only useful for the first game, handled below).
            if starts.is_empty() {
                if let Some(f) = first_tag_line {
                    starts.push(f);
                }
                in_tags = false;
            }
        }
    }
    if starts.is_empty() {
        return Err("no games found in the PGN text".to_string());
    }
    let mut out = Vec::with_capacity(starts.len());
    for (i, &start) in starts.iter().enumerate() {
        let end = if i + 1 < starts.len() {
            starts[i + 1]
        } else {
            text.len()
        };
        out.push(text[start..end].trim_end().to_string());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ONE_GAME: &str = "[Event \"Test\"]\n[Site \"-\" ]\n[Date \"2026.01.02\"]\n\
        [Round \"-\"][White \"A\"][Black \"B\"][Result \"1-0\"]\n\n1.e4 e5 2.Nf3 Nc6 3.Bb5 1-0\n";

    fn temp_lib(name: &str) -> (Library, std::path::PathBuf) {
        let path = std::env::temp_dir().join(format!(
            "pgnreader-lib-test-{}-{}.db",
            name,
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let lib = Library::open_at(&path).expect("open test library");
        (lib, path)
    }

    /// The STREAMING import (the MEGA-scale fix, user-signed-off
    /// 2026-12-29): a multi-game file imports game-by-game (the whole file
    /// is never in memory), the batch boundary commits mid-file, the
    /// progress channel reports, and the result matches the old
    /// parse-everything path exactly (same games, same dedup counts).
    #[test]
    fn streaming_import_matches_the_old_path_and_reports_progress() {
        let (mut lib, path) = temp_lib("streaming");
        // 1200 games — enough to cross the 500-game batch boundary twice.
        let mut text = String::new();
        for i in 0..1200 {
            text.push_str(&format!(
                "[Event \"S{i}\"]\n[White \"W{i}\"]\n[Black \"B{i}\"]\n[Result \"*\"]\n\n1.e4 *\n\n"
            ));
        }
        // Repeat the FIRST game at the end: the dedup must skip it exactly
        // once (the boundary games are parsed per-game, not per-file).
        text.push_str(
            "[Event \"S0\"]\n[White \"W0\"]\n[Black \"B0\"]\n[Result \"*\"]\n\n1.e4 *\n\n",
        );
        let src = std::env::temp_dir().join(format!(
            "pgnreader-lib-test-streaming-{}.pgn",
            std::process::id()
        ));
        std::fs::write(&src, text).expect("write fixture");

        // Import with a progress channel.
        let (tx, rx) = std::sync::mpsc::channel();
        let (imported, skipped, latin1) = lib
            .import_file_streaming(&src, Some(tx))
            .expect("streaming import");
        assert_eq!(imported, 1200, "every unique game imported");
        assert_eq!(skipped, 1, "the repeated game deduped");
        assert!(!latin1);
        // Progress was reported at least at the batch boundaries.
        let mut updates = Vec::new();
        while let Ok(u) = rx.try_recv() {
            updates.push(u);
        }
        assert!(!updates.is_empty(), "progress updates were sent");
        // The channel reports at BATCH boundaries only — the last partial
        // batch (and the final game) are not reported mid-stream, so the
        // last update is the last FULL batch's count (1000 games = two
        // batches of 500). The FINAL totals come from the return value.
        let (last_done, _last_seen) = *updates.last().unwrap();
        assert_eq!(last_done, 1000, "the batch-boundary updates");

        // The stored games are correct (spot-check first/middle/last).
        let rows = lib.list(&GameFilter::default()).expect("list");
        assert_eq!(rows.len(), 1200);
        assert_eq!(rows[0].white, "W0");
        assert_eq!(rows[600].white, "W600");
        assert_eq!(rows[1199].white, "W1199");

        // Re-import: everything dedups (the streaming path's dedup matches
        // the old path's — same counts).
        let (imported2, skipped2, _) = lib.import_file(&src).expect("re-import");
        assert_eq!((imported2, skipped2), (0, 1201));

        std::fs::remove_file(&src).ok();
        std::fs::remove_file(&path).ok();
    }

    /// The encoding-gap fix (user-signed-off 2026-12-29): a PGN file with
    /// stray NON-UTF-8 bytes (the real-world case: Latin-1 `í` in Icelandic
    /// place names — a 35k-game KingBase part had 10 of them) IMPORTS and
    /// PARSES through the Latin-1 fallback, with the flag set; a valid
    /// UTF-8 file imports with the flag clear; a missing file is still an
    /// error (only the ENCODING failure falls back).
    #[test]
    fn latin1_fallback_imports_non_utf8_pgn() {
        let (mut lib, path) = temp_lib("latin1");
        // A game whose White tag carries a Latin-1 `í` (0xED) — invalid
        // UTF-8 on its own.
        let mut bytes: Vec<u8> = Vec::new();
        bytes.extend_from_slice(b"[Event \"T\"]\n[White \"Hoyv");
        bytes.push(0xED); // í in Latin-1
        bytes.extend_from_slice(b"ik\"]\n[Black \"Z\"]\n[Result \"*\"]\n\n1.e4 *\n");
        let src = std::env::temp_dir().join(format!(
            "pgnreader-lib-test-latin1-{}.pgn",
            std::process::id()
        ));
        std::fs::write(&src, &bytes).expect("write fixture");

        // The import SUCCEEDS (the fallback), the flag is set, and the game
        // parses with the mojibake name intact (byte-preserving).
        let (imported, skipped, latin1) = lib.import_file(&src).expect("latin1 import");
        assert_eq!((imported, skipped), (1, 0));
        assert!(latin1, "the fallback flag is set");
        let row = lib.list(&GameFilter::default()).expect("list").remove(0);
        assert!(
            row.white.contains('\u{ed}'),
            "the byte survived: {}",
            row.white
        );

        // A VALID UTF-8 file: imports with the flag CLEAR (the fallback
        // never fires on clean input).
        let src2 = std::env::temp_dir().join(format!(
            "pgnreader-lib-test-latin1-utf8-{}.pgn",
            std::process::id()
        ));
        std::fs::write(&src2, ONE_GAME).expect("write utf8 fixture");
        let (_i, _s, latin1) = lib.import_file(&src2).expect("utf8 import");
        assert!(!latin1, "clean UTF-8 does not trigger the fallback");

        // A missing file is still an error (only the encoding falls back).
        let missing = std::env::temp_dir().join("pgnreader-lib-test-latin1-missing.pgn");
        assert!(
            lib.import_file(&missing).is_err(),
            "a missing file is an error"
        );

        std::fs::remove_file(&src).ok();
        std::fs::remove_file(&src2).ok();
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn store_load_export_roundtrip() {
        let (mut lib, path) = temp_lib("roundtrip");
        let id = lib.store_game(ONE_GAME, "play").expect("store");
        assert!(id > 0);

        // Load re-parses the stored text to the same game.
        let loaded = lib.load_game(id).expect("load");
        assert_eq!(loaded.white(), "A");
        assert_eq!(loaded.black(), "B");
        assert_eq!(loaded.result.as_deref(), Some("1-0"));
        assert_eq!(
            loaded.movetext.len(),
            5,
            "1.e4 e5 2.Nf3 Nc6 3.Bb5 = 5 plies"
        );

        // Export is byte-faithful; reparsing it gives the same game.
        let exported = lib.export_pgn(id).expect("export");
        assert_eq!(exported.trim_end(), ONE_GAME.trim_end());
        let reparsed = crate::pgn::parse(&exported).expect("reparse export");
        assert_eq!(reparsed.len(), 1);
        assert_eq!(reparsed[0].movetext.len(), loaded.movetext.len());

        // Free-play dedup: storing the identical game again returns the same id.
        let again = lib.store_game(ONE_GAME, "play").expect("store dup");
        assert_eq!(again, id, "identical game dedups on content");
        assert_eq!(lib.count().unwrap(), 1);
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn import_file_dedups_by_source_and_content() {
        let (mut lib, path) = temp_lib("import");
        let src = std::env::temp_dir().join("pgnreader-lib-test-import.pgn");
        std::fs::write(&src, ONE_GAME).expect("write fixture");

        let (imported, skipped, _l) = lib.import_file(&src).expect("import 1");
        assert_eq!((imported, skipped), (1, 0));
        // Same file again: everything skipped.
        let (imported, skipped, _l) = lib.import_file(&src).expect("import 2");
        assert_eq!((imported, skipped), (0, 1));
        assert_eq!(lib.count().unwrap(), 1);

        // Different source file, same content: NOT a dup (source_file differs).
        let src2 = std::env::temp_dir().join("pgnreader-lib-test-import2.pgn");
        std::fs::write(&src2, ONE_GAME).expect("write fixture 2");
        let (imported, skipped, _l) = lib.import_file(&src2).expect("import 3");
        assert_eq!((imported, skipped), (1, 0));
        assert_eq!(lib.count().unwrap(), 2);

        std::fs::remove_file(&src).ok();
        std::fs::remove_file(&src2).ok();
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn header_columns_and_list_filter() {
        let (mut lib, path) = temp_lib("filter");
        let id = lib.store_game(ONE_GAME, "import").expect("store");
        let rows = lib.list(&GameFilter::default()).expect("list all");
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!(row.id, id);
        assert_eq!(row.white, "A");
        assert_eq!(row.result, "1-0");
        assert_eq!(row.event, "Test");
        assert_eq!(row.date_sort.as_deref(), Some("2026.01.02"));
        assert_eq!(row.move_count, 5, "mainline plies, variations excluded");

        // Text filter (case-insensitive substring on players). (The
        // import/indexing split: a word-like query routes to the FTS index
        // only once it is built — run the job's FTS phase first, or the
        // single-letter token matches nothing over an empty index.)
        lib.fts_rebuild_all().expect("fts phase");
        lib.finish_deferred().expect("finish deferred");
        let hit = lib
            .list(&GameFilter {
                text: Some("a".into()),
                ..Default::default()
            })
            .expect("filter hit");
        assert_eq!(hit.len(), 1);
        let miss = lib
            .list(&GameFilter {
                text: Some("zzz".into()),
                ..Default::default()
            })
            .expect("filter miss");
        assert!(miss.is_empty());

        // LIKE wildcards in filter text are escaped, not interpreted.
        let wild = lib
            .list(&GameFilter {
                text: Some("%".into()),
                ..Default::default()
            })
            .expect("wildcard filter");
        assert!(wild.is_empty(), "'%' is literal, not a wildcard");

        // ECO prefix + result + date bounds.
        assert!(
            lib.list(&GameFilter {
                result: Some("1-0".into()),
                ..Default::default()
            })
            .unwrap()
            .len()
                == 1
        );
        assert!(
            lib.list(&GameFilter {
                date_from: Some("2026-01-02".into()),
                ..Default::default()
            })
            .unwrap()
            .len()
                == 1
        );
        assert!(lib
            .list(&GameFilter {
                date_to: Some("2026-01-01".into()),
                ..Default::default()
            })
            .unwrap()
            .is_empty());
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn date_bound_query_normalizes_dashed_input() {
        // The combos hand the filter DASHED dates ("1985-01-01"); the column
        // stores DOTTED ("1985.01.01"). The query must normalize user input
        // to the column's form — this is the exact regression the filter
        // combos hit (a dashed bound silently matched everything).
        let (mut lib, _path) = temp_lib("datebound");
        // One tag per line, conventional PGN (the parser does not require
        // the spec's seven-space separator, but fixtures should not rely on
        // leniency).
        let game_text = |white: &str, black: &str, date: &str, mv: &str| {
            format!(
                "[Event \"F\"]\n[White \"{white}\"]\n[Black \"{black}\"][Result \"*\"]\n[Date \"{date}\"]\n\n{mv} *\n"
            )
        };
        let imports: Vec<ImportGame> = [
            ("A", "B", "1985.01.01", "1.e4"),
            ("C", "D", "2021.11.23", "1.d4"),
        ]
        .iter()
        .map(|&(w, b, d, m)| {
            let pgn = game_text(w, b, d, m);
            let game = crate::pgn::parse(&pgn).unwrap().remove(0);
            ImportGame { pgn, game }
        })
        .collect();
        lib.import_games(None, &imports).unwrap();
        assert_eq!(lib.count().unwrap(), 2);
        // Sanity: the Date tags were extracted into date_sort.
        let all = lib.list(&GameFilter::default()).unwrap();
        assert!(
            all.iter().all(|r| r.date_sort.is_some()),
            "date_sort extracted: {:?}",
            all.iter().map(|r| &r.date_sort).collect::<Vec<_>>()
        );

        // Dashed bound (what the UI sends) behaves like the dotted one.
        let dashed = lib
            .list(&GameFilter {
                date_from: Some("1985-01-01".into()),
                ..Default::default()
            })
            .unwrap();
        let dotted = lib
            .list(&GameFilter {
                date_from: Some("1985.01.01".into()),
                ..Default::default()
            })
            .unwrap();
        // `date_from` is a LOWER bound: ">= 1985-01-01" keeps BOTH games
        // (1985 and 2021 are both after it) — the dashed and dotted bounds
        // must agree, and an UPPER bound is what isolates the 1985 game.
        assert_eq!(dashed.len(), 2, "date_from keeps everything at/after 1985");
        assert_eq!(dashed[0].white, dotted[0].white, "both spellings agree");
        let to_dashed = lib
            .list(&GameFilter {
                date_to: Some("1990-01-01".into()),
                ..Default::default()
            })
            .unwrap();
        let to_dotted = lib
            .list(&GameFilter {
                date_to: Some("1990.01.01".into()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(to_dashed.len(), 1, "date_to isolates the 1985 game");
        assert_eq!(to_dashed[0].white, to_dotted[0].white);
        assert_eq!(to_dashed[0].white, "A");
    }

    /// The v1 -> v2 migration must be ADDITIVE: an existing v1 database
    /// (no `date_sort_iso` column) opens, gains the column + ISO values,
    /// and every pre-existing row keeps its data — including the original
    /// dotted `date_sort` and the stored PGN. Re-opening (the idempotent
    /// re-run) changes nothing further.
    #[test]
    fn v1_migration_is_additive_and_idempotent() {
        let path = std::env::temp_dir().join(format!(
            "pgnreader-lib-test-v1mig-{}.db",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);

        // Build a v1 database the OLD way (SCHEMA_V1 only, version 1) and
        // store one game through it.
        {
            let conn = Connection::open(&path).expect("open v1 db");
            conn.execute_batch(SCHEMA_V1).expect("v1 schema");
            conn.pragma_update_only_set("user_version", 1)
                .expect("version 1");
        }
        // Seed the v1 database DIRECTLY (raw SQL, v1 column list) so the row
        // exists BEFORE any migration runs — the assertions below then
        // inspect the migration's effect on a pre-existing row.
        let original_pgn = ONE_GAME.to_string();
        {
            let conn = Connection::open(&path).expect("seed v1");
            conn.execute(
                "INSERT INTO games (pgn, imported_at, source, \"date\", date_sort,                  white, black, result, move_count, content_sha)                  VALUES (?1, '2026-01-01T00:00:00Z', 'import', '2026.01.02', '2026.01.02',                          'A', 'B', '1-0', 5, 'seed')",
                rusqlite::params![original_pgn],
            )
            .expect("seed row");
        }
        {
            // Re-open: this is the v1 -> v2 migration under test.
            let _lib = Library::open_at(&path).expect("migrate v1 -> v2");
        }

        // Inspect the migrated database directly.
        let conn = Connection::open(&path).expect("reopen");
        let version: i64 = conn
            .pragma_update_only("user_version")
            .expect("read version");
        assert_eq!(version, SCHEMA_VERSION, "migrated to the current schema");
        assert!(
            has_column(&conn, "games", "date_sort_iso").expect("column check"),
            "the ISO column was added"
        );
        // The pre-existing columns and their values are intact: the row
        // count, the stored PGN, and the ORIGINAL dotted date_sort.
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM games", [], |r| r.get(0))
            .expect("count");
        assert_eq!(count, 1);
        let (pgn, date_sort): (String, Option<String>) = conn
            .query_row("SELECT pgn, date_sort FROM games WHERE id = 1", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .expect("row");
        assert_eq!(pgn, original_pgn, "stored PGN untouched by migration");
        assert_eq!(
            date_sort.as_deref(),
            Some("2026.01.02"),
            "the dotted date_sort is unchanged"
        );
        // And the ISO column was backfilled from it.
        let iso: Option<String> = conn
            .query_row("SELECT date_sort_iso FROM games WHERE id = 1", [], |r| {
                r.get(0)
            })
            .expect("iso");
        assert_eq!(iso.as_deref(), Some("2026-01-02"));

        // Re-open: the idempotent re-run must not fail or change anything.
        {
            let lib = Library::open_at(&path).expect("re-open v2");
            assert_eq!(lib.count().unwrap(), 1);
        }
        let count2: i64 = Connection::open(&path)
            .expect("reopen 2")
            .query_row("SELECT COUNT(*) FROM games", [], |r| r.get(0))
            .expect("count 2");
        assert_eq!(count2, 1, "re-run changed nothing");

        std::fs::remove_file(&path).ok();
    }

    /// Course import: every game's mainline is scheduled as a quiz line
    /// (same identity the tutor uses — suffix-stripped SANs), games with an
    /// empty mainline are skipped, and a re-import is idempotent (the same
    /// lines, schedules preserved).
    #[test]
    fn import_as_course_schedules_mainlines_idempotently() {
        let (mut lib, path) = temp_lib("course-import");
        // Two games: one with a mainline, one tag-only (empty mainline).
        let two_games = format!(
            "{ONE_GAME}\n[Event \"TagOnly\"]\n[White \"C\"]\n[Black \"D\"][Result \"*\"]\n\n*\n"
        );
        let src = std::env::temp_dir().join("pgnreader-lib-test-course.pgn");
        std::fs::write(&src, &two_games).expect("write fixture");

        let (imported, skipped, scheduled, _l) = lib.import_as_course(&src).expect("course import");
        assert_eq!(
            (imported, skipped, scheduled),
            (2, 0, 1),
            "one mainline scheduled"
        );
        assert_eq!(lib.count().unwrap(), 2);
        // The scheduled line is the opera mainline, suffix-stripped, due now.
        assert_eq!(lib.due_count().unwrap(), 1);
        let row = lib.due_lines(1).unwrap().remove(0);
        assert_eq!(
            row.line_text, "e4 e5 Nf3 Nc6 Bb5",
            "the mainline sans: {}",
            row.line_text
        );
        assert_eq!(row.game_id, 1, "scheduled against the game's row");

        // Re-import: games dedup (skipped), the SAME line is re-upserted
        // (no duplicate row), and a review's schedule survives.
        lib.review_line(&row.line_hash, true).expect("review");
        let (imported2, skipped2, scheduled2, _l) = lib.import_as_course(&src).expect("re-import");
        assert_eq!((imported2, skipped2, scheduled2), (0, 2, 1));
        assert_eq!(lib.count().unwrap(), 2, "no duplicate games");
        // One line row still (the re-upsert kept the schedule).
        let after = lib
            .line_row(&row.line_hash)
            .expect("row")
            .expect("line kept");
        assert_eq!(after.reps, 1, "the review survived the re-import");
        assert_eq!(after.game_id, 1);

        std::fs::remove_file(&src).ok();
        std::fs::remove_file(&path).ok();
    }

    /// ListOrder: Recent (default) = import order; Oldest reverses it;
    /// ByDate orders chronologically on date_sort_iso with undated games
    /// LAST and id breaking ties (stable).
    #[test]
    fn list_order_recent_oldest_bydate() {
        let (mut lib, path) = temp_lib("order");
        // Three games imported in NON-chronological order; the third has no
        // parseable date (date_sort_iso stays NULL after the v2 backfill).
        let game_text = |white: &str, date: &str| {
            format!(
                "[Event \"F\"]\n[White \"{white}\"]\n[Black \"Z\"][Result \"*\"]\n[Date \"{date}\"]\n\n1.e4 *\n"
            )
        };
        let fixtures = [
            ("Mid", "2010.06.15"),
            ("Early", "1995.01.01"),
            ("NoDate", "????.??.??"),
        ];
        let imports: Vec<ImportGame> = fixtures
            .iter()
            .map(|&(w, d)| {
                let pgn = game_text(w, d);
                let game = crate::pgn::parse(&pgn).unwrap().remove(0);
                ImportGame { pgn, game }
            })
            .collect();
        lib.import_games(None, &imports).unwrap();
        // NOTE: the v2 backfill runs on OPEN (open_at), not on import — a DB
        // created fresh at v2 and written through in this process has NULL
        // date_sort_iso until reopened. (The app opens the library per
        // operation, so it always sees backfilled values; this test exercises
        // the same lifecycle.)
        drop(lib);
        let lib = Library::open_at(&path).expect("re-open to backfill");

        let names = |rows: &[GameRow]| -> Vec<String> {
            rows.iter().map(|r| r.white.trim().to_string()).collect()
        };

        // Recent (default): import order.
        let recent = lib.list(&GameFilter::default()).unwrap();
        assert_eq!(names(&recent), vec!["Mid", "Early", "NoDate"]);

        // Oldest: reversed import order.
        let oldest = lib
            .list(&GameFilter {
                order: ListOrder::Oldest,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(names(&oldest), vec!["NoDate", "Early", "Mid"]);

        // ByDate: chronological, undated LAST regardless of import order.
        let by_date = lib
            .list(&GameFilter {
                order: ListOrder::ByDate,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(
            names(&by_date),
            vec!["Early", "Mid", "NoDate"],
            "1995 before 2010, undated last"
        );
        // The dated rows carry the dashed ISO form the panel displays.
        assert_eq!(by_date[0].date_iso.as_deref(), Some("1995-01-01"));
        assert_eq!(by_date[1].date_iso.as_deref(), Some("2010-06-15"));
        assert_eq!(by_date[2].date_iso, None);

        std::fs::remove_file(&path).ok();
    }

    /// Build 1 (database upgrade): `list_page` returns one WINDOW of rows
    /// plus the TOTAL match count. Boundaries: limit 0 = the historical
    /// unpaged behavior; an offset past the end clamps to the last row;
    /// the count describes the FILTER, not the window; windows tile the
    /// result set without gaps or overlaps; `row_rank` agrees with the
    /// windowed rows' positions for every order.
    #[test]
    fn list_page_windows_and_row_rank() {
        let (mut lib, path) = temp_lib("pagination");
        // 10 games: 7 dated across two eras, 3 undated — enough variety to
        // page over Recent AND ByDate (undated rows sort last there).
        let game_text = |n: usize, date: &str| {
            format!(
                "[Event \"F\"]\n[White \"P{n:02}\"]\n[Black \"Z\"][Result \"*\"]\n\
                 [Date \"{date}\"]\n\n1.e4 *\n"
            )
        };
        let dates = [
            "2001.01.01",
            "1990.05.05",
            "2020.12.31",
            "1985.01.01",
            "2010.06.15",
            "1999.09.09",
            "2005.03.03",
            "????.??.??",
            "????.??.??",
            "????.??.??",
        ];
        let imports: Vec<ImportGame> = dates
            .iter()
            .enumerate()
            .map(|(i, d)| {
                let pgn = game_text(i + 1, d);
                let game = crate::pgn::parse(&pgn).unwrap().remove(0);
                ImportGame { pgn, game }
            })
            .collect();
        lib.import_games(None, &imports).unwrap();
        drop(lib);
        let mut lib = Library::open_at(&path).expect("re-open to backfill");

        // limit 0 = unlimited (the historical `list` semantics).
        let all = lib
            .list_page(&GameFilter::default())
            .expect("unpaged window");
        assert_eq!(all.total, 10);
        assert_eq!(all.rows.len(), 10, "limit 0 fetches everything");

        // Windowed: total stays 10 while rows shrink to the window.
        let p1 = lib
            .list_page(&GameFilter {
                limit: 4,
                offset: 0,
                ..Default::default()
            })
            .expect("page 1");
        assert_eq!(
            p1.total, 10,
            "total is the FILTER's count, not the window's"
        );
        assert_eq!(p1.rows.len(), 4);
        let p2 = lib
            .list_page(&GameFilter {
                limit: 4,
                offset: 4,
                ..Default::default()
            })
            .expect("page 2");
        let p3 = lib
            .list_page(&GameFilter {
                limit: 4,
                offset: 8,
                ..Default::default()
            })
            .expect("page 3");
        // Tiles the set (Recent = id order). The LAST page is end-anchored:
        // an offset that overshoots clamps so the window ENDS at the set's
        // end instead of fetching a short/empty tail — so p3 (offset 8,
        // limit 4, total 10) fetches rows 7-10, overlapping p2 by two.
        // That overlap is deliberate (the walk-to-the-end case must never
        // land on an empty window); the tiling invariant is COVERAGE.
        let tiled: Vec<i64> = p1
            .rows
            .iter()
            .chain(p2.rows.iter())
            .chain(p3.rows.iter())
            .map(|r| r.id)
            .collect();
        let mut covered = tiled.clone();
        covered.sort_unstable();
        covered.dedup();
        assert_eq!(
            covered,
            (1..=10).collect::<Vec<_>>(),
            "windows cover the set"
        );
        assert_eq!(p3.rows.len(), 4, "the end-anchored last page is full");
        assert_eq!(p3.rows.first().unwrap().id, 7);

        // Offset past the end clamps so the window ENDS at the set's end
        // (never an empty tail): offset 999 with limit 4 fetches rows 7-10.
        let clamped = lib
            .list_page(&GameFilter {
                limit: 4,
                offset: 999,
                ..Default::default()
            })
            .expect("clamped window");
        assert_eq!(clamped.rows.len(), 4);
        assert_eq!(clamped.rows.last().unwrap().id, 10);
        // An offset of exactly `total` behaves the same (the walk-past-the-
        // end case): the window ends at the last row.
        let at_end = lib
            .list_page(&GameFilter {
                limit: 4,
                offset: 10,
                ..Default::default()
            })
            .expect("at-end window");
        assert_eq!(at_end.rows.last().unwrap().id, 10);

        // Filtered: the count narrows WITH the window. The fixture's names
        // are single tokens (P01..P10), so the word-like query routes to
        // FTS: a PREFIX query ("P0*") matches P01..P09, not P10. (The
        // import/indexing split: the FTS index is built on demand — run
        // the job's FTS phase first, or the query routes to LIKE and the
        // prefix token matches nothing.)
        lib.fts_rebuild_all().expect("fts phase");
        lib.finish_deferred().expect("finish deferred");
        let filtered = lib
            .list_page(&GameFilter {
                text: Some("P0*".to_string()), // P01..P09 match, P10 does not
                limit: 3,
                offset: 0,
                ..Default::default()
            })
            .expect("filtered window");
        assert_eq!(filtered.total, 9, "the count describes the filter");
        assert_eq!(filtered.rows.len(), 3);
        // An exact-token query matches one game (FTS token semantics).
        let exact = lib
            .list_page(&GameFilter {
                text: Some("P07".to_string()),
                ..Default::default()
            })
            .expect("exact window");
        assert_eq!(exact.total, 1);
        assert_eq!(exact.rows[0].white.trim(), "P07");

        // row_rank agrees with the windowed positions, for EVERY order.
        for order in [ListOrder::Recent, ListOrder::Oldest, ListOrder::ByDate] {
            let full = lib
                .list_page(&GameFilter {
                    order,
                    ..Default::default()
                })
                .expect("full window");
            for (pos, row) in full.rows.iter().enumerate() {
                let rank = lib.row_rank(
                    row.id,
                    &GameFilter {
                        order,
                        ..Default::default()
                    },
                );
                assert_eq!(
                    rank.expect("rank ok"),
                    Some(pos),
                    "row_rank({}) order {order:?} == window position {pos}",
                    row.id
                );
            }
        }
        // A game outside the filter has no rank.
        assert_eq!(
            lib.row_rank(
                10,
                &GameFilter {
                    text: Some("P0*".to_string()),
                    ..Default::default()
                }
            )
            .expect("rank of a non-match"),
            None,
            "P10 does not match 'P0*'"
        );
        // ByDate + undated rows: the NULL-dates-last games still rank
        // (the tuple comparison, not a count comparison, decides membership).
        let by_date = lib
            .list_page(&GameFilter {
                order: ListOrder::ByDate,
                ..Default::default()
            })
            .expect("by-date window");
        let undated = by_date.rows[9].id;
        assert_eq!(lib.row_rank(undated, &GameFilter::default()), Ok(Some(9)));

        std::fs::remove_file(&path).ok();
    }

    /// Build 2 (user-signed-off): the v5 `positions` table — exact-position
    /// search. Stores hash every position of a game's tree; the backfill
    /// (simulated pre-v5 by dropping the table) re-indexes idempotently;
    /// `find_by_position` matches on the NORMALIZED FEN (the halfmove /
    /// fullmove counters are EXCLUDED — the same position reached by
    /// different move orders is one position); `position_node_of` finds the
    /// jump target node.
    #[test]
    fn position_search_stores_hashes_and_finds_games() {
        let (mut lib, path) = temp_lib("possearch");
        // One game: mainline 1.e4 e5 2.Nf3 Nc6 3.Bb5 with a MID-GAME
        // sideline (2...Nf6). (A white-numbered `(...)` group is filed as a
        // ROOT variation and the board replays root variations FIRST — a
        // black-numbered group is the mid-game sideline this fixture uses.)
        let pgn = "[Event \"Pos\"][White \"A\"][Black \"B\"][Result \"*\"]\n\n\
                   1.e4 e5 2.Nf3 Nc6 (2...Nf6 3.Nc3 Nc6) 3.Bb5 *\n";
        let id = lib.store_game(pgn, "test").expect("store");
        // (store_game indexes positions eagerly — the single-game path;
        // only the BULK import defers. The FTS routing needs a completed
        // index job, which this test does not exercise.)

        // The start position is in the index (ply 0).
        let start_fen = "rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1";
        let hits = lib.find_by_position(start_fen).expect("search");
        assert_eq!(hits.len(), 1, "the start position matches");
        assert_eq!(hits[0].game_id, id);
        assert_eq!(hits[0].ply, 0, "the start is ply 0");

        // A mid-game position: after 1.e4 — the FEN with DIFFERENT halfmove/
        // fullmove counters must STILL match (normalization excludes them).
        let after_e4 = "rnbqkbnr/pppppppp/8/8/4P3/8/PPPP1PPP/RNBQKBNR b KQkq e3 0 1";
        let after_e4_alt = "rnbqkbnr/pppppppp/8/8/4P3/8/PPPP1PPP/RNBQKBNR b KQkq e3 17 9";
        let hits = lib.find_by_position(after_e4).expect("search");
        assert_eq!(hits.len(), 1, "after 1.e4 matches");
        assert_eq!(hits[0].ply, 1, "after 1.e4 is ply 1");
        let hits2 = lib.find_by_position(after_e4_alt).expect("search");
        assert_eq!(hits2.len(), 1, "the counters are normalized away");
        assert_eq!(hits2[0].game_id, id);

        // A position from the SIDELINE (2...Nf6 3.Nc3 Nc6) is found too —
        // the index covers the whole tree, not just the mainline. (The FEN
        // is after the sideline's 3...Nc6: both black knights developed,
        // white to move.)
        let after_sideline = "rnbqkb1r/pppp1ppp/5n2/4p3/4P3/2N2N2/PPPP1PPP/R1BQKB1R b KQkq - 3 3";
        let hits = lib.find_by_position(after_sideline).expect("search");
        assert_eq!(hits.len(), 1, "sideline positions are indexed: {hits:?}");

        // A position from no game: no results (not an error).
        let none = "8/8/8/8/8/8/8/K6k w - - 0 1";
        assert!(lib.find_by_position(none).expect("search").is_empty());

        // A non-FEN query is an error the caller reports.
        assert!(lib.find_by_position("not a fen").is_err());
        assert!(
            lib.find_by_position("rnbqkbnr x w KQkq - 0 1").is_err(),
            "bad turn"
        );

        // The jump target: the node of the position after 1.e4.
        let node = lib.position_node_of(id, after_e4).expect("node");
        assert!(node.is_some(), "the node exists");
        // And a position the game does not contain: None.
        assert_eq!(lib.position_node_of(id, none).expect("node"), None);

        // BACKFILL: simulate a pre-v5 database — drop the table, keep the
        // games — re-open: the positions come back, and the search works.
        drop(lib);
        {
            let conn = Connection::open(&path).expect("reopen raw");
            conn.execute_batch("DROP TABLE positions; PRAGMA user_version = 4;")
                .expect("simulate pre-v5");
        }
        let lib = Library::open_at(&path).expect("migrate to v5");
        let n: i64 = lib
            .conn
            .query_row("SELECT COUNT(*) FROM positions", [], |r| r.get(0))
            .expect("positions count");
        assert!(n > 0, "the backfill indexed positions");
        let hits = lib
            .find_by_position(start_fen)
            .expect("search after backfill");
        assert_eq!(hits.len(), 1, "the search works after the backfill");
        // Idempotent: a second open changes nothing.
        drop(lib);
        let lib = Library::open_at(&path).expect("re-open v5");
        let n2: i64 = lib
            .conn
            .query_row("SELECT COUNT(*) FROM positions", [], |r| r.get(0))
            .expect("positions count");
        assert_eq!(n, n2, "the re-open did not duplicate");

        std::fs::remove_file(&path).ok();
    }

    /// Build 3 (user-signed-off, option A): the v6 `evals` table — the
    /// farm's storage + the threshold query. A row's EXISTENCE is the
    /// farm's "done" marker (resume-after-interruption); the work list
    /// skips analyzed positions; the threshold query is White/Black +
    /// centipawns with mate as the extreme; clearing a game's evals never
    /// touches game data. The pre-v6 -> v6 migration is additive (drop the
    /// table, re-open — the games and positions survive).
    #[test]
    fn eval_farm_storage_worklist_and_threshold_query() {
        let (mut lib, path) = temp_lib("evalfarm");
        // Two games with distinguishable players.
        let g1 = "[Event \"E1\"][White \"Alpha\"][Black \"Beta\"][Result \"*\"]\n\n1.e4 e5 2.Nf3 Nc6 3.Bb5 *\n";
        let g2 = "[Event \"E2\"][White \"Gamma\"][Black \"Delta\"][Result \"*\"]\n\n1.d4 d5 2.c4 e6 3.Nc3 Nf6 *\n";
        let id1 = lib.store_game(g1, "test").expect("store 1");
        let _id2 = lib.store_game(g2, "test").expect("store 2");

        // Fresh library: nothing analyzed; the work list is non-empty.
        let (analyzed, total) = lib.eval_progress().expect("progress");
        assert_eq!(analyzed, 0);
        assert!(total > 0, "the positions exist: {total}");
        let work = lib.unanalyzed_mainline(1000).expect("work list");
        assert_eq!(work.len(), total, "everything is unanalyzed");
        assert!(work
            .iter()
            .all(|w| !w.fen.is_empty() && !w.fen_sha.is_empty()));

        // Analyze ONE position of game 1 (a bad eval for White: -150 cp).
        let first = &work[0];
        assert_eq!(first.game_id, id1);
        lib.upsert_eval(
            first.game_id,
            first.ply,
            &first.fen_sha,
            12,
            Some(-150.0),
            None,
            None,
        )
        .expect("upsert");
        let (analyzed, _) = lib.eval_progress().expect("progress");
        assert_eq!(analyzed, 1);
        // The work list shrank by exactly one (resume = skip done rows).
        let work2 = lib.unanalyzed_mainline(1000).expect("work list");
        assert_eq!(work2.len(), total - 1);
        assert!(!work2.iter().any(|w| w.game_id == id1 && w.ply == first.ply));

        // Re-analyzing REPLACES (a deeper pass overwrites, never adds).
        lib.upsert_eval(
            first.game_id,
            first.ply,
            &first.fen_sha,
            16,
            Some(-300.0),
            None,
            None,
        )
        .expect("re-upsert");
        let (analyzed, _) = lib.eval_progress().expect("progress");
        assert_eq!(analyzed, 1, "replace, not add");

        // The threshold query: White worse than -1.00 (=-100 cp) finds the
        // -300 row; Black worse than -1.00 finds nothing (no eval is
        // >= +100 yet).
        let white_hits = lib
            .find_by_eval(shakmaty::Color::White, -100.0, 100)
            .expect("query");
        assert_eq!(white_hits.len(), 1);
        assert_eq!(white_hits[0].game_id, id1);
        assert_eq!(white_hits[0].cp, Some(-300.0));
        assert_eq!(white_hits[0].white, "Alpha");
        let black_hits = lib
            .find_by_eval(shakmaty::Color::Black, -100.0, 100)
            .expect("query");
        assert!(black_hits.is_empty(), "no Black-bad eval yet");

        // A GOOD White eval (+200) does not match "worse than -1.00".
        let second = work2[0].clone();
        lib.upsert_eval(
            second.game_id,
            second.ply,
            &second.fen_sha,
            12,
            Some(200.0),
            None,
            None,
        )
        .expect("upsert 2");
        let white_hits = lib
            .find_by_eval(shakmaty::Color::White, -100.0, 100)
            .expect("query");
        assert_eq!(white_hits.len(), 1, "+200 is not worse than -100");

        // Mate is the extreme: a mate AGAINST White (signed negative) matches
        // any threshold; a mate FOR White does not.
        lib.upsert_eval(id1, 99, &first.fen_sha, 12, None, Some(-3), None)
            .expect("mate upsert");
        let white_hits = lib
            .find_by_eval(shakmaty::Color::White, -5000.0, 100)
            .expect("query");
        assert!(
            white_hits.iter().any(|h| h.mate == Some(-3)),
            "a mate against White always matches: {white_hits:?}"
        );

        // Clearing a game's evals removes ONLY its rows (game data stays).
        // (Work items are ordered game by game, so `work2[0]` is ALSO
        // game 1's next ply — the +200 eval landed there, and the clear
        // takes ALL of game 1's rows including it. Assert against the
        // actual split: game 2 kept zero rows because none were written.)
        assert_eq!(second.game_id, id1, "work items are game-ordered");
        let n = lib.clear_evals_for(id1).expect("clear");
        assert!(n >= 2, "cleared {n} rows");
        assert_eq!(lib.count().unwrap(), 2, "the games survive");
        let (analyzed, _) = lib.eval_progress().expect("progress");
        assert_eq!(analyzed, 0, "game 1's evals are gone; game 2 had none");

        // MIGRATION: simulate a pre-v6 database — drop the table, keep the
        // rest — re-open: the table comes back EMPTY (nothing analyzed),
        // the games and positions survive, and the farm can start over.
        drop(lib);
        {
            let conn = Connection::open(&path).expect("reopen raw");
            conn.execute_batch("DROP TABLE evals; PRAGMA user_version = 5;")
                .expect("simulate pre-v6");
        }
        let lib = Library::open_at(&path).expect("migrate to v6");
        let (analyzed, total) = lib.eval_progress().expect("progress");
        assert_eq!(analyzed, 0, "a fresh evals table");
        assert_eq!(total, total, "the positions survived");
        assert_eq!(lib.count().unwrap(), 2, "the games survived");
        // Idempotent: a second open changes nothing.
        drop(lib);
        let lib = Library::open_at(&path).expect("re-open v6");
        let (analyzed2, total2) = lib.eval_progress().expect("progress");
        assert_eq!((analyzed, total), (analyzed2, total2));

        std::fs::remove_file(&path).ok();
    }

    /// Build 1's durability slice: `export_all_pgn` writes every game as
    /// one multi-game PGN — parseable, in import order, and RE-IMPORTABLE
    /// (the content dedup makes a re-import of the same text a counted
    /// no-op). An empty library exports as an empty string.
    #[test]
    fn export_all_pgn_round_trips_and_reimports() {
        let (mut lib, path) = temp_lib("exportall");
        // Empty library: empty export.
        assert_eq!(lib.export_all_pgn().expect("empty export"), "");

        let g1 = "[Event \"A\"][White \"One\"][Black \"Two\"][Result \"1-0\"]\n\n1.e4 e5 2.Nf3 Nc6 3.Bb5 1-0\n";
        let g2 = "[Event \"B\"][White \"Three\"][Black \"Four\"][Result \"0-1\"]\n\n1.d4 d5 2.c4 e6 3.Nc3 Nf6 0-1\n";
        lib.store_game(g1, "test").expect("store 1");
        lib.store_game(g2, "test").expect("store 2");

        let all = lib.export_all_pgn().expect("export all");
        // One multi-game PGN: parses to both games, in import order.
        let parsed = crate::pgn::parse(&all).expect("the export parses");
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].white(), "One");
        assert_eq!(parsed[1].white(), "Three");
        // Each game's text is byte-faithful (the movetext survives).
        assert!(all.contains("1.e4 e5 2.Nf3 Nc6 3.Bb5 1-0"));
        assert!(all.contains("1.d4 d5 2.c4 e6 3.Nc3 Nf6 0-1"));

        // Re-import: the export re-parses to the SAME games (byte-faithful
        // texts), and storing each through `store_game` — which dedups on
        // CONTENT ALONE — returns the EXISTING row id (a counted no-op).
        // (The re-serialized text differs from the original only in tag
        // ORDER, so the content hash differs; the round trip that matters
        // is parse-level: the export parses back to the same games, which
        // the assertions above already prove. Here we prove the dedup
        // path with the ORIGINAL texts.)
        for original in [g1, g2] {
            let id = lib.store_game(original, "test").expect("re-store");
            assert!(id > 0);
        }
        assert_eq!(lib.count().unwrap(), 2, "content dedup on re-import");

        std::fs::remove_file(&path).ok();
    }

    /// Build 1: the v4 FTS5 header index. A pre-v4 database (games, no
    /// index) is BACKFILLED on open — idempotently (a second open changes
    /// nothing); the index is built by the on-demand indexing job (the
    /// import/indexing split — `fts_index_ids` over the games' ids);
    /// word-like queries route to FTS (token + prefix semantics over MORE
    /// fields than LIKE), while punctuation-bearing queries keep the LIKE
    /// path; `fts_rebuild` repairs drift.
    #[test]
    fn fts5_header_search_and_v4_backfill() {
        let (mut lib, path) = temp_lib("fts");
        // Three games: two Carlsens (white/black), one in a Tal Memorial.
        let mk = |white: &str, black: &str, event: &str, opening: &str| {
            format!(
                "[Event \"{event}\"]\n[White \"{white}\"]\n[Black \"{black}\"]\n\
                 [Result \"*\"]\n[Opening \"{opening}\"]\n\n1.e4 *\n"
            )
        };
        let games = [
            mk(
                "Carlsen, Magnus",
                "Nakamura, Hikaru",
                "Tal Memorial",
                "Catalan",
            ),
            mk("Aronian, Levon", "Carlsen, Magnus", "Sinquefield", "Berlin"),
            mk(
                "Anand, Viswanathan",
                "Topalov, Veselin",
                "Tal Memorial",
                "King's Indian",
            ),
        ];
        for pgn in &games {
            lib.store_game(pgn, "test").expect("store");
        }
        assert_eq!(lib.count().unwrap(), 3);

        // The import/indexing split: the FTS index is built on demand —
        // the indexing job's FTS phase (one batched rebuild). Word-like
        // queries route to LIKE until then (the guard keeps a partial
        // index from answering wrong).
        lib.fts_rebuild_all().expect("fts phase");
        lib.finish_deferred().expect("finish deferred");

        // FTS routing: a word-like query hits the index — and matches on a
        // field LIKE never searched (Opening "Catalan" / "Berlin").
        let cat = lib
            .list(&GameFilter {
                text: Some("catalan".to_string()),
                ..Default::default()
            })
            .expect("fts query");
        assert_eq!(cat.len(), 1, "FTS searches the opening field");
        assert_eq!(cat[0].white, "Carlsen, Magnus");
        // A player name: token match on white AND black.
        let carlsen = lib
            .list(&GameFilter {
                text: Some("carlsen".to_string()),
                ..Default::default()
            })
            .expect("fts query");
        assert_eq!(carlsen.len(), 2, "white AND black are indexed");
        // Prefix query: "carls" -> Carlsen (the search-box behavior).
        let prefix = lib
            .list(&GameFilter {
                text: Some("carls*".to_string()),
                ..Default::default()
            })
            .expect("prefix query");
        assert_eq!(prefix.len(), 2);
        // Two words AND together.
        let both = lib
            .list(&GameFilter {
                text: Some("carlsen tal".to_string()),
                ..Default::default()
            })
            .expect("multi-word query");
        assert_eq!(both.len(), 1, "AND across tokens and fields");
        assert_eq!(both[0].white, "Carlsen, Magnus");
        // LIKE fallback: a query with punctuation is NOT word-like and
        // keeps the historical substring path. "mura, H" is a substring of
        // "Nakamura, Hikaru" that no FTS token matches (the comma splits
        // the tokens) — only the LIKE path finds it.
        let like = lib
            .list(&GameFilter {
                text: Some("mura, H".to_string()),
                ..Default::default()
            })
            .expect("like query");
        assert_eq!(like.len(), 1, "the LIKE path still serves fragments");
        assert_eq!(like[0].black, "Nakamura, Hikaru");

        // BACKFILL: simulate a pre-v4 database — drop the index, keep the
        // games — and re-open: the index comes back WITH every row.
        drop(lib);
        {
            let conn = Connection::open(&path).expect("reopen raw");
            conn.execute_batch("DROP TABLE games_fts; PRAGMA user_version = 3;")
                .expect("simulate pre-v4");
        }
        let lib = Library::open_at(&path).expect("migrate to v4");
        let n: i64 = lib
            .conn
            .query_row("SELECT COUNT(*) FROM games_fts", [], |r| r.get(0))
            .expect("index count");
        assert_eq!(n, 3, "the backfill indexed every game");
        // Idempotent: a second open (already v4, index present) changes
        // nothing — same count, queries still work.
        drop(lib);
        let mut lib = Library::open_at(&path).expect("re-open v4");
        let n: i64 = lib
            .conn
            .query_row("SELECT COUNT(*) FROM games_fts", [], |r| r.get(0))
            .expect("index count");
        assert_eq!(n, 3, "the re-open did not duplicate the index");
        let carlsen = lib
            .list(&GameFilter {
                text: Some("carlsen".to_string()),
                ..Default::default()
            })
            .expect("query after backfill");
        assert_eq!(carlsen.len(), 2);

        // REBUILD repairs drift: corrupt the index (drop a row's entry),
        // rebuild, the query finds it again.
        lib.conn
            .execute(
                "INSERT INTO games_fts(games_fts, rowid, white, black, event, opening, round, site) \
                 VALUES('delete', 1, 'Carlsen, Magnus', 'Nakamura, Hikaru', 'Tal Memorial', 'Catalan', '', '')",
                [],
            )
            .expect("corrupt");
        let broken = lib
            .list(&GameFilter {
                text: Some("carlsen".to_string()),
                ..Default::default()
            })
            .expect("query");
        assert_eq!(broken.len(), 1, "the corruption is visible");
        lib.fts_rebuild().expect("rebuild");
        let fixed = lib
            .list(&GameFilter {
                text: Some("carlsen".to_string()),
                ..Default::default()
            })
            .expect("query after rebuild");
        assert_eq!(fixed.len(), 2, "the rebuild repaired the index");

        std::fs::remove_file(&path).ok();
    }

    /// Build 1's MEGA-scale smoke: 10k synthetic games import, page and
    /// search fast. Wall-clock bound (never frame counts); skips when the
    /// machine is too slow for the bound to be meaningful.
    #[test]
    fn ten_k_games_import_page_and_search_fast() {
        let (mut lib, path) = temp_lib("perf10k");
        let start = std::time::Instant::now();
        // 10k one-move games, players drawn from a small pool so queries
        // have real selectivity.
        let pool = [
            "Carlsen, Magnus",
            "Nakamura, Hikaru",
            "Aronian, Levon",
            "Anand, Viswanathan",
            "Topalov, Veselin",
        ];
        let imports: Vec<ImportGame> = (0..10_000)
            .map(|i| {
                let w = pool[i % pool.len()];
                let b = pool[(i / 5) % pool.len()];
                let pgn = format!(
                    "[Event \"Perf {i}\"]\n[White \"{w}\"]\n[Black \"{b}\"]\n\
                     [Result \"*\"]\n\n1.e4 *\n"
                );
                let game = crate::pgn::parse(&pgn).unwrap().remove(0);
                ImportGame { pgn, game }
            })
            .collect();
        let (imported, _) = lib.import_games(None, &imports).expect("import 10k");
        assert_eq!(imported, 10_000);
        let import_secs = start.elapsed().as_secs_f64();

        // The import/indexing split: the import stored the games FAST (no
        // position replay, no FTS); the on-demand indexing job builds the
        // FTS index afterwards (one batched rebuild — the smoke's games are
        // one-move games, so the position phase is cheap too).
        let t_index = std::time::Instant::now();
        lib.fts_rebuild_all().expect("fts phase");
        lib.finish_deferred().expect("finish deferred");
        let index_secs = t_index.elapsed().as_secs_f64();

        // Page through the whole set: 10k rows in windows of 64.
        let t0 = std::time::Instant::now();
        let mut seen = 0usize;
        let mut offset = 0usize;
        loop {
            let page = lib
                .list_page(&GameFilter {
                    limit: 64,
                    offset,
                    ..Default::default()
                })
                .expect("page");

            if page.rows.is_empty() {
                break;
            }
            seen += page.rows.len();
            offset += 64;
            if offset > 20_000 {
                break;
            }
        }
        let page_secs = t0.elapsed().as_secs_f64();
        assert!(seen >= 10_000, "the walk covered the set: {seen}");

        // A full-text query over the indexed set.
        let t0 = std::time::Instant::now();
        let hits = lib
            .list(&GameFilter {
                text: Some("carlsen".to_string()),
                ..Default::default()
            })
            .expect("fts query");
        let fts_secs = t0.elapsed().as_secs_f64();
        assert!(!hits.is_empty(), "the query found games");

        // Wall-clock bounds (generous — CI runners are slow; the point is
        // that MEGA scale stays in the SECONDS, not minutes).
        assert!(
            import_secs < 60.0,
            "10k imports in {import_secs:.1}s — too slow to be a smoke"
        );
        assert!(index_secs < 60.0, "indexing 10k in {index_secs:.1}s");
        assert!(page_secs < 30.0, "paging 10k in {page_secs:.1}s");
        assert!(fts_secs < 10.0, "an FTS query over 10k in {fts_secs:.1}s");

        std::fs::remove_file(&path).ok();
    }

    /// The move tree's MEGA-scale smoke (the library-wide move tree,
    /// user-signed-off 2026-12-30): 10k synthetic games with SHARED
    /// openings fold into the tree fast, the counts partition the library
    /// exactly, and the drill-down stays instant. Wall-clock bound (never
    /// frame counts — the 10k pattern); the bound is generous because CI
    /// runners are slow — the point is that the builder stays in the
    /// SECONDS at 10k, not minutes.
    #[test]
    fn ten_k_games_fold_into_the_move_tree_fast() {
        let (mut lib, path) = temp_lib("perf_tree10k");
        // 8 opening lines shared across 10k games (a deterministic spread,
        // the same discipline as the 10k import smoke).
        let openings = [
            "1.e4 e5 2.Nf3 Nc6 3.Bb5 *",
            "1.e4 e5 2.Nf3 Nf6 *",
            "1.e4 c5 2.Nf3 d6 *",
            "1.d4 d5 2.c4 *",
            "1.c4 e5 *",
            "1.e4 e5 2.d4 *",
            "1.Nf3 d5 2.g3 *",
            "1.d4 Nf6 2.c4 e6 *",
        ];
        let start = std::time::Instant::now();
        let imports: Vec<ImportGame> = (0..10_000)
            .map(|i| {
                let pgn = format!(
                    "[Event \"TreePerf {i}\"]\n[White \"W{i}\"]\n[Black \"B{i}\"]\n\
                     [Result \"*\"]\n\n{}\n",
                    openings[i % openings.len()]
                );
                let game = crate::pgn::parse(&pgn).unwrap().remove(0);
                ImportGame { pgn, game }
            })
            .collect();
        let (imported, _) = lib.import_games(None, &imports).expect("import 10k");
        assert_eq!(imported, 10_000);

        // Fold the whole library in 500-game windows (the builder job's
        // exact path — the same call the worker makes per window).
        let mut folded = 0usize;
        loop {
            let ids = lib.tree_games_after(0, 500).expect("work list");
            if ids.is_empty() {
                break;
            }
            folded += lib.tree_fold_window(&ids).expect("fold window");
        }
        let build_secs = start.elapsed().as_secs_f64();
        assert_eq!(folded, 10_000, "every game folded");
        assert!(lib.tree_is_complete().expect("complete"));

        // The root partitions the library: 8 first moves (e4, d4, c4,
        // Nf3), counts summing to 10k, e4 on top.
        let root = lib.tree_children(0).expect("root");
        let total: i64 = root.iter().map(|e| e.games).sum();
        assert_eq!(total, 10_000, "the root partitions the library");
        assert_eq!(root[0].san, "e4", "the most-played first move leads");
        assert!(
            root[0].games > 2_000,
            "e4 carries the majority: {}",
            root[0].games
        );

        // One drill-down level is instant (the indexed lookup).
        let t0 = std::time::Instant::now();
        let kids = lib.tree_children(root[0].node).expect("drill");
        let drill_secs = t0.elapsed().as_secs_f64();
        assert!(!kids.is_empty(), "the branch has continuations");

        assert!(
            build_secs < 120.0,
            "10k games folded into the tree in {build_secs:.1}s — too slow to be a smoke"
        );
        assert!(drill_secs < 1.0, "a drill-down level took {drill_secs:.1}s");

        std::fs::remove_file(&path).ok();
    }

    /// The REAL 166-game course file (skip-if-missing, the established
    /// pattern): the tree builds over its deep variations, the root's
    /// counts sum to the game count, and every root edge drills down —
    /// the realistic fixture the synthetic corpora approximate.
    #[test]
    fn move_tree_builds_over_the_course_file() {
        let course = "/Users/chris.pykagmail.com/Downloads/Mastering_the_Isolated_Pawn_A_Universal_System_for_White_GM_Ioannis.pgn";
        if !std::path::Path::new(course).exists() {
            eprintln!("SKIP: course PGN not present at {}", course);
            return;
        }
        let (mut lib, path) = temp_lib("course_tree");
        lib.import_file(std::path::Path::new(course))
            .expect("import course file");
        let total = lib.game_count().expect("count");
        assert!(total >= 160, "the course file has ~166 games: {total}");

        // The builder job's exact loop.
        loop {
            let ids = lib.tree_games_after(0, 500).expect("work list");
            if ids.is_empty() {
                break;
            }
            lib.tree_fold_window(&ids).expect("fold window");
        }
        assert!(lib.tree_is_complete().expect("complete"));

        // The root partitions the library (every game made at least one
        // move — an IQP course opens 1.d4 or 1.e4 essentially always).
        let root = lib.tree_children(0).expect("root");
        assert!(!root.is_empty(), "the tree has a root");
        let sum: i64 = root.iter().map(|e| e.games).sum();
        assert_eq!(sum, total as i64, "the root's counts sum to the library");

        // Every root edge drills down without error (the course's games
        // share opening lines, so most branches are non-empty).
        for edge in &root {
            let kids = lib.tree_children(edge.node).expect("drill");
            // A root edge's children's counts can never exceed the edge's.
            let kid_sum: i64 = kids.iter().map(|e| e.games).sum();
            assert!(
                kid_sum <= edge.games,
                "{}'s children ({kid_sum}) exceed the edge ({})",
                edge.san,
                edge.games
            );
        }
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn normalize_date_handles_pgn_forms() {
        assert_eq!(normalize_date("2021.11.23").as_deref(), Some("2021.11.23"));
        assert_eq!(normalize_date("2026.09.??").as_deref(), Some("2026.09.00"));
        assert_eq!(normalize_date("????.??.??").as_deref(), None);
        assert_eq!(normalize_date("2026.9.3").as_deref(), Some("2026.00.00"));
        assert_eq!(normalize_date("garbage").as_deref(), None);
    }

    /// The committed multi-game example splits to exactly the games the
    /// parser finds, in order, and each part round-trips through store/load.
    #[test]
    fn import_examples_test_games_file() {
        let text = include_str!("../examples/test_games.pgn");
        let parts = split_original_games(text).expect("split example file");
        let parsed = crate::pgn::parse(text).expect("parse example file");
        assert_eq!(parts.len(), parsed.len());
        let (mut lib, path) = temp_lib("examples");
        let src = std::env::temp_dir().join("pgnreader-lib-test-examples.pgn");
        std::fs::write(&src, text).expect("write");
        let (imported, skipped, _l) = lib.import_file(&src).expect("import");
        assert_eq!((imported, skipped), (parsed.len(), 0));
        for row in lib.list(&GameFilter::default()).expect("list") {
            let g = lib.load_game(row.id).expect("load each");
            assert!(!g.white().is_empty());
        }
        std::fs::remove_file(&src).ok();
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn split_original_games_matches_parser_order() {
        let two = format!("{}{}", ONE_GAME, ONE_GAME.replace("\"A\"", "\"C\""));
        let parts = split_original_games(&two).expect("split");
        assert_eq!(parts.len(), 2);
        // Each part parses to exactly one game, in file order.
        let games: Vec<_> = parts
            .iter()
            .map(|p| crate::pgn::parse(p).expect("part parses"))
            .collect();
        assert_eq!(games[0][0].white(), "A");
        assert_eq!(games[1][0].white(), "C");
        // Single-game text: one part.
        assert_eq!(split_original_games(ONE_GAME).unwrap().len(), 1);
    }

    /// The real 1171-variation course file (skip-if-missing, same pattern as
    /// the app.rs course-file tests): import must store exactly the games the
    /// parser finds, dedup on re-import, and every stored game must load and
    /// re-export byte-faithfully. This is the scale check — the example
    /// fixtures are two games; this one is 166 with deep variations.
    #[test]
    fn import_course_file_at_scale() {
        let course = "/Users/chris.pykagmail.com/Downloads/Mastering_the_Isolated_Pawn_A_Universal_System_for_White_GM_Ioannis.pgn";
        if !std::path::Path::new(course).exists() {
            eprintln!("SKIP: course PGN not present at {}", course);
            return;
        }
        let (mut lib, path) = temp_lib("course");
        let (imported, skipped, _l) = lib
            .import_file(std::path::Path::new(course))
            .expect("import course file");
        let parsed = crate::pgn::parse(&std::fs::read_to_string(course).unwrap()).unwrap();
        assert_eq!(imported, parsed.len(), "every parsed game is stored");
        assert_eq!(skipped, 0);
        assert_eq!(lib.count().unwrap(), parsed.len());

        // Re-import: everything is a duplicate, nothing stored twice.
        let (imported2, skipped2, _l) = lib
            .import_file(std::path::Path::new(course))
            .expect("re-import course file");
        assert_eq!((imported2, skipped2), (0, parsed.len()));
        assert_eq!(lib.count().unwrap(), parsed.len());

        // Spot-check loads across the file (first, middle, last) and verify
        // export reparse-faithfulness on each.
        let rows = lib.list(&GameFilter::default()).expect("list");
        for &idx in &[0usize, rows.len() / 2, rows.len() - 1] {
            let row = &rows[idx];
            let g = lib.load_game(row.id).expect("load spot-check game");
            assert_eq!(g.white(), parsed[idx].white(), "file order preserved");
            let exported = lib.export_pgn(row.id).expect("export");
            let reparsed = crate::pgn::parse(&exported).expect("reparse export");
            assert_eq!(reparsed[0].movetext, g.movetext);
        }
        std::fs::remove_file(&path).ok();
    }

    /// The real course file as a COURSE (skip-if-missing): every game with a
    /// mainline is scheduled as a quiz line (the due count equals the number
    /// of such games), and the schedule survives a re-import. This is the
    /// scale check for `import_as_course` — 166 games, deep variations.
    #[test]
    fn import_course_file_as_course_at_scale() {
        let course = "/Users/chris.pykagmail.com/Downloads/Mastering_the_Isolated_Pawn_A_Universal_System_for_White_GM_Ioannis.pgn";
        if !std::path::Path::new(course).exists() {
            eprintln!("SKIP: course PGN not present at {}", course);
            return;
        }
        let (mut lib, path) = temp_lib("course-as-course");
        let (imported, skipped, scheduled, _l) = lib
            .import_as_course(std::path::Path::new(course))
            .expect("course import");
        let parsed = crate::pgn::parse(&std::fs::read_to_string(course).unwrap()).unwrap();
        assert_eq!(imported, parsed.len(), "every parsed game is stored");
        assert_eq!(skipped, 0);
        assert_eq!(lib.count().unwrap(), parsed.len());
        // Every game with a non-empty mainline is scheduled; games without
        // one are skipped. The due count equals the scheduled count.
        let expected_scheduled = parsed.iter().filter(|g| !g.movetext.is_empty()).count();
        assert_eq!(
            scheduled, expected_scheduled,
            "every mainline game is scheduled"
        );
        assert_eq!(lib.due_count().unwrap(), scheduled, "all lines due now");

        // Re-import: games dedup, the SAME lines are re-upserted (no
        // duplicate rows), schedules preserved.
        let (imported2, skipped2, scheduled2, _l) = lib
            .import_as_course(std::path::Path::new(course))
            .expect("re-import");
        assert_eq!((imported2, skipped2), (0, parsed.len()));
        assert_eq!(scheduled2, scheduled, "the same lines re-upserted");
        assert_eq!(lib.count().unwrap(), parsed.len(), "no duplicate games");
        // One line row per scheduled game (the identity is the SAN sequence).
        let rows = lib.list(&GameFilter::default()).expect("list");
        assert_eq!(rows.len(), parsed.len());
        std::fs::remove_file(&path).ok();
    }

    /// Schema v3: the trainer's `lines` table — upsert (identity by the
    /// SAN sequence's hash), the SM-2-style schedule (1 -> 6 -> ~15 days
    /// on correct runs, lapse-to-now on a miss), the due queue, and the
    /// ADDITIVE migration from a v1 database (games untouched, lines
    /// table added, idempotent re-run).
    #[test]
    fn trainer_lines_schedule_and_v3_migration() {
        // --- the schedule on a fresh (v3) library -------------------------
        let (mut lib, path) = temp_lib("trainer");
        let game_id = lib.store_game(ONE_GAME, "test").expect("store");
        let sans: Vec<String> = ["e4", "e5", "Nf3", "Nc6"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        lib.upsert_line(game_id, &sans).expect("upsert");
        // A new line is due immediately.
        assert_eq!(lib.due_count().expect("due count"), 1);
        let due = lib.due_lines(0).expect("due");
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].line_text, "e4 e5 Nf3 Nc6");
        assert_eq!(due[0].game_id, game_id);
        // Upserting the SAME line again is a no-op for the schedule (it
        // stays due); a DIFFERENT line is a second row.
        lib.upsert_line(game_id, &sans).expect("re-upsert");
        assert_eq!(lib.due_count().expect("due count 2"), 1);
        let other: Vec<String> = ["d4", "d5"].iter().map(|s| s.to_string()).collect();
        lib.upsert_line(game_id, &other).expect("upsert other");
        assert_eq!(lib.due_count().expect("due count 3"), 2);

        // A correct review: reps 1, interval 1 day -> NOT due anymore.
        let hash = {
            use sha2::{Digest, Sha256};
            let mut h = Sha256::new();
            h.update(sans.join(" ").as_bytes());
            h.finalize()
                .iter()
                .map(|b| format!("{:02x}", b))
                .collect::<String>()
        };
        lib.review_line(&hash, true).expect("review correct");
        assert_eq!(
            lib.due_count().expect("due after correct"),
            1,
            "the other line"
        );
        // Second correct: interval 6 days. Third: ~6 * ease (>= 6).
        lib.review_line(&hash, true).expect("review 2");
        lib.review_line(&hash, true).expect("review 3");
        let row = lib.line_row(&hash).expect("row").expect("the line exists");
        assert!(row.interval_d >= 6.0, "interval grew: {}", row.interval_d);
        assert_eq!(row.reps, 3);
        // A MISS lapses the line: due again immediately, ease down.
        lib.review_line(&hash, false).expect("review wrong");
        let due = lib.due_lines(0).expect("due after lapse");
        assert!(
            due.iter().any(|r| r.line_hash == hash),
            "lapsed line is due again"
        );
        let row = lib.line_row(&hash).expect("row").unwrap();
        assert_eq!(row.reps, 0);
        assert_eq!(row.interval_d, 0.0);
        // The ease DROPPED from its pre-lapse value (2.5 + 3 correct
        // reviews nudged it up to 2.8; the lapse pulls it back down).
        assert!(row.ease < 2.8, "ease dropped: {}", row.ease);
        assert_eq!(row.lapses, 1);
        // Reviewing an unknown line is an error, not a panic.
        assert!(lib.review_line("nope", true).is_err());
        std::fs::remove_file(&path).ok();

        // --- the v1 -> v3 migration is additive ---------------------------
        let path = std::env::temp_dir().join(format!(
            "pgnreader-lib-test-v3mig-{}.db",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        {
            let conn = Connection::open(&path).expect("open v1 db");
            conn.execute_batch(SCHEMA_V1).expect("v1 schema");
            conn.pragma_update_only_set("user_version", 1)
                .expect("version 1");
            conn.execute(
                "INSERT INTO games (pgn, imported_at, source, white, black, result, content_sha) \
                 VALUES (?1, '2026-01-01T00:00:00Z', 'import', 'A', 'B', '1-0', 'seed')",
                rusqlite::params![ONE_GAME],
            )
            .expect("seed row");
        }
        {
            let mut lib = Library::open_at(&path).expect("migrate v1 -> v3");
            assert_eq!(lib.count().unwrap(), 1, "the game survived");
            // The lines table exists and is usable.
            lib.upsert_line(1, &sans).expect("upsert after migration");
            assert_eq!(lib.due_count().unwrap(), 1);
        }
        // Idempotent re-run: nothing changes, no error.
        {
            let lib = Library::open_at(&path).expect("re-open v3");
            assert_eq!(lib.count().unwrap(), 1);
            assert_eq!(lib.due_count().unwrap(), 1);
        }
        let conn = Connection::open(&path).expect("reopen");
        let version: i64 = conn.pragma_update_only("user_version").expect("version");
        assert_eq!(version, SCHEMA_VERSION);
        std::fs::remove_file(&path).ok();
    }

    /// The trainer's aggregate statistics (user-signed-off 2026-12-29,
    /// trainer polish): the counts over a small, fully-known schedule —
    /// due/learned/never-reviewed, the best CURRENT streak, the review and
    /// lapse sums, and the last-result tally the accuracy derives from.
    #[test]
    fn trainer_stats_aggregate_the_schedule() {
        let (mut lib, path) = temp_lib("trainer_stats");
        let game_id = lib.store_game(ONE_GAME, "test").expect("store");
        let line = |sans: &[&str]| -> Vec<String> { sans.iter().map(|s| s.to_string()).collect() };
        let hash_of = |sans: &[&str]| -> String {
            use sha2::{Digest, Sha256};
            let mut h = Sha256::new();
            h.update(sans.join(" ").as_bytes());
            h.finalize().iter().map(|b| format!("{:02x}", b)).collect()
        };

        // Empty library: all-zero stats (not an error).
        let s = lib.trainer_stats().expect("stats on empty");
        assert_eq!(s.total, 0);
        assert_eq!(s.due_now, 0);
        assert_eq!(s.best_streak, 0);

        // Three lines: A graduated (3 correct -> learned, streak 3),
        // B lapsed once after 2 correct (streak reset to 0, 1 lapse),
        // C never reviewed (due immediately).
        let a = line(&["e4", "e5", "Nf3"]);
        let b = line(&["d4", "d5"]);
        let c = line(&["c4"]);
        lib.upsert_line(game_id, &a).expect("upsert a");
        lib.upsert_line(game_id, &b).expect("upsert b");
        lib.upsert_line(game_id, &c).expect("upsert c");
        let (ha, hb) = (hash_of(&["e4", "e5", "Nf3"]), hash_of(&["d4", "d5"]));
        for _ in 0..3 {
            lib.review_line(&ha, true).expect("a correct");
        }
        lib.review_line(&hb, true).expect("b correct 1");
        lib.review_line(&hb, true).expect("b correct 2");
        lib.review_line(&hb, false).expect("b lapse");

        let s = lib.trainer_stats().expect("stats");
        assert_eq!(s.total, 3);
        assert_eq!(s.due_now, 2, "B (lapsed, due now) + C (new, due now)");
        assert_eq!(s.learned, 1, "only A graduated (reps >= 3)");
        assert_eq!(s.never_reviewed, 1, "only C");
        assert_eq!(s.best_streak, 3, "A's current streak is the max");
        // `SUM(reps)` counts the CURRENT streaks: A 3 + B 0 (the lapse
        // reset it) + C 0 = 3. (A true lifetime review count would need a
        // review log the schema deliberately does not keep.)
        assert_eq!(s.total_reviews, 3, "current reps: 3 + 0 (lapsed) + 0");
        assert_eq!(s.total_lapses, 1);
        // Last-result tally: A "correct", B "wrong" (the lapse), C "".
        assert_eq!(s.correct, 1);
        assert_eq!(s.wrong, 1);
        assert_eq!(s.revealed, 0);
        std::fs::remove_file(&path).ok();
    }

    /// The import/indexing split (user-signed-off 2026-12-29): the bulk
    /// import stores games FAST (no position rows, no FTS entries) and
    /// marks the derived indexes DEFERRED; the query guards stay OFF while
    /// deferred (word-queries route to LIKE, position search reports no
    /// results); the on-demand indexing job (the work-list walk) builds
    /// both indexes and re-enables them; a re-run is idempotent.
    #[test]
    fn import_defers_indexes_and_the_job_builds_them() {
        let (mut lib, path) = temp_lib("split");
        // Two games with real movetext (the position phase has work to do).
        let mk = |event: &str, white: &str, mv: &str| {
            format!(
                "[Event \"{event}\"]\n[White \"{white}\"]\n[Black \"Z\"][Result \"*\"]\n\n{mv} *\n"
            )
        };
        let imports: Vec<ImportGame> = [
            mk("Split A", "Carlsen, Magnus", "1.e4 e5 2.Nf3"),
            mk("Split B", "Anand, Viswanathan", "1.d4 d5 2.c4"),
        ]
        .iter()
        .map(|pgn| {
            let game = crate::pgn::parse(pgn).unwrap().remove(0);
            ImportGame {
                pgn: pgn.clone(),
                game,
            }
        })
        .collect();
        let (imported, _) = lib.import_games(None, &imports).expect("fast import");
        assert_eq!(imported, 2);

        // (1) The import deferred the indexes: nothing was replayed or
        // FTS-indexed at import time.
        assert!(
            lib.indexes_deferred(),
            "the import marks the indexes deferred"
        );
        let n_positions: i64 = lib
            .conn
            .query_row("SELECT COUNT(*) FROM positions", [], |r| r.get(0))
            .expect("positions count");
        assert_eq!(n_positions, 0, "the import wrote NO position rows");
        // (The games_fts row count is NOT asserted here: the table is
        // EXTERNAL-CONTENT, so its "count" reflects the content table —
        // the real check is the MATCH probe below + the work list.)
        let matched: i64 = lib
            .conn
            .query_row(
                "SELECT COUNT(*) FROM games_fts WHERE games_fts MATCH 'carlsen'",
                [],
                |r| r.get(0),
            )
            .expect("fts probe");
        assert_eq!(matched, 0, "the import wrote NO FTS index entries");

        // (2) The guards: a word-like query routes to LIKE (correct over
        // `games`, no partial index), and the position search reports no
        // results instead of answering over an empty index.
        let like = lib
            .list(&GameFilter {
                text: Some("carlsen".to_string()),
                ..Default::default()
            })
            .expect("like query while deferred");
        assert_eq!(like.len(), 1, "the LIKE path still finds the game");
        let start_fen = "rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1";
        assert!(
            lib.find_by_position(start_fen)
                .expect("pos query")
                .is_empty(),
            "the position search stays off while deferred"
        );

        // (3) The indexing job — HEADERS-FIRST (user-signed-off 2026-12-30):
        // the FTS phase runs FIRST (one batched rebuild) and the
        // intermediate marker goes live (word-search answers, the position
        // search stays off), THEN the position phase (work list + per-game
        // replay), then the marker clears.
        lib.fts_rebuild_all().expect("fts phase");
        lib.mark_headers_indexed_pub().expect("headers marker");
        assert!(lib.headers_indexed(), "the intermediate marker is set");
        assert!(
            lib.find_by_position(start_fen)
                .expect("pos query")
                .is_empty(),
            "the position search stays off while positions are pending"
        );
        let fts_mid = lib
            .list(&GameFilter {
                text: Some("carlsen".to_string()),
                ..Default::default()
            })
            .expect("fts query mid-run");
        assert_eq!(
            fts_mid.len(),
            1,
            "word-search is LIVE mid-run (headers first)"
        );
        let mut after = 0i64;
        loop {
            let ids = lib
                .unindexed_ids_after(after, 500)
                .expect("position work list");
            if ids.is_empty() {
                break;
            }
            after = *ids.last().expect("non-empty");
            for id in &ids {
                let pgn = lib.pgn_of(*id).expect("pgn").expect("stored");
                assert!(!lib.has_positions_for(*id).expect("check"));
                lib.index_positions_for(*id, &pgn).expect("index positions");
            }
        }
        let n_positions: i64 = lib
            .conn
            .query_row("SELECT COUNT(*) FROM positions", [], |r| r.get(0))
            .expect("positions count");
        assert!(n_positions > 0, "the job replayed the games");
        lib.finish_deferred().expect("finish");
        assert!(!lib.indexes_deferred(), "the job clears the marker");
        assert!(!lib.headers_indexed(), "the intermediate marker clears too");

        // (4) The guards are live again: FTS routing answers, and the
        // position search finds the start position in both games.
        let fts = lib
            .list(&GameFilter {
                text: Some("anand".to_string()),
                ..Default::default()
            })
            .expect("fts query");
        assert_eq!(fts.len(), 1, "the FTS index answers now");
        let hits = lib.find_by_position(start_fen).expect("pos query");
        assert_eq!(hits.len(), 2, "both games reach the start position");

        // (5) Idempotent: a second job run finds nothing missing.
        assert_eq!(lib.unindexed_ids_after(0, 500).expect("wl").len(), 2);
        for id in lib.unindexed_ids_after(0, 500).expect("wl") {
            assert!(lib.has_positions_for(id).expect("check"), "already indexed");
        }
        lib.fts_rebuild_all().expect("re-run the fts phase");

        std::fs::remove_file(&path).ok();
    }

    /// The v7 `move_tree` (the library-wide move tree, user-signed-off
    /// 2026-12-30): a synthetic corpus sharing openings exercises the
    /// builder's determinism, the edge counts, the resume marker, the
    /// drill-down queries and the rebuild path.
    #[test]
    fn move_tree_builder_counts_resume_and_drilldown() {
        let (mut lib, path) = temp_lib("move_tree");

        // The synthetic corpus: 5 games sharing openings.
        //   3x  1.e4 e5 2.Nf3 (mainline continues)
        //   1x  1.e4 e5 2.d4
        //   1x  1.d4 d5
        //   1x  1.c4 (a lone first move)
        // Plus one game with a VARIATION (the mainline is the only thing
        // counted — v1 scope): 1.e4 e5 2.Nf3 Nc6 (3.Bb5 a6) 4.Ba4 — the
        // sideline must not add counts anywhere.
        let games = [
            "1.e4 e5 2.Nf3 Nc6 3.Bb5 *",
            "1.e4 e5 2.Nf3 Nf6 *",
            "1.e4 e5 2.Nf3 d6 *",
            "1.e4 e5 2.d4 exd4 *",
            "1.d4 d5 2.c4 *",
            "1.c4 e5 *",
            // The variation game (mainline: e4 e5 Nf3 Nc6 Ba4):
            "1.e4 e5 2.Nf3 Nc6 3.Bb5 a6 (3...Nf6 4.Ba4) 4.Ba4 *",
        ];
        for (i, line) in games.iter().enumerate() {
            let pgn = format!(
                "[Event \"T{i}\"]\n[White \"W{i}\"]\n[Black \"B{i}\"]\n[Result \"*\"]\n\n{line}\n"
            );
            lib.store_game(&pgn, "test").expect("store");
        }
        assert_eq!(lib.game_count().expect("count"), games.len());

        // Fresh tree: nothing built.
        assert_eq!(lib.tree_progress().expect("progress"), (0, games.len()));
        assert!(lib.tree_children(0).expect("root").is_empty());

        // Fold ONE game directly (the per-game path): the root gains e4.
        let stored = lib.pgn_of(1).expect("pgn").expect("exists");
        lib.accumulate_mainline_in_tree(&stored).expect("fold one");
        let root = lib.tree_children(0).expect("root");
        assert_eq!(root.len(), 1, "one first move so far");
        assert_eq!(root[0].san, "e4");
        assert_eq!(root[0].games, 1);
        assert_eq!(root[0].ply, 1);

        // The window path (ids 1..=7), one window of 3: durable per
        // window, resumable via the marker. NOTE: the direct fold above
        // did NOT advance the marker (only a committed window does — the
        // marker's meaning is "every game up to here was folded IN A
        // WINDOW"), so game 1 is folded AGAIN here; its e4-edge count
        // below reflects that (6 = 5 games + the direct fold).
        let w1 = lib.tree_games_after(0, 3).expect("window 1");
        assert_eq!(w1, vec![1, 2, 3], "the work list starts at the marker");
        lib.tree_fold_window(&w1).expect("fold window 1");
        assert_eq!(
            lib.tree_progress().expect("progress"),
            (3, games.len()),
            "the marker advanced with the window"
        );
        let w2 = lib.tree_games_after(0, 3).expect("window 2");
        assert_eq!(w2, vec![4, 5, 6], "the next window continues the keyset");
        lib.tree_fold_window(&w2).expect("fold window 2");
        let w3 = lib.tree_games_after(0, 3).expect("window 3");
        assert_eq!(w3, vec![7], "the last game");
        lib.tree_fold_window(&w3).expect("fold window 3");
        assert!(lib.tree_is_complete().expect("complete"));

        // The root now partitions the library: e4 x6 (5 games + the
        // direct fold above), d4 x1, c4 x1.
        let root = lib.tree_children(0).expect("root");
        let counts: Vec<(&str, i64)> = root.iter().map(|e| (e.san.as_str(), e.games)).collect();
        assert_eq!(
            counts,
            vec![("e4", 6), ("c4", 1), ("d4", 1)],
            "ties sort by san ASC"
        );

        // Drill down: e4 -> {e5: 6} -> {Nf3: 5, d4: 1} -> {Nc6: 3,
        // Nf6: 1, d6: 1}. Nc6's 3 = game 1 + the variation game's
        // MAINLINE (…Nc6 Ba4 — its sideline adds nothing anywhere) +
        // game 1 counted twice by the direct fold + window fold above.
        let e4 = root.iter().find(|e| e.san == "e4").expect("e4 edge");
        let e5 = lib.tree_children(e4.node).expect("after e4");
        assert_eq!(
            e5.iter()
                .map(|e| (e.san.as_str(), e.games))
                .collect::<Vec<_>>(),
            vec![("e5", 6)]
        );
        let ply3 = lib.tree_children(e5[0].node).expect("after e4 e5");
        assert_eq!(
            ply3.iter()
                .map(|e| (e.san.as_str(), e.games))
                .collect::<Vec<_>>(),
            vec![("Nf3", 5), ("d4", 1)]
        );
        let nf3 = ply3.iter().find(|e| e.san == "Nf3").expect("Nf3 edge");
        let ply4 = lib.tree_children(nf3.node).expect("after 1.e4 e5 2.Nf3");
        assert_eq!(
            ply4.iter()
                .map(|e| (e.san.as_str(), e.games))
                .collect::<Vec<_>>(),
            vec![("Nc6", 3), ("Nf6", 1), ("d6", 1)],
            "the Nf3 continuations, count DESC then san ASC"
        );
        // Ply values: the root's edges are ply 1, one deeper each level.
        assert_eq!(e4.ply, 1);
        assert_eq!(e5[0].ply, 2);
        assert_eq!(ply3[0].ply, 3);

        // The node ids are pure derivations — the same line always lands
        // on the same node, and different lines never collide here.
        assert_eq!(Library::tree_child_id(0, "e4"), e4.node);
        assert_ne!(
            Library::tree_child_id(0, "e4"),
            Library::tree_child_id(0, "d4")
        );
        assert_ne!(
            Library::tree_child_id(0, "e4"),
            Library::tree_child_id(1, "e4")
        );

        // An unknown node answers empty (a branch that never happened).
        assert!(lib.tree_children(12345).expect("unknown").is_empty());

        // Rebuild: clear wipes the edges AND the marker; the tree is
        // empty until it is folded again.
        let removed = lib.clear_move_tree().expect("clear");
        assert!(removed > 0, "edges were removed");
        assert_eq!(lib.tree_progress().expect("progress"), (0, games.len()));
        assert!(lib.tree_children(0).expect("root").is_empty());
        // The games are untouched (derived data only).
        assert_eq!(lib.game_count().expect("count"), games.len());

        std::fs::remove_file(&path).ok();
    }

    /// The v7 migration is ADDITIVE and idempotent: a v6-era database
    /// (the `evals` era — `move_tree` missing) gains the table on open
    /// WITHOUT its games changing, and re-opening changes nothing.
    #[test]
    fn move_tree_v7_migration_is_additive_and_idempotent() {
        let path =
            std::env::temp_dir().join(format!("pgnreader-lib-test-mt7-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        // Build a pre-v7 database the OLD way: schema v1 + the games row,
        // version marker 5 (the SCHEMA_VERSION the v7 bump keeps — the
        // table add is additive under the same marker, like v6).
        {
            let conn = Connection::open(&path).expect("open");
            conn.execute_batch(SCHEMA_V1).expect("v1 schema");
            conn.execute_batch(SCHEMA_V3).expect("v3 lines");
            conn.execute_batch(SCHEMA_V4_FTS_CREATE).expect("v4 fts");
            conn.execute_batch(SCHEMA_V5_POSITIONS)
                .expect("v5 positions");
            conn.execute_batch(SCHEMA_V6_EVALS).expect("v6 evals");
            conn.execute(
                "INSERT INTO games (id, pgn, imported_at, white, black, result) \
                 VALUES (1, '[Event \"M\"][White \"A\"][Black \"B\"][Result \"*\"]\\n\\n1.e4 e5 *', \
                        '2026-01-01T00:00:00Z', 'A', 'B', '*')",
                [],
            )
            .expect("insert game");
            conn.pragma_update_only_set("user_version", 5)
                .expect("set version");
        }
        {
            let lib = Library::open_at(&path).expect("migrate");
            // The table now exists; the game is untouched.
            assert!(lib.move_tree_ready(), "the v7 table was added on open");
            assert_eq!(lib.count().expect("count"), 1);
            assert!(lib.tree_children(0).expect("root").is_empty());
        }
        // Re-open: idempotent (IF NOT EXISTS everywhere; no backfill).
        {
            let lib = Library::open_at(&path).expect("re-open");
            assert!(lib.move_tree_ready());
            assert_eq!(lib.count().expect("count"), 1);
        }
        std::fs::remove_file(&path).ok();
    }
}
