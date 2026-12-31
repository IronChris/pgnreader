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

## Tests (232 + 1 corpus, both configs)

The nameidx round-trip + the prefix search, the staleness detection, the
synthetic-store build + query + the sidecar==scan identity guarantee, the
surname-reorder retry, the 51-game fixture, the App's sidecar path
(`si5_name_search_uses_the_sidecars`), and the click-fix regression
(`si5_name_search_click_loads_the_clicked_game`).