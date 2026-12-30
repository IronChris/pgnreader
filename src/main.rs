// Some public API surface (accessors, tree fields, engine helpers) is not
// exercised by the binary itself but is part of the module API / tests.
#![allow(dead_code)]

mod app;
mod board;
mod clock;
mod engine;
mod library;
mod pgn;
mod serializer;
mod si5;
mod si5_import;
mod si5_writer;
mod sound;
mod tree;
mod tutor;

use eframe::egui;

fn main() -> eframe::Result<()> {
    env_logger::init();
    let args: Vec<String> = std::env::args().skip(1).collect();

    // Headless self-test: perft + PGN replay + (optional) engine check.
    if args.iter().any(|a| a == "--selftest") {
        return selftest();
    }

    // Headless SI5 import (the Phase 2 streaming driver): PGN file ->
    // three-file SI5 database at an explicit stem. Resumable (the
    // <stem>.si5import sidecar) + dedup by content hash. No config is
    // read or written (the stem is the argument) — the isolated
    // discipline.
    //   --import-si5 <pgn> <stem>
    if let Some(pos) = args.iter().position(|a| a == "--import-si5") {
        let pgn = args.get(pos + 1).cloned();
        let stem = args.get(pos + 2).cloned();
        match (pgn, stem) {
            (Some(pgn), Some(stem)) => {
                import_si5_job(std::path::Path::new(&pgn), &stem);
                return Ok(());
            }
            _ => {
                eprintln!("usage: --import-si5 <pgn> <stem>");
                std::process::exit(2);
            }
        }
    }

    // Headless perf harness (the MEGA-scale import measurement): the fast
    // import + the indexing job over a PGN file into an explicit DB path.
    //   --perf-import <pgn> <db>
    // No config is touched (the DB path is the argument) — the isolated
    // discipline the perf work requires.
    if let Some(pos) = args.iter().position(|a| a == "--perf-import") {
        let pgn = args.get(pos + 1).cloned();
        let db = args.get(pos + 2).cloned();
        match (pgn, db) {
            (Some(pgn), Some(db)) => {
                perf_import(std::path::Path::new(&pgn), std::path::Path::new(&db));
                return Ok(());
            }
            _ => {
                eprintln!("usage: --perf-import <pgn> <db>");
                std::process::exit(2);
            }
        }
    }

    // Headless index job (the user-signed-off overnight run, 2026-12-30):
    // runs the SAME job the "📊 Index library" window runs (headers first,
    // then positions) over an EXPLICIT DB path with printed progress.
    //   --index-library <db>
    // This is the one sanctioned way to run the job on the user's real
    // library from outside the app (their explicit word for this run);
    // no script or test may ever do it.
    if let Some(pos) = args.iter().position(|a| a == "--index-library") {
        let db = args.get(pos + 1).cloned();
        match db {
            Some(db) => {
                index_library_job(std::path::Path::new(&db));
                return Ok(());
            }
            None => {
                eprintln!("usage: --index-library <db>");
                std::process::exit(2);
            }
        }
    }

    // Headless move-tree builder (the library-wide move tree, user-signed-off
    // 2026-12-30): runs the SAME job the "📦 Build move tree" window runs
    // over an EXPLICIT DB path with printed progress. Durable + resumable:
    // a restart picks up where it stopped (the resume marker skips what is
    // already folded). No config is read or written (the DB path is the
    // argument) — the isolated discipline.
    if let Some(pos) = args.iter().position(|a| a == "--build-move-tree") {
        let db = args.get(pos + 1).cloned();
        let pgn = args.get(pos + 2).cloned();
        match db {
            Some(db) => {
                if let Some(pgn) = pgn {
                    // Optional PGN argument: import it into the DB first
                    // (the headless end-to-end path — import + build).
                    import_pgn_for_tree(std::path::Path::new(&db), std::path::Path::new(&pgn));
                }
                build_move_tree_job(std::path::Path::new(&db));
                return Ok(());
            }
            None => {
                eprintln!("usage: --build-move-tree <db> [pgn]");
                std::process::exit(2);
            }
        }
    }

    // The window caption carries the crate version AND the short commit sha
    // of the build (baked in at compile time by build.rs), so it is always
    // clear WHICH build is running — a stale-binary hang report is a real
    // support scenario (2026-12-28: the user played against an old build).
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1100.0, 720.0])
            .with_min_inner_size([800.0, 500.0])
            .with_title(app_title()),
        ..Default::default()
    };

    eframe::run_native(
        "pgnreader",
        options,
        Box::new(move |cc| Ok(Box::new(app::App::new(cc, args.clone())))),
    )
}

/// The window caption: "PGN Reader — Analysis Board (v0.1.0 abc1234)".
/// The sha comes from build.rs (`PGNREADER_GIT_SHA` at compile time);
/// "dev" when the build has no git metadata (e.g. a source tarball).
fn app_title() -> String {
    let sha = option_env!("PGNREADER_GIT_SHA").unwrap_or("dev");
    format!(
        "PGN Reader — Analysis Board (v{} {})",
        env!("CARGO_PKG_VERSION"),
        sha
    )
}

/// The headless index job (`--index-library <db>`) — the user-signed-off
/// overnight run on the real library (2026-12-30).
///
/// Runs the SAME two phases the app's "📊 Index library" worker runs —
/// HEADERS FIRST (the FTS rebuild, seconds–minutes), then the positions
/// (the board replay, hours–days at MEGA scale) — with printed progress
/// every window. Durable and resumable: a restart picks up where it
/// stopped (the work lists skip what is already indexed). The DB path is
/// the argument; no config is read or written.
fn index_library_job(db: &std::path::Path) {
    println!("== pgnreader index-library ==");
    println!("db: {}", db.display());
    let t0 = std::time::Instant::now();
    let mut lib = library::Library::open_at(db).expect("open library");
    let total = lib.game_count().expect("count");
    println!("{total} games in the library.");

    // Phase 1 — the FTS5 header index (headers-first: live in minutes).
    println!("PHASE 1: rebuilding the header (FTS) index …");
    lib.fts_rebuild_all().expect("fts rebuild");
    lib.mark_headers_indexed_pub().expect("headers marker");
    println!(
        "PHASE 1 DONE in {:.1}s — word-search is LIVE now.",
        t0.elapsed().as_secs_f64()
    );

    // Phase 2 — the position index (the heavy replay; resumable).
    let t1 = std::time::Instant::now();
    println!("PHASE 2: position index (board replay) — progress every 5k games …");
    let mut done = 0usize;
    let mut after = 0i64;
    loop {
        let ids = lib.unindexed_ids_after(after, 500).expect("work list");
        if ids.is_empty() {
            break;
        }
        after = *ids.last().expect("non-empty");
        for id in &ids {
            let p = lib.pgn_of(*id).expect("pgn").unwrap_or_default();
            if !p.is_empty() && !lib.has_positions_for(*id).expect("check") {
                lib.index_positions_for(*id, &p).expect("index positions");
            }
            done += 1;
        }
        if done % 5000 < 500 {
            let elapsed = t1.elapsed().as_secs_f64();
            let rate = done as f64 / elapsed.max(1e-9);
            println!(
                "  {done}/{total} games ({rate:.0}/s, {:.0}s elapsed)",
                elapsed
            );
        }
    }
    println!(
        "PHASE 2 DONE: {done} games in {:.0}s.",
        t1.elapsed().as_secs_f64()
    );

    // The job is complete: clear the marker — the position search goes live.
    lib.finish_deferred().expect("finish");
    println!("INDEX COMPLETE — position search and header search are both live.");
}

/// Import one PGN file into the DB before the headless tree build
/// (`--build-move-tree <db> <pgn>` — the end-to-end path). Dedup makes a
/// re-run a counted no-op, exactly like the app's import.
fn import_pgn_for_tree(db: &std::path::Path, pgn: &std::path::Path) {
    let (imported, skipped, _latin1) = library::Library::open_at(db)
        .expect("open library")
        .import_file(pgn)
        .expect("import");
    println!("IMPORT: {imported} game(s) added, {skipped} duplicate(s) skipped.");
}

/// The headless move-tree builder (`--build-move-tree <db>`) — the
/// library-wide move tree (user-signed-off 2026-12-30, "a tree of all
/// games, like lichess has").
///
/// Runs the SAME job the app's "📦 Build move tree" worker runs: fold
/// every game's MAINLINE into the v7 `move_tree` edges table in windows,
/// with printed progress. Durable and resumable (the resume marker skips
/// what is already folded — a restart picks up where it stopped). The DB
/// path is the argument; no config is read or written.
fn build_move_tree_job(db: &std::path::Path) {
    println!("== pgnreader build-move-tree ==");
    println!("db: {}", db.display());
    let t0 = std::time::Instant::now();
    let mut lib = library::Library::open_at(db).expect("open library");
    let (done0, total) = lib.tree_progress().expect("tree progress");
    println!("{total} games in the library, {done0} already folded into the tree.");
    if done0 >= total && total > 0 {
        println!("The tree is complete — nothing to do (delete the move_tree rows to rebuild).");
        return;
    }
    let mut done = 0usize;
    loop {
        let ids = lib.tree_games_after(0, 500).expect("work list");
        if ids.is_empty() {
            break;
        }
        let folded = lib.tree_fold_window(&ids).expect("fold window");
        done += folded;
        let elapsed = t0.elapsed().as_secs_f64();
        let rate = done as f64 / elapsed.max(1e-9);
        println!(
            "  {}/{total} games ({rate:.0}/s, {elapsed:.0}s elapsed)",
            done0 + done
        );
    }
    println!(
        "TREE COMPLETE: {done} games folded in {:.0}s.",
        t0.elapsed().as_secs_f64()
    );
    // Verification: the root answers.
    let root = lib.tree_children(0).expect("root");
    println!("VERIFY: root has {} first move(s)", root.len());
    for edge in root.iter().take(5) {
        println!("  {} — {} games", edge.san, edge.games);
    }
}

/// The headless perf harness (`--perf-import <pgn> <db>`).
///
/// The FAST import + the indexing job (the same two phases the app's
/// worker runs) over a PGN file, with timings and a verification that the
/// built indexes answer. The DB path is the argument — no config is read
/// or written (the isolated discipline the MEGA-scale perf work requires).
/// The headless SI5 import job (--import-si5): the Phase 2 streaming
/// driver over an explicit stem, with printed progress at batch
/// boundaries. No config is touched (the stem is the argument).
fn import_si5_job(pgn: &std::path::Path, stem: &str) {
    println!("== pgnreader --import-si5 ==");
    println!("file: {}", pgn.display());
    println!("stem: {stem}");
    let (tx, rx) = std::sync::mpsc::channel();
    // The progress printer on a thread (the driver sends at batch
    // boundaries; the main thread runs the import).
    let handle = std::thread::spawn(move || {
        let mut last = 0usize;
        while let Ok((processed, seen)) = rx.recv() {
            if processed != last {
                println!("  ... {processed} stored / {seen} seen");
                last = processed;
            }
        }
    });
    let t0 = std::time::Instant::now();
    let tx_for_import = Some(tx);
    let result = si5_import::import_pgn_to_si5(pgn, stem, tx_for_import);
    let _ = handle.join();
    match result {
        Ok(stats) => {
            let secs = t0.elapsed().as_secs_f64();
            println!(
                "IMPORT: {} stored, {} dup-skipped, {} unparsed, {} corrupt-skipped, \
         resumed from {} (latin1={}), {:.1}s => {:.0} games/s",
                stats.imported,
                stats.skipped_dup,
                stats.skipped_unparsed,
                stats.skipped_corrupt,
                stats.resumed_from,
                stats.latin1,
                secs,
                stats.imported as f64 / secs.max(1e-9)
            );
        }
        Err(e) => {
            eprintln!("IMPORT FAILED: {e}");
            std::process::exit(1);
        }
    }
}

fn perf_import(pgn: &std::path::Path, db: &std::path::Path) {
    let _ = std::fs::remove_file(db);
    println!("== pgnreader perf-import ==");
    println!("file: {}", pgn.display());
    let t0 = std::time::Instant::now();
    let (imported, skipped, latin1) = library::Library::open_at(db)
        .expect("open library")
        .import_file(pgn)
        .expect("import");
    let import_secs = t0.elapsed().as_secs_f64();
    println!(
        "IMPORT: {imported} games, {skipped} skipped, latin1={latin1}, \
         {import_secs:.1}s => {:.0} games/s",
        imported as f64 / import_secs
    );

    // The indexing job — the same two phases `App::index_library_worker`
    // runs (position replay in windows, then the FTS rebuild).
    let t1 = std::time::Instant::now();
    let mut lib = library::Library::open_at(db).expect("reopen");
    let mut done = 0usize;
    let mut after = 0i64;
    loop {
        let ids = lib.unindexed_ids_after(after, 500).expect("work list");
        if ids.is_empty() {
            break;
        }
        after = *ids.last().expect("non-empty");
        for id in &ids {
            let p = lib.pgn_of(*id).expect("pgn").unwrap_or_default();
            if !p.is_empty() && !lib.has_positions_for(*id).expect("check") {
                lib.index_positions_for(*id, &p).expect("index positions");
            }
            done += 1;
        }
    }
    let pos_secs = t1.elapsed().as_secs_f64();
    println!("POSITIONS: {done} games replayed in {pos_secs:.1}s");
    let t2 = std::time::Instant::now();
    lib.fts_rebuild_all().expect("fts rebuild");
    lib.finish_deferred().expect("finish");
    let fts_secs = t2.elapsed().as_secs_f64();
    println!("FTS: {fts_secs:.1}s");

    // Verification: the built indexes answer.
    let start = "rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1";
    let hits = lib.find_by_position(start).expect("position query");
    println!("VERIFY: position search (start FEN) -> {} hits", hits.len());
    let q = lib
        .list(&library::GameFilter {
            text: Some("carlsen".to_string()),
            ..Default::default()
        })
        .expect("fts query");
    println!("VERIFY: fts query 'carlsen' -> {} hits", q.len());
    println!("TOTAL: {} games", lib.game_count().expect("count"));
    let _ = std::fs::remove_file(db);
}

/// Runs the acceptance checks without opening a window:
///   1. perft(1..=4) on the start position = 20 / 400 / 8902 / 194728
///   2. the Opera game PGN replays to checkmate on move 33
///   3. multi-game PGN with comments/variations parses
///   4. Stockfish (if installed) returns a best move + eval for the start position
fn selftest() -> eframe::Result<()> {
    use shakmaty::{Chess, Position};

    println!("== pgnreader selftest ==");

    // 1. perft
    // Cross-validated against python-chess (depth 4) and the CPW corpus.
    let pos = Chess::default();
    let expected = [20, 400, 8_902, 197_281];
    for (depth, want) in expected.into_iter().enumerate() {
        let d = depth as u32 + 1;
        let got = shakmaty::perft(&pos, d);
        println!("perft({}) = {} (want {})", d, got, want);
        assert_eq!(got, want, "perft mismatch at depth {}", d);
    }

    // 2. opera game replay + FEN-SYNC at every ply (user ask, 2026-12-29):
    //    the position the engine is asked about must survive its own FEN
    //    round-trip — a mismatch fails the selftest LOUDLY with the FEN.
    let games = pgn::parse(include_str!("../examples/opera_game.pgn")).expect("parse opera");
    let mut b = board::BoardState::from_game(&games[0]).expect("replay opera");
    // Games open at the start; step to the end for the replay check.
    let mut ply = 0;
    while !b.at_end() {
        assert!(
            b.fen_sync_ok(),
            "selftest: FEN desync at opera ply {ply}: {}",
            b.fen()
        );
        b.forward();
        ply += 1;
    }
    println!(
        "opera game: {} plies, checkmate={}, fen-sync ok, fen={}",
        b.current().ply,
        b.position().is_checkmate(),
        b.fen()
    );
    assert_eq!(b.current().ply, 33);
    assert!(b.position().is_checkmate());

    // 3. multi-game file
    let games = pgn::parse(include_str!("../examples/test_games.pgn")).expect("parse multi");
    println!("multi-game file: {} games", games.len());
    assert_eq!(games.len(), 2);
    for g in &games {
        board::BoardState::from_game(g).expect("replay test game");
    }

    // 4. library round-trip (phase 1 of the game library, docs/library-design.md):
    //    store -> list -> load -> export -> reparse-equals, in a temp DB that
    //    is removed afterwards (the real library is never touched).
    {
        let path =
            std::env::temp_dir().join(format!("pgnreader-selftest-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let mut lib = library::Library::open_at(&path).expect("selftest: open library");
        let games = pgn::parse(include_str!("../examples/opera_game.pgn")).expect("parse opera");
        let id = lib
            .store_game(include_str!("../examples/opera_game.pgn"), "import")
            .expect("selftest: store");
        assert_eq!(lib.count().unwrap(), 1);
        let rows = lib
            .list(&library::GameFilter::default())
            .expect("selftest: list");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, id);
        let loaded = lib.load_game(id).expect("selftest: load");
        assert_eq!(loaded.movetext.len(), games[0].movetext.len());
        let exported = lib.export_pgn(id).expect("selftest: export");
        let reparsed = pgn::parse(&exported).expect("selftest: reparse export");
        assert_eq!(reparsed.len(), 1);
        assert_eq!(
            reparsed[0].movetext, games[0].movetext,
            "round-trip is faithful"
        );
        std::fs::remove_file(&path).ok();
        println!("library: round-trip ok (store/list/load/export/reparse)");
    }

    // 5. chess960 round-trip (night session 2026-12-28, task T4): a random
    //    960 start replays through a tagged [FEN] game (the same path the
    //    "Chess960" play-game entry point uses) — the position survives the
    //    FEN round-trip and the game is detected as 960.
    {
        let mut rng: u32 = 0x5EED_1234; // deterministic — the selftest must not vary
        let start = board::random_chess960_chess(&mut || {
            rng ^= rng << 13;
            rng ^= rng >> 17;
            rng ^= rng << 5;
            (rng >> 24) as u8
        });
        let fen =
            shakmaty::fen::Fen::from_position(&start, shakmaty::EnPassantMode::Always).to_string();
        let game = pgn::parse(&format!(
            "[Event \"selftest 960\"][Variant \"Chess960\"][FEN \"{}\"]\n\n*\n",
            fen
        ))
        .expect("selftest: parse 960 fixture")
        .remove(0);
        assert!(game.is_chess960(), "selftest: 960 tag detected");
        let b = board::BoardState::from_game(&game).expect("selftest: 960 replay");
        assert_eq!(
            b.fen(),
            fen,
            "selftest: the 960 position survives the FEN round-trip"
        );
        println!("chess960: round-trip ok ({})", fen);
    }

    // 6. clock + tutor smoke checks (night session 2026-12-28, task T4):
    //    pure-logic sanity of the two newest modules, no engine/egui.
    {
        let mut c = clock::ClockState::new(300.0, 0.0);
        c.tick(shakmaty::Color::White, 5.0);
        assert_eq!(c.white, 295.0);
        assert_eq!(c.format(shakmaty::Color::White), "4:55");
        c.tick(shakmaty::Color::White, 1000.0);
        assert!(c.flagged(shakmaty::Color::White), "selftest: flag fall");
        let mut t = tutor::TutorSession::new("selftest", vec!["e4".into(), "e5".into()]);
        assert_eq!(t.submit("e4"), tutor::Outcome::Correct);
        assert_eq!(t.submit("d5"), tutor::Outcome::Wrong);
        t.reveal();
        assert!(t.is_complete());
        assert_eq!(t.score(), (1, 2));
        println!("clock + tutor: smoke ok");
    }

    // 7. engine (optional)
    match engine::Engine::find_binary() {
        None => println!("engine: no stockfish binary found, skipping"),
        Some(binary) => {
            println!("engine: using {}", binary);
            let e = engine::Engine::start(&binary).expect("start engine");
            let fen = "rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1";
            e.analyze(fen, 12, 1);
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
            loop {
                let snap = e.snapshot();
                if snap.bestmove.is_some() && snap.depth >= 8 {
                    println!(
                        "engine: bestmove={} score={} depth={}",
                        snap.bestmove.as_deref().unwrap_or("?"),
                        snap.score_text().unwrap_or_else(|| "?".into()),
                        snap.depth
                    );
                    break;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "engine timed out: {:?}",
                    snap
                );
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
    }

    println!("== all selftests passed ==");
    Ok(())
}
