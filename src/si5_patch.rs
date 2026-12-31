//! The 3b PART 1 in-place patch: correct the MEGA store's `homePawnData`
//! derived bytes (the hpSig writer bug's legacy — scope 3a fixed the writer
//! in `99de4c2`; the records imported while the bug was live still carry the
//! wrong bytes; docs/phase3b-hpsig-prefilter-proposal.md, Part 1).
//!
//! # What changes, byte for byte
//!
//! The SI5 index record is a fixed 56-byte record; the patch rewrites
//! EXACTLY 9 bytes per record, all derived home-pawn fields:
//!
//! - **Byte 47** (word 11, little-endian at bytes 44..47; the high byte is
//!   `home_pawn_count << 8`): the HALF-BYTE count (was the byte count — the
//!   writer bug).
//! - **Bytes 48..55**: the packed home-pawn change list (two departures per
//!   byte, the first in the HIGH nibble — the corrected packing).
//!
//! NOTHING else is touched: every other index field (the ids, elos, date,
//! half_moves, offset/length, result, eco, the flags, storedLineCode,
//! finalMatSig), the .sg5 (opened READ-ONLY — the blobs are read, never
//! written), the .sn5, the sidecar + the hashes file. A pure derived-field
//! correction — no game's moves, tags, or position change; the record is a
//! fixed size, so the file's layout is unchanged (no append, no re-index).
//!
//! # The patch algorithm (per record `n`)
//!
//! 1. Read the 56-byte record.
//! 2. SKIP if the START flag is set (word 7 bit 0 — a custom-start game has
//!    no home-pawn change list to correct; the reference skips the hpSig
//!    speedup for those). The corpus is 100% standard-start (the 3c probe
//!    measured chess960 = 0) but the patch CHECKS the flag per record —
//!    recorded, not assumed.
//! 3. REPLAY the game's mainline (the blob read at the record's
//!    offset/length + the shakmaty replay — the SAME replay the position
//!    search does, `si5_position::replay_decoded`'s chain walk) and
//!    recompute the home-pawn departure sequence with the FIXED writer
//!    logic (`update_hp_change_list` + the half-byte count — `99de4c2`).
//! 4. REWRITE byte 47 + bytes 48..55 in place (seek + write).
//! 5. CORRUPT games (the replay fails): SKIP (leave their existing bytes),
//!    COUNT, carry on — the import driver's + position search's discipline.
//!    A best-effort patch on a corrupt game is guessing; their bytes stay
//!    wrong but are INERT (the position search skips corrupt games).
//!
//! # The run shape (the 3b sign-off, decision 3)
//!
//! A SINGLE pass with a progress readout — NOT checkpointed. The run is
//! ~5-6 min at the MEGA scale (~42,000 games/s measured — the decode +
//! replay); the field is inert until the hpSig pre-filter reads it, so a
//! mixed state mid-run is harmless; the completion claim + the progress
//! readout prevent leaving it mixed.

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::time::Instant;

use shakmaty::{fen::Fen, CastlingMode, Chess, FromSetup, Position};

use crate::si5::Si5Reader;
use crate::si5_writer::update_hp_change_list;

/// The index record's START flag (word 7 bit 0 — a custom-start game;
/// indexentry.h IDX_FLAG_Start, the writer's si5_writer.rs mirror).
const IDX_FLAG_START: u32 = 1 << 0;

/// The raw flags (word 7, low 22 bits — halfMoves occupies the high 10).
fn raw_flags(rec: &[u8; 56]) -> u32 {
    let w = u32::from_le_bytes([rec[28], rec[29], rec[30], rec[31]]);
    w & 0x003F_FFFF
}

/// Recompute the home-pawn change list for a DECODED game's mainline with
/// the FIXED writer logic (`update_hp_change_list` + the half-byte count —
/// `99de4c2`), returning `(hp_count, hp_data)` — the same shape the writer's
/// `IndexRecord` carries.
///
/// The replay is the position search's discipline (`replay_decoded`'s chain
/// walk): the recorded mainline chain, the SANs replayed with shakmaty from
/// the game's start FEN (or the standard start). A SAN that does not parse
/// or is illegal ends the replay as `Err` (the corrupt-game skip — the
/// caller counts and carries on, never fatal).
///
/// The start position mirrors the reader's own setup (`read_game`): the
/// lossy unchecked setup, the game's castling mode — so a chess960 game
/// (should one ever exist in a store) replays the same way the reader
/// decodes it. The hp departure tracking then uses the SAME `hp_sig` +
/// `update_hp_change_list` the writer uses — ONE definition of the packing.
pub fn recompute_hp_data(d: &crate::si5::DecodedGame) -> Result<(u8, [u8; 8]), String> {
    let castling = if d.entry.chess960 {
        CastlingMode::Chess960
    } else {
        CastlingMode::Standard
    };
    let mut pos = match &d.start_fen {
        Some(fen) => {
            let f = fen.parse::<Fen>().map_err(|e| format!("start FEN: {e}"))?;
            Chess::from_setup_unchecked(f.into_setup(), castling)
        }
        None => Chess::default(),
    };
    // The mainline chain (the reader's recorded chain — the wire shape
    // attaches a variation's first move as an EXTRA child, so the
    // first-child heuristic clobbers the mainline on games WITH
    // variations; `DecodedGame::mainline` is the recorded chain).
    let mut chain: Vec<usize> = Vec::new();
    let mut cur = d.arena[0].children.first().copied();
    while let Some(c) = cur {
        chain.push(c);
        cur = d.mainline.get(c).copied().flatten();
    }

    let mut hp_old = 0xFFFFu16; // HPSIG_StdStart
    let mut hp_changes: Vec<u8> = Vec::new();
    let mut hp_count: u32 = 0;
    for &node in &chain {
        let san = d.arena[node].san.trim_end_matches(['+', '#']);
        let m = shakmaty::san::San::from_ascii(san.as_bytes())
            .map_err(|e| format!("SAN {san:?}: {e}"))?
            .to_move(&pos)
            .map_err(|e| format!("SAN {san:?}: {e}"))?;
        pos.play_unchecked(m);
        update_hp_change_list(&mut hp_changes, &mut hp_old, pos.board(), &mut hp_count);
    }
    // The HALF-BYTE count (the reference's `hpCount`), capped at 16 — the
    // writer's exact rule (`mainline_scan`).
    let hp_count = hp_count.min(16) as u8;
    let mut hp_data = [0u8; 8];
    for (i, b) in hp_changes.iter().take(8).enumerate() {
        hp_data[i] = *b;
    }
    Ok((hp_count, hp_data))
}

/// The in-place patch over ONE store: correct every record's derived
/// home-pawn fields. Returns the report (the counts + the elapsed).
///
/// The .si5 is opened READ-WRITE (the ONLY file written); the .sg5 + .sn5
/// are read-only (the `Si5Reader` never writes). A single pass, no
/// checkpoint (the sign-off's decision 3). `progress` is called with
/// (records_done, records_total, rate_games_per_s) at each step boundary —
/// the CLI prints it (the tree/index job pattern's tick).
pub fn patch_store(
    stem: &str,
    progress: Option<&(dyn Fn(u64, u64, f64) + Sync)>,
) -> Result<PatchReport, String> {
    let si5_path = format!("{stem}.si5");
    let mut index = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&si5_path)
        .map_err(|e| format!("open {si5_path}: {e}"))?;
    let len = index
        .metadata()
        .map_err(|e| format!("stat {si5_path}: {e}"))?
        .len();
    if len % 56 != 0 {
        return Err(format!("{si5_path}: size {len} is not a multiple of 56"));
    }
    let total = len / 56;

    // The reader (the .sg5 + .sn5, read-only) for the blob reads + decode.
    let mut reader = Si5Reader::open(stem).map_err(|e| format!("open store {stem}: {e}"))?;

    let t0 = Instant::now();
    let mut report = PatchReport {
        total,
        ..Default::default()
    };
    let mut rec = [0u8; 56];
    for n in 0..total {
        // 1. Read the record.
        index
            .seek(SeekFrom::Start(n * 56))
            .and_then(|_| index.read_exact(&mut rec))
            .map_err(|e| format!("read record {n}: {e}"))?;

        // 2. The START-flag skip (recorded, not assumed — the corpus is
        //    100% standard-start, but the flag is CHECKED per record).
        if raw_flags(&rec) & IDX_FLAG_START != 0 {
            report.start_skipped += 1;
        } else {
            // 3. The replay + recompute (the decode failure = the
            //    corrupt-game skip + count).
            match reader
                .read_game(n)
                .map_err(|e| e.to_string())
                .and_then(|d| recompute_hp_data(&d))
            {
                Ok((hp_count, hp_data)) => {
                    // 4. The 9-byte rewrite: byte 47 (word 11's high byte —
                    //    the half-byte count) + bytes 48..55.
                    rec[47] = hp_count;
                    rec[48..56].copy_from_slice(&hp_data);
                    index
                        .seek(SeekFrom::Start(n * 56 + 47))
                        .and_then(|_| index.write_all(&rec[47..56]))
                        .map_err(|e| format!("write record {n}: {e}"))?;
                    report.patched += 1;
                }
                Err(_) => {
                    // 5. The corrupt game: SKIP (bytes stay), COUNT, on.
                    report.corrupt += 1;
                }
            }
        }

        // The progress tick (every ~100k records — the rate is the
        // wall-clock games/s; the MEGA projection is ~5-6 min at ~42k/s).
        if let Some(p) = progress {
            let done = n + 1;
            if done % 100_000 == 0 || done == total {
                let secs = t0.elapsed().as_secs_f64();
                p(done, total, done as f64 / secs.max(1e-9));
            }
        }
    }
    index
        .flush()
        .map_err(|e| format!("flush {si5_path}: {e}"))?;
    drop(index);
    report.elapsed = t0.elapsed().as_secs_f64();
    Ok(report)
}

/// The patch's outcome counters (the completion claim's substance).
#[derive(Debug, Default, Clone)]
pub struct PatchReport {
    /// The records in the store (the .si5 length / 56).
    pub total: u64,
    /// Records whose home-pawn fields were rewritten (the 9 bytes).
    pub patched: u64,
    /// Records skipped — the START flag set (custom start; nothing to
    /// correct — the reference skips the hpSig speedup for those).
    pub start_skipped: u64,
    /// Games skipped — the replay failed (the corpus's own damage; their
    /// bytes stay wrong but are INERT — the position search skips them).
    pub corrupt: u64,
    /// The wall-clock seconds of the pass.
    pub elapsed: f64,
}

impl PatchReport {
    /// The one-line summary (the completion claim).
    pub fn summary(&self) -> String {
        format!(
            "patched={} start_skipped={} corrupt_skipped={} of {} in {:.1}s ({:.0} games/s)",
            self.patched,
            self.start_skipped,
            self.corrupt,
            self.total,
            self.elapsed,
            self.total as f64 / self.elapsed.max(1e-9),
        )
    }
}

/// The post-patch sample re-read check (the patch's own ground-truth
/// check): re-read records at the given indices and assert their
/// homePawnData matches [`recompute_hp_data`]'s output for those games.
/// READ-ONLY. Returns the mismatching indices (empty = the check passes);
/// a record that cannot be read or replayed is reported as a mismatch
/// with the reason (the caller decides — a corrupt game is expected to
/// fail the replay and is NOT a patch failure).
pub fn sample_check(stem: &str, indices: &[u64]) -> Result<Vec<(u64, String)>, String> {
    let path = format!("{stem}.si5");
    let mut index = File::open(&path).map_err(|e| format!("open {path}: {e}"))?;
    let mut reader = Si5Reader::open(stem).map_err(|e| format!("open store {stem}: {e}"))?;
    let mut mismatches = Vec::new();
    for &n in indices {
        let mut rec = [0u8; 56];
        index
            .seek(SeekFrom::Start(n * 56))
            .and_then(|_| index.read_exact(&mut rec))
            .map_err(|e| format!("read record {n}: {e}"))?;
        if raw_flags(&rec) & IDX_FLAG_START != 0 {
            continue; // custom start — not patchable, nothing to check
        }
        let stored_count = rec[47];
        let stored_data = &rec[48..56];
        match reader
            .read_game(n)
            .map_err(|e| e.to_string())
            .and_then(|d| recompute_hp_data(&d))
        {
            Ok((hp_count, hp_data)) => {
                if hp_count != stored_count || hp_data.as_slice() != stored_data {
                    mismatches.push((
                        n,
                        format!(
                            "stored {stored_count:02x} {stored_data:02x?} != recomputed {hp_count:02x} {hp_data:02x?}"
                        ),
                    ));
                }
            }
            Err(e) => {
                // The corrupt game — the replay fails; its bytes stay
                // wrong BY DESIGN (skip + count). Recorded, not failed.
                mismatches.push((n, format!("replay failed (corrupt, expected skip): {e}")));
            }
        }
    }
    Ok(mismatches)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// The unique test dir (the repo's discipline — /tmp is SHARED; PID +
    /// nanos + a counter, the si5_import.rs pattern).
    fn unique_test_dir(tag: &str) -> PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "si5-patch-{tag}-{}-{nanos}-{n}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_pgn(dir: &std::path::Path, name: &str, text: &str) -> PathBuf {
        let p = dir.join(name);
        std::fs::write(&p, text).unwrap();
        p
    }

    const GAME0: &str = "[Event \"T\"]\n[Site \"S\"]\n[Date \"2026.11.06\"]\n[Round \"1.1\"]\n\
                         [White \"W\"]\n[Black \"B\"]\n[Result \"0-1\"]\n\n\
                         1. e4 c6 2. Nf3 d5 3. d3 Bg4 4. Be2 Nf6 5. h3 Bxf3 6. gxf3 e5 \
                         7. c3 Nbd7 8. Bg5 Be7 9. Nd2 Nh5 10. Be3 Nc5 11. Nb3 Ne6 \
                         12. d4 Nhf4 13. Rh2 Bd6 14. Bxf4 Nxf4 15. Bf1 exd4 16. Qxd4 Ne6 0-1\n\n";

    /// The recompute core: the ground-truth game 0 -> `b5 4c 89 3d` /
    /// hp_count 8 (the 3a fix's ground truth — the pre-fix writer produced
    /// `b0 5f` / hp_count 2).
    #[test]
    fn recompute_ground_truth_game0() {
        let dir = unique_test_dir("gt");
        let pgn = write_pgn(&dir, "g0.pgn", GAME0);
        let stem = dir.join("db").to_string_lossy().to_string();
        crate::si5_import::import_pgn_to_si5(&pgn, &stem, None).expect("import");
        let mut reader = Si5Reader::open(&stem).expect("open");
        let d = reader.read_game(0).expect("read game 0");
        let (hp_count, hp_data) = recompute_hp_data(&d).expect("recompute");
        assert_eq!(hp_count, 8, "the half-byte count");
        assert_eq!(&hp_data[..4], &[0xb5, 0x4c, 0x89, 0x3d], "the packed list");
        assert_eq!(&hp_data[4..], &[0u8; 4]);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The patch on a synthetic store: import (the FIXED writer — the bytes
    /// are already correct), corrupt them to the PRE-FIX bytes (the
    /// writer bug's output: `b0 5f` / hp_count 2 for game 0), run the
    /// patch, and assert the store is restored to the ground truth + the
    /// sample check passes.
    #[test]
    fn patch_restores_the_pre_fix_bytes() {
        let dir = unique_test_dir("restore");
        let pgn = write_pgn(&dir, "g0.pgn", GAME0);
        let stem = dir.join("db").to_string_lossy().to_string();
        crate::si5_import::import_pgn_to_si5(&pgn, &stem, None).expect("import");

        // Corrupt record 0 to the PRE-FIX writer's output: hp_count 2 at
        // byte 47, the bytes `b0 5f` at 48..50 (the rest zero — the first
        // cut's divergence).
        let si5_path = format!("{stem}.si5");
        {
            let mut f = OpenOptions::new()
                .read(true)
                .write(true)
                .open(&si5_path)
                .unwrap();
            f.seek(SeekFrom::Start(47)).unwrap();
            let mut bad = [0u8; 9]; // bytes 47..56 — EXACTLY the file's tail
            bad[0] = 2; // the byte count (the bug)
            bad[1] = 0xb0;
            bad[2] = 0x5f;
            f.write_all(&bad).unwrap();
        }
        // The corrupted state: the sample check FAILS (the stored bytes
        // differ from the recomputed).
        let bad = sample_check(&stem, &[0]).expect("sample check");
        assert_eq!(bad.len(), 1, "the corrupted record is flagged");
        assert!(
            bad[0].1.contains("stored"),
            "mismatch reported: {:?}",
            bad[0]
        );

        // The patch: restore.
        let report = patch_store(&stem, None).expect("patch");
        assert_eq!(report.total, 1);
        assert_eq!(report.patched, 1);
        assert_eq!(report.start_skipped, 0);
        assert_eq!(report.corrupt, 0);

        // The ground truth is back: byte 47 = 8, bytes 48..52 = b5 4c 89 3d.
        let rec = {
            let mut f = File::open(&si5_path).unwrap();
            let mut buf = [0u8; 56];
            f.read_exact(&mut buf).unwrap();
            buf
        };
        assert_eq!(rec[47], 8, "the half-byte count");
        assert_eq!(&rec[48..52], &[0xb5, 0x4c, 0x89, 0x3d], "the packed list");
        assert_eq!(&rec[52..56], &[0u8; 4]);

        // The sample check PASSES (empty = no mismatches).
        let ok = sample_check(&stem, &[0]).expect("sample check");
        assert!(ok.is_empty(), "no mismatches after the patch: {ok:?}");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The START-flag skip: a record with word 7 bit 0 set is left
    /// UNTOUCHED (counted, not patched — the reference skips the hpSig
    /// speedup for custom-start games).
    #[test]
    fn patch_skips_start_flag_records() {
        let dir = unique_test_dir("startflag");
        let pgn = write_pgn(&dir, "g0.pgn", GAME0);
        let stem = dir.join("db").to_string_lossy().to_string();
        crate::si5_import::import_pgn_to_si5(&pgn, &stem, None).expect("import");

        // Set the START flag in record 0's word 7 (bit 0 of the low 22).
        let si5_path = format!("{stem}.si5");
        {
            let mut f = OpenOptions::new()
                .read(true)
                .write(true)
                .open(&si5_path)
                .unwrap();
            let mut w7 = [0u8; 4];
            f.seek(SeekFrom::Start(28)).unwrap();
            f.read_exact(&mut w7).unwrap();
            let v = u32::from_le_bytes(w7) | IDX_FLAG_START;
            f.seek(SeekFrom::Start(28)).unwrap();
            f.write_all(&v.to_le_bytes()).unwrap();
        }
        // Corrupt the hp fields too (so a patch WOULD change them if it
        // did not skip).
        {
            let mut f = OpenOptions::new()
                .read(true)
                .write(true)
                .open(&si5_path)
                .unwrap();
            f.seek(SeekFrom::Start(47)).unwrap();
            f.write_all(&[0xff; 9]).unwrap();
        }
        let report = patch_store(&stem, None).expect("patch");
        assert_eq!(report.patched, 0);
        assert_eq!(report.start_skipped, 1);
        assert_eq!(report.corrupt, 0);
        // The bytes are UNTOUCHED (0xff... — the skip left them).
        let rec = {
            let mut f = File::open(&si5_path).unwrap();
            let mut buf = [0u8; 56];
            f.read_exact(&mut buf).unwrap();
            buf
        };
        assert_eq!(rec[47], 0xff);
        assert_eq!(&rec[48..56], &[0xff; 8]);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The corrupt-skip + count: a record whose blob cannot be replayed is
    /// SKIPPED (its bytes stay) and COUNTED — the pass carries on (the
    /// import driver's + position search's discipline).
    #[test]
    fn patch_skips_and_counts_corrupt_games() {
        let dir = unique_test_dir("corrupt");
        // Two games; the SECOND's blob is corrupted (a move byte smashed
        // so its replay fails).
        let pgn = write_pgn(
            &dir,
            "two.pgn",
            &format!(
                "{GAME0}\n[Event \"T2\"]\n[Site \"S\"]\n[Date \"2026.01.02\"]\n[Round \"1.2\"]\n\
                 [White \"W2\"]\n[Black \"B2\"]\n[Result \"*\"]\n\n\
                 1. e4 e5 2. Nf3 Nc6 3. Bb5 a6 4. Ba4 Nf6 5. O-O Be7 6. Re1 b5 7. Bb3 d6 \
                 8. c3 O-O 9. h3 Nb8 10. d4 Nbd7 *\n\n"
            ),
        );
        let stem = dir.join("db").to_string_lossy().to_string();
        crate::si5_import::import_pgn_to_si5(&pgn, &stem, None).expect("import");
        assert_eq!(Si5Reader::open(&stem).expect("open").game_count(), 2);

        // Corrupt game 1's blob: find its offset/length from the record,
        // smash a move byte deep inside (past the tags + start flags).
        let si5_path = format!("{stem}.si5");
        let sg5_path = format!("{stem}.sg5");
        let (offset, length) = {
            let mut f = File::open(&si5_path).unwrap();
            let mut buf = [0u8; 56];
            f.seek(SeekFrom::Start(56)).unwrap();
            f.read_exact(&mut buf).unwrap();
            let w8 = u32::from_le_bytes([buf[32], buf[33], buf[34], buf[35]]);
            let w9 = u32::from_le_bytes([buf[36], buf[37], buf[38], buf[39]]);
            let length = (w8 >> 15) as u64;
            let offset = ((u64::from(w8 & 0x7FFF)) << 32) | u64::from(w9);
            (offset, length)
        };
        assert!(length > 16, "the blob is big enough to smash a move");
        {
            let mut f = OpenOptions::new()
                .read(true)
                .write(true)
                .open(&sg5_path)
                .unwrap();
            // Smash the first tag-name length byte (the blob starts
            // with the 0-terminated extra-tag section) to 0xFF: a
            // 255-byte "tag" runs past the blob -> the reader's
            // Truncated error — a decode error the patch skips + counts.
            f.seek(SeekFrom::Start(offset)).unwrap();
            f.write_all(&[0xFF]).unwrap();
        }

        let report = patch_store(&stem, None).expect("patch");
        assert_eq!(report.total, 2);
        assert_eq!(report.patched, 1, "game 0 patched");
        assert_eq!(report.corrupt, 1, "game 1 skipped + counted");
        assert_eq!(report.start_skipped, 0);

        // Game 0's bytes are the ground truth; game 1's are UNTOUCHED.
        let rec = {
            let mut f = File::open(&si5_path).unwrap();
            let mut buf = [0u8; 56];
            f.seek(SeekFrom::Start(56)).unwrap();
            f.read_exact(&mut buf).unwrap();
            buf
        };
        assert_eq!(rec[47], 8, "game 1's count byte untouched (the skip)");

        // The sample check reports game 1 as a replay failure (expected —
        // the corrupt skip) and game 0 clean.
        let mismatches = sample_check(&stem, &[0, 1]).expect("sample check");
        assert_eq!(mismatches.len(), 1);
        assert_eq!(mismatches[0].0, 1);
        assert!(mismatches[0].1.contains("corrupt"), "{:?}", mismatches[0]);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The end-to-end on the 51-game fixture (skip-if-missing): import the
    /// fixture, corrupt EVERY record's hp fields, patch, and assert every
    /// record is restored (the sample check over all 51 passes).
    #[test]
    fn patch_over_the_first51_fixture() {
        let fixture = "/Users/chris.pykagmail.com/chess-data/si5-fixtures/lumbras_first51.pgn";
        if !std::path::Path::new(fixture).exists() {
            eprintln!("skip: fixture not present");
            return;
        }
        let dir = unique_test_dir("fix51");
        let stem = dir.join("db").to_string_lossy().to_string();
        crate::si5_import::import_pgn_to_si5(std::path::Path::new(fixture), &stem, None)
            .expect("import fixture");

        // Corrupt every record's hp fields (byte 47 + 48..56 -> 0xEE).
        let si5_path = format!("{stem}.si5");
        {
            let f = File::open(&si5_path).unwrap();
            let len = f.metadata().unwrap().len();
            drop(f);
            let mut f = OpenOptions::new()
                .read(true)
                .write(true)
                .open(&si5_path)
                .unwrap();
            let mut rec = [0u8; 56];
            for n in 0..len / 56 {
                f.seek(SeekFrom::Start(n * 56 + 47)).unwrap();
                f.write_all(&[0xEE; 9]).unwrap();
                let _ = &mut rec;
            }
        }

        let report = patch_store(&stem, None).expect("patch");
        assert_eq!(report.patched, 51, "all 51 restored");
        assert_eq!(report.corrupt, 0, "the fixture is clean");
        assert_eq!(report.start_skipped, 0);

        // The sample check over ALL 51 records passes (empty).
        let idx: Vec<u64> = (0..51).collect();
        let ok = sample_check(&stem, &idx).expect("sample check");
        assert!(ok.is_empty(), "no mismatches: {ok:?}");

        // The ground truth: game 0 -> b5 4c 89 3d / hp_count 8.
        let rec = {
            let mut f = File::open(&si5_path).unwrap();
            let mut buf = [0u8; 56];
            f.read_exact(&mut buf).unwrap();
            buf
        };
        assert_eq!(rec[47], 8);
        assert_eq!(&rec[48..52], &[0xb5, 0x4c, 0x89, 0x3d]);
        std::fs::remove_dir_all(&dir).ok();
    }
}
