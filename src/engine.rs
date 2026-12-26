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
}

impl EngineInfo {
    /// Human-readable score, e.g. "+1.24", "-0.40", "M5", "-M3".
    pub fn score_text(&self) -> Option<String> {
        if let Some(m) = self.score_mate {
            return Some(if m > 0 {
                format!("M{}", m)
            } else {
                format!("-M{}", -m)
            });
        }
        self.score_cp.map(|cp| format!("{:+.2}", cp as f32 / 100.0))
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
    Analyze(String, u32),
    Stop,
    Quit,
}

enum FromEngine {
    Line(String),
    Died,
}

/// Handle to a running UCI engine. Dropping it shuts the process down.
pub struct Engine {
    tx: Option<mpsc::Sender<Msg>>,
    info: Arc<Mutex<EngineInfo>>,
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
        let mut child = Command::new(binary)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| std::io::Error::other("engine: no stdin"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| std::io::Error::other("engine: no stdout"))?;

        let info = Arc::new(Mutex::new(EngineInfo::default()));
        let (cmd_tx, cmd_rx) = mpsc::channel::<Msg>();
        let (line_tx, line_rx) = mpsc::channel::<FromEngine>();

        // Reader thread: forwards engine stdout lines.
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                match line {
                    Ok(l) => {
                        if line_tx.send(FromEngine::Line(l)).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            let _ = line_tx.send(FromEngine::Died);
        });

        // Worker thread: owns the UCI state machine.
        let info_w = Arc::clone(&info);
        std::thread::spawn(move || {
            let _ = writeln!(stdin, "uci");
            let mut stdin = stdin;
            let mut ready = false;
            let mut pending: Option<(String, u32)> = None;
            let mut searching = false;
            let mut died = false;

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
                                    let _ = writeln!(stdin, "isready");
                                }
                            } else if line == "readyok" {
                                ready = true;
                                if let Some((fen, depth)) = pending.take() {
                                    let _ = writeln!(stdin, "position fen {}", fen);
                                    let _ = writeln!(stdin, "go depth {}", depth);
                                    searching = true;
                                    let mut info = info_w.lock().unwrap();
                                    *info = EngineInfo {
                                        fen,
                                        ..Default::default()
                                    };
                                }
                            } else if searching && line.starts_with("info ") {
                                parse_info_line(&line, &info_w);
                            } else if searching && line.starts_with("bestmove") {
                                let bm = line
                                    .split_whitespace()
                                    .nth(1)
                                    .filter(|m| *m != "(none)" && *m != "none")
                                    .map(String::from);
                                if let Some(bm) = bm {
                                    info_w.lock().unwrap().bestmove = Some(bm);
                                }
                                searching = false;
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
                    Ok(Msg::Analyze(fen, depth)) => {
                        // Flush any running search, then queue the new one.
                        let _ = writeln!(stdin, "stop");
                        let _ = writeln!(stdin, "isready");
                        pending = Some((fen, depth));
                    }
                    Ok(Msg::Stop) => {
                        let _ = writeln!(stdin, "stop");
                        searching = false;
                        pending = None;
                    }
                    Ok(Msg::Quit) => break,
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
                let _ = stdin.flush();
            }

            let _ = writeln!(stdin, "quit");
            let _ = stdin.flush();
            let _ = child.kill();
            let _ = child.wait();
        });

        Ok(Engine {
            tx: Some(cmd_tx),
            info,
            binary: binary.to_string(),
        })
    }

    /// Ask the engine to analyze `fen` at the given depth.
    pub fn analyze(&self, fen: &str, depth: u32) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(Msg::Analyze(fen.to_string(), depth));
        }
    }

    /// Stop the current search.
    pub fn stop(&self) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(Msg::Stop);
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
fn parse_info_line(line: &str, info: &Mutex<EngineInfo>) {
    let mut info = info.lock().unwrap();

    if let Some(d) = int_after(line, " depth ") {
        info.depth = d;
    }

    let white_to_move = info.fen.split(' ').nth(1).map(|t| t == "w").unwrap_or(true);

    if let Some(v) = signed_after(line, " score cp ") {
        info.score_cp = Some(if white_to_move { v } else { -v });
        info.score_mate = None;
    } else if let Some(v) = signed_after(line, " score mate ") {
        info.score_mate = Some(if white_to_move { v } else { -v });
        info.score_cp = None;
    }

    if let Some(pv_pos) = line.find(" pv ") {
        info.pv = line[pv_pos + 4..]
            .split_whitespace()
            .map(String::from)
            .collect();
    }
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

    /// Integration test: requires a Stockfish binary; skipped otherwise.
    #[test]
    fn engine_returns_bestmove_and_eval() {
        let Some(binary) = Engine::find_binary() else {
            eprintln!("SKIP: no stockfish binary found");
            return;
        };
        let engine = Engine::start(&binary).expect("start engine");
        let startfen = "rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1";
        engine.analyze(startfen, 10);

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
}
