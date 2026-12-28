# Game library design — APPROVED, phase 1 LANDED (2026-12-28)

Status: APPROVED and phase 1 IMPLEMENTED in `36cd383`. User decisions
(2026-12-28): `rusqlite` (bundled) + `sha2` dependencies signed off;
library stays OPT-IN (not the default panel source); import is MANUAL via
"Add to library…" only (no auto-import from `Open…`). Phases 2–4 below are
still the plan, not yet built.

## Goal and non-goals

**Goal:** a persistent game library that survives sessions, is searchable,
and grows naturally to "my games" (played/annotated). PGN stays the source
of truth: the library is a *container + index* over PGN, never a replacement
movetext format.

**Non-goals (deliberately excluded):**
- A custom binary/compressed movetext format — zero interop, rewrites the
  parser and all 67 tests, buys nothing over PGN-in-SQLite.
- Lichess/ChessBase sync — future work, the schema doesn't preclude it.
- Opening-book / repertoire features — separate future work.

## Architecture in one paragraph

SQLite (bundled, via `rusqlite`) at
`~/Library/Application Support/pgnreader/library.db` (same directory as the
config file; `PGNREADER_CONFIG`'s parent dir wins if overridden, keeping the
test-isolation pattern). One row per game: parsed header tags as indexed
columns, the **original PGN text (tags + movetext, byte-faithful)** as the
payload, and cheap derived columns (move count, first FEN) so the games
panel renders without re-parsing. `Open…` keeps working exactly as today;
a new "Add to library…" action imports files. The parser
(`src/pgn.rs`) is untouched — import parses to `PgnGame`, extracts headers,
stores the original text; export is a straight SELECT.

## Schema

```sql
PRAGMA user_version = 1;  -- migration marker

CREATE TABLE games (
    id          INTEGER PRIMARY KEY,

    -- provenance (PGN stays the source of truth)
    pgn         TEXT NOT NULL,          -- ORIGINAL game text, byte-faithful
    source_file TEXT,                   -- where it was imported from (NULL for free play)
    imported_at TEXT NOT NULL,          -- RFC3339, for "recently added" ordering
    source      TEXT NOT NULL DEFAULT 'import',  -- 'import' | 'play' | 'annotate'

    -- parsed headers: the tags the UI actually filters/sorts on, as columns
    event       TEXT,
    site        TEXT,
    round       TEXT,
    "date"      TEXT,                   -- raw tag value ("2026.09.??"); sorting uses date_sort
    date_sort   TEXT,                   -- normalized "YYYY-MM-DD" when parseable, else NULL
    white       TEXT NOT NULL DEFAULT '?',
    white_elo   INTEGER,
    black       TEXT NOT NULL DEFAULT '?',
    black_elo   INTEGER,
    result      TEXT,                   -- "1-0" | "0-1" | "1/2-1/2" | "*" (raw tag)
    "time_control" TEXT,
    "utc_date"  TEXT,
    ec0         TEXT,                   -- ECO code, e.g. "D41"
    ec0_url     TEXT,
    opening     TEXT,                   -- [Opening] / [ECOUrl]-derived name when present

    -- cheap derived data: the games panel lists hundreds of games; these
    -- make list rendering O(1) per row without parsing movetext
    move_count  INTEGER,                -- plies of the MAINLINE (variations excluded)
    start_fen   TEXT,                   -- [FEN] tag or the standard start position

    -- dedup: same file + same game order should not double-import
    content_sha TEXT                    -- sha256 of `pgn`; UNIQUE-with-source_file
);

-- the search/sort indexes
CREATE INDEX idx_games_white  ON games(white);
CREATE INDEX idx_games_black  ON games(black);
CREATE INDEX idx_games_result ON games(result);
CREATE INDEX idx_games_date   ON games(date_sort);
CREATE INDEX idx_games_eco    ON ec0;
CREATE INDEX idx_games_event  ON games(event);

-- FTS over the human text (optional at v1; add in v2 if list search needs it)
-- CREATE VIRTUAL TABLE games_fts USING fts5(event, white, black, opening,
--     content=games, content_rowid=id);
```

Schema notes:

- **`pgn` stores the full original game text including the tag section**,
  not just the movetext. Round-trip guarantee: export = SELECT pgn, and the
  exported file reparses to an identical `PgnGame`. Header columns are a
  *derived index*, never authoritative — if a column and the PGN disagree
  (hand-edited DB), the PGN wins and the column is rebuilt.
- **Dedup** is `(source_file, content_sha)` — importing the same course file
  twice is a no-op with a count ("166 games, 0 new"). Free-play games get
  `source_file = NULL` and dedup on `content_sha` alone (a UNIQUE index can
 't span NULLs, so free-play dedup is checked in code, not the DB).
- **Reserved words** (`date`, `time_control`) are quoted; `ec0` avoids
  colliding with nothing but reads clearly next to `eco_url`-style columns.
- **No movetext parsing at query time, ever.** Search hits header columns +
  FTS; loading a game parses `pgn` once (same cost as today's Open…).

## `src/library.rs` layout

```rust
//! Persistent game library: SQLite container over PGN games.

pub struct Library { conn: Connection }

impl Library {
    pub fn open_default() -> Result<Library, String>;   // config-dir/library.db
    pub fn open_at(path: &Path) -> Result<Library, String>;  // tests inject

    // -- write path --------------------------------------------------
    /// Import every game of one PGN file. Returns (imported, skipped_dup).
    /// Parses via crate::pgn::parse, stores original text + header columns.
    pub fn import_file(&mut self, path: &Path) -> Result<(usize, usize), String>;

    /// Store one game (free play / annotations). `source` = "play"|"annotate".
    pub fn store_game(&mut self, pgn_text: &str, source: &str) -> Result<i64, String>;

    // -- read path ---------------------------------------------------
    /// One row for the games panel: id + display fields, NO movetext.
    pub fn list(&self, filter: &GameFilter) -> Result<Vec<GameRow>, String>;

    /// Full game by id: parses `pgn` -> PgnGame. The only parse-on-read.
    pub fn load_game(&self, id: i64) -> Result<PgnGame, String>;

    /// Export one game's original text (byte-faithful).
    pub fn export_pgn(&self, id: i64) -> Result<String, String>;

    pub fn count(&self) -> usize;
}

/// Search/sort criteria for `list` — all optional, ANDed. v1 keeps this
/// small; the games-panel filter bar grows into it.
#[derive(Default)]
pub struct GameFilter {
    pub text: Option<String>,     // substring on white/black/event (v1: LIKE)
    pub result: Option<String>,   // "1-0" | "0-1" | "1/2-1/2" | "*"
    pub eco: Option<String>,      // prefix match, e.g. "D4"
    pub date_from: Option<String>,// date_sort >= (normalized)
    pub date_to: Option<String>,
}

/// One games-panel row (cheap: no movetext).
pub struct GameRow {
    pub id: i64,
    pub white: String, pub black: String,
    pub result: String, pub event: String,
    pub date_sort: Option<String>, pub ec0: Option<String>,
    pub move_count: i64,
}
```

Module boundaries:

- `library.rs` owns SQL only. It calls `crate::pgn::parse` for import
  validation and `load_game`; nothing else in the app touches SQL.
- Header extraction lives in `library.rs` as a small `fn header_columns(
  game: &PgnGame, source_file: &str) -> GameRecord` — deliberately NOT in
  `pgn.rs`, so the parser stays dependency-free and PGN-shape-only.
- `date_sort` normalization (handling `????.??.??`, `2026.09.??`) is a pure
  function with unit tests, in `library.rs`.
- No new types leak into `board.rs` / `tree.rs` / `sound.rs` — the board
  still consumes `PgnGame` exactly as today.

## Migration path for the games panel (`src/app.rs`)

The panel's contract today: `App.games: Vec<PgnGame>` + `game_index`, with
`[`/`]` cycling, click-to-select, and the width guard. The library slots
in **behind** that contract — `App` gains `library: Option<Library>` and a
`Vec<GameRow>` for the panel; `PgnGame` loading happens on selection.

Phased, each phase independently shippable and green:

1. **Phase 1 — library exists, panel unchanged (lowest risk).**
   `Library::open_default` at startup (lazy: only on first import/store, so
   a user who never touches the library never creates the file). "Add to
   library…" menu action imports the current file(s) with dedup. A hidden
   `--library-selftest` flag round-trips a fixture game (store → list →
   load → export → reparse-equals) for CI. **No UI behavior changes; all
   existing tests must pass untouched.**
2. **Phase 2 — "Library" source in the games panel.**
   The panel gains a source switch: *Current file* (today's behavior,
   default) vs *Library*. Library mode lists `GameRow`s (lazy-loaded, no
   movetext), selection loads via `load_game(id)` into the existing
   `games`/`game_index` machinery — the board, tree, and move list need
   zero changes because they only ever see `PgnGame`. Export button on the
   selected row.
3. **Phase 3 — filter bar (the "search" ask).**
   A text input above the library list driving `GameFilter` (debounced;
   SQLite LIKE on v1, FTS5 only if it measurably lags on 10k+ games).
   Result/ECO/date filters as small combos. This is where search becomes
   visible; phases 1–2 deliver storage without it.
4. **Phase 4 (optional) — free play lands in the library.**
   When a user plays against the engine and the game ends, offer to store
   it (`source='play'`). Small, but touches the engine-finish path in
   `app.rs`; deliberately last.

Guards that must not break (same list as the layout guards):
`cap_headroom_guard`, `side_panel_collapsed_by_default`,
`games_panel_width_is_pulled_back_when_window_shrinks`,
plus the new library round-trip test. New prefs (if any) follow the
`Prefs` round-trip pattern; the library path itself should honor
`PGNREADER_CONFIG`'s parent dir so tests never touch the real DB
(same isolation discipline as `docs/pgnreader-config-isolation.md`).

## Dependencies and costs

- **`rusqlite` with the `bundled` feature** — the one new crate, needs
  sign-off. Bundled = compiles SQLite from source, zero runtime/system deps,
  ~2–4 MB larger binary, ~20–40 s longer cold builds. `bundled` is REQUIRED
  (system SQLite varies across macOS/Linux and breaks `cargo test` on CI's
  fresh runners otherwise).
- No async: all DB access is synchronous on the UI thread. Libraries of
  thousands of games are fine (list queries are indexed, single-digit ms);
  if a 100k-game library ever shows jank, the fix is a worker thread +
  channel, not a schema change.
- Test strategy: every test uses `Library::open_at(temp_path)` — the real
  DB is never touched by `cargo test` (memory DBs won't work for the
  round-trip test's re-open step; temp files match the existing
  `test_app` isolation pattern).

## User decisions (RESOLVED 2026-12-28)

1. `rusqlite` (bundled) — **APPROVED** (plus `sha2` for dedup hashes; both
   noted in Cargo.toml).
2. Default panel source — **OPT-IN**; the library does not become the
   default games-panel source. Revisit after phase 3 if desired.
3. `Open…` auto-import — **NO**; strictly manual via "Add to library…".

## Phase 1 as landed (`36cd383`)

`src/library.rs` (schema v1, import/dedup/store/list/load/export, 7 tests
incl. a skip-if-missing 166-game course-file scale check), the
"Add to library…" toolbar action (lazy library open — the file is never
created until first import), and a `--selftest` round-trip for CI. No
games-panel behavior changed. Deviations from this draft: `sha2` added for
dedup (not in the original dep list); FTS5 still deferred to v2 as planned.
Verified on the user's real library 2026-12-28: 166 rows imported from the
course file, re-import dedups.

## Phase 2 as landed (`1dd6c92`)

The games panel's **File / Library source switch** (right-aligned small
buttons in the panel header). File stays the DEFAULT (opt-in library, per
the decision) and the source is SESSION-ONLY — a test asserts it never
appears in the persisted config.

Implementation notes worth keeping:
- `App` carries `library_path`, resolved ONCE at startup next to
  `config_path`. The App therefore never calls `Library::open_default()`
  per operation, so tests inject their own library path and never touch
  `PGNREADER_CONFIG` — the same resolve-once discipline as the config
  isolation work. `library::default_library_path` is `pub(crate)` for that
  single read; `library.rs` has no behavior change.
- Selection in Library mode loads the row's stored PGN into `App.games` as
  a single-element vec, so board / tree / move list / sound needed ZERO
  changes (the design's promise, kept).
- `library_selected_row` tracks the row because `game_index` stays 0 there
  (`games` holds one game); `[` / `]` navigate the active source.
- The row loop is unified over a `PanelRow` struct so both modes share one
  rendering path.
- Test: `games_panel_source_switch_lists_and_loads_library_games`.
- Visual check (button placement/legibility at the user's panel width) was
  PENDING at commit time.

## Phase 3 as landed (`6dbd0e8`)

The Library-mode filter bar is a real SQL query; File mode keeps its
in-memory filter untouched.

- `games_panel` re-queries (`refresh_library_rows_filtered`) only when the
  TRIMMED text changes (`library_filter_applied` is the trigger); the text
  drives `GameFilter.text` — the pre-existing parameterized LIKE on
  white/black/event with escaped wildcards. `library_rows` now always means
  the DISPLAYED rows, so `[`/`]` walk the filtered set for free.
- Selection is durable by ROW ID (`library_selected_id`, highlight derived
  per frame): it survives filter edits and follows the same GAME. Mode
  switches keep the selection when the game is still listed.
- No schema change, no new index, no dependency change; `library.rs`
  untouched. Result/ECO/date filters remain SQL-ready but unexposed (v1 =
  text box only). FTS5 stays the v2 answer for >10k games.
- Test: `library_filter_queries_the_database`. Isolation lesson recorded:
  test temp DBs derive from the per-test config path, never the pid (a
  pid-derived path raced two library tests under the parallel suite).

## Phase 3.5 as landed (`1f19f6d`)

The Library-mode filter bar gains its remaining controls (user decisions:
ECO as a TEXT box — prefix semantics; controls in an extra row under the
filter box; Library mode only):

- **Result combo** (Any / 1-0 / 0-1 / ½-½ / Unfinished *) — display labels
  map to the stored PGN tokens ("½-½" -> "1/2-1/2").
- **ECO prefix box** and **date from/to** bounds (normalized input: both
  `YYYY-MM-DD` and the tag's dotted form work).
- **✕ clear-all** resets every control.
- `LibraryFilterState` (whole-state comparison against
  `library_rows_built_from`) is the re-query trigger — every control
  triggers it, an unchanged frame never hits the DB. Selection stays
  id-durable (phase 3), so the combos needed no selection code.

Two bugs the new tests caught (both fixed in the same commit):
1. the `result` column preferred the movetext's terminal token over the
   `[Result]` tag — the tag is now authoritative (INSERT-time only;
   existing rows untouched);
2. date bounds compared dashed user input against the column's dotted form
   and silently matched nothing — `normalize_date` accepts both separators.

**Schema v2 (additive only, user-reviewed before commit):** a nullable
`date_sort_iso` column (dashed, indexed, backfilled from `date_sort`) for
future display/sort use. No existing column or value is altered; the
migration is PRAGMA-guarded and idempotent, and
`v1_migration_is_additive_and_idempotent` proves a pre-existing row's PGN
and dotted `date_sort` survive it byte-identically. The column is currently
UNUSED by queries — wire a sort-by-date option to it or drop the migration
if it stays unused.

Tests: +3 (`library_filter_combos_narrow_the_query`,
`date_bound_query_normalizes_dashed_input`, `v1_migration_is_additive_and_
idempotent`). The user's real library was backed up to
`/tmp/pgnreader-library-backup-20261228.db` before the first v2 launch.

## Phase 3.6 — sort-by-date (commit `63878b9`; push pending visual check)

The `date_sort_iso` column is now WIRED (the earlier "unused column" note
is resolved): a **Recent / Oldest / By date** combo in the Library-mode
controls row. `ListOrder::ByDate` orders on the indexed v2 column with
undated games last and `id` breaking ties; the default stays `Recent`
(`ORDER BY id`), so every pre-existing caller and test is untouched.
By-date row labels lead with the date. Selection needed no new code —
`library_selected_id` is id-durable (phase 3), so the highlight follows
the game into its new position (asserted by the test).

Bug found by the new tests and fixed in the same commit: the v2 backfill
runs at OPEN, so games inserted into a fresh v2 database within one
session had NULL `date_sort_iso` until a reopen — `header_columns` now
derives the dashed form at INSERT time; the open-time backfill covers
pre-existing rows only.

Tests: +2 (`list_order_recent_oldest_bydate`,
`library_sort_by_date_reorders_and_keeps_selection`) — 81/81, both
configs, all gates green.

## Phase 4-lite — save the current game (commit `246f076`; pushed)

The cheap variant of "free play into library" (signed off by the user): a
💾 Save button in the games-panel header stores the CURRENT game — with
every branch played on the board — via `BoardState::to_pgn_game` (full tree
rebuild) + the new `src/serializer.rs::game_to_pgn` (content-inverse of the
parser). Unbranched single-game loads take a byte-faithful fast path (the
file's own text). Stores through `Library::store_game` — content dedup,
`source="branch"`.

Notable findings on the way (all fixed, all tested):
- A node's non-continuation children are variations of the NEXT mainline
  move — PGN files a group on the move it REPLACES and the board branches
  from that move's origin. The walk carries vars forward; the wrong
  attachment produces empty `()` groups or wrong-side moves that fail
  replay.
- The parser now reads a STANDALONE black number (`1... `) as announcing
  the next token's number/side (`pending_black_number`), so the spaced form
  round-trips as well as the glued `1...d4`.
- The preamble must be brace-delimited on output (an unbraced preamble
  parses as moves).

Phase 4 FULL (engine-play mode: New Game vs engine, game-over detection,
store-on-end offer) remains unscoped — needs its own design pass and
sign-off.