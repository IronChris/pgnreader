# Test isolation: replace the process-global PGNREADER_CONFIG env var

*(Tracking-issue draft for `IronChris/pgnreader` — filed as a repo doc so
the diagnosis survives; no fix started, diagnosis only. See "Context"
below for the commit trail.)*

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

## Proposed fix (not started)

Inject the config path instead of reading it from the environment:

1. Add a `config_path: Option<PathBuf>` field to `App` (or a small
   `ConfigSource` newtype), defaulting to the platform path / env override
   in production.
2. Tests construct `App` with an explicit temp path — the existing
   `load_prefs_from(&Option<PathBuf>)` / `save_prefs_to(&Option<PathBuf>, ..)`
   path-explicit variants already exist for exactly this reason; extend the
   same pattern to `App::new_with_ctx`.
3. Keep the `PGNREADER_CONFIG` env override for production/automation use
   (read once at startup, before any threads), but stop using it in tests.
4. Drop `--test-threads=1` from ci.yml once the suite is genuinely
   parallel-safe.

Estimated scope: mechanical — ~20 test call sites plus the `App`
constructor; no behavior change for users.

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
