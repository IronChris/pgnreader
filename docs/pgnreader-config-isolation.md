# Test isolation: replace the process-global PGNREADER_CONFIG env var

**STATUS: LANDED.** The fix is implemented (see "Fix as implemented"
below); this doc keeps the original diagnosis for context. The tracking
issue can be closed once filed.

## Problem

~20 tests in `src/app.rs` isolate themselves from the user's real config
file by setting a **process-global** environment variable:

```rust
std::env::set_var("PGNREADER_CONFIG", &cfg);   // e.g. app.rs:3038, 3108, 3156, ...
```

`std::env::set_var` is documented as **unsafe under concurrent threads**
(rust-lang/rust#111025 territory): another thread calling `env::var` (or
`set_var`) at the same time is UB. The test suite runs tests in parallel
by default, so every `cargo test` run is technically racing — including
the ~20 tests that set the var while any other test (or egui internals)
reads the environment.

## Why it matters (and why it didn't matter — yet)

- Locally this races *harmlessly* most of the time: the var is only read
  by `config_path()` (app.rs:2583) at `App` construction, and each test's
  value points at its own temp file, so even a stale read usually lands on
  *a* valid config path — just possibly the wrong test's.
- In CI it produced confusing signal during the sound-feature debugging
  (runs 52121680922 / 52122284369, Dec 2026): alternating green/red on
  identical commands. The *actual* failure there was unrelated
  (`player_respects_mute` expecting an audio device on a device-less
  runner, fixed in 1e53913), but the env-var race was a plausible-looking
  red herring that cost a debugging cycle.
- The current CI mitigation is `--test-threads=1` on the sound-config test
  leg (ci.yml). That serializes ~63 tests for a problem that should not
  exist; the default-config leg still runs in parallel and is still UB.

## Fix as implemented

Inject the config path instead of reading it from the environment:

1. **`App` gained a `config_path: Option<PathBuf>` field**, resolved once
   in `App::new_with_ctx` (single-threaded startup; the `PGNREADER_CONFIG`
   env override is retained for production/automation). Prefs persistence
   is path-explicit end-to-end (`save_prefs_to(&self.config_path, ..)`).
2. **`App::new_with_ctx_isolated(ctx, args, config_path)`** — a constructor
   that loads prefs from an INJECTED path. The test helper `test_app(ctx,
   name)` builds a per-test temp config file and injects it, so no test
   reads or writes the environment or the user's real config. All 28
   `set_var` sites are gone; `grep -rn 'set_var' src/` is empty.
3. **`--test-threads=1` dropped from ci.yml** — the sound leg runs in
   parallel again; the suite passed 5x (default) and 3x (sound) with the
   default parallel runner.

No user-facing behavior change: the env override still wins over the
platform path; production reads and writes the same file as before.

## Acceptance

- `grep -rn 'std::env::set_var' src/` returns nothing (or only
  startup-time, single-threaded code).
- `cargo test` and `cargo test --features sound` pass with the default
  parallel test runner.
- `--test-threads=1` removed from the CI workflow.

## Context / references

- Diagnosis trail: commits 53ffbba, 1b3a486, 04f47fa, 175e239 (CI
  debugging), 1e53913 (the actual failure fix), 58d78e0 (scaffolding
  removal). See `REVIEW.md` for the sign-off record of the truncate
  refactor that surrounded this work.
- rust-lang/rust: `std::env::set_var` / `remove_var` are unsound with
  concurrent thread access.
