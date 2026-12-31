# The SI5 subset position sidecar — design + implementation record

**Status: COMPLETE (commits `63474f5` core, `74fb1b2` CLI, `b1cb907` App,
`2d4dc63` the corrupt-game-skip fix — split out as its own commit at the
user's request, this doc). Signed off 2026-12-31 (~20:35 local, "all leans").**

## What it is

A **persisted position index over a FILTERED SUBSET** of an SI5 corpus store.
Instead of replaying games to answer "which games contain position X" (~60s
whole-corpus, seconds for a filtered subset via the 3c replay), the subset's
positions are precomputed **once** and stored beside the store, so a query
becomes a **binary-search lookup** (milliseconds).

It is the 3c design's "option 3" (the sidecar) **scoped to a subset** — the
whole-corpus version stays buried (the 33 GB projection, and the measurements
eroded its value: the hpSig pre-filter + the v2.1 prune made whole-corpus
scans 60–157s). The user's rejection of the 33 GB version ("33 gb is to much,
go with the subset") is what scoped this.

## The three scoping decisions (the sign-off's leans)

1. **The subset is defined by a NAMED PERSISTED FILTER** — the 3a `Si5Filter`
   spec, serialized into the sidecar's header (the sidecar knows its own
   identity; it reuses the existing filter code exactly).
2. **ONE SIDECAR PER NAMED FILTER** — `<stem>.<filtername>.si5posindex`; they
   compose, none goes stale because of another, delete-one is safe.
3. **The granularity is a SUBSET** (the 100 MB – 1 GB band was the design's
   projection — see the MEASURED SIZE finding below; an ECO family runs larger).

The four implementation decisions (the sign-off's leans):

1. **Every position the game reaches** is stored (the complete index).
2. **The build uses the v2.1 FULL-TREE walk with the earliest-ply prune OFF**
   (`si5_position::emit_all_positions` — the sidecar wants every position, not
   the first match; the QUERY engine `replay_decoded` is NOT changed).
3. **The query falls back to the replay scan SILENTLY** when the sidecar is
   absent or stale (the replay is always correct — the sidecar is just faster).
4. **The filter name is user-picked** (the App derives it from the current
   filter's ECO prefix lowercased, or "all"; a collision overwrites — the
   rebuild is the intended action).

## The file format

Line-based, key-sorted — the word-index pattern; the sidecar discipline
(derived, rebuildable, delete-safe, NEVER inside the SI5 triple):

```text
pgnreader-si5-posindex v1
filter <spec>          # the Si5Filter's canonical spec (the identity key)
games <n>              # the store's game count when built (stale detection)
<key>\t<game>\t<ply>   # one line per position, sorted by key (then game, ply)
```

The key is the **normalized position** (the FEN's first four fields — the
Build-2 identity the search uses), so a sidecar hit and a replay hit are the
**same position by construction** (no second normalization to drift). The
entries are sorted by key for the binary-search query.

## The build / the query / the staleness

- **Build** (`build_posindex`): the 3a filter selects the subset (the index
  scan — seconds, no blob reads), then `emit_all_positions` walks each game's
  full tree (prune off) and collects every position; the result is sorted by
  (key, game, ply) and keyed to the store's game count. **Corrupt games are
  skipped + counted** (the replay engine's discipline — the corpus carries
  ~0.05% damage; one corrupt game must not abort a corpus-scale build).
- **Query** (`PosIndex::query` / `query_fen`): the normalized-key binary
  search over the sorted entries — the (game, ply) hits.
- **Staleness** (`is_stale_for`): keyed to the store's game count — an import
  appends games → the count changes → the sidecar is stale → the query falls
  back to the replay (never wrong) + offers a rebuild (the word index's exact
  mechanism).

## The surfaces

- **Core** (`src/si5_posindex.rs`, `63474f5`): the format + the build + the
  query + the filter-spec serializer; `si5_position::emit_all_positions` (the
  build-only full-tree walk).
- **CLI** (`74fb1b2`): `--build-posindex <stem> <filtername> [filter-spec]` +
  `--find-position-indexed <stem> <filtername> <fen>` (the silent replay
  fallback).
- **App** (`b1cb907`): the menu "📦 Build position index… (SI5 corpus)" (the
  tree/index job pattern) + the sidecar fast path in the position-search
  window (both the async worker path and the sync/test twin).

## THE MEASURED SIZE finding (the real-store measurement — recorded honestly)

The design projected the 100 MB – 1 GB band from a subset's positions/game
(~78). The **real eco=B9 measurement** (312,940 games, the patched MEGA store,
read-only) came in **LARGER**:

- **24,508,840 positions over 312,940 games, built in 31.8s** (134 corrupt
  games skipped — the corrupt-skip working on the real corpus).
- **Sidecar size: 1.6 GB** — ~65 B/position (the key + the two integers,
  text-encoded), ~78 positions/game. An ECO family runs ~1.5 GB; the 100 MB –
  1 GB band holds for **smaller** subsets (a date decade ~400k games ~120 MB,
  a tighter ECO range proportionally less).
- **Query: 1.e4 → 311,303 hits in 0.002s** — vs the replay scan's ~2.9s for
  the same subset (**~1000× faster**).

**The honest conclusion:** the sidecar's value is real (milliseconds vs
seconds), but the SIZE is proportional to the subset's position count — a
whole ECO letter is ~1.5 GB, not the design's optimistic band. The subset
discipline (the user's "go with the subset") is what keeps it bounded: pick a
subset whose sidecar you're willing to keep. The whole-corpus 33 GB version
stays buried.

## The guarantees (unchanged)

The SI5 reader/writer encoding; the SI5 triple (read-only — the sidecar is a
SEPARATE derived file); library.db; board.rs (the hit reuses the 3a board
path); the 3a/3b/3c/v2 surfaces (additive). The sidecar is DERIVED +
REBUILDABLE — never a source of truth; deleting it is always safe. The
`~/chess-data` sidecars are gitignored defensively.

## Tests (225 + 1 corpus, both configs)

The format round-trip (which caught the iterator-consumption bug — a
`for`/`break` header loop ate the first entry); the filter-spec round-trip
(which caught the packed-integer date bug); the staleness detection; the
synthetic-store build + query + the sidecar==replay identity guarantee; the
corrupt-game skip (which the real-store measurement forced — a build died on
game 204076's damage before the skip); the 51-game fixture; the App's
sidecar path (`si5_position_search_uses_the_sidecar`).