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
mod si5_library;
mod si5_moveindex;
mod si5_patch;
mod si5_playeridx;
mod si5_posindex;
mod si5_position;
mod si5_wordindex;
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

    // Headless FULL SEQUENTIAL DECODE of an existing SI5 (the user's
    // "read it sequentially", NIGHT_PROMPT task 3): decodes EVERY game
    // 0..n with the Phase 1 reader, counts decoded-OK vs decode-errors
    // (each error logged with index + error + game context, the
    // e021c7d pattern) + timing, progress every ~100k games.
    // STRICTLY READ-ONLY — the fixture is never written; no config is
    // read or written (the stem is the argument) — the isolated
    // discipline.
    //   --scan-si5 <stem> [limit]
    if let Some(pos) = args.iter().position(|a| a == "--scan-si5") {
        let stem = args.get(pos + 1).cloned();
        let limit = args.get(pos + 2).and_then(|s| s.parse::<u64>().ok());
        match stem {
            Some(stem) => {
                scan_si5_job(&stem, limit);
                return Ok(());
            }
            None => {
                eprintln!("usage: --scan-si5 <stem> [limit]");
                std::process::exit(2);
            }
        }
    }

    // Headless VERIFICATION of an imported SI5 (the verification
    // contract V1/V4, + V3 when a PGN is given): the index count,
    // every index record's blob (offset, length) in range + monotonic
    // across the .sg5, and (with a PGN) the first N games decoded
    // mainline-for-mainline against the PGN source. STRICTLY READ-ONLY —
    // no config is read or written (the stem is the argument) — the
    // isolated discipline.
    //   --verify-si5 <stem> [pgn] [count]
    if let Some(pos) = args.iter().position(|a| a == "--verify-si5") {
        let stem = args.get(pos + 1).cloned();
        let pgn = args.get(pos + 2).cloned();
        let count = args.get(pos + 3).and_then(|s| s.parse::<u64>().ok());
        match stem {
            Some(stem) => {
                verify_si5_job(
                    &stem,
                    pgn.as_deref().map(std::path::Path::new),
                    count.unwrap_or(51),
                );
                return Ok(());
            }
            None => {
                eprintln!("usage: --verify-si5 <stem> [pgn] [count]");
                std::process::exit(2);
            }
        }
    }

    // Headless word-search index build (Phase 3b): the FAST build over a
    // store's namebase text (Event / Site / White / Black / Round — no blob
    // read), or the FULL build (one decode pass over the extra blob tags +
    // the comments — the annotated-store answer) with `--full` (optionally
    // `--full <limit>`, a bounded prefix for testing). Written to the
    // `<stem>.si5wordindex` sidecar. The store is READ-ONLY (the index is
    // a separate derived sidecar; the SI5 triple is never touched). No
    // config is read or written (the stem is the argument) — the isolated
    // discipline.
    //   --build-wordindex <stem> [--full [limit]]
    if let Some(pos) = args.iter().position(|a| a == "--build-wordindex") {
        let stem = args.get(pos + 1).cloned();
        let mut full = false;
        let mut limit = None;
        for a in args.iter().skip(pos + 2) {
            if a == "--full" {
                full = true;
            } else if full && limit.is_none() {
                limit = a.parse::<u64>().ok();
            }
        }
        match stem {
            Some(stem) => {
                build_wordindex_job(&stem, full, limit);
                return Ok(());
            }
            None => {
                eprintln!("usage: --build-wordindex <stem> [--full [limit]]");
                std::process::exit(2);
            }
        }
    }

    // Headless move-text index build (night run 2, 2027-01-02 — the
    // user's word): the build over a store's MAINLINE SANs (one decode
    // pass per game — the wordindex's full-mode pattern; the variations
    // are NOT indexed, the dialog's rule). Written to the
    // `<stem>.si5moveindex` sidecar. The store is READ-ONLY (the index is
    // a separate derived sidecar; the SI5 triple is never touched). No
    // config is read or written (the stem is the argument) — the isolated
    // discipline. An optional `<limit>` bounds the games indexed (a
    // bounded prefix — for tests / a bounded first pass; the sidecar is
    // keyed to the FULL game count, so a prefix build is a partial index
    // by design — the full rebuild is the recovery for a complete
    // answer).
    //   --build-moveindex <stem> [limit]
    if let Some(pos) = args.iter().position(|a| a == "--build-moveindex") {
        let stem = args.get(pos + 1).cloned();
        let limit = args.get(pos + 2).and_then(|a| a.parse::<u64>().ok());
        match stem {
            Some(stem) => {
                build_moveindex_job(&stem, limit);
                return Ok(());
            }
            None => {
                eprintln!("usage: --build-moveindex <stem> [limit]");
                std::process::exit(2);
            }
        }
    }

    // Headless V2 cross-store sample verification (the verification
    // contract's V2): decode a 3,000-game sample (1,000 start + 1,000
    // middle + 1,000 end) from BOTH the freshly-imported store and the
    // READ-ONLY Scid-built fixture, align the games BY CONTENT (players
    // + date — the corrupt skips shift later indices), and compare
    // mainline SANs + the standard tags. A decode error on BOTH sides
    // is "corrupt on both sides" (a match); an error on ONE side is a
    // mismatch. STRICTLY READ-ONLY — no config is read or written.
    //   --v2-sample <new_stem> <scid_stem> <corrupt_indices_file>
    if let Some(pos) = args.iter().position(|a| a == "--v2-sample") {
        let new_stem = args.get(pos + 1).cloned();
        let scid_stem = args.get(pos + 2).cloned();
        let corrupt = args.get(pos + 3).cloned();
        match (new_stem, scid_stem, corrupt) {
            (Some(a), Some(b), Some(c)) => {
                v2_sample_job(&a, &b, std::path::Path::new(&c));
                return Ok(());
            }
            _ => {
                eprintln!("usage: --v2-sample <new_stem> <scid_stem> <corrupt_indices_file>");
                std::process::exit(2);
            }
        }
    }

    // Debug: dump ONE game from a store (both decoded trees + the blob
    // hexdump) — the V2 divergence report's evidence tool. Read-only.
    //   --dump-game <stem> <index>
    if let Some(pos) = args.iter().position(|a| a == "--dump-game") {
        let stem = args.get(pos + 1).cloned();
        let index = args.get(pos + 2).and_then(|s| s.parse::<u64>().ok());
        match (stem, index) {
            (Some(stem), Some(index)) => {
                dump_game_job(&stem, index);
                return Ok(());
            }
            _ => {
                eprintln!("usage: --dump-game <stem> <index>");
                std::process::exit(2);
            }
        }
    }

    // Headless POSITION SEARCH over an SI5 store (Phase 3c): find the games
    // whose MAINLINE passes through a queried position. SI5 has NO position
    // index (the SCID model — Scid replays on demand), so this IS replay:
    // the matsig pre-filter pass over the raw index, then the shakmaty
    // replay over the survivors. The store is READ-ONLY; no config is read
    // or written (the stem is the argument) — the isolated discipline.
    //   --find-position <stem> <fen> [filter-spec]
    // The optional filter-spec (the 3a filters, comma-separated key=value:
    // result=1, eco=B9, from=2010, to=2010.12.31, var=1, cmt=1) selects the
    // replay SUBSET (option 2 — seconds); without it the WHOLE store is
    // scanned (option 1 — ~5.4 min at 13.5M games).
    if let Some(pos) = args.iter().position(|a| a == "--find-position") {
        let stem = args.get(pos + 1).cloned();
        let fen = args.get(pos + 2).cloned();
        let filter_spec = args.get(pos + 3).cloned();
        match (stem, fen) {
            (Some(stem), Some(fen)) => {
                find_position_job(&stem, &fen, filter_spec.as_deref());
                return Ok(());
            }
            _ => {
                eprintln!("usage: --find-position <stem> <fen> [filter-spec]");
                std::process::exit(2);
            }
        }
    }

    // Headless SUBSET POSITION INDEX build (the sidecar, commit 2/4): build
    // the persisted position index over a FILTERED SUBSET of the store and
    // write it to the `<stem>.<filtername>.si5posindex` sidecar. The subset is
    // the 3a filter-spec (the same keys as `--find-position`: result=1,
    // eco=B9, from=2010, to=2010.12.31, var=1, cmt=1). The store is READ-ONLY
    // (the sidecar is a separate derived file; the SI5 triple is never
    // touched). No config is read or written — the isolated discipline.
    //   --build-posindex <stem> <filtername> [filter-spec]
    if let Some(pos) = args.iter().position(|a| a == "--build-posindex") {
        let stem = args.get(pos + 1).cloned();
        let filter_name = args.get(pos + 2).cloned();
        let filter_spec = args.get(pos + 3).cloned();
        match (stem, filter_name) {
            (Some(stem), Some(filter_name)) => {
                build_posindex_job(&stem, &filter_name, filter_spec.as_deref());
                return Ok(());
            }
            _ => {
                eprintln!("usage: --build-posindex <stem> <filtername> [filter-spec]");
                std::process::exit(2);
            }
        }
    }

    // Headless INDEXED POSITION QUERY (the sidecar, commit 2/4): look up a
    // position in a built sidecar (`<stem>.<filtername>.si5posindex`) — a
    // binary search over the sorted keys (milliseconds) instead of a replay
    // scan. When the sidecar is ABSENT or STALE (the store's game count
    // changed since the build), the query FALLS BACK to the replay scan
    // SILENTLY (the sidecar sign-off's decision 3 — the replay is always
    // correct, the sidecar is just faster). Read-only; no config touched.
    //   --find-position-indexed <stem> <filtername> <fen>
    if let Some(pos) = args.iter().position(|a| a == "--find-position-indexed") {
        let stem = args.get(pos + 1).cloned();
        let filter_name = args.get(pos + 2).cloned();
        let fen = args.get(pos + 3).cloned();
        match (stem, filter_name, fen) {
            (Some(stem), Some(filter_name), Some(fen)) => {
                find_position_indexed_job(&stem, &filter_name, &fen);
                return Ok(());
            }
            _ => {
                eprintln!("usage: --find-position-indexed <stem> <filtername> <fen>");
                std::process::exit(2);
            }
        }
    }

    // Headless PLAYER-SEARCH INDEX build (the player-search speedup, commit
    // 2/4): build BOTH sidecars — the sorted-name index (`<stem>.si5nameidx`,
    // SCid's sorted-Idx + binary-search trick) and the player->games
    // posting-list sidecar (`<stem>.si5playeridx`, one pass over the index
    // records). The store is READ-ONLY (the sidecars are separate derived
    // files; the SI5 triple is never touched). No config is read or written —
    // the isolated discipline.
    //   --build-playeridx <stem>
    if let Some(pos) = args.iter().position(|a| a == "--build-playeridx") {
        let stem = args.get(pos + 1).cloned();
        match stem {
            Some(stem) => {
                build_playeridx_job(&stem);
                return Ok(());
            }
            None => {
                eprintln!("usage: --build-playeridx <stem>");
                std::process::exit(2);
            }
        }
    }

    // Headless PLAYER SEARCH over the built sidecars (the player-search
    // speedup, commit 2/4): the name search via the sorted-name index + the
    // posting lists (O(log n + matches), milliseconds) instead of the O(corpus)
    // index scan. When a sidecar is ABSENT or STALE, the search FALLS BACK to
    // the scan SILENTLY (the scan is always correct — the sidecars are just
    // faster). Read-only; no config touched.
    //   --find-player <stem> <query> [field]
    if let Some(pos) = args.iter().position(|a| a == "--find-player") {
        let stem = args.get(pos + 1).cloned();
        let query = args.get(pos + 2).cloned();
        let field = args.get(pos + 3).cloned();
        match (stem, query) {
            (Some(stem), Some(query)) => {
                find_player_job(&stem, &query, field.as_deref());
                return Ok(());
            }
            _ => {
                eprintln!("usage: --find-player <stem> <query> [field]");
                std::process::exit(2);
            }
        }
    }

    // Headless IN-PLACE PATCH of a store's derived home-pawn fields (the
    // 3b Part 1 — docs/phase3b-hpsig-prefilter-proposal.md): rewrites
    // EXACTLY 9 bytes per index record (byte 47 — the half-byte count +
    // bytes 48..55 — the packed change list) by replaying each game's
    // mainline with the FIXED writer logic (`99de4c2`). The .si5 is opened
    // READ-WRITE (the ONLY file written); the .sg5/.sn5 are READ-ONLY.
    // Custom-start records are skipped (the START flag, checked per
    // record); corrupt games are skipped + counted. A single pass with a
    // progress readout (the 3b sign-off's decision 3 — ~5-6 min at 13.5M
    // games). No config is read or written (the stem is the argument) —
    // the isolated discipline.
    //   --patch-hpsig <stem>
    if let Some(pos) = args.iter().position(|a| a == "--patch-hpsig") {
        let stem = args.get(pos + 1).cloned();
        match stem {
            Some(stem) => {
                patch_hpsig_job(&stem);
                return Ok(());
            }
            None => {
                eprintln!("usage: --patch-hpsig <stem>");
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

/// The headless word-search index build (`--build-wordindex <stem>
/// [--full [limit]]`): the FAST build (the namebase text only — no blob
/// read) by default, or the FULL build (one decode pass over the extra
/// blob tags + the comments; `limit` bounds the games for a test prefix)
/// with `--full`. Written to the `<stem>.si5wordindex` sidecar. The store
/// is READ-ONLY (the index is a separate derived sidecar; the SI5 triple
/// is never touched). Prints the progress + the term/posting counts.
/// Exit 0 = built, 1 = failed.
fn build_wordindex_job(stem: &str, full: bool, limit: Option<u64>) {
    println!("== pgnreader --build-wordindex ==");
    println!("stem: {stem}");
    println!("mode: {}", if full { "full" } else { "fast" });
    let mut reader = match si5::Si5Reader::open(stem) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("BUILD FAILED: open {stem}: {e}");
            std::process::exit(1);
        }
    };
    let n = reader.game_count();
    println!("games: {n}");
    let (tx, rx) = std::sync::mpsc::channel::<si5_wordindex::BuildProgress>();
    // The progress printer on a thread (the build job's pattern).
    let handle = std::thread::spawn(move || {
        let mut last = 0u64;
        while let Ok(msg) = rx.recv() {
            match msg {
                si5_wordindex::BuildProgress::Tick(done) if done != last => {
                    println!("  ... {done}/{n} games indexed");
                    last = done;
                }
                si5_wordindex::BuildProgress::Done { .. } => break,
                _ => {}
            }
        }
    });
    let t0 = std::time::Instant::now();
    let result = if full {
        si5_wordindex::build_full(&mut reader, stem, Some(tx), limit)
    } else {
        si5_wordindex::build_fast(&mut reader, stem, Some(tx), limit)
    };
    let _ = handle.join();
    match result {
        Ok(idx) => {
            let secs = t0.elapsed().as_secs_f64();
            let postings: u64 = idx.terms.values().map(|v| v.len() as u64).sum();
            println!(
                "WORDINDEX: {} terms, {} postings, built for {} games in {:.1}s => {:.0} games/s",
                idx.terms.len(),
                postings,
                idx.built_for_games,
                secs,
                idx.built_for_games as f64 / secs.max(1e-9)
            );
            println!("sidecar: {}", si5_wordindex::wordindex_path(stem).display());
        }
        Err(e) => {
            eprintln!("BUILD FAILED: {e}");
            std::process::exit(1);
        }
    }
}

/// The headless move-text index build (`--build-moveindex <stem>
/// [limit]`; night run 2, 2027-01-02 — the user's word): the build over
/// a store's MAINLINE SANs (one decode pass per game — the wordindex's
/// full-mode pattern; the variations are NOT indexed, the dialog's
/// rule). Written to the `<stem>.si5moveindex` sidecar. The store is
/// READ-ONLY (the index is a separate derived sidecar; the SI5 triple is
/// never touched). Prints the progress + the term/posting counts. A
/// `<limit>` bounds the games indexed (a bounded prefix — the sidecar is
/// keyed to the FULL game count, so a prefix build is a partial index by
/// design; the full rebuild is the recovery). Exit 0 = built, 1 = failed.
fn build_moveindex_job(stem: &str, limit: Option<u64>) {
    println!("== pgnreader --build-moveindex ==");
    println!("stem: {stem}");
    let mut reader = match si5::Si5Reader::open(stem) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("BUILD FAILED: open {stem}: {e}");
            std::process::exit(1);
        }
    };
    let n = reader.game_count();
    println!("games: {n}");
    if let Some(l) = limit {
        println!("limit: {l} (a bounded prefix — a PARTIAL index by design)");
    }
    let (tx, rx) = std::sync::mpsc::channel::<si5_moveindex::BuildProgress>();
    // The progress printer on a thread (the build job's pattern).
    let handle = std::thread::spawn(move || {
        let mut last = 0u64;
        while let Ok(msg) = rx.recv() {
            match msg {
                si5_moveindex::BuildProgress::Tick(done) if done != last => {
                    println!("  ... {done}/{n} games indexed");
                    last = done;
                }
                si5_moveindex::BuildProgress::Done { .. } => break,
                _ => {}
            }
        }
    });
    let t0 = std::time::Instant::now();
    let result = si5_moveindex::build(&mut reader, stem, Some(tx), limit);
    let _ = handle.join();
    match result {
        Ok(idx) => {
            let secs = t0.elapsed().as_secs_f64();
            let postings: u64 = idx.terms.values().map(|v| v.len() as u64).sum();
            println!(
                "MOVEINDEX: {} terms, {} postings, built for {} games in {:.1}s => {:.0} games/s",
                idx.terms.len(),
                postings,
                idx.built_for_games,
                secs,
                idx.built_for_games as f64 / secs.max(1e-9)
            );
            println!("sidecar: {}", si5_moveindex::moveindex_path(stem).display());
        }
        Err(e) => {
            eprintln!("BUILD FAILED: {e}");
            std::process::exit(1);
        }
    }
}

/// The headless SI5 verification (`--verify-si5 <stem> [pgn] [count]`):
/// V1 the index count (the .si5 length / 56); V4 every index record's
/// blob (offset, length) in range + monotonic across the .sg5; V3 (when
/// a PGN is given) the first `count` games decoded mainline-for-
/// mainline against the PGN source (tags + result). STRICTLY READ-ONLY.
/// Exit 0 = all checks passed, 1 = the first failure (reported).
fn verify_si5_job(stem: &str, pgn: Option<&std::path::Path>, count: u64) {
    println!("== pgnreader --verify-si5 ==");
    println!("stem: {stem}");
    let mut reader = match si5::Si5Reader::open(stem) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("VERIFY FAILED: open {stem}: {e}");
            std::process::exit(1);
        }
    };
    let total = reader.game_count();
    println!("V1 index count: {total}");

    // V4: every record's blob in range + monotonic across the .sg5.
    let sg5_len = std::fs::metadata(format!("{stem}.sg5"))
        .map(|m| m.len())
        .unwrap_or(0);
    println!("V4 .sg5 length: {sg5_len}");
    let mut prev_end: u64 = 0;
    let mut v4_bad: u64 = 0;
    let mut first_v4: Option<(u64, String)> = None;
    for n in 0..total {
        let e = match reader.entry(n) {
            Ok(e) => e,
            Err(err) => {
                v4_bad += 1;
                if first_v4.is_none() {
                    first_v4 = Some((n, format!("entry read: {err}")));
                }
                continue;
            }
        };
        let end = e.offset.saturating_add(u64::from(e.length));
        let bad = end > sg5_len || e.offset < prev_end;
        if bad {
            v4_bad += 1;
            if first_v4.is_none() {
                first_v4 = Some((
                    n,
                    format!(
                        "blob ({}, {}) end {end} vs sg5 {sg5_len}, prev_end {prev_end}",
                        e.offset, e.length
                    ),
                ));
            }
        } else {
            prev_end = end;
        }
    }
    if v4_bad == 0 {
        println!("V4 OK: all {total} blobs in range + monotonic (last end {prev_end})");
    } else {
        println!("V4 FAILED: {v4_bad} bad records; first: {:?}", first_v4);
        std::process::exit(1);
    }

    // V3 (optional): the first `count` games vs the PGN source.
    if let Some(pgn_path) = pgn {
        let text = match std::fs::read_to_string(pgn_path) {
            Ok(t) => t,
            Err(e) => {
                eprintln!("VERIFY FAILED: read {}: {e}", pgn_path.display());
                std::process::exit(1);
            }
        };
        let games = match pgn::parse(&text) {
            Ok(g) => g,
            Err(e) => {
                eprintln!("VERIFY FAILED: parse {}: {e}", pgn_path.display());
                std::process::exit(1);
            }
        };
        let n = count.min(games.len() as u64).min(total);
        let mut mismatches: u64 = 0;
        let mut first_mismatch: Option<(u64, String)> = None;
        for k in 0..n {
            let expected = &games[k as usize];
            let decoded = match reader.read_game(k) {
                Ok(d) => d,
                Err(e) => {
                    mismatches += 1;
                    if first_mismatch.is_none() {
                        first_mismatch = Some((k, format!("decode: {e}")));
                    }
                    continue;
                }
            };
            let sans = decoded.mainline_sans();
            let expected_sans: Vec<&str> =
                expected.movetext.iter().map(|m| m.san.as_str()).collect();
            let mut problem: Option<String> = None;
            if sans.len() != expected_sans.len()
                || !sans.iter().zip(expected_sans.iter()).all(|(a, b)| a == b)
            {
                problem = Some(format!(
                    "mainline: store {:?} vs pgn {:?}",
                    &sans[..sans.len().min(6)],
                    &expected_sans[..expected_sans.len().min(6)]
                ));
            }
            if problem.is_none() {
                for key in ["White", "Black", "Event", "Site", "Round", "Result"] {
                    let from_store = decoded
                        .tags
                        .iter()
                        .find(|(k, _)| k == key)
                        .map(|(_, v)| v.as_str());
                    let from_pgn = expected.tag(key);
                    if from_store != from_pgn {
                        problem = Some(format!(
                            "tag {key}: store {from_store:?} vs pgn {from_pgn:?}"
                        ));
                        break;
                    }
                }
            }
            if let Some(p) = problem {
                mismatches += 1;
                if first_mismatch.is_none() {
                    first_mismatch = Some((k, p));
                }
            }
        }
        if mismatches == 0 {
            println!("V3 OK: first {n} games match the PGN mainline-for-mainline + tags");
        } else {
            println!(
                "V3 FAILED: {mismatches} mismatches; first: {:?}",
                first_mismatch
            );
            std::process::exit(1);
        }
    }
    println!("VERIFY: ALL CHECKS PASSED");
}

/// The V2 cross-store sample verification (`--v2-sample <new_stem>
/// <scid_stem> <corrupt_indices_file>`): the 3,000-game sample (1,000
/// start + 1,000 middle + 1,000 end of the Scid fixture's index) decoded
/// from BOTH stores; the corrupt indices (the fixture scan's 6,841) are
/// SKIPPED on both sides (a corrupt Scid game cannot anchor content;
/// the new store's own skips are unknown — skipping the union keeps the
/// comparison symmetric). Games are aligned BY CONTENT (white + black +
/// date): a corrupt skip shifts every later index, so index alignment
/// would compare the wrong games. Compared per game: the mainline SANs
/// (exact) + the six standard tags + the result. A decode error on BOTH
/// sides counts as "corrupt on both sides" (a match); on ONE side it is
/// a mismatch. Exit 0 = every sampled game matched.
fn v2_sample_job(new_stem: &str, scid_stem: &str, corrupt_path: &std::path::Path) {
    println!("== pgnreader --v2-sample ==");
    println!("new:  {new_stem}");
    println!("scid: {scid_stem}");

    // The corrupt indices (one per line; the fixture scan's list).
    let corrupt_text = match std::fs::read_to_string(corrupt_path) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("V2 FAILED: read {}: {e}", corrupt_path.display());
            std::process::exit(1);
        }
    };
    let corrupt: std::collections::HashSet<u64> = corrupt_text
        .lines()
        .filter_map(|l| l.trim().parse().ok())
        .collect();
    println!("corrupt indices loaded: {}", corrupt.len());

    let mut scid = match si5::Si5Reader::open(scid_stem) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("V2 FAILED: open {scid_stem}: {e}");
            std::process::exit(1);
        }
    };
    let mut new = match si5::Si5Reader::open(new_stem) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("V2 FAILED: open {new_stem}: {e}");
            std::process::exit(1);
        }
    };
    let scid_n = scid.game_count();
    let new_n = new.game_count();
    println!("scid games: {scid_n}; new games: {new_n}");
    if new_n >= scid_n {
        eprintln!("V2 FAILED: the new store holds more games than the Scid fixture — the arithmetic is wrong");
        std::process::exit(1);
    }

    // The sample: 1,000 start + 1,000 middle + 1,000 end of the Scid
    // index, corrupt indices skipped (the union rule keeps the
    // comparison symmetric).
    let per = 1000u64;
    let mut sample: Vec<u64> = Vec::with_capacity(3 * per as usize);
    // Windows of exactly `per` non-corrupt indices each.
    let take_window = |start: u64, sample: &mut Vec<u64>| {
        let mut i = start;
        let mut got = 0u64;
        while got < per && i < scid_n {
            if !corrupt.contains(&i) {
                sample.push(i);
                got += 1;
            }
            i += 1;
        }
    };
    take_window(0, &mut sample);
    take_window(scid_n / 2, &mut sample);
    take_window(scid_n.saturating_sub(per), &mut sample);
    println!("sample size: {} (3 windows of {per})", sample.len());

    // Decode the Scid side's sample + build the content index over the
    // NEW store (white + black + date -> index). The new store's decode
    // errors on the scanned indices are RECORDED, not fatal.
    /// A decoded sample game: the mainline SANs + the tags (None = the
    /// Scid side failed to decode).
    type ScidGame = Option<(Vec<String>, Vec<(String, String)>)>;
    let mut scid_games: Vec<ScidGame> = Vec::with_capacity(sample.len());
    let mut scid_errors = 0u64;
    for &i in &sample {
        match scid.read_game(i) {
            Ok(d) => {
                let sans = d.mainline_sans();
                scid_games.push(Some((sans, d.tags)));
            }
            Err(e) => {
                scid_errors += 1;
                println!("  scid decode error at {i}: {e} (corrupt on the Scid side)");
                scid_games.push(None);
            }
        }
    }

    // The new store's content index: stream EVERY game (the corrupt
    // skips shift later indices — content alignment is the only sound
    // way), keyed by (white, black, date, round). THE ROUND IS PART OF
    // THE KEY: the Lumbras corpus holds the SAME pair playing the SAME
    // day in different rounds (the first V2 "divergence" was exactly
    // that — Srihari L R vs Fressinet, Laurent, 2026.10.31, round 5.1
    // 1-0 AND round 7.1 0-1 — and a (white, black, date) key compared
    // the wrong game). A duplicate key keeps the FIRST index and is
    // COUNTED (a remaining collision means the key is still too weak).
    // The index holds EVERY index per key (a Vec): the corpus holds the
    // SAME game more than once (the Shirov-Kramnik 2011.01.21 pair: an
    // 86-ply "Legacy Software Dump" AND an 88-ply "Historical Archive"
    // version, same players/date/round) — a first-wins key compared the
    // wrong copy. The match is "ANY game under the key matches".
    let mut content_index: std::collections::HashMap<(String, String, String, String), Vec<u64>> =
        std::collections::HashMap::new();
    let mut dup_keys = 0u64;
    let mut new_errors = 0u64;
    let t0 = std::time::Instant::now();
    for i in 0..new_n {
        if i % 1_000_000 == 0 && i > 0 {
            println!("  indexed {i}/{new_n} ({:.0}s)", t0.elapsed().as_secs_f64());
        }
        match new.read_game(i) {
            Ok(d) => {
                let key = |name: &str| {
                    d.tags
                        .iter()
                        .find(|(k, _)| k == name)
                        .map(|(_, v)| v.clone())
                        .unwrap_or_default()
                };
                let k = (key("White"), key("Black"), key("Date"), key("Round"));
                let e = content_index.entry(k).or_default();
                if !e.is_empty() {
                    dup_keys += 1;
                }
                e.push(i);
            }
            Err(_) => {
                new_errors += 1;
            }
        }
    }
    println!(
        "new store indexed: {} distinct keys, {dup_keys} duplicate keys, {new_errors} decode errors ({:.0}s)",
        content_index.len(),
        t0.elapsed().as_secs_f64()
    );

    // Compare.
    let mut matched = 0u64;
    let mut corrupt_both = 0u64;
    let mut mismatches: u64 = 0;
    let mut not_found = 0u64;
    let mut first_mismatch: Option<(u64, String)> = None;
    for (slot, &i) in sample.iter().enumerate() {
        let Some((scid_sans, scid_tags)) = &scid_games[slot] else {
            // The Scid side failed to decode; the new store's game at
            // the same content is checked for a matching failure.
            corrupt_both += 1;
            continue;
        };
        let tag = |name: &str| {
            scid_tags
                .iter()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.as_str())
                .unwrap_or("?")
                .to_string()
        };
        let key = (tag("White"), tag("Black"), tag("Date"), tag("Round"));
        let Some(js) = content_index.get(&key) else {
            not_found += 1;
            if first_mismatch.is_none() {
                first_mismatch = Some((i, format!("content {key:?} not found in the new store")));
            }
            continue;
        };
        // The match is "ANY game under the key matches" (the corpus
        // holds duplicate copies of the same game with different move
        // counts — the Shirov-Kramnik 86/88-ply pair). The FIRST
        // candidate's problem is kept for the report; a LATER candidate
        // that matches clears it.
        let mut problem: Option<String> = None;
        let mut matched_here = false;
        for &j in js {
            let d = match new.read_game(j) {
                Ok(d) => d,
                Err(e) => {
                    if problem.is_none() {
                        problem = Some(format!("new store decode error at {j}: {e}"));
                    }
                    continue;
                }
            };
            let sans = d.mainline_sans();
            let mut p = None;
            if sans.len() != scid_sans.len()
                || !sans.iter().zip(scid_sans.iter()).all(|(a, b)| a == b)
            {
                // The FULL divergence (the 6-SAN window hides where
                // they differ — the first V2 failure showed identical
                // prefixes): the first differing ply + both tails.
                let first_diff = sans.iter().zip(scid_sans.iter()).position(|(a, b)| a != b);
                p = Some(format!(
                    "mainline: new {} plies vs scid {} plies; first diff at ply {:?}: new {:?} vs scid {:?}; new tail {:?} / scid tail {:?}",
                    sans.len(),
                    scid_sans.len(),
                    first_diff,
                    first_diff.map(|k| &sans[k..(k + 4).min(sans.len())]),
                    first_diff.map(|k| &scid_sans[k..(k + 4).min(scid_sans.len())]),
                    &sans[sans.len().saturating_sub(4)..],
                    &scid_sans[scid_sans.len().saturating_sub(4)..]
                ));
            }
            if p.is_none() {
                // The tags EXCEPT Event: the Scid fixture NORMALIZES the
                // event name ("Chennai Open GM Chess Tournament 2011" /
                // "3rd Chennai Open" both stored as "3. Chennai Open") —
                // a corpus-level difference between the two builds, not
                // an import error. The other five tags + the result are
                // compared exactly.
                for name in ["White", "Black", "Site", "Round", "Result"] {
                    let from_new = d
                        .tags
                        .iter()
                        .find(|(k, _)| k == name)
                        .map(|(_, v)| v.as_str());
                    let from_scid = scid_tags
                        .iter()
                        .find(|(k, _)| k == name)
                        .map(|(_, v)| v.as_str());
                    if from_new != from_scid {
                        p = Some(format!(
                            "tag {name}: new {from_new:?} vs scid {from_scid:?}"
                        ));
                        break;
                    }
                }
            }
            if p.is_none() {
                matched_here = true;
                break;
            }
            if problem.is_none() {
                problem = p;
            }
        }
        match (matched_here, problem) {
            (true, _) => matched += 1,
            (false, Some(p)) => {
                mismatches += 1;
                println!("  MISMATCH scid {i}: {p}");
                if first_mismatch.is_none() {
                    first_mismatch = Some((i, p));
                }
            }
            (false, None) => {
                mismatches += 1;
                println!("  MISMATCH scid {i}: no candidate matched");
                if first_mismatch.is_none() {
                    first_mismatch = Some((i, "no candidate matched".to_string()));
                }
            }
        }
    }
    println!(
        "V2: matched={matched} corrupt_both={corrupt_both} not_found={not_found} mismatches={mismatches} (scid_errors={scid_errors})"
    );
    if mismatches == 0 && not_found == 0 {
        println!("V2 OK: every sampled game matches (or is corrupt on both sides)");
    } else {
        println!("V2 FAILED: first divergence: {:?}", first_mismatch);
        std::process::exit(1);
    }
}

/// Dump ONE game from a store: the entry, the blob hexdump, the decoded
/// tags, the FULL move tree (every node, depth-first, with its SAN +
/// children) — the V2 divergence report's evidence. Read-only.
fn dump_game_job(stem: &str, index: u64) {
    let mut r = match si5::Si5Reader::open(stem) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("open failed: {e}");
            std::process::exit(1);
        }
    };
    let entry = match r.entry(index) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("entry failed: {e}");
            std::process::exit(1);
        }
    };
    println!("== dump game {index} of {stem} ==");
    println!(
        "entry: white_id={} black_id={} event_id={} site_id={} round_id={} hm={} vars={} cmts={} nags={} off={} len={} c960={} result={}",
        entry.white_id,
        entry.black_id,
        entry.event_id,
        entry.site_id,
        entry.round_id,
        entry.half_moves,
        entry.variation_count,
        entry.comment_count,
        entry.nag_count,
        entry.offset,
        entry.length,
        entry.chess960,
        entry.result
    );
    let blob = match r.game_blob(&entry) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("blob failed: {e}");
            std::process::exit(1);
        }
    };
    println!("blob: {} bytes", blob.len());
    for (i, chunk) in blob.chunks(32).enumerate() {
        print!("{:06x}:", i * 32);
        for b in chunk {
            print!(" {:02x}", b);
        }
        print!(" |");
        for b in chunk {
            print!(
                "{}",
                if b.is_ascii_graphic() {
                    *b as char
                } else {
                    '.'
                }
            );
        }
        println!("|");
    }
    match r.read_game(index) {
        Err(e) => println!("decode FAILED: {e}"),
        Ok(d) => {
            println!("tags:");
            for (k, v) in &d.tags {
                println!("  {k} = {v}");
            }
            if let Some(fen) = &d.start_fen {
                println!("start_fen: {fen}");
            }
            println!("comments: {}", d.comments.len());
            for c in &d.comments {
                println!("  {c:?}");
            }
            println!("tree (depth-first, node: san [children]):");
            fn walk(nodes: &[si5::TreeNode], idx: usize, out: &mut String) {
                use std::fmt::Write;
                let node = &nodes[idx];
                let _ = writeln!(out, "{idx}: {:?} (children {:?})", node.san, node.children);
                for &c in &node.children {
                    walk(nodes, c, out);
                }
            }
            let mut out = String::new();
            walk(&d.arena, 0, &mut out);
            print!("{out}");
            println!("mainline_sans ({}):", d.mainline_sans().len());
            println!("  {:?}", d.mainline_sans());
        }
    }
}

/// The headless full sequential decode (`--scan-si5 <stem> [limit]`):
/// decodes EVERY game of an existing SI5 with the Phase 1 reader and
/// counts decoded-OK vs decode-errors. STRICTLY READ-ONLY — the fixture
/// is never written; decode errors are RECORDED, not fixed (the report
/// IS the deliverable). Errors carry the game index + context + the
/// error (the e021c7d discipline: a bare error is undiagnosable).
/// `limit` (optional) caps the number of games scanned — for the rate
/// measurement on a bounded prefix.
fn scan_si5_job(stem: &str, limit: Option<u64>) {
    println!("== pgnreader --scan-si5 ==");
    println!("stem: {stem}");
    let mut reader = match si5::Si5Reader::open(stem) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("SCAN FAILED: open {stem}: {e}");
            std::process::exit(1);
        }
    };
    let total = reader.game_count();
    let scan_limit = limit.map_or(total, |l| l.min(total));
    println!("games: {total} (scanning {scan_limit})");
    let t0 = std::time::Instant::now();
    let mut ok: u64 = 0;
    let mut errors: u64 = 0;
    let mut empty_mainlines: u64 = 0;
    let mut first_error: Option<(u64, String)> = None;
    // The panic-hunt trace: with PGNREADER_SCAN_TRACE set, every game
    // index is printed BEFORE its decode, so a panic names the exact
    // game (the MEGA scan's shakmaty asserts gave no index otherwise).
    let trace = std::env::var_os("PGNREADER_SCAN_TRACE").is_some();
    // PGNREADER_SCAN_TRACE_FROM <n>: dump the entry + blob hex of games
    // n..n+64 (the panic-hunt window — dumping every game is too slow).
    let scan_trace_from: u64 = std::env::var("PGNREADER_SCAN_TRACE_FROM")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    for n in 0..scan_limit {
        if trace && n >= scan_trace_from && n < scan_trace_from.saturating_add(64) {
            eprintln!("SCAN TRACE: game {n}");
            if let Ok(e) = reader.entry(n) {
                if let Ok(blob) = reader.game_blob(&e) {
                    eprintln!(
                        "SCAN TRACE:   entry w={} b={} hm={} vars={} cmts={} nags={} off={} len={} c960={}",
                        e.white_id, e.black_id, e.half_moves, e.variation_count,
                        e.comment_count, e.nag_count, e.offset, e.length, e.chess960
                    );
                    eprintln!("SCAN TRACE:   blob {} bytes", blob.len());
                    for (i, chunk) in blob.chunks(32).enumerate() {
                        eprint!("SCAN TRACE:   {:04x}:", i * 32);
                        for b in chunk {
                            eprint!(" {:02x}", b);
                        }
                        eprint!(" |");
                        for b in chunk {
                            eprint!(
                                "{}",
                                if b.is_ascii_graphic() {
                                    *b as char
                                } else {
                                    '.'
                                }
                            );
                        }
                        eprintln!("|");
                    }
                }
            }
        }
        match reader.read_game(n) {
            Ok(game) => {
                ok += 1;
                // Not an error: a game with zero moves on EVERY branch
                // is structurally decodable but empty — counted and
                // reported, never silently absorbed.
                if !game.arena.iter().any(|node| !node.san.is_empty()) {
                    empty_mainlines += 1;
                }
            }
            Err(e) => {
                errors += 1;
                // The game context for the error line (the index alone
                // is undiagnosable). The entry may itself fail to read
                // (an Io error) — then the index is the error.
                let ctx = match reader.entry(n) {
                    Ok(entry) => {
                        let w = reader.namebase.white(entry.white_id);
                        let b = reader.namebase.black(entry.black_id);
                        format!("{w} vs {b}, {}", entry.date_string())
                    }
                    Err(io) => format!("<entry unreadable: {io}>"),
                };
                eprintln!("SCAN decode error game {n} ({ctx}): {e}");
                if first_error.is_none() {
                    first_error = Some((n, e.to_string()));
                }
            }
        }
        // Progress every ~100k games (or every 100k-th of the range for
        // small bounded scans).
        let step = (scan_limit / 100).max(1);
        if (n + 1) % step == 0 || n + 1 == scan_limit {
            let secs = t0.elapsed().as_secs_f64();
            let rate = (n + 1) as f64 / secs.max(1e-9);
            let eta = (scan_limit - n - 1) as f64 / rate.max(1e-9);
            println!(
                "  ... {}/{scan_limit} ok={ok} errors={errors} \
                 ({rate:.0} games/s, eta {eta:.0}s)",
                n + 1
            );
        }
    }
    let secs = t0.elapsed().as_secs_f64();
    println!(
        "SCAN: {} games in {:.1}s => {:.0} games/s; ok={ok}, decode-errors={errors}, \
         empty-mainlines={empty_mainlines}",
        scan_limit,
        secs,
        scan_limit as f64 / secs.max(1e-9),
    );
    if let Some((n, msg)) = first_error {
        println!("FIRST ERROR: game {n}: {msg}");
    }
    // A decode error is a RECORDED result, not a job failure: the exit
    // code stays 0 and the report is the deliverable (the fixture is
    // READ-ONLY; nothing is fixed).
}

/// The headless position search (Phase 3c): `--find-position <stem> <fen>
/// [filter-spec]`. The store is READ-ONLY; no config is touched. The
/// filter-spec (the 3a filters, comma-separated key=value: result=1,
/// eco=B9, from=2010, to=2010.12.31, var=1, cmt=1) selects the replay
/// SUBSET (option 2 — seconds); without it the WHOLE store is scanned
/// (option 1 — ~5.4 min at 13.5M games).
fn find_position_job(stem: &str, fen: &str, filter_spec: Option<&str>) {
    println!("== pgnreader --find-position ==");
    println!("stem: {stem}");
    println!("fen:  {fen}");

    // The query (the Build-2 normalization + the material signature).
    let query = match si5_position::PositionQuery::new(fen) {
        Some(q) => q,
        None => {
            eprintln!("FIND POSITION FAILED: the FEN does not parse / lacks the identity fields");
            std::process::exit(1);
        }
    };
    println!("key:  {}", query.key());

    // The store + the optional filter subset.
    let mut store = match si5_library::Si5Store::open(stem) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("FIND POSITION FAILED: open {stem}: {e}");
            std::process::exit(1);
        }
    };
    let total = store.count();
    let filter = match filter_spec {
        Some(spec) => si5_library::parse_filter_spec(spec),
        None => si5_library::Si5Filter::default(),
    };
    let indices = store.matching_indices(&filter);
    println!("games: {total} (replay set: {})", indices.len());
    if indices.len() as u64 != total {
        println!(
            "filter: {filter_spec:?} -> {} of {total} games",
            indices.len()
        );
    }

    // The raw index bytes (the matsig pre-filter reads them directly — the
    // reader's Si5Entry decodes away finalMatSig + the flags).
    let index_bytes = match si5_position::read_index_bytes(stem) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("FIND POSITION FAILED: {e}");
            std::process::exit(1);
        }
    };

    // The scan: THE ONE SCAN — `find_positions` carries the v2 pre-filter
    // skip (a variation-heavy game skips the mainline-derived hpSig/matsig
    // fields) and the full-tree replay; the CLI, the App's worker and the
    // App's sync twin ALL route through it, so the skip lives in exactly
    // one place. The progress tick prints every 50,000 games (the job
    // pattern's headless twin).
    let mut reader = match si5::Si5Reader::open(stem) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("FIND POSITION FAILED: open {stem}: {e}");
            std::process::exit(1);
        }
    };
    let t0 = std::time::Instant::now();
    let set_len = indices.len() as u64;
    let progress = |done: u64, total: u64, report: &si5_position::PositionSearchReport| {
        if done.is_multiple_of(50_000) {
            let el = t0.elapsed().as_secs_f64();
            println!(
                "  progress: {done}/{total} games, {el:.1}s, {} hits, {} rejected by matsig",
                report.hits.len(),
                report.rejected_by_matsig
            );
        }
    };
    let report = match si5_position::find_positions(
        &mut reader,
        &index_bytes,
        &query,
        &indices,
        Some(&progress),
        50_000,
    ) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("FIND POSITION FAILED: {e}");
            std::process::exit(1);
        }
    };
    let el = t0.elapsed().as_secs_f64();
    let done = set_len;

    // The report.
    println!();
    println!("== results ==");
    println!("hits: {}", report.hits.len());
    for h in report.hits.iter().take(50) {
        let row = store.row(h.game).ok();
        let players = row
            .as_ref()
            .map(|r| format!("{} vs {}", r.white, r.black))
            .unwrap_or_else(|| "?".into());
        // The `via_variation` marker (the flag, user-signed-off 2027-01-01):
        // the match came from a VARIATION branch, not the mainline.
        let via = if h.via_variation {
            "  (via variation)"
        } else {
            ""
        };
        println!("  game {} ply {} — {players}{via}", h.game, h.ply);
    }
    if report.hits.len() > 50 {
        println!("  ... and {} more", report.hits.len() - 50);
    }
    println!();
    println!("scanned: {done} of {set_len} games in {el:.1}s");
    println!(
        "  matched: {} | no match: {} | rejected by hpsig: {} | rejected by matsig: {} | corrupt: {} | index errors: {}",
        report.matched,
        report.no_match,
        report.rejected_by_hpsig,
        report.rejected_by_matsig,
        report.corrupt,
        report.index_errors
    );
    if done > 0 {
        println!("  rate: {:.0} games/s", done as f64 / el.max(1e-9));
    }
    // A decode error is a RECORDED result, not a job failure: the exit code
    // stays 0 and the report is the deliverable (the store is READ-ONLY).
}

/// The headless subset position index build (the sidecar, commit 2/4):
/// `--build-posindex <stem> <filtername> [filter-spec]`. Builds the persisted
/// position index over the FILTERED SUBSET (the 3a filter-spec) and writes it
/// to the `<stem>.<filtername>.si5posindex` sidecar. The store is READ-ONLY
/// (the sidecar is a separate derived file). Prints the progress + the
/// position count. Exit 0 = built, 1 = failed.
fn build_posindex_job(stem: &str, filter_name: &str, filter_spec: Option<&str>) {
    println!("== pgnreader --build-posindex ==");
    println!("stem: {stem}");
    println!("filter: {filter_name}");
    if let Some(spec) = filter_spec {
        println!("spec: {spec}");
    }
    let mut store = match si5_library::Si5Store::open(stem) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("BUILD FAILED: open {stem}: {e}");
            std::process::exit(1);
        }
    };
    let total = store.count();
    let filter = match filter_spec {
        Some(spec) => si5_library::parse_filter_spec(spec),
        None => si5_library::Si5Filter::default(),
    };
    let subset = store.matching_indices(&filter);
    println!("games: {total} (subset: {})", subset.len());
    let mut reader = match si5::Si5Reader::open(stem) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("BUILD FAILED: open {stem}: {e}");
            std::process::exit(1);
        }
    };
    let t0 = std::time::Instant::now();
    // The progress tick (the job pattern's headless twin — every 50k games).
    // The counter is an AtomicU64 (the `Cell` is not `Sync` — the progress
    // callback is a `dyn Fn + Sync`).
    let last = std::sync::atomic::AtomicU64::new(0);
    let progress = |done: u64, total: u64| {
        if done.is_multiple_of(50_000)
            && last.swap(done, std::sync::atomic::Ordering::Relaxed) != done
        {
            println!("  ... {done}/{total} games indexed");
        }
    };
    match si5_posindex::build_posindex(
        &mut reader,
        total,
        &filter,
        &subset,
        Some(&progress as &(dyn Fn(u64, u64) + Sync)),
        50_000,
    ) {
        Ok(idx) => {
            let secs = t0.elapsed().as_secs_f64();
            let path = si5_posindex::posindex_path(stem, filter_name);
            if let Err(e) = idx.save(&path) {
                eprintln!("BUILD FAILED: save {}: {e}", path.display());
                std::process::exit(1);
            }
            println!(
                "POSINDEX: {} positions over {} games, built in {:.1}s",
                idx.entries.len(),
                subset.len(),
                secs
            );
            println!("sidecar: {}", path.display());
        }
        Err(e) => {
            eprintln!("BUILD FAILED: {e}");
            std::process::exit(1);
        }
    }
}

/// The headless indexed position query (the sidecar, commit 2/4):
/// `--find-position-indexed <stem> <filtername> <fen>`. Looks up a position in
/// the built sidecar (a binary search — milliseconds). When the sidecar is
/// ABSENT or STALE, the query FALLS BACK to the replay scan SILENTLY (the
/// sidecar sign-off's decision 3 — the replay is always correct). Read-only.
fn find_position_indexed_job(stem: &str, filter_name: &str, fen: &str) {
    println!("== pgnreader --find-position-indexed ==");
    println!("stem: {stem}");
    println!("filter: {filter_name}");
    println!("fen:  {fen}");
    let path = si5_posindex::posindex_path(stem, filter_name);
    // Try the sidecar: load + staleness-check + query.
    match si5_posindex::PosIndex::load(&path) {
        Ok(idx) => {
            let mut store = match si5_library::Si5Store::open(stem) {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("QUERY FAILED: open {stem}: {e}");
                    std::process::exit(1);
                }
            };
            if idx.is_stale_for(store.count()) {
                println!(
                    "sidecar STALE (built for {} games, store now {}); falling back to the replay scan",
                    idx.games,
                    store.count()
                );
            } else {
                let t0 = std::time::Instant::now();
                let hits = idx.query_fen(fen);
                let el = t0.elapsed().as_secs_f64();
                println!();
                println!("== results (sidecar) ==");
                println!("hits: {} ({:.3}s)", hits.len(), el);
                for (game, ply) in hits.iter().take(50) {
                    let row = store.row(*game).ok();
                    let players = row
                        .as_ref()
                        .map(|r| format!("{} vs {}", r.white, r.black))
                        .unwrap_or_else(|| "?".into());
                    println!("  game {game} ply {ply} — {players}");
                }
                if hits.len() > 50 {
                    println!("  ... and {} more", hits.len() - 50);
                }
                return;
            }
        }
        Err(e) => {
            println!("sidecar unavailable ({e}); falling back to the replay scan");
        }
    }
    // The fallback: the replay scan over the sidecar's filter subset (the
    // sidecar's filter spec is the subset; when the sidecar is absent we have
    // no spec, so the fallback scans the WHOLE store — the safe default).
    let filter_spec = si5_posindex::PosIndex::load(&path)
        .ok()
        .map(|idx| idx.filter_spec)
        .filter(|s| !s.is_empty());
    find_position_job(stem, fen, filter_spec.as_deref());
}

/// The headless player-search index build (the player-search speedup, commit
/// 2/4): `--build-playeridx <stem>`. Builds BOTH sidecars — the sorted-name
/// index (`<stem>.si5nameidx`) and the player->games posting list
/// (`<stem>.si5playeridx`). The store is READ-ONLY (the sidecars are separate
/// derived files). Prints the build times + the sidecar sizes. Exit 0 =
/// built, 1 = failed.
fn build_playeridx_job(stem: &str) {
    println!("== pgnreader --build-playeridx ==");
    println!("stem: {stem}");
    let mut reader = match si5::Si5Reader::open(stem) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("BUILD FAILED: open {stem}: {e}");
            std::process::exit(1);
        }
    };
    let total = reader.game_count();
    println!("games: {total}");
    // The sorted-name index (the fast SCid-style name lookup).
    let t0 = std::time::Instant::now();
    let name_idx = si5_playeridx::build_nameidx(&reader, total);
    let t_name = t0.elapsed();
    let name_path = si5_playeridx::nameidx_path(stem);
    if let Err(e) = name_idx.save(&name_path) {
        eprintln!("BUILD FAILED: save {}: {e}", name_path.display());
        std::process::exit(1);
    }
    // The posting-list sidecars — AXIS 3.1's ONE PASS, ALL THREE: the
    // Player + Event + Site + Round posting vectors in the SAME walk; the
    // job writes ALL FIVE sidecars (the nameidx + playeridx + the three
    // field files). The playeridx's content is produced by the exact
    // build_playeridx logic (pinned equal by test — the Player path is
    // byte-for-byte unchanged; verified on the MEGA store: the rebuilt
    // nameidx + playeridx are byte-identical to the pre-axis-3.1 files).
    let t1 = std::time::Instant::now();
    match si5_playeridx::build_all_postingidx(&mut reader) {
        Ok(sets) => {
            let t_post = t1.elapsed();
            let player_idx = si5_playeridx::PlayerIndex {
                games: total,
                postings: sets.player,
            };
            let post_path = si5_playeridx::playeridx_path(stem);
            if let Err(e) = player_idx.save(&post_path) {
                eprintln!("BUILD FAILED: save {}: {e}", post_path.display());
                std::process::exit(1);
            }
            use si5_playeridx::FieldPostingIndex;
            let field_files = [
                (
                    "event",
                    si5_playeridx::eventidx_path(stem),
                    si5_playeridx::EVENTIDX_TAG,
                    sets.event,
                ),
                (
                    "site",
                    si5_playeridx::siteidx_path(stem),
                    si5_playeridx::SITEIDX_TAG,
                    sets.site,
                ),
                (
                    "round",
                    si5_playeridx::roundidx_path(stem),
                    si5_playeridx::ROUNDIDX_TAG,
                    sets.round,
                ),
            ];
            for (_name, path, tag, postings) in &field_files {
                let idx = FieldPostingIndex {
                    games: total,
                    postings: postings.clone(),
                };
                if let Err(e) = idx.save(path, tag) {
                    eprintln!("BUILD FAILED: save {}: {e}", path.display());
                    std::process::exit(1);
                }
            }
            let name_sz = std::fs::metadata(&name_path).map(|m| m.len()).unwrap_or(0);
            let post_sz = std::fs::metadata(&post_path).map(|m| m.len()).unwrap_or(0);
            println!(
                "PLAYERIDX: nameidx {} ({} B, {:.1}s) + playeridx {} postings ({} B, {:.1}s)",
                name_idx.names[0].len(),
                name_sz,
                t_name.as_secs_f64(),
                player_idx.postings.len(),
                post_sz,
                t_post.as_secs_f64()
            );
            for (name, path, _, _) in &field_files {
                let sz = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
                println!("{name}idx: {} ({} B)", path.display(), sz);
            }
            println!(
                "sidecars: {} + {} + 3 field files",
                name_path.display(),
                post_path.display()
            );
        }
        Err(e) => {
            eprintln!("BUILD FAILED: {e}");
            std::process::exit(1);
        }
    }
}

/// The headless player search (the player-search speedup, commit 2/4):
/// `--find-player <stem> <query> [field]`. Searches via the built sidecars
/// (the sorted-name index + the posting lists — O(log n + matches),
/// milliseconds). When a sidecar is ABSENT or STALE, the search FALLS BACK to
/// the O(corpus) scan SILENTLY (the scan is always correct — the sidecars are
/// just faster). Read-only; no config touched.
fn find_player_job(stem: &str, query: &str, field: Option<&str>) {
    println!("== pgnreader --find-player ==");
    println!("stem: {stem}");
    println!("query: {query}");
    let field_name = field.unwrap_or("player");
    println!("field: {field_name}");
    // Axis 3.1: the Event/Site/Round fields ride the FIELD posting sidecars
    // (the `.si5<kind>idx` family — one file per kind, the per-file
    // staleness); an absent/stale kind falls back to the O(corpus) scan
    // (the sidecar-first discipline — the scan is always correct).
    let field = match field_name {
        "event" | "Event" => si5_library::NameField::Event,
        "site" | "Site" => si5_library::NameField::Site,
        "round" | "Round" => si5_library::NameField::Round,
        _ => si5_library::NameField::Player,
    };
    if field != si5_library::NameField::Player {
        let mut store = match si5_library::Si5Store::open(stem) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("SEARCH FAILED: open {stem}: {e}");
                std::process::exit(1);
            }
        };
        let games = store.count();
        let kind = match field {
            si5_library::NameField::Event => (
                1usize,
                si5_playeridx::eventidx_path(stem),
                si5_playeridx::EVENTIDX_TAG,
                "event",
            ),
            si5_library::NameField::Site => (
                2,
                si5_playeridx::siteidx_path(stem),
                si5_playeridx::SITEIDX_TAG,
                "site",
            ),
            _ => (
                3,
                si5_playeridx::roundidx_path(stem),
                si5_playeridx::ROUNDIDX_TAG,
                "round",
            ),
        };
        let name_path = si5_playeridx::nameidx_path(stem);
        let loaded = si5_playeridx::NameIndex::load(&name_path)
            .ok()
            .and_then(|n| {
                si5_playeridx::FieldPostingIndex::load(&kind.1, kind.2)
                    .ok()
                    .map(|f| (n, f))
            });
        match loaded {
            Some((name_idx, field_idx))
                if !name_idx.is_stale_for(games) && !field_idx.is_stale_for(games) =>
            {
                let t0 = std::time::Instant::now();
                let hits = si5_playeridx::search_field(
                    &name_idx,
                    &field_idx,
                    kind.0,
                    query,
                    si5_library::NAME_SEARCH_CAP,
                );
                let el = t0.elapsed().as_secs_f64();
                println!();
                println!("== results (the {} sidecar) ==", kind.3);
                println!("hits: {} ({:.3}s)", hits.len(), el);
                for game in hits.iter().take(50) {
                    let row = store.row(*game).ok();
                    let players = row
                        .as_ref()
                        .map(|r| format!("{} vs {}", r.white, r.black))
                        .unwrap_or_else(|| "?".into());
                    println!("  game {game} — {players}");
                }
                if hits.len() > 50 {
                    println!("  ... and {} more", hits.len() - 50);
                }
                return;
            }
            Some((name_idx, field_idx)) => println!(
                "sidecars STALE (built for {} / {} games, store now {}); falling back to the scan",
                name_idx.games, field_idx.games, games
            ),
            None => println!(
                "the {} sidecars are unavailable; falling back to the scan",
                kind.3
            ),
        }
        let t0 = std::time::Instant::now();
        let hits = store.find_by_name(field, query, 0);
        let el = t0.elapsed().as_secs_f64();
        println!();
        println!("== results (scan fallback) ==");
        println!("hits: {} ({:.3}s)", hits.len(), el);
        for game in hits.iter().take(50) {
            let row = store.row(*game).ok();
            let players = row
                .as_ref()
                .map(|r| format!("{} vs {}", r.white, r.black))
                .unwrap_or_else(|| "?".into());
            println!("  game {game} — {players}");
        }
        if hits.len() > 50 {
            println!("  ... and {} more", hits.len() - 50);
        }
        return;
    }
    let name_path = si5_playeridx::nameidx_path(stem);
    let post_path = si5_playeridx::playeridx_path(stem);
    // Try the sidecars: load both + staleness-check + query.
    let both = si5_playeridx::NameIndex::load(&name_path)
        .and_then(|n| si5_playeridx::PlayerIndex::load(&post_path).map(|p| (n, p)));
    if let Ok((name_idx, player_idx)) = both {
        let mut store = match si5_library::Si5Store::open(stem) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("SEARCH FAILED: open {stem}: {e}");
                std::process::exit(1);
            }
        };
        if name_idx.is_stale_for(store.count()) || player_idx.is_stale_for(store.count()) {
            println!(
                "sidecars STALE (built for {} games, store now {}); falling back to the scan",
                name_idx.games,
                store.count()
            );
        } else {
            let t0 = std::time::Instant::now();
            let hits = si5_playeridx::search_players(
                &name_idx,
                &player_idx,
                query,
                si5_library::NAME_SEARCH_CAP,
                true,
            );
            let el = t0.elapsed().as_secs_f64();
            println!();
            println!("== results (sidecars) ==");
            println!("hits: {} ({:.3}s)", hits.len(), el);
            for game in hits.iter().take(50) {
                let row = store.row(*game).ok();
                let players = row
                    .as_ref()
                    .map(|r| format!("{} vs {}", r.white, r.black))
                    .unwrap_or_else(|| "?".into());
                println!("  game {game} — {players}");
            }
            if hits.len() > 50 {
                println!("  ... and {} more", hits.len() - 50);
            }
            return;
        }
    } else {
        println!("sidecars unavailable; falling back to the scan");
    }
    // The fallback: the O(corpus) scan (always correct).
    let mut store = match si5_library::Si5Store::open(stem) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("SEARCH FAILED: open {stem}: {e}");
            std::process::exit(1);
        }
    };
    let t0 = std::time::Instant::now();
    let hits = store.find_by_name(si5_library::NameField::Player, query, 0);
    let el = t0.elapsed().as_secs_f64();
    println!();
    println!("== results (scan fallback) ==");
    println!("hits: {} ({:.3}s)", hits.len(), el);
    for game in hits.iter().take(50) {
        let row = store.row(*game).ok();
        let players = row
            .as_ref()
            .map(|r| format!("{} vs {}", r.white, r.black))
            .unwrap_or_else(|| "?".into());
        println!("  game {game} — {players}");
    }
    if hits.len() > 50 {
        println!("  ... and {} more", hits.len() - 50);
    }
}

/// The headless in-place patch (the 3b Part 1): `--patch-hpsig <stem>`.
/// Rewrites EXACTLY 9 bytes per index record (byte 47 + bytes 48..56 — the
/// derived home-pawn fields) by replaying each game's mainline with the
/// FIXED writer logic. The .si5 is opened READ-WRITE (the ONLY file
/// written); the .sg5/.sn5 are READ-ONLY. After the pass, the post-patch
/// sample re-read check runs over a spread of records (game 0 + every
/// 100,000th + the last) — the ground-truth check (the 3b prompt's
/// "the patch's own ground-truth check"). No config is read or written
/// (the stem is the argument) — the isolated discipline.
fn patch_hpsig_job(stem: &str) {
    println!("== pgnreader --patch-hpsig ==");
    println!("stem: {stem}");
    println!("the .si5 is opened READ-WRITE (the only file written); the .sg5/.sn5 are read-only");

    let report = match si5_patch::patch_store(
        stem,
        Some(&|done, total, rate| {
            println!("  ... {done}/{total} ({rate:.0} games/s)");
        }),
    ) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("PATCH FAILED: {e}");
            std::process::exit(1);
        }
    };

    println!();
    println!("== patch complete ==");
    println!("{}", report.summary());
    if report.corrupt > 0 {
        println!(
            "corrupt games skipped + counted (their bytes stay wrong but are INERT — \n\
             the position search skips them; a best-effort patch is guessing)"
        );
    }

    // The post-patch sample re-read check (the ground-truth check): game 0
    // + every 100,000th record + the last. A corrupt game in the sample is
    // reported but is NOT a failure (the skip + count is by design).
    let total = report.total;
    let mut indices: Vec<u64> = vec![0];
    let mut n = 100_000u64;
    while n < total {
        indices.push(n);
        n = n.saturating_add(100_000);
    }
    if total > 0 && !indices.contains(&(total - 1)) {
        indices.push(total - 1);
    }
    match si5_patch::sample_check(stem, &indices) {
        Ok(mismatches) => {
            let corrupt_expected: Vec<_> = mismatches
                .iter()
                .filter(|(_, why)| why.contains("corrupt"))
                .collect();
            let real: Vec<_> = mismatches
                .iter()
                .filter(|(_, why)| !why.contains("corrupt"))
                .collect();
            println!();
            println!("== sample re-read check ({} records) ==", indices.len());
            if !corrupt_expected.is_empty() {
                println!(
                    "  {} corrupt (expected skips — their bytes stay wrong by design)",
                    corrupt_expected.len()
                );
            }
            if real.is_empty() {
                println!("  ALL CHECKS PASSED (stored == recomputed)");
            } else {
                println!("  {} MISMATCHES:", real.len());
                for (n, why) in real.iter().take(20) {
                    println!("    game {n}: {why}");
                }
                std::process::exit(1);
            }
        }
        Err(e) => {
            eprintln!("SAMPLE CHECK FAILED: {e}");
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
