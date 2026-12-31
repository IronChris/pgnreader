# Phase 3b — the hpSig pre-filter (PROPOSAL, 2026-12-31)

> **STATUS UPDATE 2026-12-31 ~18:15 local: PART 2 IS DONE — 3b IS COMPLETE.
> The pre-filter landed as `dbc5119` (`RawIndex::hpsig_possible_match` — the
> reference's `hpSig_PossibleMatch` faithful; hpSig FIRST -> matsig ->
> replay; the report + the CLI + the App gain `rejected_by_hpsig`; the
> defensive malformed-field rule; tests 212 -> 215; gates green both
> configs; CI green). THE REJECTION-RATE MEASUREMENT on the patched MEGA
> store (read-only): 1.e4 -> 48.2% rejected (60.7s full scan, 222k games/s);
> the Carlsbad position -> 75.4% rejected (46.1s, 292k games/s); a rare
> deep position -> 67.6% rejected (156.6s); the eco=B9 subset -> 2.9s. The
> full-corpus scan is 2-3x faster than the 3c measurement (60-157s vs
> ~5.4 min) because fewer games reach the replay; the HIT SET is unchanged
> (the pre-filter only rejects games that cannot match). Full record:
> handoff.md's 3b PART 2 COMPLETE entry.**

> **STATUS UPDATE 2026-12-31 ~17:55 local: PART 1 IS DONE.** The patch landed
> as `b996295` (`--patch-hpsig <stem>`; src/si5_patch.rs), ran on the real
> MEGA store on the user's word (~17:48): **patched=13,472,183,
> start_skipped=0, corrupt_skipped=6,608** of 13,478,791 in 193.6s (69,613
> games/s). Post-patch: the sample re-read check (136 records) ALL PASSED;
> game 0 -> `b5 4c 89 3d` / hp_count 8; ONLY the .si5 hash changed (the
> .sg5/.sn5 byte-identical); the V1^V2^V3^V4 contract re-run ALL PASS; and
> `~/chess-data/si5-mega/SHA256SUMS.txt` was added (all 5 files OK).
> Synthetic-store verification first (the isolated discipline): all 51
> fixture records corrupted to the pre-fix bytes -> patched -> byte-for-byte
> equal to a fresh import. **PART 2 (the hpSig pre-filter) is UNBLOCKED — the
> store's homePawnData is now reference-faithful (except the 6,608
> corrupt-skipped games, inert) — but it needs its OWN sign-off before any
> code.** Full record: handoff.md's 3b PART 1 COMPLETE entry.

> **PROPOSAL ONLY — NO CODE, NO WRITES TO THE STORE.** The user un-froze the
> hpSig work and asked for this proposal (~17:15 local: "Now draft the 3b
> proposal — MEGA-store in-place patch first, then the hpSig pre-filter. Plan,
> ordering, and blast-radius analysis only; no code, no writes to the store.").
> This document is the plan. **NO CODE, NO COMMITS, NO PUSHES, NO STORE WRITES
> until the user signs off (rule 1).**
>
> The prerequisite this builds on: the hpSig WRITER fix landed in `99de4c2`
> (scope 3a, complete — see handoff.md). The writer now produces
> reference-faithful `homePawnData` for NEW imports. The MEGA store's EXISTING
> records still carry the wrong bytes (the bug was live when it was imported) —
> that is what part 1 of this proposal fixes.

## The goal

Make position search FAST for pawn-structure-specific queries by adding the
**hpSig pre-filter** (the reference's `hpSig_PossibleMatch`, matsig.cpp:97) to
the position search, alongside the existing matsig pre-filter. The hpSig check
rejects a game when the query's home-pawn structure is unreachable from the
game's recorded home-pawn change list — at the INDEX level, no blob read, no
replay. It is the STRONG filter (the matsig check is weak: 99.42% pass for a
full-material query; hpSig rejects most games for a typical opening position).

**Why the store patch must come first:** the MEGA store's `homePawnData` bytes
are WRONG (the writer bug produced `b0 5f` / hp_count=2 for game 0 instead of
`b5 4c 89 3d` / hp_count=8). The 3c session's probe measured the consequence:
on the wrong bytes, the hpSig check **rejects 100% of games** (0.00% pass) — it
would make position search return NOTHING for any pawn-structure-specific
query. So the store's bytes must be corrected BEFORE the pre-filter runs against
them. This is the prerequisite recorded since 3a: *"the store's homePawnData
must be fixed BEFORE the hpSig pre-filter is trusted."*

---

## Part 1 — the MEGA-store in-place patch

### What changes, byte for byte

The SI5 index record is a fixed 56-byte record (13,478,791 records = 754,812,296
bytes = the .si5's exact size). The patch rewrites **exactly 9 bytes per
record**, all derived home-pawn fields:

- **Word 11, high byte** (record bytes 47, since word 11 is little-endian at
  bytes 44..47 and `home_pawn_count << 8` occupies the high byte): the
  HALF-BYTE count (was the byte count).
- **Bytes 48..55** (8 bytes): the packed home-pawn change list (the corrected
  packing — two departures per byte, first in the high nibble).

**NOT touched:** every other index field (the ids, elos, date, half_moves,
offset/length, result, eco, the flags, storedLineCode, finalMatSig), the .sg5
(4,124,664,977 bytes of game blobs), the .sn5 (namebase), the sidecar + hashes
files. The patch is a pure derived-field correction — no game's moves, tags, or
position change.

### The patch algorithm

For each record `n` in `0..13,478,791`:

1. Read the 56-byte record.
2. **Skip if the START flag is set** (word 7 bit 0 — a custom-start game has no
   home-pawn change list to correct; the reference skips the hpSig speedup for
   those, and the corpus is 100% standard-start anyway — the 3c probe measured
   chess960 = 0, and the START flag is 0 for every Lumbras game). Recorded, not
   assumed: the patch checks the flag per record.
3. **Replay the game's mainline** (the blob read at the record's offset/length +
   the shakmaty replay — the SAME replay the position search does) to recompute
   the home-pawn departure sequence with the FIXED writer logic
   (`update_hp_change_list` + the half-byte count).
4. **Rewrite bytes 44..47's high byte + bytes 48..55** in place (seek + write;
   the record is a fixed size, so the file's layout is unchanged — no append,
   no re-index, no .sg5/.sn5 touch).
5. **Corrupt games** (the corpus's ~0.05% — 6,841 decode errors, the MEGA scan's
   damage report): the replay fails. The patch SKIPS them (leaves their existing
   bytes), COUNTS them, and carries on — the import driver's + position search's
   discipline. Their `homePawnData` stays wrong, but it is INERT for them (the
   position search already skips corrupt games; the hpSig pre-filter would never
   see them because the replay fails first). Recorded count, not silently
   dropped.

### Why in-place, not rebuild

- **In-place rewrites 9 bytes/record** (121 MB of writes across the .si5); a
  rebuild rewrites the ENTIRE .si5 (754 MB) + re-interns the .sn5 namebase +
  rewrites the .sg5 (4.1 GB) — 100x the I/O for a derived-field correction.
- **In-place preserves the verification contract's anchors**: V3 (the 51-game
  fixture) and V4 (the blob offsets/lengths) are untouched because the .sg5 +
  the offset/length fields are untouched. A rebuild re-derives everything and
  would need the FULL contract re-run from scratch.
- **In-place is resumable + interruptible**: the patch can checkpoint (the
  record index) and resume; a rebuild from a partial state is more complex.
- **The .sg5/.sn5 are never opened for writing** — the patch opens the .si5
  read-write, the .sg5 read-only. The blast radius is bounded to one file.

### The patch's cost (measured)

- The dominant cost is the **replay** (~42,000 games/s measured this session —
  the decode + shakmaty replay; the compare is not needed, only the replay).
  13,478,791 / 42,000 ≈ **~5.4 min**, same as a full-corpus position query.
- The 9-byte writes are negligible (121 MB total, sequential).
- **Total: ~5-6 min**, one time, resumable.

### The patch's safety + verification

- **The store is backed up by construction**: the .sg5 + .sn5 + the sidecar are
  untouched; only the .si5's derived bytes change. If the patch is interrupted,
  the .si5 is left in a MIXED state (some records corrected, some not) — the
  patch must be resumable (checkpoint the record index) OR run to completion in
  one pass. **The design prefers a single uninterrupted pass with a progress
  readout** (the tree/index job pattern — own thread, channel, the frame-loop
  poll, `catch_unwind`), because a mixed state is harmless (the field is inert
  until the pre-filter reads it) but must not be LEFT mixed after the patch
  claims completion.
- **Post-patch verification** (the contract, re-run read-only):
  - **V1** (the count) — unchanged (the patch adds/removes no records).
  - **V4** (the blob offsets/lengths in range + monotonic) — unchanged (the .sg5
    + the offset/length fields are untouched).
  - **V3** (the 51-game anchor) — unchanged (the fixture's games' moves are
    untouched; their homePawnData MAY change, but V3 compares mainline SANs +
    tags, not homePawnData).
  - **V2** (the 3,000-game sample vs the Scid fixture) — unchanged (V2 compares
    mainline SANs + the standard tags, not homePawnData).
  - **PLUS a NEW check the patch itself runs**: after patching, re-read N sample
    records and assert their homePawnData matches the fixed writer's output for
    those games (the ground-truth check — game 0 -> `b5 4c 89 3d` / hp_count 8).
- **The SHA256SUMS situation**: the MEGA store has NO SHA256SUMS file (unlike
  lumbras-si5 / si5-fixtures / scid-src / si5-probes, which all have one). The
  patch SHOULD add one (the .si5's hash will change; the .sg5/.sn5 hashes stay)
  — recorded as part of the patch's deliverables, so the store has the same
  integrity story as the other chess-data dirs. **The user's word is needed for
  any write to ~/chess-data** (the standing rule), so the patch + the SHA256SUMS
  are both gated on sign-off.

### The patch's blast radius

- **Touches**: the .si5 (9 bytes/record, derived home-pawn fields only).
- **Adds**: a SHA256SUMS.txt for the store (the user's word needed).
- **Never touches**: the .sg5, the .sn5, the sidecar, the hashes file,
  library.db, board.rs, any repo file (the patch is a CLI/tool, not a code
  change — OR a code change behind a CLI flag, see the ordering below).
- **Reversible?**: NOT trivially (the old bytes are overwritten). BUT the old
  bytes are KNOWN-WRONG (the writer bug), so there is nothing to roll back TO.
  The .sg5/.sn5 being untouched means the store's GAME DATA is fully
  recoverable by a rebuild from the PGN source if ever needed (the import is
  6 min, MEGA-proven). The patch does not reduce recoverability.
- **The verification contract is unaffected** (V1/V3/V4 cannot move; V2 cannot
  move — none read homePawnData). The patch does NOT require re-proving the
  contract beyond a confirming re-run (cheap, read-only).

---

## Part 2 — the hpSig pre-filter in the position search

### What it adds

The reference's `hpSig_PossibleMatch` (matsig.cpp:97), applied in
`si5_position.rs` BEFORE the matsig check (it is the stronger filter — run it
first):

1. The query's home-pawn signature (`hpSig`, the 16-bit bitmap — a pawn ON its
   home square SETS its bit; HPSIG_StdStart = 0xFFFF). Computed once per query
   from the query position (the same `home_pawn_sig` the 3c probe used).
2. For each game that survives the START-flag check (custom-start games skip —
   the reference's `if (!ie->GetStartFlag())`), read the record's
   `homePawnData` (the count in word 11's high byte + the 8 change-list bytes at
   48..56 — the `RawIndex` already reads the raw 56 bytes).
3. Walk the change list clearing bits from 0xFFFF; if the walk ever equals the
   query's hpSig, the game is a possible match; the early-exit
   (`(hpCurrent & hpSig) != hpSig`) fires when the query needs a home pawn the
   record already cleared (pawns cannot reappear on their home rank).
4. A game that fails the hpSig check is REJECTED (no blob read, no replay) —
   counted in the report (`rejected_by_hpsig`).

### The filter order (the lean)

**hpSig FIRST, then matsig.** Rationale: hpSig is the stronger filter (it
rejects most games for a typical opening position — the 3c probe's wrong-bytes
run rejected 100%; the CORRECT bytes will reject the large majority for a
pawn-structure-specific query), and it is equally cheap (a pure index-record
walk, no blob). matsig is the weaker filter (99.42% pass for a full-material
query). Running hpSig first rejects more games before the (more expensive)
matsig check + the replay. **The lean: hpSig -> matsig -> replay**, each
counted separately in the report.

### The correctness prerequisite

**The pre-filter is only correct on a PATCHED store.** On the unpatched MEGA
store, the hpSig check rejects 100% of games (the 3c probe's measurement) — it
would break position search for pawn-structure queries. So:

- **Part 1 (the patch) MUST complete + verify before Part 2 ships.** This is
  the ordering constraint the user's prompt names ("MEGA-store in-place patch
  first, then the hpSig pre-filter").
- **A fresh import** (post-`99de4c2`) produces correct bytes, so the pre-filter
  is correct on any store imported AFTER the writer fix. The MEGA store is the
  one legacy store that needs the patch.
- **The pre-filter must be defensive**: if a record's homePawnData looks
  malformed (the count > 16, or the change list is inconsistent), the game is
  treated as a possible match (NOT rejected) — a malformed derived field must
  never cause a wrong REJECTION (the conservative direction; the same discipline
  as the matsig check's custom-start handling).

### The blast radius of Part 2

- **Touches**: `si5_position.rs` (the pre-filter + the report counter) + the CLI
  (`--find-position` prints the new counter) + the App (the report readout).
  NO store writes (the pre-filter is read-only). NO change to the replay, the
  matsig check, the reader, the writer, board.rs, library.db.
- **Behaviour change**: position search becomes FASTER for pawn-structure-
  specific queries (more games rejected at the index level); the HIT SET is
  UNCHANGED (the pre-filter only rejects games that cannot match — it never
  rejects a true match, by construction + the defensive malformed-field rule).
- **The verification contract is unaffected** (the pre-filter is read-only; the
  store is untouched by Part 2).
- **Reversible**: yes — the pre-filter is additive code; removing it restores
  the matsig-only behaviour. No data depends on it.

---

## The ordering (the user's prompt: patch first, then the pre-filter)

1. **Part 1 — the MEGA-store in-place patch** (a CLI/tool behind a flag, e.g.
   `--patch-hpsig <stem>`, read the .sg5 + write the .si5's derived bytes; the
   tree/index job pattern; resumable; the corrupt-skip + count; the post-patch
   sample re-read check; the SHA256SUMS addition — the user's word for the
   ~/chess-data write). **Gates green both configs, `git commit -F`, push.**
   **VERIFY on the real store** (the user's word for the write): run the patch,
   then the full V1^V2^V3^V4 contract + the sample re-read check.
2. **Part 2 — the hpSig pre-filter** (`si5_position.rs` + the CLI + the App;
   hpSig -> matsig -> replay; the report counter; the defensive malformed-field
   rule; tests — the reference's `hpSig_PossibleMatch` walked over the patched
   game 0's bytes, the early-exit, the custom-start skip, the malformed-field
   conservatism). **Gates green both configs, `git commit -F`, push.**
   **MEASURE the rejection rate** on the patched store (the number the 3c design
   deferred: how much does hpSig actually reject for a typical query?).

**The two parts are SEPARATE sign-offs** (the user's prompt frames them as one
proposal, but the patch writes to the store + the pre-filter changes behaviour —
they deserve independent gates). The lean: sign off Part 1 first, run + verify
it, THEN sign off Part 2. If the user prefers one combined sign-off, the ordering
within it is still patch-first (the pre-filter is meaningless on unpatched bytes).

## The open questions (for the sign-off — the agent's leaning recorded)

1. **One sign-off or two?** The lean: TWO (the patch writes to the store + needs
   its own verification; the pre-filter changes behaviour + needs its own
   measurement). The user's prompt frames them as one proposal — the ordering is
   fixed either way (patch first).
2. **The patch's shape**: a CLI flag (`--patch-hpsig <stem>`, the lean — the
   isolated discipline, the stem is the argument) vs a one-off script? **Leaning:
   a CLI flag** (it is a store-maintenance tool, like `--import-si5`; it belongs
   in the binary, testable, repeatable).
3. **The patch's resumability**: a single uninterrupted pass with a progress
   readout (the lean — ~5-6 min, the field is inert so a mixed state is harmless
   mid-run) vs a checkpointed resume? **Leaning: a single pass** (simpler; the
   run is short; a mixed state is only a concern if the run is INTERRUPTED and
   LEFT mixed, which the progress readout + the completion claim prevent).
4. **The SHA256SUMS addition**: add one for the store (the lean — the same
   integrity story as the other chess-data dirs) vs skip it? **Leaning: add it**
   (the .si5 hash changes; the .sg5/.sn5 hashes stay; it documents the patch).
5. **The filter order**: hpSig -> matsig (the lean) vs matsig -> hpSig?
   **Leaning: hpSig first** (the stronger filter, equally cheap).
6. **The corrupt games** (6,841): skip + count (the lean — their bytes stay
   wrong but are inert) vs attempt a best-effort patch? **Leaning: skip + count**
   (a best-effort patch on a corrupt game is guessing; the position search skips
   them anyway).

## The effort estimate

- **Part 1 (the patch)**: the CLI flag + the patch loop + the corrupt-skip +
  the post-patch check + the SHA256SUMS + tests (the patch on a synthetic store,
  the ground-truth game 0, the corrupt-skip) — ~1-2 sessions. The real-store run
  + verification — ~30 min (the user's word for the write).
- **Part 2 (the pre-filter)**: the `hpSig_PossibleMatch` port + the filter order
  + the report counter + the CLI/App readout + tests (the reference walk, the
  early-exit, the custom-start skip, the malformed-field conservatism) + the
  rejection-rate measurement — ~1-2 sessions.
- **Total ~2-4 sessions**, each its own commit series + gates, per the standing
  discipline.

**NO CODE, NO COMMITS, NO PUSHES, NO STORE WRITES until the user's word.** The
plan + the blast-radius analysis are recorded so the next session does not
re-derive them. On sign-off: record it in handoff.md BEFORE any code (rule 1),
then start with Part 1 (the patch — the prerequisite).