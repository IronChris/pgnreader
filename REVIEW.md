# Review: truncate refactor ([`0a19888`](https://github.com/IronChris/pgnreader/commit/0a19888da54620c7a7cc62685b03eab41c63bde7)) — sign-off summary

**Scope:** the path-truncation dedup in `src/board.rs`, signed off 2026-12-27. Reviewed commit: [`0a19888`](https://github.com/IronChris/pgnreader/commit/0a19888da54620c7a7cc62685b03eab41c63bde7).
This file exists so reviewers do not have to re-derive the analysis; it is a
record, not a request for further changes.

## Commit chain (linear on `main`, all pushed)

| Commit | What it did |
|---|---|
| [`7c74f15`](https://github.com/IronChris/pgnreader/commit/7c74f152ae9fe75f58da8578e5fc1bb786e016bf) | Extracted `replay_path` — the shared truncate-and-extend for `select_sideline` / `goto_node` (plus the `goto_node` test fix: reroute point is Bb5, not Nf6). |
| [`990c956`](https://github.com/IronChris/pgnreader/commit/990c956b070f5e8cd29b8016d9ac93c27269c760) | Extracted `truncate_after` / `truncate_after_index` — all path-truncating sites share one locator/cutter. |
| [`c6e0571`](https://github.com/IronChris/pgnreader/commit/c6e05713b1b4f7019af2bf61a49584009bece2cb) | Docs: the two truncate helpers' comments name their real callers. |
| [`1c3218f`](https://github.com/IronChris/pgnreader/commit/1c3218f348b330cffdb694dfee20c93c474e19bc) | Docs: qualified intra-doc links; `cargo doc --no-deps` warning-free. (Unrelated to the truncate work — kept separate on purpose.) |
| [`0a19888`](https://github.com/IronChris/pgnreader/commit/0a19888da54620c7a7cc62685b03eab41c63bde7) | **This review:** collapsed the two truncate bodies into one (`truncate_after_index`), with `truncate_after` as a resolve-then-delegate frontend. |

## The diff under review ([`0a19888`](https://github.com/IronChris/pgnreader/commit/0a19888da54620c7a7cc62685b03eab41c63bde7), `src/board.rs`, 14+/16−)

```diff
@@ -263,37 +263,35 @@ impl BoardState {
 
     /// Truncate the current path to the given index (click in move list).
     pub fn goto(&mut self, idx: usize) {
-        if self.truncate_after_index(idx) {
-            self.selected = None;
-        }
+        self.truncate_after_index(idx);
     }
 
-    /// Shared truncate: cut the path after path position `idx` (a no-op
-    /// returning false when `idx` is off the end). Its only caller is `goto`
-    /// (move-list clicks pass an index, not a node), which clears the
-    /// selection itself. The node-based sibling is [`Self::truncate_after`].
+    /// The single truncate implementation: cut the path after path position
+    /// `idx` and clear the selection (a no-op returning false when `idx` is
+    /// off the end). Both truncating frontends funnel here — `goto` passes
+    /// an index directly (move-list clicks), [`Self::truncate_after`] resolves
+    /// a node to its position first.
     fn truncate_after_index(&mut self, idx: usize) -> bool {
         if idx < self.path.len() {
             self.path.truncate(idx + 1);
+            self.selected = None;
             true
         } else {
             false
         }
     }
 
-    /// Shared truncate-and-locate: cut the path after the node `node` (which
-    /// must lie on it) and clear the selection. Returns false when `node` is
-    /// not on the path, leaving it untouched. The single implementation of
-    /// "cut the path after a node": `select_alternative_at` calls it directly
-    /// (propagating the failure), `replay_path` under an assert (its callers
-    /// validate first). The index-based sibling is [`Self::truncate_after_index`].
+    /// Cut the path after the node `node` (which must lie on it): resolve the
+    /// node to its path position and delegate to [`Self::truncate_after_index`]
+    /// — the only truncate body in this type. Returns false when `node` is
+    /// not on the path, leaving it untouched. `select_alternative_at` calls
+    /// it directly (propagating the failure); `replay_path` calls it under an
+    /// assert (its callers validate first).
     fn truncate_after(&mut self, node: usize) -> bool {
         let Some(pos) = self.path.iter().position(|&x| x == node) else {
             return false;
         };
-        self.path.truncate(pos + 1);
-        self.selected = None;
-        true
+        self.truncate_after_index(pos)
     }
```

After the commit, `path.truncate` exists at exactly **one** line in
`board.rs` (inside `truncate_after_index`), and `extend_from_slice` at
exactly one (inside `replay_path`). Call graph:

```
select_sideline ──────┐
goto_node ────────────┼─→ replay_path ─→ truncate_after ─→ truncate_after_index  [the one body]
select_alternative_at ─────────────────↗
goto ─────────────────────────────────────────────────────↗
```

## Pre-refactor comparison (vs [`1c3218f`](https://github.com/IronChris/pgnreader/commit/1c3218f348b330cffdb694dfee20c93c474e19bc), the commit before [`0a19888`](https://github.com/IronChris/pgnreader/commit/0a19888da54620c7a7cc62685b03eab41c63bde7))

The one substantive change is **where the selection-clear lives**. Verified
against `1c3218f`'s actual code, not memory:

- **`replay_path` (before):** called `truncate_after`, which *already*
  cleared `selected` in its own body. The commit moves that line one level
  down (into `truncate_after_index`); `select_sideline` / `goto_node` see
  identical state before and after. Semantically the clear is required
  anyway — both reroute to a different position; `goto_node_reroutes_to_any_node`
  asserts `selected == None` after a jump.
- **`select_alternative_at` (before):** same — `truncate_after` cleared the
  selection pre-refactor, and its delegate `select_alternative` *also* clears
  on both success branches. Failure branches (off-tree child) are reached
  after the truncate in both versions, so they observe identical state.
  **No caller relied on the selection surviving a truncate.**
- **`goto` (before):** cleared on `truncate_after_index(idx) == true`; after,
  the helper clears inside the `true` branch. The off-the-end `false` case
  cleared nothing in both versions. Identical.

No signature, visibility, or call-site changes; no test edits were needed.

## Verification (at `0a19888`)

- `cargo test` — **62/62 pass** (+ 1 integration test), also with
  `--features sound`.
- `cargo fmt --check` — clean.
- `cargo clippy --all-targets` — 0 warnings (both feature configs).
- `cargo doc --no-deps` — 0 warnings (since `1c3218f`).
- Release build — clean.

## Sign-off

Signed off by the user 2026-12-27 after reviewing the diff and the
selection-clear analysis. History left linear as-is; `1c3218f` deliberately
kept separate (unrelated doc-link fix).
