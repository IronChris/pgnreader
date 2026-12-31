# Session prompt — pgnreader: v0.4.0 is CUT AND PUBLISHED (the next session starts from a clean slate at the release)

> **READ `handoff.md` FIRST and completely — it is the authoritative state
> dump** (its top entries, newest first: the defensive .gitignore chore;
> the v0.4.0 CUT-AND-PUBLISHED record incl. the release-shape check that
> caught the stale eval-farm notes draft; the release scope-check record;
> the word-index build record; the eyes-on verification of 3a+3b+3c —
> scan 1 EXACT + the baseline-FEN discrepancy + the pseudo-illegal-ep
> finding; the sign-off that ordered this session's work; below those,
> the 3b closeout records). Rule 1 stands: NOTHING beyond the user's
> explicit sign-off. The hard rules (gates before every push, `git commit
> -F` only — write the message to a file, never `-m`; the repo has NO
> local git user config — carry the release identity with the env-var
> override, see below; never touch the user's real config or library;
> isolated stems / `PGNREADER_CONFIG=/tmp/...` for any eyes-on checks;
> `git --no-pager` in headless shells; wall-clock test waits never frame
> counts; `cargo clippy --all-targets` + `cargo fmt` locally before
> pushing — CI lints stricter than local) are all in handoff.md — follow
> them.

## STATUS (at the time this prompt was written, 2026-12-31 ~18:55 local)

**HEAD = `81b4b40` = origin/main, tree CLEAN. v0.4.0 IS TAGGED, PUSHED
AND PUBLISHED. THIS SESSION'S WORK IS DONE — ALL OF IT:**

- **The eyes-on verification of 3a+3b+3c** (the user's fresh word):
  read-only re-runs at `468e993`. Scan 1 (1.e4) EXACT vs the Part 2
  baseline — 6,949,208 matched / 24,354 no match / 6,501,776 hpsig-
  rejected (48.2%) / 3,453 corrupt, every counter identical. Carlsbad +
  the deep position did NOT reproduce the recorded hit counts —
  diagnosed as a BASELINE-FEN discrepancy (the Part 2 baselines' exact
  FENs were never recorded; the user's decision: RECORD, DO NOT CHASE).
  Secondary finding recorded (NOT fixed): a query whose ep square is
  pseudo-but-illegal can never match (query board built
  from_setup_unchecked vs game positions with EnPassantMode::Legal).
- **The word index over the MEGA store** — BUILT (fast mode, the user's
  sign-off): 13,478,791 games in 19.8s (681k games/s), 394,820 terms,
  133,274,998 postings; the sidecar `lumbras_mega.si5wordindex`
  (395,895,280 B) next to the store; the store itself UNTOUCHED. Full
  mode NOT run (the corpus has no comments/openings — fast is the whole
  meaningful search, as the 3b design measured).
- **v0.4.0 CUT AND PUBLISHED** — the release ritual per the v0.3.0
  pattern: `dist/RELEASE-NOTES-v0.4.0.md` REWRITTEN for the SI5 stack
  (the pre-existing draft described the eval farm, which already shipped
  in v0.3.0 — preserved as `dist/RELEASE-NOTES-eval-farm.md`, one
  pointer line per the user's word); Cargo.toml/Lock bumped; gates green
  BOTH configs before the push; commit `2c346a4` (chore: release v0.4.0,
  `git commit -F`, amended once for the release identity); annotated tag
  `v0.4.0` pushed; CI GREEN (53010597880); the GitHub release published
  ("v0.4.0 — the SI5 release") with `dist/pgnreader-0.4.0-macos-arm64`
  attached (SHA-256 d08d530f53280550b9f4093c5b1b1fa73be279d05e6e0613141e1b47fd477618,
  in the notes).
- `81b4b40` — the defensive .gitignore lines (`*.si5wordindex` +
  `*.si5import*`; the stores live OUTSIDE the repo so the sidecars were
  never committable — belt-and-braces; the user's word). CI GREEN
  (53011449664).

## THE TASK — NONE. THE NEXT SESSION STARTS FROM A CLEAN SLATE.

There is NO signed-off work pending. v0.4.0 is out; the word index is
built; the 3a/3b/3c arc is verified. **DO NOT start anything without a
fresh user word (rule 1).** The recorded-but-deferred items (all needing
the user's word — do NOT re-offer unprompted):

- ~~v2 variations in the position search~~ — **DONE 2026-12-31 ~20:10
  (the user's fresh word + the all-leans sign-off). The position search
  now walks the FULL TREE (`b28c1ce` the engine + the pre-filter skip,
  `08e25f7` the v2.1 prune) — a position reached only inside a variation
  is a hit; the +8 variation-only games on the 1.e4 query are found, the
  hit set is a strict superset of v1's. THE v2.1 PRUNE is the load-bearing
  part: the first v2 cut was 4.7x slower (302.2s vs 64.9s) because it lost
  v1's early-exit; the prune (`ply >= best -> continue` + the ply-1
  return) recovers it FULLY — 62.6s / 215,272 games/s, marginally faster
  than v1, hit set identical. Tests 215 -> 218. Full record: handoff.md's
  v2 entries.**
- ~~The persisted position sidecar~~ — **DONE 2026-12-31 ~21:20 (the user
  un-buried it: "33 gb is to much, go with the subset" + the all-leans
  sign-off). The SUBSET position sidecar landed as four commits
  (`63474f5` core, `74fb1b2` CLI, `b1cb907` App, `0dfbfab` docs): a
  persisted position index over a FILTERED SUBSET (`<stem>.<name>.
  si5posindex`), built once per named filter, queried by binary search in
  MILLISECONDS. The whole-corpus 33 GB version stays BURIED. THE REAL-STORE
  MEASUREMENT: the eco=B9 subset (312,940 games) -> 24,508,840 positions in
  31.8s, sidecar 1.6 GB, query 1.e4 -> 311,303 hits in 0.002s (~1000x faster
  than the replay scan's ~2.9s). THE SIZE FINDING (recorded honestly): the
  design's 100 MB - 1 GB band was OPTIMISTIC — a whole ECO letter runs ~1.6
  GB; the band holds for SMALLER subsets (a date decade ~120 MB). Tests 218
  -> 225. Full record: docs/si5-posindex-sidecar.md + handoff.md.**
- ~~The pseudo-but-illegal-ep position-search finding~~ — **CLOSED AS MOOT
  2026-12-31 ~19:10: RETRACTED — it was the agent's bad FENs, not a bug.
  A probe against shakmaty 0.31 shows a non-representable ep square is
  DROPPED AT PARSE TIME (renders `-` under both Always and Legal), so there
  is NO query-vs-game ep asymmetry. NO CODE CHANGED; v0.4.0 stands.**
- ~~The Carlsbad/deep baseline-FEN discrepancy~~ — **CLOSED 2026-12-31
  ~19:10: the Part 2 baselines are recorded as UNATTRIBUTABLE (proven: the
  hpsig rejection counts depend ONLY on the query board and cannot match
  the labeled positions). The corrected-FEN re-runs are the numbers to
  use — Carlsbad 1.e4 c6 2.d4 (`... b KQkq d3 0 2`): 430,572 matched;
  1.d4 Nf6 2.c4 (`rnbqkb1r/pppppppp/5n2/8/2PP4/8/PP2PPPP/RNBQKBNR b KQkq
  c3 0 2`): 1,509,522 matched; both clean, all hits at ply 3. Do NOT cite
  or chase the old baselines.**
- **The chess960 path** (the format supports it; the corpus is 100%
  standard start — measured; the patch + the pre-filter both CHECK the
  flag per record, recorded not assumed).
- **library.db** untouched; **the dead index job** stays dead. (v0.4.0 is
  NO LONGER on hold — it is released.)

## Environment quick-reference

*   Rust: `export PATH="$HOME/.cargo/bin:$PATH"` in EVERY shell; `gh`:
    /opt/homebrew/bin/gh (IronChris). CI runs ~2-3 min; queued/in-progress
    is NOT failure; local gates are the authority.
*   **GIT IDENTITY GOTCHA (recorded this session):** the repo has NO
    local user.name/user.email — a bare `git commit` gets the
    auto-configured system identity. The release commits use
    `pgnreader <dev@localhost>`; carry it with the env-var override:
    `GIT_AUTHOR_NAME="pgnreader" GIT_AUTHOR_EMAIL="dev@localhost"
    GIT_COMMITTER_NAME="pgnreader" GIT_COMMITTER_EMAIL="dev@localhost"
    git commit -F <msgfile>` (or set the local config once, with the
    user's word).
*   The MEGA store (PATCHED + word-indexed — still treat with care; the
    SHA256SUMS verify it): `~/chess-data/si5-mega/lumbras_mega`
    (13,478,791 games; .si5 754,812,296 / .sg5 4,124,664,977 / .sn5
    23,209,669 + the import sidecar + the hashes file + SHA256SUMS.txt +
    **lumbras_mega.si5wordindex** 395,895,280 B — derived, rebuildable,
    NOT in SHA256SUMS by design). Everything under `~/chess-data` is
    OUTSIDE the repo and gitignored defensively (`*.si5wordindex`,
    `*.si5import*`). The 51-game anchor:
    `~/chess-data/si5-fixtures/lumbras_first51.pgn`. The corrupt-indices
    list: `~/chess-data/si5-fixtures/v2-corrupt-indices.txt`. The
    Scid-built fixture (READ-ONLY):
    `~/chess-data/lumbras-si5/LumbrasGigaBase_OTB`. The SCID source:
    `~/chess-data/scid-src/scid-5.0.2/src/`.
*   The CLI flags (all headless): `--import-si5 <pgn> <stem>`,
    `--scan-si5 <stem> [limit]`, `--verify-si5 <stem> [pgn] [count]`,
    `--v2-sample <new> <scid> <corrupt_indices>`, `--dump-game <stem>
    <index>`, `--build-wordindex <stem> [--full [limit]]` (the fast index
    is BUILT — a rebuild is only needed after a new import marks it
    stale), `--find-position <stem> <fen> [filter-spec]`,
    `--patch-hpsig <stem>` (the store is patched — re-running is
    idempotent but unnecessary). The release binary:
    `target/release/pgnreader` (a copy lives at
    `dist/pgnreader-0.4.0-macos-arm64`, gitignored).
*   Test discipline: temp dirs are PID+nanos+counter (`unique_test_dir` —
    /tmp is SHARED); inline PGN fixtures: `[Round "-"]` needs the CLOSING
    BRACKET; the PGN is CRLF in the corpus — split on `\r\n` or strip
    `\r`.
*   python-chess 1.11.2:
    `PYTHONPATH=~/Library/Python/3.12/lib/python/site-packages python3`.

### Gotchas recorded for the position search / hpSig surfaces (read
### before touching si5_position.rs / si5_patch.rs / the writer's hp logic)

*   **The half-byte count CANNOT be inferred from the packed bytes** (a low
    nibble of 0 is ambiguous) — it MUST be tracked by the caller
    (`update_hp_change_list`'s `half_count: &mut u32`, `99de4c2`). The
    patch recomputes it with the FIXED writer logic.
*   **The writer fix's ground truth**: game 0 (1.e4 c6 2.Nf3 d5 …) has 8
    home-pawn departures — bit indices [11, 5, 4, 12, 8, 9, 3, 13] —
    packing to `b5 4c 89 3d` / hp_count 8. The MEGA store carries the
    CORRECT bytes (patched).
*   **The hpSig bit layout** (position.cpp GetHPSig): a2..h2 are bits
    15..8 (0x8000 >> fyle), a7..h7 are bits 7..0 (0x0080 >> fyle). A pawn
    ON its home square SETS its bit; HPSIG_StdStart = 0xFFFF. **The
    walk's bit indices are the XOR's LOWEST set bit (ctz)**. **The
    equality check runs BEFORE the early-exit each step** — a query equal
    to ANY prefix matches even if later steps would reject.
*   **The pre-filter's defensive rule**: a malformed derived field (a
    count > 16 half-bytes) is a POSSIBLE match, NEVER a wrong rejection;
    a custom start (IDX_FLAG_START) skips the check. clippy fires
    `identity_op` on `0xFFFF & !(1 << 11)` in tests (use `!0x800u16`).
*   **The match key INCLUDES the ep field** (the FEN's first four
    fields) — so a query's ep square must be the REAL one for that
    position. AFTER 2.d4 THE ep TARGET IS **d3** (not c3), and the
    position after 1.d4 Nf6 2.c4 is `rnbqkb1r/pppppppp/5n2/8/2PP4/8/
    PP2PPPP/RNBQKBNR b KQkq c3 0 2` (the c-pawn HAS moved, the knight IS
    on f6). A bogus ep square is silently dropped by shakmaty at parse
    time (it renders `-`), so such a query matches nothing — it is NOT a
    code bug. **DISCIPLINE: pin the EXACT FEN string next to every
    position-search number, and re-derive the INPUT before suspecting the
    code when a recorded measurement will not reproduce** (this cost two
    sessions chasing a non-existent bug).
*   **The patch's corrupt-skip**: the patch counts REPLAY failures (6,608
    on the MEGA store); the night scan's 6,841 was the DECODE-error count
    over the SCID-BUILT fixture (a DIFFERENT store); V2's independent
    decode over the MEGA store found 6,533 — the difference is games
    whose decode succeeds but whose mainline replay fails. Recorded, not
    a discrepancy to chase.
*   **The corrupt-test's blob smash** (si5_patch.rs): hit the TAG-LENGTH
    byte (offset+0) — the blob starts with the 0-terminated extra-tag
    section, NOT moves; and a synthetic store's game-0 blob is only ~35
    bytes — corruption writes must not run past EOF.
*   clippy: `bool_assert_comparison` fires on `assert_eq!(x, true)`;
    `identity_op` fires on `x * 1`; `used_as_loop_counter` fires on a
    manual counter increment in a loop — use `.enumerate()` or a tracked
    struct field; `redundant_slicing` fires on `&x[..]` in tests.

## Run / verify

```sh
export PATH="$HOME/.cargo/bin:$PATH"
cd /Users/chris.pykagmail.com/dev/pgnreader
cargo test                    # 215/215 (+1 corpus)
cargo test --features sound   # same
cargo fmt --check && cargo clippy --workspace --all-targets -- -D warnings
cargo clippy --workspace --all-targets --features sound -- -D warnings
cargo build --release
./target/release/pgnreader --selftest
# The position search WITH the pre-filter (read-only; the store is patched):
./target/release/pgnreader --find-position ~/chess-data/si5-mega/lumbras_mega \
    "rnbqkbnr/pppppppp/8/8/4P3/8/PPPP1PPP/RNBQKBNR b KQkq e3 0 1"
# The verification contract (read-only):
./target/release/pgnreader --verify-si5 ~/chess-data/si5-mega/lumbras_mega \
    ~/chess-data/si5-fixtures/lumbras_first51.pgn 51
./target/release/pgnreader --v2-sample ~/chess-data/si5-mega/lumbras_mega \
    ~/chess-data/lumbras-si5/LumbrasGigaBase_OTB \
    ~/chess-data/si5-fixtures/v2-corrupt-indices.txt
# The store's integrity:
cd ~/chess-data/si5-mega && shasum -a 256 -c SHA256SUMS.txt
```

## The session's scope

**NONE pending — v0.4.0 is released and the slate is clean.** A fresh
session reads handoff.md, finds nothing to re-derive or re-offer, and
waits for the user's word on whatever comes next (the trimmed deferred
list above is the menu — v2 variations, the sidecar, the two recorded
findings, chess960 — all need a fresh sign-off; rule 1). The natural
next surfaces are a new phase entirely (the user's call) — e.g. whatever
the app's roadmap turns to after the SI5 stack shipped.