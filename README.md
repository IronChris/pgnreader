# pgnreader — chess PGN reader & analysis board (Rust)

A desktop chess PGN reader and lichess-style analysis board, written in Rust
with [shakmaty](https://docs.rs/shakmaty) for chess logic and
[egui/eframe](https://github.com/emilk/egui) for the UI.

![layout](#) *board + eval bar in the center, game info / move list / engine /
PGN paste on the right, toolbar on top, live FEN in the status bar.*

## Features

- **PGN loading** — multi-game files, tag pairs, SAN movetext, `{...}` and
  `;...` comments (nested braces supported), NAGs (`$n`), variations
  `(...)`, glued move numbers (`12.e4`), annotation glyphs (`Nf3!?`),
  `[FEN ...]` start positions. Load via the Open dialog (`O`), by dropping a
  file on the window, by passing a path as CLI argument, or by pasting PGN.
- **Replay & navigation** — every game is replayed ply-by-ply into a position
  tree; step with ◀ ▶ / arrow keys, jump to start/end (Home/End), or click any
  move in the move list. Current FEN, side to move, check/checkmate/stalemate
  are shown live.
- **Analysis board** — click a piece to see its legal destinations (dots /
  capture rings), click a target to play. Off-mainline moves create branches
  (lichess-style); replaying a known move reuses the existing branch instead
  of duplicating it. Undo/redo (`Z`/`Y`), flip (`F`), reset to the loaded
  start position.
- **Engine integration** — toggle the engine (`E`): a bundled UCI client talks
  to Stockfish, shows eval (centipawns or mate, White's perspective), best
  move + PV, draws the best-move arrow on the board, and renders a live eval
  bar. Binary auto-discovery (`$PGNREADER_ENGINE`, `PATH`, Homebrew paths).
- **Game list panel** — searchable, resizable (drag the border), with a
  filter box; clicking jumps to a game, and `[` / `]` navigation auto-scrolls
  the current game into view. Panel width and visibility persist between
  sessions (`~/Library/Application Support/pgnreader/config` on macOS,
  `~/.config/pgnreader/config` on Linux).
- **Game metadata** — White, Black, Result, Event, Site, Date, Round, ECO,
  Elos; multi-game navigation with `[` / `]`.

## Build & run

Requires a recent stable Rust toolchain (developed on 1.101).

```sh
cargo run --release                          # empty window
cargo run --release -- examples/opera_game.pgn   # load a game at startup
cargo run -- --selftest                      # headless acceptance checks
cargo test                                   # unit + integration tests
```

Stockfish (optional, for the engine panel): `brew install stockfish`, or set
`PGNREADER_ENGINE=/path/to/stockfish`.

## Acceptance checks

`cargo run -- --selftest` verifies:

1. **perft** on the start position: 20 / 400 / 8 902 / 197 281 (depths 1–4).
   The depth-4 value is cross-validated against python-chess and the CPW
   corpus positions in `tests/corpus.rs` (all five standard positions match
   shakmaty exactly).
2. **Opera game** (Morphy, 1858) replays to checkmate on move 33 (`Rd8#`).
3. **Multi-game file** with comments and variations parses and replays.
4. **Stockfish** returns a best move + evaluation for the start position
   (skipped if no binary is installed).

## Module layout

| file | role |
|---|---|
| `src/pgn.rs` | PGN tokenizer/parser (tags, movetext, comments, variations, NAGs) |
| `src/board.rs` | position tree over shakmaty: replay, navigation, free play, undo/redo |
| `src/engine.rs` | dependency-free UCI client (reader thread + state machine) |
| `src/app.rs` | egui UI: board painting, panels, input handling |
| `src/main.rs` | window bootstrap + `--selftest` |
| `examples/*.pgn` | test fixtures (Opera game; synthetic 2-game file) |
| `tests/corpus.rs` | CPW perft corpus cross-check |

## Trade-offs

- **UI: egui (immediate mode).** Fastest path to a working, fully interactive
  board with painter-level control (arrows, dots, eval bar) and no web
  toolchain. Tauri/Leptos would give a more "web-polished" UI at the cost of
  a lot more scaffolding; for an analysis tool the immediate-mode approach is
  a better effort/risk ratio.
- **PGN parser: self-contained.** `pgn-reader`/`rschess` were rejected: the
  former is experimental with a awkward API surface for error reporting, the
  latter pulls in a heavier dependency graph. The ~250-line tokenizer covers
  everything the spec asks for (multi-game, tags, comments incl. nesting,
  variations, NAGs, glued move numbers) and yields precise, position-aware
  error messages during replay. SAN legality itself is *not* reimplemented —
  shakmaty does all of it.
- **Engine: own UCI wrapper instead of the `stockfish` crate.** The crate is
  async (tokio); mixing a tokio runtime with eframe's single-threaded GUI
  loop adds complexity for no gain. The ~200-line wrapper here uses a reader
  thread plus a small `stop → isready → readyok → position/go` state machine,
  which guarantees evaluations always belong to the position last requested
  (no stale-search bleed-through).
- **Pieces are Unicode glyphs** (♟♞♝♜♛♚). egui's bundled Ubuntu font has no
  chess coverage, so the app loads a system font with U+2654–265F support at
  startup (Apple Symbols / Menlo / Arial Unicode on macOS, DejaVu/FreeSans on
  Linux) and falls back to letter pieces (K/Q/R/B/N/P) where none exists.
- **Promotions auto-queen.** A promotion piece picker is a natural next step.
- **Variations are stored but only the active path is listed.** The tree
  supports branches (free play keeps them); showing variation columns in the
  move list is future work. Variation *semantics* follow the PGN standard: a
  `(...)` group after move M is an alternative to M and branches from the
  position *before* M (Berlin Defense: `3.Bb5 a6 (3...Nf6) 4.Ba4`).
