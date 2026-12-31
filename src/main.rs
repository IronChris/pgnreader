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
