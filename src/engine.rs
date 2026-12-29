//! Stockfish / UCI engine integration.
//!
//! A small, dependency-free UCI client: one thread reads the engine's stdout,
//! another drives the UCI state machine (`stop` → `isready` → `readyok` →
//! `position`/`go`), so evaluations always belong to the position we last
//! asked for. Scores are normalized to White's point of view.

use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// One candidate line of a MultiPV analysis. The top-level [`EngineInfo`]
/// fields mirror line 1; `lines` holds every line the engine reported
/// (empty until the first MultiPV search).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MultiPvLine {
    /// Centipawns, White's perspective.
    pub score_cp: Option<i32>,
    /// Mate in N (positive = White mates, negative = Black mates).
    pub score_mate: Option<i32>,
    /// Win/draw/loss in per-mille, White's perspective (only present when
    /// the engine's `UCI_ShowWDL` option is on).
    pub wdl: Option<(i32, i32, i32)>,
    /// This line's best move (its PV's first move), UCI form.
    pub bestmove: Option<String>,
    pub pv: Vec<String>,
}

impl MultiPvLine {
    /// Human-readable score, e.g. "+1.24", "M5".
    pub fn score_text(&self) -> Option<String> {
        score_text(self.score_cp, self.score_mate)
    }
}

fn score_text(score_cp: Option<i32>, score_mate: Option<i32>) -> Option<String> {
    if let Some(m) = score_mate {
        return Some(if m > 0 {
            format!("M{}", m)
        } else {
            format!("-M{}", -m)
        });
    }
    score_cp.map(|cp| format!("{:+.2}", cp as f32 / 100.0))
}

/// Latest evaluation for the position we last analyzed.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EngineInfo {
    /// FEN this evaluation belongs to ("" until the first analysis).
    pub fen: String,
    pub depth: u32,
    /// Centipawns, White's perspective.
    pub score_cp: Option<i32>,
    /// Mate in N (positive = White mates, negative = Black mates).
    pub score_mate: Option<i32>,
    /// Best move in UCI form, e.g. "e2e4".
    pub bestmove: Option<String>,
    pub pv: Vec<String>,
    /// Win/draw/loss in per-mille, White's perspective (mirrors line 1;
    /// only present when `UCI_ShowWDL` is on).
    pub wdl: Option<(i32, i32, i32)>,
    /// All MultiPV lines reported for this position (line 1 first). With
    /// MultiPV off this holds a single line mirroring the top-level fields.
    pub lines: Vec<MultiPvLine>,
}

impl EngineInfo {
    /// Human-readable score, e.g. "+1.24", "-0.40", "M5", "-M3".
    pub fn score_text(&self) -> Option<String> {
        score_text(self.score_cp, self.score_mate)
    }

    /// Human-readable win/draw/loss, e.g. "4.6% / 94.7% / 0.7%".
    pub fn wdl_text(&self) -> Option<String> {
        let (w, d, l) = self.wdl?;
        Some(format!(
            "{:.1}% / {:.1}% / {:.1}%",
            w as f32 / 10.0,
            d as f32 / 10.0,
            l as f32 / 10.0
        ))
    }

    /// White's winning chance in 0..=1 for the eval bar (logistic in cp).
    pub fn white_fraction(&self) -> Option<f32> {
        if let Some(m) = self.score_mate {
            return Some(if m > 0 { 1.0 } else { 0.0 });
        }
        self.score_cp
            .map(|cp| 1.0 / (1.0 + (-(cp as f32) / 400.0).exp()))
    }
}

enum Msg {
    Analyze(String, u32, u32),
    /// Farm request (Build 3): search `fen` at a fixed depth and report
    /// the score through the eval channel (see [`Engine::eval`]).
    Eval(String, u32),
    /// Play-mode request: search `fen` for up to `millis` MILLISECONDS and
    /// report the best move (not an analysis). Delivered through the same
    /// state machine as `Analyze`, but the resulting bestmove is reported via
    /// `take_play_result` instead of the analysis snapshot, so the analysis
    /// loop never consumes it. A TIME budget (UCI `go movetime`), not a depth:
    /// play mode must answer in about a second at ANY skill level — a fixed
    /// depth search grinds for many seconds even at Skill Level 0-3, because
    /// Skill Level only weakens the engine's move CHOICE, not its search.
    Play(String, u64),
    Stop,
    Quit,
    SetOption(String, String),
}

enum FromEngine {
    Line(String),
    Died,
}

/// One farm evaluation result (Build 3): the score of a searched FEN at
/// the requested depth. Scores are WHITE-perspective (the parser flips
/// for Black — the same normalization the analysis snapshot gets), `mate`
/// is SIGNED (positive = White mates), `wdl` per-mille White-perspective
/// (None when the engine did not report it).
#[derive(Debug, Clone, PartialEq)]
pub struct EvalResult {
    /// The FEN that was searched (the staleness tag).
    pub fen: String,
    pub depth: u32,
    pub score_cp: Option<i32>,
    pub score_mate: Option<i32>,
    pub wdl: Option<(i32, i32, i32)>,
}

/// Handle to a running UCI engine. Dropping it shuts the process down.
pub struct Engine {
    tx: Option<mpsc::Sender<Msg>>,
    info: Arc<Mutex<EngineInfo>>,
    /// Latest play-mode bestmove: (fen, uci move). `None` until a `Play`
    /// request completes; consumed (taken) by the app.
    play: Arc<Mutex<Option<(String, String)>>>,
    /// Latest farm result (Build 3): consumed (taken) by the app.
    eval_res: Arc<Mutex<Option<EvalResult>>>,
    pub binary: String,
}

impl Engine {
    /// Locate a Stockfish binary: `$PGNREADER_ENGINE`, then `stockfish` on
    /// PATH, then the usual Homebrew/system locations.
    pub fn find_binary() -> Option<String> {
        if let Ok(p) = std::env::var("PGNREADER_ENGINE") {
            if std::path::Path::new(&p).is_file() {
                return Some(p);
            }
        }
        if let Ok(path) = std::env::var("PATH") {
            for dir in std::env::split_paths(&path) {
                let cand = dir.join("stockfish");
                if cand.is_file() {
                    return Some(cand.to_string_lossy().into_owned());
                }
            }
        }
        for p in [
            "/opt/homebrew/bin/stockfish",
            "/usr/local/bin/stockfish",
            "/usr/bin/stockfish",
        ] {
            if std::path::Path::new(p).is_file() {
                return Some(p.to_string());
            }
        }
        None
    }

    pub fn start(binary: &str) -> std::io::Result<Engine> {
        // Wire tracing (opt-in): `PGNREADER_ENGINE_TRACE=1 ./target/release/pgnreader`
        // logs EVERY UCI line in and out (with the engine's pid) to stderr —
        // the debugging aid that found the df9d3dd hang in one run. Off by
        // default (zero overhead in normal use).
        let trace = std::env::var("PGNREADER_ENGINE_TRACE").is_ok();
        let mut child = Command::new(binary)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        if trace {
            eprintln!("[engine] started pid {} ({binary})", child.id());
        }
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| std::io::Error::other("engine: no stdin"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| std::io::Error::other("engine: no stdout"))?;

        let info = Arc::new(Mutex::new(EngineInfo::default()));
        // Play-mode results: the latest bestmove for a `Msg::Play` request,
        // tagged with the FEN it was computed for (the app matches it against
        // the board's current FEN before playing).
        let play: Arc<Mutex<Option<(String, String)>>> = Arc::new(Mutex::new(None));
        // Farm results (Build 3): the latest score for a `Msg::Eval`
        // request, tagged with the FEN it was computed for.
        let eval_res: Arc<Mutex<Option<EvalResult>>> = Arc::new(Mutex::new(None));
        let (cmd_tx, cmd_rx) = mpsc::channel::<Msg>();
        let (line_tx, line_rx) = mpsc::channel::<FromEngine>();

        // Reader thread: forwards engine stdout lines.
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                match line {
                    Ok(l) => {
                        if trace {
                            eprintln!("[engine <-] {l}");
                        }
                        if line_tx.send(FromEngine::Line(l)).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            if trace {
                eprintln!("[engine] stdout closed (engine died?)");
            }
            let _ = line_tx.send(FromEngine::Died);
        });

        // Worker thread: owns the UCI state machine.
        let info_w = Arc::clone(&info);
        let play_w = Arc::clone(&play);
        let eval_w = Arc::clone(&eval_res);
        std::thread::spawn(move || {
            let _ = writeln!(stdin, "uci");
            let mut stdin = stdin;
            let mut ready = false;
            let mut pending: Option<(String, u32, u32)> = None;
            // True when `pending` is a PLAY request (bestmove goes to the
            // play channel) rather than an analysis (bestmove mirrors into
            // the snapshot).
            let mut pending_is_play = false;
            // True when `pending` is a FARM request (Build 3): the bestmove
            // arm routes the SCORE to the eval channel instead. The score
            // is read from the info snapshot at bestmove time (the engine
            // reports it on the last `info` line of the search).
            let mut pending_is_eval = false;
            // The depth a pending farm request was dispatched for (the
            // result carries it).
            let mut pending_eval_depth: u32 = 0;
            // The FEN the RUNNING search was dispatched for. Separate from
            // `pending` because a `Msg::Stop` (or a new request) clears
            // `pending` while the engine is still finishing the search —
            // the bestmove must still be taggable (see the bestmove arm).
            let mut search_fen: Option<String> = None;
            // Time budget (ms) for a pending PLAY request (`go movetime`);
            // `None` for analyses (`go depth`).
            let mut pending_play_ms: Option<u64> = None;
            // setoption requests received before the engine is ready are
            // queued and flushed at readyok (before any pending search).
            let mut pending_opts: Vec<(String, String)> = Vec::new();
            let mut searching = false;
            let mut died = false;

            // Send a UCI command to the engine, tracing it when enabled
            // (a plain fn: a closure would borrow `stdin` for the whole
            // scope and conflict with the final writes below).
            fn send_cmd(trace: bool, stdin: &mut std::process::ChildStdin, cmd: &str) {
                if trace {
                    eprintln!("[engine ->] {cmd}");
                }
                let _ = writeln!(stdin, "{cmd}");
            }
            macro_rules! send {
                ($cmd:expr) => {
                    send_cmd(trace, &mut stdin, &$cmd)
                };
            }
            while !died {
                // 1. drain engine output
                while let Ok(msg) = line_rx.try_recv() {
                    match msg {
                        FromEngine::Died => {
                            died = true;
                            break;
                        }
                        FromEngine::Line(line) => {
                            if line == "uciok" {
                                if !ready {
                                    send!("isready");
                                }
                            } else if line == "readyok" {
                                ready = true;
                                for (name, value) in pending_opts.drain(..) {
                                    send!(&format!("setoption name {} value {}", name, value));
                                }
                                if let Some((fen, depth, multipv)) = pending.take() {
                                    if multipv > 1 {
                                        let _ = writeln!(
                                            stdin,
                                            "setoption name MultiPV value {}",
                                            multipv
                                        );
                                    }
                                    send!(&format!("position fen {}", fen));
                                    match pending_play_ms.take() {
                                        // Play request: a TIME budget, so the
                                        // engine always answers in ~this long.
                                        Some(ms) => {
                                            send!(&format!("go movetime {}", ms));
                                        }
                                        None => {
                                            send!(&format!("go depth {}", depth));
                                        }
                                    }
                                    searching = true;
                                    search_fen = Some(fen.clone());
                                    let mut info = info_w.lock().unwrap();
                                    *info = EngineInfo {
                                        fen,
                                        ..Default::default()
                                    };
                                }
                            } else if searching && line.starts_with("info ") {
                                parse_info_line(&line, &info_w);
                            } else if searching && line.starts_with("bestmove") {
                                if pending_is_eval {
                                    // Farm result (Build 3): the score of the
                                    // dispatched search, tagged with its FEN
                                    // (the `search_fen` discipline — a Stop
                                    // or a new request must not drop it). The
                                    // snapshot holds the last info line's
                                    // score; a search that ended WITHOUT any
                                    // score (a mate-in-zero edge) reports
                                    // None fields, which the farm stores as
                                    // an analyzed-but-scoreless row.
                                    let snap = info_w.lock().unwrap().clone();
                                    if let Some(fen) = search_fen.as_ref() {
                                        *eval_w.lock().unwrap() = Some(EvalResult {
                                            fen: fen.clone(),
                                            depth: pending_eval_depth,
                                            score_cp: snap.score_cp,
                                            score_mate: snap.score_mate,
                                            wdl: snap.wdl,
                                        });
                                    }
                                    pending_is_eval = false;
                                    pending_is_play = false;
                                    searching = false;
                                    search_fen = None;
                                    continue;
                                }
                                let bm = line
                                    .split_whitespace()
                                    .nth(1)
                                    .filter(|m| *m != "(none)" && *m != "none")
                                    .map(String::from);
                                if let Some(bm) = bm {
                                    if pending_is_play {
                                        // Tag with the FEN the search was
                                        // DISPATCHED for (`search_fen`), not
                                        // the live `pending` slot: a Stop or
                                        // a new request can clear `pending`
                                        // before the bestmove lands, and the
                                        // old code then DROPPED the play
                                        // result — the user-visible
                                        // "engine is not responding" hang
                                        // (2026-12-28). The app matches the
                                        // tag against the board's current
                                        // FEN, so a result for a since-
                                        // changed position is correctly
                                        // discarded as stale there.
                                        if let Some(fen) = search_fen.as_ref() {
                                            *play_w.lock().unwrap() = Some((fen.clone(), bm));
                                        }
                                    } else {
                                        info_w.lock().unwrap().bestmove = Some(bm);
                                    }
                                }
                                pending_is_play = false;
                                searching = false;
                                search_fen = None;
                            }
                        }
                    }
                }
                if died {
                    break;
                }

                // 2. handle one queued command (with a small timeout so we
                //    keep draining engine output even when idle)
                match cmd_rx.recv_timeout(Duration::from_millis(10)) {
                    Ok(Msg::Analyze(fen, depth, multipv)) => {
                        // Flush any running search, then queue the new one.
                        send!("stop");
                        send!("isready");
                        pending = Some((fen, depth, multipv));
                        pending_is_play = false;
                        pending_is_eval = false;
                        pending_play_ms = None;
                    }
                    Ok(Msg::Eval(fen, depth)) => {
                        // Farm request (Build 3): same flush-and-queue path,
                        // but the SCORE lands in the eval channel and the
                        // search is bound by DEPTH (a stable eval, not a
                        // time budget — the farm runs unattended).
                        send!("stop");
                        send!("isready");
                        pending = Some((fen, depth, 1));
                        pending_is_play = false;
                        pending_is_eval = true;
                        pending_eval_depth = depth;
                        pending_play_ms = None;
                    }
                    Ok(Msg::Play(fen, millis)) => {
                        // Same flush-and-queue path as an analysis, but the
                        // bestmove lands in the play channel (see above) and
                        // the search is bound by TIME, not depth.
                        send!("stop");
                        send!("isready");
                        pending = Some((fen, 1, 1));
                        pending_is_play = true;
                        pending_is_eval = false;
                        pending_play_ms = Some(millis.max(1));
                    }
                    Ok(Msg::Stop) => {
                        send!("stop");
                        searching = false;
                        pending = None;
                        // NOTE: `search_fen`/`pending_is_play` deliberately
                        // survive — the engine may still deliver the
                        // bestmove for the dispatched search, and a play
                        // result tagged with it is what the app expects
                        // (it re-requests on a FEN mismatch anyway).
                    }
                    Ok(Msg::SetOption(name, value)) => {
                        if ready {
                            send!(&format!("setoption name {} value {}", name, value));
                        } else {
                            pending_opts.push((name, value));
                        }
                    }
                    Ok(Msg::Quit) => break,
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
                let _ = stdin.flush();
            }

            send!("quit");
            let _ = stdin.flush();
            let _ = child.kill();
            let _ = child.wait();
        });

        Ok(Engine {
            tx: Some(cmd_tx),
            info,
            play,
            eval_res,
            binary: binary.to_string(),
        })
    }

    /// Ask the engine to analyze `fen` at the given depth, reporting up to
    /// `multipv` candidate lines (1 = classic single-line analysis).
    pub fn analyze(&self, fen: &str, depth: u32, multipv: u32) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(Msg::Analyze(fen.to_string(), depth, multipv.max(1)));
        }
    }

    /// Ask the engine to PLAY: search `fen` for up to `millis` milliseconds
    /// and report the bestmove through [`Engine::take_play_result`] (not the
    /// analysis snapshot). Used by engine-play mode so a play search never
    /// disturbs the analysis view. A TIME budget (not a depth) keeps the
    /// reply prompt at any Skill Level.
    pub fn play(&self, fen: &str, millis: u64) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(Msg::Play(fen.to_string(), millis.max(1)));
        }
    }

    /// Ask the engine to EVAL for the farm (Build 3): search `fen` at a
    /// fixed depth and report the score through
    /// [`Engine::take_eval_result`] (not the analysis snapshot — the
    /// play-engine lesson: a farm request never shares a channel with the
    /// analysis loop). The result is tagged with the FEN it was computed
    /// for, so a stale answer is detectable.
    pub fn eval(&self, fen: &str, depth: u32) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(Msg::Eval(fen.to_string(), depth.max(1)));
        }
    }

    /// Take the latest farm result: `Some(EvalResult)` once the search
    /// completed, `None` otherwise (including after a take).
    pub fn take_eval_result(&self) -> Option<EvalResult> {
        self.eval_res.lock().unwrap().take()
    }

    /// Take the latest play-mode result: `Some((fen, uci_move))` once the
    /// search completed, `None` otherwise (including after a take).
    pub fn take_play_result(&self) -> Option<(String, String)> {
        self.play.lock().unwrap().take()
    }

    /// Stop the current search.
    pub fn stop(&self) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(Msg::Stop);
        }
    }

    /// Set a UCI spin option (e.g. `Threads`, `Hash`) on the running
    /// engine. Sent as `setoption name <name> value <value>`; Stockfish
    /// applies Threads/Hash on the fly.
    pub fn set_option(&self, name: &str, value: &str) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(Msg::SetOption(name.to_string(), value.to_string()));
        }
    }

    /// Snapshot of the latest evaluation.
    pub fn snapshot(&self) -> EngineInfo {
        self.info.lock().unwrap().clone()
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(Msg::Quit);
        }
    }
}

/// Parse a UCI `info` line into the shared info struct. Scores are converted
/// to White's perspective using the side to move from the FEN we sent.
/// MultiPV searches report one line per candidate (`multipv K`); each line
/// updates its own [`MultiPvLine`], and line 1 also mirrors into the
/// top-level fields (the eval bar and best-move arrow use those).
fn parse_info_line(line: &str, info: &Mutex<EngineInfo>) {
    let mut info = info.lock().unwrap();

    if let Some(d) = int_after(line, " depth ") {
        info.depth = d;
    }

    let white_to_move = info.fen.split(' ').nth(1).map(|t| t == "w").unwrap_or(true);

    let mut score_cp = None;
    let mut score_mate = None;
    if let Some(v) = signed_after(line, " score cp ") {
        score_cp = Some(if white_to_move { v } else { -v });
    } else if let Some(v) = signed_after(line, " score mate ") {
        score_mate = Some(if white_to_move { v } else { -v });
    }

    let mut pv: Option<Vec<String>> = None;
    if let Some(pv_pos) = line.find(" pv ") {
        pv = Some(
            line[pv_pos + 4..]
                .split_whitespace()
                .map(String::from)
                .collect(),
        );
    }

    // Win/draw/loss (per-mille) — only present with UCI_ShowWDL on; the
    // engine reports them for the side to move, so flip for Black.
    let mut wdl = None;
    if let Some((w, d, l)) = wdl_after(line) {
        wdl = Some(if white_to_move { (w, d, l) } else { (l, d, w) });
    }

    // MultiPV line index (engines omit the keyword for the single line).
    let k = int_after(line, " multipv ").unwrap_or(1).max(1) as usize;
    while info.lines.len() < k {
        info.lines.push(MultiPvLine::default());
    }
    {
        let l = &mut info.lines[k - 1];
        if score_cp.is_some() || score_mate.is_some() {
            l.score_cp = score_cp;
            l.score_mate = score_mate;
        }
        if let Some(p) = &pv {
            l.bestmove = p.first().cloned();
            l.pv = p.clone();
        }
        if let Some(w) = wdl {
            l.wdl = Some(w);
        }
    }

    // Line 1 mirrors into the top-level fields (classic single-line layout).
    if k == 1 {
        if score_cp.is_some() || score_mate.is_some() {
            info.score_cp = score_cp;
            info.score_mate = score_mate;
        }
        if let Some(p) = pv {
            info.pv = p;
        }
        if let Some(w) = wdl {
            info.wdl = Some(w);
        }
    }
}

/// Parse the three per-mille win/draw/loss integers after " wdl " (only
/// present when the engine's `UCI_ShowWDL` option is on).
fn wdl_after(line: &str) -> Option<(i32, i32, i32)> {
    let pos = line.find(" wdl ")? + " wdl ".len();
    let mut it = line[pos..].split_whitespace();
    let w = it.next()?.parse().ok()?;
    let d = it.next()?.parse().ok()?;
    let l = it.next()?.parse().ok()?;
    Some((w, d, l))
}

/// Parse the integer following a space-delimited keyword, e.g.
/// int_after("info depth 12 ...", " depth ") == Some(12). The surrounding
/// spaces avoid matching "seldepth" when looking for " depth ".
fn int_after(line: &str, keyword: &str) -> Option<u32> {
    let pos = line.find(keyword)? + keyword.len();
    line[pos..].split_whitespace().next()?.parse().ok()
}

/// Like [`int_after`], but for signed values (scores can be negative).
fn signed_after(line: &str, keyword: &str) -> Option<i32> {
    let pos = line.find(keyword)? + keyword.len();
    line[pos..].split_whitespace().next()?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn score_text_and_fraction() {
        let cp = EngineInfo {
            score_cp: Some(124),
            ..Default::default()
        };
        assert_eq!(cp.score_text().unwrap(), "+1.24");
        assert!(cp.white_fraction().unwrap() > 0.5);

        let neg = EngineInfo {
            score_cp: Some(-40),
            ..Default::default()
        };
        assert_eq!(neg.score_text().unwrap(), "-0.40");

        let mate = EngineInfo {
            score_mate: Some(3),
            ..Default::default()
        };
        assert_eq!(mate.score_text().unwrap(), "M3");
        assert_eq!(mate.white_fraction().unwrap(), 1.0);
    }

    /// MultiPV `info`-line parsing: each `multipv K` line updates its own
    /// entry, line 1 mirrors into the top-level fields, scores stay in
    /// White's perspective, and each line's best move comes from its PV.
    #[test]
    fn parses_multipv_info_lines() {
        let white_to_move = "rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1";
        let info = Mutex::new(EngineInfo {
            fen: white_to_move.to_string(),
            ..Default::default()
        });
        parse_info_line(
            "info depth 10 seldepth 12 multipv 1 score cp 30 nodes 1 pv e2e4 e7e5",
            &info,
        );
        parse_info_line(
            "info depth 10 seldepth 11 multipv 2 score cp -40 nodes 2 pv d2d4 d7d5",
            &info,
        );
        parse_info_line(
            "info depth 10 seldepth 13 multipv 3 score mate 2 nodes 3 pv g1f3 e7e5",
            &info,
        );
        {
            let snap = info.lock().unwrap();
            assert_eq!(snap.lines.len(), 3);
            assert_eq!(snap.lines[0].score_cp, Some(30));
            assert_eq!(snap.lines[1].score_cp, Some(-40));
            assert_eq!(snap.lines[2].score_mate, Some(2));
            assert_eq!(snap.lines[1].bestmove.as_deref(), Some("d2d4"));
            assert_eq!(snap.lines[2].score_text().unwrap(), "M2");
            // line 1 mirrors into the top-level fields
            assert_eq!(snap.score_cp, Some(30));
            assert_eq!(snap.pv.first().map(String::as_str), Some("e2e4"));
            assert_eq!(snap.depth, 10);
        }

        // Black to move: engine scores flip to White's perspective.
        let black_to_move = "rnbqkbnr/pppppppp/8/8/4P3/8/PPPP1PPP/RNBQKBNR b KQkq - 0 1";
        let info = Mutex::new(EngineInfo {
            fen: black_to_move.to_string(),
            ..Default::default()
        });
        parse_info_line("info depth 8 multipv 1 score cp 25 pv e7e5", &info);
        let snap = info.lock().unwrap();
        assert_eq!(snap.score_cp, Some(-25), "black-to-move cp must flip");
        assert_eq!(snap.lines[0].score_cp, Some(-25));

        // A single-line search (no `multipv` keyword) still fills `lines`
        // with the mirroring entry.
        let info = Mutex::new(EngineInfo {
            fen: white_to_move.to_string(),
            ..Default::default()
        });
        parse_info_line("info depth 5 score cp 12 pv e2e4", &info);
        let snap = info.lock().unwrap();
        assert_eq!(snap.lines.len(), 1);
        assert_eq!(snap.lines[0].bestmove.as_deref(), Some("e2e4"));
    }

    /// WDL parsing: per-mille win/draw/loss land on the line and (for the
    /// first line) the top level, are normalized to White's perspective, and
    /// render as percentages.
    #[test]
    fn parses_wdl_from_info_lines() {
        let white_to_move = "rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1";
        let info = Mutex::new(EngineInfo {
            fen: white_to_move.to_string(),
            ..Default::default()
        });
        parse_info_line(
            "info depth 10 multipv 1 score cp 24 wdl 46 947 7 nodes 1 pv e2e4 e7e5",
            &info,
        );
        {
            let snap = info.lock().unwrap();
            assert_eq!(snap.wdl, Some((46, 947, 7)));
            assert_eq!(snap.lines[0].wdl, Some((46, 947, 7)));
            assert_eq!(snap.wdl_text().unwrap(), "4.6% / 94.7% / 0.7%");
        }

        // Black to move: the engine reports for the side to move, so W/L swap.
        let black_to_move = "rnbqkbnr/pppppppp/8/8/4P3/8/PPPP1PPP/RNBQKBNR b KQkq - 0 1";
        let info = Mutex::new(EngineInfo {
            fen: black_to_move.to_string(),
            ..Default::default()
        });
        parse_info_line(
            "info depth 8 multipv 1 score cp 24 wdl 46 947 7 pv e7e5",
            &info,
        );
        let snap = info.lock().unwrap();
        assert_eq!(snap.wdl, Some((7, 947, 46)), "black-to-move WDL flips");

        // No `wdl` keyword (UCI_ShowWDL off) leaves it None.
        let info = Mutex::new(EngineInfo {
            fen: white_to_move.to_string(),
            ..Default::default()
        });
        parse_info_line("info depth 5 score cp 12 pv e2e4", &info);
        assert!(info.lock().unwrap().wdl.is_none());
    }

    /// Integration test: requires a Stockfish binary; skipped otherwise.
    #[test]
    fn engine_returns_bestmove_and_eval() {
        let Some(binary) = Engine::find_binary() else {
            eprintln!("SKIP: no stockfish binary found");
            return;
        };
        let engine = Engine::start(&binary).expect("start engine");
        let startfen = "rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1";
        engine.analyze(startfen, 10, 1);

        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        loop {
            let snap = engine.snapshot();
            if snap.bestmove.is_some() && snap.depth >= 6 {
                assert_eq!(snap.fen, startfen);
                assert!(snap.score_cp.is_some() || snap.score_mate.is_some());
                // opening book-free best move at depth 10 is one of the 20
                assert!(snap.bestmove.as_deref().unwrap().len() >= 4);
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "engine timed out: {:?}",
                snap
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Integration test (skip-if-no-binary): setoption (Threads/Hash/Skill
    /// Level) on a running engine must not disturb the UCI state machine —
    /// the next search still completes with a bestmove and eval.
    #[test]
    fn engine_accepts_uci_options() {
        let Some(binary) = Engine::find_binary() else {
            eprintln!("SKIP: no stockfish binary found");
            return;
        };
        let engine = Engine::start(&binary).expect("start engine");
        // Sent right after start: the worker must queue them until readyok.
        engine.set_option("Threads", "2");
        engine.set_option("Hash", "64");
        // Stockfish 19 exposes "Skill Level" (spin, 0..=20, default 20).
        engine.set_option("Skill Level", "5");
        let startfen = "rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1";
        engine.analyze(startfen, 8, 1);

        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        loop {
            let snap = engine.snapshot();
            if snap.bestmove.is_some() && snap.depth >= 6 {
                assert_eq!(snap.fen, startfen);
                assert!(snap.score_cp.is_some() || snap.score_mate.is_some());
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "engine timed out after setoption: {:?}",
                snap
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// REGRESSION (user-reported play-mode hang, 2026-12-28): a PLAY
    /// request whose `pending` slot is cleared before the bestmove lands
    /// (a `Msg::Stop`, or any new request) must STILL deliver the result to
    /// the play channel, tagged with the FEN the search was dispatched for.
    /// The old code tagged with the live `pending` fen — `None` after a
    /// Stop — and silently DROPPED the play bestmove: "engine thinking…"
    /// forever. Drives the real engine: play, then immediately Stop, then
    /// require the result.
    #[test]
    fn play_result_survives_a_stop_before_the_bestmove() {
        let Some(binary) = Engine::find_binary() else {
            eprintln!("SKIP: no stockfish binary found");
            return;
        };
        let engine = Engine::start(&binary).expect("start engine");
        let startfen = "rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1";
        engine.play(startfen, 300);
        // Clear `pending` while the search runs — the exact race that ate
        // the result. (A real `stop` also cancels the search in Stockfish;
        // the point is the worker's BOOKKEEPING: the result must be
        // taggable and deliverable, and a re-request after a cancel must
        // work — see the second half below.)
        engine.stop();
        // Re-request (what the app does on a FEN change / stale result):
        // this MUST reply even though a Stop crossed the first request.
        engine.play(startfen, 300);
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        loop {
            if let Some((fen, uci)) = engine.take_play_result() {
                assert_eq!(
                    fen, startfen,
                    "the result is tagged with the dispatched FEN"
                );
                assert!(!uci.is_empty());
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "play result never landed after a crossed Stop"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Integration test (skip-if-no-binary): with `UCI_ShowWDL` on, the
    /// engine reports per-mille win/draw/loss summing to ~1000.
    #[test]
    fn engine_show_wdl_reports_wdl() {
        let Some(binary) = Engine::find_binary() else {
            eprintln!("SKIP: no stockfish binary found");
            return;
        };
        let engine = Engine::start(&binary).expect("start engine");
        engine.set_option("UCI_ShowWDL", "true");
        let startfen = "rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1";
        engine.analyze(startfen, 8, 1);

        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        loop {
            let snap = engine.snapshot();
            if snap.bestmove.is_some() && snap.depth >= 6 {
                let (w, d, l) = snap.wdl.expect("wdl present with UCI_ShowWDL on");
                let sum = w + d + l;
                assert!(
                    (990..=1010).contains(&sum),
                    "wdl should sum to ~1000 per-mille, got {sum} ({w}/{d}/{l})"
                );
                assert!(snap.wdl_text().is_some());
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "engine timed out: {:?}",
                snap
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Integration test (skip-if-no-binary): MultiPV searches report all
    /// candidate lines — each with a score, a PV, and its own best move —
    /// while the top-level fields keep mirroring line 1.
    #[test]
    fn engine_multipv_returns_all_lines() {
        let Some(binary) = Engine::find_binary() else {
            eprintln!("SKIP: no stockfish binary found");
            return;
        };
        let engine = Engine::start(&binary).expect("start engine");
        let startfen = "rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1";
        engine.analyze(startfen, 10, 3);

        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        loop {
            let snap = engine.snapshot();
            if snap.bestmove.is_some() && snap.depth >= 6 {
                assert_eq!(snap.fen, startfen);
                // Stockfish reports exactly one `info` line per MultiPV index
                // at the final depth (and a single `bestmove` line); by the
                // time the bestmove arrives, all three lines must be in.
                assert_eq!(
                    snap.lines.len(),
                    3,
                    "MultiPV 3 must report exactly 3 lines, got {}",
                    snap.lines.len()
                );
                for (i, l) in snap.lines.iter().enumerate() {
                    assert!(
                        l.score_cp.is_some() || l.score_mate.is_some(),
                        "line {} missing score",
                        i + 1
                    );
                    assert!(!l.pv.is_empty(), "line {} missing PV", i + 1);
                    assert!(l.bestmove.is_some(), "line {} missing best move", i + 1);
                }
                // Stockfish's top lines from the start position at depth 6+
                // are all distinct opening moves.
                let firsts: Vec<&str> = snap
                    .lines
                    .iter()
                    .filter_map(|l| l.bestmove.as_deref())
                    .collect();
                assert!(
                    firsts.windows(2).all(|w| w[0] != w[1]),
                    "MultiPV lines should differ: {:?}",
                    firsts
                );
                // Top level still mirrors line 1.
                assert_eq!(snap.bestmove.as_deref(), snap.lines[0].bestmove.as_deref());
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "engine timed out: {:?}",
                snap
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}
