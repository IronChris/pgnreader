# The player-search speedup — design + implementation record

**Status: COMPLETE (commits `7f671fa` core, `82c4eaa` CLI, `6b589ba` the
click fix, `aa0db8e` App, this doc). Signed off 2026-12-31 (~21:55 local,
"all leans").**

## The problem (measured, not assumed)

The user: "we need to improve the player search, it is taking to long time."
The read-only probe over the real MEGA store (query "carlsen") split the name
search's cost exactly:

| Phase | Cost |
|---|---|
| (a) the namebase scan (case-insensitive substring over 860,773 player names) | **108 ms** |
| (b) the index scan (walking ALL 13,478,791 records, checking white/black ids) | **5.56 s** |

**The bottleneck was (b): O(corpus) per search no matter how selective the
name.** The namebase scan (a) was fine.

## What SCid does (the reference)

SCid never scans the index for a player search (spellchk.h:258-430): it keeps
a **sorted name index** (`struct Idx { alias, idx }`, sorted by the normalized
alias) and a search is a `std::lower_bound` **binary search** + a walk of the
contiguous matching run (`idxFind`/`idxFindPlayer`). It even retries a no-match
with the surname moved to the front ("Carlsen Magnus" → "Magnus Carlsen"). The
name lookup is O(log n), not O(corpus).

The user's two ideas mapped onto the two phases: "borrow from scid" = fix (a);
"build an index on the names" = fix (b) (the only thing that turns it into
O(matches)). **The lean (signed off): do BOTH.**

## The fix — two sidecars

- **(A) The sorted-name index `<stem>.si5nameidx`** — SCid's trick: the four
  name types sorted by the normalized lowercased form + the id; a prefix search
  is O(log n). Built once per store (~0.2-0.75 s for 860k players).
- **(B) The posting-list sidecar `<stem>.si5playeridx`** — one pass over the
  index records builds, per player id, the sorted list of game indices (white
  OR black), delta-varint encoded. A search: substring ids → posting union →
  capped hits. Corrupt records skipped + counted (the replay engine's
  discipline).

`search_players` combines them, with SCid's surname-reorder retry (decision
3). Both sidecars are DERIVED + REBUILDABLE (delete-safe, never inside the SI5
triple), keyed to the store's game count (staleness — an import marks them
stale, the rebuild handles it). The query falls back to the scan SILENTLY when
absent/stale (the scan is always correct — the sidecars are just faster).

## The surfaces

- **Core** (`src/si5_playeridx.rs`, `7f671fa`): the two sidecar formats + the
  build + the combined query + the tests.
- **CLI** (`82c4eaa`): `--build-playeridx <stem>` + `--find-player <stem>
  <query> [field]` (the silent scan fallback).
- **App** (`aa0db8e`): the menu "📇 Build player index… (SI5 corpus)" (the
  tree/index job pattern) + the name-search fast path (lazy sidecar load;
  absent/stale/non-player field → the scan).

## The click fix (`6b589ba`, split out at the user's request)

The user: "fetching a game from the result list is also slow, i believe it is
the same issue." It was — `select_si5_game` re-ran the WHOLE name search on
every click just to resolve the clicked row's index. The probe measured it:

| Step | Cost |
|---|---|
| the click's `find_by_name` re-run | **5.6 s** |
| the actual game load (`read_game`) | 3 ms |
| 50 row renders | 0.12 ms |

The fix: the clicked row ALREADY carries its store index (`Si5Row.index`) —
the click reads it straight from the window, O(1), no re-search. The filter
branch already did this; the word/name branches now match. The regression test
clicks a NON-ZERO row in a multi-result search and asserts the CORRECT game
loads (the existing test only clicked index 0 after a one-result search).

## THE MEASURED RESULTS (the deliverable, real MEGA store, read-only)

**The name search, query "carlsen" (5,000 hits, cap):**

| | Before (scan) | After (sidecars) | Speedup |
|---|---|---|---|
| Search time | **5.50 s** | **0.012 s** | **~460×** |

(The design's projection was ~57×; the real build beat it — the posting lists
are leaner than the word index's because a posting is one delta-varint index,
not a term frequency. The 0.012 s is the sidecar query + the row resolution;
the 5.5 s index scan is gone entirely.)

**The game lookup (a click on a name-search result):**

| | Before | After |
|---|---|---|
| Per click | **5.6 s** (the re-search) | **~3 ms** (the row's index + the load) |

**Build costs (one time):** nameidx 0.2-0.75 s, playeridx 7-8.8 s.
**Sidecar sizes:** nameidx 31.5 MB, playeridx 56.2 MB (860,773 players) — both
small (the design's ~100-150 MB projection was conservative).

## THE GOTCHA that cost the user a slow lookup (recorded so it is not repeated)

**The sidecars are DERIVED — building them is a REQUIRED operation per store,
like the word index.** The fast path only fires when the sidecars EXIST; the
silent fallback (decision 3) means a missing build is INVISIBLE — the search
just runs slow. During development the sidecars were only ever built in
throwaway probes (deleted after measuring), so the real store had NONE and the
App's name search silently fell back to the 5.5 s scan — the user reported
"name lookup still not acceptable" until the sidecars were actually built on
the real store (`--build-playeridx`, 7.2 s). **Lesson: after any player-search
change, BUILD the sidecars on the real store and verify the fast path fires —
the silent fallback hides a missing build.** (A UX status hint — the word
index's "No word index yet — build one…" — is the recorded fix for the
invisibility; it is a behavior change, deferred to a future sign-off.)

## The guarantees (unchanged)

The SI5 reader/writer encoding; the SI5 triple (read-only — the sidecars are
SEPARATE derived files); library.db; board.rs (the hit reuses the 3a board
path); the 3a/3b/3c/v2/sidecar surfaces (additive). The sidecars are DERIVED +
REBUILDABLE — never a source of truth; deleting them is always safe. The
`~/chess-data` sidecars are gitignored defensively.

## Axis 3.1 — the Event/Site/Round posting sidecars (signed off 2027-01-02)

The name search's OTHER three fields (Event / Site / Round) kept running
the O(corpus) scan — the sidecars covered Player alone. Axis 3.1 closes
that gap with the same shape, ONE FILE PER KIND (the user's sign-off:
"One file per kind — that's the call"):

- **The files:** `<stem>.si5eventidx` · `<stem>.si5siteidx` ·
  `<stem>.si5roundidx` (the `.si5<kind>idx` family; the path helpers
  `eventidx_path` / `siteidx_path` / `roundidx_path` mirror
  `playeridx_path`). The format is [`PlayerIndex`]'s shape reused exactly
  (games + sparse `postings: Vec<Vec<u64>>`, delta-varint), with a per-file
  format tag (`pgnreader-si5-eventidx v1` / `-siteidx v1` / `-roundidx v1`
  — the reader rejects anything else, including another kind's tag).
- **The staleness key: the store's game count, PER FILE** (`games !=
  current` — the exact mechanism the other sidecars use). Each file carries
  its own count, so a kind can be stale while the other two are fresh; the
  query path checks each independently and an absent/stale kind falls back
  to today's scan (the sidecar-first discipline — the scan is always
  correct).
- **The build: ONE PASS, ALL THREE.** The existing `--build-playeridx` job
  and the "📇 Build player index…" menu item walk the index records ONCE
  and append to the Player + Event + Site + Round posting vectors in the
  same pass (`build_all_postingidx`); the job writes the three new files
  ALONGSIDE the existing nameidx + playeridx (the existing outputs
  UNCHANGED — additive; no new CLI flag; the Player path is byte-for-byte
  unchanged — pinned by test: the one-pass build's player vector ==
  `build_playeridx`'s).
- **The query:** `find_by_name`'s Event/Site/Round branches ride the fresh
  sidecars — the nameidx's `substring_ids(kind)` -> the ids -> the posting
  lists -> the sorted-merge union, capped at `NAME_SEARCH_CAP`
  (`search_field`) — in the App's games panel AND the search dialog, with
  the CLI's `--find-player <stem> <query> event|site|round` riding them too
  (the honest stale/unavailable fallback messages + the scan fallback).
  The App's lazy load (`load_si5_field_sidecars`) mirrors
  `load_si5_player_sidecars`: per-kind slots, one-shot per open store,
  reset by the build job's completion.

**The identity gate (pinned by tests):** the sidecar hit == the scan hit
per kind — over the synthetic store, the 51-game fixture, and a bounded
MEGA prefix (read-only). The candidate list stays closed (the
whole-corpus sidecar rejected twice on record; the via_variation gap
deferred; the ep-square edge deliberate).

## Tests (232 + 1 corpus, both configs)

The nameidx round-trip + the prefix search, the staleness detection, the
synthetic-store build + query + the sidecar==scan identity guarantee, the
surname-reorder retry, the 51-game fixture, the App's sidecar path
(`si5_name_search_uses_the_sidecars`), and the click-fix regression
(`si5_name_search_click_loads_the_clicked_game`).