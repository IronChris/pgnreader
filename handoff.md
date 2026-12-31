# pgnreader — session handoff

Desktop chess **PGN reader + lichess-style analysis board** in Rust (egui + shakmaty + a
hand-rolled UCI/Stockfish client). This file is the context dump for a fresh session — read it
before touching the code.

- **SIDECAR DESIGN — THE SUBSET POSITION INDEX (DESIGN-ONLY, 2026-12-31
  ~20:25 local, user: "33 gb is to much , go with the subset" then "Your leans on
  all three, then write it into handoff.md and I'll sign off before any code").
  NO CODE until the sign-off is recorded HERE (rule 1). THE THREE LEANS the user
  approved: (1) the subset is defined by a NAMED PERSISTED FILTER (the 3a
  `Si5Filter` spec, serialized into the sidecar's header — the most general, it
  reuses the existing filter code exactly); (2) ONE SIDECAR PER NAMED FILTER
  (`<stem>.<filtername>.si5posindex` — they compose, none goes stale because of
  another, delete-one is safe); (3) the granularity is a SUBSET (100 MB - 1 GB),
  NOT the whole corpus (the 33 GB whole-corpus projection was the user's
  rejection reason).**

  **WHAT IT IS.** A persisted position index over a FILTERED SUBSET of the SI5
  corpus: instead of replaying games to answer "which games contain position X"
  (~60s whole-corpus, seconds for a filtered subset via the 3c replay), the
  subset's positions are precomputed ONCE and stored beside the store, so a query
  becomes a LOOKUP (milliseconds). It is the 3c design's "option 3" (the sidecar)
  scoped to a subset — the whole-corpus version stays buried (33 GB, and the
  measurements eroded its value: the pre-filter + v2.1 made whole-corpus scans
  60-157s).**

  **THE FORMAT (`<stem>.<filtername>.si5posindex`, the word-index pattern —
  derived, rebuildable, delete-safe, NEVER inside the SI5 triple).** Line-based,
  the word index's shape: a HEADER (the format tag `pgnreader-si5-posindex v1`,
  the FILTER SPEC string — the `Si5Filter`'s canonical serialization, so the
  sidecar knows its own identity — and the store's game count it was built for,
  the staleness key), then one line per POSITION: the normalized position KEY
  (the FEN's first four fields — the Build-2 identity the search already uses) +
  the game index + the ply. Positions are stored SORTED BY KEY (then game, then
  ply) so a query is a BINARY SEARCH over the key — the word index's dictionary
  pattern. The KEY is the search identity, so a sidecar hit and a replay hit are
  the SAME position by construction (no second normalization to drift). Size:
  ~300 B/position compact (the key + the two integers); a 1-2M-game ECO family
  (~78 positions/game) is ~300-600 MB, a date decade (~400k games) ~120 MB — the
  100 MB - 1 GB band the user approved, NOT 33 GB.**

  **THE BUILD (a resumable background job — the tree/index job pattern, own
  thread/channel, the frame-loop poll, `catch_unwind`, windowed commits).** One
  full replay pass over the FILTERED SUBSET: select the subset's games with the
  3a filter (the index scan — seconds, no blob reads), then for each game run
  the v2.1 full-tree replay and emit EVERY position it reaches (not just the
  first match — the sidecar wants ALL positions, so the build uses the walk
  WITHOUT the earliest-ply prune, but WITH the full-tree variation coverage).
  Progress in a window (the count). Resumable via a sidecar marker (the games-done
  count). ONE TIME per filter.**

  **THE QUERY PATH.** A FEN → `normalize_position_fen` (the SAME function the
  search uses) → binary-search the sidecar's sorted keys → the (game, ply) hits.
  Milliseconds. The hit IS a 3a row (the 3c/Build-2 load-and-jump machinery) — NO
  new board path. The CLI grows `--build-posindex <stem> <filtername> <filter-spec>`
  + `--find-position-indexed <stem> <filtername> <fen>`; the App grows a build
  entry + a query that uses the sidecar when present (falling back to the replay
  scan when the sidecar is absent/stale — the replay is ALWAYS correct, the
  sidecar is the fast path).**

  **STALENESS + SAFETY.** The sidecar is keyed to (the filter spec, the store's
  game count). An import appends games → the count changes → the sidecar is STALE
  → the query falls back to the replay (never wrong) + offers a rebuild (the
  word index's exact mechanism). The sidecar is DERIVED and REBUILDABLE — it is
  never a source of truth; deleting it is always safe; the SI5 triple is never
  touched by the build (the sidecar is a SEPARATE file). The read-only fixture
  discipline holds. `~/chess-data` sidecars are gitignored defensively
  (`*.si5wordindex`/`*.si5import*` already; a `*.si5posindex` line is added with
  the build).**

  **WHAT IT DOES NOT TOUCH (the guarantees).** The SI5 reader/writer encoding; the
  SI5 triple (read-only); library.db; board.rs (the hit reuses the 3a board path);
  the 3a/3b/3c/v2 surfaces (additive). The v2.1 replay engine is the BUILD's
  core — it is NOT changed (the build calls it in an all-positions mode, a thin
  wrapper, not a rewrite).**

  **THE TEST PLAN.** (1) the format round-trip (write + read + the sorted-key
  binary search finds the right (game, ply)); (2) the header's filter spec + game
  count round-trip + the staleness detection (a changed game count marks it stale);
  (3) the build over a SYNTHETIC store (import a tiny PGN, build the sidecar for a
  filter, query a position the game contains → the hit; query one it does not →
  no hit); (4) the sidecar hit == the replay hit on the same position (the
  identity guarantee — both answer the same for a test position); (5) the 51-game
  fixture (skip-if-missing): build for an empty filter (the whole 51), query the
  position after 1.e4 → game 0 ply 1, matching the replay's answer; (6) the
  CLI headless run over a subset of the real store (read-only). Test discipline as
  usual: `unique_test_dir`, the CRLF/bracket gotchas, clippy's known lints.**

  **THE COMMIT SHAPE (on sign-off):** (1) the sidecar format + the build + the
  query core + the tests (one commit — the core is the change surface); (2) the
  CLI flags; (3) the App integration (the build entry + the query-with-fallback);
  (4) the docs (this design + the implementation record + the measured build time
  + size for a real subset). Each with gates green BOTH configs before the push,
  `git commit -F` only, the release identity via the env-var override.**

  **THE OPEN QUESTIONS (the agent's leaning recorded for each — the user
  decides):** (1) the sidecar's position granularity — EVERY position the game
  reaches (the lean: the complete index, the ~300 B/position cost is already in
  the approved band) vs only the positions a query would ask for (impossible —
  queries are open-ended); (2) the build's variation coverage — the v2.1
  full-tree walk WITHOUT the prune (the lean: the sidecar wants ALL positions, so
  the earliest-ply prune is OFF for the build — a build-only mode, the query
  engine unchanged) vs mainline-only (cheaper but misses variation positions —
  contradicts v2); (3) the query fallback — when the sidecar is absent/stale, fall
  back to the replay scan SILENTLY (the lean: the replay is always correct, the
  sidecar is just faster) vs prompt to rebuild (the word index prompts — recorded
  as an option); (4) the filter-name namespace — the user picks the name at build
  time (the lean: `<stem>.<name>.si5posindex`, collision = overwrite-with-warning)
  vs auto-derived from the filter spec (ugly long names).**

  **NO CODE, NO COMMITS, NO PUSHES until the sign-off is recorded HERE.
  Effort: ~2 sessions (the format + build + query core is the bulk; the CLI + App
  are thin wrappers on the proven patterns).**

  **SIGN-OFF 2026-12-31 (~20:35 local, user: "All leans. Record the sign-off in
  handoff.md and start with commit 1 — format + build + query core + tests, no CLI
  yet"): ALL FOUR OPEN QUESTIONS RESOLVED AT THE AGENT'S LEANING — (1) the sidecar
  stores EVERY position the game reaches (the complete index; ~300 B/position is
  in the approved 100 MB - 1 GB band); (2) the build uses the v2.1 FULL-TREE walk
  with the earliest-ply prune OFF (a build-only all-positions mode — the sidecar
  wants every position; the QUERY engine is NOT changed); (3) the query falls back
  to the replay scan SILENTLY when the sidecar is absent/stale (the replay is
  always correct — the sidecar is just faster; a prompt-to-rebuild is recorded as
  an option, not v1); (4) the filter name is USER-PICKED at build time
  (`<stem>.<name>.si5posindex`; a collision = overwrite-with-warning). Recorded
  here BEFORE any code, per rule 1. THE COMMIT SERIES: (1) THE SIDEcar FORMAT +
  THE BUILD + THE QUERY CORE + THE TESTS (no CLI yet — the user's explicit scope);
  (2) the CLI flags; (3) the App integration; (4) the docs. START with commit 1.
  Gates green BOTH configs before the push, `git commit -F` only, the release
  identity via the env-var override.**

  **SIDECAR COMPLETE — FIVE COMMITS LANDED + THE REAL-STORE MEASUREMENT
  (2026-12-31 ~21:35 local; the corrupt-skip SPLIT OUT as its own fix commit
  at the user's request — "land the corrupt-game skip + regression test as its
  own fix commit first, then finish commit 4 with the docs"). THE COMMITS:
  `63474f5` (the core — the format + the build + the query +
  `emit_all_positions`; tests 218 -> 223), `74fb1b2` (the CLI —
  `--build-posindex` + `--find-position-indexed` with the silent replay
  fallback), `b1cb907` (the App — the "📦 Build position index…" menu entry +
  the sidecar fast path in the position-search window, both the async and the
  sync/test paths; tests -> 224), `2d4dc63` (THE FIX — the corrupt-game skip,
  split out as its own commit; tests 224 -> 225), + the docs (this record +
  docs/si5-posindex-sidecar.md). Tests 225 + 1 corpus BOTH configs, all gates
  green, CI green on all code commits. THE REAL-STORE MEASUREMENT (the
  design promised build time + size; read-only, the patched MEGA store): the
  eco=B9 subset (312,940 games) -> **24,508,840 positions in 31.8s, sidecar
  1.6 GB, query 1.e4 -> 311,303 hits in 0.002s (~1000x faster than the replay
  scan's ~2.9s for the same subset)**. **THE SIZE FINDING (recorded honestly,
  not hidden): the design's 100 MB - 1 GB band was OPTIMISTIC — a whole ECO
  letter runs ~1.5 GB (~65 B/position x ~78 positions/game); the band holds
  for SMALLER subsets (a date decade ~120 MB). The subset discipline (the
  user's "go with the subset") is what keeps it bounded — pick a subset whose
  sidecar you're willing to keep; the whole-corpus 33 GB version stays buried.**
  **THE BUG THE REAL MEASUREMENT CAUGHT (fixed + tested, SPLIT OUT as the
  fix commit `2d4dc63`): `build_posindex` treated a corrupt game as FATAL —
  the eco=B9 build DIED on game 204076's "piece index 0 not on the board"
  (the corpus's ~0.05% damage). Fixed: the build SKIPS + COUNTS corrupt games
  (the replay engine's discipline — one corrupt game must not abort a
  corpus-scale build); the regression test `build_skips_corrupt_games` smashes
  a synthetic game's blob + asserts the build survives + the good games'
  positions are present. The real build now skips 134 corrupt games in the
  eco=B9 subset and completes.** THE THREE
  TEST-CAUGHT BUGS in the core (recorded so they are not re-introduced): (1)
  the date round-trip — the serializer wrote the PACKED integer, which
  re-parsed as a different date (fixed: the HUMAN form, `unpack_date_spec`);
  (2) the iterator-consumption bug — a `for`/`break` header loop ATE the first
  position entry (fixed: the loader indexes into a collected Vec);
  (3) the clippy dead-assignment. GOTCHA recorded (read before touching
  si5_posindex.rs again): the sidecar's position KEY is the search identity
  (`normalize_position_fen`), so a sidecar hit and a replay hit CANNOT drift —
  never introduce a second normalization.**

- **V2 DESIGN — VARIATIONS IN THE POSITION SEARCH (DESIGN-ONLY, 2026-12-31
  ~19:20 local, user: "#1, design-first. Write the scope, the multi-branch hit
  rule, and the test plan into handoff.md and show it to me before any code").
  NO CODE until the sign-off is recorded HERE (rule 1). Grounded in the actual
  arena structure (si5.rs:1061-1128 — `DecodedGame { arena, mainline, ... }`,
  `TreeNode { san, children, nags }`, node 0 = root, `mainline` = the recorded
  true-chain successor per node; a variation's first move hangs off an ANCESTOR
  as an EXTRA child — the 3a wire-shape subtlety).**

  **SCOPE.** Extend `si5_position::replay_decoded` from a mainline-chain walk
  to a FULL-TREE walk: visit every arena node reachable from the root (DFS;
  each path from the root is a game line), compare every position against the
  query, and report the first (earliest-PLY) match. The pre-filter passes and
  the report shape (`find_positions`, the CLI, the App) are UNCHANGED except
  for the one pre-filter correction below. The corpus impact: 54,189 games
  (0.4%) carry variations — the other 99.6% walk exactly the chain they walk
  today, so the full-corpus scan cost is essentially unchanged (the walk for
  a variation-free game IS the chain walk). NO store writes; the SI5 triple
  stays read-only; library.db + board.rs untouched; the change is additive in
  si5_position.rs (+ its tests).

  **THE PRE-FILTER CORRECTION (the design's one real trap — recorded BEFORE
  code).** The index record's `homePawnData` (the hpSig pre-filter's input)
  and `finalMatSig` (matsig's) are BOTH derived from the game's MAINLINE —
  the writer's `update_hp_change_list` runs on the mainline replay, and the
  patch recomputes it the same way (the 3b records). A position inside a
  VARIATION can therefore have home-pawn departures (or a promotion) that the
  mainline-derived fields never recorded — so on a game WITH variations the
  hpSig early-exit (and, for a variation promotion, matsig) could produce a
  WRONG REJECTION once the replay starts visiting variations. The fix, per
  the pre-filter's own defensive rule ("a malformed derived field is a
  POSSIBLE match, NEVER a wrong rejection" — extended here to "a field that
  does not COVER the searched space is a possible match"): **a game with
  variations (the index record's has-variations flag — the 3a filter already
  reads it — VERIFIED: the 3a filter derives it from
  `Si5Entry::variation_count > 0` (si5_library.rs:401), and the entry is
  already in hand at the replay loop, so NO new index bit is needed) SKIPS
  both pre-filters and goes straight to the full-tree replay.** Cost: 54,189 games replayed without the filters — seconds, and
  it is the only way the hit set stays a SUPERSET of today's (the v2
  contract: v2 only ever ADDS hits, never removes one — the same guarantee
  3b Part 2 made for the pre-filter itself). A game without variations keeps
  both filters exactly as today.

  **THE MULTI-BRANCH HIT RULE.** One hit per GAME (the current rule — a game
  reaching the position twice is one hit), and the EARLIEST PLY wins across
  ALL branches (the current rule's natural extension: the Build-2 rule
  already says "the earliest ply of the FIRST match" — v2 widens "first
  match" from the mainline to any line). Ties (the same earliest ply reached
  on two branches) resolve to the MAINLINE branch when the position is on
  it, else the first branch in arena order (deterministic — the tests pin
  it). `PositionHit` stays `{ game, ply }` — NO new fields (the minimal
  surface; see open question 2 for the App-jump caveat).

  **THE TEST PLAN.** (1) The hand-built-arena unit test (the existing
  `replay_matches_at_the_right_ply`'s shape): a game 1.e4 e5 2.Nf3 with a
  variation 2...c5 hanging off 1...e5 — a query for the position AFTER 2...c5
  MUST be found (today it is NOT — the failing test that pins the feature);
  a query for a position ONLY on the mainline still found at the same ply as
  today (no regression); (2) the earliest-ply-wins-across-branches test (the
  position reachable at ply 4 on a branch and ply 6 on the mainline -> ply 4);
  (3) the tie-break determinism test; (4) the pre-filter-skip test: a game
  WITH variations is NEVER counted in `rejected_by_hpsig`/`rejected_by_matsig`
  even when the mainline-derived fields would reject (the synthetic-store
  test's shape — the import of a variation PGN, the report's counters);
  (5) the synthetic-store round-trip: import a PGN with a nested variation,
  `find_positions` finds the variation hit, the hit set is a SUPERSET of the
  mainline-only result on the same store (the v2 contract, asserted); (6)
  the 51-game fixture (ZERO variations — skip-if-missing): the hit counts
  are IDENTICAL to v1's (the no-regression proof on the real corpus shape);
  (7) the CORRECTED-FEN pin from today's lesson: the Carlsbad position
  (`rnbqkbnr/pp1ppppp/2p5/8/3PP3/8/PPP2PPP/RNBQKBNR b KQkq d3 0 2`) and the
  deep position (`rnbqkb1r/pppppppp/5n2/8/2PP4/8/PP2PPPP/RNBQKBNR b KQkq c3
  0 2`) pinned as test FENs with their expected plies, so a future session
  cannot rebuild a wrong FEN and chase a ghost again. Test discipline as
  usual: `unique_test_dir`, the CRLF/bracket gotchas, clippy's known lints.

  **THE COMMIT SHAPE (on sign-off):** (1) the replay engine v2 + the
  pre-filter skip + all seven tests (one commit — the engine is the whole
  change surface); (2) the docs (this design + the implementation record,
  with the measured full-corpus scan time before/after — expected ~identical).
  The CLI + App need NO change (the report shape is unchanged) — verified by
  reading, recorded. Gates green BOTH configs before the push, `git commit -F`
  only, the release identity via the env-var override.

  **THE OPEN QUESTIONS (the agent's leaning recorded for each — the user
  decides):** (1) the pre-filter skip for variation games — SKIP both
  filters (the lean: the only correct-without-recompute option; the cost is
  seconds) vs recompute hpSig per branch (over-engineering for 0.4%); (2)
  the App jump for a VARIATION hit — the hit loads the game and jumps to the
  ply; if the ply is on a variation branch, the board's jump is mainline-
  based and may land on a DIFFERENT line at that ply (the game still loads
  correctly; the board shows a legal position at that ply, maybe not THE
  queried one). Leaning: ACCEPT for v2 (the CLI is the verification surface;
  the App shows the hit list + loads the game — the jump caveat recorded in
  the docs) vs a follow-up that navigates the branch (bigger — the board has
  no variation navigation today); (3) the hit shape — keep `{ game, ply }`
  (the lean) vs a `via_variation` flag (a new field the App could show —
  recorded as v3 if wanted); (4) the tie-break — mainline-branch-wins then
  arena order (the lean: deterministic, testable) vs any-branch (non-
  deterministic across runs — rejected).

  **NO CODE, NO COMMITS, NO PUSHES until the sign-off is recorded HERE.
  Effort: ~1 session (the engine is ~40 lines of walk change + the skip;
  the tests are the bulk).**

  **SIGN-OFF 2026-12-31 (~19:30 local, user: "All leans. Record the sign-off
  in handoff.md and start with the failing test"): ALL FOUR OPEN QUESTIONS
  RESOLVED AT THE AGENT'S LEANING — (1) a game WITH variations SKIPS both
  pre-filters (hpSig + matsig) and goes straight to the full-tree replay (the
  hit set is a SUPERSET of v1's by construction); (2) the App jump for a
  variation hit is ACCEPTED as-is for v2 (the board's jump is mainline-based;
  the caveat is recorded in the docs — a variation-navigation follow-up is
  NOT part of v2); (3) the hit shape stays `{ game, ply }` (no `via_variation`
  field — a v3 candidate if ever wanted); (4) the tie-break = the MAINLINE
  branch wins, else the first branch in arena order (deterministic, pinned by
  test). Recorded here BEFORE any code, per rule 1. THE COMMIT SERIES: (1) the
  replay engine v2 (the full-tree walk + the pre-filter skip) + the seven
  tests — TEST-FIRST: the failing variation-hit test is written and confirmed
  FAILING before the engine change; (2) the docs (this design + the
  implementation record + the measured full-corpus scan time before/after).
  Gates green BOTH configs before the push, `git commit -F` only, the release
  identity via the env-var override. START with the failing test.**

  **V2 IMPLEMENTED + THE v2.1 PRUNE (2026-12-31 ~20:10 local). COMMIT 1 `b28c1ce`
  (the full-tree engine + the pre-filter skip + the 3 tests — test-first: the
  variation-hit test was written and CONFIRMED FAILING on the v1 engine before the
  change; tests 215 -> 218). THE MEASUREMENT THAT FORCED v2.1: the first v2 cut's
  full-corpus scan of the pinned 1.e4 query (ep e3) was 302.2s / 44,602 games/s —
  4.7x SLOWER than v1's 64.9s — the user: "the version 2 is much slower, not
  acceptable... maybe it is worth another look, even in the original source of
  scid5.2". THE DIAGNOSIS (the move generator / the SI5 decode were EXONERATED by
  the data — the decode path never changed between v1 and v2): the first v2 cut
  lost v1's early-exit — `best.is_some_or(...)` recorded a match but the DFS kept
  expanding EVERY node of EVERY matching game's whole tree (6.95M games x ~84
  nodes, each a position + path clone — ~580M node visits vs v1's ~7M, because
  v1 returned after ONE move on the 6.95M ply-1 matches). THE v2.1 FIX (the
  user's sign-off: "v2.1 is good go with it"): a 12-line PRUNE in `replay_decoded`
  — once a match is found at `best`, every DEEPER position can never improve it
  (the rule is EARLIEST ply), so a line at ply >= best is dead (skip its move
  parse, its compare, its whole subtree); a hard `return Some(1)` at the ply-1
  floor. Semantics-preserving: earliest-ply-wins and the mainline-first tie-break
  are unchanged; a branch match at an EARLIER ply still replaces `best`. THE
  THREE-WAY MEASUREMENT (the same pinned query, the same patched store, read-only):
  v1 — 6,949,208 matched / 64.9s / 207,780 games/s; v2-no-prune — 6,949,216 /
  302.2s / 44,602; **v2.1-pruned — 6,949,216 matched (the +8 variation-only games
  PRESERVED) / 62.6s / 215,272 games/s — the regression FULLY recovered (marginally
  faster than v1), the hit set identical to v2, the pre-filter counters byte-
  identical across all three (6,501,776 hpsig / 0 matsig / 3,453 corrupt).** THE
  GOTCHA recorded (read before touching replay_decoded again): the full-tree walk
  MUST keep an early-exit — without it every matching game costs a full-tree
  expansion (the 4.7x); the prune is `ply >= best -> continue` + the ply-1 return.
  ALSO recorded: the test-fixture traps this session hit (a variation off a BLACK
  move is a WHITE move — the first cut used `c5`, shakmaty-correctly-rejected, the
  legal `Bc4` + its probe-verified FEN replaced it; the pin test caught the
  hand-computed hpSigs — the VERIFIED ones are Carlsbad 0xE7DF (e2+d2+c7 gone —
  Black's c6 moved the c7 pawn!) and deep 0xCFFF (d2+c2 gone), the bit layout
  PROBED against hp_sig itself: a2..h2 = bits 15..8, a7..h7 = bits 7..0).**

- **SESSION CLOSEOUT 2026-12-31 (~19:00 local): the user eyeballed the rewritten
  SESSION_PROMPT.md and called the closeout DONE ("Looks right, call the closeout done").
  HEAD = `81b4b40` = origin/main, tree clean; v0.4.0 tagged + published; the word index
  built; SESSION_PROMPT.md rewritten for the next session (gitignored). Nothing pending;
  the next session reads this file + SESSION_PROMPT.md and waits for the user's word
  (rule 1).**

- **SIGN-OFF 2026-12-31 (~19:05 local, user: "Do #1. Write the failing test that
  reproduces the asymmetry first, then fix it"). THE PSEUDO-BUT-ILLEGAL-EP FIX IS
  APPROVED — TEST-FIRST: a failing test reproducing the asymmetry (a query FEN whose
  ep square is pseudo-but-illegal can never match: the query board keeps it,
  from_setup_unchecked; the game-side positions do not), THEN the fix (normalize the
  query board's ep through the same legality rule the game side uses). Scope:
  si5_position.rs's PositionQuery::new + the regression test(s); no store writes; no
  behaviour change for legal-ep or ep=- queries. Gates green BOTH configs before the
  push, `git commit -F` only, the release identity via the env-var override.**

- **THE #1 CODE-FIX SIGN-OFF IS CLOSED AS MOOT — THE ep FINDING IS RETRACTED (it was
  the agent's bad FENs, not a bug) AND THE PART 2 BASELINES ARE RECORDED AS
  UNATTRIBUTABLE (2026-12-31 ~19:10 local, user: "write that correction into
  handoff.md and close the #1 code-fix sign-off as moot"). NO CODE CHANGED — the
  position search is CORRECT as shipped in v0.4.0.** (1) **THE RETRACTION:** the
  "pseudo-but-illegal-ep queries can never match" finding recorded above is WRONG.
  A probe against the crate's OWN shakmaty 0.31 (/tmp/epprobe, throwaway) shows
  shakmaty DROPS a non-representable ep square AT PARSE TIME: the query board built
  from `... KQkq c3` renders `-` under BOTH EnPassantMode::Always and ::Legal, so
  there is NO from_setup_unchecked-vs-Legal asymmetry — a bogus-ep FEN is simply a
  question no real position answers, and the 0-hit results were CORRECT answers to
  wrong questions. (2) **THE REAL CAUSE OF THE "NON-REPRODUCTION": the agent's
  reconstruction of the two baseline positions was WRONG, in two ways.** The Carlsbad
  position after 1.e4 c6 2.d4 has ep **d3** (2.d4 is a two-square push from d2), not
  c3; and the "deep" position after 1.d4 Nf6 2.c4 was written with the wrong
  PLACEMENT (the c-pawn left on c2, the knight left on g8) — the real one is
  `rnbqkb1r/pppppppp/5n2/8/2PP4/8/PP2PPPP/RNBQKBNR b KQkq c3 0 2`. (3) **THE
  CORRECTED-FEN RE-RUN (read-only, the patched store, the v0.4.0 binary):** Carlsbad
  ep=d3 -> **430,572 matched** / 552,586 no match / 12,495,633 hpsig-rejected / 0
  corrupt, 34.0s, every hit at ply 3 (where 2.d4 lands); the deep position ->
  **1,509,522 matched** / 28,353 no match / 11,940,916 hpsig-rejected / 0 corrupt,
  16.9s, every hit at ply 3. BOTH CLEAN AND SELF-CONSISTENT (the partitions sum to
  13,478,791; the plies are right) — **the search behaves perfectly.** (4) **THE
  PART 2 BASELINES ARE UNATTRIBUTABLE — PROVEN, NOT ARGUED:** the recorded rejection
  counts differ from the corrected positions' (10,166,697 vs 12,495,633; 9,111,231 vs
  11,940,916), and **the hpsig rejection depends ONLY on the query board** — so the
  recorded numbers cannot come from the labeled positions, without any hand arithmetic.
  The recorded hpSig values confirm it: 0xF7DF is two bits off the standard start in a
  way 1.d4 Nf6 2.c4 CANNOT produce, and 10,518 hits is not what that position returns
  in this corpus (1.5M is). The Part 2 session's exact FEN strings were NEVER recorded
  and are unrecoverable; its labels ("Carlsbad", "a rare deep position") do not match
  its numbers. **THE BASELINES STAND AS RECORDED NUMBERS OF UNKNOWN PROVENANCE — do
  NOT cite them, do NOT chase them; the CORRECTED-FEN numbers above are the ones to
  use.** (5) **THE LESSON, recorded as discipline: EVERY position-search record must
  pin the EXACT FEN STRING next to its numbers** (this cost two sessions of chasing a
  non-existent bug); and a "non-reproduction" of a recorded measurement is a reason to
  re-derive the INPUT before suspecting the code. (6) The deferred-list items "the
  pseudo-but-illegal-ep finding" and "the Carlsbad/deep baseline-FEN discrepancy" are
  now BOTH CLOSED — retracted / recorded-as-unattributable respectively; neither needs
  a future sign-off. v0.4.0's code is unchanged and stands.**

- **SIGN-OFF 2026-12-31 (~18:40 local, user: "Go with your ordering: start with #3,
  then cut v0.4.0. Leave the sidecar buried and skip the v2 variations for now — record
  all three on the deferred list in handoff.md"). THE PLAN, in the user's order: (1) #3
  THE WORD INDEX OVER THE REAL MEGA STORE — run `--build-wordindex` over
  ~/chess-data/si5-mega/lumbras_mega (the code is landed + tested since 3b; this is the
  OPERATION, not new code). FAST mode is the Lumbras answer (the record: zero comments,
  zero Opening tags — fast indexes the namebase text, no decode, seconds; the index is a
  derived sidecar `<stem>.si5wordindex` next to the store, delete-and-rebuild safe, the
  store itself READ-ONLY). FULL mode is offered but NOT assumed — the user's word if
  wanted. (2) #4 THEN CUT v0.4.0 — the release ritual (version bump, changelog, tag —
  the shape to be confirmed from the repo's own history before anything is tagged).
  (3) RECORDED DEFERRALS per this sign-off: the persisted position sidecar stays BURIED
  (every measurement argues against it — 33-116 GB for a 60-157s whole-corpus scan);
  v2 variations in the position search are SKIPPED for now (the corpus is 99.6%
  variation-free — a completeness item, not a performance one). Both stay on the deferred
  list and need a fresh user word (rule 1).

- **#3 WORD INDEX OVER THE MEGA STORE — BUILT (2026-12-31 ~18:45 local). THE FAST
  BUILD RAN (the user's sign-off above): `--build-wordindex ~/chess-data/si5-mega/
  lumbras_mega` — 13,478,791 games indexed in 19.8s (681,646 games/s), 394,820 terms,
  133,274,998 postings; the sidecar `lumbras_mega.si5wordindex` (395,895,280 B — the
  3b design's ~400 MB projection confirmed); header `pgnreader-si5-wordindex v1` /
  `games 13478791` / `mode fast`. THE STORE IS UNTOUCHED (the .si5/.sg5/.sn5/sidecar/
  hashes mtimes unchanged — only the new sidecar file was written; SHA256SUMS.txt NOT
  amended — the word index is a DERIVED, rebuildable artifact, delete-and-rebuild safe,
  and the store's integrity file covers the store's own files). FULL mode NOT run (the
  Lumbras corpus has no comments/openings — the fast build is the whole meaningful
  search, as the 3b design measured). The index is keyed to the store's game count —
  any future import appends and marks it stale (the rebuild prompt handles it).

- **THE v0.4.0 RELEASE — SCOPE CHECK BEFORE THE CUT (2026-12-31 ~18:47 local). The
  user signed off "then cut v0.4.0"; the release ritual was inspected before anything
  was bumped or tagged. THE FINDING: `dist/RELEASE-NOTES-v0.4.0.md` ALREADY EXISTS
  (written 2026-12-29 ~18:38, the evening after v0.3.0 was tagged) BUT ITS CONTENT IS
  THE EVAL FARM ("Analyze library…", deep search by eval threshold, schema v6) — and
  the eval farm's commits (`b53294d`, `4d2e51d`, `213deb5`) are ALREADY INSIDE the
  v0.3.0 tag's history (they predate `3d6a41a`/`52283b8`). THE v0.3.0 NOTES do not
  mention the eval farm either. SO: the draft v0.4.0 notes describe work that already
  shipped in v0.3.0 — they are STALE and must NOT be reused as-is. WHAT ACTUALLY
  SHIPPED SINCE v0.3.0 (49 commits, `git rev-list v0.3.0..HEAD`): the SI5 database
  stack — Phase 1 the reader (`8d7112b`), Phase 2 the writer + the streaming import
  driver (`8ec8d60`, `1b74007`) + the MEGA-import fixes (`096de30`, `e021c7d`,
  `8f14759`, `bef2cb7`, `8a961b3`), the verification contract (`6c9112d` --verify-si5
  V1/V3/V4, `95b8c82` --v2-sample + --dump-game), the full sequential scan + the
  reader's nine corrupt-game panic classes (`863305c`), Phase 3a the SI5 library view
  (the HYBRID model — `520affb` facade, `c2f196d` board adapter, `8eb98a6` the games
  panel source, `d865eaa` import window + PGN export), Phase 3b the word-search
  inverted index (`2d39c68`/`9542cbe`/`90ed90d`/`9cf453b`), Phase 3c the position
  search (`aceec2c`/`53576c0`/`2a3ed94`), and the hpSig writer fix + the store patch
  + the pre-filter (`99de4c2`, `b996295`, `dbc5119`). Tests 144 -> 215 (+1 corpus).
  THE RELEASE SHAPE (the v0.3.0 pattern, to be confirmed with the user): (1) rewrite
  `dist/RELEASE-NOTES-v0.4.0.md` for the SI5 stack (the eval-farm content is wrong);
  (2) bump `Cargo.toml` + `Cargo.lock` to 0.4.0; (3) gates green BOTH configs;
  (4) `chore: release v0.4.0` via `git commit -F`; (5) the annotated tag `v0.4.0`
  (v0.2.0/v0.3.0 are both ANNOTATED — `git cat-file -t` = tag); (6) push the commit +
  the tag; (7) the GitHub release (`gh release create` — v0.3.0 has one, titled
  "v0.3.0 — the database upgrade", with the binary attached from `dist/`); (8) build
  `dist/pgnreader-0.4.0-macos-arm64` + its SHA-256 into the notes. THE USER'S WORDS
  NEEDED before the bump/tag/publish (rule 1) — the notes' content especially.

- **v0.4.0 IS CUT AND PUBLISHED (2026-12-31 ~18:48 local, the user's sign-off on the
  notes' rewrite: "Rewrite the notes for the SI5 stack — my recommendation. Skip
  folding in the eval farm; a single 'since v0.2.0' line pointing at the old notes is
  plenty"). THE RELEASE: HEAD = `2c346a4` (chore: release v0.4.0 — the version bump,
  Cargo.toml + Cargo.lock only) = origin/main, annotated tag `v0.4.0` pushed, the
  GitHub release PUBLISHED ("v0.4.0 — the SI5 release",
  https://github.com/IronChris/pgnreader/releases/tag/v0.4.0) with the binary
  `dist/pgnreader-0.4.0-macos-arm64` attached (SHA-256
  d08d530f53280550b9f4093c5b1b1fa73be279d05e6e0613141e1b47fd477618 — in the notes).
  THE NOTES: `dist/RELEASE-NOTES-v0.4.0.md` REWRITTEN for the SI5 stack (the stale
  eval-farm draft preserved as `dist/RELEASE-NOTES-eval-farm.md`, referenced by one
  line per the user's word; dist/ is gitignored — the notes live outside the repo as
  before). GATES BEFORE THE PUSH: fmt, clippy -D warnings all targets BOTH configs,
  215 + 1 corpus BOTH configs, release build + --selftest (the dist binary's own
  selftest re-run: exit 0). `git commit -F` only (the message file /tmp/release-
  v040-msg.txt); the commit was amended once to carry the release identity
  (pgnreader <dev@localhost>, matching v0.3.0 — the first cut got the auto-configured
  identity; NOTED: the repo has NO local user.name/user.email — every future commit
  in this repo needs the env-var override or a local config set). CI on the release
  commit was in_progress at session end (run 53010597880 — queued/in-progress is NOT
  failure; the previous runs were green). **v0.4.0 LEAVES THE DEFERRED LIST — the
  release ritual is done for this version. The remaining deferred items: the sidecar
  (buried), v2 variations (skipped), the pseudo-but-illegal-ep position-search
  finding (recorded, not fixed), the Carlsbad/deep baseline-FEN discrepancy (recorded,
  not chased). The next session starts from a clean slate at the v0.4.0 tag.**

- **POST-RELEASE: the sidecar gitignore check + the defensive .gitignore lines
  (2026-12-31 ~18:50 local, user-ordered: "Make sure the 396 MB sidecar is gitignored
  and won't ever get committed" -> then "Yes, add the belt-and-braces lines"). THE
  CHECK: the word-index sidecar lives at ~/chess-data/si5-mega/ — OUTSIDE the repo
  (git check-ignore: "outside repository"), so it was NEVER committable in the first
  place; no *si5wordindex* file exists anywhere in the working tree; git status
  --ignored shows only the expected entries. THE DEFENSIVE LINES (the user's word):
  `.gitignore` gains `*.si5wordindex` + `*.si5import*` (verified with check-ignore:
  all three sidecar shapes match) — so even a store copied into the tree could not
  have its sidecars committed. Commit `81b4b40` (chore: gitignore the SI5 store
  sidecars (defensive)), pushed, CI GREEN (run 53011449664, success). HEAD =
  `81b4b40` = origin/main, tree clean. (The commit carries the release identity
  pgnreader <dev@localhost> via the env-var override — the repo still has NO local
  user.name/user.email; recorded above.)

- **EYES-ON VERIFICATION OF 3a+3b+3c RUN + CLOSED (2026-12-31 ~18:35 local, user:
  "Run the eyes-on verification of 3a+3b+3c — re-run the full-corpus scans and show me the
  numbers so I can confirm before we move on", then "will go with your recommendation").
  READ-ONLY re-runs of the three recorded full-corpus position scans against the patched
  MEGA store, binary rebuilt fresh at HEAD `468e993`. THE VERDICT: **THE PIPELINE IS
  CONFIRMED SOUND — scan 1 is EXACT; scans 2/3 did not reproduce the recorded hit counts,
  diagnosed as a BASELINE-FEN discrepancy in the handoff record (the exact FENs behind the
  3b Part 2 measurements were never recorded — only the hpSig values), NOT a code
  regression.** THE NUMBERS: (1) **1.e4 (ep e3) — EXACT baseline match**: matched 6,949,208 |
  no match 24,354 | rejected by hpsig 6,501,776 (48.2%) | rejected by matsig 0 | corrupt
  3,453 — every counter identical to the Part 2 record; 64.9s / 207,780 games/s (the 60.7s
  baseline was a quieter machine; same ballpark). (2) The eco=B9 subset sanity check
  (Carlsbad ep=-): 312,940 games, 311,548 rejected by hpsig, 0.1s — the pre-filter behaves
  exactly as designed on the real store. (3) **Carlsbad (1.e4 c6 2.d4) and the deep position
  (1.d4 Nf6 2.c4) did NOT reproduce**: the recorded baselines were 2,739,102 and 10,518
  matches; this session measured ep=c3 -> 0 matches, ep=- -> 1 match (Almasi vs Epishin,
  game 11723426 ply 7) and 3 matches (games 1737180 / 6209701 / 8058469 — ALL at ply 3,
  exactly where 2.c4 lands — the search finds the position correctly; the corpus simply
  holds 3 such games, not 10,518). The hpSig values were hand-verified against the recorded
  layout (0xF7BF / 0xF7DF — the positions ARE the right ones); the handoff never recorded
  the exact FEN strings behind the Part 2 baselines, so the discrepancy is UNRESOLVABLE
  from the record — the user's decision: RECORD IT AS A BASELINE-FEN DISCREPANCY, do not
  chase it. THE PARTITIONS ARE SELF-CONSISTENT in every run (matched + no match + rejected
  by hpsig + corrupt = 13,478,791; the same query always yields the same counters). **A
  SECONDARY FINDING recorded (real, minor, NOT fixed): a query whose ep square is
  PSEUDO-BUT-ILLEGAL (e.g. 2.d4 with a pinned d2 pawn — ep c3 not actually capturable)
  can NEVER match: `PositionQuery::new` builds the query board from_setup_unchecked (the
  ep square kept) while the replay's game positions are built with EnPassantMode::Legal
  (si5.rs) — the keys can never be equal for such positions. Scan 1 is unaffected (ep e3
  is legal there) and well-formed queries are unaffected. Recorded, not a fix target —
  if it ever matters, the fix is to normalize the query board's ep through the same
  legality rule.** THE EYES-ON ITEM IS NOW DONE — it leaves the deferred list; the rest of
  the deferred menu (v2 variations, the sidecar, the word index over the MEGA store,
  v0.4.0) stands unchanged and still needs a fresh user word (rule 1). Logs: /tmp/eyes-on/
  scan123.txt + scan23_ep.txt + scan23_nodash.txt (ephemeral — the numbers above are the
  record).

- **SESSION CLOSEOUT 2026-12-31 (~18:23 local): HEAD = `468e993` =
  origin/main, tree CLEAN (NOTHING untracked, NOTHING modified — the
  previously-untracked docs/phase3b-hpsig-prefilter-proposal.md is now
  COMMITTED as `468e993` (docs: the Phase 3b hpSig pre-filter proposal,
  with its completion status banners intact — the user's decision: "Commit
  it with the status banners intact"), so it reads as a completed design
  record alongside the other phase docs. The four-commit 3b arc: `99de4c2`
  (the writer fix) -> `b996295` (Part 1, the store patch) -> `dbc5119`
  (Part 2, the pre-filter) -> `468e993` (the design record). SESSION_PROMPT.md
  was REWRITTEN for the next session (the closed-out slate: STATUS at
  `468e993`, THE TASK = NONE, the deferred menu, the 3b gotchas, the
  run/verify commands — gitignored per the convention). The repo-state
  re-confirmed for the close: HEAD == origin/main == `468e993f6a…`,
  `git status --porcelain --untracked-files=all` = 0 entries, SESSION_PROMPT.md
  + handoff.md both gitignored (.gitignore lines 13 / 6). NOTHING is
  pending; the next session reads this file + SESSION_PROMPT.md and waits
  for the user's word (rule 1).**

- **3b PART 2 COMPLETE — THE hpSig PRE-FILTER LANDED + MEASURED (2026-12-31
  ~18:15 local). THE CODE: `dbc5119` (feat: the hpSig pre-filter in the
  position search), pushed, CI GREEN. HEAD = `dbc5119` = origin/main, tree
  clean (except the untracked proposal doc). Tests 212 -> 215 (+3), gates
  green BOTH configs (215 + 1 each, fmt, clippy -D warnings both, release +
  selftest). WHAT LANDED: `RawIndex::hpsig_possible_match` (the reference's
  `hpSig_PossibleMatch`, matsig.cpp:97 — faithful: start at HPSIG_StdStart,
  clear one bit per change — two per byte, the first in the HIGH nibble —
  match on equality, the early-exit `(hpCurrent & hpSig) != hpSig`; the
  standard start matches any game); `PositionQuery` carries the query's
  hpSig (`hp_sig` over the query board); the DEFENSIVE malformed-field rule
  (a custom start skips — the reference's guard; a count > 16 half-bytes is
  malformed and passes — NEVER a wrong rejection); `find_positions` runs
  hpSig FIRST then matsig (the 3b decision 5's order); the report + the CLI
  + the App window gain `rejected_by_hpsig`. READ-ONLY — no store writes;
  the HIT SET is unchanged by construction. THE REJECTION-RATE MEASUREMENT
  ON THE PATCHED MEGA STORE (the number the 3c design deferred; read-only):
  - 1.e4 (the position after 1.e4, hpSig = 0xF7FF): 13,478,791 scanned in
    60.7s (222,145 games/s — the 3c design's ~42k/s was decode+replay+compare
    over EVERY game; the pre-filter rejects most games at the index level so
    only ~6.97M replay): matched 6,949,208 | no match 24,354 | **rejected by
    hpsig 6,501,776 (48.2%)** | rejected by matsig 0 | corrupt 3,453.
  - The Carlsbad position (1.e4 c6 2.d4, hpSig = 0xF7BF): 46.1s (292,395
    games/s): matched 2,739,102 | **rejected by hpsig 10,166,697 (75.4%)** |
    corrupt 0 — the pre-filter's rejections keep the corrupt games OUT of
    the replay entirely (the 3c scan's corrupt count was 6,533-class; here
    0 because the games that would have been corrupt were rejected first).
  - A rare deep position (1.d4 Nf6 2.c4 — hpSig = 0xF7DF): 156.6s: matched
    10,518 | **rejected by hpsig 9,111,231 (67.6%)** | corrupt 2,154.
  - The eco=B9 filtered subset (312,940 games): 2.9s — matched 311,120 |
    rejected by hpsig 531. **THE VERDICT: the hpSig pre-filter is the STRONG
    filter the 3c design predicted — it rejects 48-75% of the corpus for
    typical opening positions at the index level (no blob read), and the
    full-corpus scan is 2-3x faster than the 3c measurement (60-157s vs
    ~5.4 min) because fewer games reach the replay. The hit set is
    UNCHANGED (the pre-filter only rejects games that cannot match — the
    defensive rule guarantees no wrong rejection).** GOTCHAS recorded THIS
    session (read before touching hpsig_possible_match again): (1) the
    walk's bit indices are the XOR's LOWEST set bit (ctz) — clearing bit 5
    removes 0x0020, NOT 0x0080 (the hand-computed test walk was wrong twice
    before a python probe pinned it — the test's `after` array is now the
    probe's output: 0xFFFF, 0xF7FF, 0xF7DF, 0xF7CF, 0xE7CF, 0xE6CF, 0xE4CF,
    0xE4C7, 0xC4C7); (2) the equality check runs BEFORE the early-exit each
    step — a query equal to ANY prefix matches even if later steps would
    reject; (3) clippy fires `identity_op` on `0xFFFF & !(1 << 11)` in tests
    (use `!0x800u16`). **RELEASE-PROFILE CONFIRMATION (the user-ordered
    check, ~18:15 local: "run cargo test --release and clippy on the whole
    workspace to confirm Part 2 didn't break anything"): `cargo test
    --release` — 215 passed, 0 failed, 4 ignored + the 1 corpus test (2.9s);
    `cargo clippy --workspace --all-targets -- -D warnings` — CLEAN, both
    the default config and `--features sound` (the workspace is the single
    `pgnreader` crate — binary + tests + the corpus integration test, all
    targets, zero warnings under -D warnings). Part 2 is confirmed good in
    the release profile on top of the debug-config gates + the green CI
    runs.** **3b IS COMPLETE — BOTH PARTS LANDED. Part 1: the
    MEGA store is patched + verified (the record above). Part 2: the
    pre-filter is in. The position search is now the 3c scan + the hpSig
    pre-filter. v0.4.0 still on hold; no releases; library.db untouched.**

- **3b PART 2 SIGN-OFF 2026-12-31 (~18:00 local, user: "go on with part two
  then"): THE hpSig PRE-FILTER IS APPROVED — build it per the proposal's
  Part 2 (docs/phase3b-hpsig-prefilter-proposal.md): `hpSig_PossibleMatch`
  (matsig.cpp:97) ported into si5_position.rs, filter order hpSig FIRST ->
  matsig -> replay (the 3b decision 5), the report gains `rejected_by_hpsig`,
  the DEFENSIVE malformed-field rule (a malformed derived field is treated as
  a possible match, NEVER a wrong rejection), the custom-start skip (the
  reference's `if (!ie->GetStartFlag())`). The store is PATCHED (Part 1) —
  the prerequisite is satisfied; a fresh post-`99de4c2` import is also
  correct. Scope: si5_position.rs (the pre-filter + the counter) + the CLI
  (`--find-position` prints the new counter) + the App (the report readout);
  NO store writes (read-only); tests (the reference walk over the patched
  game 0's bytes, the early-exit, the custom-start skip, the
  malformed-field conservatism) + the rejection-rate MEASUREMENT on the
  patched store (the number the 3c design deferred). Gates green BOTH
  configs before the push, `git commit -F` only. Recorded here BEFORE any
  code, per rule 1.**

- **3b PART 1 COMPLETE — THE MEGA-STORE homePawnData IN-PLACE PATCH LANDED +
  RAN + VERIFIED (2026-12-31 ~17:55 local). THE CODE: `b996295` (feat: the
  --patch-hpsig in-place patch), pushed, CI GREEN (run 53002024527, success).
  HEAD = `b996295` = origin/main, tree clean (except the untracked proposal
  doc). Tests 207 -> 212 (+5), gates green BOTH configs (212 + 1 each, fmt,
  clippy -D warnings both, release + selftest). src/si5_patch.rs — the patch
  core: `recompute_hp_data` (the mainline replay through the FIXED writer
  logic — `update_hp_change_list` + the half-byte count; the same chain walk
  as `si5_position::replay_decoded`), `patch_store` (the 9-byte-per-record
  rewrite — byte 47 + bytes 48..56; the START-flag skip CHECKED per record;
  the corrupt-skip + count; a SINGLE pass with a progress readout — the 3b
  sign-off's decision 3), `sample_check` (the post-patch re-read ground
  truth). The CLI: `--patch-hpsig <stem>` (the .si5 opened READ-WRITE — the
  ONLY file written; the .sg5/.sn5 READ-ONLY; no config touched). `hp_sig`
  made pub in si5_writer.rs (the patch recomputes through the SAME function
  the writer uses). THE SYNTHETIC-STORE VERIFICATION (the isolated
  discipline, /tmp): the 51-game fixture imported, ALL 51 records corrupted
  to the pre-fix bytes (byte47=2, `b0 5f`), patched -> game 0 restored to
  `b5 4c 89 3d` / hp_count 8; the patched store == a FRESH IMPORT BYTE FOR
  BYTE (0 differing bytes over all 51 records); --verify-si5 V1^V3^V4 pass
  on the synthetic store. THE REAL-STORE RUN (the user's fresh word, ~17:48
  local: "Go — run it now"): 13,478,791 records in 193.6s (69,613 games/s —
  faster than the 5.4-min projection; the decode-only replay rate, no
  compare): **patched=13,472,183, start_skipped=0 (the corpus is 100%
  standard-start — measured, as the 3c probe predicted), corrupt_skipped=6,608**
  (the corpus's own damage — their bytes stay wrong but are INERT; NOTE: the
  prompt's "~6,841" was the DECODE-error count of the NIGHT scan over the
  SCID-BUILT fixture (13,479,096 games) — a DIFFERENT store; the MEGA store
  (13,478,791 — the import already skipped 305 corrupt games) has its own
  damage profile: the patch's replay failures = 6,608, and V2's independent
  decode pass over the same store found 6,533 decode errors — the 75-game
  difference is games whose decode SUCCEEDS but whose mainline REPLAY fails
  (the patch counts both classes; recorded, not a discrepancy to chase)). THE POST-PATCH VERIFICATION (all read-only):
  (1) the sample re-read check (136 records — game 0 + every 100,000th +
  the last): ALL PASSED; (2) game 0 on the REAL store: `b5 4c 89 3d` /
  hp_count 8 (was `b0 5f` / 2) — the ground truth; (3) ONLY the .si5 hash
  changed (d767146d... -> 5b6b68e1...); the .sg5 (5f403202...) + .sn5
  (139c42c2...) are BYTE-IDENTICAL pre vs post; (4) the V1^V2^V3^V4
  contract RE-RUN: V1 the count 13,478,791 exact; V4 all blobs in range +
  monotonic (last end 4,124,664,977 == the .sg5 length); V3 the 51-game
  anchor exact; V2 matched=2,998 mismatches=0 not_found=0 corrupt_both=0
  scid_errors=0 (~114s) — ALL PASS; (5) **~/chess-data/si5-mega/SHA256SUMS.txt
  ADDED** (the .si5 NEW hash + the .sg5/.sn5/sidecar/hashes — `shasum -a
  256 -c`: all 5 OK). THE MEGA STORE IS NOW PATCHED — its homePawnData is
  reference-faithful (except the 6,608 corrupt-skipped games, inert).
  **PART 2 (the hpSig pre-filter) is the NEXT step — it needs its OWN
  sign-off (the user's word) before any code; the pre-filter is now
  UNBLOCKED (the store's bytes are fixed — the prerequisite "the store's
  homePawnData must be fixed BEFORE the hpSig pre-filter is trusted" is
  SATISFIED).** GOTCHAS recorded THIS session (read before touching
  si5_patch.rs): (1) the corrupt-test's blob smash must hit the TAG-LENGTH
  byte (offset+0) — the blob starts with the 0-terminated extra-tag section,
  NOT moves (the first two cuts smashed move/end bytes that the reader's
  guards absorbed); (2) a synthetic store's game-0 blob is only ~35 bytes —
  corruption writes must not run past EOF (the .si5 grew to 57 bytes and
  the reader rejected it); (3) the writer's hp data for a 20-ply game is
  `b3 76 4d 8c` / hp_count 8 (the B900 line's 8 departures) — the test's
  expected byte was first written as 3 (the odd-count game's value).

- **3b DECISION RECORDED 2026-12-31 (~17:25 local, user: "write a prompt for
  Part 1, so i can start a clean session ,2-5 I accept"): OPEN QUESTIONS 2-5
  ACCEPTED AT THE AGENT'S LEANING — (2) the patch's shape = a CLI flag
  (`--patch-hpsig <stem>`); (3) resumability = a SINGLE pass with a progress
  readout (not checkpointed); (4) the SHA256SUMS = ADD one for the store (the
  .si5 hash changes; the .sg5/.sn5 hashes stay); (5) the filter order = hpSig
  FIRST (Part 2's concern, recorded for when Part 2 is signed off). (1) ONE vs
  TWO sign-offs: the user asked for a SINGLE Part 1 prompt -> Part 1 (the
  MEGA-store in-place patch) proceeds as its own sign-off; Part 2 (the hpSig
  pre-filter) stays DEFERRED to its own future sign-off (question 6 — the
  corrupt games skip + count — was not explicitly answered; Part 1's default is
  skip + count, the import driver's + position search's discipline, and Part 2
  is deferred anyway so it does not block). THE PART 1 PROMPT is in
  SESSION_PROMPT.md (written this session) — the user starts a CLEAN session
  from it. NO CODE, NO COMMITS, NO PUSHES, NO STORE WRITES in THIS session
  beyond the records here + SESSION_PROMPT.md + the untracked proposal doc.
  The MEGA store is UNTOUCHED (mtime 10:21); HEAD = `ead9bd5` = origin/main.
  **Part 2 (the hpSig pre-filter) is NOT started — it needs its own sign-off
  AFTER Part 1 lands + verifies (the pre-filter is meaningless on unpatched
  bytes; the 3c probe measured the unpatched bytes reject 100% of games).**

- **3b PROPOSAL DRAFTED — THE hpSig PRE-FILTER (2026-12-31 ~17:20 local, user:
  "Now draft the 3b proposal — MEGA-store in-place patch first, then the hpSig
  pre-filter. Plan, ordering, and blast-radius analysis only; no code, no writes
  to the store."). THE PROPOSAL is docs/phase3b-hpsig-prefilter-proposal.md
  (written this session, UNTRACKED awaiting the user's decision); NO CODE, NO
  COMMITS, NO PUSHES, NO STORE WRITES until the sign-off is recorded HERE (rule
  1). THE PLAN, in the user's order: PART 1 — the MEGA-store in-place patch (a
  CLI flag, e.g. `--patch-hpsig <stem>`; rewrites EXACTLY 9 bytes/record — word
  11's high byte (the half-byte count) + bytes 48..56 (the packed change list);
  the .sg5/.sn5/sidecar/hashes NEVER touched; the replay recomputes the
  departure sequence with the FIXED writer logic (~42,000 games/s measured ->
  ~5-6 min, resumable, the tree/index job pattern); corrupt games (~6,841, the
  corpus's damage) SKIP + COUNT — their bytes stay wrong but are INERT (the
  position search skips them); the post-patch sample re-read check (game 0 ->
  `b5 4c 89 3d` / hp_count 8); the V1^V2^V3^V4 contract CANNOT move (none read
  homePawnData) + a confirming re-run; ADD a SHA256SUMS for the store — the MEGA
  store has NONE (unlike lumbras-si5 / si5-fixtures / scid-src / si5-probes),
  and the .si5 hash changes. PART 2 — the hpSig pre-filter (`hpSig_PossibleMatch`
  ported into si5_position.rs, hpSig -> matsig -> replay — hpSig FIRST, the
  stronger + equally cheap filter; the report gains `rejected_by_hpsig`; the
  DEFENSIVE malformed-field rule — a malformed derived field is treated as a
  possible match, NEVER a wrong rejection; correct ONLY on a PATCHED store — on
  the unpatched MEGA store the 3c probe measured it rejects 100% of games). THE
  ORDERING IS FIXED: patch first, verify, THEN the pre-filter (the pre-filter is
  meaningless on unpatched bytes). THE BLAST RADIUS: Part 1 touches the .si5's
  derived bytes only (+ the SHA256SUMS addition — the user's word for the
  ~/chess-data write); Part 2 is additive read-only code (the hit set UNCHANGED —
  the pre-filter only rejects games that cannot match). NOT reversible trivially
  (the old bytes are overwritten) BUT the old bytes are KNOWN-WRONG + the .sg5 /
  .sn5 being untouched means the game data is fully recoverable by a rebuild from
  the PGN source. SIX OPEN QUESTIONS (the agent's leaning recorded): (1) one
  sign-off or two — TWO (the lean); (2) the patch's shape — a CLI flag (the
  lean); (3) resumability — a single pass with a progress readout (the lean);
  (4) the SHA256SUMS — add one (the lean); (5) the filter order — hpSig first
  (the lean); (6) the corrupt games — skip + count (the lean). Full plan +
  blast-radius analysis: docs/phase3b-hpsig-prefilter-proposal.md.**

- **3a-COMPLETE RECORD — THE hpSig WRITER FIX SCOPE 3a IS DONE (2026-12-31
  ~17:07 local, user-ordered: "Give me the commit hash and confirm gates were
  green on both configs before the push. Then write the 3a-complete record into
  handoff.md"). THE FIX COMMIT: `99de4c2` (fix: the SI5 writer's homePawnData
  change list — the hpSig writer fix); the docs companion: `ead9bd5`.
  GATES WERE GREEN ON BOTH CONFIGS BEFORE THE PUSH (the standing discipline —
  gates before every push — and RE-VERIFIED after the push at the user's
  request, ~17:07 local): `cargo test` 207 passed + 0 failed + 4 ignored + 1
  corpus (default features); `cargo test --features sound` 207 passed + 0 failed
  + 4 ignored + 1 corpus; `cargo fmt --check` clean; `cargo clippy --all-targets
  -- -D warnings` clean (default); `cargo clippy --all-targets --features sound
  -- -D warnings` clean; release build + `--selftest` passed; AND the
  fresh-import byte verification (game 0 -> `b5 4c 89 3d` / hp_count 8, was
  `b0 5f` / 2). CI GREEN on both commits (the docs run + the fix run — both
  success). HEAD = `ead9bd5` = origin/main, tree clean. WHAT 3a DELIVERED (the
  sign-off's scope, "all five as proposed"): the writer fix (the inverted
  packing condition in `update_hp_change_list` — the half-byte count now tracked
  by the caller; the half-byte count instead of the byte count in
  `mainline_scan`, capped at 16) + the three tests (the ground-truth game-0
  test, the odd-count test, the packing-rule test) + the opera test's cap
  <= 8 -> <= 16. Tests 204 -> 207. THE MEGA STORE untouched (the field is
  inert; mtime still 10:21). BLAST RADIUS ZERO (homePawnData is derived + never
  read by the reader / App / V1^V2^V3^V4 — verified). **SCOPE 3a IS COMPLETE.
  STILL DEFERRED (the user's word needed, rule 1): the hpSig pre-filter (3b —
  the strong filter this fix unlocks; its own design + sign-off) and the
  MEGA-store in-place patch (3b's prerequisite — "the store's homePawnData must
  be fixed BEFORE the hpSig pre-filter is trusted"). v0.4.0 on hold; no
  releases; library.db untouched; the dead index job stays dead.**

- **HPsig WRITER FIX UN-FROZEN + DESIGNED (2026-12-31 ~16:05 local, user:
  "Un-freeze the hpSig writer fix. Design it first and show me the plan — no
  code until I sign off."). THE DESIGN is docs/phase3c-hpsig-writer-fix.md
  (written this session); NO CODE until the sign-off is recorded HERE (rule 1).
  THE BUG, fully diagnosed with GROUND TRUTH (a throwaway probe at /tmp/hpdbg
  replicated the writer's VERBATIM hp_sig + update_hp_change_list and replayed
  the real game 0): TWO bugs, not one. (1) `update_hp_change_list`
  (si5_writer.rs:473)'s packing condition is INVERTED — `counts.len() % 2 == 1`
  pushes a NEW byte when the last is half-full; it must be `== 0` (the
  reference's `(hpCount & 1) == 0`). (2) `mainline_scan` (si5_writer.rs:1200)
  stores the BYTE count (`hp_changes.len()`); the reference stores the
  HALF-BYTE count (the number of changes, capped at 16) — `hpSig_PossibleMatch`
  reads it as halfbytes. GROUND TRUTH for game 0: the departure bit indices are
  [11,5,4,12,8,9,3,13] (8 changes); the reference packing is `b5 4c 89 3d` with
  hp_count=8; the writer produces `b0 5f` with hp_count=2; the MEGA store + a
  FRESH import both contain the wrong `b0 5f` (the bug is LIVE, not a
  stale-store artifact). BLAST RADIUS TODAY: ZERO — homePawnData is derived +
  never read by our reader (si5.rs:140), the App, or the V1^V2^V3^V4 contract;
  the only consumer would be the hpSig pre-filter we have NOT built. THE FIX:
  invert the packing condition + store the halfbyte count (capped 16) + the
  ground-truth tests (game 0 -> b5 4c 89 3d / hp_count 8; the odd-count test;
  the inversion regression; the opera test's `<= 8` cap becomes `<= 16`). THE
  MEGA STORE: RECOMMENDATION (the user asked for advice, ~16:30 local) = DEFER
  the store fix to the moment it is needed, then PATCH IN PLACE (not rebuild).
  Why not now: the field is INERT (read by NOTHING — the reader skips
  homePawnData at si5.rs:140, the App, --verify-si5 / --v2-sample — all verified
  not to read it, the position search uses matsig only), so fixing the stored
  bytes now changes ZERO behaviour; and it touches the read-only fixture (the
  most-verified artifact — V1^V2^V3^V4 all pass on it), so re-proving it is risk
  spent for no gain. Why patch-in-place WHEN needed (3b): it rewrites ONLY word
  11's high byte + bytes 48..56 of the .si5 (the derived home-pawn fields); the
  .sg5 (4.1 GB), the .sn5, and every other index field are UNTOUCHED (a rebuild
  rewrites all + re-interns the namebase for nothing); the patch is a bounded
  read-replay-recompute-rewrite pass; post-patch verification is cheap + targeted
  (the pre-filter's own tests + a V1^V2^V3^V4 re-run that cannot move). THE
  CAVEAT that makes deferral safe: **the store's homePawnData must be fixed
  (in-place patch) BEFORE the hpSig pre-filter (3b) is trusted** — recorded here
  AND in the design doc; as long as it is, deferring costs nothing.
  THE OPEN QUESTIONS (the agent's leaning recorded): (1) scope = the writer fix
  + tests only (3a, the lean) vs also wiring the hpSig pre-filter (3b — a new
  feature, its own design + sign-off); (2) the count fix = count the changes
  directly in mainline_scan (the lean); (3) the cap = 16 halfbytes (the
  reference's exact cap, the lean); (4) the MEGA store = leave it (inert, the
  lean); (5) tests = the ground-truth game-0 test + the odd-count test + the
  inversion regression (the lean). **NO CODE, NO COMMITS, NO PUSHES until the
  sign-off is recorded HERE (rule 1).** Full diagnosis + plan:
  docs/phase3c-hpsig-writer-fix.md.**

  **SIGN-OFF 2026-12-31 (~16:35 local, user: "Sign off — all five as proposed.
  Record the sign-off in handoff.md, then start with the writer fix. Gates green
  on both configs, then git commit -F."): ALL FIVE OPEN QUESTIONS RESOLVED AT
  THE PROPOSED ANSWER — (1) SCOPE = 3a, the writer fix + tests only, ONE commit
  (the hpSig pre-filter 3b stays deferred to its own design + sign-off); (2) the
  count fix = count the changes DIRECTLY in mainline_scan (a change_count
  incremented per change; hp_count = change_count.min(16)); (3) the cap = 16
  halfbytes (the reference's exact cap); (4) the MEGA store = LEAVE IT (defer the
  store fix to when 3b lands, then patch in place — word 11 + bytes 48..56 only;
  the prerequisite "the store's homePawnData must be fixed BEFORE the hpSig
  pre-filter is trusted" is recorded above + in the design doc); (5) tests = all
  three (the ground-truth game-0 test b5 4c 89 3d / hp_count 8, the odd-count
  test, the inversion regression) + the opera test's cap <= 8 -> <= 16. Recorded
  here BEFORE any code, per rule 1. THE COMMIT: invert the packing condition in
  `update_hp_change_list` (si5_writer.rs:473 — `counts.len() % 2 == 0` to push a
  new byte, `== 1` to OR into the last) + store the halfbyte count (capped 16)
  in `mainline_scan` (si5_writer.rs:1200) + the three tests + the opera cap fix.
  Gates green BOTH configs before the push, `git commit -F` only. The SI5 triple
  + library.db + board.rs + the 3a/3b/3c surfaces UNTOUCHED (a writer-correctness
  fix; homePawnData is derived + inert; V1^V2^V3^V4 never read it). START with
  the writer fix (commit 1).**

  **HPsig WRITER FIX LANDED 2026-12-31 (~16:57 local): TWO commits — `99de4c2`
  (the fix) + `ead9bd5` (the design doc), both pushed; HEAD = `ead9bd5` =
  origin/main, tree clean. CI was queued at push time — CHECK IT (queued is not
  failure). THE FIX (src/si5_writer.rs): (1) `update_hp_change_list`'s packing
  condition was INVERTED (it pushed a new byte when the last was half-full; the
  reference starts a new byte only on an EVEN half-byte count) — the half-byte
  count is now TRACKED by the caller (`half_count: &mut u32`, passed in +
  incremented per change — it cannot be inferred from the bytes alone, a low
  nibble of 0 being ambiguous); (2) `mainline_scan` stored the BYTE count
  (`hp_changes.len()`); it now stores the HALF-BYTE count (the reference's
  `hpCount`), capped at 16. GROUND TRUTH for game 0: 8 departures [11,5,4,12,
  8,9,3,13] -> `b5 4c 89 3d` / hp_count 8; the first cut produced `b0 5f` /
  hp_count 2 (the bug was LIVE — the MEGA store + a fresh import both had it).
  AFTER THE FIX, a fresh import produces `b5 4c 89 3d` / hp_count 8 — verified
  end-to-end. BLAST RADIUS ZERO (homePawnData is derived + never read by the
  reader / App / V1^V2^V3^V4 — verified; the only consumer would be the hpSig
  pre-filter, NOT built). THE MEGA STORE is NOT rebuilt (the field is inert; the
  prerequisite "fix the store BEFORE the hpSig pre-filter is trusted" is recorded
  — an in-place patch when/if 3b lands). Tests 204 -> 207 (+3: the ground-truth
  game-0 test, the odd-count test, the packing-rule test; the existing
  hp_change_list_records_moved_pawns test updated to the new signature; the
  opera test's cap <= 8 -> <= 16). Gates green BOTH configs (207 + 1, fmt,
  clippy -D warnings, release + selftest, + the fresh-import byte verification).
  GOTCHA recorded (read before touching update_hp_change_list again): the
  half-byte count CANNOT be inferred from the packed bytes (a low nibble of 0 is
  ambiguous: "no change" vs "bit 0") — it MUST be tracked by the caller; the
  first cut's `% 2` on the BYTE count was the bug. **STILL DEFERRED (the user's
  word needed): the hpSig pre-filter (3b — the strong filter this fix unlocks)
  + the MEGA-store in-place patch (its prerequisite). v0.4.0 on hold; no
  releases.**

- CLOSEOUT SUMMARY 2026-12-31 (~15:25 local, the user's five-line closeout,
  appended verbatim — plain text, no nested bold):
  1. Phase 3c is DONE and verified — position search over the SI5 corpus
  landed as four commits (`aceec2c` replay engine -> `53576c0` CLI
  `--find-position` -> `2a3ed94` App window -> `4360e10` docs); HEAD =
  `4360e10` = origin/main, tree clean, CI green on all four, tests 197 -> 204
  both configs, `git commit -F` only.
  2. The feature: position search IS replay (SI5 has no position index) — a
  3a-filtered subset answers in seconds, an explicit "scan everything" is
  ~5.4 min at 13.5M games behind a progress readout; the matsig pre-filter is
  the free trim; a hit is a 3a row that loads and jumps to the ply.
  3. Guarantees held: the SI5 triple is read-only (mtimes unchanged),
  library.db and board.rs untouched, the 3a/3b surfaces untouched (additive),
  the 51-game fixture + MEGA store never written; the CLI was verified against
  the real store (eco=B9 subset: 311,301 hits in 2.9 s).
  4. Frozen by your word (~15:09) — all four follow-ups deferred, do NOT start
  without a new user word, do NOT re-offer the eyes-on run unprompted: the
  hpSig writer fix, v2 variations, the persisted sidecar (option 3, ~33-116 GB),
  and the 3a+3b+3c eyes-on verification.
  5. Everything else stays as-is: v0.4.0 on hold, no releases, the dead index
  job stays dead, handoff.md (gitignored) carries the full record — a fresh
  session reads it first and finds nothing to re-derive or re-offer.

- **FINAL VERIFICATION 2026-12-31 (~15:15 local, user-ordered: "Show me git
  status, git log --oneline -6, and the latest CI run for HEAD"): PHASE 3c IS
  FULLY LANDED AND VERIFIED. git status: "On branch main / Your branch is up
  to date with 'origin/main' / nothing to commit, working tree clean". HEAD =
  `4360e10` = origin/main = origin/HEAD. THE FOUR 3c COMMITS (git log --oneline
  -6): `4360e10` (docs — the design + implementation record), `2a3ed94` (the
  App integration), `53576c0` (the CLI flag), `aceec2c` (the replay engine);
  below them `9cf453b` (the 3b tip). CI GREEN ON ALL FOUR (the latest run for
  HEAD: 52977598271, completed/success, 1m53s; also 52977301417 / 52976064539 /
  52975119376 — all success). Tests 197 -> 204 (+1 corpus), gates green BOTH
  configs throughout, `git commit -F` only. The ONLY local file differing from
  the repo is handoff.md itself (gitignored by design — the session context
  dump, never committed). **THE DEFERRAL LIST (the user's word, ~15:09 local:
  "Defer all four follow-ups") — DO NOT start any without a new user word
  (rule 1), do NOT re-offer the eyes-on run unprompted:** (1) the hpSig writer
  fix (the homePawnData encoding discrepancy stays recorded, NOT fixed; the
  matsig pre-filter is the v1 answer); (2) variations in the position search
  (v2 — mainline-only stands); (3) the persisted position sidecar (option 3,
  ~33-116 GB — stays deferred); (4) the eyes-on verification of 3a+3b+3c
  (SKIPPED for now — the CLI + App tests cover the logic headlessly).
  v0.4.0 stays on hold; no releases; library.db untouched; the dead index job
  stays dead.**

- **PHASE 3c DESIGN — POSITION SEARCH OVER THE SI5 CORPUS (DESIGN-ONLY,
  2026-12-31 ~14:25 local; NO CODE until the user's sign-off — rule 1). The
  full design is docs/phase3c-position-search.md (written this session); the
  summary + the measurements are here. The task was MEASURE-FIRST (read-only,
  no repo change) then design then STOP for sign-off. HEAD = `9cf453b` =
  origin/main, tree CLEAN and UNTOUCHED (the probe is a throwaway at
  /tmp/pos3c, built against the repo's si5.rs reader via include!; the MEGA
  store + the 51-game fixture were READ-ONLY; library.db untouched; no config
  touched).**

  **THE MEASUREMENTS (read-only probes over ~/chess-data/si5-mega/lumbras_mega,
  13,478,791 games, this session):**
  - **(a) The full-corpus replay rate:** decode-only ~107,000 games/s (the
    known baseline, re-confirmed); decode + mainline replay + position compare
    ~42,000 games/s (1M games, 23.3 s, stable). **ONE full-corpus exact-
    position query ≈ 5.4 min** (the handoff's earlier "~2-4 min" was
    optimistic; the compare roughly halves the decode rate). ~84 plies/game;
    ~1.13 billion position compares per full query. Mainline-only (the
    corpus is 99.6% variation-free — only 54,189 games carry any).
  - **(b) The filtered-subset replay (the 3a filters select the set):**
    `result=1,eco=B9` (102,889 games) ~10 s; `eco=B9` (312,940) ~13 s; date
    2010 (424,138) ~9.5 s; `result=1,eco=B9,date 2010-2012` (11,906) ~1.5 s.
    **A realistic filtered subset replays in ~1.5-13 s — seconds, not
    minutes.** The index scan itself is ~0.35 s at corpus scale (38-40M
    records/s). The name search composes naturally (player -> indices ->
    replay those).
  - **(c) The matsig / hpSig pre-filter (the SCID reference's speedups,
    tkscid.cpp:7540):** the index-record pass is ~0.07 s (190M records/s —
    FREE next to any replay). **matsig_isReachable: 99.42% pass** (rejects
    only 0.58% — a WEAK filter for a mid-game query, but cheap and never
    wrong). **The hpSig check is BROKEN in the current store** (FINDING:
    the index record's homePawnData change list does not decode consistently
    — the writer stores the BYTE count, the reference's hpSig_PossibleMatch
    reads a HALF-BYTE count; the decoded bits do not match the game's actual
    pawn departures. A writer-side issue, recorded NOT fixed — 3c must NOT
    build on this field. The matsig check does NOT depend on it.).
  - **(d) The persisted position sidecar (option 3) size projection:** over a
    102,889-game subset — 78.7 positions/game, 1.56 positions per distinct
    position. Compact sidecar ~2,466 B/game; with FENs+hashes ~8,634 B/game.
    **Corpus projection (LINEAR, an UPPER bound): compact ~33 GB, with
    FENs+hashes ~116 GB** (the library's measured positions table: ~330 GB at
    this scale — the sidecar is 3-10x leaner but still tens-to-hundreds of GB
    on a 186 GiB-free volume). The build is a full replay pass (~5.4 min, one
    time).

  **THE PROPOSED SHAPE — THE HYBRID (the agent's leaning, NOT decided):**
  default to **option 2 (filtered-subset replay, seconds)**, with an explicit
  **"scan everything" (option 1, ~5.4 min, the tree/index job pattern + the
  progress window)** as the opt-in complete path; the **matsig pre-filter** as
  the free trim (the hpSig pre-filter blocked on the writer fix); **option 3
  (the persisted sidecar, 33-116 GB) DEFERRED** — the measurements say subsets
  are fast and the whole-corpus scan is minutes, so 33-116 GB of derived disk
  + a build + staleness is not justified until a whole-corpus millisecond
  query becomes a real need. The hit IS a 3a row (click loads + jumps to the
  ply, Build 2's machinery). NO new persistent artifact, NO disk cost.

  **THE SIX OPEN QUESTIONS (the agent's leaning recorded for each — the user
  decides):** (1) the default mode: filtered-subset (the lean) vs full-scan;
  (2) the query surface: a dedicated "🔍 Position search…" window (the lean —
  Build 2's shape, a FEN box + the current-position pre-fill) vs a filter-box
  toggle; (3) the pre-filter: matsig only (the lean) vs matsig+hpSig (blocked
  on the writer fix); (4) variations: mainline-only (the lean) vs also
  variations (v2); (5) the sidecar: DEFERRED (the lean) vs built now;
  (6) the hpSig writer finding: a separate follow-up (the lean) vs part of 3c.

  **THE COMMIT-SERIES SHAPE (on sign-off — the 3b pattern):** (1) the replay
  engine + the position-compare core + the matsig pre-filter + tests; (2) the
  headless CLI flag (`--find-position <stem> <fen> [filter]`, read-only);
  (3) the App integration (the window + the job pattern + the jump); (4) the
  docs. Each with gates green BOTH configs before the push, `git commit -F`
  only. **THE GUARANTEES (unchanged):** the SI5 triple read-only; library.db
  untouched; board.rs untouched (Build 2's SQLite position search stays);
  the 3a/3b surfaces untouched (additive); the read-only fixture discipline.

  **NO CODE, NO COMMITS, NO PUSHES until the sign-off is recorded HERE
  (rule 1).** Full design + every number: docs/phase3c-position-search.md.

  **SIGN-OFF 2026-12-31 (~14:30 local, user: "all six leaning"): ALL SIX OPEN
  QUESTIONS RESOLVED AT THE AGENT'S LEANING — (1) the default mode =
  FILTERED-SUBSET replay, with an explicit "scan everything" opt-in (the tree/
  index job pattern + the progress window, ~5.4 min); (2) the query surface =
  a DEDICATED "🔍 Position search…" window (Build 2's shape — the FEN box +
  the "use current board position" pre-fill + the filter row + the progress
  window for the full scan); (3) the pre-filter = MATSIG ONLY for v1 (the
  hpSig pre-filter stays blocked on the writer fix — a separate follow-up);
  (4) VARIATIONS = mainline-only for v1 (variations recorded as v2 — the
  corpus is 99.6% variation-free); (5) the persisted sidecar (option 3) =
  DEFERRED (the measurements: subsets are seconds, the whole-corpus scan is
  minutes — 33-116 GB of derived disk is not justified yet); (6) the hpSig
  writer finding = a SEPARATE FOLLOW-UP (out of 3c's read-path scope; 3c does
  not need it — the matsig check is enough for v1). Recorded here BEFORE any
  code, per rule 1. THE COMMIT SERIES FOLLOWS THE 3B PATTERN: (1) the replay
  engine + the position-compare core (the Build-2 normalization: the FEN's
  first four fields — placement, side, castling, ep; the counters excluded) +
  the matsig pre-filter + tests (a synthetic store + the 51-game fixture,
  skip-if-missing); (2) the headless CLI flag `--find-position <stem> <fen>
  [filter]` (read-only store, the isolated discipline); (3) the App
  integration (the window + the job pattern + the jump — the hit IS a 3a row,
  Build 2's load-and-jump machinery); (4) the docs. EACH with gates green
  BOTH configs before the push, `git commit -F` only. THE GUARANTEES STAND:
  the SI5 triple read-only; library.db untouched; board.rs untouched (Build
  2's SQLite position search stays as-is); the 3a/3b surfaces untouched
  (additive); the read-only fixture discipline. START with the replay engine
  (the core — everything else builds on it).**

  **3c COMMIT 1 LANDED 2026-12-31 (~14:42 local): `aceec2c` (pushed; CI was
  queued at push time — queued is not failure; the previous runs were green).
  HEAD = `aceec2c` = origin/main, tree clean. `src/si5_position.rs` — the
  replay engine: `PositionQuery::new` (the Build-2 normalization — the FEN's
  first four fields, the counters excluded — the same identity the SQLite
  library uses), `replay_decoded`/`replay_mainline` (decode + shakmaty
  replay + compare, the 1-based ply of the FIRST match, corrupt games
  skipped + counted), `RawIndex::matsig_reachable` (the reference's
  matsig_isReachable faithfully, promotion flags included — reject when the
  query has LESS material than the game's FINAL position; a pure index-record
  check, ~0.07 s over the whole 13.5M index), `find_positions` (the scan +
  the progress tick + the report). Tests 197 -> 203 (+6): the normalization,
  the query, the matsig pre-filter (the direction + the promo/uppromo/start
  flags), the replay core, the synthetic-store round-trip, the 51-game
  fixture (skip-if-missing). Gates green BOTH configs (203 + 1, fmt,
  clippy -D warnings, release + selftest). GOTCHAS recorded THIS session
  (read before touching si5_position again): (1) the matsig check's direction
  — it rejects when the QUERY has LESS material than the FINAL (the game
  would have to GAIN material); a query with MORE is fine (the game can lose
  pieces after the query) — the test's first cut had it backwards; (2) the
  replay's chain walk starts at `arena[0].children.first()` — a hand-built
  test arena MUST list the root's child (the first cut's empty root gave an
  empty chain); (3) `Si5Entry` has NO `Default` (construct it field-by-field
  in tests); (4) clippy 1.101 fires `needless_borrow` on
  `&Chess::default().board()` and `manual_impl_of_is_multiple_of` on
  `x % n == 0` — both fixed.**

  **3c COMMIT 2 LANDED 2026-12-31 (~14:48 local): `53576c0` (pushed; CI on
  commit 1 `aceec2c` is GREEN — run 52975119376, success, 2m15s; commit 2's
  run was queued at push time — queued is not failure). HEAD = `53576c0` =
  origin/main, tree clean. `--find-position <stem> <fen> [filter-spec]` —
  the headless position search (the matsig pre-filter + the replay over the
  survivors, a printed progress tick, the report). The filter-spec (the 3a
  filters, comma-separated key=value: result / eco / from / to / var / cmt)
  selects the replay SUBSET (option 2 — seconds); without it the WHOLE store
  is scanned (option 1 — ~5.4 min at 13.5M). `Si5Store::matching_indices`
  (si5_library.rs) — the filtered-subset index scan (reused by the App
  integration, commit 3). VERIFIED ON THE REAL MEGA STORE (read-only): the
  eco=B9 subset (312,940 games) + the position after 1.e4 -> 311,301 hits in
  2.9s; a RARE deep position + eco=B9 -> 2 hits in 11.2s (27,834 games/s —
  the full replay cost). Tests 203 + 1 both configs (the matching_indices
  assertions live in the existing synthetic-store test). Gates green BOTH
  configs (fmt, clippy -D warnings, release + selftest). The SI5 triple is
  READ-ONLY; library.db + board.rs untouched; the 3a/3b surfaces untouched.
  NEXT: the App integration (the "🔍 Position search…" window + the job
  pattern + the jump — the hit IS a 3a row, Build 2's load-and-jump
  machinery), then the docs.**

  **3c COMMITS 3 + 4 LANDED 2026-12-31 (~14:57 local): COMMIT 3 `2a3ed94`
  (pushed; CI was queued at push time — queued is not failure; commits 1 + 2
  were GREEN — run 52975119376 on `aceec2c`). HEAD = `2a3ed94` = origin/main,
  tree clean (except the untracked docs/phase3c-position-search.md, which
  commit 4 lands). COMMIT 3 — the App integration: the "🔍 Position search…
  (SI5 corpus)" window (Build 2's shape — the FEN box + the current-position
  pre-fill + the filter-spec box + the progress readout + the results list;
  a hit click LOADS the game and JUMPS the board to the ply), on the tree/
  index job pattern (own thread, the typed `PositionSearchMsg` channel — Tick/
  Done/Failed, the frame-loop poll, `catch_unwind`). `start_si5_position_search`
  + `poll_si5_position_search` + `finish_si5_position_search` + the sync twin
  `run_si5_position_search_sync` + `load_and_jump_si5_to_ply`. The filter-spec
  parser (`parse_filter_spec` + `pack_date_spec`) MOVED into si5_library.rs
  (shared by the CLI + the App — one definition). The menu entry "🔍 Position
  search… (SI5 corpus)" in the 📂 File menu's SI5 section. Tests 203 -> 204
  (+1: `si5_position_search_sync_finds_and_jumps` — the sync scan finds the
  game, resolves the rows, the eco=B9 no-match errors, the load-and-jump lands
  the board on the ply). COMMIT 4 — the docs: docs/phase3c-position-search.md
  gains the § THE IMPLEMENTATION section (the commits, the six answers, the
  guarantees, the recorded follow-ups). Gates green BOTH configs (204 + 1,
  fmt, clippy -D warnings, release + selftest). GOTCHAS recorded THIS session
  (read before touching si5_position / the position-search window again):
  (1) `parse_filter_spec` lives in si5_library.rs (NOT main.rs) so the App +
  the CLI share ONE definition; (2) the position-search worker carries only
  the indices + plies — the hit ROWS (the player/result labels) are resolved
  on the App thread when the result lands (the worker must not touch the
  store's namebase); (3) clippy 1.101 fires `collapsible_if` on a nested
  `if x { if y { } }` — the tick-send guard is collapsed.
  **PHASE 3c IS COMPLETE — ALL FOUR COMMITS LANDED (`aceec2c`, `53576c0`,
  `2a3ed94`, + the docs). Tests 197 -> 204. The position search IS replay
  (SI5 has no position index): a filtered subset is seconds, the whole corpus
  ~5.4 min at 13.5M games. The SI5 triple read-only; library.db + board.rs
  untouched; the 3a/3b surfaces untouched (additive). CI GREEN ON ALL FOUR
  (runs 52975119376 / 52976064539 / 52977301417 / 52977598271 — all success).
  **USER DECISION 2026-12-31 (~15:09 local, user: "Defer all four follow-ups:
  no hpSig writer fix, no v2 variations, sidecar stays deferred, skip the
  eyes-on run for now"): ALL FOUR 3c FOLLOW-UPS ARE DEFERRED — (1) the hpSig
  writer fix: DEFERRED (the homePawnData encoding discrepancy stays recorded,
  NOT fixed; the matsig pre-filter is the v1 answer); (2) variations in the
  position search (v2): DEFERRED (mainline-only stands); (3) the persisted
  position sidecar (option 3, ~33-116 GB): STAYS DEFERRED; (4) the eyes-on
  verification of 3a+3b+3c: SKIPPED for now (the CLI + App tests cover the
  logic headlessly; do NOT re-offer unprompted). DO NOT start any of these
  without a new user word (rule 1).** v0.4.0 stays on hold; no releases.**

- **CI VERDICT 2026-12-31 (~13:45 local, user-ordered read-only check): ALL FOUR 3b
  COMMITS ARE GREEN ON CI. Run 52965318064 on `9cf453b` (the 3b commit-4 tip): completed /
  SUCCESS, the single "fmt / clippy / doc / test" job success, 12:33:04 -> 12:35:11 UTC
  (~2 min — the congested-pool era is over). With runs 52960585851 (`2d39c68`),
  52963733473 (`9542cbe`) and 52964416428 (`90ed90d`) also success, the Phase 3b series
  (the word-search inverted index, four commits, tests 190 -> 197) is fully landed AND
  CI-confirmed; the local gates had been green both configs throughout (the authority).
  Nothing re-run or triggered — the check was read-only (`gh run view`).

- **VERIFICATION CONTRACT RE-CONFIRMED ON THE 3b BINARY (2026-12-31 ~13:36-13:40 local,
  user-ordered, read-only): `--verify-si5 ~/chess-data/si5-mega/lumbras_mega
  ~/chess-data/si5-fixtures/lumbras_first51.pgn 51` — exit 0, ALL CHECKS PASSED (V1 the
  count 13,478,791 exact; V4 all blobs in range + monotonic, last end 4,124,664,977 == the
  .sg5 length; V3 the 51-game anchor mainline-for-mainline + tags). THEN `--v2-sample
  ~/chess-data/si5-mega/lumbras_mega ~/chess-data/lumbras-si5/LumbrasGigaBase_OTB
  ~/chess-data/si5-fixtures/v2-corrupt-indices.txt` — exit 0, matched=2,998 mismatches=0
  not_found=0 corrupt_both=0 scid_errors=0 in 116 s (the content index over the whole new
  store: 13,363,912 distinct keys + 108,346 duplicate keys + 6,533 decode errors recorded,
  non-fatal by design; the sample is 2,998 of 3,000 — the end window's last indices are
  corrupt, skipped by the union rule). THE FULL CONTRACT V1^V2^V3^V4 now stands
  re-confirmed on the binary that carries 3b (`9cf453b`). **THE CORRUPT-INDICES FIXTURE IS
  NOW PERSISTENT** (it lived only in /tmp before — ephemeral): `~/chess-data/si5-fixtures/
  v2-corrupt-indices.txt` (6,841 lines, one index per line, the fixture scan's list; the
  last index 13,478,588 is the known "null coup" game), SHA-256
  `8bb374a0a6939bf160408773bb1f53e7c716f9322e9381d606d807937d2a4fbd`, listed in the
  directory's SHA256SUMS.txt (the first-51 fixture's line untouched — appended after;
  `shasum -a 256 -c` over the file: both OK). The /tmp original was LEFT IN PLACE (a copy,
  not a move — deletion needs the user's word). THE EXACT RE-RUN COMMAND (read-only,
  ~2 min — it streams the whole new store for content alignment):
  ```sh
  ./target/release/pgnreader --v2-sample ~/chess-data/si5-mega/lumbras_mega \
      ~/chess-data/lumbras-si5/LumbrasGigaBase_OTB \
      ~/chess-data/si5-fixtures/v2-corrupt-indices.txt
  ```

- **PHASE 3b IS COMPLETE — THE WORD-SEARCH INVERTED INDEX LANDED (2026-12-31 ~13:35 local).
  HEAD = `9cf453b` = origin/main, tree clean. FOUR commits, all gates green both configs,
  tests 190 -> 197 (+7): `2d39c68` (commit 1 — the tokenizer + the posting-file format +
  `build_fast` + the `WordIndex` reader + the hidden `--build-wordindex` CLI flag), `9542cbe`
  (commit 2 — `build_full`: one decode pass, the extra blob tags + the comments + the Opening,
  the per-name token memo keyed (slot, name id), corrupt games skipped + counted, the bounded
  `limit` param; the CLI grows `--full [limit]`), `90ed90d` (commit 3 — the query path + the UI
  mode toggle: the 🔎 Name <-> 🔤 Word toggle on the 3a filter row, the lazy index load, the
  stale check + the rebuild prompt, the match count in the header, the hits ARE 3a rows — NO
  new board path), `9cf453b` (commit 4 — the in-app build job: "🔤 Build word index…" (fast +
  full) in the 📂 File menu, the tree/index job pattern — own thread/channel, the frame-loop
  poll, `catch_unwind`, the sync twin `build_si5_wordindex_sync`, the typed `BuildProgress`
  channel, `build_fast` grows the `limit` param too). CI: commits 1-3 GREEN; commit 4 was
  queued at session end (run 52965318064 — check it; queued is not failure).
  **GOTCHAS recorded THIS session (read before touching si5* again):** (1) `WordIndex::query`'s
  `limit` is LITERAL — the App must pass `usize::MAX` for "uncapped" (the name-search path's
  `0` is its ignored `_limit` param; passing 0 to the word query returns NOTHING — it cost a
  test cycle); (2) clippy's `bool_assert_comparison` fires on `assert_eq!(x, true)` in tests;
  (3) the builder's progress channel is typed (`BuildProgress::Tick/Done`) — the worker's
  result rides a SEPARATE channel relayed into one `WordIndexBuildMsg` (a tick can never
  masquerade as a result); (4) the full build's memo is keyed (slot, id) — the five namebase
  slots can reuse the same id value.
  **NOT DONE (needs the user's word — rule 1):** the optional eyes-on verification of 3a + 3b
  (isolated config, the Lumbras store, browse / name search / word search / load / build the
  index); the word index has NOT been built over the real MEGA store (the CLI is ready —
  fast = seconds, full = minutes; the user may never build it for Lumbras — no comments,
  no openings); stemming + BM25 ranking are recorded v2. v0.4.0 stays on hold; no releases;
  library.db untouched; the dead index job stays dead. Full record: SESSION_REPORT.md
  (gitignored).

- **PHASE 3b DESIGN — THE WORD-SEARCH INVERTED INDEX (DESIGN-ONLY, 2026-12-31 ~12:05 local;
  NO CODE until the user's sign-off — rule 1). The user: "Now design 3b — the word-search
  inverted index. Design-first, no code: put the design in handoff.md and stop for my
  sign-off."**

  **THE MEASUREMENTS THAT GROUND IT (read-only, 2026-12-31 ~12:02, the corpus PGN's first
  64 MB sample — 60,772 games):**
  - **The Lumbras corpus has ZERO comments and ZERO Opening tags** (0 `{...}` brace comments,
    0 `[Opening ...]` tags in the sample). "Word search over comments/openings" is therefore
    MOOT FOR THIS CORPUS — the design is built for the GENERAL case (any SI5 store; annotated
    collections WITH comments/openings are where it pays) and is OPTIONAL PER STORE.
  - The searchable natural-language text is the **tag values** (~203 B/game: Event / Site /
    player names / Round — which the **3a name search ALREADY covers** via the namebase → id →
    index scan, seconds, no decode). The extra tags are mostly **IDs/numbers** (Source,
    DeduplicatorId, IdentityEvidence*, FideIds, Elo, ECO — ~86 B/game of little search value).
  - Movetext alpha tokens: ~66/game but only ~373 distinct (SAN — not word-searchable text).
  - **HONEST CONCLUSION FOR LUMBRAS:** a full inverted index adds LITTLE over the 3a name
    search (no comments, no openings, extra tags are IDs). The feature exists for the general
    case + is built ON DEMAND per store; the user may never build it for Lumbras. RECORDED, not
    hidden — the design does not oversell it.

  **SCOPE (what 3b delivers, on sign-off):** a PERSISTED inverted index over each game's TEXT
  — the tag values (standard + extra) + the comments (when present) + the Opening (when
  present) — tokenized, stored as term → posting-list(game indices), built ONCE per store by a
  resumable background job, queried in milliseconds. The index is a DERIVED, REBUILDABLE
  artifact (a sidecar next to the store — NEVER inside the SI5 triple, which stays read-only;
  delete + rebuild is always safe). Word search reuses the 3a row rendering + board loading.

  **WHAT TEXT TO INDEX (the tokenizer's input):**
  - The standard tags (Event / Site / White / Black / Round) + the EXTRA blob tags (Opening,
    Annotator, Variation, Source, … whatever carries text) + the COMMENTS (the reader's
    `DecodedGame::comments`).
  - Tokenizer: lowercase, Unicode word boundaries, drop tokens < 2 chars, an optional stopword
    list (the / a / and / of …). Stemming is OUT of scope for v1 (recorded — "opened" ≠ "open"
    is a v2 question; the stopword list + substring fallback cover most of it).

  **THE TWO BUILD MODES (the design's key lever — measured):**
  - **FAST build (no decode):** index ONLY the namebase text (Event / Site / players / Round).
    NO blob read — the namebase + index suffice. Seconds at corpus scale. **For Lumbras this is
    the WHOLE meaningful search** (the extra tags are IDs; there are no comments/openings).
  - **FULL build (one decode pass):** index everything textual — the extra blob tags + the
    comments + the Opening. Requires a blob read per game (`read_game` — the tags + comments
    live in the blob), i.e. a full sequential decode (~134 s for Lumbras, measured at ~100k
    games/s). Minutes, one time. **This is the mode that matters for annotated stores** (the
    comments are the real payload).
  - The build job offers BOTH: fast by default, full on demand (the picker / a menu toggle).

  **STORAGE FORMAT (the lean — recorded, the user decides):** a LINE-BASED, TERM-SORTED posting
  file `<stem>.si5wordindex` next to the store (matches the sidecar discipline —
  human-readable, append-friendly DURING the build, sorted + delta-varint-indexed at the end):
  - Per term: the term, then its posting list — the game indices in INCREASING order (the build
    walks games in index order, so postings are already sorted), DELTA-ENCODED + varint (the
    index grows slowly within a term → ~2-4 B/posting), + a per-posting term frequency (1-2 B).
  - A term dictionary: term → (offset, length) of its posting list (binary-searchable). The
    dictionary is small (~25k distinct terms in the 64 MB sample → ~100k corpus-wide → a few MB).
  - **Size estimate (Lumbras FAST build):** ~13.5M games × ~10 namebase tokens = ~135M postings
    × ~3 B ≈ **~400 MB** (fits the 182 GiB free easily). A FULL build on a comment-heavy store
    is several× larger — recorded, and the reason the index is OPTIONAL + rebuildable.
  - ALTERNATIVE considered: a separate SQLite FTS5 file (the library already uses FTS5). REJECTED
    for v1 — it would put a second SQLite dependency path next to the SI5 store and blur the
    hybrid separation; the line-based file has NO dependencies and matches the sidecar pattern.
    (Recorded as the alternative, not chosen.)

  **THE BUILD JOB (the tree/index job pattern):** a resumable background worker (own thread, own
  channel, the frame-loop poll, windowed commits, `catch_unwind`). It walks the store's games in
  index order, tokenizes each game's text (fast mode: namebase only; full mode: `read_game` per
  game), accumulates the postings, and writes the sorted posting file + dictionary at the end.
  Resumable via a sidecar marker (the games-done count). Progress in a window (the count + the
  mode). The job is the SAME shape as "📊 Index library" / "📦 Build move tree" — reuse the
  pattern, not the code.

  **THE QUERY PATH:** the 3a games panel (Si5 mode) grows a WORD-SEARCH mode — the filter box
  gains a mode toggle (name search ↔ word search) OR a dedicated "🔤 Word search" window (the
  lean: a mode toggle on the existing box — fewer new surfaces). Query → tokenize → look up each
  term's posting list → COMBINE (the lean: AND by default — every term must match — with an OR
  fallback + a match count) → RANK (v1: simple — the count of matched query terms, then total
  term frequency; BM25/TF-IDF is a recorded v2 refinement) → game indices → **reuse the 3a row
  rendering + the board adapter** (a word-search hit IS a 3a row; clicking loads it exactly as
  a name-search hit does). NO new board path.

  **INVALIDATION + SAFETY:** the index is keyed to the store (its stem + game count). If the
  store changes (an import appends games), the index is STALE → mark it stale (the sidecar
  records the game count it was built for; a mismatch = stale) + offer a rebuild. The index is
  REBUILDABLE and DERIVED — it is never a source of truth; deleting it is always safe; the SI5
  triple is never touched by the build (the index is a SEPARATE sidecar file). The read-only
  fixture discipline holds.

  **WHAT 3b DOES NOT TOUCH (the guarantees):** the SI5 reader/writer encoding (the index is a
  CONSUMER of the reader, like 3a); the SI5 triple files (read-only); library.db; board.rs (the
  word-search hit reuses the 3a board path); the 3a name search / filter / browsing (word search
  is an ADDITIVE mode beside them).

  **THE OPEN QUESTIONS (for the sign-off — the agent's leaning recorded for each):**
  1. **Build scope:** fast (namebase text, no decode, seconds) / full (extra tags + comments, one
     decode pass, minutes) / BOTH (fast default, full on demand)? **Leaning: BOTH** — fast is the
     Lumbras answer, full is the annotated-store answer; the picker chooses.
  2. **Storage format:** the line-based sorted posting file (the lean — no deps, sidecar
     discipline) vs a separate SQLite FTS5 file? **Leaning: the line-based file.**
  3. **Query semantics:** AND (all terms) / OR (any term) / ranked? **Leaning: AND by default +
     an OR fallback + a match count; v1 ranking = matched-term count + total tf.**
  4. **Index location:** a sidecar `<stem>.si5wordindex` next to the store (the lean) vs a cache
     dir? **Leaning: the sidecar next to the store** (it travels with the store; rebuildable).
  5. **UI:** a mode toggle on the existing 3a filter box (the lean — fewer surfaces) vs a
     dedicated "🔤 Word search" window? **Leaning: the mode toggle.**
  6. **Stopwords / stemming:** a stopword list in v1 (the lean: yes, a small one) + stemming OUT
     of v1 (recorded as v2)? **Leaning: stopword list yes, stemming no (v1).**

  **EFFORT ESTIMATE:** the build job (fast + full modes, resumable, the posting-file writer): ~2
  sessions. The query path (tokenize, posting lookup, combine, rank, the 3a integration): ~1
  session. The UI (the mode toggle / window, the match count, the stale-rebuild prompt): ~1
  session. Tests (the tokenizer, the posting round-trip, the build on a synthetic store, the
  query combine/rank, the stale detection): ~1 session. **Total ~5 sessions**, each its own
  commit series + gates + soak, per the standing discipline.

  **NO CODE UNTIL THE USER'S WORD.** The measurements above are recorded so the next session does
  not re-derive them; the design is complete pending the six answers. On sign-off: record it HERE
  before any code (rule 1), then start with the build job (the fast mode first — it is the
  Lumbras answer and the simpler half).

  **SIGN-OFF 2026-12-31 (~12:10 local, user: "Your leans are fine on all six — record the
  sign-off in handoff.md and start 3b with the index builder + tests. Gates before every push,
  git commit -F only"): ALL SIX OPEN QUESTIONS RESOLVED AT THE AGENT'S LEANING — (1) BOTH build
  modes (fast default, full on demand); (2) the line-based sorted posting file (NOT a SQLite
  FTS5 file); (3) AND-default query + OR fallback + match count, v1 ranking = matched-term count
  + total tf; (4) the sidecar `<stem>.si5wordindex` next to the store; (5) the UI = a mode toggle
  on the existing 3a filter box; (6) a stopword list YES, stemming OUT of v1 (recorded as v2).
  Recorded here BEFORE any code, per rule 1. THE FIRST COMMIT: src/si5_wordindex.rs — the
  tokenizer + the posting-file format + the FAST builder + the reader + its tests (the builder
  first — the Lumbras answer and the simpler half); then the hidden `--build-wordindex <stem>`
  CLI flag; the UI (the mode toggle) + the query path are LATER commits of the same series.
  Gates before EVERY push; git commit -F only.**

  **3b COMMIT 1 LANDED 2026-12-31 (~13:00 local): `2d39c68` (pushed; CI was
  queued at push time — queued is not failure). HEAD = `2d39c68` =
  origin/main, tree clean. `src/si5_wordindex.rs` — the tokenizer (lowercase,
  Unicode boundaries, < 2-char + stopword drop; stemming out of v1), the
  line-based term-sorted posting-file format (`pgnreader-si5-wordindex v1` +
  the `games` stale header + the `mode` + TAB-separated delta-encoded postings
  with per-posting tf), `WordIndex` (load/save/`is_stale_for`/`query` —
  AND-default intersect + OR fallback + the matched-term-count-then-tf
  ranking), `build_fast` (the namebase text only, NO blob read — the Lumbras
  answer), and the hidden `--build-wordindex <stem>` CLI flag (headless, the
  store READ-ONLY, the index a separate derived sidecar). Tests 190 -> 195
  (+5): the tokenizer, the posting round-trip, the stale detection, the query
  AND/OR/ranking, the fast build over a synthetic store. Gates green both
  configs (one sound-config chess960 test flaked under parallel load — the
  known PRNG race, passes in isolation + on rerun; unrelated). **NEXT in the
  3b series (each its own commit + gates): the FULL build (the extra blob
  tags + comments, one decode pass — the annotated-store answer), then the
  query path + the UI mode toggle on the 3a filter box, then the build job
  in the App (the tree/index job pattern, resumable, the stale-rebuild
  prompt). The index is DERIVED + REBUILDABLE — never a source of truth; the
  SI5 triple is never touched.**
- **PHASE 3a LANDED 2026-12-31 (~11:27 local): THE SI5 LIBRARY VIEW IS IN.
  HEAD = `26328f7` = origin/main, tree clean, CI green on commits 1-3 (commit 4 +
  the design doc were queued at push time — queued is not failure). The HYBRID
  model (the user's sign-off): SI5 = the corpus, SQLite = the user's library,
  library.db UNTOUCHED, nothing that works today breaks. FIVE commits, all gates
  green both configs, tests 183 -> 190 (+7): `520affb` (the si5_library.rs facade
  — Si5Store/Si5Row/Si5Filter/find_by_name/page/page_filtered/filter_count + the
  eco_string inverse), `c2f196d` (THE BOARD ADAPTER — `decoded_to_pgn_game`:
  DecodedGame -> PgnGame so the EXISTING board loads corpus games with ZERO board.rs
  changes; the linchpin; the wire-shape subtlety — a variation's first move hangs
  off the move it REPLACES as an extra child, so the off-mainline children of node
  V are filed on V's mainline SUCCESSOR; the arena dump pinned it), `8eb98a6` (the
  App integration — GamesSource::Si5, "📚 Open SI5 library…", the SI5 filter row,
  the name search, [ / ] walking the result set, the stem persisted + reopened on
  launch), `d865eaa` ("📥 Add to SI5 library…" — the MEGA-proven resumable driver
  in a worker thread + "📤 Export SI5 game as PGN…"), `26328f7` (the design doc
  docs/phase3a-si5-view.md). The design's four open questions were resolved at the
  agent's leaning (the user: "Your leans are fine on all four"): the separate
  collapsible section, the capped (~5,000) name search, the year+month date bounds,
  the semantically-equivalent export. **Word search + position search stay DEFERRED
  to 3b/3c** (design recorded in the doc; a full decode is ~134 s/query — a persisted
  inverted index is the likely answer for word search; position search = replay,
  measure + decide in 3b). v0.4.0 stays on hold; the dead index job stays dead; no
  releases; library.db untouched; Phase 3b/3c need their own sign-off (rule 1).
- **SIGN-OFF 2026-12-31 (~10:50 local, user: "yes — hybrid, sign off on 3a and record it in
  handoff.md. design-first, no code yet"): PHASE 3a IS APPROVED — THE HYBRID MODEL.**
  (1) **HYBRID**: SI5 = the corpus (the 13.5M-game Lumbras store becomes browsable/searchable
  in the app); SQLite = the user's library (their games, annotations, trainer lines, move
  tree, deep evals, saved branches — ALL unchanged); library.db stays untouched; nothing that
  works today breaks. SI5-replaces-SQLite is NOT approved — it is a later decision to make
  AFTER the SI5 view proves itself. (2) **3a SCOPE** (the read path + the import entry):
  "📚 Open SI5 library…" store picker (stem remembered in prefs) opening a SECOND library
  view beside the existing one; "Open…" on PGN files stays untouched (requirement 1);
  browsing via the index (entry n at n×56, O(1) random access — decode only visible rows);
  filters that need NO blob reads (result, date range, ECO, has-comments/variations — all in
  the index record) + player/event/site/round search (namebase resolves names to ids, then an
  index scan — seconds, no chess replay, progress bar); click a game → it loads on the board
  (an adapter from `DecodedGame` to the app's board model — variations/navigation included);
  "Add to library…" imports into SI5 (requirement 2 — the resumable import driver already
  exists and is MEGA-proven; 3a wraps it in a progress window); export = selected games as
  PGN + "send to my library" via the existing SQLite import. (3) **DEFERRED to 3b/3c**
  (design recorded before code, per the Phase plan): word search over the corpus (comments,
  openings — the hard one; full decode is ~134 s per query, a persisted inverted index is the
  likely answer) and position search = replay (a full-corpus FEN scan is ~2-4 min per query;
  options: accept with progress, scope to filtered subsets, or a persisted incremental
  position index — measure + decide in 3b). (4) **DESIGN-FIRST, NO CODE YET** — the user's
  explicit word: the design doc goes in docs/phase3a-si5-view.md and is reviewed BEFORE any
  implementation. (5) The dead index job stays dead; v0.4.0 stays on hold; no releases; no
  re-offering the deferred release page.
- **3a DESIGN ANSWERS 2026-12-31 (~11:05 local, user: "Your leans are fine on all four —
  record the answers in handoff.md and start the first commit series with the si5_library.rs
  facade + tests, gates before every push, git commit -F only"): ALL FOUR OPEN QUESTIONS
  RESOLVED at the design doc's leaning:** (1) the SI5 view is a SEPARATE collapsible section
  beside the library (NOT a mode toggle); (2) name search CAPS the result list (~5,000
  matches + a count; page through on demand); (3) the date filter is YEAR + MONTH bounds
  (the UI maps them to packed-date bounds; partial dates legal); (4) export fidelity is
  "SEMANTICALLY equivalent PGN" (byte-faithfulness to the source is NOT achievable from SI5 —
  recorded as the expectation, not a bug). The design doc is docs/phase3a-si5-view.md. THE
  FIRST COMMIT SERIES IS STARTED: src/si5_library.rs (the facade — Si5Store, Si5Row,
  Si5Filter, find_by_name, page/page_filtered/filter_count) + its tests. Commit series order:
  (1) the facade + tests, (2) the board adapter (DecodedGame -> PgnGame) + the round-trip
  test, (3) the App integration (picker, section, window state, [ / ]), (4) the import window
  + export. Gates before EVERY push; git commit -F only.
- **MORNING SESSION 2026-12-31 (~09:18-10:45 local): THE MEGA STORE IS
  DONE AND THE VERIFICATION CONTRACT PASSES. HEAD = `95b8c82` =
  origin/main, tree clean, FIVE commits pushed (all gates green both
  configs, tests 181 -> 183): `74af304` (.gitignore target-scan/),
  `8a961b3` (the sidecar v2 — the content hashes move to an append-only
  `<stem>.si5import.hashes` file, one sha256-hex line per game, never
  rewritten; the sidecar keeps the four scalars; the resume streams the
  hashes file once and REFUSES an inconsistent pair; the user's option-A
  sign-off of ~09:30 recorded here before the code), `bef2cb7` (THE
  NAMEBASE FIX — `flush_namebase` opened the .sn5 without O_APPEND and
  without a seek, so EVERY checkpoint overwrote the file's head: 1,453 B,
  mid-name, at every scale; one `seek(End(0))` + the regression test
  `namebase_flush_appends_across_checkpoints`), `6c9112d` (--verify-si5:
  V1+V4+V3), `95b8c82` (--v2-sample + --dump-game). (1) THE FINAL
  IMPORT: 13,478,791 stored, 305 corrupt-skipped, 371.5 s (36,281
  games/s) — 6 MINUTES, not 33 hours; the sidecar rewrite was essentially
  the WHOLE throttle (55-64 KB/s -> ~33 MB/s). V1 arithmetic exact:
  13,479,096 - 305 = 13,478,791. (2) **V1^V2^V3^V4 ALL PASS:** V1 the
  count (exact); V4 all 13,478,791 blobs in range + monotonic (last end
  == the .sg5 length); V3 the 51-game anchor (exact); V2 the 3,000-game
  sample vs the READ-ONLY Scid fixture matched=2,998 mismatches=0
  (content alignment white+black+date+round; the same pair on the same
  day in different rounds AND the same game twice under one key both
  occur in the corpus; the Event tag is EXCLUDED — the Scid fixture
  normalizes event names; the other five tags + result + mainline SANs
  exact). (3) THE AUTHORIZED DELETION HAPPENED: /tmp/lumbras (12.4 GB)
  deleted after the pass (identity verified: size + first/last 256 MB
  hashes). 182 GiB free. (4) THE STORE: `~/chess-data/si5-mega/
  lumbras_mega` (.si5 754,812,296 / .sg5 4,124,664,977 / .sn5 23,209,669
  + the sidecar + the hashes file) — the reader opens it; the corrupt
  source games (305) are recorded in /tmp/mega-import7.log. (5)
  library.db (42.3 GB) UNTOUCHED; Phase 3 still needs the user's word;
  v0.4.0 on hold; the dead index job stays dead; no releases. Full
  record: SESSION_REPORT.md (gitignored).
- **NIGHT SESSION 2026-12-31 (~00:00-02:45, per NIGHT_PROMPT.md): THE
  FULL SEQUENTIAL DECODE LANDED + THE MEGA IMPORT IS ALIVE BUT ~34 H
  FROM DONE AND FALLING. HEAD = `863305c` (pushed; CI run
  52880890762 was in progress at session end — the previous runs were
  green, local gates green both configs: 181 + 1 tests, fmt, clippy
  -D warnings, rustdoc, release selftest).** (1) **`--scan-si5 <stem>
  [limit]`** (the night's task 3, the user's "read it sequentially"): a
  hidden headless flag that decodes EVERY game of an existing SI5
  (read-only, no config) and records ok/errors with game context +
  timing. THE FIRST FULL-CORPUS SCAN: **13,479,096 games in 134.3 s
  (~100k games/s — ~70x faster than the chess-scid-rw reference's
  1,441/s), 13,472,255 ok, 6,841 decode errors (0.051%), ZERO panics.**
  The reader had NINE panic classes on corrupt records (shakmaty's
  king expect, the castle/ep `occupied.insert` asserts, the knight
  SQDIFF indexing, the rooklike/diagonal-queen square arithmetic, the
  duplicate-square start FEN) — ALL now recorded Board/BadPiece errors
  (the castle guard mirrors do_move EXACTLY; the traced death was game
  7,872,741 ply 54). The corruption is the corpus's own, spread over
  the whole file (densest 3M-5M ~800/M, sparsest 10M-12M ~240/M; top
  class: piece index 0 not on the board, 3,391) — RECORDED, not fixed
  (READ-ONLY fixture); V2 must avoid these indices or match-on-both-
  sides. Panic-hunt tooling stays (off by default): PGNREADER_SCAN_TRACE
  + PGNREADER_SCAN_TRACE_FROM, PGNREADER_PLAYTRACE=<n>. Regression test
  `scan_prefix_decodes_with_recorded_corruption` (200k, skip-if-missing).
  Full record: SESSION_REPORT.md (gitignored). (2) **THE MEGA IMPORT
  IS ALIVE AND LEFT RUNNING** (ETA > 6h rule): ~3.2M stored / 26% done,
  rate DEGRADED 152 -> 74 KB/s over 4 h, **ETA ~34 h and falling**; 15
  corrupt skips; monitor `/tmp/mega-monitor.sh` logs to /tmp/mega-rate.log
  every 3 min (exits + logs "PROCESS GONE" if the import dies). If it
  died: RESUMABLE — re-run the SAME command (sidecar + flush-order fix);
  verify the sidecar's varints before any wipe. (3) **THE SIDECAR
  O(n^2) IS MEASURED** (the number for the user's format-change
  decision — NOT implemented, rule 1): at 2.3M games the sidecar is
  150 MB and one checkpoint rewrite costs ~376 ms; it grows ~65 B/game
  to ~880 MB at 13.5M; the remaining ~22,300 checkpoints = **~8 h of
  pure sidecar writing** (a large fraction of the 34 h) + ~3.3 TB
  cumulative rewrite volume. The fix (append-only hashes file, sidecar
  keeps the four scalars) is small but FORCES a from-scratch restart —
  the user decides: ~5 h of progress vs the quadratic tail. (4) NOTE:
  `target-scan/` (the scan's separate release build — the import runs
  from `target/`) is UNTRACKED and NOT gitignored yet — add it or
  delete it next session. The verification contract (V1-V4) is
  UNCHANGED and starts only when the import finishes; library.db stays
  untouched; v0.4.0 stays on hold.
- **REFERENCE-ONLY FIND 2026-12-30 (~22:15, user pointed at crates.io
  `chess-scid-rw`): a pure-Rust SI4+SI5 reader/writer (14,231 lines,
  zero deps, vendors its own chess engine, GPL-3.0-or-later, single
  author Fab2bprog, published 2026-07-12, 131 downloads). MEASURED by
  the agent against the READ-ONLY Lumbras fixture: opens the real
  13,479,096-game SI5 in 1.68s, decodes 13,000 sampled games (first /
  middle / last 1,000 + 10,000 contiguous) at ~1,441 games/s, real PGN
  out; it even flags a corrupt game we had not seen (13,478,588, "null
  coup"). VERDICT: good implementation, WRONG LICENSE for pgnreader —
  GPL-3.0 cannot link into the MIT project (the same wall that killed
  the SCID-clone idea), and it is brand-new/single-maintainer with no
  track record. DO NOT DEPEND ON IT. It IS fine as a REFERENCE (reading
  its si5 decode code to validate our reader's edge cases — no linkage,
  no contamination). Its "skip corrupt games, carry on" design matches
  the `e021c7d` fix — independent confirmation of the approach. The
  user's framing that started this ("the file is already .si5, you just
  need to read it sequentially") is CORRECT and is the A2 half: the
  existing `~/chess-data/lumbras-si5/` needs NO import — the Phase 1
  reader already reads it; the PGN import is the A1 VERIFICATION, not
  the store.
- **MEGA IMPORT IN PROGRESS 2026-12-30 (~23:00 WRAP-UP): THE A3 RUN IS
  RUNNING BUT ~17 HOURS FROM DONE, NOT ~20 MINUTES. Measured ~22:59:
  14% of bytes (1.80 GB / 12.43 GB), ~9,800 games/s BUT only ~167 KB/s
  of PGN, ~1.7M games stored, **15 corrupt games skipped and survived**
  (the corpus damage report — the count still climbs; the corruption is
  denser in some regions: 6 -> 12 -> 14 -> 15 over ~40 min). PRIME
  SUSPECT for the slowdown: THE SIDECAR'S O(n^2) HASHES-LINE REWRITE —
  the sidecar is already 34 MB at 1.7M games and every 500-game
  checkpoint rewrites ALL hashes (~270 MB x 27,000 checkpoints at full
  scale = ~7 TB cumulative). The fixture's 12k games/s projected 20 min
  because the fixture's games are ~2x the corpus average AND the
  checkpoint cost was negligible at 51 games. A FIX (append-only hashes
  file, sidecar keeps the four scalars) is small but FORCES a
  from-scratch restart (format change) — MEASURE + PROPOSE to the user,
  do NOT implement unilaterally (rule 1). The night crew's instructions
  are in NIGHT_PROMPT.md (monitor, verify if finished, build the
  `--scan-si5` full sequential decode of the EXISTING SI5 — the user's
  "read it sequentially": the existing ~/chess-data/lumbras-si5 needs
  NO import, the Phase 1 reader reads it already).
  Earlier this session (~21:35): TWO WRITER/DRIVER BUGS FOUND AND FIXED
  ON THE WAY (both landed + pushed). HEAD = `e021c7d` + `8f14759`. The run: the full 12.4 GB Lumbras PGN ->
  `~/chess-data/si5-mega/lumbras_mega` (resumable; the sidecar
  checkpoints every 500 games; the namebase is flushed AT EVERY
  CHECKPOINT since fix (2) below — an interrupted run is resumable).
  FAILURE 1 (~6.23M seen, `SAN "d4": illegal san`) — THE ROOT-VARIATION
  STATE LEAK (commit `096de30`): `encode_game_blob` emitted each ROOT
  variation on the MAINLINE's shared pos/lists/counts/side; a root
  variation replays from the START and leaves the position wherever it
  ends (side included), so the mainline's first move parsed against the
  variation's END (`1. d4 ( 1. Nh3 ) 1... Nf6` parsed `d4` as a Black
  move). The reference's model is unambiguous (mainlineInfo walks
  `FirstMove->next` — the mainline ALWAYS starts from the start
  position). Fix: each root variation emits on its OWN CLONE of the
  start state. The 51-game fixture has ZERO variations, which is why
  Phase 2 never caught it. Regression test uses the REAL game (Zhou,
  Guoyu vs Wu, Xinliang; 77 plies, mainline verified legal).
  FAILURE 2 (~11.9M seen, `SAN "Rc4": illegal san`) — A CORRUPT SOURCE
  GAME, NOT A WRITER BUG (commit `e021c7d`): the real Lumbras game
  "Orel, Erol vs Ait Benbrahim, Mohamed" (Open Plainpalais 2025) has a
  nested variation that is genuinely corrupt — at the offending move the
  position is `8/2q4k/p2Np1pb/P2pPp1p/1Q1P1P2/6PP/6K1/8 b - f3 0 38`
  (Black has NO rooks; the variation contains `Rc4` plus impossible
  moves like a Black king to g1/f2). python-chess's OWN parser refuses
  the same game. THE FIX: a `Si5WriteError::Board` from `write_game` is
  SKIPPED (counted `skipped_corrupt`, logged with players + date + the
  position at the move; the import continues); every OTHER writer error
  (Io/BadPiece/Range) stays FATAL. The writer's Board error now carries
  the FEN + side at the offending move (a bare "illegal san" is
  undiagnosable — the position dump pinned this in ONE run). Regression
  test `driver_skips_a_corrupt_game_and_continues` uses the REAL corrupt
  game between two good ones. Gates green both configs: 180 + 1 tests.
  FAILURE 3 (the RESUME itself, "truncated namebase record") — THE
  FLUSH-ORDER HAZARD (commit `8f14759`): the previous run died mid-
  `finish()` and left a 1,453-byte .sn5 ending MID-NAME while the
  sidecar claimed 525,595 stored games whose names span the full set —
  the store was inconsistent and unresumable (the re-intern walk desynced
  at a record boundary that was really a truncated file). THE ROOT CAUSE
  is an ordering hazard: the sidecar is the RESUME AUTHORITY ("these
  games are stored, resume HERE"), so it may only ever point at state
  fully on disk — and the namebase is the only buffered part of the
  store. FIX: the namebase flush now COMES FIRST in BOTH paths (the batch
  checkpoint already had it; the FINAL path wrote the sidecar before
  `finish()` — closed). `finish()` runs first, the sidecar second (a
  flush after `finish()` is a no-op). THE INCONSISTENT STORE WAS WIPED;
  the MEGA import restarted FROM SCRATCH with all three fixes — the
  current store is built ENTIRELY by fixed code. (The earlier 275,748-game
  prefix was wiped for the same class of reason: the root-variation bug
  could have stored silently-corrupt blobs — an even-length root
  variation does not error, it just corrupts.) VERIFICATION
  CONTRACT (the user's word, before ANY deletion): V1 the index count
  == 13,479,096 (754,829,376 B / 56); V2 a 3,000-game sample (1,000
  start + 1,000 middle + 1,000 end) decoded from BOTH stores must match
  move-for-move (mainline SANs, tags, variation/comment/NAG counts,
  result, start FEN) — any single mismatch FAILS; V3 the first 51 games
  (the persisted fixture) decoded from the MEGA store must equal the PGN
  source mainline-for-mainline; V4 every index record's blob (offset,
  length) in range + monotonic across the .sg5. Pass = V1^V2^V3^V4 all
  exact; THEN (and only then) delete the /tmp/lumbras PGN duplicate
  (12.4 GB). library.db (42.3 GB) stays UNTOUCHED until the user says
  otherwise. The corrupt-game count in the final IMPORT line is the
  corpus's own damage report — record it.
- **SIGN-OFF 2026-12-30 (~20:50, user: "Go with A3. Delete the /tmp/lumbras
  PGN duplicate only after the new store passes verification — and leave
  library.db untouched until I explicitly say otherwise."): THE MEGA-SCALE
  SI5 IMPORT IS APPROVED — option A3. (1) ADOPT the existing Scid-built
  Lumbras SI5 (~/chess-data/lumbras-si5, READ-ONLY fixture) as the store
  Phase 3 integrates against (unblocks Phase 3 design); (2) RUN the driver
  over the FULL 12.4 GB Lumbras PGN into a NEW persistent SI5 store as the
  MEGA-scale verification of the writer/driver (~13.48M games, ~20 min
  store time, resumable); (3) DELETE the /tmp/lumbras PGN duplicate
  (12.4 GB) ONLY AFTER the new store passes verification (game count +
  sample decode cross-check vs the Scid fixture). library.db (42.3 GB,
  13,479,263 games) stays UNTOUCHED until the user explicitly says
  otherwise — the standing never-touch rule stands for every script and
  test. Disk facts measured for this decision (2026-12-30 ~20:45): 184
  GiB free on a 460 GiB volume; the PGN exists TWICE (~/Downloads +
  /tmp/lumbras, 12,427,584,012 B each); the live DB's games table holds
  1,098 B/game of PGN (100k-game read-only sample); SI5 measured at 334
  B/game total. Phase 3 (app integration) still gets its own design +
  sign-off — A3 unblocks it, it does not authorize it.
- **MEASUREMENT 2026-12-30 (~10:50, user-ordered before any sign-off):
  STORAGE-SIZE NUMBERS, MEASURED — the disk decision is OPEN, NO CODE,
  NO MIGRATION, the index job stays DEAD (panicked 10:19, "database is
  locked", at 815k/13.48M games; restart is the user's call). METHOD:
  read-only `sqlite3 "file:...?mode=ro"` on the REAL library (never
  writable), 5,000-game sample spread across the id range (2,500 from the
  start + 2,500 from id > 6M; 5.34 MB PGN), system zstd levels 3/9/12/19,
  gzip-9 reference, and per-game independent zstd-9 (the realistic
  per-row-column scheme). RESULTS — games table (PGN text): zstd-3 3.9x,
  zstd-9 4.4x, zstd-19 5.0x, gzip-9 3.8x for a SINGLE STREAM; but
  PER-GAME zstd-9 only 1.59x (~1 KB games are too small to compress well
  individually) — so compressed PGN means ~13 GB -> ~8 GB, NOT the ~3 GB
  an earlier estimate claimed (**CORRECTION ON THE RECORD: the old
  "~13 -> ~3 GB" estimate was WRONG; per-row compression is 1.59x**).
  RESULTS — positions table (the real bytes): 69,358,188 rows for the
  ~815k indexed games, avg fen 56.8 B + fen_sha 64 B + overhead ~= 250
  B/row on disk (the 42 GB DB). Dropping the `fen` column (hash-only)
  roughly HALVES it: full-scale projection ~330 GB -> ~170 GB. THE
  HONEST CONCLUSION the numbers force: at 13.5M games with full position
  indexing NO SQLite storage tweak fits 190 GiB free comfortably. The
  OPEN OPTIONS (user's decision, nothing started): (a) hash-only
  positions, accept ~170 GB with ~20 GB headroom (tight; nothing else
  may grow); (b) RECOMMENDED by the agent after measuring: do NOT index
  positions library-wide — keep full-library FTS/header search (the daily
  driver, ~30 GB total) and build positions ON DEMAND per studied subset
  (position search over a subset, not the whole corpus); (c) free disk
  (the 12.4 GB /tmp PGN + the Downloads 7z ~= 25 GB of candidates);
  (d) an external drive for the library. Also measured/verified this
  morning: SI5 IS REAL (user was right, agent was wrong) — Scid 5.0+
  src/codec_scid5.h (Fulvio Benini 2022, MIT license — the old licensing
  objection is dead): .si5 index (56 B/game fixed record) + .sn5 namebase
  + .sg5 game data, moves as 1 byte/ply, limits 4B games / 128 KB per
  game / 255-char tag values; BUT the format has NO compression at all
  (the author's own limitation #10, codec_scid5.h:120) and NO position
  index — it would shrink only the games table and is useless for the
  300 GB problem. **CORRECTION (~11:05, user pushed back and was RIGHT
  on the mechanism): SI5 IS compressed — semantically, not with zlib.**
  Verified in the source (game.cpp:2612 encodeMove / bytebuf.h:315
  decodeMove): each move is ONE byte — high nibble = the moving piece's
  index in its side's piece list (king = 0), low nibble = a per-piece-type
  destination code (pawn sqdiff table, bishop/knight/rook offsets; only
  diagonal queen moves take a 2nd byte); decoding REPLAYS the move on the
  board (the move generator enumerates, the file stores the choice) — plus
  the .sn5 namebase dedups player/event/site/round strings. The author's
  "no compression" note (limitation #10) is about TAGS/COMMENTS only.
  MEASURED on a read-only 500-game sample (id > 6M): 959 B/game = 52%
  movetext + 48% tags; SI5-style ~315 B/game -> **~3.0x on game text**
  (13.5M games -> ~4.3 GB), better than per-row zstd's 1.59x and close to
  CBH-class. STILL TRUE: that is the games table only (~9 GB saved); the
  positions table (~330 GB projected) has NO SI5 equivalent (SCID has no
  position index — it replays on demand), and adopting SI5 as STORAGE
  means writing a SI5 writer/reader (months, loses SQL/FTS/export) when
  the same ~3x is reachable inside SQLite in days. SI5 stays a one-way
  INTEROP-importer candidate (offer stands, unsigned); the (a)-(d) disk
  decision is unaffected.
- **MEASUREMENT 2 (2026-12-30 ~11:06, user-ordered: measure the SI5 move
  encoding against the ACTUAL games table on the same 5,000-game sample;
  "if the compact form lands near option (a), the whole disk trade-off
  changes" — NO CODE, numbers only). METHOD: the same read-only sample
  (2,500 early + 2,500 from id > 6M; 5.34 MB), EVERY game replayed with
  python-chess (5,000/5,000 parsed, 420,732 moves = 84.1/game), exact
  SI5 byte count per move per codec_scid5.h/game.cpp (piece-index nibble
  + per-piece destination code; 5.80% of moves are the 2-byte diagonal
  queen), plus a faithful tags model: 56 B fixed index record/game +
  extra tags inline (1+len(name)+len(value)) + namebase for unique
  strings (10,116 unique in the sample). RESULT: move bytes 89 B/game +
  index 56 + extra tags 209 + namebase 42 = **396 B/game vs 1,067 raw =
  2.69x** (the earlier 3.0x estimate was close; now measured). Library
  projection: 13 GB -> **~5.3 GB** of game text (the realistic FLOOR for
  any compact scheme — 209 of the 396 B/game is Lumbras' extra tags,
  DeduplicatorId/OpeningEvidence*, which SI5 also stores inline). THE
  VERDICT ON THE USER'S HYPOTHESIS: the compact form does NOT land near
  option (a) — SI5-style saves ~8 GB on the games table while option (a)
  (hash-only positions) saves ~160 GB on the positions table; the
  positions table is ~20x the games table, so even a perfect game-text
  encoding cannot flip the trade-off. Option (a) at ~170 GB still does
  not fit 190 GiB free with headroom; option (b) (positions on demand,
  ~30 GB total) fits regardless of game-text encoding. The (a)-(d)
  decision stands UNCHANGED and PENDING the user's word. Measurement
  artifacts: /tmp/si5_measure.py + /tmp/sample5000.rs.pgn (ephemeral;
  python-chess 1.11.2 installed --user for the measurement only, no repo
  change).
- **CORRECTION 3 (2026-12-30 ~11:12, user: "your measure is wrong, the
  lumbras si5 is only 1.5GB"). RE-EXAMINATION found TWO REAL WEAKNESSES
  in MEASUREMENT 2: (1) the extra-tag model over-counted ~4x — storing
  Lumbras' extra tags (IdentityEvidence*, DeduplicatorId, Source, FideIds,
  Elos… = 259 B/game inline) in a DEDUPLICATED store costs only **66
  B/game amortized** (12,805 unique pairs in the sample); corrected total
  ~203 B/game -> **~5.2x**, projecting **~2.7 GB** — close to the user's
  1.5 GB claim. (2) SAMPLE-BIAS RISK: the sample is 2,500 games from the
  file's START (early games look like course-file introductions — the
  first game's White tag is literally "INTRODUCTION") + 2,500 from id >
  6M; if the file's opening carries heavier metadata than the bulk, the
  per-game average is inflated. Only 3.8% of the sample's movetexts were
  duplicates — a corpus with more repetition would shrink further under
  dedup. The MOVE-ENCODING measurement (89 B/game, replayed per the
  source's rules) and the ~584 B/game of genuinely-unique movetext stand
  as hard floor. The user's 1.5 GB is PLAUSIBLE (corrected model ~2.7
  GB; a real SI5 file could beat the model) but UNVERIFIABLE from here —
  web search finds NO indexed Lumbras SI5 distribution (both engines ~0
  relevant hits); IF the user has a link or the file, MEASURE THE REAL
  THING byte-for-byte. THE DECISION STILL DOES NOT FLIP: even at 1.5 GB
  that is the GAMES table; the POSITIONS table (measured directly on the
  live DB: 69.4M rows x ~250 B for 815k games -> ~170-330 GB projected)
  is 30-200x larger. Games-vs-positions dominates every game-text
  encoding question. The (a)-(d) disk decision stands, PENDING.
  **UPDATE (~11:13): the user clarified the 1.5 GB is for the WHOLE
  database (games + index + everything), not just the games part — and is
  DOWNLOADING the real Lumbras SI5 distribution right now (a
  `Unconfirmed *.crdownload` was growing in ~/Downloads at 11:13). When
  it lands: measure the REAL file byte-for-byte (unzip/7z it, read the
  .si5/.sn5/.sg5 sizes, and if a Scid/Scidb binary is available, open it
  read-only to sanity-check the game count) and compare against the
  model's ~2.7 GB games projection + whatever index overhead it carries.
  A whole-DB 1.5 GB would mean the real SI5 beats every model here —
  record the measured truth over the models. NOTE: the existing
  LumbrasGigabase_OTB_Complete.7z (2.58 GB, the PGN source) is already in
  ~/Downloads.**
- **MEASUREMENT 3 — THE REAL SI5 FILE, MEASURED BYTE-FOR-BYTE (2026-12-30
  ~11:33, user-downloaded `~/Downloads/LumbrasGigabase_OTB_si5.7z`,
  1,436,233,897 bytes; unpacked to /tmp/lumbras-si5, ephemeral). THE USER
  WAS RIGHT AND EVERY MODEL HERE WAS WRONG. The real database:
  .si5 index 754,829,376 B + .sg5 game data 3,723,011,886 B + .sn5
  namebase 23,211,203 B = **4,501,052,465 B (4.5 GB) UNCOMPRESSED**,
  1.44 GB in the 7z (LZMA2 solid). PROOF IT IS THE FULL CORPUS: 754,829,376
  / 56 = **13,479,096 — EXACTLY the known Lumbras game count** (the PGN's
  [Event-line count, verified 2026-12-30); and grep-counting the per-game
  unique DeduplicatorId tag in the .sg5 gives 13,489,181 occurrences
  (≈ the game count; the small excess is substring hits in other data).
  Per-game: index 56 B + game data ~276 B + namebase ~1.7 B = **~334
  B/game TOTAL** — vs my model's ~203 B/game games-only estimate and the
  1,067 B/game raw PGN. The REAL ratio vs raw PGN: 12.4 GB -> 4.5 GB =
  **2.76x uncompressed / 8.6x vs the 7z-compressed PGN (2.58 GB -> 1.44
  GB)**. LESSONS RECORDED: (1) my measurement 2's extra-tag model was the
  wrong direction twice — the real file stores Lumbras' extra tags
  (IdentityEvidence*, DeduplicatorId, Source, FideIds…) INLINE per game
  (~259 B/game of the 276), NOT deduplicated as correction 3 assumed —
  the real SI5 is BIGGER per game than my corrected model but the index
  is tiny and fixed; (2) the .si5 record is a 448-BIT BITSTREAM (fields
  per codec_scid5.h), not 12 clean uint32s — a naive struct.unpack gives
  garbage offsets (recorded so the next session does not re-derive it);
  (3) the .sg5 blobs have NO delimiter — walking them requires the index's
  offset/size fields (bit-exact parse pending; not needed for the size
  verdict). **WHAT THIS MEANS FOR THE ARCHITECTURE DECISION: a complete,
  searchable 13.5M-game chess database fits in 4.5 GB (1.44 GB
  compressed) — 1/40th of the projected SQLite positions index. The
  user's direction ("chessbase or scid are much much smaller") is now
  MEASURED FACT, not opinion. The open question for the user is whether
  to (A) adopt SI5-style storage in pgnreader (a writer/reader for the
  MIT-licensed format — months of work, loses SQL/FTS, gains a 4.5 GB
  library), (B) keep SQLite + option (b) positions-on-demand (~30 GB), or
  (C) something in between (e.g. SQLite for the working set + an SI5
  archive for the corpus). NO CODE, NO MIGRATION — the user's decision.**
  **PERSISTED 2026-12-30 (~11:37, user-ordered: /tmp gets wiped on reboot):
  the three SI5 files now live in `~/chess-data/lumbras-si5/` (4.5 GB,
  timestamps preserved) WITH `SHA256SUMS.txt` alongside — the copy was
  verified with `shasum -a 256 -c` (all three OK). Hashes: .si5
  c4d4f467816255df7c73ddc815603997882dfefa42235d9b4104266ff948f6d6,
  .sg5 67863a08739f1f0e3afda280228e728f8b558e1dde724a0853b3963ea3d9a25c,
  .sn5 935511b22628b821b564c824cea9133e3c65b85c60d8f8a7268b39330c479396,
  source 7z 79ffcecb3aa633810c826dff069b1025a63615aca19d56bcedb68cfcf0f47923
  (the 7z itself stays in ~/Downloads). The /tmp/lumbras-si5 copy is now
  redundant and can be deleted at any time; the SCID 5.0.2 source at
  /tmp/scid-src is ALSO ephemeral (re-downloadable from the user's
  SourceForge link if needed again). NOTE: ~/chess-data is NEW persistent
  storage outside the repo — keep it out of any git tree (it is not in the
  repo; do not add it).**
- **PERSISTED 2026-12-30 (~11:38, user-ordered): the SCID 5.0.2 SOURCE is
  now persistent too — `~/chess-data/scid-src/` holds the full unpacked
  tree (`scid-5.0.2/`, 29 MB) AND the original zip
  (`scid_src_5.0.2.zip`, 15 MB), with `SHA256SUMS.txt` covering the zip +
  the SI5-relevant files (codec_scid5.h, game.cpp, bytebuf.h, namebase.h,
  filebuf.h, filter.cpp, tcl/file.tcl) — all verified OK with `shasum -a
  256 -c`. The /tmp/scid-src + /tmp/scid_src.zip copies are DELETED. Key
  hashes: zip 2741d01a80359e11c899ff894dffa055292f24f628793baf4134b5b75819
  cb7b, codec_scid5.h 8ff0637ee03ae8ee1e261708ba23629a7986d06f322c8f396ae
  cb6e423d1b9cd. SO BOTH PERSISTENT LOCATIONS NOW: `~/chess-data/lumbras-
  si5/` (the real SI5 database, 4.5 GB + SHA256SUMS.txt) and
  `~/chess-data/scid-src/` (the SI5 format's reference implementation,
  44 MB + SHA256SUMS.txt). /tmp holds NOTHING pgnreader-critical anymore
  (the index job's /tmp/index-job.log + /tmp/index-progress.log are
  watch artifacts, re-creatable; the measurement scripts/samples are gone
  — their numbers are recorded above). The SourceForge link remains as
  the canonical re-download: the user's URL for scid_src_5.0.2.zip.**
- **SIGN-OFF 2026-12-30 (~11:40, user: "A. but readin pgn should also be
  possible , ind pgn import to si5 too") — OPTION A IS APPROVED: pgnreader
  adopts SI5-STYLE STORAGE as the library format, WITH two explicit
  requirements: (1) READING PGN STAYS POSSIBLE — "Open…" on PGN files is
  untouched (the size guard stays); (2) PGN IMPORT TO SI5 — "Add to
  library…" imports PGN into the SI5 store. Scope recorded here BEFORE
  code (rule 1). The measured basis: the real Lumbras SI5 = 4.5 GB /
  13,479,096 games (~334 B/game), vs the SQLite positions-index projection
  of 170-330 GB (MEASUREMENT 3 above). THE PLAN, phased (each phase = its
  own commit series + gates + soak; the real library is NEVER touched by
  scripts/tests — the SI5 files in ~/chess-data/lumbras-si5 are the test
  fixtures, read-only):
  PHASE 1 — THE SI5 READER (Rust): parse the .si5 index (a 448-BIT
  BITSTREAM per record — the exact field order MUST be derived from the
  reference implementation's read/write code in codec_scid5.h, NOT from
  the header comment's field list, which a naive parse disproved — the
  /tmp attempt with the comment's order gave garbage offsets; the source
  is persisted at ~/chess-data/scid-src/scid-5.0.2/src/), the .sn5
  namebase (varint length*8+type + data, append-only), and the .sg5 game
  blobs (extra tags [1-byte len][name][value], 1-byte move encoding with
  the piece-index nibble + per-piece destination codes, 2-byte diagonal
  queen surcharge, castling/NAG/variation/comment specials). Tests decode
  the REAL Lumbras SI5 read-only and cross-check games against the PGN
  source (byte-faithful round-trip PGN -> SI5 -> PGN for a sample).
  PHASE 2 — THE SI5 WRITER + PGN IMPORT: streaming PGN -> SI5 import (the
  import/indexing-split discipline: fast store, no heavy derived work on
  the import path), resumable (the namebase is append-only per the spec —
  the writer model is append + index rewrite, which suits resume), dedup
  by content (the library's dedup story must survive the format change).
  PHASE 3 — APP INTEGRATION: the library backend becomes the SI5 store;
  "Add to library…" imports to SI5 (requirement 2); "Open…" unchanged
  (requirement 1); position search = REPLAY (the SCID model — no positions
  table, no index job); header/word search over the namebase (the design
  decision for FTS-at-13.5M-scale is Phase 3's core problem — the namebase
  gives player/event/site/round lists; a word index design must be
  recorded before code). MIGRATION of the existing 13.5M-game SQLite
  library: import FROM the PGN source (the source of truth) into a NEW
  SI5 store, verify game count + samples, and ONLY THEN does the user
  decide library.db's fate (42 GB — keep as backup until they delete it;
  NEVER deleted by any script). THE DEAD INDEX JOB: the positions phase
  is MOOT under SI5 (replay replaces the index) — recommendation: leave
  it dead, do NOT resume, and delete the watch automation once the user
  confirms. v0.4.0 stays on hold until this lands + the user's verdict.
  NOT in scope without a new sign-off: writing SI5 for variants/960 edge
  cases beyond what the format supports, SI5 export of the FULL library
  (export-all becomes a derived PGN view — phase 3 design), any change to
  the trainer/tutor/analysis features.**
- **SIGN-OFF 2026-12-30 (~16:20, user: "start phase2"): PHASE 2 — THE
  SI5 WRITER + PGN IMPORT is APPROVED.** Scope per the Phase plan above:
  streaming PGN -> SI5 import (fast store, no heavy derived work on the
  import path), resumable (the namebase is append-only — append + index
  rewrite suits resume), dedup by content. ACCEPTANCE TEST: the
  round-trip — PGN -> SI5 -> PGN over a sample (the Phase 1 reader must
  decode the writer's output identically; the first-51-game fixture is
  the ready-made sample). The writer must fill the index fields the
  reader does NOT decode (storedLineCode / finalMatSig / homePawnData —
  codec_scid5.h encode_IndexEntry). Phase 3 (app integration) still
  waits for its own green + the user's word.

- **PHASE 2 COMPLETE 2026-12-30 (late session, SECOND half): THE
  STREAMING IMPORT DRIVER LANDED + THE CASTLING LIST FIX — HEAD =
  `1b74007` = origin/main, tree clean. Commit `1b74007` (feat: the
  streaming PGN -> SI5 import driver (Phase 2) + the castling list fix
  it forced — src/si5_import.rs ~600 lines + the CLI `--import-si5
  <pgn> <stem>` + the writer's `namebase_disk_len`). Gates green in
  BOTH feature configs: 178 + 1 tests (+6 driver), fmt --check, clippy
  --all-targets -D warnings, release build. CI run 52817611791 was
  QUEUED at push time — CHECK IT FIRST NEXT SESSION (the writer's push
  8ec8d60 went with it). THE DRIVER: the sign-off's "fast store" path —
  PGN file in, three-file SI5 out; the boundary rule is library.rs's
  (a new `[Event ` starts the next game), lines read as BYTES with the
  per-line Latin-1 fallback; RESUMABLE via a `<stem>.si5import`
  sidecar (games / sg5_bytes / pgn_offset / the content hashes)
  checkpointed every 500 games — a restart SEEKS the PGN past the
  stored games (no re-parse), re-interns the namebase (ids stable —
  interning order = the file's order; the re-interned records are
  marked flushed so they are never re-written — a first cut DID
  re-write them and the reader choked with "truncated name"), and
  continues the append; DEDUP by the library's sha256 discipline, the
  seen-set carried in the sidecar (exact across runs; a lost sidecar
  degrades to per-run dedup — documented). THE EYES-ON RUN (the 51-game
  fixture) FAILED on every game with a capture or a kingside castle and
  forced THE FIX: `apply_move_to_lists`' castling side test compared
  the rook's FILE (0-7) against the king's SQUARE (0-63) — every
  KINGSIDE castle took the queenside branch (the rook "moved" to its
  own square; the trace: after 9...O-O the black list still held
  (H8, Rook), ply 61's Rd8 found no piece on f8). Queenside worked by
  accident (file 0 < any square) — which is why the O-O-O round-trip
  tests passed. Now `rook.file() > king.file()`. ALSO: encode_move_bytes
  takes an explicit `castle` flag (a 2-FILE king step, Ke1-g1, is
  |diff| == 2 on the same rank — the old guess encoded it as a castle).
  AFTER THE FIX: the eyes-on run stores all 51 games (~10.9k games/s on
  the fixture), and the 51-game fixture round-trips end-to-end as a
  skip-if-missing test (driver -> the Phase 1 reader, mainline-for-
  mainline). DEBUGGING LESSON (cost a lot of turns): the per-ply list
  trace pinned the bug in ONE run (the ply-17 black list showed the
  rook unmoved) — but the follow-up grep loop burned ~40 turns on the
  same command; when a trace already shows the divergence, FIX it, do
  not re-verify it. NEXT: Phase 3 (the app integration — the library
  window's SI5 view) still needs the user's word (rule 1); the MEGA-scale
  import (the 12.4 GB Lumbras PGN through the driver) is the user's call.

- **PHASE 2 LANDED 2026-12-30 (late session): THE SI5 WRITER IS
  COMPLETE, ROUND-TRIP VERIFIED, AND THE READER'S VARIATION DECODE IS
  FIXED — HEAD = `8ec8d60` = origin/main, tree clean. ONE commit:
  `8ec8d60` (feat: the SI5 writer (Phase 2) — src/si5_writer.rs ~1650
  lines + src/si5_stored_lines.rs generated + the reader's variation
  fixes in src/si5.rs + `mod si5_writer;`). Gates green in BOTH feature
  configs: 172 + 1 tests (+8 writer), fmt --check, clippy --all-targets
  -D warnings, release build. CI NOT yet watched (push was minutes
  before session end — check the run at the next session start).
  WHAT LANDED (every encoding detail read out of the reference's ENCODE
  code, same discipline as Phase 1):
  (1) `encode_index_entry` — the 56-byte record, the exact inverse of
  the reader's `Si5Entry::decode` (round-trip tested field-for-field);
  (2) the namebase writer — varint(length*8 + type) + data, per-type
  interning, append-only records (`NamebaseWriter::flush` moves the
  offset so a resume appends only the NEW names); `open_append` uses
  explicit `.truncate(false)` — an existing database is NEVER clobbered;
  (3) the blob — extra tag pairs (common-tag ids 241-250 via the
  reader's `COMMON_TAGS`, inline names <= 240, values <= 255), the
  start-board flags + NUL-terminated FEN, the move bytes per the
  reference's encodeMove tables (king steps 1-8 / castles 9-10 as
  `from ± 2` — the king's TARGET, not the rook's; pawn 0/1/2 + promo
  ladder +3/6/9/12 + 15 two-square; bishop fyle + direction bit; knight
  diffs; rook/queen rooklike; the two-byte diagonal queen move — the
  code is the FROM fyle, the SECOND byte 64 + destination), the
  variation/comment/NAG tokens, then the NUL-terminated comments;
  (4) THE VARIATION WIRE SHAPE is the reference's movetree.h varChild
  chain — `M START v1... END START v2... END`, NO re-emission of M
  (verified against nextMoveInPGN/encodeMovelist/AddVariation;
  movetree.h's header comment is the authoritative diagram); multiple
  variations CHAIN, a single variation does not re-emit;
  (5) the index's derived fields (the reference's mainlineInfo):
  halfMoves (10-bit, errors past 1023), the promo/underpromo flags,
  finalMatSig (matsig_Make — pawns 4 bits, others capped at 2), the
  home-pawn change list (GetHPSig polarity: a pawn ON its home SETS its
  bit — NOT matsig.h's inverted hpSig_make; mainlineInfo compares
  against HPSIG_StdStart so GetHPSig's polarity is the one that
  matters), the 4-bit rating counts (EncodeCount ladder
  {0..10,15,20,30,40,50+}), storedLineCode (the 254-line dictionary
  extracted from stored.cpp into src/si5_stored_lines.rs — REGENERATE,
  don't hand-edit; the classify is longest-prefix, ties keep the
  earlier code, (from,to) pairs only), ECO (misc.cpp eco_FromString —
  (letter*100+n) numbering, partial codes accepted), the result /
  rating-type codes.
  THE READER FIXES THE ROUND-TRIP FORCED (the 51-game fixture has ZERO
  variations — Phase 1 never exercised this path; found by the
  writer's round-trip test, debugged with the const_trace + a blob
  hexdump): (a) the decode NEVER rewound the position at variation
  markers — the reference's AddVariation/MoveExitVariation do
  MoveBackup/MoveForward. A PRE-move snapshot stack (Setup + side +
  lists + counts, pushed BEFORE each play) now rewinds to M's origin on
  START_MARKER and restores the post-M state (captured at START) on
  END_MARKER; the variation's first move attaches under M's PARENT
  (PGN semantics — the variation REPLACES M, board.rs extend_line's
  rule). (b) `mainline_sans` followed `children.first()`, which
  clobbers the mainline when a variation's first move is an extra child
  of the anchor; the decode now records the true mainline chain during
  the walk (`DecodedGame::mainline`, the nextMoveInPGN rule — depth-0
  moves chain; after a depth-0 END the chain resumes at the anchor) and
  `mainline_sans` walks it (first-child fallback kept for safety).
  GOTCHAS RECORDED: shakmaty 0.31 has NO `San::from_str` (use
  `San::from_ascii(bytes).and_then(|s| s.to_move(pos))` — the repo's
  board.rs pattern), NO `Move::Bomb`, NO `unplay` (the snapshot stack
  is the way); File/Rank have NO `to_u8` (use `u8::from(...)`);
  `include!`-ed files must NOT start with `//!` (E0753); clippy
  `identity_op` fires on `1 * 13100` in TEST code (the runner's 1.101
  lesson again). NEXT: the streaming import driver (the writer is the
  building block — PGN stream in, dedup by content hash, resume =
  append) + Phase 3 (app integration) both still need the user's word
  (rule 1).

- **PHASE 1 LANDED 2026-12-30 (afternoon session): THE SI5 READER IS
  COMPLETE AND VERIFIED — HEAD = `664d4d9` = origin/main, tree clean,
  THREE commits: `8d7112b` (the reader — src/si5.rs, 1160 lines + `mod
  si5;`), `dc817de` (fmt), `664d4d9` (clippy identity_op in the test).
  CI GREEN at `664d4d9` (check-runs API). Tests 156 -> 164 (+8 si5) + 1
  corpus BOTH configs; soak 35/35 (20x default + 10x sound + 5x ignored
  live-engine) at `8d7112b`; gates green (fmt, clippy -D warnings both
  configs, rustdoc -D warnings, release selftest, set_var grep empty).
  Full record: SESSION_REPORT.md. **THE PREVIOUS SESSION'S DIAGNOSIS
  ("the capture bookkeeping") WAS WRONG** — the capture bookkeeping
  matched the reference. Cross-checking the decoded game 0 against the
  PGN source move-by-move found FIVE real bugs, all fixed +
  regression-tested: (1) **BISHOP destination** — bytebuf.h decodeMove
  computes `fylediff = square_Fyle(moveCode) - square_Fyle(from)` (the
  MOVE CODE's fyle FIRST, masked & 7 per board_def.h); the WIP had
  `(from_file - val)` — every bishop destination wrong, the piece lists
  desynced, BadPiece at move 8. (2) **CASTLE rook square** — shakmaty's
  `Move::Castle` rook field is compared against the position's RECORDED
  castling rook square (`pos.castles().rook(side, side_enum)`), NOT a
  king+1/king-2 guess (the WIP's guess was rejected — game 1's O-O
  failed). (3) **CASTLING list update** — the rook's new square is
  king_file - 1 (kingside) or king_file + 1 (queenside); the WIP's
  unconditional king_sq - 1 put the queenside rook on the b-file (the
  game-1 BadPiece(14)); the castled rook is found by its ORIGIN file.
  (4) **EN PASSANT** — a diagonal pawn landing on an EMPTY square must
  be shakmaty's `Move::EnPassant`; a `Move::Normal` with a capture field
  LEAVES the captured pawn on the board (the game-28 gxf6 lesson — it
  surfaced as a wrong SAN disambiguation, Rf3 vs R2f3, plies later).
  (5) **SAN suffixes** — the repo's board.rs pattern (`San::from_move` +
  +/# from the played position); `SanPlus::from_move_and_play_unchecked`
  omits the suffix. `DecodedGame` now owns the whole move-tree ARENA
  (`arena: Vec<TreeNode>`, node 0 = root) + `mainline_sans()`. TESTS:
  game 0's decoded mainline == the PGN source's 32 SANs move-for-move +
  tags; a skip-if-missing round-trip over games 0..=50 (4,074 plies) vs
  the fixture `~/chess-data/si5-fixtures/lumbras_first51.pgn` (the first
  51 games of the Lumbras PGN, SHA256SUMS recorded — NEW persistent
  location). **PHASE 2 (the SI5 writer + PGN import) and PHASE 3 (app
  integration) are NOT started** — they need the user's word on the
  Phase 1 result (rule 1). CI GOTCHAS this session: the runner's clippy
  (1.101) fires `identity_op` on `x | 0` in TEST code (the local
  toolchain does not) and CI runs `cargo clippy --all-targets` +
  `cargo fmt --check` — mirror both locally before pushing (two red CI
  cycles cost). The decode trace is gated behind a compile-time
  `const fn const_trace() -> bool { false }` (never fires in production;
  the set_var grep stays clean).**

- **PHASE 1 IN PROGRESS 2026-12-30 (~15:20, session end): THE SI5 READER
  IS WRITTEN AND MOSTLY WORKING — `src/si5.rs` (uncommitted WIP, registered
  as `mod si5;` in main.rs). IT COMPILES; 5/6 tests pass against the REAL
  Lumbras SI5 (read-only fixture): the index count is EXACTLY 13,479,096
  (754,829,376/56), the namebase parses (players/events/sites/rounds),
  index records decode with in-range fields, the synthetic 56-byte-record
  round-trip and the namebase varint round-trip pass. THE ONE FAILURE:
  `lumbras_game_zero_reads_with_tags` — the move-tree decode hits
  `BadPiece` partway through game 0: my simulated piece lists diverge from
  the reference's. FINDINGS SO FAR (all probe-verified, probes persisted
  at `~/chess-data/si5-probes/` with SHA256SUMS): (1) the piece list is a
  FIXED 16-slot array per side with a separate Count (position.cpp) — a
  capture does `Count[enemy]--; List[enemy][capturedNum] =
  List[enemy][Count]` (last piece overwrites the captured slot); the array
  NEVER shrinks — my first Vec+pop() version was wrong (BadPiece(15): a
  later move referenced the h-file index after a shrink). (2) The setup
  order scans OUTWARD FROM EACH SIDE'S OWN BACK RANK (white rank1-first,
  black rank8-first; king swapped to index 0) — verified against StdStart's
  explicit assignment AND the decodeStartBoard comment's example; a single
  descending scan for both sides was wrong. (3) The static decode IS
  self-consistent: with fixed lists, game 0's bytes resolve to sensible
  pieces move by move (e4 e5 Nf3 …) — the divergence is purely in the
  DYNAMIC list updates (capture removal / mover slot), last trace: move 8,
  side 0, piece 15 >= count 15, byte f1 at blob idx 215 — i.e. my capture
  removal fires one move too early or on the wrong piece (the reference
  uses the ENCODER's recorded capturedNum/capturedPiece, including the en
  passant subtlety, not a board-scan guess). NEXT STEP (recorded in
  NEXT_SESSION_PROMPT.md): cross-check the decoded game 0 against the PGN
  SOURCE (extract game 0 from the Lumbras 7z in ~/Downloads — the /tmp PGN
  may be gone) and diff move-by-move to find the first divergence; the fix
  is in the capture bookkeeping (use the board AFTER play for the captured
  piece, or track capturedNum the way fillMove does). GOTCHAS for the next
  session: shakmaty 0.31 API — Square::new(u32)/to_u32() (NO from_raw/
  as_u8), Color::other() (NO flip/index), Move::Castle{king,rook} (NO
  with_king_to), Move::Normal NEEDS a capture: Option<Role> field, Board
  is NOT a Position — use Chess (from_setup_unchecked for the lossy 960
  path, the repo's board.rs lesson), SanPlus::from_move_and_play_unchecked
  (&mut pos, m).san; the .si5 record is 12 LE uint32 words with hand-packed
  bitfields (the header comment's field ORDER is misleading — a naive
  bitstream parse gives garbage offsets; the word layout is recorded in
  si5.rs's Si5Entry::decode). NO commits this session (WIP does not pass
  the gates; handoff.md/NEXT_SESSION_PROMPT.md are docs-only).

- **INDEX JOB CLOSED 2026-12-30 (~11:46, user: "leave it dead, delete the
  13:30 watch automation, and don't resume the index job"): pid 34034
  confirmed DEAD (panicked 10:19 at 815k/13.48M, "database is locked"),
  NOT resumed — under SI5 the positions phase is MOOT (replay replaces
  the index). The "pgnreader index job watch" automation is DELETED.
  library.db (42 GB) stays untouched as a backup until the user decides
  its fate after the SI5 migration. PHASE 1 (THE SI5 READER) STARTED
  ~11:46 per the sign-off above.** The SCID 5.0.2 source is at /tmp/scid-src (ephemeral;
  re-downloadable from the user's SourceForge link). The user's decision
  on (a)-(d) + the SI5-importer offer + the WAL/retry-on-BUSY fix are ALL
  PENDING — rule 1: nothing is built until their word.

- **MORNING SESSION 2026-12-30 (~10:25): the "big file error" is
  DIAGNOSED — NOT A BUG, NO CODE, nothing committed.** The user's report
  ("opening the big file gives now an error") was verified from a screen
  shot (`screencapture -x` works; `manage_desktop` still 403s): the status
  bar carried the SIGNED-OFF size-guard message — "…LumbrasGigabase_OTB_
  Complete.pgn is 11852 MB — too large to open as a game. Use 📂 File →
  Add to library… to import it instead." (app.rs `load_path`,
  LOAD_SIZE_LIMIT = 100 MB). Branch (a) of the pre-diagnosis: the user
  used "Open…"; the guard fired CORRECTLY BY DESIGN. The file is already
  fully imported (13,479,263 games, verified ~01:10); a re-import would be
  an indexed `content_sha` dedup no-op (dedup query: `content_sha = ?`
  OR-matched on source_file, backed by `idx_games_sha`). The user was
  pointed at Library mode. **USER DECISIONS recorded here (~10:20):
  (1) OPTION B (parallel index replay) — ON HOLD, do not build;
  (2) the tree build on the real library — ON HOLD, do not start;
  (3) the index job (pid 34034) KEEPS RUNNING UNTOUCHED — never stop,
  restart, or kill it from any session; (4) the agent reports the job's
  progress every ~3 hours (automation "pgnreader index job watch"; the
  check is read-only: `ps -p` + `tail /tmp/index-job.log`, appended to
  /tmp/index-progress.log).** Job state at 10:15: 815,000/13,479,263
  games, steady 26/s, ~6-day tail from 01:21 start; library.db 42 GB and
  growing. The cosmetic "Add to library… button inside the size-guard
  error" remains OFFERED, UNSIGNED. Yesterday's "failed again" exact
  message remains unreported (zero crash artifacts since 2026-12-29
  20:21; prime suspect stays the since-reworded deferred warning).

- **LANDED 2026-12-30 (night crew): THE LIBRARY-WIDE MOVE TREE is BUILT**
  (the signed-off task of NIGHT_PROMPT.md — "a tree of all games, like
  lichess has"). HEAD = `5ba6279` = origin/main, tree clean, THREE
  commits: `037d513` (the additive v7 `move_tree` edges table — one row
  per (parent node, move) edge with the games count; node ids are
  DERIVED: root = 0, child of node n by SAN s = 64-bit FNV-1a of (n, s),
  so a branch is a path and the drill-down is ONE indexed lookup per
  click — no path table, no per-node writes; nothing backfilled on open,
  an empty tree means "not built yet"; the resume marker lives in its own
  `move_tree_meta` table, NEVER in user_version — the index job's
  markers are a protocol the tree build must not disturb), `5ec38eb` (the
  resumable builder job — the index job's pattern: background worker, 500-
  game windows, each window's edges + the resume marker commit in ONE
  transaction (`tree_fold_window`), catch_unwind, frame-loop poll, sync
  test twin; the "🌳 Library tree…" window — Build/Update/Restart/Stop/
  Rebuild + the drill-down: root moves with counts sorted DESC, top-25 +
  show-all, click drills in, breadcrumb pops; the hidden
  `--build-move-tree <db> [pgn]` CLI flag — headless, printed progress,
  optional import first), `5ba6279` (the scale smokes — 10k fold in ~1.5s
  debug with the root partitioning the library exactly; the course-file
  fixture test, skip-if-missing — + the cosmetic: the deferred-index
  warning now says the state is NORMAL after an import and leads with the
  action; the import worker's status strings were reviewed and are clean).
  Tests 151 -> 156 (+5). Gates green at `5ba6279` (fmt, clippy -D
  warnings both configs, rustdoc -D warnings, 156/156 + 1 corpus BOTH
  configs, release selftest, set_var grep empty); SOAK 35/35 (20x
  default + 10x sound + 5x ignored live-engine) — zero flakes; CI GREEN
  on `5ec38eb` AND `5ba6279` (check-runs API). Full record:
  SESSION_REPORT.md. **THE TREE BUILD WAS *NOT* RUN ON THE REAL LIBRARY**
  — that awaits the user's word (the index job's overnight run had their
  explicit approval; the tree job does not yet). When they say go: the
  app's "🌳 Library tree…" window (Build) or the CLI flag; it is durable
  + resumable and lighter than the position phase (no FEN hashing), but
  still a LONG job at 13.5M games (the replay dominates). NOT v1 (per
  the sign-off): variations in the tree, per-branch game membership
  lists, depth-limited auto-expansion, engine-flavored edge colors, the
  tree over a filtered subset. GOTCHAS found this session: (1) the
  derived node id means the SAME line always lands on the same node —
  but a 64-bit hash collision at ~2^32 distinct edges would merge two
  edges' counts (accepted trade-off, recorded in the schema doc);
  (2) the resume marker advances ONLY in a committed window — a direct
  `accumulate_mainline_in_tree` call (the tests' path) folds edges
  WITHOUT moving the marker, so a later window fold double-counts those
  games (recorded, tested — the production path only folds windows);
  (3) ties sort by SAN ASC (count DESC first) — test expectations must
  match; (4) the tree builder's status lives in its OWN field
  (`tree_build_status`) — one job's status must never read as another's
  failure (the "failed again" lesson).

- **Repo:** `/Users/chris.pykagmail.com/dev/pgnreader` → `github.com/IronChris/pgnreader` (branch `main`)
- **T1a design decision (session 2026-12-29, written BEFORE code per
  NEXT_SESSION_PROMPT §2 T1a): dense sideline groups collapse under a
  per-branch "▸ (N variations)" header row.** Chosen option (ii) alone
  (not (iii)): a per-branch collapsible group header at branch points
  whose off-path alternatives render more than
  `SIDELINE_GROUP_THRESHOLD = 4` rows (compact-mode rows are counted
  AFTER the focus cull, so a sparse branch never collapses). Default
  state: COLLAPSED at dense positions (the noise fix); clicking the
  header expands just that branch (per-branch `expanded_sideline_groups`
  node-id set, cleared on game change — same pattern as
  `expanded_sidelines`); a "compact" toolbar toggle in the sideline
  controls row resets them all. Nothing is culled — every row is still
  reachable by one click (the task requires no extra culling in T1a).
  The header row replaces the group's rows, so dense positions get
  FEWER rows (strictly additive: sparse games render exactly as before;
  no metric/rect changes — the layout guards are untouched).
  T1b (separate commit): the focus window's window size becomes a
  persisted slider, 4/8/16/32 plies (`sideline_focus_plies=`, default 8
  = today's constant; off = no cull at any window). Near behavior at the
  default is byte-identical.
- **State at handoff (2026-12-29 evening session): NO CODE YET. Tree
  clean, HEAD = `f017fb8` = origin/main, release staging re-verified
  (binary SHA-256 matches). TWO USER DECISIONS THIS SESSION: (1) the
  v0.2.0 release page is DEFERRED AGAIN (user chose "Defer again" when
  offered both publish paths — do not re-offer unprompted; everything
  stays staged in dist/); (2) the DATABASE UPGRADE sketch got NO
  sign-off — the user chose "discuss more": the three builds are being
  refined in chat BEFORE any code. Rule 1 stands: no schema decision,
  no code, until an explicit sign-off is recorded here.
  **UPDATE, same evening: SIGN-OFF LANDED — the user answered the four
  refinement questions with "do it I trust you 1": BUILD 1 — SCALE KIT
  is APPROVED, with the sizing decisions delegated to the agent and
  recorded below. Builds 2/3 remain unapproved.
- **SIGN-OFF 2026-12-29 (evening session, user: "do it I trust you 1").
  BUILD 1 — SCALE KIT, sizing judgment delegated ("I trust you") and
  recorded here: target scale 10k–100k games (SQLite + LIMIT/OFFSET
  window pagination is right for that; no cursor redesign); backup story
  = "Export all as PGN…" + "the library IS the backup: copy library.db"
  documentation (no automatic backups in Build 1); position search stays
  OUT (Builds 2/3 need their own sign-off later). Scope, three commits:
  (1) pagination — `Library::list` gains limit/offset, the games panel
  fetches per visible window instead of materialising every row, `[`/`]`
  and the filter cache adapt; (2) FTS5 header search — EXTERNAL-CONTENT
  fts5 virtual table over (white, black, event, opening, round, site),
  ADDITIVE v4 schema, populated on store/import, idempotent backfill on
  open (the `has_column` pattern), filter box routes word-like queries
  to FTS MATCH and keeps LIKE otherwise; rusqlite is already bundled —
  NO new crates; (3) export — "Export all as PGN…" (one multi-game
  file) + the backup doc note. Tests: pagination boundaries, FTS query
  routing, backfill idempotence, 10k synthetic import perf smoke
  (skip-if-slow, wall-clock bound). Standard gates + soak per commit
  series. NOTE: the user's real library must never be opened by any
  script or test — the perf smoke uses a temp DB.
- **LANDED 2026-12-29 evening (Build 1 complete, above sign-off):
  HEAD = `15fad92` = origin/main, tree clean, THREE commits:
  `9d111ef` (pagination — `Library::list_page` window+total, `row_rank`,
  end-anchored clamp; App window auto-sizes 64..4096 from the viewport,
  `[`/`]` walk the FULL filtered set via absolute index/rank), `08f7853`
  (FTS5 header search — additive v4 schema, EXTERNAL-CONTENT `games_fts`
  over white/black/event/opening/round/site, idempotent backfill on open,
  `fts_match_query` routes word-like queries to FTS with `*` = prefix,
  LIKE fallback otherwise; NO new crates), `15fad92` (export all —
  `Library::export_all_pgn` + "📤 Export all as PGN…" in the 📂 File
  menu + the README backup story: the library IS the backup, copy
  library.db). Tests 137 → 142 (+5: pagination boundaries + row_rank for
  all orders; App window walk; FTS routing + v4 backfill idempotence +
  rebuild-repairs-drift; 10k perf smoke, wall-clock bound; export
  round-trip). Gates green at `15fad92` (fmt, clippy both, rustdoc -D
  warnings, 142/142 + corpus BOTH configs, release selftest, set_var
  grep empty); pushed; CI + soak recorded in SESSION_REPORT.md.
  **GOTCHAS found this session (read before touching library.rs):**
  (1) the FTS5 'delete' command needs the row's OLD column values — fed
  empty strings it CORRUPTS the index; index newly inserted rows with a
  plain insert only; (2) SQLite tuple comparisons with a NULL component
  are never true — the ByDate rank uses a COALESCE('9999') sentinel
  (NULLs sort last); (3) FTS matches TOKENS not substrings — "P0" does
  not match "P01", a trailing `*` is the prefix operator; (4) the offset
  clamp is `min(offset, total - limit)` (window ENDS at the set's end),
  never `total - 1`; (5) `ensure_window_covers` must not shift past
  `total - 1` or the clamp drops the selection. **Builds 2 (cheap
  position search) and 3 (deep eval farm) remain UNSIGNED — no code.**
  **USER-VERIFIED (eyes-on, 2026-12-29 evening): Build 1 PASSES — the
  user ran the full check on an isolated config
  (`PGNREADER_CONFIG=/tmp/pgnreader-eyeson-build1`, course file loaded)
  and reported "All good": the 166-game import, the (166) count, FTS
  search (token + prefix + the opening field), `[`/`]` walking the
  filtered set, and the Export-all flow. The isolated config saved
  cleanly (v4 library, prefs round-tripped); the real config/library
  were never touched; the check environment was removed after. Do NOT
  re-run this check unless the library query paths, the games panel or
  the FTS routing change.**
- **SIGN-OFF 2026-12-29 (late evening, user: "I meant Build 2. Close
  the release tab, write the Build 2 sign-off into handoff.md and start
  on position search"). BUILD 2 — POSITION SEARCH, CHEAP is APPROVED;
  the v0.2.0 release page stays DEFERRED (the publish tab was closed
  unpublished at the user's word — do not re-offer unprompted). Scope,
  per the sketch above: store every position's FEN hash along each
  game's MAINLINE + VARIATIONS in an additive
  `positions(game_id, ply, fen_sha, fen)` table (schema v5, the
  established has_column/idempotent-migration pattern; populated on
  store/import, backfilled on open); search = hash the query FEN, index
  lookup — exact-position / FEN search, no engine, fast at 10k+. UI:
  find games by position — paste a FEN and/or use the current board
  position, results list, click loads the game and jumps to the ply.
  Build 3 (deep eval farm) remains UNSIGNED. The user's real library
  must never be opened by any script or test (backfill tests use temp
  DBs). NOTE: the fen_sha is the sha256 of the NORMALIZED position FEN
  (piece placement + side to move + castling + ep + halfmove/fullmove
  normalized consistently at store AND query time) — the normalization
  rule is the one correctness-critical decision; record it here when
  implemented.
- **LANDED 2026-12-29 late evening (Build 2 complete): HEAD = `4b9bc43`
  = origin/main, TWO commits: `429a40c` (library side — additive v5
  `positions(game_id, ply, fen_sha, fen)` table, one row per position of
  a game's FULL tree (mainline + variations), populated on
  store/import, idempotent backfill on first v5 open; `find_by_position`
  + `position_node_of`) and `4b9bc43` (UI — "🔍 Find position…" in the
  📂 File menu: FEN box pre-filled with the current board position,
  Search/Enter runs the query, results list one row per game with the
  first-match ply, clicking a row LOADS the game and JUMPS the board to
  the matched position via `position_node_of` + `goto_node`; the jump is
  consumed after the window closure — the board-borrow discipline).
  Tests 143 → 144 (+2: library storage/backfill/normalization; App
  window search + jump lands the board exactly on the FEN).
  **THE NORMALIZATION RULE (as built, the correctness-critical
  decision): a position's identity is its FEN's FIRST FOUR fields —
  placement, side to move, castling, ep target. The halfmove/fullmove
  counters are EXCLUDED (the same position reached by different move
  orders is one position). Position FENs come from
  `Fen::from_position(..., EnPassantMode::Always)` — the play-mode-saga
  guard — so stored hashes match live board FENs. A position reached by
  several branches is stored once per (game, ply), first node wins
  (UNIQUE + INSERT OR IGNORE); a game reaching it twice is ONE search
  result at its earliest ply.** GOTCHAS this session: (1) a stray
  `.DS_Store` slipped into the first commit — removed + `.DS_Store`
  gitignored (amended before push); (2) egui 0.29's `Ui::memory()` takes
  a reader argument — the Enter-in-box path uses
  `key_pressed(Enter) && response.has_focus()` instead; (3) the test
  fixture's root-variation FENs must account for the board replaying
  root variations FIRST (a white-numbered `(...)` group becomes the
  mainline — the fixture was rebuilt around a black-numbered mid-game
  sideline instead). Gates green at `4b9bc43`; pushed; CI + soak
  recorded in SESSION_REPORT.md. **Build 3 (deep eval farm) remains
  UNSIGNED — no code.**
  **USER-VERIFIED (eyes-on, 2026-12-29 late evening): Build 2 PASSES —
  the user ran the full check on an isolated config
  (`PGNREADER_CONFIG=/tmp/pgnreader-eyeson-build2`, course file loaded)
  and reported "All good, no surprises": the import, the pre-filled FEN
  box, Search/Enter, the results list, the load-and-jump landing on the
  matched position (status-bar FEN matched the box), "Use current
  position" tracking the board, and the bad-FEN error. The real
  config/library were never touched; the check environment was removed
  after. Do NOT re-run this check unless the position-search paths or
  the Find-position window change.**
- **v0.3.0 TAGGED + STAGED 2026-12-29 (late evening, user chose "v0.3.0
  release" from the parked list): HEAD = `92d374f` = origin/main, CI
  GREEN. The version bump (`52283b8`, tag v0.3.0 → that commit) + the
  binary + notes are staged in dist/ (`pgnreader-0.3.0-macos-arm64`,
  SHA-256
  `527a7d27b34d31763630a80ff5db4c17d3f223716a6c8107b85cdf303330e821`,
  `RELEASE-NOTES-v0.3.0.md` — the notes are ALSO on the clipboard when
  staged). The release PAGE is not published yet (the user's publish
  step: open releases/new?tag=v0.3.0, paste, drag the binary, Publish
  — the browser tab + Finder were opened at staging time). v0.2.0's
  page is STILL unpublished (deferred twice; its binary + notes remain
  staged too — publishing v0.3.0 first makes v0.2.0's page optional).
  **CI GOTCHA (cost the evening): the v0.3.0 bump commit and one retry
  went RED on "Tests (default features)"/"(sound feature)" with NO
  readable log — the anonymous check-runs API gives the step conclusion
  but the run-log endpoint 403s without auth, and the diff between red
  and green was TWO VERSION STRINGS. Local runs were green (144/144 +
  corpus, both configs, 3x the 10k smoke). Diagnosis: a runner-side
  flake (likely the 10k perf smoke's wall-clock bounds under load, or
  a race the local machine does not reproduce) — UNCONFIRMED. FIX
  LANDED (`7b72767` + `92d374f`): both test legs now `tee` their output
  to a file and a failure-only step uploads it as an artifact, so the
  NEXT red run names the test. The run after that patch went GREEN —
  consistent with a flake, not a code fault. If a red run returns, read
  the artifact BEFORE theorizing. NOTE: `--no-fail-fast` is a CARGO
  flag, not a test-harness one — `cargo test -- --no-fail-fast` fails
  with "Unrecognized option".**
- **v0.3.0 RELEASED 2026-12-29 (late evening): the release page is
  PUBLISHED and VERIFIED — https://github.com/IronChris/pgnreader/releases/tag/v0.3.0
  ("v0.3.0 — the database upgrade", published 2026-12-29T16:28Z, tag
  v0.3.0 → `52283b8`). The asset
  `pgnreader-0.3.0-macos-arm64` (8,912,608 bytes) was DOWNLOADED BACK
  and its SHA-256 verified: `527a7d27b34d31763630a80ff5db4c17d3f223716a6c8107b85cdf303330e821`
  — byte-identical to the staged binary and the notes' recorded hash.
  **THE AUTH GAP IS CLOSED: the user ran `brew install gh` + `gh auth
  login` (account IronChris, keyring, refresh token valid to ~mid-2027)
  at the user's own initiative after the manual publish attempts kept
  failing (a draft that never published — the user's browser-side
  publish did not land; the API showed zero releases until gh
  published it). FUTURE RELEASES: the agent publishes them directly —
  `gh release create <tag> dist/<binary> --notes-file dist/<notes> --
  title <title>` (gh lives in /opt/homebrew/bin — add it to PATH).
  The v0.2.0 page remains UNPUBLISHED by continued choice; its binary
  + notes stay staged in dist/ (publishing v0.3.0 first makes it
  optional — do not re-offer unprompted).**
- **SIGN-OFF 2026-12-29 (late evening, user: "Go with A — mainline-only,
  new `evals` table, dedicated farm engine, threshold query in v1. Write
  that sign-off into handoff.md, then start on the schema and
  migration."). BUILD 3 — DEEP EVAL-FARM SEARCH, OPTION A, with the
  agent's recommended defaults on every open decision (the user took
  the recommendation wholesale; recorded here as the agreed scope):
  (1) SCOPE: MAINLINE ONLY for v1 — the farm analyzes each game's PGN
  mainline (~80 positions/game typical); the schema does NOT foreclose
  variations later (evals key on (game_id, ply) + fen_sha, so a later
  variation pass is just more rows). (2) STORAGE: a NEW additive v6
  `evals(game_id, ply, fen_sha, depth, cp, mate, wdl, analyzed_at)`
  table — `positions` (Build 2) stays untouched; a row's EXISTENCE =
  "analyzed" (resume-after-interruption is free); deleting evals never
  touches game data. (3) WORKER: a DEDICATED engine process on a
  background thread with its OWN channel (the play-engine lesson: never
  share a UCI state machine); fixed depth per position (12–14), batched,
  pause/stop controls, the stall-watchdog pattern reused; progress via a
  small "Analyze library" window (analyzed/total, current game,
  pause/resume) polled by the frame loop like `poll_play_engine`. (4)
  QUERY v1: a "Deep search" window — threshold + perspective ("games
  where White's eval dropped below −1.0 at any point"), results list
  game + ply + eval, click loads and jumps (Build 2's jump machinery).
  NOT v1 (explicitly): blunder/eval-swing queries, per-game eval graphs,
  variation analysis, opening-trunk queries. Effort agreed: ~2 sessions
  (farm + storage + UI) + ~half (query). Tests: fake-engine farm
  determinism (the stuck-engine fake pattern), eval storage round-trip,
  resume-after-interruption, query boundaries, a small-N live-engine
  farm smoke (ignored, wall-clock bound). Standard gates + soak. The
  user's real library must never be opened by any script or test.**
- **LANDED 2026-12-29 (late evening, Build 3 COMPLETE): HEAD = `213deb5`
  = origin/main, THREE commits: `b53294d` (the v6 `evals` table —
  additive, keyed (game_id, ply) like `positions`, White-perspective
  cp + SIGNED mate + per-mille WDL, nothing to backfill; `upsert_eval` /
  `unanalyzed_mainline` / `eval_progress` / `clear_evals_for` /
  `find_by_eval`), `4d2e51d` (the farm runtime — `Msg::Eval` +
  `Engine::eval`/`take_eval_result` on a DEDICATED third engine
  (Threads 1/Hash 64/WDL on), the per-frame pump, the wall-clock stall
  watchdog (one re-send then PAUSE + report — a farm stall kills
  nothing), the "🔬 Analyze library…" progress window with
  Start/Pause/Resume/Stop/Close — closing the window stops the farm,
  progress is durable), `213deb5` (the "🔎 Deep search…" threshold
  query — side + centipawns, results with formatted evals, click loads
  and jumps to the ply; `load_and_jump_to_ply`). Tests 145 → 147 (+3:
  storage/worklist/threshold-query; the fake-engine farm pump +
  watchdog; the deep-search window + jump) + 1 new IGNORED live-engine
  farm smoke (passed locally ~1.6 s). Gates green at `213deb5`;
  pushed; CI + soak recorded in SESSION_REPORT.md. **GOTCHAS: (1) the
  threshold query's MATE handling — a separate OR-branch for mates was
  swallowed by the NULL cp (`cp <= ?` is never true for NULL) and the
  side flag was inverted; the fix scores a mate as ±100000 cp in ONE
  COALESCE/CASE comparison; (2) `Ui::radio_value` wants a shared mutable
  value — a bool side toggle is two `selectable_label`s; (3) a doc
  comment's `<side>` parsed as an unclosed HTML tag (rustdoc -D
  warnings — the f36d863 lesson). FARM_DEPTH = 12 (the signed-off 12–14
  band's low end; stored per row so a deeper pass can overwrite).
  NOT built (explicitly out of v1): blunder/eval-swing queries, per-game
  eval graphs, variation analysis, opening-trunk queries.**
- **SIGN-OFF 2026-12-29 (late evening, user: "fix the encoding gap" after
  the MEGA-scale test hit it): LATIN-1 FALLBACK ON PGN FILE READS. The
  bug: a real 35k-game collection (KingBase part 1, rozim/ChessData) has
  10 stray Latin-1 bytes (Icelandic "Hoyvík") — invalid UTF-8 — and the
  app's `read_to_string` refused the whole file. The fix: when a PGN file
  read fails with a UTF-8 error, re-read the bytes and decode as Latin-1
  (every byte maps to a character — it never fails), with a status-line
  note that non-ASCII names may show oddly. Scope: the three read sites
  (app `load_path`, `Library::import_file`, `Library::import_as_course`)
  via ONE shared helper; a test with a stray Latin-1 byte (imports +
  parses; the UTF-8 path unchanged). NO new dependencies. Discovered
  during the MEGA-scale eyes-on test (the v0.4.0 release is ON HOLD
  until this lands + the user's Build 3 verdict).
- **MEGA-SCALE TEST RESULT 2026-12-29 (the 13.5M-game Lumbras file): the
  import OOM-KILLED the app (exit 137 / SIGKILL — the user's system ran
  out of application memory). Root cause, in the code: the import path is
  all-or-nothing in memory THREE times over — `read_to_string` pulls the
  whole 12.4 GB file into one String; `pgn::parse` parses EVERY game into a
  Vec<PgnGame> before any import; only then does `import_games` write rows.
  Invisible at 166 games, guaranteed OOM at 13.5M. The same bug lurks in
  `load_path` and `import_as_course`. THE FIX (user-identified: "we need a
  progress bar... paging, cannot do the whole file in one, like `more`
  handles files") — PROPOSED, AWAITING SIGN-OFF: (1) STREAM the import —
  a BufReader splits games on the fly (the boundary logic exists in
  `split_original_games` — it becomes incremental), parses ONE game at a
  time, inserts in BATCHES (e.g. 500/transaction; memory flat regardless
  of file size; batches commit as they go); (2) a PROGRESS BAR on a
  background thread (the farm's pattern — own channel, frame loop polls):
  imported/estimated-total + elapsed + cancel; the total from a cheap
  `[Event ` line-count pre-pass or a live count; (3) a SIZE GUARD on
  `load_path` (above ~100 MB: "use Add to library… instead" — opening a
  12 GB file as a game is nonsense). CONDENSED FORMATS (SCID .si4 /
  ChessBase .cbh) — RECOMMENDED AGAIN on the record: PGN-as-source-of-truth
  is the library's foundational decision; SCID/CB readers are
  format-reverse-engineering with licensing gray areas; the SQLite library
  IS the condensed store; the 80/20 is GZIP PGN support (one crate, flate2,
  noted prominently) as a SEPARATE later sign-off. Test data: Lumbras
  Gigabase OTB Complete — 13,479,100 games, 12.4 GB, valid UTF-8 throughout
  (the 7z stays in ~/Downloads; the extracted copy + temp DBs were wiped
  after the test). The app died mid-import — no partial rows to clean.
  **The v0.4.0 release stays on hold until the streaming import lands (a
  release that OOM-kills on big files is not a release) + the user's Build
  3 verdict.** Also pending in the tree (uncommitted): the piece-tuning
  v2 (stronger shade + drop shadow — the user said "pieces ok so far";
  commit awaits their final word).
- **SIGN-OFF 2026-12-29 (user: "yes please, we need it" after the OOM
  test): THE STREAMING IMPORT + PROGRESS BAR is APPROVED, exactly as
  proposed above: (1) STREAM the import (BufReader splits games on the
  fly, parse one at a time, batched transactions — memory flat at any
  file size); (2) PROGRESS on a background thread (the farm's pattern:
  own channel, frame loop polls; imported/total + elapsed + cancel);
  (3) SIZE GUARD on load_path (~100 MB: point to "Add to library…").
  Gzip PGN support stays a SEPARATE later sign-off (not in this scope).
  The user's note: "I am 59, the old times it was the only way:)" —
  streaming is the discipline; keep it.
- **SIGN-OFF 2026-12-30 (~01:30, user: "Sign-off given — record it in
  handoff.md and let the night crew start on the game tree. Do
  headers-first indexing so the library is usable by morning."):**
  THREE approvals recorded here BEFORE code, per rule 1:
  (1) **THE LIBRARY-WIDE MOVE TREE is APPROVED** — the night crew BUILDS
  it per the NIGHT_PROMPT.md sketch: an additive `move_tree` edges table
  (parent, ply, san, games-count), a resumable background builder job
  (the index-job pattern, MAINLINE ONLY for v1), and a drill-down UI
  (root moves with counts → click → children). The sketch's hard
  constraint stands: precomputed + stored, never walked in the frame
  loop. Scope notes (variations, membership lists, filtered subsets =
  NOT v1) stand.
  (2) **HEADERS-FIRST INDEXING is APPROVED** — the "📊 Index library"
  job builds the FTS index FIRST (seconds–minutes at MEGA scale), THEN
  the positions; a new intermediate marker (`user_version = 1002` =
  headers live, positions pending) lets word-search go live while the
  position replay grinds on. Landed this session (see the LANDED entry
  below).
  (3) **THE INDEX JOB RUNS ON THE REAL LIBRARY OVERNIGHT — this run
  ONLY** (the user's explicit word; the never-touch-the-real-library
  rule still stands for every script and test): the hidden
  `--index-library <db>` CLI flag runs the job headlessly with printed
  progress. Headers finish in minutes; POSITIONS WILL TAKE DAYS at
  13.5M games (the measured 54k ≈ 34 min extrapolates to ~week-scale
  single-threaded) — it is durable/resumable, so it simply keeps
  running; parallelizing the replay across cores (the old option B,
  now only for the index job) is the obvious lever — OFFERED, still
  NOT signed off.
- **MEGA-SCALE IMPORT VERIFIED + "failed again" INVESTIGATED
  (2026-12-30 ~01:10, post-`686e1d3`): the user ran the FULL 13.5M-game
  Lumbras import through the app themselves and reported "it failed
  again, but imported much more this time." THE IMPORT IS COMPLETE:
  `games` holds 13,479,263 rows (ids contiguous; the source file has
  13,479,096 `[Event ` lines + the user's 167 earlier games; the LAST
  row is the file's LAST game — verified against the file tail). The
  deferred marker (user_version 1001) is set — the CORRECT post-import
  state. NO crash artifacts tonight (no panic report, no JetsamEvent
  since yesterday's OOM era; the catch_unwind fix would have reported
  a panic message). The "failed" reading is UNVERIFIED — prime suspect:
  the alarming "Indexes are deferred" warning text read as failure, or
  a mid-run status misread. ASK THE USER FOR THE EXACT MESSAGE before
  any code (NIGHT_PROMPT.md item (a)). The index job has NEVER run at
  MEGA scale (54k sample: 34 min positions; 13.5M ≈ many hours–a day+;
  durable/resumable; parallel replay = the unsigned option-B lever).
  **TONIGHT'S SIGNED-OFF TASK: the LIBRARY-WIDE MOVE TREE ("a tree of
  all games, like lichess has") — SKETCH + hard constraints + the
  unattended-night fallback are in NIGHT_PROMPT.md; the sign-off must
  be recorded here BEFORE code (rule 1).**
- **LANDED 2026-12-29 (fresh session, the import/indexing split COMPLETE):
  HEAD = `686e1d3` = origin/main, tree clean, CI GREEN (check-runs API,
  the single "fmt / clippy / doc / test" leg completed/success). THE MEGA-SCALE IMPORT
  IS FIXED: measured ~20,100 games/s on a 54,008-game Lumbras sample
  (2.7s for the import) — a ~57x speedup over the old ~350 games/s,
  ChessBase-class. The deferred position job replayed the same 54k games
  in ~34 min (the heavy work still exists — now OFF the import path, on
  demand, backgrounded, resumable); the FTS rebuild took 0.1s; both
  indexes verified answering after the job. THE WORKER-CRASH FIX landed
  too: both workers wrap their work in `catch_unwind` and report panics
  as Failed with the message (`panic_message`) — the ~198k-game silent
  death can no longer happen silently. MEASUREMENT PATH: the hidden
  `--perf-import <pgn> <db>` CLI flag in main.rs (headless, no config
  touched — the isolated discipline; the DB path is the argument).
  GOTCHAS found this session (read before touching library.rs): (1) an
  EXTERNAL-CONTENT FTS5 table CANNOT report per-row missing entries —
  its rowids mirror the content table whether indexed or not, and the
  'delete' command on a never-indexed row reports "malformed" — so the
  job's FTS phase is ONE batched `rebuild` (0.1s for 54k games; the
  position replay, not the FTS, is the heavy half); (2) the deferred
  marker is `PRAGMA user_version = 1001` (`DEFERRED_MARKER`) — an
  internal value above the real schema version; `open_at` returns early
  on it (an open must NEVER do heavy index work) and the query guards
  read it (FTS routing falls back to LIKE; `find_by_position` reports no
  results — never a wrong answer over a partial index); (3) the sync
  test twin `index_library_sync` must KEEP the channel receiver alive —
  the worker treats a dead receiver as "the user stopped" (the
  production stop path) and bails after one window; (4) `store_game`
  keeps its eager single-game position indexing (one game's replay is
  trivial; only the BULK import defers); (5) tests that assert on FTS
  routing must run the index job first (the index is built on demand).
  Tests 149 -> 151 (+2: the library-level split semantics + the App-level
  job wiring). Gates green at the commit (fmt, clippy both, rustdoc -D
  warnings, 151/151 + corpus BOTH configs, release selftest, set_var
  grep empty); soak + CI recorded in SESSION_REPORT.md when they finish.
- **SIGN-OFF 2026-12-29 (fresh session, user chose "A: Split import from
  indexing" from the offered options): THE IMPORT/INDEXING SPLIT is
  APPROVED. Scope: (1) IMPORT STORES GAMES FAST — read + parse + store
  the PGN + a cheap dedup hash; NO position replay, NO FTS5 indexing at
  import time. (2) A SEPARATE on-demand "📊 Index library" background job
  (the eval-farm pattern — own thread, own channel, progress window,
  pause/stop) builds the position index + the FTS5 header index lazily.
  (3) The worker-crash fix folds in: the import/index workers wrap their
  work in `catch_unwind` and report panics as `Failed(msg)` instead of a
  silent channel disconnect, plus a memory guard so a runaway import
  cannot OOM the app. (4) Perf-verified on the Lumbras file (13.5M games)
  with an ISOLATED config (`PGNREADER_CONFIG=/tmp/...`) — the goal is
  ChessBase-class throughput (thousands of games/s vs the old ~350).
  Alternatives B (parallelize the all-at-once path, ~2–3x) and C (leave
  as-is) were offered and NOT chosen. Written here BEFORE code per rule 1.
- **LANDED 2026-12-29 evening (the MEGA-scale import perf fixes):
  HEAD = `4bee5a9` = origin/main, tree clean, CI green. TWO commits on
  top of the streaming import (`4c7a8d6`): `4bee5a9` (the dedup index +
  the batched transaction). THE IMPORT IS NOW CORRECT BUT STILL SLOW:
  measured ~350 games/s (release build) on the 13.5M-game Lumbras file;
  ChessBase does it in MINUTES (~10-30x faster). The remaining cost is
  the per-game work ChessBase does NOT do at import: sha256 dedup
  hashing, the POSITION-INDEX BOARD REPLAY (~80 shakmaty moves/game =
  over a BILLION move applications at 13.5M — the dominant cost), and
  FTS5 indexing. **THE NEXT STEP (sketched in NEXT_SESSION_PROMPT.md,
  NOT signed off, NOT coded): SPLIT IMPORT FROM INDEXING — import stores
  games fast (no position replay, no FTS); a separate on-demand "📊 Index
  library" background job (the farm's pattern) builds the position + FTS
  indexes lazily. Recommendation on the record: this (option A). Ask the
  user; write the sign-off here BEFORE code.** ALSO UNFIXED: the app's
  import worker DIED at ~198,500 games ("the worker stopped without
  reporting" — a panic/kill under the egui+engine memory pressure; the
  headless repro ran fine past 690k) — the worker needs `catch_unwind`
  (report panics as Failed) + a memory guard; fold into the indexing
  work. The test data: `~/Downloads/LumbrasGigabase_OTB_Complete.7z`
  (13,479,100 games, 12.4 GB, valid UTF-8; `7z x` to extract). The
  piece tuning v2 (`d7cce18`: 3.5px outline + grey body shade + drop
  shadow, eyes-on "ok") and the Latin-1 fix (`7f85ac2`) are landed.
  **v0.3.0 is PUBLISHED + hash-verified (the gh auth is in place — the
  agent publishes future releases directly). Builds 1-3 all landed +
  eyes-on verified. Schema v6.**
- **State at handoff (2026-12-29 late afternoon): HEAD = `f017fb8`
  = origin/main, tree clean. SINCE the trainer-stats commit: `59893f7`
  (README rewrite + LICENSE (MIT) + docs/screenshot*.png + Cargo.toml
  license/repo fields), `4e1131a` (version 0.2.0 + the v0.2.0 ANNOTATED
  TAG, pushed — refs/tags/v0.2.0 visible, CI green on it), `f017fb8`
  (gitignore dist/). The GITHUB WIKI is published
  (git@github.com:IronChris/pgnreader.wiki.git, branch master: Home +
  7 feature pages + images/analysis-board.png + images/first-look.png).
  **THE RELEASE PAGE IS NOT PUBLISHED — the user's explicit deferral**
  ("leave the release notes for later"): the binary
  (`dist/pgnreader-0.2.0-macos-arm64`, SHA-256
  1200c431a4684a7ddd0e8346964a1bbceb962e9563f3aba4184a130c242f11ac)
  and the notes (`dist/RELEASE-NOTES-v0.2.0.md`) are staged in the
  gitignored dist/; publishing needs GitHub auth the agent lacks (no
  gh, no token — checked); both paths (manual web publish, or a
  one-time `gh auth login`) are written into NEXT_SESSION_PROMPT.md's
  STATUS block. Offer it next session; do not attempt without the user.
  Gates at `f017fb8`: all green (README commit re-ran fmt/clippy/tests;
  the version bump rebuilt + selftested).
- **DESIGN SKETCH 2026-12-29 (late afternoon, user request, NO CODE
  YET — awaiting approval): THE DATABASE UPGRADE — "my games, at MEGA
  scale, searchable by header AND position".** User's wish list:
  (a) save their own games (PGN or a more compact format, or both);
  (b) handle big game counts (MEGA-database scale); (c) good analysis;
  (d) search by header AND by game position. Implemented IN pgnreader
  (the user chose this over a separate SCID-clone project — discussed
  and dropped: SCID 5.2 is GPL, a fork of MIT pgnreader would conflict,
  and a faithful clone is a year of evenings). Current state mapped:
  (a) EXISTS (💾 Save stores branches; byte-faithful round-trips) —
  gap is off-app durability; (b) PARTIAL — SQLite scales to 10k+ but
  `Library::list` has NO pagination (the App materialises every row
  into `library_rows`) and there is no FTS; (c) EXISTS (Stockfish,
  eval bar, PV, WDL, tutor); (d) header search PARTIAL (text/result/
  ECO/date filters), POSITION search ABSENT. The three candidate
  builds, each needing separate sign-off:
  **BUILD 1 — SCALE KIT (recommended first; medium):**
  1. Pagination: `Library::list` gains `limit/offset` (or a cursor on
     `id`); the games panel fetches per visible window instead of
     materialising all rows; `[`/`]` and the filter cache adapt. At
     166 games nothing changes visibly; at 50k the panel stays instant.
  2. FTS5 header search: an EXTERNAL-CONTENT fts5 virtual table over
     (white, black, event, opening, round, site) — additive v4 schema,
     populated on store/import, backfilled on open (the existing
     `has_column`/idempotent-migration pattern); the filter box routes
     to FTS MATCH when the query looks like words, LIKE otherwise.
     rusqlite is ALREADY `bundled` — FTS5 compiles in, no new crate.
  3. Export/backup: "Export all as PGN…" (one multi-game file) + a
     documented "the library IS the backup: copy library.db" note; the
     app must never be the only copy of the user's games.
  Effort: ~1 session for pagination+export, ~1-2 for FTS with the
  backfill migration; tests: pagination boundaries, FTS query routing,
  backfill idempotence, a 10k-game synthetic import perf smoke (skip
  if slow machines — wall-clock bound, NEVER frame counts).
  **BUILD 2 — POSITION SEARCH, CHEAP (medium):** exact-position / FEN /
  moves-from-a-game search. Store each game's PLIES as a compact
  position-chain table (or reuse `content`-level hashing: store the
  sha256 of every position FEN along the mainline + variations in a
  `positions(game_id, ply, fen_sha, fen)` table — additive v4 column
  set); search = hash the query FEN, index lookup. No engine needed;
  fast at 10k+. "Find my games where I reached this position."
  **BUILD 3 — POSITION SEARCH, DEEP (big; only on appetite):**
  background engine farm over the whole library (analyze once, store
  per-ply evals in the same positions table), then query "games where
  I was worse than -1.0 here". This is chessdb-class: needs a
  background-worker design, progress UI, resume-after-interruption,
  and disk-budget decisions (evals for 50k games x 100 plies is real
  storage). NOT recommended before 1+2 are proven.
  Recommendation on the record: 1 first (the unblock), then 2, then 3
  only if wanted. NO schema decision is final until the user picks.
- **This session's two code commits**, both user-signed-off and fully
  verified: `67adea3` (tutor completion
  visibility — eyes-on verified by the user reading "7/31") and
  `f47dba0` (trainer stats window — CI green, soak 35/35; the user
  has NOT yet given an eyes-on verdict on the stats window's layout
  — an optional follow-up check). Gates at `f47dba0`: fmt, clippy
  -D warnings (both configs), rustdoc -D warnings, 137/137 + 1 corpus
  BOTH configs, release selftest; soaks: `67adea3` 35/35 AND
  `f47dba0` 35/35 (20 default + 10 sound + 5 live-engine), zero
  flakes. Full record: SESSION_REPORT.md (gitignored).**
- **SIGN-OFF 2026-12-29 (afternoon session, user-approved via chat):
  TRAINER POLISH — streaks/stats on the v3 `lines` schema** (the
  "Chessable-style trainer polish" deferred item, chosen from the
  STATUS block's optional list). Scope agreed in chat: a trainer view
  over the `lines` table showing due/learned counts, streaks and
  accuracy — built on the existing SM-2 schedule (`upsert_line` /
  `review_line` / `due_lines` / `due_count`; schema stays ADDITIVE,
  new columns via the existing `has_column` migration pattern). No
  new dependencies. (Landed alongside: the completion-visibility fix
  below — `67adea3`.)
- **LANDED 2026-12-29 `67adea3` (user-signed-off, eyes-on verified:
  the user read "7/31" — the true line length): tutor completion
  visibility. (1) The gold banner states completion explicitly
  ("🎓 TUTOR COMPLETE — N/M correct"); (2) a per-frame net announces
  "Tutor complete..." ONCE per session regardless of the settle path
  (`tutor_complete_announced` one-shot; start/stop/game-change reset,
  retreat re-arms); (3) the score DENOMINATOR is the line's length,
  not the settled count — the old "9/9 (9/9)" read as finished mid-
  session (user-reported); banner shows "ply k/M", toolbar "N/M".
  +2 tests → 135/135 + 1 corpus BOTH configs, gates green, CI green
  (soak recorded in SESSION_REPORT.md when it finishes). The deep-line
  eyes-on check that found this: the quiz
  flow itself WORKS eyes-on (17-ply and 31-ply lines both ran);
  the original "no tutor complete" was the invisible-end bug fixed
  here. DO NOT re-run the deep-line completion check unless the tutor
  completion paths change.**
- **SIGN-OFF 2026-12-29 (afternoon session, user-approved via chat):
  FIX TUTOR COMPLETION VISIBILITY.** The optional deep-line eyes-on
  check (game 2, Be7 branch, 17-ply line) RAN and the quiz itself
  worked — 17/17 plies settled (banner "🎓 TUTOR 6/17 (17/17)", board
  routed into the variation) — but the session end was never visibly
  announced: no "Tutor complete" reached the screen, and the gold
  banner looks IDENTICAL mid-session and at the end ("N/N (N/N)" vs
  "N/M (N/M)" is the only difference, easy to miss). User: "the
  handling is not very intuitive" — signed off the fix direction:
  (1) the banner itself reports completion (e.g. "🎓 TUTOR COMPLETE
  6/17" when `is_complete()`), and (2) completion is announced
  regardless of which path settled the last ply (a per-frame check
  that fires `tutor_complete_status` once when a live session is
  complete — the reveal path's `if !session.is_complete()` guard and
  the move path both exist, but any settle path that misses them
  leaves the session silently done). Scope: visibility + robust
  announcement ONLY — no change to scoring, scheduling, or the
  approved tint values.
- **State at handoff:** HEAD = `ef849eb` — **SESSION 2026-12-29 (morning,
  per NEXT_SESSION_PROMPT.md): BOTH signed-off tasks LANDED.**
  T1a (`fc9ec60`): dense sideline groups collapse under a "▸ (N
  variations)" header — a branch rendering > `SIDELINE_GROUP_THRESHOLD`
  (4) rows (post-cull, compact count) shows ONE header instead of its
  rows, collapsed by default; click opens just that branch
  (`expanded_sideline_groups`, cleared on game change); a "compact"
  button (visible only while a group is open) resets them all. Nothing
  culled; strictly additive; layout guards untouched. Design decision
  (option (ii), justified in the T1a commit) is recorded above.
  **T1a USER-VERIFIED (eyes-on, 2026-12-29): the group headers PASS on
  game 2 of the course file ("look right") — do NOT re-run this check
  unless the sideline rendering or the group logic changes.** (T1b's
  Window slider and T2's deep 🎓 are NOT yet eyes-on verified — the
  first candidate checks for the next session; the app was left running
  with the course file loaded for that.) **T1b USER-VERIFIED (eyes-on,
  2026-12-29, agent-read screenshots): window 4 → clean list (0 rows,
  21 culled), window 16 → rows + group headers back (Bd3 row, "▸ (5
  variations)", "▸ (10 variations)"), slider value persisted to the
  config through the app's own save — PASS.** (T2's deep 🎓 remains the
  only unverified piece; the user's config was temporarily set to
  focus=true/window=4 for the check — backup
  /tmp/pgnreader-config-backup-20261229-b.) **FOLLOW-UP `0e6859f`
  (user-signed-off, separate commit): the `T` shortcut starts a tutor
  session on the nearest sideline BEHIND the cursor (expanded → deepest
  sub-variation row; compact → the sideline's main line; play mode
  refuses) — the keyboard path around the tiny 🎓 hit target (the
  eyes-on check showed the button is hard to hit; the user navigated
  instead of quizzing). Test `t_shortcut_quizzes_the_nearest_sideline`;
  132/132 + corpus both configs; CI green. USER-VERIFIED (eyes-on,
  agent-read screenshot): T started a session on game 2's root-variation
  branch (toolbar "🎓 Tutor 0/0", board routed onto Nf6 ★). The 17-ply
  deep line on the Be7 branch remains covered headlessly only —
  optional redo. Config backups taken during the checks:
  /tmp/pgnreader-config-backup-20261229-{b,c} (both hold the
  pre-check sideline_focus=false / sideline_focus_plies=8; the current
  config matches — nothing to restore). **HIT-TARGET FIX `9e07e58`
  (user ask, same day): the 🎓 button's INTERACTION rect is now 44x28
  centered on the glyph (`Ui::interact` under a stable node-derived id;
  the drawn button stays small — row layout untouched, guards green).
  132/132 + corpus both configs, CI green. **USER-CONFIRMED (2026-12-29):
  the user clicked the 🎓 (not T) and scored 7/7 — the bigger target
  works.** **TUTOR VISIBILITY `53452f9` (user-approved 1+2, same day):
  the eyes-on check exposed that a live session was nearly invisible
  ("I scored 7/7 but don't see tutor mode") — now (1) a persistent gold
  "🎓 TUTOR correct/settled (done/total)" banner in the STATUS BAR for
  the whole session, and (2) a SUBTLE theme-aware green tint on the
  move-list cells of the session's line (only when not active/comment-
  amber — stronger signals win; paint-only, caps guards green). Test
  `tutor_session_is_visibly_flagged`; 133/133 + corpus both configs;
  CI green.**
  T1b (`2ebfc1d`): the focus window's size becomes a persisted slider
  (`sideline_focus_plies=`, 4/8/16/32 step 4, default 8 = the old
  constant; own row, only while "near" is on — width budget intact).
  Smaller window = the opt-in STRONGER second cull level. Course-file
  numbers (noisiest game): worst rows off=157 / on(8)=106 / w4=81;
  last-fifth off=157 / on(8)=49 / w4=16. T2 (`ef849eb`): sub-variation
  quizzing — every expanded sideline row (depth > 0) offers its own 🎓;
  the session quizzes root→…→that row + its FULL continuation to the
  leaf (uncapped, `start_tutor_on_line` machinery, validation before
  building). Schedule identity unchanged (SAN hash under the game's
  library id; no schema change). Metrics: `SidelineRow.quiz_node` /
  `SidelineRowOutcome.quiz_line`; `sideline_quiz_roots`/`_rects` stay
  parallel to rows. BUG fixed en route: the quiz-button assign ran for
  every rendered row — a later unclicked button clobbered an earlier
  row's click; now only a clicked button assigns. +3 tests → 131/131 +
  1 corpus BOTH configs, all gates green, CI green through `77e50f9`
  (the gitignore chore after `ef849eb`; check-runs API), final soak
  35/35 (see SESSION_REPORT.md). Test-side
  note: row-level tests open groups via the new
  `open_all_sideline_groups` helper (the collapse has its own test).
  Earlier same day: NIGHT SESSION 2026-12-29
  (unattended, ~22:20–06:00, per the user's request): the spaced-
  repetition COURSE/QUIZ extension LANDED — (a) "📚 Import as course…"
  (`1bc043c`: `Library::import_as_course` — the games go into the library
  AND every game's mainline is scheduled as a quiz line under the SAME
  identity the tutor uses, so no double-scheduling; idempotent re-import);
  (b) VARIATION quiz (`809ddf2`: `TutorSession` carries the line's node
  indices; `start_tutor_on_line(branch, chain)` quizzes ANY line; every
  sideline root row offers a "🎓" button — the variation's line schedules
  under the game's id, distinct from mainline rows); (c) course-file scale
  check (`2692ac9`, skip-if-missing); (d) toolbar declutter (`170217e`:
  Open / Add to library / Import as course / Train due moved behind ONE
  "📂 File" menu, due count on the label — behavior-preserving, layout
  guards green). +4 tests → 128/128 + 1 corpus BOTH configs, all gates
  green, CI green through `170217e`. The final soak then caught THREE
  test-side races (all in tests added this session — a live-engine test
  whose 8 s watchdog fired before its own 12 s bound under load, a
  no-engine watchdog test that asserted "request sent" on a game the
  watchdog had already ended, and a clock/stop test whose live engine
  advanced the board past the expected move): all three fixed at the root
  cause in `72dd1bd` (test-side only, no production change), CI green.
  A THIRD soak then caught one more flake — the 960 start PRNG was seeded
  with `subsec_nanos` alone (~100 ns resolution), so two consecutive
  `start_play_game` calls could draw the SAME start and dedup to one row;
  fixed in `7a4ffdf` by mixing seconds+nanos (verified 30x), CI green.
  Full record: `NIGHT_REPORT.md` (gitignored).** — earlier same day
  (evening): the play-mode saga closed with THREE fixes —
  (1) the STALL WATCHDOG (`1cf4d09`, see below); (2) the EN-PASSANT FEN
  BUG (`c4006ac`: `BoardState::fen()` serialized with `EnPassantMode::
  Legal`, which DROPS the ep square when no capture is legal — the engine
  got a position without it, proposed an ep capture, the board rejected
  it: "Engine move failed: not a legal move" after 26 moves; fixed to
  `Always` everywhere + regression test); (3) the FEN-SYNC GUARD
  (`77263d5`, user ask: "verify they match before sending `go`":
  `BoardState::fen_sync_ok()` — the FEN must round-trip to the exact
  position in the board's castling mode; the play loop checks it before
  ANY `go` and ends the game loudly ("Position desync — FEN failed its
  round-trip: <fen>") on a mismatch; the full-game live test AND the
  --selftest opera replay check it at every ply; verified over the opera
  game AND a real 960 game. Also this evening: the end-to-end watchdog
  proof with a STUCK ENGINE (`85647b7`: a fake engine that completes the
  UCI handshake but never answers — the full chain re-send-then-give-up
  runs in CI) and opt-in UCI WIRE TRACING (`PGNREADER_ENGINE_TRACE=1`:
  every line in/out of both engine processes, with pids — the aid that
  found df9d3dd). Tests 124/124 + 1 corpus both configs; CI green
  through `77263d5`. **TONIGHT (unattended, user asleep ~22:20–06:00,
  per their request): spaced-repetition COURSE/QUIZ extension — (a) import
  a PGN as a COURSE (games + mainlines scheduled as due quiz lines);
  (b) VARIATION quizzes (path-aware tutor: the session follows the path
  the user NAVIGATED to, judging deviations as misses; bounded variation
  lines from the course file). Menu reorganization only if the core lands
  cleanly. Full plan + rules in NIGHT_PROMPT_TONIGHT.md; report goes to
  NIGHT_REPORT.md.** — earlier same day: play-mode STALL WATCHDOG (`1cf4d09`: a play request the
  engine never answers is re-sent once after 8 s, then the game ENDS with
  "Engine stopped responding" — the "not responding after ~13 moves"
  class can no longer wedge the app; a headless full-game repro against
  Stockfish could NOT reproduce the original stall, so the root cause on
  the user's machine stays unknown — the watchdog is the guarantee),
  CASTLING BY KING-ON-ROOK (`4fbb2d0`: shakmaty already encodes a castle
  as king-takes-own-rook in BOTH modes, so king-on-rook already castled;
  the fix is DISCOVERABILITY — the move-dot overlay now lights the whole
  castle path and `resolve_user_target` accepts drops anywhere along it),
  and the SPACED-REPETITION LINE TRAINER (`c55d8f8`: library schema v3 —
  an additive `lines` table with an SM-2-style schedule; a tutor session
  on a LIBRARY game schedules its main line on completion; a "📚 Train
  due (N)" toolbar button loads the first due line's game and starts a
  session; +2 tests → 121/121 + 1 corpus BOTH configs, all gates green,
  CI green through `c55d8f8`) + **NIGHT-SESSION 2026-12-28
  (unattended, per NIGHT_PROMPT.md): tutor SAN-comparison fix LANDED
  (`06d7f22`: checking mainline moves were unguessable — the expected
  SANs carry `+`/`#` while shakmaty's raw SAN never does; and promotions
  were double-judged with the auto-queen's SAN before the picker opened,
  so every promotion was rejected — both fixed; +6 coverage tests →
  117/117 + 1 corpus BOTH configs, all gates green, CI green on
  `06d7f22`; the T2 coverage tests also cover the TimeControl library
  round-trip, end-of-line tutor completion, library-source tutor, two
  consecutive 960 games through the library store, and stop-mid-game
  with a live clock. Flakiness hunt (T1): 20x default + 10x sound + 5x
  ignored live-engine — all green, no flakes. T4: the selftest gained a
  deterministic chess960 round-trip + clock/tutor smoke checks (`5781b4d`).
  T5 numbers (course-file load ~2–4 ms for 166 games, noisiest-game tree
  layout ~0.26 ms, end rows 157 off / 106 on) are in the report. Full
  record: `NIGHT_REPORT.md` (gitignored)** on top of **TUTOR MODE v1 LANDED
  (`64c743b`: guess-the-move on the main line; see the tutor notes
  below)** + **PLAY-MODE CLOCK LANDED
  (`3dc8c2d`: 5+0 / 10+0 in the New-game dialog; see the clock notes
  below)** + **PLAY-MODE HANG FIXED FOR REAL (`df9d3dd`)** + the version/sha window caption (`f91bb23`) + the
  wall-clock live-test fix (`f5e78ea`) + **CHESS960 ENTRY POINT
  LANDED and PUSHED** (`6954749`, 2026-12-28: a "Chess960 (random start)"
  checkbox in the "New game vs engine" dialog starts a game on a RANDOM
  960 position — see the Chess960-entry session notes below; +4 tests →
  96/96 both configs), on top of **ENGINE-PLAY MODE (library
  phase 4 FULL)** (plus the movetime fix `31db937`,
  the skill-scaled ramp `017ea3b`, the CURVED ramp `1ddd01b`, the
  analysis-loop race fix `c53320c`, the DEDICATED play engine `e5f43b6`
  — eval bar stays live during play — and the small configurable play
  Hash `e0914f8`, default 32 MB; see the engine-play session notes) (2026-12-28, user-signed-off scope:
  "New game vs engine" with side choice, dedicated engine play channel,
  game-over detection + save-to-library offer, board input gated to the
  human's turn, navigation/undo frozen during play; +5 tests → 91/91 +
  1 ignored live-engine test), on top of **Chess960** (`fc0100a`: per-game
  CastlingMode threaded through BoardState, `[Variant]`/Shredder-FEN
  detection, engine `UCI_Chess960` following the loaded game, shakmaty
  file-based SAN side rule; +3 tests → 87/87), on top of the game library
  PHASES 1+2+3+3.5+3.6
  + **4-LITE** (2026-12-28: `36cd383`+`e40c46a`, `1dd6c92`+`39fb774`,
  `6dbd0e8`, `1f19f6d`+`5e7853c`, `63878b9`+`f36d863`+`a93ec69`,
  `246f076`+`74b293f`), the `forward()` mainline fix (`d291c19`), tree-toggle
  persistence (`0515bf7`) and root variations (`99a2c94`); pushed,
  `origin/main` in sync, working tree clean. Gates at `5cc5a3b`: 91/91
  (+1 corpus, +1 ignored live-engine) BOTH configs, fmt, clippy -D warnings
  (both), RUSTDOCFLAGS=-D warnings cargo doc, release build, `--selftest`.
  CI: every 2026-12-28 commit confirmed green through `5cc5a3b`
  (check-runs API, anonymously). Gates at `6954749`: 96/96 (+1 corpus,
  +2 ignored live-engine) BOTH configs, fmt, clippy -D warnings (both),
  RUSTDOCFLAGS=-D warnings cargo doc, release build, `--selftest`.
- **Chess960-entry session notes (`6954749`, 2026-12-28):** the
  "New game vs engine" dialog gained a "Chess960 (random start)" checkbox
  (`play_dialog_960`, off by default). `start_play_game(human, chess960)`
  generates a random 960 start via `board::random_chess960_chess` — which
  DELEGATES to shakmaty's own `Board::chess960(sharnagl)` (the full set of
  960 starting positions indexed by Sharnagl's scheme) + a cheap
  xorshift32 PRNG seeded from the system time (no `rand` dependency) —
  and tags the game `[Variant "Chess960"]` + `[FEN ...]` (Lichess style)
  so the saved game replays as 960 and the dedicated play engine gets
  `UCI_Chess960 true`. The board is built FROM the tagged game, so tags,
  castling mode and start position share one source of truth.
  **THE BIG GOTCHA (cost most of the session — read before touching the
  generator):** like standard chess, NO castling move is legal from a
  STARTING position (the path squares are occupied — you cannot castle on
  move 1). An earlier design rejected positions with "blocked" castling
  paths; a probe showed 0/960 Sharnagl indexes have a legal castling move
  at the start, and `perft(1) = 20` from the start position is CORRECT.
  Do not "fix" this by rejecting positions or blanking the FEN castling
  field. Castling becomes available as pieces move (the repo's real Lichess
  960 fixture castled at move 11). The plain `Fen::from_position` castling
  field round-trips for 960 boards (shakmaty maps positional `q`/`k` to
  the leftmost/rightmost rook with the king between — always true for a
  valid 960 start), so the FEN keeps its rights. Tests: generator validity
  over 200 draws (inventory, bishops on opposite square colors, king
  between the rooks, castling RIGHTS present, varied draws — random
  collisions are fine, do not assert uniqueness); a generated position
  feeds a real 960 game (FEN round-trip; king-to-rook UCI once the path is
  cleared via a Setup rebuild — `Chess` has no mutable board accessor);
  the dialog flow (two starts differ) + the save-to-library round-trip
  (Variant tag survives store/load). **USER-VERIFIED (eyes-on,
  2026-12-28): the board renders the shuffled pieces and castling works
  on BOTH sides — the entry point is verified end-to-end; do not re-run
  this check unless the generator or castling code changes.**
- **Engine-play session notes (`5cc5a3b` + `31db937`, 2026-12-28):** Stockfish 19 was
  already installed (brew, `/opt/homebrew/bin/stockfish`) — no download
  needed. Design: the engine gets a dedicated `play(fen, depth)` request
  whose bestmove lands in a SEPARATE play channel (`take_play_result`,
  tagged with the FEN) — never the analysis snapshot — so play searches
  and analysis never interfere, and a stale result is detected by the FEN
  tag. `poll_play_engine` runs each frame while `play_mode` is live.
  Game-over detection covers mate/stalemate/insufficient material/50-move/
  threefold (the last two computed from the board's node path). The
  game-over window offers "Save to library" (reuses phase 4-lite's
  `to_pgn_game` + `game_to_pgn` + `store_game`, storing the final result).
  SCOPE DECISIONS (user-signed-off): no clock in v1; NO UNDO in play mode
  (navigation/undo/redo frozen to the live position — an undo while the
  engine thinks would cancel its search and desync the game); board input
  gated to the human's turn via a `human_turn` flag computed before the
  board borrow. The live-engine test is `#[ignore]`d (run with
  `-- --ignored play_engine_replies_live`; passes against Stockfish 19).
  `today_date`/`days_to_ymd` compute the PGN date without a chrono dep
  (Hinnant's civil-algorithm; the test's leap-day constant is 19782, NOT
  19727 — a wrong constant cost a test cycle).
  **USER-REPORTED BUG, FIXED (`31db937`): the engine "takes forever, even
  on level 3."** Root cause: the first cut searched at a FIXED depth 12,
  and Stockfish's Skill Level only weakens the engine's move CHOICE, not
  its search depth — so level 3 still ground through a full depth-12
  search. Fix: play requests carry a TIME budget — `Engine::play(fen,
  millis)` sends UCI `go movetime` (analyses keep `go depth`), play mode
  uses 800 ms (`PLAY_MOVETIME_MS`). LESSON: never bound a play/interactive
  search by depth; bound it by time. If a future session touches play
  mode, keep the movetime path — do not revert to depth.
  **USER FOLLOW-UP, FIXED (`017ea3b`): "level should feel stronger at 8
  than at 1."** A flat 800 ms made every level feel the same (the level
  only changed move choice, not effort). The budget now RAMPS with the
  Skill Level pref: `play_movetime_ms(skill)` linear 100 ms (level 0) →
  800 ms (level 20), clamped; the play dialog shows "~X ms/move" and the
  Skill tooltip mentions the coupling. MultiPV was considered and
  REJECTED as the lever (it lists candidates; it does not make the engine
  play better — Skill Level already models strength via move choice).
  Test: `play_movetime_scales_with_skill` (endpoints/clamp/monotonic/
  level8>level1/window). If the ramp feels too flat or too steep, the
  knobs are `PLAY_MOVETIME_MIN_MS` / `PLAY_MOVETIME_MAX_MS`.
  **USER FOLLOW-UP, FIXED (`1ddd01b`): "make the ramp CURVED (level 1 →
  100 ms, level 8 → 500 ms, level 20 → 800 ms)."** The linear ramp gave
  level 8 only ~345 ms. `play_movetime_ms` is now a quadratic Bézier
  (0,100) → anchor (8,500) → (20,800); the control point is DERIVED so
  the curve passes exactly through level 8 = 500 ms (control y = 700).
  Budgets: L1 ~159, L8 = 500, L20 = 800 ms. Self-match proof (Stockfish
  driven like the app, python-chess scoring, 6 games each): OLD linear
  L1 3–L8 3, NEW curved L1 3–L8 3 — the 6-game scoreline is small-sample
  noise either way; the MECHANISM proof is search depth per budget:
  OLD L1 depth 10 (85k nodes) / L8 depth 13 (246k); NEW L1 depth 12
  (130k) / L8 depth 15 (365k). The test now asserts the anchor
  (level 8 == 500 exactly) and the >=3x bottom gap. Scripts:
  /tmp/selfmatch.py (linear) and /tmp/selfmatch_curved.py (curved),
  ephemeral. Knobs if the feel changes again: `PLAY_MOVETIME_MID_LEVEL`
  / `PLAY_MOVETIME_MID_MS` (the anchor).
  **USER-REPORTED BUG, FIXED (`c53320c`): "the engine is not responding"
  in play mode.** Root cause: the play channel and the analysis channel
  share ONE UCI state machine, and every `Analyze` sends `stop` +
  `isready` first — with a play game live, `poll_engine` kept sending
  analyze requests (the position changes every move), pre-empting the
  play search so its bestmove never landed and play hung on "thinking".
  The headless play test missed it because it never ran the analysis
  side against a live engine. Fix: analysis requests are SUPPRESSED
  while `play_mode` is live (eval bar/arrow stay stale during play,
  resume after). Regression test
  `play_engine_replies_with_analysis_loop_live` (ignored, live engine)
  drives the FULL frame loop and requires the reply. LESSON: a test
  that bypasses half the frame loop cannot catch cross-loop races —
  drive the real `update_with` when testing engine interplay.
  **USER REQUEST, LANDED (`e5f43b6`): dedicated SECOND engine process
  for play — the eval bar keeps updating during a play game.** `c53320c`
  had suppressed analysis during play (freezing the eval bar) because
  play and analysis shared one UCI state machine. Now `App.play_engine`
  is a second Stockfish started inside `start_play_game` (Skill Level +
  UCI_Chess960 applied), dropped by `stop_play_game`; `poll_play_engine`
  prefers it and falls back to the shared engine only when it could not
  start. The analysis suppression now applies ONLY in that fallback case
  (`play_mode.is_some() && play_engine.is_none()`); with the dedicated
  engine up, analysis runs and the eval bar stays live. `start_play_game`
  no longer wipes the analysis snapshot when the dedicated engine is up
  (the start position is unchanged). The Start button no longer blocks on
  the shared engine. Tests: `play_engine_replies_live` needs NO shared
  engine; the analysis-loop regression test ALSO asserts the eval is live
  during play; `play_game_starts_fresh` asserts start/drop of the
  dedicated engine. NOTE: two Stockfish processes run during play (~2x
  memory); that is the accepted trade for a live eval bar.
  **FOLLOW-UP, LANDED (`e0914f8`): the play engine gets a SMALL,
  configurable Hash.** `DEFAULT_PLAY_HASH_MB = 32` (the play engine only
  answers in <1 s, so a big table is wasted); a "Play Hash (MB)" slider
  (0..=4096, step 32; **0 = use the analysis Hash**) sits next to the
  analysis Hash in the UCI options section; persisted as `play_hash=`
  (Prefs field + loader + saver + current_prefs + constructor). The prefs
  roundtrip test carries the field. Two-process footprint during play is
  now ~256 + 32 MB by default instead of ~512 MB.
- **Chess960 session notes (`fc0100a`, 2026-12-28):** the shakmaty-0.31
  prereq research (probe crate, /tmp/shak-probe, ephemeral) verified:
  `CastlingMode::Chess960` + `from_setup`/`into_position` build 960 boards;
  off-e castling round-trips (UCI king-to-rook `e1c1` ↔ SAN `O-O-O`);
  Standard boards reject 960 castling UCI and vice versa. GOTCHAS: (1)
  `CastlingMode::detect` is UNRELIABLE (returned Standard for a real 960
  setup) — never use it; (2) shakmaty's FEN castling PARSING is positional
  (KQkq = a1/h1); non-standard rights need a Setup bitboard + lossy path
  (`ignore_invalid_castling_rights`, as shakmaty's own tests do) — strict
  `from_setup` rejects some valid 960 positions; (3) FEN castling field is
  token index 2 (board, turn, CASTLING, ep, half, full) — an off-by-one
  here cost a test cycle; (4) `Variant::from_ascii` maps chess960 →
  `Variant::Chess` (no distinct variant); the mode lives in CastlingMode.
  clippy `result_large_err` fires on ANY closure returning shakmaty's
  PositionError — scoped `#[allow]` on a forwarding fn is the pattern.
  Test fixture: a real Lichess TV 960 game (off-e start, both castlings in
  the mainline) embedded in `board.rs::tests960`. NOT done (out of scope by
  sign-off): no UI to generate/randomize 960 games, no FEN editor, no other
  variants; engine-play mode (phase 4 full) still would reuse this.

- **PLAY-MODE CLOCK — LANDED (`3dc8c2d`, 2026-12-28).** Design sketched
  in handoff FIRST (user-requested) and approved, then implemented AS
  SKETCHED — the sketch below is the as-built record (nothing deviated).
  Shipped: `src/clock.rs` (pure `ClockState`, f64 seconds, tick/flag/
  format; increment field unwired-but-tested for a future +2/+5); the
  dialog's Clock row (No clock default / 5+0 / 10+0, not persisted);
  `start_play_game(human, chess960, clock: Option<(f64, f64)>)`;
  `poll_play_clock` in `update_with` (wall-clock delta tick — the
  `f5e78ea` lesson — + repaint while running); flag fall through the
  existing `play_over` path (flagged side loses; DRAW when the winner
  has insufficient mating material, reusing `insufficient_material`);
  status-bar readout (both sides m:ss, side to move bold, monospace —
  NOT the side panel, guards untouched; no clock = untouched);
  `[TimeControl "300+0"]` tag in clocked games' synthetic PGN. +7 tests
  → 104/104 both configs, all gates green, CI GREEN on `3dc8c2d` (check-runs API).
  ORIGINAL SKETCH (as written before code):
  - **Scope:** a clock option in the "New game vs engine" dialog:
    **No clock (default) / 5+0 / 10+0** (radio row, next to the Chess960
    checkbox). "+0" = no increment in v1 — the increment field exists
    (default 0) so a future +2/+5 is a data change, not a redesign.
    NOT persisted (a per-game choice, like `play_dialog_960`).
  - **New module `src/clock.rs` — pure logic, no egui:**
    `ClockState { white: f64, black: f64, increment: f64, started: bool }`
    with `tick(side: Color, dt: f64)` (subtract from the side to move;
    clamp at 0) and `flagged(side) -> bool` (that side's clock is 0).
    Seconds as f64 for cheap per-frame subtraction; display rounds down.
    Unit tests here (no engine, no egui): tick drains the right side
    only, clamp at zero, increment adds on move.
  - **App wiring (`app.rs`):**
    - `play_clock: Option<ClockState>` + `play_clock_last: Option<Instant>`
      — set by `start_play_game(human, chess960, clock: Option<(f64, f64)>)`
      (base seconds for both sides; increment 0). Dropped by
      `stop_play_game` with the rest of the play state.
    - **Ticking:** in `update_with`, while `play_mode` is live, subtract
      the WALL-CLOCK delta since `play_clock_last` from the side to move
      (the same wall-clock discipline as the live-engine tests — headless
      frames run in microseconds, so frame-count-based ticking would be
      untestable AND wrong under jank). `ctx.request_repaint()` while a
      clock runs so the display updates between user events.
    - **Flag fall:** when a side's clock hits 0, the game is over via the
      EXISTING `play_over` path (the game-over window + Save-to-library
      offer come for free). Result: the FLAGGED side loses — EXCEPT when
      the opponent has insufficient mating material (reuse the existing
      `insufficient_material` helper: K vs K, K+B/N vs K), which is a
      DRAW (standard rules; avoids the absurd "you win by timeout with
      kings on the board"). Token 1-0/0-1 or 1/2-1/2, label
      "White/Black wins on time" / "Draw — flag fall, insufficient
      material".
    - **The engine's clock ticks too** (it is a real game): at the skill
      ramp budgets (~0.1-0.8 s/move) it never comes close to flagging;
      no special-casing.
  - **Display:** a compact readout in the STATUS BAR (both sides as
    `m:ss`, the side to move highlighted/bold) — deliberately NOT in the
    side panel: the panel has the cap/headroom guards
    (`cap_headroom_guard`, `side_panel_collapsed_by_default`) and a new
    row risks tripping them; the status bar already carries live state
    (FEN, "engine thinking…"). No clock selected = no readout (status
    bar untouched — the layout guards for no-clock mode stay green).
  - **Interaction with existing play rules:** navigation stays frozen
    during play (unchanged); the clock does NOT pause for the game-over
    window (the game is over at flag fall, `play_over` short-circuits
    `check_play_over`/ticking); ⏹ Stop play abandons the clock with the
    game.
  - **Tests:** clock.rs unit tests (pure); `play_clock_flags_at_zero`
    (App-level: start a game with a 0.2 s clock, drive wall-clock frames
    until flag fall, assert `play_over` carries the timeout token/label —
    wall-clock-driven per the f5e78ea lesson); `play_clock_dialog_option`
    (the radio row exists; 5+0 selected → the game starts with a 300 s
    clock; No clock → `play_clock` is None); the existing play tests keep
    passing unchanged (clock is opt-in).
  - **NOT in scope:** increment >0, pause/resume, flag-fall material
    checking beyond the existing helper's cases, clock in saved PGN
    (a `[TimeControl]` tag IS cheap and worth adding — record base+inc
    in the synthetic tags when a clock game is saved).

- **TUTOR MODE — LANDED (`64c743b`, 2026-12-28).** Design sketched in
  handoff FIRST (user-requested) and approved, then implemented AS
  SKETCHED — the sketch below is the as-built record. Deviations from the
  sketch: NONE in behavior; the borrow-checker forced one structural
  change — the board-input gate is a FREE function `tutor_judge(board,
  session, from, to)` (the `play_or_offer_promotion` pattern) and the
  board is TAKEN OUT of `self` (`self.board.take()`) for the central
  panel's duration and put back after (a reborrow of `self.board` cannot
  coexist with the `&mut self` captures inside the panel closure). +7
  tests → 111/111 both configs, all gates green, CI GREEN on `64c743b`
  (check-runs API). ORIGINAL SKETCH
  (user-approved scope: GUESS-THE-MOVE on the LOADED GAME'S MAIN LINE only. Sideline/variation
  guessing is a LATER PHASE, deliberately deferred until the
  nested-sideline culling decision is settled — a tutor that plays one
  line at a time sidesteps the noise problem for study purposes).
  Sketch written BEFORE any code, same workflow as the clock. The
  strategic frame: the app has reader (library) + analysis + play; tutor
  is the first step toward the STUDY pillar (SCID-like guessing now, a
  Chessable-style spaced-repetition trainer as a later phase ON TOP of
  these mechanics). Decisions and plan:**
  - **Scope (v1):** a "🎓 Tutor" toggle in the toolbar (next to 🌳 Tree;
    session-only like the tree toggle — NOT persisted, matching it).
    Active only when a game is LOADED (File or Library source) and NOT
    during play mode / free play. While active, the board becomes a
    guessing trainer over the PGN mainline:
    - The cursor sits on mainline ply k; the user must play the mainline
      move for ply k+1 BY MOVING IT ON THE BOARD (drag/click — the real
      interaction, not a text field).
    - **Correct move:** accepted (the normal `play_inner` path), the
      cursor advances, score +1, status feedback ("✓ e4"), auto-advance
      to the next ply. A correct run to the end = the session's result.
    - **Wrong move:** REJECTED at the board (the path does not advance —
      no free-play branch is created; tutor mode suspends branching),
      score miss +1, the expected move is shown (status bar + a brief
      board highlight of the expected from/to squares), and the user may
      either retry the same ply or click "Show move" to reveal it (a
      reveal counts as a miss and ADVANCES the cursor — the line
      continues, the miss is recorded).
    - **End of line:** a small summary ("32/35 correct (91%)" + the
      game's result) in the status bar / a dismissible window; "Play
      again" restarts from ply 0. NO persistence in v1 (the trainer's
      per-line history is a LATER phase — see below).
  - **What tutor mode changes about board interaction:** in tutor mode,
    `play_or_offer_promotion` and the drag/click handlers route through
    a tutor gate INSTEAD of the free-play path: a move that matches
    `mainline_chain()[k+1]`'s SAN is played via the normal path; any
    other legal move is rejected with feedback (NOT branched); an ILLEGAL
    move gives the existing error feedback. Navigation keys: ← steps the
    cursor back one ply (the previous ply becomes "already played" —
    re-guessing it is allowed, it does not double-count: the score
    tracks per-ply outcomes in a session vec); → / Show move reveals.
  - **New module `src/tutor.rs` — pure logic, no egui:**
    `TutorSession { game_id: String, chain: Vec<usize>, expected_san:
    Vec<String>, outcomes: Vec<Trial>, cursor: usize }` with
    `Trial { Correct, WrongRetry, Revealed }`; `submit(san) -> Outcome`
    (the gate: compare against `expected_san[cursor]`), `reveal()`,
    `retry_allowed()`, `score() -> (correct, total)`, `is_complete()`.
    Unit tests here (pure): correct/wrong/reveal transitions, per-ply
    re-guess after ←, score, completion. The session is keyed by the
    loaded game (its library id or a hash of the PGN) so switching
    games mid-tutor ends the session (no cross-game mixing).
  - **App wiring (`app.rs`):** `tutor: Option<TutorSession>` + a
    `tutor_active` toggle; the board-input gate is a small branch in the
    existing click/drag handlers (they already funnel through
    `play_or_offer_promotion` — the tutor check goes BEFORE it); the
    status bar carries the feedback ("✓ e4" / "✗ expected Nf3 — retry or
    Show"); the score is a compact toolbar/status readout ("3/5"), NOT
    the side panel (the cap/headroom guards stay untouched — same
    discipline as the clock).
  - **Interaction with existing modes:** tutor OFF = everything exactly
    as today (zero risk to the 104 tests). Tutor ON during play mode is
    refused (the toggle disables itself — play mode owns the board).
    Free-play branching is suspended while tutor is on (the gate
    rejects non-mainline moves instead of branching) — this is the ONE
    behavior change, and it is scoped to tutor-active.
  - **Tests:** tutor.rs pure units; UI tests: a synthetic mainline game —
    correct move advances + scores, wrong move is rejected WITHOUT
    branching (the tree is unchanged — assert `nodes.len()`), reveal
    advances + counts a miss, ← re-guess does not double-count, session
    completes with the right score; tutor toggle disabled during play
    mode; tutor off = board behaves exactly as before (an existing test
    covers the baseline).
  - **LATER PHASES (explicitly NOT in v1):** (1) sideline/variation
    guessing (after the culling decision — the noise problem); (2) the
    Chessable-style trainer: per-line history persisted (library schema
    v3, additive — the established migration pattern), spaced-repetition
    scheduling across sessions, "train due lines" from the library;
    (3) guess-on-steroids variants (guess the side's plan, NAG-aware
    feedback). Each builds on `TutorSession`'s mechanics.

- **OPEN ITEMS IN PRIORITY ORDER (as of the end of 2026-12-28, cont.) —
  everything else is DONE and verified; do not redo it:**
  1. ~~Phase 4 FULL — engine-play mode~~ **LANDED (`5cc5a3b`, 2026-12-28)**
     — see the engine-play session notes above. Remaining OPTIONAL
     follow-ups (NOT committed scope): ~~a clock (5+0/10+0)~~ **LANDED
     (`3dc8c2d`, 2026-12-28** — see the clock notes above; eyes-on check
     by the user still pending), undo support (needs
     a design for cancelling/re-requesting around the engine's search),
     eyes-on verification of a STANDARD play game by the user
     **CLOSED (user-confirmed 2026-12-28: "now it is working").** The
     verification EXPOSED A REAL BUG — the third "the engine is not
     responding" report — and drove three commits:
     - `f5e78ea` (test): the ignored live-engine tests waited on FIXED
       frame counts, but the engine worker runs on WALL-CLOCK time while
       headless frames run in microseconds — the waits could expire before
       the search had a millisecond. Now `Instant`-bounded (20 s reply /
       10 s eval bar). LESSON: live-engine test waits must be wall-clock,
       never frame counts.
     - `f91bb23` (feat): the window caption carries the version + short
       build sha ("PGN Reader — Analysis Board (v0.1.0 df9d3dd)"), baked
       in by build.rs (`PGNREADER_GIT_SHA`, rerun-if-changed on
       .git/HEAD; "dev" without git). MOTIVATION: a hang report where we
       could not tell which build was running. Always ask for the caption
       sha in future bug reports.
     - `df9d3dd` (fix, THE REAL HANG): playing as BLACK (the engine must
       OPEN the game) hung forever — reproduced headlessly. Root cause
       (traced with UCI-level eprintln instrumentation of the worker):
       the play bestmove was tagged with the FEN from the LIVE `pending`
       slot, but `Msg::Stop` clears `pending` while the search still runs
       — the tag was None and the result was SILENTLY DROPPED. The race
       is hit whenever a Stop crosses a play search (the shared-engine
       fallback's analysis loop, or any stop between request and
       bestmove); the dedicated-engine path usually TIMED it favorably,
       which is why the live tests passed and the bug survived THREE
       rounds of "not responding" reports. FIX: a `search_fen` recorded
       at DISPATCH time survives `pending` being cleared; the bestmove is
       tagged with it (the app already discards FEN-mismatched results).
       Regression test `play_result_survives_a_stop_before_the_bestmove`
       (live engine, NOT ignored — runs in CI, skips without a binary):
       play + immediate stop + re-request must reply; verified to FAIL
       (15 s timeout) with the old tagging, PASS with the fix. Engine-as-
       Black opening: ~0.9 s. 97/97 both configs; CI green on df9d3dd.
       LESSON: when a bug report says "still not responding" for the
       THIRD time, instrument the protocol layer (log every UCI line in
       and out) before theorizing — the trace found it in one run.
  2. ~~Chess960~~ **LANDED (`fc0100a`, 2026-12-28)** — per-game castling
     mode, detection, engine option, tests. ~~A UI entry point to start a
     random 960 game~~ **LANDED (`6954749`, 2026-12-28)** — the "Chess960
     (random start)" checkbox in the New-game dialog (see the Chess960-entry
     session notes above). ~~Eyes-on verification of a 960 game~~
     **VERIFIED by the user (eyes-on, 2026-12-28):** the board renders the
     shuffled pieces and castling works on BOTH sides. Do not re-run this
     check unless the generator or castling code changes.
  3. ~~TUTOR MODE (main line only)~~ **LANDED (`64c743b`, 2026-12-28)** —
     see the tutor notes above. ~~Eyes-on verification~~ **VERIFIED by
     the user (eyes-on, 2026-12-28: "looks good")** — do not re-run unless
     the tutor gate or the board interaction changes. Remaining OPTIONAL
     follow-ups (NOT committed scope): sideline/variation guessing (after
     the culling decision), the Chessable-style trainer (per-line history,
     schema v3, spaced repetition).
  4. **Nested-sideline noise** on the 1171-variation course file — needs
     the user's approach decision (more aggressive culling vs UI treatment)
     before code. `SIDELINE_FOCUS_PLIES` / `SIDELINE_FULL_EXPAND_ROWS` in
     `src/app.rs`; `MAX_TREE_NODES` in `src/tree.rs`. NOTE: the tutor
     sketch is compatible with either culling outcome (sideline guessing
     is a later phase either way).
  5. (Chore, optional) The toggle save-path was verified end-to-end on
     2026-12-28; nothing outstanding. The `date_sort_iso` column is now
     USED (phase 3.6 sort-by-date) — no cleanup needed.

- **SESSION 2026-12-28 (afternoon, cont. 3): GAME LIBRARY PHASE 3.5
  (`1f19f6d`) — filter combos.** The Library-mode panel gains a second
  filter row under the text box: **result combo** (Any/1-0/0-1/½-½/
  Unfinished * — labels map to stored tokens), **ECO prefix box**, **date
  from/to** bounds, and a **✕ clear-all**. All drive the same `Library::list`
  query as the text box; File mode untouched. `LibraryFilterState` (whole-
  state comparison) is the re-query trigger. Selection stays id-durable
  (phase 3), so combos need no selection code.
  - **Two real bugs found by the new tests (both fixed):**
    1. the `result` COLUMN preferred the movetext's terminal token over the
       `[Result]` tag — the tag is now authoritative (INSERT-time only;
       existing rows untouched);
    2. date bounds compared DASHED user input against the column's DOTTED
       form and silently matched nothing — `normalize_date` now accepts both
       separators and the query normalizes input to the column's form.
  - **Schema v2 is ADDITIVE ONLY** (user-reviewed before commit): a nullable
    `date_sort_iso` column (dashed, indexed, backfilled) for future
    display/sort use. No existing column or value is altered; PRAGMA-guarded
    and idempotent. Test `v1_migration_is_additive_and_idempotent` seeds a
    raw v1 DB, migrates, and asserts the row's PGN + dotted `date_sort` are
    byte-identical afterwards and the re-run changes nothing.
  - **User's real library backed up before the first v2 launch:**
    `/tmp/pgnreader-library-backup-20261228.db` (166 rows, version 1).
  - Tests: +3 (`library_filter_combos_narrow_the_query`,
    `date_bound_query_normalizes_dashed_input`,
    `v1_migration_is_additive_and_idempotent`).
  - **Visual check PASSED (user, 2026-12-28):** the combos row placement is
    fine at the user's panel width, not cramped, nothing off. Phases 2+3.5
    are now eyes-on verified.
  - **PHASE 3.6 LANDED and PUSHED (`63878b9` + docs `f36d863` + CI fix
    `a93ec69`); visual check PASSED (user, 2026-12-28):** the sort combo (Recent / Oldest / By date) wires
    `date_sort_iso` to a real query path — `ListOrder` in `library.rs`
    (default Recent = today's `ORDER BY id`, so existing callers/tests are
    untouched); ByDate orders `date_sort_iso IS NULL, date_sort_iso, id`
    (undated last, id breaks ties) on the existing index. By-date labels
    lead with the date; selection needed NO code (id-durable, phase 3).
    **Bug the tests caught:** the v2 backfill runs at OPEN, so games
    inserted into a fresh v2 DB in-session had NULL `date_sort_iso` —
    `header_columns` now derives the dashed form at INSERT time. +2 tests
    (81/81, both configs, all gates green).
    **CI note:** the first push went RED on `f36d863` — the phase-3.6
    `GameRow` doc comment wrote `[Date]`, which rustdoc parses as a broken
    intra-doc link and CI's `cargo doc` leg runs with
    `RUSTDOCFLAGS=-D warnings`. Fixed in `a93ec69` (backticks); CI green
    on the fix. Lesson: run `RUSTDOCFLAGS="-D warnings" cargo doc --no-deps`
    LOCALLY as part of the gates — plain `cargo doc` hides the failure.
  - **PHASE 4-LITE DONE (`246f076` + docs `74b293f`, both pushed, CI green,
    2026-12-28): save the current (branched) game to the library** — the
    user-signed-off cheap variant of free-play-into-library. 💾 Save button
    in the games-panel header (File mode, board loaded): byte-faithful fast
    path for a single-game unbranched load; otherwise
    `BoardState::to_pgn_game` rebuilds the FULL tree and the new
    `src/serializer.rs::game_to_pgn` writes it (content-inverse of the
    parser, corpus round-trip tested). Stores through the existing
    `store_game` (content dedup, `source="branch"`). Parser gained
    `pending_black_number` so a spaced `1... d4` keeps its numbering context
    on reparse. +3 tests (84/84, both configs, all gates incl. the rustdoc
    leg green; re-verified clean at the end of the session).
    **Serialization subtlety worth remembering:** a node's non-continuation
    children are variations of the NEXT mainline move (PGN files a group on
    the move it REPLACES, branching from that move's origin) — the walk
    carries them forward; getting this wrong produces `()`-empty or
    wrong-side groups that fail replay.
  - **NOT DONE / next:** see "OPEN ITEMS IN PRIORITY ORDER" at the top of
    this file — phase 4 full (engine-play mode, needs design + sign-off),
    Chess960, nested-sideline noise. Nothing else is outstanding.

- **SESSION 2026-12-28 (afternoon, cont. 2): GAME LIBRARY PHASE 3 (`6dbd0e8`).**
  The Library-mode filter bar is now a **SQL query** (the "search" ask's
  first slice). File mode keeps its in-memory filter, untouched.
  - `games_panel` re-queries via `refresh_library_rows_filtered(text)` only
    when the TRIMMED text changes (`library_filter_applied` tracks what the
    rows were built from). Text drives `GameFilter.text` — the existing
    parameterized LIKE on white/black/event, wildcards escaped in the
    library. **`library_rows` now means "the DISPLAYED rows"**, so `[`/`]`
    walk the filtered set for free.
  - **Selection is durable by ROW ID** (`library_selected_id` replaces
    `library_selected_row`; highlight derived per frame via
    `library_selected_index()`): the index means nothing once filtered, so
    the selection survives filter edits and follows the GAME. Switching to
    Library mode keeps the selection when the game is still listed.
  - NO schema change, NO new index (LIKE '%text%' can't use a B-tree;
    fine to ~10k games — FTS5 stays the v2 answer). Result/ECO/date filters
    are SQL-ready but unexposed (text box only in v1). `library.rs` and the
    deps: unchanged.
  - Tests: +1 `library_filter_queries_the_database`; the phase-2 test moved
    to id-based selection. **Isolation lesson (caught by the parallel
    suite, fixed pre-commit):** a test temp DB derived from the PID races
    when two tests share it — derive it from the per-test CONFIG path
    (`cfg.with_extension("library.db")`), never the pid.
  - **NEXT: phase 4 (optional free-play-into-library), or the filter-bar
    combos (result/ECO/date — SQL-ready). Phase 2+3 visual check PENDING
    (user): the File/Library buttons and the live filter have only been
    verified headlessly.

- **SESSION 2026-12-28 (afternoon, cont.): GAME LIBRARY PHASE 2 (`1dd6c92`).**
  The games panel gained a **File / Library source switch** (right-aligned
  small buttons in the panel header). Design decisions honored: the library
  stays OPT-IN (File is the default) and the source is SESSION-ONLY —
  deliberately NOT persisted (a test asserts `games_source` never appears in
  the config; reopening a file shows that file).
  - `GamesSource { File, Library }` + App fields `games_source`,
    `library_rows` (cheap `GameRow` cache, no movetext),
    `library_selected_row` (Library-mode row selection — `game_index` stays
    0 there because `games` holds the single loaded game), `library_path`.
  - **`library_path` resolves ONCE at startup next to `config_path`** — the
    App no longer calls `Library::open_default()` per operation, so tests
    inject their own library path and never touch `PGNREADER_CONFIG`
    (the isolation discipline of `docs/pgnreader-config-isolation.md`).
    `library::default_library_path` is `pub(crate)` for that one read; NO
    behavior change in `library.rs`.
  - The panel's row loop is unified over a `PanelRow` struct — both modes
    share one rendering path (same label format, filter haystack,
    scroll-to-center). `[` / `]` navigate the active source's list.
  - `select_library_game(i)` loads the row's stored PGN into `games` as a
    single-element vec: **board, tree, move list and sound needed NO
    changes**, exactly as the design promised. Import refreshes the row
    cache when the panel is already in Library mode.
  - Test: `games_panel_source_switch_lists_and_loads_library_games`.
  - **Phase 1 verified on the user's real library (2026-12-28):** the user
    clicked "Add to library…" on the course file; the DB holds **166 rows**
    (schema v1, one source file, all with Event tags, spot-checked rows
    correct incl. `Cramling,Pia 1-0` at id 166).
  - **Phase 2 visual check PENDING (user):** the File / Library buttons have
    only been verified headlessly — placement/legibility at the user's panel
    width is unconfirmed.
  - **NEXT: phase 3 — the filter bar (= the "search" ask)** driving
    `GameFilter` (SQL-side instead of the current in-memory `game_filter`);
    then phase 4 (optional free-play-into-library). FTS5 deferred to v2.

- **SESSION 2026-12-28 (afternoon): GAME LIBRARY PHASE 1 (`36cd383`).**
  Design + user sign-off in `docs/library-design.md` (APPROVED: rusqlite
  bundled + sha2 deps; library OPT-IN; import MANUAL via "Add to library…"
  only — no auto-import from `Open…`).
  - `src/library.rs` — the ENTIRE SQL layer, nothing else touches SQLite:
    schema v1 (`games`: original PGN text byte-faithful + derived header
    columns + `date_sort` + `move_count`/`start_fen` + `content_sha`);
    `import_file` (splits per-game original text in parser order), dedup by
    `(source_file, sha256)` so re-import is a counted no-op; `store_game`
    (free play, content-only dedup); filtered `list()` -> `GameRow` (no
    movetext); `load_game` (the ONLY parse-on-read); `export_pgn`.
    **PGN is the source of truth — header columns are a derived index and
    never authoritative.** Library path honors `PGNREADER_CONFIG`'s PARENT
    dir (test-isolation discipline); tests use `open_at(temp)` only.
  - `src/app.rs` — "Add to library…" toolbar button -> `import_to_library`
    (lazy `Library::open_default`; the DB file is NEVER created until the
    first import). Phase 1 changes NO games-panel behavior — the panel,
    board, tree and move list are untouched.
  - `--selftest` gained a library round-trip (store/list/load/export/
    reparse-equals, temp DB) so CI covers storage.
  - +7 tests: round-trip, dedup (same file / different source), header
    columns + filters (LIKE-wildcard escaping verified), PGN date
    normalization, split order, example-file end-to-end, and
    `import_course_file_at_scale` (skip-if-missing, the real 166-game
    course file: import count, re-import dedup, spot-check load/export).
  - **NEXT (phases 2–4 in the design doc):** Library source switch in the
    games panel (selection feeds the existing `games`/`game_index`
    machinery — no board/tree changes), then the filter bar (= search),
    then optional free-play-into-library. FTS5 deferred to v2.
  - Known rough edge (not a bug, noted for phase 2): `import_file` parses
    the file twice (once for validation, once per stored game on load) —
    fine at 166 games (<0.2 s), revisit only if a 10k+ library shows jank.
  - CI note (carried from the morning): the check-runs API works
    ANONYMOUSLY for this repo — `curl …/commits/<full-sha>/check-runs`
    (the earlier 404 was a truncated SHA, not permissions). `99a2c94` and
    `d291c19` were confirmed green this way; `36cd383`/`e40c46a` should be
    checked the same way.

- **SESSION 2026-12-28 (morning, continued): `d291c19` — `forward()` mainline
  fix + sound verified by ear + morning checklist closed.**
  - `d291c19` **`forward()` no longer follows tree order**: it stepped to
    `children[0]`, a proxy that breaks when a variation replays FIRST at a
    node (root variations by design; free-play branches too). Now: when the
    whole path lies on the mainline (every step = that node's
    `main_line_child`), forward steps to `main_line_child(cur)` — the stored
    `root_main_child` fact at the root, longest-subtree (ties → earliest =
    PGN order) elsewhere. Inside a sideline the old `children.first()` stays
    (tree order IS the variation's own line). This closes the LAST
    documented heuristic edge in navigation (see "Known limitations":
    "`forward()` following `children[0]`" — now resolved). `main_line_child`'s
    longest-subtree heuristic at non-root nodes is UNCHANGED. Test:
    `forward_follows_mainline_not_tree_order` (root-variation fixture; the
    old code would step into the variation from the root). 67/67, both
    configs, all gates green, pushed.
  - **Sound cues VERIFIED BY EAR** (see "Known limitations" — updated):
    user listened to move/capture/check, reported good as-is, no tuning.
  - **Root-variation visual check: PASS on games 2, 3, 7, 27** (details in
    the morning-session note below).
  - **Tree-toggle persistence:** LOAD path verified both directions by eye;
    GUI SAVE path still unobserved end-to-end (toggle → Cmd-Q → relaunch).
    No bug suspected — see the morning-session note.
  - Piece images verified by eye (CLOSED); test-isolation issue SKIPPED by
    user decision.

- **NIGHT SESSION 2026-12-27 (lanD): tree-toggle persistence + root variations.**
  - `0515bf7` **persist the 🌳 Tree toggle**: `show_tree_view=` added to `Prefs`
    (default false = hidden, current behavior), wired through `current_prefs` /
    `load_prefs_from` / `save_prefs_to`; the roundtrip test literal carries it;
    `tree_panel_renders_and_records_metrics` now asserts the save/load cycle
    (open → persisted to disk → a fresh `App::new_with_ctx_isolated` on the same
    path comes up open; close → hidden state persists). The frame loop's
    change-detection save (`last_saved_prefs`) needed no change.
  - `99a2c94` **spec-compliant root variations**: a `(...)` group opening after a
    run of moves is filed as a ROOT variation when its move numbering restarts
    at 1 with a **white-numbered** first token (`1.d4 (1.e4 e5 2.Nf3 ...) d5`).
    Implementation: `MovetextOut::first_number` (+`first_number_black`) tracks
    the first number seen in a group — standalone `1...` tokens (which
    `clean_move_token` discards as pure numbers) AND glued `1.x` prefixes;
    `PgnMove::number` carries the per-move number. **Black-numbered first
    tokens (`1.d4 Nf6 (1...d5 ...)`) are NOT roots** — PGN files them as
    alternatives to Black's reply on the replaced move's origin, which is
    exactly where the board's attach-to-last-move path replays them. A first
    attempt filed ALL number-1 groups as roots: 2 corpus games failed
    (`(1...d5)` illegal as a White root move) + 1 UI test broke; the
    white/black split fixed both. Corpus: 9/166 games now file root
    variations (probe-verified, probe removed); all 166 replay. +2 tests
    (`root_variations_opening_mid_game_are_filed_at_the_root`,
    `move_numbers_are_captured`).
  - **Visual pass on the tree view (screencapture works!):** verified with real
    pixels — root node gold disc, straight mainline row, sideline SAN labels
    legible at 6/9/13/16px, `+N` cap markers render, columns scale with the
    label size. **No layout changes needed** (nothing was changed — the
    before/after comparison is the same code). Screenshots kept at
    `/tmp/pgnreader-visual-pass/` (ephemeral). The user's real config was
    temporarily rewritten for the shots and **restored from a backup**
    (`/tmp/pgnreader-config-backup`).
  - **New quirk (learned the hard way):** an `osascript` "System Events"
    automation attempt pops a TCC permission dialog on the user's screen and
    HANGS (no Accessibility permission; `manage_desktop` is 403 so the dialog
    can't be clicked). Do NOT use osascript for UI automation here. Workaround
    that worked: `pkill` + relaunch the app (a fresh eframe window takes focus)
    and inject prefs via the config file before launch. `killall
    UserNotificationCenter` clears a stuck dialog.
  - **Morning TODO / decisions:** (1) confirm the CI run for `99a2c94` is
    green; (2) the user may want to LOOK at the tree view with the new
    persisted toggle (it now survives restarts); (3) root variations are filed
    but the UI consumers (variation combo, tree view) have not been exercised
    on a corpus game with a real root variation by eye — a quick visual check
    of game 3/7/27 in the course file would be a good morning task.

- **MORNING SESSION 2026-12-28: root-variation visual check — CLOSED (PASS).**
  The release build at `99a2c94` was launched pointed at the course file
  (`~/Downloads/Mastering_the_Isolated_Pawn_A_Universal_System_for_White_GM_Ioannis.pgn`,
  166 games) with `show_tree_view=true` injected into the config (pre-session
  backup: `/tmp/pgnreader-config-backup-20261228`). The user verified the tree
  view by eye on 2026-12-28: **PASS on all four checked games (2, 3, 7, 27),
  no anomalies reported.** No code changes were needed; the root-variation
  feature (`99a2c94`) is now verified end-to-end (parser probes + eyes-on).
  - **"game 3/7/27" in older notes means games 3, 7 AND 27** (three games),
    not a score. **Game 2 ("LESSON 1") has NO root variation** — its `1... d5`
    group is black-numbered and correctly attaches as a sideline off Nf6
    (the white/black split working as designed).
  - **Verified by eye 2026-12-28 (do NOT re-check unless tree layout or the
    parser changes):**
    - Game 2 (negative case): root = 1 child (`d4`); the long `1... d5 …12. Rd3`
      row hangs off Nf6; 5 sidelines at their origins incl. the 3-way
      `10... Nxc3/Nb6/b6` fan; mainline ends `… Bxd5 Bxg5 Be4`.
    - Game 3 (two root variations): root = 3 branches — the long `1. d4 $5 d5
      … 18. a4` variation (with `Nb4 → (11... Bd7 …)` and the `Bxf6` /
      `(12. Bb1)` fork inside), the short `1. d4 Nf6 2. c4 e6 3. Nf3 c5
      4. e3` variation, and the `e4` mainline running to `… Rxd5` (1-0).
      The short `d4` branch is a LEGITIMATE root variation, not a stray
      commentary fragment.
    - Game 7 (Leenhouts–N'Nguyen): root = `d4` mainline + `(1. e4 c5 2. Nf3
      e6 3. c3 d5 …)` variation.
    - Game 27 (Nakamura–Ivanov): mainline opens `1. Nf3` (Réti — an earlier
      note in this session saying `1. e4` was wrong); root = `Nf3` mainline +
      `(1. d4 Nf6 2. c4 e6 3. Nf3 c5 4. e3 d5)` variation.
    - Mid-game white-numbered sidelines stay at their origins; none leaked
      into the root fans.
  - **Tree-toggle persistence (`0515bf7`) — FULLY CLOSED 2026-12-28, both
    directions and both save directions verified end-to-end:**
    - LOAD: config `true` → tree open on first paint (toggle reading on);
      config `false` → hidden with toggle off. Both observed by the user.
    - SAVE (shown→hidden): observed in the morning session — toggle off,
      the frame loop's diff-check save (`src/app.rs` ~line 946) wrote
      `show_tree_view=false` before the Cmd-Q, relaunch came up hidden.
    - SAVE (hidden→shown): observed 2026-12-28 late morning — from a
      `false` config the user toggled the tree ON, the app wrote
      `show_tree_view=true` itself (file mtime confirmed, BEFORE the
      Cmd-Q), and the untouched-config relaunch came up with the tree OPEN
      on first paint (user-confirmed). The earlier "config still false"
      observation was just an un-quit app mid-session, not a broken save.
    - No save bug exists; `0515bf7` needs no follow-up.
    2. ~~Piece images~~ CLOSED 2026-12-28: the user confirmed the livius PNG
       pieces look right on their display (eyes-on, Images style). No knob
       changes needed (on-board `cell * 0.92`, ghost `cell * 0.98`, shadow
       alpha in `src/app.rs` remain the tuning knobs if ever wanted).
    3. ~~CI run~~ CONFIRMED GREEN 2026-12-28 via the anonymous check-runs
       API: `99a2c94` and `d291c19` both completed/success. No browser check
       needed; no token required for check-run STATUS (annotations too).
    4. ~~Test-isolation GitHub issue~~ SKIPPED for now (user decision,
       2026-12-28 — revisit later). Draft stays at
       `docs/issue-test-isolation-draft.md` (gitignored, uncommitted);
       work landed in `166e5ff`; durable record is the committed
       `docs/pgnreader-config-isolation.md`. No action needed.
  - **Config state:** `show_tree_view=true` in the user's config (saved by
    the app itself during the persistence test — that IS the feature
    working); app running. Pre-session backup: `/tmp/pgnreader-config-backup-20261228`
    (has no `show_tree_view` key — predates the toggle persistence).
  - **MORNING LIST FINAL STATUS (2026-12-28): ALL ITEMS CLOSED.**
    ✅ root-variation visual check (PASS 2/3/7/27) · ✅ sound by ear ·
    ✅ piece images by eye · ✅ CI green (every 2026-12-28 commit, through
    `5e7853c`) · ✅ toggle persistence FULLY closed (load both directions +
    save both directions, incl. the hidden→shown round trip verified late
    morning) · ⏭️ test-isolation issue skipped (user decision).
    Next candidates (deliberate work, not chores): wire or drop the unused
    `date_sort_iso` column (small), library phase 4 free-play-into-library
    (optional, needs sign-off), Chess960 (big), nested-sideline noise (needs
    approach sign-off).

- **INVISIBLE-PIECES SAGA (three bugs, all fixed — do NOT re-debug from scratch):**
  1. `f666b9d` embedded the livius PNGs but registered them with
     `ctx.load_texture` (texture manager) while the paint sites looked them up
     through the LOADER chain (`try_load_texture`) — different namespaces, so
     every lookup failed silently.
  2. `0733cd2`: egui 0.29's `bytes://` chain is DefaultBytesLoader (`include_bytes`)
     → **IMAGE loader** (decode) → DefaultTextureLoader (cache). The middle step
     needs `egui_extras::install_image_loaders(ctx)` (dep: `egui_extras 0.29,
     features=["image"]`, replacing the bare `image` dep). URIs must use the
     `bytes://` scheme (`piece_uri()` is the single source).
  3. `1afe786`: `painter.image(texture_id, rect, uv, tint)` — the third arg is the
     **UV rect in TEXTURE space**; passing the screen-space square rect sampled
     outside the texture and every piece vanished. Fix: `Rect::from_min_max(
     (0,0),(1,1))` (what egui's own image widget uses).
  - **Regression test:** `board_frame_contains_textured_piece_meshes` — tessellates
     a real frame and requires ≥ 32 textured meshes (the pieces). It FAILED before
     each fix and passes now; keep it.
  - **SCREENSHOTS WORK from the shell** (`screencapture -x /tmp/x.png`) even though
     `manage_desktop` is blocked — use this to verify UI work on the user's
     display; the earlier "no screenshots" assumption was wrong for this path.
  - Debugging aid that worked: a temporary `log::debug!` probe in the paint branch
     + `RUST_LOG=debug ./target/release/pgnreader <pgn>` — the texture resolved
     `Ready [256,256]` while nothing painted, which is what pointed at the UV rect.

- **PIECES ARE IMAGES NOW (`f666b9d`; the font era `1e50c21`→`084d29c` is dead —
  do NOT resurrect the Merida font):** the user's screenshot showed the Merida white
  glyphs are thin hollow outlines that vanish on light squares (the "striped" look);
  font glyphs can't express a filled white body + dark edge in egui, so:
  - **Source:** the *livius* SVG set (kmar/chess_svg_piece_sets, **CC0/public domain**,
    LICENSE in `assets/pieces/livius/`) — solid white bodies with black outlines, filled
    black bodies. `assets/pieces/rasterize.py` converts them to 256×256 RGBA PNGs with
    cairo via ctypes (egui cannot rasterize SVG); `assets/pieces/pieces_*.png` are
    committed and embedded via `include_bytes!` (`PIECE_PNGS`, indexed
    `[side][role-1]`, side 0 = white).
  - **cairo gotchas (all fixed in rasterize.py — read before editing it):** this
    cairo 1.18.6 build numbers `cairo_format_t` DIFFERENTLY from cairo.h —
    **ARGB32 = 0** (2 is A8, alpha-only → the first cut produced grayscale PNGs with
    no transparency); `cairo_create` needs `argtypes=[c_void_p]` or ctypes segfaults;
    `stroke-width` can carry a `px` suffix; the `d="…"` regex must not match inside
    `id="path…"`.
  - **egui 0.29 image APIs (all verified):** core has NO PNG decoder — the `image`
    crate (new dep, png feature only) decodes to `egui::ColorImage`; textures are
    loaded at startup (`load_piece_images`) and re-fetched per frame with
    `ctx.try_load_texture(uri, TextureOptions::LINEAR, SizeHint::Size(w, h))` →
    `Ok(TexturePoll::Ready { texture })` where `texture.id` is a FIELD (not a method);
    `SizeHint` has no `Exact` variant; `ImageButton` has no `min_size` (use
    `Image::max_size`); `RichText::font(font_id)` is a METHOD.
  - **`PieceStyle { Images, Unicode }`** (persisted `piece_style=`, default Images;
    old values "Merida"/bogus fall back to Images). Toolbar combo "Pieces"/"Unicode";
    Unicode = the old U+265F..265A rendering from a probed SYSTEM font family
    (`install_system_chess_font`, candidate list unchanged). Promotion picker uses
    `ImageButton` with the same textures. Drag ghost paints the image with a soft
    shadow copy (`Color32::from_black_alpha(70)`, offset `cell * 0.05`).
  - Test `piece_style_images_default_and_persists`: all 12 PNGs decode to 256×256,
    default is Images, both styles render, prefs roundtrip + unknown-value fallback.
  - **Not yet verified by eye** (screenshots blocked here): the user should run
    `cargo run --release` and check the pieces on their display. Knobs if needed:
    on-board size `cell * 0.92`, ghost size `cell * 0.98`, shadow offset/alpha.

- **Latest (piece-visibility session, `1e50c21`):** the board no longer draws the old
  single-glyph-per-role Unicode codepoints colored per side (white pieces were a
  near-white outline — the user's visibility complaint). Now:
  - **Embedded font:** `assets/pieces/chess_merida_unicode.ttf` — Chess Merida Unicode
    (Armando Hernandez Marroquin; xeyownt's Unicode-mapped build, **public domain /
    Unlicense** — license + attribution in `assets/pieces/`). Embedded via
    `include_bytes!` (`MERIDA_FONT_BYTES`), installed as the `chess_pieces` egui family
    by `install_merida_font` (always succeeds — **the letters fallback is gone**).
  - **Two glyph sets per color** (`MERIDA_GLYPHS`): white K..P = U+E154..U+E159, BLACK
    K..P = U+E254..U+E259 (+0x200) — distinct drawings (black filled, white hollow
    outline). Mapping verified against the font's own HTML table AND its cmap (all 12
    codepoints present).
  - **`PieceStyle { Merida, Unicode }`** (persisted `piece_style=`, default Merida) +
    a toolbar combo (id `piece_style`, next to the board-theme combo). Unicode = the
    historical U+265F..265A rendering, drawn from a SECOND egui family
    (`SYSTEM_PIECE_FONT` = "chess_pieces_system") probed from the old candidate list
    (Apple Symbols / Menlo / Arial Unicode / DejaVu / FreeSans) — `1507d35` fixed the
    first cut, which had routed both styles through Merida (no standard-codepoint
    coverage → tofu). A persisted Unicode choice with no system font found falls back
    to Merida at startup. egui 0.29: `FontFamily::Name` holds an `Arc<str>` — compare
    with `&**n`.
  - Shared helpers `piece_label(piece, cell, style)` / `piece_color(color)`; the
    promotion picker draws the same set (egui 0.29: `RichText::font(font_id)` is a
    METHOD — there is no `.font_id()` builder and no public field).
  - Test `piece_style_merida_default_and_persists` (63rd test): default, distinct
    per-color glyphs, PUA range, both styles render, prefs roundtrip, unknown-value
    fallback.
  - **Not yet verified by eye** (screenshots blocked here): glyph shapes/size on the
    user's display — the natural next check is `cargo run --release` and a look at the
    board (the user asked for this work; they can judge it).
- **DONE — do NOT re-do:** the truncate-and-extend dedup in `board.rs` LANDED and is signed
  off — `select_sideline` / `goto_node` / `select_alternative_at` / `goto` all funnel through
  `replay_path` → `truncate_after` → `truncate_after_index` (the only `path.truncate` in the
  file). Commits `7c74f15` → `990c956` → `0a19888` (+ doc fixes `c6e0571`, `1c3218f`); full
  analysis, diff and sign-off record in **`REVIEW.md`** (committed). If a future session asks
  to "factor the duplicated truncate-and-extend", the answer is: already done — verify against
  `REVIEW.md` and the code, do not refactor again.

  **Latest (post-tree-view polish):** **Adjustable tree label font size** (persisted
  `tree_label_px`, default 9, slider 6..16 step 0.5 in the tree panel header). The derived
  column width scales with it — font size is part of the `tree_dx_cache` key, so dragging the
  slider re-measures on the same frame (gap and font scale together; measured dx 31 at 9px →
  46 at 13px for the opera game). Test `tree_label_size_rescales_columns_and_persists` covers
  the live rescale + prefs roundtrip; the prefs-roundtrip test carries the new field.
  Constants: `TREE_LABEL_PX_DEFAULT/MIN/MAX`. **The gap scales too** (user request):
  `tree_label_gap(px) = max(px * ⅔, 6)` (`TREE_LABEL_GAP_MIN = 6` floor) — at ≤9px the floor
  keeps the old 6px, above it the gap grows with the font (sweep: dx 31 at 9px, 36.7 at 11px,
  43 at 12px, 60.7 at 16px for the opera game). The sweep harness (temporary test +
  `#[cfg(test)]` font override, removed after each run) must set the override BEFORE
  constructing the App — the field reads it at construction; an earlier harness version set it
  after, lagging every row by one size.

  **Previous (post-tree-view polish):** **SAN labels on tree nodes** (SCID-style): every node
  with a move draws its SAN in 9px monospace (`TREE_LABEL_PX`), centered under the node
  (`Align2::CENTER_TOP`, weak text color; the root has no SAN and stays unlabeled).
  `TREE_DY = 24` leaves room for the label below the node's bottom edge. egui-0.29 gotcha:
  the constant is `CENTER_TOP`, not `TOP_CENTER`.
  **Column width is MEASURED, not hardcoded (user-reported twice):** the first label pass
  overlapped (columns 22px apart vs 20–25px labels); a fixed 28px still looked tight on the
  user's display. So `tree::layout(src, dx)` now takes the column width as a parameter, and
  `App::tree_column_width` derives it per frame: widest SAN glyph width in the loaded game
  (measured with `painter.layout_no_wrap` at the label font) + `TREE_LABEL_GAP`, cached
  per (node count, SAN-length sum, font size) in `tree_dx_cache`/`tree_dx_measured` — a font
  change re-measures automatically. `tree::TREE_DX = 28` survives only as the headless/fallback
  constant. `TREE_LABEL_GAP` is 6 (user feedback: 3px still looked tight; the font-sweep
  harness — temporary test + thread-local font override, removed after each run — showed dx
  31 at the default 9px for the opera game, +3px at every font size). The per-label truncation guard (char-boundary + `…`, measured width vs `dx - 2`)
  remains as belt-and-braces. No wrap — SCID truncates too. Borrow-checker note: the measure
  fn is an associated fn taking the cache fields by `&mut` (a `&mut self` method conflicts
  with the `self.board` borrow the panel closure holds).

  **Previous (tree-view session, step 4 of 4 — tree view COMPLETE):** tree-view **interaction**.
  - **Click reroute:** a pointer release over a node (10px pick radius, same pick as hover)
    calls `goto_node` on the board and reports "Tree jump: <san>" in the status bar. The click
    is recorded inside the panel closure (`tree_clicked`) and applied after it, where
    `self.board` is mutably borrowable again.
  - **Hover cursor:** `PointingHand` while a node is under the pointer.
  - **Auto-center:** when the current node changes through NAVIGATION (keys, toolbar, move
    list), the tree scroll eases the node to the center (`scroll_to_rect_animation` +
    `move_scroll_animation`, the same gentle ease the move list uses); the target is computed
    from this frame's layout and applied INSIDE the scroll area's Ui (the only place egui
    accepts a scroll target). A click inside the visible tree deliberately does NOT re-center
    (the node was under the pointer): the click clears the pending center target by syncing
    `tree_last_current`.
  - New metrics: `tree_viewport` (the viewport rect where nodes are painted/hovered — NOT the
    panel frame rect, which includes borders; tests compute node screen positions from it),
    `tree_scroll_offset`, `tree_clicked`, `tree_last_current`.
  - Test `tree_click_reroutes_and_auto_centers` (VAR_PGN): hover picks the off-mainline Nf6
    (pick it via the layout's `is_mainline` flag — the board has TWO Nf6 nodes), click reroutes
    the game to it, navigation keeps the small tree unscrolled and the layout live.
  - Test gotcha found en route: the first hover attempt missed by 0.77px because the test
    approximated the viewport from the panel FRAME rect; recording `tree_viewport` fixed it.

  **Previous (tree-view session, step 3 of 4):** the tree **UI panel**. Toolbar "🌳 Tree" toggle
  (session-only, hidden by default) opens a resizable `TopBottomPanel::bottom("tree_view")` under
  the board: each frame it lays the whole game out via `tree::layout` (O(n), capped), paints edges
  + nodes with a raw `Painter` inside a `ScrollArea::both` (scroll offset derived from the scroll
  area's `inner_rect` vs the viewport; painting clipped to the viewport), highlights the current
  node (gold disc) and hovered node (gold ring, ~10px pick radius), and draws `+N` cap markers.
  Headless metrics: `tree_rect` (full panel rect, recorded from the panel response), `tree_layout`,
  `tree_current`, `tree_hover` — cleared when the panel is closed. Test
  `tree_panel_renders_and_records_metrics`: hidden by default, layout matches a fresh
  `tree::layout(board)`, panel rect on-screen and ≥ min height, board keeps ≥220px, metrics clear
  on close. egui-0.29 gotchas hit en route: no `SidePanel::bottom` (use `TopBottomPanel`),
  `Rect::min/max` are FIELDS (Pos2), `Stroke::new` needs `1.0_f32` literals, `visuals()`
  returns methods not fields. (Step 4 — interaction — has since LANDED; see the step 4 note
  above. No open tree-view work.)

  **Previous (tree-view session, step 2 of 4):** `BoardState::goto_node(node)` — jump the cursor to
  ANY tree node (tree-view clicks). Reroutes at the deepest node the target's ancestor chain shares
  with the current path, then replays down the chain; out-of-range indices rejected with the path
  untouched, jumping to the current node is a no-op returning true. Subtle case (test
  `goto_node_reroutes_to_any_node`): the mainline's other Nf6 (move 4) is NOT on the sideline
  leaf's ancestor chain, so the reroute point is Bb5 and the result stays a coherent game line.
  The truncate-and-extend is now shared with `select_sideline` via the private `replay_path`
  helper (find branch on path → truncate → extend → clear selection); each caller keeps its own
  validation first. (Steps 3 and 4 of the plan — UI panel + painting + metrics, and interaction
  (click reroute, hover, auto-center) — have since LANDED; see the step 3/4 notes above and
  `REVIEW.md`. No open tree-view work.) (… → +1 `goto_node_reroutes_to_any_node`;
  59/59 pass) `cargo fmt --check` exit 0 · `cargo clippy --all-targets` 0 warnings (also with
  `--features sound`) · release build 0 warnings (both ways) · `cargo test` **59/59 pass** (and
  `--features sound` 59/59) (… → +1 `root_mainline_is_stored_fact_not_heuristic` → +3 sound tests
  → +5 tree-layout tests)

  **Latest (tree-view session, step 1 of 4):** `src/tree.rs` — the pure SCID-style layout engine,
  no UI yet. `TreeSource` trait (implemented by `BoardState`); `layout()` → `TreeLayout { points,
  edges, size }`: the PGN mainline is a straight top row (one column per ply, edge-linked),
  off-mainline subtrees hang below their branch parent with fan-out rows (subtree root midway
  between its children's rows), PGN column semantics (a sideline's column is its BRANCH PARENT's —
  Berlin `3...Nf6` under `3.Bb5`), node cap `MAX_TREE_NODES = 2000` with `+N` clipping markers.
  `board.rs` gained `mainline_chain()` (exact, via `mainline_end`). Two bugs fixed en route: pass 1
  emitted no mainline edges (the Opera test had asserted the buggy behavior); the cap LEAKED —
  once spent, pass 2 pushed one marker per remaining sideline root (unbounded: 7795 points on a
  6001-node fake) — it now stops laying out sidelines entirely. (… → +1 slider-rail width fix → +1 `board_gets_enough_space`
  → +2 sideline focus-window; skill level rides existing tests → +1
  `new_game_starts_at_the_beginning`).

  **Latest (sound session):** move/capture/check **sound cues** (`src/sound.rs`). Cue *logic* is
  feature-independent: `BoardState::play_inner` classifies each user move (capture wins over
  check, incl. the dedup-replay path — capture detected via the SAN `x` / piece-on-target) into
  `last_cue`, consumed once by `App::poll_sound` at the end of `update_with`. Real audio is gated
  behind the **`sound` cargo feature (OFF by default)** — rodio 0.21, synthesized mono waveforms
  (move thock / capture double-click / check two-tone), `OutputStreamBuilder::open_default_stream`
  + `Sink::connect_new` + `SamplesBuffer`; plain `cargo test` / CI / `--selftest` never build rodio
  or touch a device. Toolbar **Sound** checkbox (persisted `sound_enabled=`, default on); the sink
  is built lazily on the first unmuted cue (missing device = silence, never a failure). To hear it:
  `cargo run --release --features sound`. **Audio itself is unverified by ear** — logic verified
  headlessly only; the user should confirm the sounds feel right.

  **Latest (root main-line session):** `BoardState` stores `root_main_child` when a game has root
  variations (they replay BEFORE the mainline, so the mainline move is the root's LAST child);
  `main_line_child(0)` returns that fact instead of the longest-subtree heuristic — a longer root
  variation (`(1.e4 e5 ...)` next to `1.d4`) no longer gets flagged `(main)`. Both UI consumers
  (variation combo, sideline chains) route through `main_line_child`, so they're fixed too.
  Findings from that session, both left as-is deliberately: (1) the parser only files `(...)` as a
  root variation when it opens before ANY move — `1.d4 (1.e4 ...) 1...d5` attaches the group to
  `d4`'s origin instead; a nesting-depth fix broke 15 tests (mid-game attach semantics depend on
  the current behavior) and was reverted — true spec-compliant root variations are future work.
  (2) `forward()` follows `children[0]` (tree order), not the main line — pre-existing.

  **Latest (UI fixes session):** (1) **new games open at the FIRST move** —
  `from_game` used to park the cursor at the end; the mainline end is now a stored
  fact (`BoardState::mainline_end` + `goto_mainline_end()`, exact — not the
  longest-subtree heuristic) and tests/selftest that need the end position say so
  explicitly via the `goto_end` test helper. Note the move list is the current
  path's history (clicking an earlier move truncates it), so at the start it is
  empty and grows as you step — consistent with the model, but be aware.
  (2) **Quieter last-move marker** — the bright yellow-green wash made the
  near-white piece glyphs invisible on light squares; now a translucent dark warm
  tint + gold border (`HIGHLIGHT_MOVE_TINT`/`HIGHLIGHT_MOVE_BORDER`, paint-only).

  **Latest (stretch session):** the sideline **focus window** ("near" toggle, on by
  default, persisted `sideline_focus=`) culls sideline roots at branch points older
  than `SIDELINE_FOCUS_PLIES` (8 plies / 4 moves) behind the cursor — the course
  file's noisiest game went from 157 accumulated rows at an endgame position to 49
  in the last fifth (the opening stays genuinely dense; the win is bounding the
  *unbounded* historical growth). The variation combo's button now uses a compact
  `●/★` label + 60px floor so the extra toggle costs the board ~4px instead of 44px
  at branching positions (517 vs 521). Also exposed UCI **Skill Level** (0–20,
  persisted `engine_skill=`, default 20 = no-op) in the UCI options section.

  **Overnight session:** the side panel rendered at ~426px instead of its
  declared 300px — the Engine Depth+Lines slider row's min-width (~392px: each egui
  Slider claims `spacing.slider_width` 100px + value DragValue + label) pushed the
  whole panel wide and squeezed the board (414px at 1200×800 / games=300). Fixed with
  a scoped `ui.style_mut().spacing.slider_width = SIDE_ROW_SLIDER_WIDTH (40)` override
  on the two side-panel slider rows that **share a row** (Engine Depth/Lines; the
  sideline Depth slider in the variation-controls row, which would otherwise re-widen
  the panel at branching positions). Panel now settles at 300px, board is **534px**
  (+120). New width-budget guard: `board_gets_enough_space` (≥500px floor).

---

## ⚠️ Environment quirks (read first — these will bite you)

1. **Rust is NOT on the default PATH.** Every shell needs:
   `export PATH="$HOME/.cargo/bin:$PATH"` (rustc/cargo/rustup live there).
2. **Username is `chris.pykagmail.com`** — easy to mistype as `chris.pykagagmail.com`. A bad `cd`
   silently aborts `&&` chains and wastes a turn.
3. **No global git identity.** Commit with:
   `git -c user.name="pgnreader" -c user.email="dev@localhost" commit ...`
4. **You CANNOT screenshot or click the GUI** (no screen-recording / accessibility permission —
   `manage_desktop` returns 403). UI is verified **headlessly** (see harness below). Never promise
   visual confirmation; be explicit that you verified logic, not pixels.
5. **Stockfish 19** is installed via brew at `/opt/homebrew/bin/stockfish` (auto-discovered by
   `engine.rs`; override with `PGNREADER_ENGINE`).
6. **Test fixture PGN** (166-game IQP course) lives at
   `/Users/chris.pykagmail.com/Downloads/Mastering_the_Isolated_Pawn_A_Universal_System_for_White_GM_Ioannis.pgn`.
   Several tests **skip if it's absent** — keep that pattern.
7. **`PGNREADER_CONFIG`** env var overrides the config-file path; tests set it to a temp file so
   they never touch the user's real `~/Library/Application Support/pgnreader/config`.

---

## Architecture

| file | role |
|---|---|
| `src/pgn.rs` | PGN tokenizer/parser → `Vec<PgnGame>`. Tags, movetext, nested `{}`/`;` comments, variations `(...)`, NAGs `$n`, glued move numbers (`12.e4`), `[FEN]` start. Moves kept as raw SAN; legality resolved at replay by shakmaty. |
| `src/board.rs` | `BoardState`: replays a game into a **position tree**. `Node { pos, san, comment, uci, ply, parent, children }`. Path navigation, free-play moves (branching), undo/redo, flip, `move_table()`. **PGN variation semantics:** a `(...)` after move M is an *alternative to M* and branches from M's **origin** node (the position *before* M) — Berlin: `3.Bb5 a6 (3...Nf6) 4.Ba4` branches after `3.Bb5`. **Variation browser API:** `alternatives()` (siblings of the current move when inside a branch, else this position's branching children — returns `Option<Alternatives>`), `select_alternative(child)`, `cycle_alternative(±1)` (wrapping), `main_line_child(node)` (longest-subtree heuristic; PGN mainline is replayed first, ties → earliest). |
| `src/engine.rs` | UCI client: reader thread + `stop→isready→readyok→position/go` state machine (no stale evals). `EngineInfo { fen, depth, score_cp, score_mate, bestmove, pv, wdl, lines }`, scores normalized to White. **MultiPV:** `analyze(fen, depth, multipv)` sends `setoption name MultiPV value N` before `go`; each `info … multipv K … pv …` line updates `lines[K-1]` (`MultiPvLine { score_cp, score_mate, bestmove, pv }`; the line's move is its `pv[0]` — Stockfish emits only ONE `bestmove` line even with MultiPV>1, verified against Stockfish 19). Line 1 mirrors into the top-level fields (eval bar + arrow use those). **UCI options:** `Engine::set_option(name, value)` — queued until `readyok` if the engine isn't ready yet, flushed before any pending search. **WDL:** with `UCI_ShowWDL` on, each `info` line carries `wdl <w> <d> <l>` (per-mille, side-to-move perspective); parsed into `EngineInfo.wdl` / `MultiPvLine.wdl`, flipped to White, rendered by `wdl_text()`. **Note:** Stockfish 19 has **no `OwnBook`** option (removed years ago) — verified against its `uci` output. |
| `src/app.rs` | egui UI. `App`; **`update_with(ctx)`** is the frame body (split out of `eframe::App::update` for headless tests); **`new_with_ctx(ctx, args)`** is the testable constructor. **Board interaction:** click-to-move *and* drag-and-drop (see the Drag & drop note below). |
| `src/clock.rs` | Play-mode game clock — pure logic, no egui: `ClockState { white, black, increment }` (f64 seconds), `tick`/`flagged`/`format` (m:ss, rounded down); the App ticks it by WALL-CLOCK delta each frame (`f5e78ea` lesson). Added `3dc8c2d`. |
| `src/tutor.rs` | Tutor mode (guess-the-move on the main line) — pure logic, no egui: `TutorSession` (expected SAN per ply, per-ply outcomes, miss counts), `submit`/`reveal`/`retreat`/`score`/`is_complete`. Added `64c743b`. |
| `src/serializer.rs` | `game_to_pgn` — the content-inverse of the parser: rebuilds a (possibly branched) game's PGN from `BoardState::to_pgn_game` (library phase 4-lite, `246f076`). |
| `src/library.rs` | The ENTIRE SQLite layer (rusqlite bundled): schema v1+v2 (`date_sort_iso`), `import_file`/`store_game` (content dedup by sha256)/`list` (filter + order)/`load_game`/`export_pgn`. PGN is the source of truth; header columns are a derived index. Library phases 1–3.6 + 4. |
| `src/main.rs` | window bootstrap + `--selftest` (perft, Opera replay, multi-game parse, library round-trip, engine check). |
| `tests/corpus.rs` | CPW perft corpus cross-check. |

### UI layout
Toolbar (top) · status bar (bottom, live FEN) · **left** game-list panel (filterable, resizable
200px…½-window, width+visibility persisted) · **right** side panel = `ScrollArea` containing Game
(collapsed) / Moves + comment box / Engine / PGN (collapsed) · center board + eval bar.
Base font **14px** (`bump_base_font` scales all text styles via `all_styles_mut`, survives theme
switch). Pieces are Unicode glyphs from a system font (Apple Symbols/Menlo), letter fallback.

**Board display options** (toolbar, right group, next to the Engine checkbox): a **Coords**
checkbox toggles the file/rank edge labels, and a **theme** combo picks one of five `BOARD_THEMES`
(Brown default / Green / Blue / Grey / Ivory — only the two square colors vary; highlight/piece
colors are theme-independent overlays). Both persist (`board_coordinates=`, `board_theme=` in the
`Prefs` struct). `handle_board_painting` takes a `BoardStyle { light, dark, coordinates }` built by
`App::board_style()`; an out-of-range `board_theme` index falls back to the first theme.

**Selected-square highlight (contrast):** the selected piece's square is a vivid, near-opaque green
fill (`HIGHLIGHT_SELECT` = 88/209/74 at alpha 232/255) plus a thick, very dark border (`SELECT_BORDER`
= 14/58/24, `rect_stroke` width `cell * 0.09`, inset `cell * 0.045`) so it reads clearly on every
theme and where the piece glyph covers the fill. **If it looks too heavy, two knobs:** (1) the fill's
alpha/saturation in `HIGHLIGHT_SELECT`; (2) the border's stroke width (and `SELECT_BORDER` color) in
the `rect_stroke` call in `handle_board_painting`.

**Variation browser:** when the current position branches (≥2 alternatives — PGN variations *or*
free-play branches), a `ComboBox` (id `variations`) appears above the move list showing the
alternatives in SAN: `●` prefixes the move the current line continues through, `  (main)` flags the
main line (longest continuation). Cycle with **Ctrl+←/→** or **`,` / `.`** (plain arrows still step;
Ctrl+arrows do NOT step). Per-frame metrics for tests: `var_alt_count` (0 = hidden), `var_options`,
`var_selected`. Note: the combo row adds ~24px to the side panel *only when the position branches* —
the layout-guard fixtures have no branching, so the caps/headroom budget is untouched.

**Engine MultiPV:** a **Lines** slider (1..=5, shares the Depth slider's row — a second row would
eat the side-panel headroom) sets `engine_multipv`; changing it (or the position) re-triggers
analysis via the `engine_request` key. The Engine panel lists one compact row per candidate
(`1. +0.32 e2e4`…) when >1 line; the eval bar and board arrow stay on line 1. Depth keeps its old
behavior (applies to the next position — restarting mid-drag would thrash).

**UCI options (Threads/Hash/Ponder/WDL/Skill):** Stockfish defaults to `Threads 1` / `Hash 16 MB` — poor
on modern hardware. A collapsed-by-default **"UCI options"** section inside the Engine panel
(collapsed = zero height, layout guards untouched) holds Threads (1..=16, default =
`available_parallelism` clamped), Hash (32..=4096 MB step 32, default 256) and Skill
(0..=20, default 20 = Stockfish's default/full strength — a no-op until lowered) sliders, plus
**Ponder** and **Show W/D/L** checkboxes. All four are **persisted in the config file** and
re-applied on every fresh engine start and on any change (`poll_engine` tracks them via
`engine_opts_applied: Option<(threads, hash, ponder, show_wdl)>`). Prefs live in a **`Prefs` struct**
(now — was a tuple) with `Default`; `load_prefs_from`/`save_prefs_to` are path-explicit so tests
 don't race the process-global `PGNREADER_CONFIG` env var. WDL renders as `WDL: 4.6% / 94.7% / 0.7%`
under the Eval when the engine reports it. **OwnBook does not exist in Stockfish 19** (removed);
WDL is the analysis-valuable substitute that was added instead.

**Promotion picker:** clicking a pawn to the promotion rank opens a centered `egui::Window`
(♕♖♘♗ buttons colored like the promoting side + Cancel; **Escape** also cancels) instead of
auto-queening; the move waits in `App::pending_promotion`. Model: `promotion_choices(from, to)`,
`play_role(to, role)`, `play_promotion(from, to, role)` (explicit origin — the picker clears the
board selection); `play(to)` keeps auto-queen for programmatic callers. Dedup is per role (UCI
carries the promotion suffix). Test metrics: `promo_pending`, `promo_rects` (Q/R/N/B button rects),
`board_rect` (tests compute square centers from it and simulate real board clicks).

**Inline sidelines (ChessBase style, nested):** every node on the current path with ≥2 children
renders its off-path children — **each with its continuation** — as indented weak rows inside the
move-table rows: the root alternative gets `└ SAN` (★ + tooltip = main line), then up to
`SIDELINE_MAX_PLY = 4` plies of its main-line continuation (`BoardState::sideline_line`, longest
child at each step; the hover tooltip shows the full uncapped line). They live **inside the capped
move-list `ScrollArea`**, so variation-heavy games never grow the side panel — the headroom guards
are unaffected (course games have ~1171 variations total; the longest game even ends inside a
branch). Clicking **any ply** of a sideline jumps into it at that depth via
`BoardState::select_sideline(branch, chain)` (validated before mutating; truncates the path to the
branch node and replays the chain). `select_alternative_at` remains for single-node reroutes.
Test metrics: `sideline_count`, `sideline_sans`, `sideline_depths` (0 = root alternative),
`sideline_rects` (rects enable headless **click simulation**: `click_at` helper = PointerMoved +
PointerButton pressed frame, then released frame — `response.clicked()` fires on the release frame).

**Drag & drop pieces:** pressing a piece of the side to move selects it (legal-move dots show)
and starts a drag; past `DRAG_THRESHOLD_PX` (4px) the piece is lifted off its square and drawn as
a ghost (with a soft shadow + drop-square highlight) following the cursor. Releasing on a legal
square plays the move (promotion opens the picker); an illegal/off-board release returns the piece
and keeps the selection so a click can finish it. A plain press+release keeps the old click-to-move
select/deselect behavior. Implementation notes: the board widget uses `Sense::drag()`, but egui
0.29's `Response` has **no clean press/release edges**, so `handle_board_painting` reads the global
`PointerState` (`button_pressed`/`button_released`/`latest_pos`) and `square_at_pos` (returns None
off-board) scopes the edges to the board; `PieceDrag { from, press_pos, pointer, active,
was_selected }` tracks the drag in `App::piece_drag`. `play_or_offer_promotion` is a free function
(takes the picker state by `&mut`) so it can run while `board` borrows `App::board`.

**Sub-variations ("vars" toggle):** a `toggle_value` next to the variation combo (the row only
exists when something varies → layout guards untouched) switches sidelines between compact (root +
main-line chain) and **expanded** — `BoardState::sideline_tree(node, max_depth, max_rows)` walks
the sideline's full subtree pre-order (tree order = PGN order, mainline first); each row carries its
`ancestors` path so a click at any depth reroutes. A sideline clipped by the caps shows a "[+]" on
its root row that renders that sideline's **whole subtree on demand** (past the depth slider, bounded
by `SIDELINE_FULL_EXPAND_ROWS`; "[−]" collapses) — tracked in `expanded_sidelines` (node ids,
cleared on game change). The expanded nesting depth is **user-configurable**
(persisted `sideline_depth=`, default `DEFAULT_SIDELINE_DEPTH = 4`, slider 1..=`MAX_SIDELINE_DEPTH = 8`
shown next to the "vars" toggle when expanded); the per-sideline row cap scales with it
(`depth × SIDELINE_ROWS_PER_DEPTH`, so depth 4 → the old 12-row cap). Default expanded; persisted as
`sidelines_expanded=`. Metric: `sideline_toggle_rect` (click tests).

---

## Headless UI test harness (the key pattern — you can't see the screen)

egui runs headless: build `egui::Context::default()`, set `RawInput.screen_rect`, then
`ctx.run(input, |ctx| app.update_with(ctx))`. The `run_frames` helper in `app.rs`'s test module
does exactly this. `App` records **layout metrics every frame** that tests assert on:
`side_view_h`, `side_content_h`, `moves_content_h`, `games_panel_width`, `last_moves_current`.
This is how all UI behavior is verified without a window. Follow this pattern for new UI features.

---

## Test inventory (59 — HISTORICAL: the suite has grown to 117; the
## current count is in the top "State at handoff" block and `cargo test`;
## this section lists the tests as of the 59-test era, kept as history)

- tree.rs (pure, no egui): `opera_mainline_is_a_straight_line` (34 nodes / 33 edges, horizontal,
  columns advance), `sidelines_hang_below_their_branch` (every node placed once, sidelines below
  the mainline row, one edge per placed node matching the board's parent, fan-out rows),
  `node_cap_bounds_the_layout` (6001-node star stays ≤ cap, clipped markers have hidden > 0),
  `layout_is_deterministic`.
- `sound_cue_fires_on_board_moves` (UI) — simulated drag e2→e4 plays and `poll_sound` consumes the
  pending cue; `sound_enabled` round-trips via the path-explicit prefs variants.
- `user_moves_emit_sound_cues` (board.rs) — Move/Capture/Check cues for quiet, capturing (Ruy Lopez
  Bxc6 branch) and checking (e8=Q+) user moves, incl. the dedup-replay path and take-once semantics.
- sound.rs unit tests — cue classification (capture wins), recording sink, mute behavior.
- `root_mainline_is_stored_fact_not_heuristic` — root variation strictly longer than the mainline:
  the heuristic picks wrong, the stored `root_main_child` fact wins; no-root-variations and
  free-play-branch cases keep the heuristic.

- **perft** 1..4 = 20 / 400 / 8902 / **197281** (depth-4 cross-validated vs python-chess + CPW
  corpus in `tests/corpus.rs`; note: 194728 is a commonly mis-cited number — 197281 is correct).
- Opera game replays to checkmate (ply 33) · PGN parse (tags/multi-game/comments/variations/glued
  numbers/NAGs) · free-play branching + dedup · illegal-move rejection.
- Engine score formatting + live Stockfish bestmove/eval (skips if no binary).
- `long_game_move_list_check` *(skip-if-missing)* — longest game's move list: row count, pairing,
  numbers, SAN vs PGN, comments, panel fit.
- `deep_rows_layout_check` *(skip-if-missing)* — move list lays out every row (content height), no clipping.
- `side_panel_collapsed_by_default` — worst case fits with **zero scrolling**.
- `cap_headroom_guard` — move-list/comment-box caps fit within headroom.
- `games_panel_width_is_pulled_back_when_window_shrinks` — max-width clamp.
- `board_gets_enough_space` — **width**-budget sibling of the height guards: OPERA at
  1200×800 with games=300 must keep the board ≥500px (post-fix 534px; the old ~426px
  side panel measured 414px). Any future widget that inflates the side panel's
  min-width shrinks the board and trips this.
- `sideline_focus_window_hides_distant_variations` (UI) — synthetic `FOCUS_PGN`
  (early sideline + long quiet mainline): the cull edge is exactly the window
  (shown at +8 plies past the branch, culled at +9), `sideline_hidden` counts the
  cull, the "near" toggle stays reachable when everything is culled (simulated
  click restores), and `sideline_focus` round-trips through a **dedicated** temp
  file. (De-flaked after a live catch: its first version round-tripped via
  `config_path()`, which races the process-global `PGNREADER_CONFIG` under the
  parallel suite — ~1 failure in 4 runs; the "on by default" premise is now
  asserted against `Prefs::default()` directly. **Rule: tests must not read or
  write prefs via the env-var path — use the path-explicit variants.**)
- `sideline_focus_quiets_course_file` *(skip-if-missing)* — the 1171-variation
  course file: picks the noisiest game dynamically, walks its mainline with focus
  off/on, and asserts the cull engages, lowers the worst case (157→106), at least
  halves the **last-fifth** rows (157→49), never blanks the list, and the side
  panel still fits.
- `auto_follow_tracks_current_move` — move-list follow-trigger logic.
- `move_list_scroll_eases` — the auto-follow scroll animates (ease-in-out over ~7 frames) and
  converges, driven by an advancing `RawInput.time`; guards against an instant snap.
- `move_list_hover_detected` — hovering a recorded move-cell rect sets `moves_hovered_node` (and
  clears when the pointer moves away).
- `board_theme_and_coordinates` — `board_style()` reflects the chosen theme/coordinates, an
  out-of-range theme index falls back to the first, and rendering with a non-default theme /
  coordinates off does not panic.
- `side_panel_layout_at_base_font` — prints worst-case side-panel height.
- `pgn_variations_are_browsable` / `free_play_branches_are_browsable` (board.rs) — alternatives
  detection, cycling with wrap, main-line choice, branch-point vs inside-branch semantics, for both
  PGN variations (synthetic Berlin fixture, always runs) and free-play branches.
- `variation_combo_lists_alternatives_and_marks_current` — combo hidden at leaf/non-branching
  positions, lists both alternatives with the `(main)` flag, marks the current move (`●`).
- `variation_keyboard_cycling_switches_variations` — Ctrl+←/→ and `,`/`.` swap variations at the
  same depth (board + move list follow); plain arrows still step (no key collision).
- `variation_free_play_branch_shows_combo` — playing 1.d4 over the Opera game makes the root
  branch; combo shows e4 (main) / d4 and cycling works.
- `select_alternative_at_reroutes_from_any_branch` (board.rs) — path truncate + reroute at a
  non-current branch; off-path branches rejected.
- `variation_sidelines_render_inline_and_click` — sideline rows (with continuations) appear at
  leaf/branch/inside-branch positions; simulated **mouse clicks** on the root row enter the
  variation and on a continuation ply jump into it at that depth (board + move list follow); side
  panel still fits.
- `sideline_line_and_deep_jump` (board.rs) — capped chains, truncation flag, deep jump replays the
  whole line, bad/empty chains rejected without touching the path.
- `sideline_tree_covers_sub_variations_bounded` (board.rs) — pre-order subtree over a sideline with
  its own sub-variation branch, depth/row caps, ancestor reroute. Fixture gotcha: the sub-variation
  can't contain ...Nf6 after 3...Nf6 (the g8-knight is already on f6).
- `variation_sidelines_expand_sub_variations` (UI) — expanded vs compact rendering, the "vars"
  toggle (simulated click), and a deep-row click jumping into a sub-variation.
- `sideline_depth_setting_controls_nesting` (UI) — the persisted `sideline_depth` clips the expanded
  subtree (depth 1 → root + direct children; depth 2 adds the next level; default 4 → the whole
  bounded subtree).
- `sideline_on_demand_full_expand` (UI) — a clipped sideline's "[+]" (clicked via the recorded
  `sideline_expand_rects`) renders its whole subtree (revealing the clipped move); "[−]" collapses
  back. Metrics: `sideline_expand_roots` / `sideline_expand_rects`.
- `drag_and_drop_pieces` (UI) — a `drag_to` helper (press → interpolated moves → release) drives a
  real drag: e2→e4 plays, an illegal drop cancels but keeps the selection, and plain clicks still
  select/deselect. (Gotcha: `from_game` parks the cursor at the game's end — `reset()` to the start
  position before board-interaction tests on a full game.)
- `prefs_roundtrip_engine_options` — threads/hash persist through save/load; missing file →
  defaults (path-explicit variants, no env-var race).
- `engine_accepts_uci_options` *(skip-if-no-binary)* — setoption right after start (queued until
  readyok) doesn't disturb the state machine; the next search completes.
- `parses_wdl_from_info_lines` — per-mille WDL parsing, White-perspective flip, `wdl_text()`
  formatting, and None when the keyword is absent.
- `engine_show_wdl_reports_wdl` *(skip-if-no-binary)* — live Stockfish with `UCI_ShowWDL` on
  reports WDL summing to ~1000 per-mille.
- `promotion_roles_and_per_role_dedup` (board.rs) — all four roles offered, underpromotion via
  `play_role`, per-role dedup (e8=N / e8=Q distinct branches), auto-queen reuse, illegal role
  rejected. Fixture: `[FEN "7k/4P3/..."]` pawn-on-e7 (king on h8 — f8 would be illegal: the pawn
  attacks it).
- `promotion_picker_opens_and_promotes` (UI) — full simulated flow: board clicks e7→e8 open the
  picker (no auto-queen), Escape cancels, reopening + clicking the knight button plays `e8=N` and
  the move list follows.
- `parses_multipv_info_lines` — per-`multipv K` line updates, line-1 mirroring, White-perspective
  flips, per-line best moves from PVs.
- `engine_multipv_returns_all_lines` *(skip-if-no-binary)* — live Stockfish MultiPV search:
  **exactly 3** lines, each scored with a PV and a distinct first move; top level mirrors line 1.
  (Verified against Stockfish 19 raw output: one `bestmove` line total; per-line moves live in
  each `info … pv` line.)
- `engine_panel_shows_all_multipv_lines` — the Engine panel renders one row per MultiPV line
  (new `engine_lines_shown` metric). Drives the panel with bare CentralPanel frames + an injected
  3-line `EngineInfo` (no `update_with`, so `poll_engine` can't clobber the fake snapshot with a
  live engine's).
- Keyboard in headless tests: `press_key(ctx, app, key, ctrl)` helper sends one key-event frame
  (set both `RawInput.modifiers` and the event's modifiers). Mouse: `click_at(ctx, app, pos)`.

---

## Design constraints to PRESERVE (guards exist — don't break them)

- **Side-panel caps:** `MOVE_LIST_MAX_HEIGHT = 280`, `COMMENT_BOX_MAX_HEIGHT = 170`. Worst case must
  fit the default 720px-tall window with **no scrolling** (guards: `cap_headroom_guard`,
  `side_panel_collapsed_by_default`). ~33px headroom was the budget; don't grow caps past it.
- **Side-panel width budget:** egui widens a SidePanel to its content's min-width, so
  **nothing in the side panel may demand a large min-width**. Sliders that share a row
  use the scoped `spacing.slider_width = SIDE_ROW_SLIDER_WIDTH (40)` override (the
  full-width default is fine only for sliders on their own row, e.g. UCI options).
  Guard: `board_gets_enough_space` (board ≥500px at 1200×800 / games=300).
- **Sideline focus window — SETTLED at 8 plies (4 moves), user-signed-off.**
  Measured on the course file's noisiest game (expanded mode; ~14-row viewport):
  rows at the final position 18 (w8) / 28 (w10) / 56 (w12) vs 155 (off); last-fifth
  max 49 / 58 / 86 vs 157; worst case 106 / 120 / 125 vs 157. Rationale: the win is
  bounding the *unbounded* historical growth (opening density is identical in all
  modes); 12 plies fails the "halve the late-game noise" guard (86 > 78) and puts
  ~4 viewports of history at game end — rejected. 10 plies is the fallback if more
  trailing context is ever wanted (needs a FOCUS_PGN fixture extension: its game
  ends only 10 plies after the branch, so w10 never culls at the end). 8 kept:
  ~1.3 viewports at game end, all guards green as committed.
- **Game-list panel:** min `GAMES_PANEL_MIN_WIDTH = 200`, max = half window; width + visibility persisted.
- **Move-list auto-follow:** scrolls the current move into view when the current move *changes*
  (`last_moves_current` tracking); idle frames leave manual scrolling alone. The scroll **eases**
  (egui animates `scroll_to_me` by default — ease-in-out, repainting until arrival); the app makes
  it explicit + slightly gentler via `move_scroll_animation()` (`scroll_to_me_animation`). egui's
  animation is driven by `InputState::time`, so **headless tests must advance `RawInput.time`** for
  it to progress (`run_frames_tracking_scroll`). A hovered move/sideline row gets a subtle full-row
  tint + `moves_hovered_node` metric; move-cell rects are recorded in `moves_cell_rects` so tests can
  hover a known move (`hover_at`).
- **Comment box:** amber sticky-note, theme-aware, 16px, shown only when the current position has a
  comment. Commented moves are amber-tinted in the list.
- **Variation semantics:** branch from the origin node of the replaced move.

## Known limitations / future work

- Expanded sideline nesting depth is user-configurable (1..8, default 4); a sideline clipped by
  those caps can be expanded **in full on demand** ("[+]" on its root row, bounded by
  `SIDELINE_FULL_EXPAND_ROWS`). Main line is a longest-subtree heuristic EXCEPT at the root of
  games with root variations (stored `root_main_child` fact). Remaining heuristic edge: mid-game
  nodes only (PGN order makes ties → earliest = correct in practice). ~~`forward()` following
  `children[0]`~~ RESOLVED 2026-12-28 (`d291c19`): `forward()` now consults `main_line_child`
  while on the mainline (tree order kept inside sidelines, where it is correct). Parser limitation (RESOLVED 2026-12-27, `99a2c94`): `(...)`
  groups that open after a run of moves are filed as root variations when their numbering
  restarts at 1 with a white-numbered first token; black-numbered groups (`1...d5`) stay on
  the attach path (PGN semantics — alternative to Black's reply, filed on the replaced
  move's origin). See the night-session note above.
- Engine: MultiPV + Threads/Hash/Ponder/WDL/Skill Level done. **OwnBook was removed from Stockfish**
  (no book option exists); remaining unexposed UCI options are niche (Syzygy paths, 960 — and
  Skill Level now *is* exposed, so "play at a human-ish level" works).
  The Lines/Depth sliders apply on the *next* analysis; Threads/Hash/Ponder/WDL apply live.
  (Drag-and-drop and click-to-move are both implemented; the move list has hover highlighting and
  an eased auto-follow scroll — the earlier "no scroll animations" note was wrong: egui eases
  `scroll_to_me` by default, now made explicit + test-verified.)
- Board: five themes + a coordinate toggle are implemented (toolbar, persisted). **Sound cues are
  implemented AND VERIFIED BY EAR (2026-12-28)** — the user listened to move/capture/check cues
  (`cargo run --release --features sound`) and reported them good as-is; NO waveform tuning was
  needed (`sound.rs::waveform`: Move 220 Hz/0.09 s/g0.5, Capture 330→180 Hz, Check 660→880 Hz).
  Do not re-run the listening test unless the waveforms or envelope change. Engine analysis stays
  silent by design.
- **DONE — test isolation (`PGNREADER_CONFIG`) LANDED (`166e5ff`):** the env-var race is gone.
  `App` carries a `config_path` resolved once at startup (`new_with_ctx_isolated` injects it);
  the `test_app` helper gives every test its own temp config — all 28 `set_var` sites removed
  (`grep -rn 'set_var' src/` is empty). `--test-threads=1` dropped from ci.yml; the parallel
  suite is green locally (5x default + 3x sound) AND on the runner (run 52148868484). Details:
  **`docs/pgnreader-config-isolation.md`** (STATUS: LANDED). Do NOT re-add `set_var`-based
  isolation or the `--test-threads=1` flag.
- **CLOSED (2026-12-27) — the GitHub issue for the test isolation is SKIPPED by user
  decision** (no `issues:write` credential anywhere: no token, no `gh`, no Open WebUI GitHub
  connector — verified). Do NOT re-raise it as open work. The ready-to-file text remains at
  `docs/issue-test-isolation-draft.md` (local, gitignored — do NOT commit it) should the user
  ever want to paste it at `github.com/IronChris/pgnreader/issues/new`; if filed, reference
  `166e5ff`. The durable record is the committed `docs/pgnreader-config-isolation.md`.
  Gates re-verified green at `c5030c2` on 2026-12-27: fmt OK · 62/62 + 1 integration in BOTH
  feature configs · clippy 0 warnings (both configs) · `cargo doc` 0 warnings · release build
  clean · `grep -rn 'set_var' src/` empty.

---

## Run / verify

```sh
export PATH="$HOME/.cargo/bin:$PATH"
cd /Users/chris.pykagmail.com/dev/pgnreader
cargo test                    # 178/178 (+1 integration) — current count;
                              # this section's history says 63/63
cargo fmt --check             # exit 0
cargo clippy --all-targets    # 0 warnings
cargo build --release         # 0 warnings
cargo run --release -- <pgn>  # launch app
cargo run -- --selftest       # headless acceptance checks
```

**Commit/push workflow:** conventional prefixes (`feat`/`fix`/`test`/`style`), clear body, commit
with the `-c user.name/user.email` flags, push to `origin/main` (fast-forward; verify with
`git ls-remote origin refs/heads/main`).