# pgnreader — chess PGN reader, analysis board & trainer (Rust)

A desktop chess PGN reader, lichess-style analysis board, and
guess-the-move trainer — written in Rust with
[shakmaty](https://docs.rs/shakmaty) for chess logic and
[egui/eframe](https://github.com/emilk/egui) for the UI. Study courses,
explore variations, play the engine, and drill lines with spaced
repetition — offline, in one native window.

![The analysis board](docs/screenshot.png)

*The analysis board: game list, board with live eval bar and best-move
arrow, move list with inline variations (dense branches collapsed under
"(N variations)" headers), engine panel with eval / W-D-L / PV, and the
live FEN in the status bar.*

**📖 Full documentation: [the wiki](https://github.com/IronChris/pgnreader/wiki)**
— [Analysis Board](https://github.com/IronChris/pgnreader/wiki/Analysis-Board) ·
[Variations & Sidelines](https://github.com/IronChris/pgnreader/wiki/Variations-&-Sidelines) ·
[Tutor Mode](https://github.com/IronChris/pgnreader/wiki/Tutor-Mode) ·
[Game Library](https://github.com/IronChris/pgnreader/wiki/Game-Library) ·
[Playing the Engine](https://github.com/IronChris/pgnreader/wiki/Playing-the-Engine) ·
[Keyboard Shortcuts](https://github.com/IronChris/pgnreader/wiki/Keyboard-Shortcuts) ·
[Build & Install](https://github.com/IronChris/pgnreader/wiki/Build-&-Install)

## Features

### Reading & analyzing

- **PGN loading** — multi-game files, tag pairs, SAN movetext, `{...}`
  and `;...` comments (nested braces), NAGs (`$n`), variations `(...)`,
  glued move numbers (`12.e4`), annotation glyphs (`Nf3!?`), `[FEN ...]`
  start positions, Chess960. Load via the Open dialog (`O`), drag &
  drop, a CLI argument, or by pasting PGN.
- **Replay & navigation** — every game replays ply-by-ply into a
  position tree; step with ◀ ▶ / arrows, jump to start/end, click any
  move. Side to move, check/mate/stalemate and the live FEN show in the
  status bar. An SCID-style **tree view** (🌳) draws the mainline as a
  spine with sidelines hanging below — click any node to reroute.
- **Analysis board** — click-to-move with legal-destination dots and
  capture rings; off-mainline moves create **branches** (lichess-style,
  deduplicated on replay); undo/redo (`Z`/`Y`), flip (`F`).
- **Engine integration** — toggle with `E`: eval (cp or mate), best
  move + PV, best-move arrow, live eval bar, optional W/D/L. Any UCI
  engine (developed against Stockfish 19), auto-discovered.
- **Inline variations, ChessBase-style** — branches render under their
  parent move; a **focus window** culls far-behind sidelines (persisted
  4/8/16/32-ply slider), and dense branches collapse under one
  "▸ (N variations)" header. Nothing is ever culled away — every row
  stays one click away.
- **Comments** — annotated positions tint amber in the move list; the
  current position's comment opens in a scrollable sticky-note box.

### Training

- **Tutor mode** — guess-the-move on the main line, any sideline, or a
  deep sub-variation (🎓 buttons, or the `T` shortcut). Wrong moves are
  rejected without polluting the tree; `→` reveals, `←` re-guesses. A
  persistent status-bar banner tracks the session.
- **Spaced repetition** — completing a session on a library game
  schedules its line (SM-2-style: 1 → 6 → 14 days → ×ease, lapses on a
  miss). "📚 Import as course…" schedules a whole PGN's main lines;
  "📚 Train due (N)" reviews what's due.
- **📊 Trainer stats** — due / learned / streaks / accuracy / next-due
  preview over the schedule.

### Library & play

- **Game library** — a SQLite container over PGN (byte-faithful
  round-trips): save the current game *with your board branches*,
  import files, filter by text/result/ECO/date. Additive schema
  migrations; old libraries open untouched in new builds.
- **Full-text header search** — the filter box routes word-like
  queries to an FTS5 index over white / black / event / opening /
  round / site (token + prefix matching: `carls*` finds Carlsen);
  anything else keeps substring matching. Built on the bundled
  SQLite — no extra dependencies.
- **Scale-ready** — the games panel fetches a window of rows around
  the selection (auto-sized to the panel), so a 50k-game library
  lists and pages as fast as a 166-game one; `[` / `]` walk the
  full filtered set.
- **Export & backup** — "📤 Export all as PGN…" writes every game
  to one portable file. **The library IS the backup:** `library.db`
  next to the config is the whole library — copy it (or the whole
  directory) and you have a complete backup; the app is never the
  only copy of your games.
- **Play vs engine** — side choice, optional 5+0 / 10+0 clocks,
  Chess960 random starts, a dedicated play engine (the eval bar stays
  live), skill-scaled move budgets, castling by dragging the king along
  its path, game-over detection with a save offer, and a stall watchdog
  so a wedged engine can never freeze the app.
- **Sound cues** (optional, `--features sound`) — move / capture /
  check.
- **SI5 corpus search sidecars** — over the big SI5 corpus, the name
  search (player / event / site / round) rides DERIVED posting-list
  sidecars (`.si5nameidx` + `.si5playeridx` + the per-kind
  `.si5eventidx` / `.si5siteidx` / `.si5roundidx`) built by "📇 Build
  player index…" in ONE pass — milliseconds instead of the O(corpus)
  scan; an absent or stale sidecar falls back to the scan silently.
  The store triple is never touched; the sidecars are rebuildable.

## Build & run

Requires a recent stable Rust toolchain (developed on 1.101).

```sh
cargo run --release                              # empty window
cargo run --release -- examples/opera_game.pgn   # load a game at startup
cargo run -- --selftest                          # headless acceptance checks
cargo test                                       # unit + integration tests
```

Stockfish (optional, for the engine panel and play mode):
`brew install stockfish`, or set `PGNREADER_ENGINE=/path/to/stockfish`.

Config and library live next to each other
(`~/Library/Application Support/pgnreader/` on macOS,
`~/.config/pgnreader/` on Linux); `PGNREADER_CONFIG=/path` redirects
both (the isolation hatch tests use).

## Acceptance checks

`cargo run -- --selftest` verifies, without a window:

1. **perft** on the start position: 20 / 400 / 8 902 / 197 281
   (depths 1–4), cross-validated against python-chess and the CPW
   corpus (`tests/corpus.rs` — all five standard positions match).
2. **Opera game** (Morphy, 1858) replays to checkmate on move 33
   (`Rd8#`), with a **FEN round-trip check at every ply**.
3. **Multi-game file** with comments and variations parses and replays.
4. **Library round-trip** — store → list → load → export → reparse
   equals, in a temp DB.
5. **Chess960 round-trip** — a random 960 start survives its `[FEN]`
   serialization and is detected as 960.
6. **Clock + tutor smoke checks** (pure logic).
7. **Stockfish** returns a best move + evaluation (skipped if no
   binary is installed).

The test suite (137 tests + the corpus check, both feature configs)
runs in CI on every push.

## Module layout

| file | role |
|---|---|
| `src/pgn.rs` | PGN tokenizer/parser (tags, movetext, comments, variations, NAGs) |
| `src/board.rs` | position tree over shakmaty: replay, navigation, free play, undo/redo |
| `src/engine.rs` | dependency-free UCI client (reader thread + state machine) |
| `src/library.rs` | SQLite container over PGN + the trainer's `lines` schedule |
| `src/tutor.rs` | tutor session logic (pure, no UI) |
| `src/clock.rs` | chess clock (pure) |
| `src/sound.rs` | optional cue sounds |
| `src/app.rs` | egui UI: board painting, panels, input, tutor wiring |
| `src/main.rs` | window bootstrap + `--selftest` |
| `examples/*.pgn` | test fixtures (Opera game; synthetic 2-game file) |
| `tests/corpus.rs` | CPW perft corpus cross-check |
| `docs/library-design.md` | the library's design record |

## Trade-offs

- **UI: egui (immediate mode).** Fastest path to a working, fully
  interactive board with painter-level control (arrows, dots, eval bar,
  tints) and no web toolchain. Tauri/Leptos would give a more
  "web-polished" UI at the cost of a lot more scaffolding; for an
  analysis tool the immediate-mode approach is a better effort/risk
  ratio.
- **PGN parser: self-contained.** `pgn-reader`/`rschess` were rejected:
  the former is experimental with an awkward API surface for error
  reporting, the latter pulls in a heavier dependency graph. The
  tokenizer covers everything the spec asks for and yields precise,
  position-aware error messages during replay. SAN legality is *not*
  reimplemented — shakmaty does all of it.
- **Engine: own UCI wrapper instead of the `stockfish` crate.** The
  crate is async (tokio); mixing a tokio runtime with eframe's
  single-threaded GUI loop adds complexity for no gain. The wrapper
  here uses a reader thread plus a small `stop → isready → readyok →
  position/go` state machine, so evaluations always belong to the
  position last requested.
- **Pieces: a license-free piece-set library** (livius — Martin Sedlák;
  rhosgfx — RhosGFX; arifantasy — ari; all CC0 / public domain, plus
  sahne — BarioIsCoding, MIT-0 under the user's explicit exception to
  the CC0-only rule; attribution in `assets/pieces/`) with a
  Unicode-glyph fallback (system font with U+2654–265F coverage, then
  letter pieces) — egui's bundled font has no chess coverage.
- **Library: SQLite container over PGN, not a database of moves.**
  Every game round-trips byte-faithfully, so nothing imported is ever
  lossy and the file stays diffable/exportable. The trainer's schedule
  is the only derived state (additive v3 `lines` table).
- **Variation semantics follow the PGN standard**: a `(...)` group
  after move M is an alternative to M and branches from the position
  *before* M (Berlin Defense: `3.Bb5 a6 (3...Nf6) 4.Ba4`).

## License

MIT — see [LICENSE](LICENSE). The bundled piece images (the livius,
rhosgfx and arifantasy sets) are CC0 / public domain; the sahne set is
MIT-0 (the user's explicit exception to the CC0-only rule); attribution
in `assets/pieces/`.