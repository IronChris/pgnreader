# Phase 3c — position search over the SI5 corpus (DESIGN + LANDED, 2026-12-31)

> **DESIGN-FIRST, THEN LANDED.** This document is the 3c design the 3a sign-off
> deferred (handoff.md + docs/phase3a-si5-view.md §8). Everything below is
> grounded in MEASUREMENTS taken this session (read-only probes over the
> MEGA store — the SI5 triple was never written; library.db untouched). The
> design was signed off ("all six leaning", recorded in handoff.md) and the
> commit series LANDED the same session — see **§ THE IMPLEMENTATION** at the
> bottom for what shipped. The measurements below are the record so the next
> session does not re-derive them.

## The problem

Position search over a 13.5M-game SI5 corpus. SI5 has NO position index (the
SCID model — Scid replays on demand). The 3a sign-off recorded three options;
this document measures them and proposes a shape.

## The measurements (2026-12-31, read-only, the MEGA store)

Method: a throwaway Rust probe (`/tmp/pos3c`, built against the repo's own
`si5.rs` reader via `include!` — no repo change) over
`~/chess-data/si5-mega/lumbras_mega` (13,478,791 games). The position-compare
core replays each game's MAINLINE with shakmaty and compares every position
against a query key (the Build-2 normalization: the FEN's first four fields —
placement, side, castling, ep; the halfmove/fullmove counters excluded).

### (a) The full-corpus replay rate — the cost of ONE unfiltered query

| stage | rate | note |
|---|---|---|
| decode only (`read_game`, no compare) | **~107,000 games/s** | the known baseline, re-confirmed (200k games, 1.9 s) |
| decode + mainline replay + position compare | **~42,000 games/s** | 1M games, 23.3 s; stable across runs |

- **One full-corpus position query ≈ 13,478,791 / 42,000 ≈ 321 s ≈ 5.4 min.**
  (The handoff's earlier "~2-4 min" estimate was optimistic; the measured
  number is ~5.4 min for a mainline-only exact-position query. The compare
  roughly halves the decode rate — the SAN re-parse + the position key are
  the added cost.)
- The corpus carries ~84 plies/game (83.5-85.4 measured); ~1.13 billion
  position compares per full query.
- Corrupt games (~0.05%, the MEGA scan's damage report) are skipped + counted,
  never fatal (the import driver's discipline).
- **Variations would multiply this** (the reference's `VarExactMatch` walks
  every branch); the measurement is mainline-only, the conservative cheap case.

### (b) The filtered-subset replay — the cost of a SCOPED query

The 3a filters select the replay set; a filtered subset is a fraction of the
corpus. Measured subset sizes + replay times (index scan + replay):

| filter | subset size | scan | replay | **total** |
|---|---|---|---|---|
| `result=1, eco=B9` | 102,889 (0.76%) | 0.34 s | 9.6 s | **~10 s** |
| `eco=B9` | 312,940 (2.32%) | 0.38 s | 13.0 s | **~13 s** |
| date 2010 | 424,138 (3.15%) | 0.32 s | 9.3 s | **~9.5 s** |
| `result=1, eco=B9, date 2010-2012` | 11,906 (0.09%) | 0.35 s | ~1.2 s | **~1.5 s** |

- A realistic filtered subset (thousands-to-hundreds-of-thousands of games)
  replays in **~1.5-13 s** — seconds, not minutes. The index scan itself is
  ~0.35 s at corpus scale (38-40M index records/s — the 56-byte record walk
  is trivial).
- The subset replay rate is LOWER than the unfiltered rate (10.7k-46k games/s
  vs 42k) — the SAN re-parse dominates when the query never matches early,
  and the subset's games are not prefetch-friendly. Still: seconds.
- **The name search (3a) already resolves a player to a subset** — a
  "position search within these games" is the natural composition: the name
  search gives the game indices, the replay scans only those.

### (c) The matsig / start-position pre-filter — the rejection rate + cost

The SCID reference (tkscid.cpp:7540) pre-filters every game against the query
BEFORE any blob read, using two pure index-record checks:

1. **The home-pawn signature (hpSig)** — the query's home-pawn bitmap vs the
   record's `homePawnData` change list (`hpSig_PossibleMatch`, matsig.cpp:97).
   Applies only to standard-start games.
2. **The final material signature (matsig_isReachable, matsig.cpp:56)** — the
   query's material must be reachable from the game's FINAL material (a game
   cannot end with less material than a position it passed through contains).

Measured over the whole corpus (the index-record pass is ~0.07 s — 190M
records/s, i.e. FREE next to any replay):

- **matsig-reachable check: 13,400,565 of 13,478,791 pass (99.42%)** — it
  rejects only 0.58% (games whose final material is poorer than the query's).
  **The matsig pre-filter is a WEAK filter for a mid-game query** — most
  corpus games end with material comparable to any mid-game position. It is
  cheap and never wrong, but it does NOT make the full scan fast.
- **The hpSig check is BROKEN in the current store** — see the finding below.
  With a working hpSig it would be a STRONG filter (a query whose home-pawn
  structure differs from a game's rejects that game at the first pawn move),
  but it cannot be trusted until the change-list encoding is fixed.

**FINDING (recorded, NOT fixed — it is a writer-side issue, out of 3c's
scope):** the SI5 index record's `homePawnData` change list does not decode
consistently. For game 0 (1.e4 c6 …, 6 home-pawn departures) the stored
change list is `b0 5f …` with `hp_count=2`; the reference's
`hpSig_PossibleMatch` reads `changeList[0]` as a HALF-BYTE count (0-16) and
the writer (`si5_writer.rs:1201`) stores `hp_changes.len()` — the BYTE count.
The two disagree, and the decoded change bits do not match the game's actual
pawn departures. The hpSig pre-filter is therefore UNUSABLE on the current
store until the writer's `homePawnData` encoding is reconciled with the
reference's (a separate, small fix — recorded here so 3c does not build on a
broken field). **The matsig check does NOT depend on this field and is
unaffected.**

### (d) The persisted position sidecar — the projected size

A sidecar (the 3b word-index discipline: derived, rebuildable, never in the
SI5 triple) mapping normalized FEN -> game indices + ply. Measured over a
102,889-game subset (the `result=1, eco=B9` set):

- **78.7 positions/game** (the mainline plies); **1.56 positions per distinct
  position** (the distinct/total ratio — openings repeat heavily).
- 5,201,642 distinct positions over 102,835 games.
- **Byte model** (the shapes the design would use):
  - compact sidecar (35 B position key + ~5 B delta-varint posting + ~41 B
    dictionary entry): **~2,466 B/game** for this subset.
  - + FEN strings (58 B) + sha256 (64 B) per distinct position (the Build-2
    library shape): **~8,634 B/game**.
- **Corpus projection at 13.5M games (LINEAR — an UPPER bound; the distinct
  count grows sub-linearly):**
  - compact only: **~33 GB**
  - with FENs + hashes: **~116 GB**
  - (the library's measured positions table: ~250 B/row -> ~330 GB at this
    scale — the sidecar is 3-10x leaner, but still tens-to-hundreds of GB.)
- **The build is a full replay pass** (~5.4 min at the measured rate, ONE
  time) — but the DISK cost is the real objection: 33-116 GB for a derived,
  rebuildable artifact, on a 186 GiB-free volume, for a feature (exact
  position search over the WHOLE corpus) the user may rarely run.

## The three options, with the numbers

### Option 1 — accept the full scan with a progress bar

The tree/index job pattern (own thread, channel, frame-loop poll,
`catch_unwind`, progress window); results stream in as the scan proceeds.

- **Cost: ~5.4 min per query, EVERY query** (measured). No disk, no build,
  no staleness — the simplest possible thing, always correct.
- The progress window makes the wait bearable; results stream in (the first
  hits appear within seconds for a common position).
- **This is the SCID model exactly** (Scid's own position search is a full
  replay with a progress bar — tkscid.cpp:7540's loop).

### Option 2 — scope to filtered subsets

The 3a filters (result / date bounds / ECO / has-comments / has-variations +
the namebase) select the replay set; a filtered subset is thousands of games
= seconds.

- **Cost: ~1.5-13 s per query** for a realistic subset (measured). The name
  search composes naturally (player -> game indices -> replay those).
- **The honest cost: the user must scope every query.** "Find this position
  in the whole corpus" is NOT option 2 — it is option 1. A position search
  with no filter is a full scan.
- This is the agent's recorded leaning from the 2026-12-30 disk measurement
  ("positions ON DEMAND per studied subset").

### Option 3 — a persisted incremental position index

A sidecar mapping normalized FEN -> game indices + ply. The build is a full
replay pass; queries are milliseconds.

- **Cost: ~33-116 GB of disk** (measured projection, upper bound) + a ~5.4
  min build + a staleness/rebuild story (the store can grow via import).
- **The disk record warns at corpus scale** (the 2026-12-30 measurement: at
  13.5M games with full position indexing NO SQLite storage tweak fit
  190 GiB comfortably). The sidecar is leaner than SQLite but still tens-to-
  hundreds of GB.
- **Deferred unless measurement shows subsets too slow** — and the
  measurement says subsets are FAST (seconds). Option 3 buys milliseconds
  at a cost of tens of GB + a build + staleness, for a query shape (whole-
  corpus exact position) the user may rarely run.

## The proposed shape — the hybrid (the agent's leaning, NOT decided)

**Default to option 2 (filtered-subset replay), with an explicit "scan
everything" (option 1) behind a progress window. Option 3 deferred.**

1. **The replay engine** (the core, shared by both modes): decode a game's
   mainline, replay it with shakmaty, compare every position against the
   query key (the Build-2 normalization). The compare core is ~40 lines over
   the existing reader; the position key is the 35-byte compact form (or the
   FEN's first four fields — the normalization rule is the one
   correctness-critical decision, and Build-2 already fixed it).
2. **The matsig pre-filter** (the cheap, never-wrong lever): before any blob
   read, reject games whose final material cannot reach the query's material
   (the reference's `matsig_isReachable`, measured 99.42% pass — weak, but
   free). **The hpSig pre-filter is NOT used** until the writer's
   `homePawnData` encoding is fixed (the finding above) — recorded so 3c
   does not build on a broken field.
3. **The filtered-subset path (the default):** the 3a filter row (or the
   name search) selects the game indices; the replay scans only those.
   Seconds. The results are 3a rows (the hit IS a game + a ply — clicking
   loads the game and jumps to the ply, exactly as Build 2's position search
   does for the SQLite library).
4. **The full-scan path (the explicit opt-in):** "scan everything" runs the
   replay over the whole corpus in the tree/index job pattern (own thread,
   channel, frame-loop poll, `catch_unwind`, the progress window). Results
   stream in. ~5.4 min, every query, with the progress bar making it
   bearable. The matsig pre-filter trims the ~0.58% it can.
5. **Option 3 (the persisted sidecar) is DEFERRED** — the measurements say
   subsets are fast and the whole-corpus scan is minutes; 33-116 GB of
   derived disk + a build + staleness is not justified until a real query
   shape demands milliseconds over the whole corpus. If it is ever built, it
   follows the 3b word-index discipline exactly (a sidecar next to the
   store, derived + rebuildable, never in the SI5 triple, stale-on-grow +
   rebuild prompt).

**Why the hybrid:** it gives the user the fast path (subsets, seconds) by
default and the complete path (whole corpus, minutes, progress bar) on
demand, with NO new persistent artifact and NO disk cost. The matsig
pre-filter is a free trim. The hpSig pre-filter is recorded as a future
lever blocked on the writer fix. Option 3 stays on the shelf, measured and
documented, for the day a whole-corpus millisecond query becomes a real need.

## The guarantees (unchanged from 3a/3b)

- The SI5 triple is READ-ONLY (the replay is a CONSUMER of the reader, like
  3a/3b; the sidecar — if ever built — is a separate derived file).
- library.db is UNTOUCHED.
- board.rs is UNTOUCHED (the hit loads via the existing board path — the
  3a board adapter; Build 2's SQLite position search stays as-is).
- The 3a/3b surfaces are UNTOUCHED (position search is ADDITIVE — a new mode
  beside the name/word search, reusing the 3a row rendering + board loading).
- The read-only fixture discipline holds (the MEGA store + the 51-game
  fixture are never written; the probe was a throwaway).

## The open questions (for the sign-off — the agent's leaning recorded)

1. **The default mode:** filtered-subset (the lean) vs full-scan vs a picker?
   **Leaning: filtered-subset by default, "scan everything" as an explicit
   opt-in with the progress window.**
2. **The query surface:** a mode toggle on the 3a filter box (like 3b's
   name<->word toggle) vs a dedicated "🔍 Position search…" window (like
   Build 2's)? **Leaning: a dedicated window** — a position query needs a FEN
   box + the "use current board position" pre-fill (Build 2's shape), which
   does not fit the filter box's single-line query.
3. **The pre-filter:** matsig only (the lean — robust, measured) vs matsig +
   hpSig (blocked on the writer fix)? **Leaning: matsig only for v1; the
   hpSig fix is a separate, recorded follow-up.**
4. **Variations:** mainline-only (the lean — the measured case) vs also
   searching variations (the reference's `VarExactMatch`, ~multiples the
   cost)? **Leaning: mainline-only for v1; variations recorded as v2** (the
   corpus is 99.6% variation-free — only 54,189 of 13.5M games carry any).
5. **The sidecar (option 3):** deferred (the lean) vs built now?
   **Leaning: DEFERRED** — the measurements say subsets are seconds and the
   whole-corpus scan is minutes; 33-116 GB is not justified yet.
6. **The hpSig writer finding:** fix it as part of 3c (so the hpSig pre-
   filter works) vs record it as a separate follow-up? **Leaning: a separate
   follow-up** — it is a writer-encoding issue, out of 3c's read-path scope,
   and 3c does not need it (the matsig check is enough for v1).

## The commit-series shape (on sign-off — the 3b pattern)

1. **The replay engine + the position-compare core + tests** — the decode +
   replay + compare over the existing reader; the position key (the Build-2
   normalization); the matsig pre-filter; tests over a synthetic store + the
   51-game fixture (skip-if-missing). NO UI, NO CLI yet.
2. **The headless CLI flag** (read-only store) — `--find-position <stem>
   <fen> [filter]`: the replay over the whole store or a filtered subset,
   the hits printed (game + ply). The isolated discipline (the stem is the
   argument; no config touched).
3. **The App integration** (the job pattern) — the "🔍 Position search…"
   window (the FEN box + the current-position pre-fill + the filter row +
   the progress window for the full scan); the hits are 3a rows (click
   loads + jumps to the ply, Build 2's machinery).
4. **The docs** — this design doc + the handoff record.

Each with gates green BOTH configs before the push, `git commit -F` only.

## The effort estimate

- The replay engine + compare + matsig pre-filter + tests: ~1-2 sessions.
- The CLI flag: ~half a session.
- The App integration (the window + the job pattern + the jump): ~1-2
  sessions.
- The docs: ~half a session.
- **Total ~3-5 sessions**, each its own commit series + gates, per the
  standing discipline. (Option 3, if ever built, is its own ~3-session
  series — the build job + the sidecar format + the query + the staleness.)

**NO CODE UNTIL THE USER'S WORD.** The measurements above are recorded so the
next session does not re-derive them; the design is complete pending the six
answers. On sign-off: record it in handoff.md BEFORE any code (rule 1), then
start with the replay engine (the core — everything else builds on it).

---

## THE IMPLEMENTATION (LANDED 2026-12-31, the same session)

The sign-off ("all six leaning", recorded in handoff.md BEFORE any code) gave
the green light; the four-commit series landed the same session, each with
gates green BOTH configs before the push, `git commit -F` only.

### The commits

1. **`aceec2c` — the replay engine** (`src/si5_position.rs`): `PositionQuery::new`
   (the Build-2 normalization — the FEN's first four fields, the counters
   excluded — the same identity the SQLite library uses), `replay_decoded` /
   `replay_mainline` (decode + shakmaty replay + compare, the 1-based ply of
   the FIRST match, corrupt games skipped + counted), `RawIndex::matsig_reachable`
   (the reference's `matsig_isReachable` faithfully, promotion flags included —
   reject when the query has LESS material than the game's FINAL position; a
   pure index-record check, ~0.07 s over the whole 13.5M index),
   `find_positions` (the scan + the progress tick + the report). Tests 197 -> 203.
2. **`53576c0` — the headless CLI flag** (`--find-position <stem> <fen>
   [filter-spec]`): the matsig pre-filter + the replay over the survivors, a
   printed progress tick, the report. The filter-spec (the 3a filters,
   comma-separated key=value) selects the replay SUBSET (option 2 — seconds);
   without it the WHOLE store is scanned (option 1). `Si5Store::matching_indices`
   (the filtered-subset index scan). VERIFIED ON THE REAL MEGA STORE
   (read-only): the eco=B9 subset (312,940 games) + the position after 1.e4 ->
   311,301 hits in 2.9s; a rare deep position + eco=B9 -> 2 hits in 11.2s.
3. **`2a3ed94` — the App integration**: the "🔍 Position search… (SI5 corpus)"
   window (Build 2's shape — the FEN box + the current-position pre-fill + the
   filter row + the progress readout + the results list; a hit click LOADS the
   game and JUMPS the board to the ply), on the tree/index job pattern (own
   thread, the typed `PositionSearchMsg` channel, the frame-loop poll,
   `catch_unwind`). The filter-spec parser moved into `si5_library.rs` (shared
   by the CLI + the App). Tests 203 -> 204.
4. **the docs** — this section + the handoff record.

### What the sign-off's six answers fixed

1. **The default mode** = filtered-subset replay, with an explicit "scan
   everything" opt-in (the window's filter box empty = the whole store).
2. **The query surface** = a dedicated "🔍 Position search… (SI5 corpus)"
   window (NOT a filter-box toggle).
3. **The pre-filter** = matsig only (the hpSig pre-filter stays blocked on the
   writer-side `homePawnData` encoding fix — a separate follow-up).
4. **Variations** = mainline-only for v1 (variations recorded as v2).
5. **The sidecar** (option 3) = DEFERRED (the measurements: subsets are
   seconds, the whole-corpus scan is minutes).
6. **The hpSig writer finding** = a separate follow-up (out of 3c's read-path
   scope).

### The guarantees (held)

- The SI5 triple is READ-ONLY (the engine is a CONSUMER of the reader; the
  probe + the CLI + the App never write the store).
- library.db is UNTOUCHED.
- board.rs is UNTOUCHED (the hit loads via the 3a board adapter; Build 2's
  SQLite position search stays as-is).
- The 3a/3b surfaces are UNTOUCHED (position search is ADDITIVE — a new window
  beside the name/word search, reusing the 3a row rendering + board loading).
- The read-only fixture discipline holds (the MEGA store + the 51-game fixture
  are never written; the measurement probe was a throwaway at /tmp/pos3c).

### The recorded follow-ups (NOT built — the user's word needed)

- **The hpSig writer fix** (the `homePawnData` change-list encoding
  discrepancy — the writer stores the BYTE count, the reference's
  `hpSig_PossibleMatch` reads a HALF-BYTE count; the decoded bits do not match
  the game's actual pawn departures). Fixing it would UNLOCK the hpSig
  pre-filter (a STRONG filter — a query whose home-pawn structure differs from
  a game's rejects that game at the first pawn move). A separate, small
  writer-side fix; 3c does not need it (the matsig check is enough for v1).
- **Variations in the position search** (v2 — the reference's `VarExactMatch`,
  ~multiples the cost; the corpus is 99.6% variation-free).
- **The persisted position sidecar** (option 3 — ~33-116 GB projected; deferred
  until a whole-corpus millisecond query becomes a real need).
- **Stemming / BM25** for the word search (3b's recorded v2 — unchanged).
- **The eyes-on verification of 3a + 3b + 3c** (the optional isolated-config
  check — the user's call; the CLI + the App tests cover the logic headlessly).