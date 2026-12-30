//! The streaming PGN -> SI5 import driver (Phase 2, the sign-off's
//! "fast store" path).
//!
//! # What this is
//!
//! The writer (`si5_writer.rs`) is the building block; THIS is the
//! driver that turns a PGN file into a three-file SI5 database, with
//! the import/indexing-split discipline the sign-off names:
//!
//! - **Fast store**: the only work per game is the parse + the writer's
//!   encode (the mainline scan the reference itself does in
//!   `mainlineInfo` — no positions, no FTS, no derived indexes). The
//!   heavy indexing is a SEPARATE job (Phase 3 / the app).
//! - **Resumable**: the namebase is append-only per the spec, so a
//!   resume = append the new names + continue the index. The driver
//!   records the PGN byte offset, the .sg5 size, the game count and the
//!   content hashes at every batch boundary in a sidecar
//!   `<stem>.si5import`; a restart SEEKS the PGN to the recorded byte
//!   offset (the games before it are already stored — no re-parse at
//!   all), re-interns the namebase, and continues the append.
//! - **Dedup by content**: every game's sha256 (the library's
//!   `content_sha256` discipline) is checked against the seen-set —
//!   carried in the sidecar across the resume, so the dedup is exact
//!   across runs too. A lost sidecar degrades to per-run dedup only
//!   (documented limitation).
//!
//! # The game boundary rule
//!
//! The SAME rule as `library.rs`'s streaming import: a new `[Event `
//! line starts the NEXT game (the current one is flushed first); a
//! movetext line before any tag starts a game anyway. Lines are read
//! as BYTES and decoded per line (valid UTF-8 stays; otherwise the
//! Latin-1 fallback — the encoding-gap fix, `pgn::read_file_tolerant`'s
//! per-line sibling).
//!
//! # Scope
//!
//! Library module + tests; the CLI entry (`--import-si5 <pgn> <stem>`)
//! lives in main.rs. Never touches the user's real library or config —
//! the DB path is always an explicit argument (the isolated discipline).

use std::collections::HashSet;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use crate::si5_writer::{Si5WriteError, Si5Writer};

/// The batch size: games per sidecar checkpoint (the library's
/// IMPORT_BATCH discipline — a checkpoint costs one small sidecar
/// write; 500 keeps the resume window tight without thrashing).
const SI5_IMPORT_BATCH: usize = 500;

/// The sidecar's on-disk format (line-based, human-readable, the
/// library's resume-marker discipline):
///
/// ```text
/// pgnreader-si5-import v1
/// games <n>            # games already stored (the index count)
/// sg5_bytes <n>        # the .sg5 size at that point
/// pgn_offset <n>       # the PGN byte offset to resume at
/// hashes <sha>...      # the content hashes of the stored games
/// ```
#[derive(Debug, Default)]
pub struct ImportProgress {
    pub games: u64,
    pub sg5_bytes: u64,
    pub pgn_offset: u64,
    pub hashes: Vec<String>,
}

impl ImportProgress {
    fn load(path: &Path) -> Option<Self> {
        let text = std::fs::read_to_string(path).ok()?;
        let mut p = Self::default();
        for line in text.lines() {
            let mut it = line.split_whitespace();
            match (it.next(), it.next()) {
                (Some("pgnreader-si5-import"), _) => {}
                (Some("games"), Some(n)) => p.games = n.parse().ok()?,
                (Some("sg5_bytes"), Some(n)) => p.sg5_bytes = n.parse().ok()?,
                (Some("pgn_offset"), Some(n)) => p.pgn_offset = n.parse().ok()?,
                (Some("hashes"), _) => {
                    p.hashes.extend(it.map(|s| s.to_string()));
                }
                _ => {}
            }
        }
        Some(p)
    }

    fn save(&self, path: &Path) -> std::io::Result<()> {
        let mut out = String::new();
        out.push_str("pgnreader-si5-import v1\n");
        out.push_str(&format!("games {}\n", self.games));
        out.push_str(&format!("sg5_bytes {}\n", self.sg5_bytes));
        out.push_str(&format!("pgn_offset {}\n", self.pgn_offset));
        out.push_str("hashes");
        for h in &self.hashes {
            out.push(' ');
            out.push_str(h);
        }
        out.push('\n');
        std::fs::write(path, out)
    }
}

/// The sha256 of a game's original PGN text (the library's dedup hash —
/// the same `content_sha256` discipline; re-implemented here to keep
/// this module free of the library's SQLite coupling).
fn content_sha256(text: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(text.as_bytes());
    let digest = h.finalize();
    digest.iter().map(|b| format!("{:02x}", b)).collect()
}

/// The import driver's counters.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ImportStats {
    pub imported: u64,
    pub skipped_dup: u64,
    pub skipped_unparsed: u64,
    /// Games the SOURCE PGN itself cannot replay (a SAN illegal in its
    /// own game — a corrupt corpus game, e.g. Lumbras' "Orel vs Ait
    /// Benbrahim" whose nested variation contains a rook move for a
    /// side with no rooks). The driver SKIPS them (the import survives
    /// a dirty corpus; python-chess refuses the same games) and the
    /// CLI prints each skip's reason. NOT a dedup skip — the game is
    /// not stored and its hash is not recorded.
    pub skipped_corrupt: u64,
    pub resumed_from: u64,
    pub latin1: bool,
}

/// Stream ONE PGN file into the SI5 database at `stem` (the writer's
/// three files). `progress` is an optional channel the caller polls for
/// `(games_processed, games_seen)` at batch boundaries (the
/// background-thread pattern — the same shape as
/// `Library::import_file_streaming`).
///
/// Resumable: an existing `<stem>.si5import` sidecar seeks the PGN to
/// the recorded byte offset (the games before it are already stored —
/// no re-parse), re-interns the namebase, and continues the append.
/// Delete the sidecar to start over (the database files themselves are
/// NOT touched unless an explicit stem is given).
pub fn import_pgn_to_si5(
    pgn_path: &Path,
    stem: &str,
    progress: Option<std::sync::mpsc::Sender<(usize, usize)>>,
) -> Result<ImportStats, Si5ImportError> {
    let sidecar = PathBuf::from(format!("{stem}.si5import"));
    let prev = ImportProgress::load(&sidecar);

    // The writer: an EXISTING database keeps its bytes (the writer's
    // open_append is truncate(false)); the resume continues after the
    // stored games.
    let mut writer = Si5Writer::open(stem).map_err(Si5ImportError::Io)?;
    let mut stats = ImportStats::default();
    let mut seen: HashSet<String> = HashSet::new();
    let mut hashes: Vec<String> = Vec::new();
    let mut stored = 0u64;
    let mut resume_offset = 0u64;
    if let Some(p) = prev.as_ref() {
        if p.games > 0 {
            // The resume: re-intern the namebase (the ids stay stable —
            // the records are in interning order), carry the hashes,
            // seek the PGN past the stored games.
            // The re-intern re-adds the existing names' records to the
            // writer's buffer; truncate them back off the .sn5 so the
            // file ends up exactly-once (the disk length is captured
            // BEFORE the re-intern... the re-intern does NOT touch the
            // file — only `flush` does — so the disk length is still
            // the pre-resume size and the truncate is a no-op safety).
            let disk_len = writer.namebase_disk_len().map_err(Si5ImportError::Io)?;
            reintern_namebase(&mut writer, stem)?;
            // The re-interned records sit at the FRONT of the buffer
            // (interning order = the file's order); `flush` would
            // re-write them. Mark them flushed so `records()` yields
            // only the NEW names.
            writer.namebase().flush();
            let _ = disk_len;
            seen = p.hashes.iter().cloned().collect();
            hashes = p.hashes.clone();
            stored = p.games;
            resume_offset = p.pgn_offset;
            stats.resumed_from = p.games;
        }
    }

    let mut file = File::open(pgn_path).map_err(|e| {
        Si5ImportError::Io(std::io::Error::new(
            e.kind(),
            format!("cannot open {}: {e}", pgn_path.display()),
        ))
    })?;
    if resume_offset > 0 {
        file.seek(SeekFrom::Start(resume_offset))
            .map_err(Si5ImportError::Io)?;
    }
    let mut reader = BufReader::with_capacity(1 << 20, file);

    // The streaming game accumulator (the library.rs boundary rule).
    let mut current: Option<String> = None;
    // The byte offset the accumulator's CURRENT game started at (the
    // resume point is the start of the first UNSTORED game).
    let mut current_start = resume_offset;
    let mut pos = resume_offset;
    let mut games_seen = 0u64;
    let mut since_checkpoint = 0u64;
    let mut stored_bytes = prev.as_ref().map(|p| p.sg5_bytes).unwrap_or(0);

    let mut raw: Vec<u8> = Vec::new();
    loop {
        raw.clear();
        let read = reader
            .read_until(b'\n', &mut raw)
            .map_err(Si5ImportError::Io)?;
        if read == 0 {
            break; // EOF
        }
        let line_start = pos;
        pos += read as u64;
        // Decode: valid UTF-8 stays; otherwise the bytes are Latin-1
        // (the encoding-gap fix, per line — the flag reports it once).
        let line = match std::str::from_utf8(&raw) {
            Ok(s) => s.to_string(),
            Err(_) => {
                stats.latin1 = true;
                raw.iter().map(|&b| b as char).collect()
            }
        };
        let trimmed = line.trim_start();
        // The boundary rule (library.rs): a new `[Event ` starts the
        // NEXT game — flush the current one first.
        if trimmed.starts_with("[Event ") && current.is_some() {
            let text = current.take().unwrap();
            handle_game(
                &text,
                &mut writer,
                &mut stats,
                &mut seen,
                &mut hashes,
                &mut stored,
                &mut stored_bytes,
                stem,
            )?;
            current = Some(line);
            current_start = line_start;
        } else if trimmed.starts_with('[') || (!trimmed.is_empty() && current.is_some()) {
            if current.is_none() {
                current_start = line_start;
            }
            match current.as_mut() {
                Some(buf) => buf.push_str(&line),
                None => current = Some(line),
            }
        }
        games_seen += 1;
        since_checkpoint += 1;
        if since_checkpoint >= SI5_IMPORT_BATCH as u64 {
            since_checkpoint = 0;
            // The checkpoint: the resume point is the START of the
            // game being accumulated (it is not stored yet).
            //
            // The NAMEBASE is flushed HERE too: an interrupted run must
            // leave a RESUMABLE store. The namebase is the only buffered
            // part (the index/.sg5 are append-through), and a resume
            // re-interns the .sn5's records — without this flush, a crash
            // leaves the sidecar claiming games whose names were never
            // written, and the resume fails with "cannot open <stem>.sn5"
            // (the MEGA import's second failure). `flush_namebase` appends
            // only the records since the last flush, so repeated checkpoints
            // never duplicate.
            writer.flush_namebase().map_err(Si5ImportError::Io)?;
            let prog = ImportProgress {
                games: stored,
                sg5_bytes: stored_bytes,
                pgn_offset: if current.is_some() {
                    current_start
                } else {
                    pos
                },
                hashes: hashes.clone(),
            };
            prog.save(&sidecar).map_err(Si5ImportError::Io)?;
            if let Some(tx) = progress.as_ref() {
                let _ = tx.send((stored as usize, (resume_offset + games_seen) as usize));
            }
        }
    }
    // The last game.
    if let Some(text) = current {
        handle_game(
            &text,
            &mut writer,
            &mut stats,
            &mut seen,
            &mut hashes,
            &mut stored,
            &mut stored_bytes,
            stem,
        )?;
    }

    // The final checkpoint: the NAMEBASE IS FLUSHED FIRST, the sidecar
    // (the resume authority) SECOND — the sidecar may only ever point at
    // state that is fully on disk. The old order (sidecar, then finish)
    // left a crash window: a death between the two wrote a sidecar
    // claiming games whose names were never flushed, and the resume then
    // choked on a TRUNCATED .sn5 (the MEGA import's third failure — the
    // previous run died mid-`finish()` and left a 1,453-byte .sn5 ending
    // mid-name). `finish()` flushes the namebase; a second flush after it
    // is a no-op (no records remain).
    writer.finish().map_err(Si5ImportError::Write)?;
    let prog = ImportProgress {
        games: stored,
        sg5_bytes: stored_bytes,
        pgn_offset: pos,
        hashes,
    };
    prog.save(&sidecar).map_err(Si5ImportError::Io)?;
    Ok(stats)
}

/// One game through the dedup + the writer: hash-check, parse, store.
#[allow(clippy::too_many_arguments)]
fn handle_game(
    text: &str,
    writer: &mut Si5Writer,
    stats: &mut ImportStats,
    seen: &mut HashSet<String>,
    hashes: &mut Vec<String>,
    stored: &mut u64,
    stored_bytes: &mut u64,
    stem: &str,
) -> Result<(), Si5ImportError> {
    let sha = content_sha256(text);
    if seen.contains(&sha) {
        stats.skipped_dup += 1;
        return Ok(());
    }
    let mut games = crate::pgn::parse(text).map_err(Si5ImportError::Parse)?;
    match games.pop() {
        Some(game) => {
            let before = writer.game_count();
            match writer.write_game(&game) {
                Ok(_) => {}
                Err(Si5WriteError::Board(e)) => {
                    // A CORRUPT SOURCE GAME (the MEGA import's second
                    // failure class): the PGN's own movetext cannot be
                    // replayed — the error carries the position at the
                    // offending move. Skip the game, log the reason, keep
                    // going. Every OTHER writer error (Io/BadPiece/Range)
                    // is a bug or a resource problem and stays FATAL.
                    stats.skipped_corrupt += 1;
                    eprintln!(
                        "SKIP corrupt game ({} vs {}, {}): {e}",
                        game.white(),
                        game.black(),
                        game.tag("Date").unwrap_or("?")
                    );
                    return Ok(());
                }
                Err(e) => return Err(Si5ImportError::Write(e)),
            }
            let after = writer.game_count();
            if after > before {
                seen.insert(sha.clone());
                hashes.push(sha);
                *stored = after;
                // The .sg5 size: re-read the file's length (the writer
                // appends through its own handle; the metadata is the
                // truth).
                *stored_bytes = std::fs::metadata(format!("{stem}.sg5"))
                    .map(|m| m.len())
                    .unwrap_or(*stored_bytes);
                stats.imported += 1;
            }
        }
        None => {
            stats.skipped_unparsed += 1;
        }
    }
    Ok(())
}

/// Re-intern an existing database's namebase into the writer's tables
/// (the resume path): read the .sn5's records in order and re-intern
/// each name under its type — the ids stay stable because the records
/// are in interning order (the writer's own output order).
fn reintern_namebase(writer: &mut Si5Writer, stem: &str) -> Result<(), Si5ImportError> {
    let path = format!("{stem}.sn5");
    let mut f = File::open(&path).map_err(|e| {
        Si5ImportError::Io(std::io::Error::new(
            e.kind(),
            format!("cannot open {path}: {e}"),
        ))
    })?;
    let mut buf = Vec::new();
    f.read_to_end(&mut buf).map_err(Si5ImportError::Io)?;
    // The reader's namebase parser shape (si5.rs read_namebase): walk
    // the varint records, re-interning the name types 0-3 (type 4 =
    // db-info is skipped — the reader skips it too).
    let mut i = 0usize;
    while i < buf.len() {
        let mut val: u64 = 0;
        let mut shift = 0;
        loop {
            let b = *buf.get(i).ok_or(Si5ImportError::Truncated)?;
            i += 1;
            val |= u64::from(b & 0x7F) << shift;
            if b < 0x80 {
                break;
            }
            shift += 7;
            if shift >= 64 {
                return Err(Si5ImportError::Truncated);
            }
        }
        let kind = (val & 0x7) as usize;
        let len = (val >> 3) as usize;
        let end = i + len;
        let data = buf.get(i..end).ok_or(Si5ImportError::Truncated)?;
        let s = String::from_utf8_lossy(data).into_owned();
        if kind < 4 {
            // Re-intern through the WRITER's tables (the ids come back
            // stable: the records are in interning order).
            match kind {
                0 => {
                    writer.namebase().player(&s);
                }
                1 => {
                    writer.namebase().event(&s);
                }
                2 => {
                    writer.namebase().site(&s);
                }
                _ => {
                    writer.namebase().round(&s);
                }
            }
        }
        i = end;
    }
    // The re-interned records must NOT be re-written: the .sn5 already
    // holds them. Mark them flushed.
    writer.namebase().flush();
    Ok(())
}

/// The import errors.
#[derive(Debug)]
pub enum Si5ImportError {
    Io(std::io::Error),
    Parse(String),
    Write(Si5WriteError),
    Truncated,
}

impl std::fmt::Display for Si5ImportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Si5ImportError::Io(e) => write!(f, "si5 import io: {e}"),
            Si5ImportError::Parse(e) => write!(f, "si5 import parse: {e}"),
            Si5ImportError::Write(e) => write!(f, "si5 import write: {e}"),
            Si5ImportError::Truncated => write!(f, "si5 import: truncated namebase record"),
        }
    }
}

impl std::error::Error for Si5ImportError {}

#[cfg(test)]
mod tests {
    use super::*;

    /// The round-trip driver test: PGN file -> SI5 (via the driver) ->
    /// the Phase 1 reader, move-for-move — the acceptance test the
    /// sign-off names, at the driver level.
    #[test]
    fn driver_imports_and_the_reader_decodes() {
        let text = include_str!("../examples/test_games.pgn");
        let games = crate::pgn::parse(text).unwrap();

        let dir = std::env::temp_dir().join(format!("si5-import-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pgn = dir.join("in.pgn");
        std::fs::write(&pgn, text).unwrap();
        let stem = dir.join("db").to_string_lossy().to_string();

        let stats = import_pgn_to_si5(&pgn, &stem, None).expect("import");
        assert_eq!(stats.imported, games.len() as u64, "imported count");
        assert_eq!(stats.skipped_dup, 0, "no dups on a fresh run");

        let mut r = crate::si5::Si5Reader::open(&stem).expect("open reader");
        assert_eq!(r.game_count(), games.len() as u64);
        for (n, g) in games.iter().enumerate() {
            let d = r
                .read_game(n as u64)
                .unwrap_or_else(|e| panic!("read {n}: {e}"));
            let sans = d.mainline_sans();
            let expected: Vec<&str> = g.movetext.iter().map(|m| m.san.as_str()).collect();
            assert_eq!(sans, expected, "game {n} mainline");
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The resume: import once, import AGAIN — the second run stores
    /// nothing new (the sidecar's byte offset skips the stored games;
    /// the seen-set would catch them anyway).
    #[test]
    fn driver_resume_stores_nothing_new() {
        let text = include_str!("../examples/test_games.pgn");
        let games = crate::pgn::parse(text).unwrap();

        let dir = std::env::temp_dir().join(format!("si5-resume-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pgn = dir.join("in.pgn");
        std::fs::write(&pgn, text).unwrap();
        let stem = dir.join("db").to_string_lossy().to_string();

        let s1 = import_pgn_to_si5(&pgn, &stem, None).expect("first import");
        assert_eq!(s1.imported, games.len() as u64);

        let s2 = import_pgn_to_si5(&pgn, &stem, None).expect("second import");
        assert_eq!(s2.imported, 0, "nothing new on a resume");
        assert_eq!(s2.resumed_from, games.len() as u64, "the resume point");

        // The database still has exactly the first run's games.
        let r = crate::si5::Si5Reader::open(&stem).expect("open reader");
        assert_eq!(r.game_count(), games.len() as u64);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A CORRUPT SOURCE GAME is SKIPPED, not fatal (the MEGA import's
    /// second failure class): a game whose own movetext cannot be
    /// replayed (an illegal SAN in its own game — the Lumbras corpus
    /// contains such games; python-chess refuses the same ones) must
    /// not kill the import. The game after it MUST still be stored, and
    /// the skip must be counted.
    #[test]
    fn driver_skips_a_corrupt_game_and_continues() {
        // Game 0: well-formed. Game 1: the REAL corrupt Lumbras game
        // (Orel vs Ait Benbrahim — its nested variation contains a rook
        // move for a side with no rooks; "Rc4" is illegal in its own
        // position). Game 2: well-formed again.
        let text = "[Event \"A\"]\n[Site \"S\"]\n[Date \"2025.01.01\"]\n[Round \"-\"]\n\
                    [White \"W1\"]\n[Black \"B1\"]\n[Result \"1-0\"]\n\n\
                    1. e4 e5 2. Nf3 Nf6 3. Bc4 Nc6 4. d3 h6 5. O-O Be7 6. Re1 b6 \
                    7. h3 Bb7 8. Nc3 d6 9. Bf4 Bc8 10. Nd5 Nxd5 11. Bxd5 Rb8 \
                    1-0\n\n\
                    [Event \"B\"]\n[Site \"S\"]\n[Date \"2025.09.22\"]\n[Round \"3\"]\n\
                    [White \"Orel, Erol\"]\n[Black \"Ait Benbrahim, Mohamed\"]\n\
                    [Result \"1-0\"]\n\n\
                    1. c4 g6 2. g3 Bg7 3. Bg2 Nf6 4. Nc3 c6 5. Nf3 Na6 6. d4 d6 \
                    7. O-O O-O 8. Re1 h6 9. Rb1 Bf5 10. e4 Bg4 11. Be3 Qc8 \
                    12. Qd2 Kh7 13. b4 Nc7 14. a4 Bh3 15. Qd3 d5 16. Nd2 Bxg2 \
                    17. Kxg2 Ng4 18. e5 f5 19. h3 Nxe3+ 20. Qxe3 dxc4 21. Nxc4 \
                    Nd5 22. Nxd5 cxd5 23. Na3 Qd7 24. Nb5 a6 25. Nc3 Rac8 \
                    26. Rec1 Rc4 27. b5 Rfc8 28. bxa6 bxa6 29. Rb6 Qa7 30. a5 \
                    h5 31. Qg5 R8c6 32. Rxc6 Rxc6 33. Qd2 e6 34. Ne2 ( 34. Nb5 \
                    Qd7 35. Rxc6 Qxc6 36. Nd6 Qc7 37. Qb4 Bh6 38. f4 Rc4 \
                    ( 38... Rxc1 39. Qxc1 ) 39... Rxc4 40. dxc4 Qb4 41. Qa8+ \
                    Kg1 ( 41... Kf2 42. Qd5 Qc5 43. Kg8 Qc8+ 44. Bf8 Qxa6 ) \
                    45. Qc8 Qc5 46. Qd8 Qa7+ 47. Bg7 Qxa6 48. Qd5 Qb6 49. Qf3 \
                    Qb2 50. Bf8 a6 51. Qe3+ ( 51. Bb4 Qxb4 52. Qxe2 Qb7+ \
                    53. Kh6 a7 54. Qe3+ Kg2 55. Qe2+ Kh1 56. h4 Qg2 57. Qe1+ \
                    Kh2 58. hxg3+ Qxg3 59. Qd2+ Kg1 60. Qc1+ Kg2 61. Qb2+ Qf2 \
                    62. Qb7+ d5 63. Qxd5+ Kh2 64. Qb7 Qc5 65. Qb2+ Kh1 66. Qb7+ \
                    Kg1 67. Qb1+ Kg2 68. Qe4+ Kf2 69. Qc2+ Kg3 70. Qd3+ Kh4 \
                    71. Qd8+ Kg3 72. Qd3+ Kf2 73. Qc2+ Ke1 74. Qb1+ Ke2 75. Qb2+ \
                    Kd1 76. Qb3+ Kc1 77. Qc3+ Kb1 78. Qd3+ Kc1 79. Qc3+ Kd1 \
                    80. Qb3+ Kd2 81. Qb2+ Ke3 82. Qc3+ Kf2 83. Qc2+ ) 83... Kh2 \
                    84. Qf2+ Kh1 85. c3 Qb7+ 86. Kh6 Nxc3 87. Qe1+ Kh2 88. Qf2+ \
                    Qg2 89. Qxd4 Nb5 90. Qb6 a7 91. Qxb5 a8=Q 92. Bg7 Qd8 \
                    93. Qc4 Qg5+ 94. Kh7 g4 95. Bh6 Qe7+ 96. Bg7 Qf3 97. Qa2+ \
                    Kg3 98. Qd2 gxh5 99. Qe1+ Kg2 100. Qd2+ Qf2 101. Qd5+ Kh2 \
                    102. g5 Qxg5 103. Qb7 Qfg2 104. Qd7 h6 ) 1-0\n\n\
                    [Event \"C\"]\n[Site \"S\"]\n[Date \"2025.01.02\"]\n[Round \"-\"]\n\
                    [White \"W2\"]\n[Black \"B2\"]\n[Result \"1/2-1/2\"]\n\n\
                    1. d4 d5 2. c4 e6 3. Nc3 Nf6 4. Nf3 Be7 5. Bg5 O-O \
                    1/2-1/2\n\n";

        let dir = std::env::temp_dir().join(format!("si5-corrupt-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pgn = dir.join("in.pgn");
        std::fs::write(&pgn, text).unwrap();
        let stem = dir.join("db").to_string_lossy().to_string();

        let stats = import_pgn_to_si5(&pgn, &stem, None).expect("import survives a corrupt game");
        assert_eq!(stats.imported, 2, "the two good games stored");
        assert_eq!(stats.skipped_corrupt, 1, "the corrupt game skipped");

        // The store holds exactly the two good games, in order.
        let mut r = crate::si5::Si5Reader::open(&stem).expect("open reader");
        assert_eq!(r.game_count(), 2);
        let d0 = r.read_game(0).expect("read 0");
        assert_eq!(
            d0.tags
                .iter()
                .find(|(k, _)| k == "White")
                .map(|(_, v)| v.as_str()),
            Some("W1")
        );
        let d1 = r.read_game(1).expect("read 1");
        assert_eq!(
            d1.tags
                .iter()
                .find(|(k, _)| k == "White")
                .map(|(_, v)| v.as_str()),
            Some("W2")
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The resume MID-FILE: a REAL first run stores both games; the
    /// interruption is simulated by rewriting the sidecar to the state
    /// a batch checkpoint would have left (game 0 stored, the offset at
    /// game 1's start, game 0's hash) — then a fresh run over the same
    /// directory must complete the store without re-storing game 0.
    #[test]
    fn driver_resume_mid_file_completes() {
        let text = include_str!("../examples/test_games.pgn");
        let games = crate::pgn::parse(text).unwrap();
        assert!(games.len() >= 2, "the fixture has 2 games");

        let dir = std::env::temp_dir().join(format!("si5-midresume-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pgn = dir.join("in.pgn");
        std::fs::write(&pgn, text).unwrap();
        let stem = dir.join("db").to_string_lossy().to_string();
        let sidecar = dir.join("db.si5import");

        // The REAL first run (both games stored, sidecar complete).
        let s1 = import_pgn_to_si5(&pgn, &stem, None).expect("first import");
        assert_eq!(s1.imported, games.len() as u64);

        // Simulate the interruption: the sidecar as a batch checkpoint
        // would have left it — game 0 stored, the offset at game 1's
        // start, game 0's hash. The database files are rewound to match
        // (the index to 1 record, the .sg5 to game 0's blob end).
        let i = text
            .rfind("\n[Event ")
            .map(|i| (i + 1) as u64)
            .expect("second game");
        // Game 0's stored text: the driver's accumulator runs from the
        // first byte to the boundary line's start (the boundary line
        // itself starts game 1).
        let first_text = &text[..(i - 1) as usize];
        let first_sha = content_sha256(first_text);
        // Rewind the database: the index keeps 1 record; the .sg5 keeps
        // game 0's blob (the index record carries its length).
        {
            use crate::si5_writer::{encode_index_entry, IndexRecord};
            let mut r = crate::si5::Si5Reader::open(&stem).expect("open reader");
            let e0 = r.entry(0).expect("entry 0");
            let rec = encode_index_entry(&IndexRecord {
                length: e0.length,
                ..Default::default()
            });
            std::fs::write(format!("{stem}.si5"), rec).unwrap();
            // The .sg5: truncate to game 0's blob (offset 0 + length).
            let sg5 = std::fs::read(format!("{stem}.sg5")).unwrap();
            std::fs::write(format!("{stem}.sg5"), &sg5[..e0.length as usize]).unwrap();
            let _ = r.game_count();
        }
        let prog = ImportProgress {
            games: 1,
            sg5_bytes: games[0].tags.len() as u64, // re-read at the next store
            pgn_offset: i,
            hashes: vec![first_sha],
        };
        prog.save(&sidecar).unwrap();

        // The resumed run: stores game 1, skips nothing.
        let stats = import_pgn_to_si5(&pgn, &stem, None).expect("resumed import");
        assert_eq!(stats.imported, 1, "the second game stored");
        assert_eq!(stats.resumed_from, 1, "the resume point");
        assert_eq!(stats.skipped_dup, 0, "game 0 is not re-seen");

        let mut r = crate::si5::Si5Reader::open(&stem).expect("open reader");
        assert_eq!(r.game_count(), 2, "both games stored");
        for (n, g) in games.iter().enumerate() {
            let d = r.read_game(n as u64).unwrap();
            let sans = d.mainline_sans();
            let expected: Vec<&str> = g.movetext.iter().map(|m| m.san.as_str()).collect();
            assert_eq!(sans, expected, "game {n} mainline");
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The dedup WITHIN one run: a file with the same game twice
    /// stores it once.
    #[test]
    fn driver_dedups_within_a_run() {
        let one = include_str!("../examples/opera_game.pgn");
        let text = format!("{one}{one}");

        let dir = std::env::temp_dir().join(format!("si5-dedup-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pgn = dir.join("in.pgn");
        std::fs::write(&pgn, &text).unwrap();
        let stem = dir.join("db").to_string_lossy().to_string();

        let stats = import_pgn_to_si5(&pgn, &stem, None).expect("import");
        assert_eq!(stats.imported, 1, "the duplicate stored once");
        assert_eq!(stats.skipped_dup, 1, "the duplicate skipped");

        let r = crate::si5::Si5Reader::open(&stem).expect("open reader");
        assert_eq!(r.game_count(), 1);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The progress channel exists for the real-scale runs (the batch
    /// is 500 — a 2-game file never hits a boundary, so no progress
    /// fires; the test asserts the channel is wired without deadlocking).
    #[test]
    fn driver_progress_channel_is_wired() {
        let text = include_str!("../examples/test_games.pgn");
        let dir = std::env::temp_dir().join(format!("si5-prog-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pgn = dir.join("in.pgn");
        std::fs::write(&pgn, text).unwrap();
        let stem = dir.join("db").to_string_lossy().to_string();

        let (tx, rx) = std::sync::mpsc::channel();
        let stats = import_pgn_to_si5(&pgn, &stem, Some(tx)).expect("import");
        assert_eq!(stats.imported, 2, "two games");
        assert!(rx.try_recv().is_err(), "no boundary in a 2-game file");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The 51-game fixture round-trip at the DRIVER level (the
    /// sign-off's acceptance test, end to end): the fixture PGN imported
    /// through the streaming driver, decoded back by the Phase 1 reader,
    /// mainline-for-mainline. Skip-if-missing (the fixture lives outside
    /// the repo, per the isolated discipline).
    #[test]
    fn driver_first51_fixture_roundtrip() {
        let fixture = "/Users/chris.pykagmail.com/chess-data/si5-fixtures/lumbras_first51.pgn";
        if !std::path::Path::new(fixture).exists() {
            eprintln!("skip: fixture not present");
            return;
        }
        let dir = std::env::temp_dir().join(format!("si5-driver51-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let stem = dir.join("db").to_string_lossy().to_string();
        let stats =
            import_pgn_to_si5(std::path::Path::new(fixture), &stem, None).expect("driver import");
        assert_eq!(stats.imported, 51, "all 51 stored");
        let text = std::fs::read_to_string(fixture).unwrap();
        let games = crate::pgn::parse(&text).unwrap();
        let mut r = crate::si5::Si5Reader::open(&stem).expect("open reader");
        assert_eq!(r.game_count(), 51);
        for (n, g) in games.iter().enumerate() {
            let d = r
                .read_game(n as u64)
                .unwrap_or_else(|e| panic!("read {n}: {e}"));
            let sans = d.mainline_sans();
            let expected: Vec<&str> = g.movetext.iter().map(|m| m.san.as_str()).collect();
            assert_eq!(sans, expected, "game {n} mainline");
        }
        std::fs::remove_dir_all(&dir).ok();
    }
}
