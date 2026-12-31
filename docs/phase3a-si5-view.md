# Phase 3a — the SI5 library view (DESIGN, no code yet)

Status: **DESIGN ONLY** — recorded 2026-12-31 per the user's sign-off
("hybrid, sign off on 3a ... design-first, no code yet"). This doc is
reviewed BEFORE any implementation. The sign-off itself is in
handoff.md.

## 1. The model: HYBRID (signed off)

- **SI5 = the corpus.** The 13.5M-game Lumbras store
  (`~/chess-data/si5-mega/lumbras_mega`) becomes browsable/searchable in
  the app. SI5 is a READ-optimized store: the index record carries
  everything a list row needs; the blob carries one game.
- **SQLite = the user's library.** Their games, annotations, trainer
  lines, move tree, deep evals, saved branches — ALL unchanged.
  library.db stays untouched (the standing rule).
- **Nothing that works today breaks.** The existing library view, the
  import/index split, the trainer, the tree, the eval farm, position
  search and deep search all keep running on SQLite exactly as they are.
- SI5-replaces-SQLite is NOT approved — a later decision to make AFTER
  this view proves itself.

## 2. What 3a delivers (scope)

1. **"📚 Open SI5 library…"** — a store picker (a stem path), remembered
   in prefs (`si5_library_path=`), opening a SECOND library view beside
   the existing one. "Open…" on PGN files stays untouched (requirement 1).
2. **Browsing** — the index IS the pagination structure: entry `n` lives
   at byte `n*56` (O(1) random access). Only the visible rows are decoded.
3. **Filters** — result, date range, ECO prefix, has-comments /
   has-variations (all in the index record, no blob reads) +
   player/event/site/round search (the namebase resolves names to ids,
   then an index scan — seconds, no chess replay, with a progress bar).
4. **Click a game → it loads on the board** — an adapter from
   `DecodedGame` to the app's board model (variations + navigation
   included; the reader is proven at ~100k games/s).
5. **"Add to library…" imports into SI5** (requirement 2) — the resumable
   import driver already exists and is MEGA-proven; 3a wraps it in a
   progress window.
6. **Export** — selected games as PGN; "send to my library" via the
   existing SQLite import.

Deferred to 3b/3c (design recorded before code): word search over the
corpus, position search = replay.

## 3. Architecture

### 3.1 New module: `src/si5_library.rs`

A thin, read-mostly facade over `si5::Si5Reader` — the SI5 analogue of
`library.rs`'s query surface, so `app.rs` talks to ONE shape per backend.
It owns NO persistent state; the `Si5Reader` (three seekable file
handles) is held by the App.

Public surface (sketch — the exact names settle during implementation):

```
struct Si5Store { reader: Si5Reader, n: u64 }

impl Si5Store {
    fn open(stem: &str) -> Result<Self, String>;
    fn count(&self) -> u64;

    // The list row — the SI5 analogue of library::GameRow.
    fn row(&mut self, n: u64) -> Result<Si5Row, String>;

    // A page of rows for the visible window (decode only these).
    fn page(&mut self, offset: u64, limit: usize) -> Vec<Si5Row>;

    // Filters that need NO blob reads (all index-record fields).
    fn filter_count(&mut self, f: &Si5Filter) -> u64;       // scan the index
    fn page_filtered(&mut self, f: &Si5Filter, offset: u64, limit: usize)
        -> Vec<Si5Row>;

    // Name search: the namebase resolves the query to ids, then an
    // index scan matches those ids. Returns matching indices (bounded).
    fn find_by_name(&mut self, field: NameField, query: &str, limit: u64)
        -> Vec<u64>;

    // Load ONE game for the board (the full decode).
    fn read_game(&mut self, n: u64) -> Result<DecodedGame, String>;
}

struct Si5Row {
    index: u64,          // the game's index (the stable handle)
    white: String, black: String,
    result: String,      // "1-0" / "0-1" / "1/2-1/2" / "*"
    event: String, site: String, round: String,
    date: Option<String>,// "YYYY.MM.DD" (partial dates possible)
    eco: Option<String>,
    half_moves: u16,     // the ply count (for the row's move count)
    has_comments: bool, has_variations: bool,
}

struct Si5Filter {
    result: Option<u8>,
    date_from: Option<u32>, date_to: Option<u32>,   // packed date
    eco_prefix: Option<String>,
    has_comments: Option<bool>,
    has_variations: Option<bool>,
}

enum NameField { Player, Event, Site, Round }
```

### 3.2 The board adapter: `DecodedGame` → the app's board model

The board is built from a `PgnGame` (`BoardState::from_game`). The SI5
decode yields a `DecodedGame` (tags + a move-tree ARENA + a mainline
chain). The adapter converts a `DecodedGame` into a `PgnGame`:

- **Tags** → `PgnGame.tags` (the six standard + the extra tags the blob
  carries — WhiteElo/BlackElo/ECO/etc. are already reconstructed by the
  reader).
- **The move tree** → `PgnGame.movetext` (the mainline SANs in order) +
  the variations (the arena's branch structure, walked from the root).
  The reader already exposes `mainline_sans()` and the arena; the
  adapter walks the arena once and emits the PGN shape `board.rs`
  expects.
- **Start FEN / 960** → `PgnGame`'s FEN tag + the chess960 flag (the
  reader carries both).

This keeps `board.rs` UNCHANGED — the SI5 game becomes an ordinary
`PgnGame` and every existing board feature (navigation, sidelines,
tutor, analysis) works on it for free. **This is the linchpin of 3a:
one adapter, zero board changes.**

Risk recorded: the arena → PGN-variation mapping must reproduce the
reader's own mainline/variation semantics exactly (the
`DecodedGame::mainline` chain exists precisely because the first-child
heuristic clobbers the mainline on games WITH variations). The adapter
MUST walk the recorded mainline chain, not `children.first()`. A
round-trip test (SI5 game → adapter → board → the board's own FEN
sequence == the reader's decoded SANs) pins it.

### 3.3 The App integration (`app.rs`)

- New fields `si5_store: Option<Si5Store>` + `si5_rows: Vec<Si5Row>` +
  the same window/filter state shape the SQLite view uses
  (`si5_rows_offset`, `si5_filter`, `si5_rows_built_from`).
- **"📚 Open SI5 library…"** in the 📂 File menu → a stem picker →
  `Si5Store::open` → the rows load → the view renders. The stem is
  persisted (`si5_library_path=`) and reopened on launch if present.
- The SI5 view is a SEPARATE panel/section beside the existing library
  panel (the hybrid: both visible, each with its own rows + filters).
  The existing SQLite library view is untouched.
- `[` / `]` walk the SI5 filtered set (the same absolute-rank pattern
  the SQLite view uses — `si5_rows_offset` clamped to the filtered count).
- Clicking an SI5 row → the adapter → the board loads the game.

### 3.4 The import entry ("Add to library…" → SI5)

The resumable import driver (`si5_import::import_pgn_to_si5`) already
exists, is MEGA-proven (13.5M games in 6 minutes), and is resumable via
the sidecar + the append-only hashes file. 3a wraps it:

- A progress window (the import/index job pattern — own thread, own
  channel, the frame loop polls; `import_pgn_to_si5` already takes a
  `progress: Option<Sender<(usize, usize)>>`).
- The target stem is the opened SI5 store's stem (append) OR a new stem
  (the picker offers both: "add to the open SI5 library" / "create a new
  SI5 library").
- The corrupt-game skips (the `e021c7d` discipline) are counted + shown
  in the window's summary; the run is resumable if interrupted.
- NO config is touched by the driver itself (the stem is the argument) —
  the isolated discipline holds.

### 3.5 Export

- **Selected games as PGN**: decode the selected indices, reconstruct
  each game's PGN text from the `DecodedGame` (a `DecodedGame → PGN`
  serializer — the inverse of the adapter; small, self-contained).
- **"Send to my library"**: the selected games' PGN goes through the
  EXISTING SQLite import (`Library::import_file` / the streaming path) —
  dedup by content hash already handles re-imports.

## 4. What 3a does NOT touch (the guarantees)

- `library.rs` (SQLite) — unchanged. library.db — untouched.
- `board.rs` — unchanged (the adapter feeds it ordinary `PgnGame`s).
- The trainer / move tree / eval farm / position search / deep search —
  unchanged (all SQLite-backed).
- "Open…" on PGN files — unchanged (requirement 1).
- The SI5 reader/writer encoding — unchanged (3a is a CONSUMER of the
  proven reader/writer, not a change to them).

## 5. Tests (the plan)

- **The adapter round-trip** (the linchpin): a SI5 game (with
  variations) → adapter → `PgnGame` → `BoardState::from_game` → the
  board's FEN sequence == the reader's decoded mainline SANs; the
  variation structure survives. Uses the first-51 fixture + a variation
  game from the corpus.
- **`Si5Store::page` / `filter_count` / `page_filtered`**: the index
  count, a page's rows match direct `entry(n)` decodes, a filter's count
  matches a manual scan (small fixture).
- **`find_by_name`**: a known player/event resolves to the right indices
  (small fixture).
- **The import window**: the driver's progress channel wires without
  deadlocking (the existing `driver_progress_channel_is_wired` pattern);
  a corrupt game is skipped + counted (the `e021c7d` pattern).
- **Export round-trip**: a decoded game → PGN → re-parse == the original
  SANs.
- Skip-if-missing for anything needing the real corpus store.

## 6. Open questions (for the review, BEFORE code)

1. **The SI5 view's placement**: a separate panel beside the library, or
   a mode toggle (Library / SI5 corpus)? The hybrid reads as "both
   visible" — but 13.5M rows of UI needs care. Leaning: a separate
   collapsible section, its own filter row, the same row rendering.
2. **The name-search bound**: an index scan over 13.5M records is
   ~755 MB sequential (seconds). Cap the result list (e.g. 5,000 matches
   + "refine your search"), or page through all of them? Leaning: cap +
   a count, page through on demand.
3. **The date filter's granularity**: the index packs dates as
   year<<9|month<<5|day with PARTIAL dates legal. Filter on the full
   packed value (exact day) or expose year/month? Leaning: year + month
   bounds (the corpus is mostly full dates).
4. **Export's PGN fidelity**: the reconstructed PGN normalizes some
   things (the reader's SAN reconstruction, tag order). "Byte-faithful
   to the source PGN" is NOT achievable from SI5 (the source PGN is gone
   after import); "semantically equivalent" IS. Recorded as the
   expectation, not a bug.

## 7. Effort estimate

- `si5_library.rs` (the facade + filters + name search): ~1 session.
- The board adapter (`DecodedGame → PgnGame`) + its round-trip test:
  ~1 session (the linchpin — the variation mapping is the careful part).
- The App integration (the picker, the view, the window state, `[`/`]`):
  ~1-2 sessions.
- The import window + export: ~1 session.
- Total: ~4-5 sessions, each its own commit series + gates + soak, per
  the standing discipline.

## 8. Deferred to 3b/3c (recorded, NOT built)

- **Word search over the corpus** (comments, openings): the hard one. A
  full decode is ~134 s per query at corpus scale — too slow for
  interactive search. The likely answer is a PERSISTED inverted index
  (build once over the corpus, query in milliseconds). Design + measure
  in 3b before code.
- **Position search = replay** (the SCID model): a full-corpus FEN scan
  is ~2-4 min per query. Options: accept it with a progress bar, scope
  to filtered subsets (the 3a filters make this natural), or a persisted
  incremental position index. Measure + decide in 3b.
