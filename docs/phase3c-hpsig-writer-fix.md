# The hpSig writer fix — DESIGN (2026-12-31, design-first, NO CODE until sign-off)

> **DESIGN-FIRST, NO CODE.** The user un-froze this follow-up (~16:00 local:
> "Un-freeze the hpSig writer fix. Design it first and show me the plan — no
> code until I sign off."). This document is the plan. The bug is fully
> diagnosed with GROUND TRUTH (a throwaway probe at /tmp/hpdbg replicated the
> writer's exact functions and replayed the real game 0). **NO CODE, NO COMMITS,
> NO PUSHES until the user signs off (rule 1).**

## The bug — precisely (two bugs, not one)

The SI5 index record's home-pawn change list (`homePawnData`) is written by
`si5_writer.rs`'s `update_hp_change_list` + `mainline_scan`. It is **wrong in
two ways**, confirmed against the reference (Scid 5.0.2 `game.cpp`
`mainlineInfo` + `matsig.cpp` `hpSig_PossibleMatch`) and against ground truth.

### Ground truth for game 0 (the first Lumbras game, 1.e4 c6 2.Nf3 d5 …)

A throwaway probe (`/tmp/hpdbg`, replicating the writer's VERBATIM `hp_sig` +
`update_hp_change_list` and replaying game 0's real mainline) gives:

- The home-pawn departure bit indices (the reference's `ctz(hpOld ^ hpNew)`):
  `[11, 5, 4, 12, 8, 9, 3, 13]` — **8 changes**.
- The reference packing (two halfbytes per byte, the first in the HIGH nibble):
  `b5 4c 89 3d`, **hp_count = 8** (the halfbyte count).
- The WRITER's output: `b0 5f`, **hp_count = 2**.
- The MEGA store + a FRESH import both contain `b0 5f` / hp_count=2 — the bug
  is LIVE in the current writer, not a stale-store artifact.

### Bug 1 — the packing condition is INVERTED (`update_hp_change_list`, si5_writer.rs:473)

```rust
if counts.is_empty() || counts.len() % 2 == 1 {
    counts.push((idx as u8) << 4);   // high nibble of a NEW byte
} else {
    counts[last] |= idx as u8;       // low nibble of the LAST byte
}
```

The condition is backwards. After the first change pushes one byte,
`counts.len() == 1` (odd) → the condition is TRUE → the NEXT change is pushed
as a NEW byte (high nibble) instead of filling the last byte's free LOW
nibble. The correct rule (the reference's `(hpCount & 1) == 0`): start a new
byte only when the last byte is FULL (an even number of halfbytes written);
otherwise OR into the last byte's low nibble. So the condition must be
`counts.len() % 2 == 0` to push, `== 1` to OR — **the writer has it inverted**.

Trace with `[11, 5, 4, 12, …]`:
- idx 11: empty → push `0xB0`. len=1.
- idx 5: `len%2==1` TRUE → push `0x50` (WRONG — should OR into `0xB0` → `0xB5`).
- idx 4: `len%2==0` → OR → `0x54` (WRONG — should start a new byte `0x40`).
- … the list diverges into garbage after the first change.

### Bug 2 — the count is the BYTE count, not the HALF-BYTE count (`mainline_scan`, si5_writer.rs:1200)

```rust
info.hp_count = hp_changes.len().min(8) as u8;
```

`hp_changes.len()` is the number of BYTES. The reference stores the number of
HALFBYTES (= the number of changes; `hpCount++` per change, `hpVal[hpCount/2]`
packs two per byte). `hpSig_PossibleMatch` reads `changeList[0]` as the
HALFBYTE count and walks that many halfbytes. With the byte count, the reader
walks HALF the changes → the second-and-later departures are never seen →
wrong rejections AND wrong acceptances.

(The reference's count is capped at 16 — 16 pawns, 16 halfbytes, 8 bytes;
`hpVal[8]` cannot hold more. Our writer's `.min(8)` caps the BYTE count at 8,
which is a different cap. The correct cap is 16 halfbytes.)

### Why it matters

`homePawnData` is the input to the reference's `hpSig_PossibleMatch` — the
hpSig pre-filter that makes position search fast (a query whose home-pawn
structure differs from a game's rejects that game at the first pawn move, no
blob read). With the change list garbage, the hpSig pre-filter is UNUSABLE —
which is exactly why Phase 3c shipped with the matsig pre-filter only (the
weak 99.42% filter) and recorded this as a blocked follow-up. Fixing it
UNLOCKS the strong hpSig pre-filter for position search.

**Blast radius today: ZERO.** The field is derived + never read by our reader
(`si5.rs:140` — "storedLineCode / finalMatSig / homePawnData are not needed
for reading games"), never read by the App, and the only consumer would be the
hpSig pre-filter we have NOT built. So this is a pure writer-correctness fix
that makes the field reference-faithful and unlocks the future pre-filter. It
does NOT change any current behaviour, any stored game's MOVES, or the V1^V2^
V3^V4 verification (which never reads homePawnData).

## The fix

### Commit 1 — the writer fix + tests (`src/si5_writer.rs`)

1. **`update_hp_change_list`** — invert the packing condition:
   ```rust
   if counts.is_empty() || counts.len() % 2 == 0 {
       counts.push((idx as u8) << 4);   // a NEW byte (the last is full/empty)
   } else {
       let last = counts.len() - 1;
       counts[last] |= idx as u8;       // fill the last byte's low nibble
   }
   ```
   (Equivalently, mirror the reference exactly: track a halfbyte count and
   `hpVal[hpCount / 2] |= idx << (if hpCount % 2 == 0 { 4 } else { 0 })`.)
2. **`mainline_scan`** — store the HALF-BYTE count, capped at 16:
   ```rust
   info.hp_count = (number_of_changes).min(16) as u8;
   ```
   The number of changes = the halfbyte count. (With the fixed packing, the
   number of changes is `hp_changes.len() * 2` minus 1 if the last byte is
   half-full — but the cleanest is to count the changes directly in
   `update_hp_change_list`'s caller, or have `update_hp_change_list` return /
   track the change count. The design prefers: `mainline_scan` keeps a
   `change_count: u32` incremented per change, and `hp_count = change_count
   .min(16)`.)
3. **The `hp_data` bytes** stay the packed change list (the fixed packing
   makes them correct); the `.take(8)` copy stays (8 bytes = 16 halfbytes).

### Commit 2 — the tests (`src/si5_writer.rs`)

- A unit test on `update_hp_change_list` with a known change sequence
  (`[11, 5, 4, 12, 8, 9, 3, 13]`) asserting the packed bytes are
  `b5 4c 89 3d` (the reference packing) — the regression that would have
  caught the inversion.
- A `mainline_scan` test over game 0's real mainline (the fixture or an inline
  PGN) asserting `hp_count == 8` and `hp_data[0..4] == [0xb5, 0x4c, 0x89, 0x3d]`
  — the ground-truth values from the probe.
- An odd-change-count test (e.g. 3 changes → 2 bytes, the last with a zero low
  nibble, hp_count == 3).
- The existing `stored_line_classifies_the_opera_game` test's
  `assert!(info.hp_count <= 8)` must become `<= 16` (the cap changed).

### Commit 3 — the hpSig pre-filter in the position search (OPTIONAL, the payoff)

This is the REASON the fix matters, but it is a SEPARATE decision (the user
un-froze the WRITER FIX; the pre-filter is a new feature). Two sub-options:

- **3a (the lean): ship the writer fix + tests ONLY.** The field becomes
  reference-faithful; the hpSig pre-filter stays unbuilt (recorded as the next
  step). Smallest, safest, un-blocks everything.
- **3b: also wire the hpSig pre-filter into `si5_position.rs`** (the reference's
  `hpSig_PossibleMatch`, walked over the record's homePawnData, applied before
  the matsig check). This makes position search FAST for pawn-structure-
  specific queries (the strong filter). It needs the reader to expose the raw
  homePawnData (the `RawIndex` already reads the raw 56 bytes — the bytes are
  there at 48..56 + the count in word 11).

**The agent's leaning: 3a** (the writer fix + tests only). The pre-filter is a
new feature that deserves its own design + sign-off (it changes the position
search's behaviour + needs its own tests + its own measurement of the rejection
rate). The writer fix is the un-blocker; the pre-filter is the follow-on.

## The MEGA store — does it need a rebuild?  (RECOMMENDATION: defer, then patch in place)

**No — and the recommendation is to DEFER the store fix to the moment it is
actually needed, then PATCH IN PLACE (not rebuild).**

**Why not now:**
1. **It is inert.** The field is read by NOTHING today — not the reader
   (`Si5Entry::decode` explicitly skips homePawnData, si5.rs:140), not the App,
   not `--verify-si5` / `--v2-sample` (verified: neither reads the field), not
   the position search (matsig only). Fixing the stored bytes now changes ZERO
   observable behaviour — work with no present beneficiary.
2. **It touches the read-only fixture.** The MEGA store is the most-verified
   artifact (V1^V2^V3^V4 all pass on it). Rebuilding or patching means re-running
   the full verification (~2 min for V2 alone) to re-prove something that is not
   broken — risk spent for no gain.
3. **The cost is real but small either way** (rebuild = 6 min + full re-
   verification; in-place patch = ~minutes + re-verification). "Cheap and
   pointless now" is still pointless.

**Why patch-in-place (not rebuild) WHEN it is needed:**
- The in-place patch rewrites ONLY word 11's high byte + bytes 48..56 of the
  .si5 — the derived home-pawn fields. The .sg5 (4.1 GB of game blobs), the
  .sn5 (namebase), and every other index field are UNTOUCHED. A rebuild rewrites
  all of it + re-interns the namebase for no reason.
- The patch is a clean, bounded pass: read each 56-byte record, replay its
  mainline, recompute the change list with the FIXED writer logic, write back the
  two derived regions — the same computation the fix implements, applied to
  existing records.
- Post-patch verification is cheap + targeted: the hpSig pre-filter's own tests
  (game 0 -> `b5 4c 89 3d`) prove correctness on a sample; a full V1^V2^V3^V4
  re-run confirms nothing else moved (it cannot — those fields are untouched).

**The caveat that makes deferral safe:** it is safe ONLY because 3b (the hpSig
pre-filter) is NOT signed off. The rule, recorded here AND in handoff.md:
**the store's homePawnData must be fixed (in-place patch) BEFORE the hpSig
pre-filter is trusted.** As long as that prerequisite is recorded, deferring
costs nothing — the moment someone wants the strong filter, the patch is a known,
bounded task inside 3b's commit series.

**Concrete recommendation:** now = writer fix + tests only, store untouched,
verification untouched. Later (3b sign-off, if the strong filter is wanted) = an
in-place patch pass over the .si5 + targeted re-verification, as a prerequisite
step inside 3b's series — not a separate project.

## The open questions (for the sign-off — the agent's leaning recorded)

1. **Scope:** the writer fix + tests only (3a, the lean) vs also wiring the
   hpSig pre-filter (3b)? **Leaning: 3a** — the pre-filter is a new feature
   with its own design + sign-off.
2. **The count fix's shape:** count the changes directly in `mainline_scan`
   (the lean — clearest) vs derive it from the packed bytes? **Leaning: count
   directly.**
3. **The cap:** 16 halfbytes (the reference's exact cap, the lean) vs keep 8?
   **Leaning: 16** (reference-faithful; 8 bytes hold 16 halfbytes).
4. **The MEGA store:** leave it (inert, the lean) vs rebuild/patch now?
   **Leaning: leave it** — the field is inert; fix it when 3b lands.
5. **Tests:** the ground-truth game-0 test (the lean) + the odd-count test +
   the inversion regression? **Leaning: all three.**

## The commit-series shape (on sign-off — the 3b/3c pattern)

1. **The writer fix** (`update_hp_change_list` inversion + `mainline_scan`
   count) + the ground-truth tests + the opera-test cap fix. Gates green BOTH
   configs before the push, `git commit -F` only.
2. (If 3b is signed off later) **the hpSig pre-filter** in `si5_position.rs` +
   its tests + the store-fix prerequisite — its own design + sign-off.

## The guarantees

- The SI5 triple's MOVES / tags / verification are UNTOUCHED (homePawnData is
  derived + inert; V1^V2^V3^V4 never read it).
- library.db + board.rs untouched.
- The 3a/3b/3c surfaces untouched (additive — a writer-correctness fix).
- The read-only fixture discipline holds (the MEGA store + the fixture are
  never written; the probe was a throwaway at /tmp/hpdbg).

**NO CODE UNTIL THE USER'S WORD.** The diagnosis + ground truth are recorded
so the next session does not re-derive them. On sign-off: record it in
handoff.md BEFORE any code (rule 1), then start with the writer fix (commit 1).