//! The SI5 database writer — the SCID version-5 condensed format (Phase 2
//! of the SI5 storage sign-off, 2026-12-30).
//!
//! # The format, as derived from the reference implementation
//!
//! The authoritative source is Scid 5.0.2's `src/codec_scid5.h`
//! (`encode_IndexEntry`, `append_nbfile`), `src/bytebuf.h` (`encodeTags`,
//! `encodeStartBoard`), `src/game.cpp` (`encodeMove`/`encodeMovelist`/
//! `encodeComments`/`mainlineInfo`/`countComments`), `src/matsig.h`
//! (`matsig_Make`, `hpSig_make`, `hpSig_bitMask`), `src/indexentry.h`
//! (`EncodeCount`, the flag enum) and `src/misc.cpp` (`eco_FromString`)
//! — persisted at `~/chess-data/scid-src/scid-5.0.2/` (MIT). EVERY
//! encoding detail below was read out of that implementation's actual
//! ENCODE code (the same discipline as the reader).
//!
//! A database is three files sharing a stem:
//!
//! - `.si5` — the INDEX: fixed 56-byte records, one per game, twelve
//!   little-endian uint32 words with hand-packed bitfields (`encode_
//!   index_entry` below is the inverse of the reader's `Si5Entry::
//!   decode`, which round-trips them).
//! - `.sn5` — the NAMEBASE: append-only, varint(length*8 + type) + data;
//!   type 0 = player, 1 = event, 2 = site, 3 = round, 4 = db-info.
//! - `.sg5` — the GAME DATA: one blob per game at the entry's
//!   (offset, length): the extra (non-STR) tag pairs, the start-board
//!   flags byte (+ NUL-terminated start FEN), the move bytes, then the
//!   comments (NUL-terminated, one per ENCODE_COMMENT marker).
//!
//! # The move encoding (game.cpp encodeMove — the inverse of the reader's
//! `decode_move_val`)
//!
//! Each move is one byte: `(pieceNum << 4) | val`. `pieceNum` is the
//! index of the moving piece in the SIMULATED piece list — the same
//! lists the reader maintains (`init_lists` + the capture/castle/
//! promotion updates, the reference's position.cpp DoSimpleMove). `val`
//! is per piece type:
//!
//! - KING: 1-8 = one-square steps (the val[] lookup over diff -9..9),
//!   9 = castle queenside, 10 = castle kingside (the encoder passes
//!   `from + isCastle()` as the target).
//! - PAWN: 0/1/2 = capture-left/forward/capture-right (|diff| 7/8/9),
//!   +3/6/9/12 for Q/R/B/N promotion, 15 = the two-square push.
//! - BISHOP: the destination fyle, +8 when rankdiff*fylediff < 0.
//! - KNIGHT: the 8 jump diffs {-17,-15,-10,-6,6,10,15,17} at codes 1-8.
//! - ROOK: same rank -> the destination fyle; same fyle -> 8 + the
//!   destination rank.
//! - QUEEN: like the rook, EXCEPT a diagonal queen move takes a SECOND
//!   byte = 64 + the destination square (the code sent is the FROM
//!   square's fyle — a rooklike code that is illegal for a diagonal).
//!
//! Special tokens live in the KING's unused codes: 11 = NAG (the next
//! byte is the NAG value), 12 = comment marker, 13 = start variation,
//! 14 = end variation, 15 = end of game.
//!
//! # Variation emission order (game.cpp nextMoveInPGN / AddVariation /
//! MoveForwardInPGN)
//!
//! The reference's PGN-order walk dives into the FIRST variation at
//! every node (`(startMarker || !varChild) ? next : varChild`), emits
//! the whole variation, then a lone END_MARKER on the way out — and
//! when a move carries MORE than one variation, the reference re-emits
//! the move at the parent for each extra variation: the wire shape is
//! `M START v1... END START v2... END M` (the reader's decode —
//! `current = anchor` on START_MARKER, pop on END_MARKER — reproduces
//! exactly this shape, verified by the round-trip test). A single
//! variation on move M does NOT re-emit M: `M START v1... END` with the
//! variation's first move attaching under M.
//!
//! # Scope of this module (Phase 2)
//!
//! It writes a NEW three-file database from parsed PGN games
//! (`crate::pgn::PgnGame`) — the streaming PGN -> SI5 import building
//! block. The import/indexing split discipline stands: the fast store
//! path is `write_games` (blob + index + namebase, no heavy derived
//! work beyond the mainline scan the reference itself does in
//! `mainlineInfo`); dedup by content hash is the caller's job (the
//! namebase is append-only per the spec, so a resume = append + index
//! rewrite, and `NamebaseWriter` carries the intern tables across
//! runs). The round-trip test (PGN -> SI5 -> the Phase 1 reader) is the
//! acceptance test.

use std::collections::HashMap;
use std::fs::File;
use std::io::{Seek, SeekFrom, Write};

use shakmaty::{fen::Fen, Board, CastlingMode, Chess, Color, FromSetup, Position, Role, Square};

use crate::pgn::{PgnGame, PgnMove};
use crate::si5::{init_lists, COMMON_TAGS, MAX_TAG_LEN};

/// The namebase string types (codec_scid5.h NAME_INFO / NUM_NAME_TYPES).
const NB_PLAYER: u64 = 0;
const NB_EVENT: u64 = 1;
const NB_SITE: u64 = 2;
const NB_ROUND: u64 = 3;
const NB_INFO: u64 = 4;

/// The special move tokens (game.cpp / bytebuf.h nextMove).
const ENCODE_NAG: u8 = 11;
const ENCODE_COMMENT: u8 = 12;
const ENCODE_START_MARKER: u8 = 13;
const ENCODE_END_MARKER: u8 = 14;
const ENCODE_END_GAME: u8 = 15;

/// The IndexEntry flag bits the writer sets (indexentry.h enum).
const IDX_FLAG_START: u32 = 1 << 0; // game has its own start position
const IDX_FLAG_PROMO: u32 = 1 << 1; // game contains promotion(s)
const IDX_FLAG_UPROMO: u32 = 1 << 2; // ... underpromotions

/// The writer errors.
#[derive(Debug)]
pub enum Si5WriteError {
    Io(std::io::Error),
    /// A SAN that cannot be parsed against its position (illegal SAN,
    /// bad FEN, ...).
    Board(String),
    /// A piece index the encode tables cannot produce (> 15) — never
    /// happens on well-formed input; it means a list desync.
    BadPiece(usize),
    /// A value outside a field's bit width or an unsupported construct
    /// (the writer errors rather than silently truncating).
    Range(String),
}

impl std::fmt::Display for Si5WriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Si5WriteError::Io(e) => write!(f, "si5 write io: {e}"),
            Si5WriteError::Board(e) => write!(f, "si5 write board: {e}"),
            Si5WriteError::BadPiece(n) => write!(f, "si5 write: piece index {n} not on the board"),
            Si5WriteError::Range(e) => write!(f, "si5 write range: {e}"),
        }
    }
}

impl std::error::Error for Si5WriteError {}

impl From<std::io::Error> for Si5WriteError {
    fn from(e: std::io::Error) -> Self {
        Si5WriteError::Io(e)
    }
}

// ---------------------------------------------------------------------------
// The namebase
// ---------------------------------------------------------------------------

/// The append-only namebase (the .sn5): per-type interning + the raw
/// encoded records to append. The intern tables can be carried across
/// import runs (a resume appends only the NEW names — the namebase is
/// append-only per the spec).
#[derive(Default)]
pub struct NamebaseWriter {
    names: [HashMap<String, u32>; 4],
    /// The encoded records, in append order (names + db-info).
    records: Vec<u8>,
    /// The offset `records()` starts at (moved by `flush`).
    start_offset: usize,
}

impl NamebaseWriter {
    /// Intern `name` under `kind`, returning its id (the index of the
    /// name WITHIN its type list — per-type sequential from 0, the
    /// reader's `Namebase::names[kind]`).
    fn intern(&mut self, kind: u64, name: &str) -> u32 {
        debug_assert!(kind < NB_INFO);
        if let Some(&id) = self.names[kind as usize].get(name) {
            return id;
        }
        let id = self.names[kind as usize].len() as u32;
        self.names[kind as usize].insert(name.to_string(), id);
        append_name(&mut self.records, kind, name.as_bytes());
        id
    }

    /// Append a db-info record (type 4 — `key=value`; the reader skips
    /// these when reading names, the reference's forward-compat hook).
    pub fn set_db_info(&mut self, key: &str, value: &str) {
        let mut rec = String::with_capacity(key.len() + value.len() + 1);
        rec.push_str(key);
        rec.push('=');
        rec.push_str(value);
        append_name(&mut self.records, NB_INFO, rec.as_bytes());
    }

    pub fn player(&mut self, name: &str) -> u32 {
        self.intern(NB_PLAYER, name)
    }
    pub fn event(&mut self, name: &str) -> u32 {
        self.intern(NB_EVENT, name)
    }
    pub fn site(&mut self, name: &str) -> u32 {
        self.intern(NB_SITE, name)
    }
    pub fn round(&mut self, name: &str) -> u32 {
        self.intern(NB_ROUND, name)
    }

    /// Mark the current records as written (a resume starts from here:
    /// `records()` then yields only the names interned afterwards).
    pub fn flush(&mut self) {
        self.start_offset = self.records.len();
    }

    /// The records appended since the last `flush()` (or since
    /// construction) — what a resume writes.
    pub fn records(&self) -> &[u8] {
        &self.records[self.start_offset..]
    }

    /// The FULL record set (a fresh database writes all of it).
    pub fn all_records(&self) -> &[u8] {
        &self.records
    }

    /// The number of distinct names interned.
    pub fn name_count(&self) -> usize {
        self.names.iter().map(|m| m.len()).sum()
    }
}

/// Encode one namebase record: varint(length*8 + type) + data (the
/// reference's append_nbfile — the same LEB128 shape the reader decodes).
fn append_name(out: &mut Vec<u8>, kind: u64, data: &[u8]) {
    let mut val = (data.len() as u64) << 3 | kind;
    while val >= 128 {
        out.push((val as u8) | 0x80);
        val >>= 7;
    }
    out.push(val as u8);
    out.extend_from_slice(data);
}

// ---------------------------------------------------------------------------
// Index entry encoding
// ---------------------------------------------------------------------------

/// One index record's fields (the plain struct the writer fills;
/// `encode_index_entry` packs it, the reader's `Si5Entry::decode` is
/// the mirror and round-trips it).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IndexRecord {
    pub white_id: u32,
    pub black_id: u32,
    pub event_id: u32,
    pub site_id: u32,
    pub round_id: u32,
    pub white_elo: u16,
    pub black_elo: u16,
    /// Packed date: year << 9 | month << 5 | day (date.h).
    pub date: u32,
    pub event_date: u32,
    pub half_moves: u16,
    pub flags: u32,
    pub chess960: bool,
    /// 0 = none, 1 = white, 2 = black, 3 = draw (common.h).
    pub result: u8,
    pub white_rating_type: u8,
    pub black_rating_type: u8,
    pub eco: u16,
    pub variation_count: u8,
    pub comment_count: u8,
    pub nag_count: u8,
    pub stored_line_code: u8,
    pub final_mat_sig: u32,
    pub home_pawn_count: u8,
    pub home_pawn_data: [u8; 8],
    /// The game blob's (offset, length) in the .sg5.
    pub offset: u64,
    pub length: u32,
}

/// Encode one 56-byte index record (codec_scid5.h encode_IndexEntry).
pub fn encode_index_entry(rec: &IndexRecord) -> [u8; 56] {
    let pack = |a: u32, a_sz: u32, b: u32| -> u32 { (a << (32 - a_sz)) | b };
    let mut buf = [0u8; 56];
    let mut put = |i: usize, v: u32| buf[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
    put(0, pack(u32::from(rec.comment_count), 4, rec.white_id));
    put(1, pack(u32::from(rec.variation_count), 4, rec.black_id));
    put(2, pack(u32::from(rec.nag_count), 4, rec.event_id));
    put(3, rec.site_id);
    put(4, pack(u32::from(rec.chess960), 1, rec.round_id));
    put(5, pack(u32::from(rec.white_elo), 12, rec.date));
    put(6, pack(u32::from(rec.black_elo), 12, rec.event_date));
    put(7, pack(u32::from(rec.half_moves), 10, rec.flags));
    put(8, pack(rec.length, 17, (rec.offset >> 32) as u32));
    put(9, rec.offset as u32);
    put(
        10,
        pack(u32::from(rec.stored_line_code), 8, rec.final_mat_sig),
    );
    let rtypes_result = (u32::from(rec.white_rating_type) << 5)
        | (u32::from(rec.black_rating_type) << 3)
        | u32::from(rec.result);
    let hp16 = ((u32::from(rec.home_pawn_count) << 8) | rtypes_result) & 0xFFFF;
    put(11, pack(hp16, 16, u32::from(rec.eco)));
    buf[48..56].copy_from_slice(&rec.home_pawn_data);
    buf
}

/// The 4-bit count code (indexentry.h EncodeCount): the raw count
/// rounded to the reference's ladder {0..10, 15, 20, 30, 40, 50+}.
fn encode_count(x: usize) -> u8 {
    if x <= 10 {
        x as u8
    } else if x <= 12 {
        10
    } else if x <= 17 {
        11
    } else if x <= 24 {
        12
    } else if x <= 34 {
        13
    } else if x <= 44 {
        14
    } else {
        15
    }
}

/// The date as the packed 20-bit form (date.h: year << 9 | month << 5 |
/// day). Accepts `Y.M.D`, `Y.M` and `Y` (the reference stores partial
/// dates with zero components); `?`/garbage components store 0.
pub fn pack_date(s: &str) -> u32 {
    let mut it = s.splitn(3, '.');
    let num = |part: Option<&str>| -> u32 {
        part.and_then(|p| p.trim().parse::<u32>().ok())
            .unwrap_or(0)
            .min(0xFF_FFFF)
    };
    let y = num(it.next());
    let m = num(it.next());
    let d = num(it.next());
    (y << 9) | (m << 5) | d
}

/// The PGN result token as the 2-bit result code (common.h: 0 = none,
/// 1 = white, 2 = black, 3 = draw).
pub fn result_code(token: &str) -> u8 {
    match token.trim() {
        "1-0" => 1,
        "0-1" => 2,
        "1/2-1/2" => 3,
        _ => 0,
    }
}

/// The ECO string as the reference's 16-bit code (misc.cpp
/// eco_FromString: basic = (letter * 100 + digit) * ... the numbering
/// is `(letter-'A') * 13100 + d1 * 1310 + d2 * 131`, plus the 130
/// subcodes; partial codes are accepted (`C1` -> C10)). Returns 0 for
/// anything that is not A00..E99-shaped.
pub fn eco_code(s: &str) -> u16 {
    let b = s.as_bytes();
    let first = b.first().copied().unwrap_or(b' ');
    let mut eco = if (b'A'..=b'E').contains(&first) {
        u32::from(first - b'A') * 13100
    } else if (b'a'..=b'e').contains(&first) {
        u32::from(first - b'a') * 13100
    } else {
        return 0;
    };
    if b.len() < 2 {
        return (eco + 1) as u16;
    }
    if !b[1].is_ascii_digit() {
        return 0;
    }
    eco += u32::from(b[1] - b'0') * 1310;
    if b.len() < 3 {
        return (eco + 1) as u16;
    }
    if !b[2].is_ascii_digit() {
        return 0;
    }
    eco += u32::from(b[2] - b'0') * 131;
    // The optional extended subcode: a, a1..a4, b, ... z4 (130 total).
    if b.len() > 3 && b[3].is_ascii_lowercase() {
        eco += 1;
        eco += u32::from(b[3] - b'a') * 5;
        if b.len() > 4 && (b'1'..=b'4').contains(&b[4]) {
            eco += u32::from(b[4] - b'0');
        }
    }
    (eco + 1) as u16
}

/// The rating-type string as the reference's 3-bit code (game.cpp
/// ratingTypeNames: Elo, Rating, Rapid, ICCF, USCF, DWZ, ECF).
fn rating_type(s: &str) -> u8 {
    const NAMES: [&str; 7] = ["Elo", "Rating", "Rapid", "ICCF", "USCF", "DWZ", "ECF"];
    NAMES
        .iter()
        .position(|n| s.eq_ignore_ascii_case(n))
        .map(|i| i as u8)
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// The material + home-pawn signatures (matsig.h)
// ---------------------------------------------------------------------------

/// The 24-bit material signature (matsig.h matsig_Make): per-side
/// counts, pawns 4 bits (0-8), the others capped at 2 bits (0-3).
///
/// bit layout: BP 0-3, BN 4-5, BB 6-7, BR 8-9, BQ 10-11, WP 12-15,
/// WN 16-17, WB 18-19, WR 20-21, WQ 22-23.
pub fn mat_sig_from_board(board: &Board) -> u32 {
    let mut white = [0usize; 6];
    let mut black = [0usize; 6];
    for sq in 0..64 {
        if let Some(p) = board.piece_at(Square::new(sq)) {
            let idx = match p.role {
                Role::Queen => 0,
                Role::Rook => 1,
                Role::Bishop => 2,
                Role::Knight => 3,
                Role::Pawn => 4,
                Role::King => continue,
            };
            if p.color == Color::White {
                white[idx] += 1;
            } else {
                black[idx] += 1;
            }
        }
    }
    let cnt = |c: &[usize; 6], i: usize| (c[i].min(3)) as u32;
    (cnt(&white, 0) << 22)
        | (cnt(&white, 1) << 20)
        | (cnt(&white, 2) << 18)
        | (cnt(&white, 3) << 16)
        | ((white[4].min(8)) as u32) << 12
        | (cnt(&black, 0) << 10)
        | (cnt(&black, 1) << 8)
        | (cnt(&black, 2) << 6)
        | (cnt(&black, 3) << 4)
        | (black[4].min(8)) as u32
}

/// The home-pawn bitmap (position.cpp GetHPSig): a2..h2 are the top 8
/// bits, a7..h7 the low 8. A pawn ON its home square SETS its bit
/// (`if (*b == WP) hpSig |= 0x8000`) — HPSIG_StdStart = 0xFFFF (all 16
/// home), HPSIG_Empty = 0. (matsig.h's hpSig_make uses the INVERTED
/// polarity for its own search purpose; mainlineInfo compares against
/// HPSIG_StdStart, so GetHPSig's polarity is the one that matters.)
/// `pub` so the 3b in-place patch (si5_patch.rs) recomputes the
/// departure sequence through the SAME function the writer uses.
pub fn hp_sig(board: &Board) -> u16 {
    let mut sig = 0u16;
    for fyle in 0..8 {
        let w = Square::new(8 + fyle as u32); // a2..h2
        let b = Square::new(48 + fyle as u32); // a7..h7
        let w_home = board
            .piece_at(w)
            .is_some_and(|p| p.color == Color::White && p.role == Role::Pawn);
        let b_home = board
            .piece_at(b)
            .is_some_and(|p| p.color == Color::Black && p.role == Role::Pawn);
        if w_home {
            sig |= 0x8000u16 >> fyle;
        }
        if b_home {
            sig |= 0x0080u16 >> fyle;
        }
    }
    sig
}

/// The home-pawn change list (game.cpp mainlineInfo): after each
/// mainline move, recompute the 16-bit "not on its home square"
/// bitmap; when it CHANGES, record the lowest set bit of the XOR
/// (`__builtin_ctz(hpOld ^ hpNew)` — the pawn that moved), two
/// half-bytes per byte; the count is the number of half-bytes written.
///
/// Returns the number of half-bytes written (the reference's `hpCount` —
/// `hpVal[hpCount / 2] |= idx << (if hpCount % 2 == 0 { 4 } else { 0 })`,
/// `hpCount++` per change). THE PACKING: a new byte starts only when the
/// last is FULL (an EVEN number of half-bytes written); otherwise the
/// change fills the last byte's free LOW nibble. (The first cut had this
/// condition INVERTED — `% 2 == 1` pushed a new byte when the last was
/// half-full, so the list diverged into garbage after the first change;
/// the reference's rule is `(hpCount & 1) == 0 -> <<= 4`, i.e. a new byte
/// only on an even count.)
pub fn update_hp_change_list(
    counts: &mut Vec<u8>,
    hp_old: &mut u16,
    board: &Board,
    half_count: &mut u32,
) {
    let hp_new = hp_sig(board);
    let changed = *hp_old ^ hp_new;
    if changed == 0 {
        return;
    }
    *hp_old = hp_new;
    let idx = changed.trailing_zeros() as usize;
    debug_assert!(idx <= 0x0F);
    // The reference's packing (game.cpp mainlineInfo): `hpVal[hpCount / 2] |
    // = idx << (if hpCount % 2 == 0 { 4 } else { 0 })`, `hpCount++` per
    // change. `hpCount` is the number of HALF-BYTES written. A new byte
    // starts when `hpCount` is EVEN (the last byte is full or the list is
    // empty); otherwise the change fills the last byte's LOW nibble. The
    // half-byte count is tracked by the CALLER (it cannot be inferred from
    // the bytes alone — a low nibble of 0 is ambiguous: "no change" vs "bit
    // 0"), passed in as `half_count` and incremented here.
    if *half_count % 2 == 0 {
        // The last byte is full (or the list is empty): a new byte, the
        // change in the HIGH nibble.
        counts.push((idx as u8) << 4);
    } else {
        // The last byte is half-full: fill its LOW nibble.
        let last = counts.len() - 1;
        counts[last] |= idx as u8;
    }
    *half_count += 1;
}

// ---------------------------------------------------------------------------
// The stored-line dictionary (stored.cpp — the reference's 254 popular
// opening lines, embedded so the writer classifies exactly like Scid)
// ---------------------------------------------------------------------------

/// One stored line: its moves as FullMove words (stored.cpp's fm[]
/// layout: to bits 0-5, from bits 6-11, promo bits 12-13 (type - 2),
/// special flag bits 14-15 (castle = 3), piece bits 24-26, colour bit
/// 27).
#[derive(Clone, Copy, PartialEq, Eq)]
struct FullMove(u32);

impl FullMove {
    fn to(self) -> u32 {
        self.0 & 0x3F
    }
    fn from(self) -> u32 {
        (self.0 >> 6) & 0x3F
    }
    fn is_castle(self) -> bool {
        (self.0 & (3 << 14)) == (3 << 14)
    }
}

// The dictionary: 254 lines, `LINES[i]` = the moves of line i (the
// reference's Moves_[] boundaries as slices).
include!("si5_stored_lines.rs");

/// Classify a game's mainline (game.cpp mainlineInfo's StoredLine::
/// classify): the LONGEST dictionary line that is a PREFIX of the game
/// (ties keep the EARLIER code — the reference's strict `>`). 0 = no
/// line matched. The dictionary's words compare (from, to) only — the
/// piece/colour bits never enter the comparison (mainlineInfo's comp).
fn classify_stored_line(mainline: &[(Square, Square)]) -> u8 {
    let mut res = 0u8;
    let mut longest = 0usize;
    for (i, line) in LINES.iter().enumerate() {
        if line.len() > longest && line.len() <= mainline.len() && line_is_prefix(line, mainline) {
            res = (i + 1) as u8; // the reference's codes are 1-based (Moves_[i+1])
            longest = line.len();
        }
    }
    res
}

fn line_is_prefix(line: &[u32], game: &[(Square, Square)]) -> bool {
    for (j, &lm) in line.iter().enumerate() {
        let lm = FullMove(lm);
        let (from, to) = game[j];
        if lm.is_castle() {
            // The dictionary's castles are all kingside (the rook target
            // > the king's square); the game's castling rook must sit on
            // that same target square.
            if lm.to() != to.to_u32() || lm.from() != from.to_u32() {
                return false;
            }
        } else if from.to_u32() != lm.from() || to.to_u32() != lm.to() {
            return false;
        }
    }
    true
}

// ---------------------------------------------------------------------------
// The move encoder (game.cpp encodeMove, per piece type)
// ---------------------------------------------------------------------------

/// Encode one move (the reference's encodeMove): the 4-bit val (+ an
/// optional second byte for the diagonal queen move). `piece_num` is
/// the mover's index in its side's simulated list.
fn encode_move_bytes(
    piece_num: usize,
    from: Square,
    to: Square,
    role: Role,
    side: Color,
    promo: Option<Role>,
    castle: bool,
) -> Result<Vec<u8>, Si5WriteError> {
    if piece_num > 15 {
        return Err(Si5WriteError::BadPiece(piece_num));
    }
    let mut tail = Vec::with_capacity(1);
    let val: u8 = match role {
        Role::King => {
            let diff = to.to_u32() as i32 - from.to_u32() as i32;
            if diff == 0 {
                return Err(Si5WriteError::Board("null king move".into()));
            }
            // Castling: the reference passes `from + isCastle()` —
            // kingside 10, queenside 9. The CALLER passes the flag (the
            // diff alone cannot discriminate: a 2-FILE king step, Ke1-g1
            // after the f-file clears, is |diff| == 2 on the same rank —
            // the old guess encoded it as a castle, the g02 failure).
            if castle {
                if diff > 0 {
                    10
                } else {
                    9
                }
            } else {
                match diff {
                    -9 => 1,
                    -8 => 2,
                    -7 => 3,
                    -1 => 4,
                    1 => 5,
                    7 => 6,
                    8 => 7,
                    9 => 8,
                    _ => {
                        return Err(Si5WriteError::Board(format!(
                            "king step {diff} from {from:?}"
                        )))
                    }
                }
            }
        }
        Role::Pawn => {
            let dir = if side == Color::White { 1i32 } else { -1 };
            let diff = (to.to_u32() as i32 - from.to_u32() as i32) * dir;
            let base = if diff == 16 {
                15
            } else if diff == 8 {
                1
            } else if diff == 7 && to.file() != from.file() {
                0
            } else if diff == 9 && to.file() != from.file() {
                2
            } else {
                return Err(Si5WriteError::Board(format!(
                    "pawn move {diff} from {from:?} to {to:?}"
                )));
            };
            match promo {
                None => base,
                Some(Role::Queen) => base + 3,
                Some(Role::Rook) => base + 6,
                Some(Role::Bishop) => base + 9,
                Some(Role::Knight) => base + 12,
                Some(Role::King) | Some(Role::Pawn) => {
                    return Err(Si5WriteError::Board("king/pawn promo".into()))
                }
            }
        }
        Role::Bishop => {
            let rankdiff = to.rank() as i32 - from.rank() as i32;
            let fylediff = to.file() as i32 - from.file() as i32;
            if rankdiff * fylediff < 0 {
                u8::from(to.file()) + 8
            } else {
                u8::from(to.file())
            }
        }
        Role::Knight => match to.to_u32() as i32 - from.to_u32() as i32 {
            -17 => 1,
            -15 => 2,
            -10 => 3,
            -6 => 4,
            6 => 5,
            10 => 6,
            15 => 7,
            17 => 8,
            _ => return Err(Si5WriteError::Board(format!("knight {from:?} -> {to:?}"))),
        },
        Role::Rook => {
            if from.rank() == to.rank() {
                u8::from(to.file())
            } else {
                8 + u8::from(to.rank())
            }
        }
        Role::Queen => {
            if from.rank() == to.rank() {
                u8::from(to.file())
            } else if from.file() == to.file() {
                8 + u8::from(to.rank())
            } else {
                // The two-byte diagonal queen move: the move byte's code
                // is the FROM square's fyle (a rooklike code that is
                // illegal for a diagonal — the reader's discriminator),
                // the SECOND byte is 64 + the destination square.
                tail.push(to.to_u32() as u8 + 64);
                u8::from(from.file())
            }
        }
    };
    // The SECOND byte goes BEFORE the move byte (the reference's
    // `dest.emplace_back(multibyte)` fires before the caller pushes the
    // move byte — encodeMove's stream order, mirrored by the reader).
    // The stream order is [move byte][second byte]: the reader's
    // nextMove loop reads the move byte, and ONLY a queen diagonal's
    // decode_move_val consumes the following byte (bytebuf.h
    // `if (moveCode == square_Fyle(from)) to = *data_++ - 64`). The
    // second byte is 64 + destination, which is >= 64 and can never
    // collide with a move byte (<= 0xFF but the piece nibble resolves
    // it) — and crucially it must come AFTER, or every diagonal queen
    // move desyncs the stream.
    let mut out = Vec::with_capacity(2);
    out.push(val | ((piece_num as u8) << 4));
    out.extend(tail);
    Ok(out)
}

// ---------------------------------------------------------------------------
// The game blob
// ---------------------------------------------------------------------------

/// The seven-tag-roster names (the index + namebase carry them; the
/// blob's tag section must NOT) + the FEN/Variant tags (the start-board
/// section carries them).
const STR_TAGS: [&str; 7] = ["Event", "Site", "Date", "Round", "White", "Black", "Result"];

/// A tag pair list (name, value).
pub type TagPairs = Vec<(String, String)>;
/// The wire's mainline (from/to per move) — the stored-line classify's
/// input (the reference's mainlineInfo compares squares only).
pub type WireLine = Vec<(Square, Square)>;

/// Split a PGN game's tags into (the blob's extra tags, the STR tags
/// already in the index). The FEN/Variant tags are consumed by the
/// start-board section, never written as extra tags.
pub fn split_tags(game: &PgnGame) -> (TagPairs, TagPairs) {
    let mut extra = Vec::new();
    let mut str_tags = Vec::new();
    for (k, v) in &game.tags {
        if k == "FEN" || k == "Variant" {
            continue;
        }
        if STR_TAGS.contains(&k.as_str()) {
            str_tags.push((k.clone(), v.clone()));
        } else {
            extra.push((k.clone(), v.clone()));
        }
    }
    (extra, str_tags)
}

/// Encode ONE game's blob (game.cpp Game::Encode's order): extra tag
/// pairs, the start-board flags (+ FEN), the move bytes with the
/// variation/comment/NAG tokens, then the NUL-terminated comments.
///
/// `promo`/`underpromo` are the mainline's promotion flags (the
/// caller's scan — `mainline_scan`); `start_fen` is `None` for the
/// standard start. The move bytes are encoded against `pos` while the
/// SIMULATED lists (`lists`/`counts`, seeded with `init_lists`) are
/// maintained in lockstep — the same lists the reader decodes with.
#[allow(clippy::too_many_arguments)]
pub fn encode_game_blob(
    extra_tags: &[(String, String)],
    start_fen: Option<&str>,
    promo: bool,
    underpromo: bool,
    game: &PgnGame,
    pos: &mut Chess,
    lists: &mut [[(Square, Role); 16]; 2],
    counts: &mut [usize; 2],
) -> Result<(Vec<u8>, WireLine), Si5WriteError> {
    let mut out: Vec<u8> = Vec::new();
    let mut comments: Vec<String> = Vec::new();
    // The wire's mainline (from/to per move) for the stored-line
    // classify — the reference's mainlineInfo compares (from, to) only.
    let mut wire_line: WireLine = Vec::new();

    // --- the extra tag pairs (bytebuf.h encodeTags) ---
    for (name, value) in extra_tags {
        if name.is_empty() {
            continue; // cannot store empty tag names
        }
        if let Some(idx) = COMMON_TAGS.iter().position(|t| t == name) {
            // A common tag: 1 byte (241..250), no name.
            out.push(idx as u8 + MAX_TAG_LEN + 1);
        } else {
            let len = name.len().min(MAX_TAG_LEN as usize);
            out.push(len as u8);
            out.extend_from_slice(&name.as_bytes()[..len]);
        }
        let vlen = value.len().min(255);
        out.push(vlen as u8);
        out.extend_from_slice(&value.as_bytes()[..vlen]);
    }
    out.push(0); // the tag section terminator

    // --- the start board (bytebuf.h encodeStartBoard) ---
    let mut flags = 0u8;
    if start_fen.is_some() {
        flags |= 1;
    }
    if promo {
        flags |= 2;
    }
    if underpromo {
        flags |= 4;
    }
    out.push(flags);
    if let Some(fen) = start_fen {
        out.extend_from_slice(fen.as_bytes());
        out.push(0);
    }

    // --- the preamble comment: the FIRST move's comment slot (game.cpp
    // "A comment before the game itself is stored as a comment of
    // FirstMove") — it precedes any move on the wire.
    if let Some(pre) = game.preamble.as_deref().filter(|s| !s.is_empty()) {
        out.push(ENCODE_COMMENT);
        comments.push(pre.to_string());
    }

    // The side to move: the start FEN when present, else White.
    let mut side = match start_fen {
        Some(fen) if fen.split_whitespace().next() == Some("b") => Color::Black,
        _ => Color::White,
    };

    // The recursive PGN-order emit (the reference's nextMoveInPGN walk).
    let mut stats = EmitStats::default();
    // Root variations (a PGN group that replays from the START): the
    // reference files them as variations of the (virtual) first move —
    // on the wire they are START_MARKER groups at depth 0 before any
    // move. The reader attaches each under the root anchor (the last
    // child of `current`), so back-to-back groups work: each END_MARKER
    // pops to the root and the next START re-anchors there.
    //
    // EACH root variation emits on its OWN CLONE of the start state —
    // NEVER on the mainline's `pos`/`lists`/`side`: a root variation
    // replays from the START and leaves the position wherever it ends
    // (side included); sharing the state made the mainline's first move
    // parse against the variation's END position (`1. d4 ( 1. Nh3 )
    // 1... Nf6` parsed `d4` as a Black move — "illegal san", the MEGA
    // import's first failure). The reference's model is the same:
    // mainlineInfo walks `FirstMove->next` — the mainline ALWAYS starts
    // from the start position; root variations are sibling branches.
    for rv in &game.root_variations {
        let mut rv_pos = pos.clone();
        let mut rv_lists = *lists;
        let mut rv_counts = *counts;
        let mut rv_side = side;
        out.push(ENCODE_START_MARKER);
        stats.n_vars += 1;
        emit_line(
            rv,
            &mut rv_pos,
            &mut rv_lists,
            &mut rv_counts,
            &mut rv_side,
            &mut out,
            &mut comments,
            &mut stats,
            &mut wire_line,
        )?;
        out.push(ENCODE_END_MARKER);
    }
    emit_line(
        &game.movetext,
        pos,
        lists,
        counts,
        &mut side,
        &mut out,
        &mut comments,
        &mut stats,
        &mut wire_line,
    )?;
    out.push(ENCODE_END_GAME);

    // --- the comments: NUL-terminated, PGN order (encodeComments) ---
    for c in &comments {
        // The format stores raw bytes; NUL would truncate. The reference
        // assumes clean comments — strip NULs defensively (a NUL in a
        // PGN comment is pathological).
        out.extend_from_slice(c.replace('\0', "").as_bytes());
        out.push(0);
    }

    // The stats ride back through `stats`; the caller reads them.
    let _ = stats;
    Ok((out, wire_line))
}

/// The emit counters (comments/nags/variations — the reference's
/// countComments / encodeMovelist returns).
#[derive(Default)]
pub struct EmitStats {
    pub n_comments: usize,
    pub n_nags: usize,
    pub n_vars: usize,
}

/// Emit ONE line (a mainline or a variation) in PGN order: each move's
/// bytes, its comment marker, then its variations — the FIRST inline
/// (START_MARKER ... the whole variation ... END_MARKER), and for the
/// EXTRA ones the reference's re-emit shape `M START v1.. END START
/// v2.. END M` (MoveForwardInPGN: the move is emitted again at the
/// parent for each further variation; the reader's decode reproduces
/// this exactly).
///
/// The wire shape is the reference's `encodeMovelist` walk verbatim:
/// `M [comment] START [comment] <variation moves> END` — the variation
/// dives at the move it REPLACES (the reader attaches its first move
/// under M), and the move is NOT re-emitted for a single variation.
#[allow(clippy::too_many_arguments)]
fn emit_line(
    moves: &[PgnMove],
    pos: &mut Chess,
    lists: &mut [[(Square, Role); 16]; 2],
    counts: &mut [usize; 2],
    side: &mut Color,
    out: &mut Vec<u8>,
    comments: &mut Vec<String>,
    stats: &mut EmitStats,
    wire_line: &mut WireLine,
) -> Result<(), Si5WriteError> {
    for m in moves {
        // The move itself: parse the SAN against the CURRENT position,
        // encode its bytes with the mover's list index, then PLAY it
        // (the position and the simulated lists advance in lockstep —
        // the same updates the reader's decode applies).
        let sh = shakmaty::san::San::from_ascii(m.san.as_bytes())
            .map_err(|e| Si5WriteError::Board(format!("SAN {:?}: {e}", m.san)))?
            .to_move(pos)
            .map_err(|e| {
                // The failure context travels IN the error (the driver
                // logs it when it skips a corrupt game): the position at
                // the offending move — a bare "illegal san" without it is
                // undiagnosable (the MEGA import's corrupt-game hunt).
                Si5WriteError::Board(format!(
                    "SAN {:?}: {e} at {} ({:?} to move)",
                    m.san,
                    shakmaty::fen::Fen::from_position(pos, shakmaty::EnPassantMode::Always),
                    side
                ))
            })?;
        let (from, to, role, promo_role, castle) = match sh {
            shakmaty::Move::Normal {
                role,
                from,
                to,
                promotion,
                ..
            } => (from, to, role, promotion, false),
            // The reference's encodeKing takes `from + isCastle()` — the
            // king's TARGET is king +- 2 (kingside +2, queenside -2),
            // NOT the rook's square. Mirror that convention here.
            shakmaty::Move::Castle { king, rook } => {
                let kingside = rook.to_u32() > king.to_u32();
                let target = Square::new(if kingside {
                    king.to_u32() + 2
                } else {
                    king.to_u32() - 2
                });
                (king, target, Role::King, None, true)
            }
            shakmaty::Move::EnPassant { from, to } => (from, to, Role::Pawn, None, false),
            _ => return Err(Si5WriteError::Board("non-standard move".into())),
        };
        let piece_num = if castle {
            0 // the king — the token is the king's
        } else {
            let side_idx = if *side == Color::White { 0 } else { 1 };
            list_index(lists, counts, side_idx, from)?
        };
        out.extend_from_slice(&encode_move_bytes(
            piece_num, from, to, role, *side, promo_role, castle,
        )?);
        wire_line.push((from, to));

        // The comment marker (the reference marks EVERY commented move
        // — "Compatibility: SCID4 requires the markers").
        if let Some(c) = &m.comment {
            out.push(ENCODE_COMMENT);
            comments.push(c.clone());
            stats.n_comments += 1;
        }

        // The variations. The reference's wire shape (bytebuf.h
        // nextMove + game.cpp AddVariation / MoveExitVariation): a
        // variation following move M replays from M's ORIGIN — the
        // position BEFORE M. AddVariation does MoveBackup (undo M) and
        // appendChild's the variation's start on M; MoveExitVariation
        // rewinds to M and MoveForward replays it. Multiple variations
        // CHAIN — `M START v1 END START v2 END` — with NO re-emission
        // of M (each END replays M, each START undoes it again).
        //
        // M's origin state is snapshotted here (the EVOLVED lists too —
        // not a rebuild via init_lists: the reference's lists evolve
        // through captures with a specific order, and a rebuild would
        // desync from real SI5 databases).
        let pre_m = (pos.clone(), *lists, *counts, *side);
        for v in &m.variations {
            // Restore M's origin: the variation replays from here.
            *pos = pre_m.0.clone();
            *lists = pre_m.1;
            *counts = pre_m.2;
            *side = pre_m.3;
            out.push(ENCODE_START_MARKER);
            stats.n_vars += 1;
            if let Some(c) = &m.comment {
                // The reference re-emits the move's comment inside the
                // START_MARKER (encodeMovelist's startMarker branch).
                out.push(ENCODE_COMMENT);
                comments.push(c.clone());
                stats.n_comments += 1;
            }
            emit_line(v, pos, lists, counts, side, out, comments, stats, wire_line)?;
            out.push(ENCODE_END_MARKER);
        }
        if !m.variations.is_empty() {
            // The last variation left the state at its end; restore M's
            // origin to play M for the mainline.
            *pos = pre_m.0.clone();
            *lists = pre_m.1;
            *counts = pre_m.2;
            *side = pre_m.3;
        }

        // Play M on the mainline (the position and the simulated lists
        // advance in lockstep — the same updates the reader's decode
        // applies).
        pos.play_unchecked(sh);
        apply_move_to_lists(lists, counts, *side, sh, pos.board());
        *side = side.other();
    }
    Ok(())
}

/// The mover's index in its side's simulated list (the same lists the
/// reader maintains).
fn list_index(
    lists: &[[(Square, Role); 16]; 2],
    counts: &[usize; 2],
    side_idx: usize,
    from: Square,
) -> Result<usize, Si5WriteError> {
    lists[side_idx][..counts[side_idx]]
        .iter()
        .position(|(s, _)| *s == from)
        .ok_or(Si5WriteError::BadPiece(counts[side_idx]))
}

/// Apply one move to the SIMULATED lists exactly as the reader does
/// (the reference's DoSimpleMove): a capture swaps the captured piece
/// into the list's END slot and decrements the count; castling moves
/// the king (index 0) and the castling rook; everything else updates
/// the mover's square (and role, on a promotion).
pub fn apply_move_to_lists(
    lists: &mut [[(Square, Role); 16]; 2],
    counts: &mut [usize; 2],
    side: Color,
    m: shakmaty::Move,
    board_after: &Board,
) {
    let side_idx = if side == Color::White { 0 } else { 1 };
    let (from, to) = match m {
        shakmaty::Move::Normal { from, to, .. } => (from, to),
        shakmaty::Move::Castle { king, .. } => (king, king),
        shakmaty::Move::EnPassant { from, to } => (from, to),
        _ => return,
    };
    let captured_sq = match m {
        shakmaty::Move::Normal {
            capture: Some(_), ..
        } => Some(to),
        shakmaty::Move::EnPassant { from, to } => {
            // The captured pawn sits BEHIND the landing square.
            let ep = Square::new(if side == Color::White {
                to.to_u32() - 8
            } else {
                to.to_u32() + 8
            });
            let _ = from;
            Some(ep)
        }
        _ => None,
    };
    if let Some(cap_sq) = captured_sq {
        let enemy_idx = 1 - side_idx;
        if let Some(cap_idx) = lists[enemy_idx][..counts[enemy_idx]]
            .iter()
            .position(|(s, _)| *s == cap_sq)
        {
            counts[enemy_idx] -= 1;
            let last = counts[enemy_idx];
            lists[enemy_idx][cap_idx] = lists[enemy_idx][last];
        }
    }
    match m {
        shakmaty::Move::Castle { king, rook } => {
            // The king keeps index 0; the rook keeps its index.
            let king_sq = board_after.king_of(side).unwrap_or(king);
            lists[side_idx][0] = (king_sq, Role::King);
            let rook_file = rook.file();
            if let Some(ri) = lists[side_idx][..counts[side_idx]]
                .iter()
                .position(|(s, r)| {
                    *r == Role::Rook && s.file() == rook_file && s.rank() == king_sq.rank()
                })
            {
                // The rook's NEW square: the position's castling target
                // (kingside f-file, queenside d-file — the reader's rule).
                // The side test compares FILES, not a file against a
                // square: `rook_file > king.file()` — comparing the rook's
                // FILE (0-7) against the king's SQUARE (0-63) sent every
                // kingside castle down the queenside branch (the rook
                // "moved" to king+1 = its own square; the g02 trace: after
                // 9...O-O the black list still held (H8, Rook) and ply 61's
                // Rd8 found no piece on f8). Queenside worked by accident
                // (file 0 < any square -> the +1 branch is correct there),
                // which is why the O-O-O round-trip tests passed.
                let new_sq = Square::new(if rook.file() > king.file() {
                    king_sq.to_u32() - 1
                } else {
                    king_sq.to_u32() + 1
                });
                lists[side_idx][ri] = (new_sq, Role::Rook);
            }
        }
        shakmaty::Move::Normal {
            from,
            to,
            promotion,
            ..
        } => {
            let role = board_after
                .piece_at(to)
                .map(|p| p.role)
                .unwrap_or(Role::Pawn);
            if let Some(pi) = lists[side_idx][..counts[side_idx]]
                .iter()
                .position(|(s, _)| *s == from)
            {
                lists[side_idx][pi] = (to, role);
            }
            let _ = promotion;
        }
        shakmaty::Move::EnPassant { to, .. } => {
            if let Some(pi) = lists[side_idx][..counts[side_idx]]
                .iter()
                .position(|(s, _)| *s == from)
            {
                lists[side_idx][pi] = (to, Role::Pawn);
            }
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// The mainline scan (game.cpp mainlineInfo)
// ---------------------------------------------------------------------------

/// The mainline's derived data (the reference's mainlineInfo): the
/// half-move count, the promotion flags, the final material signature,
/// the home-pawn change list and the stored-line code — all computed
/// over the MAINLINE (the first child at every branch), exactly the
/// reference's scope.
#[derive(Default)]
pub struct MainlineInfo {
    pub half_moves: u16,
    pub promo: bool,
    pub underpromo: bool,
    pub mat_sig: u32,
    pub hp_count: u8,
    pub hp_data: [u8; 8],
    pub stored_line: u8,
    /// The mainline's (from, to) pairs (the stored-line classify's
    /// input — the reference compares squares only).
    pub moves: WireLine,
}

/// Scan the game's mainline: replay it (the SANs must be legal — the
/// same replay the app's board does), collecting the derived fields.
/// The stored-line classify compares (from, to) pairs ONLY (the
/// reference's mainlineInfo comp — the dictionary's piece/colour bits
/// never enter the comparison).
pub fn mainline_scan(game: &PgnGame, pos: &mut Chess) -> Result<MainlineInfo, Si5WriteError> {
    let mut info = MainlineInfo::default();
    let mut hp_old = 0xFFFFu16; // HPSIG_StdStart
    let mut hp_changes: Vec<u8> = Vec::new();
    // The reference's `hpCount`: the number of HALF-BYTES written (one per
    // home-pawn departure), capped at 16 (16 pawns; `hpVal[8]` holds 16
    // half-bytes). THE FIRST CUT stored `hp_changes.len()` — the BYTE count —
    // but `hpSig_PossibleMatch` reads the count as HALF-BYTES, so it walked
    // half the changes (the second-and-later departures were never seen).
    let mut hp_count: u32 = 0;

    for m in &game.movetext {
        let sh = shakmaty::san::San::from_ascii(m.san.as_bytes())
            .map_err(|e| Si5WriteError::Board(format!("SAN {:?}: {e}", m.san)))?
            .to_move(pos)
            .map_err(|e| Si5WriteError::Board(format!("SAN {:?}: {e}", m.san)))?;
        let (from, to, _role, promo_role, _is_castle) = match sh {
            shakmaty::Move::Normal {
                role,
                from,
                to,
                promotion,
                ..
            } => (from, to, role, promotion, false),
            shakmaty::Move::Castle { king, rook } => (king, rook, Role::King, None, true),
            shakmaty::Move::EnPassant { from, to } => (from, to, Role::Pawn, None, false),
            _ => return Err(Si5WriteError::Board("non-standard move".into())),
        };
        if promo_role.is_some() {
            info.promo = true;
            if promo_role != Some(Role::Queen) {
                info.underpromo = true;
            }
        }
        pos.play_unchecked(sh);
        info.half_moves = info.half_moves.saturating_add(1);
        update_hp_change_list(&mut hp_changes, &mut hp_old, pos.board(), &mut hp_count);
        info.moves.push((from, to));
    }
    info.mat_sig = mat_sig_from_board(pos.board());
    info.stored_line = classify_stored_line(&info.moves);
    // The HALF-BYTE count (the reference's `hpCount`, tracked by
    // `update_hp_change_list`), capped at 16.
    info.hp_count = hp_count.min(16) as u8;
    info.hp_data = [0u8; 8];
    for (i, b) in hp_changes.iter().take(8).enumerate() {
        info.hp_data[i] = *b;
    }
    // The 10-bit half-move field caps at 1023 (codec_scid5.h).
    if info.half_moves > 1023 {
        return Err(Si5WriteError::Range(format!(
            "half-move count {} exceeds the 10-bit field",
            info.half_moves
        )));
    }
    Ok(info)
}

// ---------------------------------------------------------------------------
// The database writer
// ---------------------------------------------------------------------------

/// Writes games into a three-file SI5 database (stem-based: `<stem>.si5`,
/// `<stem>.sg5`, `<stem>.sn5`). The index is append-ordered (game n at
/// byte n*56); the games file is append-ordered; the namebase is
/// append-only with interning (a resume reuses one `NamebaseWriter`).
pub struct Si5Writer {
    stem: String,
    index: File,
    games: File,
    namebase: NamebaseWriter,
    next_gnum: u64,
}

impl Si5Writer {
    /// Open (creating if needed) the database at `stem`. An EXISTING
    /// database is appended to (the import/resume path): the index and
    /// games files keep their bytes, new records go after them.
    pub fn open(stem: &str) -> std::io::Result<Self> {
        Self::open_with(stem, NamebaseWriter::default())
    }

    /// Open with an existing namebase's intern tables (a resume).
    pub fn open_with(stem: &str, namebase: NamebaseWriter) -> std::io::Result<Self> {
        let index = open_append(&format!("{stem}.si5"))?;
        let games = open_append(&format!("{stem}.sg5"))?;
        let n_games = index.metadata()?.len() / 56;
        Ok(Self {
            stem: stem.to_string(),
            index,
            games,
            namebase,
            next_gnum: n_games,
        })
    }

    /// The games written so far (the index length / 56).
    pub fn game_count(&self) -> u64 {
        self.next_gnum
    }

    /// The namebase (for `flush`/`records` across resume runs).
    pub fn namebase(&mut self) -> &mut NamebaseWriter {
        &mut self.namebase
    }

    /// Append one game: encode the blob, write it to the .sg5, build the
    /// index record (interning the STR names, scanning the mainline for
    /// the derived fields) and append the 56-byte record.
    pub fn write_game(&mut self, game: &PgnGame) -> Result<u64, Si5WriteError> {
        let gnum = self.next_gnum;

        // --- the tags ---
        let (extra_tags, _str_tags) = split_tags(game);
        let start_fen = game.start_fen().filter(|f| !f.trim().is_empty());
        let chess960 = game.is_chess960();

        // --- the position (the standard start unless a FEN tag) ---
        let mut pos = match start_fen {
            Some(fen) => {
                let parsed = fen
                    .parse::<Fen>()
                    .map_err(|e| Si5WriteError::Board(format!("start FEN: {e}")))?;
                let mode = if chess960 {
                    CastlingMode::Chess960
                } else {
                    CastlingMode::Standard
                };
                Chess::from_setup_unchecked(parsed.into_setup(), mode)
            }
            None => Chess::from_setup_unchecked(
                Fen::from_ascii(b"rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1")
                    .expect("start fen")
                    .into_setup(),
                if chess960 {
                    CastlingMode::Chess960
                } else {
                    CastlingMode::Standard
                },
            ),
        };

        // --- the mainline scan (the derived index fields) ---
        let info = mainline_scan(game, &mut pos)?;

        // --- the blob (a FRESH position + lists: the scan above played
        // the mainline; the blob encode replays from the start) ---
        let mut pos2 = match start_fen {
            Some(fen) => {
                let parsed = fen
                    .parse::<Fen>()
                    .map_err(|e| Si5WriteError::Board(format!("start FEN: {e}")))?;
                let mode = if chess960 {
                    CastlingMode::Chess960
                } else {
                    CastlingMode::Standard
                };
                Chess::from_setup_unchecked(parsed.into_setup(), mode)
            }
            None => Chess::from_setup_unchecked(
                Fen::from_ascii(b"rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1")
                    .expect("start fen")
                    .into_setup(),
                if chess960 {
                    CastlingMode::Chess960
                } else {
                    CastlingMode::Standard
                },
            ),
        };
        let mut lists: [[(Square, Role); 16]; 2] = [[(Square::A1, Role::Pawn); 16]; 2];
        let mut counts: [usize; 2] = [0, 0];
        init_lists(&mut lists, &mut counts, pos2.board());
        let (blob, _wire_line) = encode_game_blob(
            &extra_tags,
            start_fen,
            info.promo,
            info.underpromo,
            game,
            &mut pos2,
            &mut lists,
            &mut counts,
        )?;
        if blob.len() >= 1 << 17 {
            return Err(Si5WriteError::Range(format!(
                "game blob {} bytes exceeds the 128KB limit",
                blob.len()
            )));
        }

        // --- the index record ---
        let mut rec = IndexRecord {
            white_id: self.namebase.player(game.white()),
            black_id: self.namebase.player(game.black()),
            event_id: self.namebase.event(game.event()),
            site_id: self.namebase.site(game.site()),
            round_id: self.namebase.round(game.round()),
            white_elo: game
                .tag("WhiteElo")
                .and_then(|s| s.trim().parse().ok())
                .unwrap_or(0)
                .min(4000) as u16,
            black_elo: game
                .tag("BlackElo")
                .and_then(|s| s.trim().parse().ok())
                .unwrap_or(0)
                .min(4000) as u16,
            date: pack_date(game.date()),
            event_date: pack_date(game.tag("EventDate").unwrap_or("")),
            half_moves: info.half_moves,
            chess960,
            result: result_code(game.result_str()),
            white_rating_type: rating_type(game.tag("WhiteRatingType").unwrap_or("Elo")),
            black_rating_type: rating_type(game.tag("BlackRatingType").unwrap_or("Elo")),
            eco: game.eco().map(eco_code).unwrap_or(0),
            variation_count: encode_count(stats_variations(game)),
            comment_count: encode_count(count_comments(game)),
            nag_count: 0, // the parser drops NAGs today (see emit_line)
            stored_line_code: info.stored_line,
            final_mat_sig: info.mat_sig,
            home_pawn_count: info.hp_count,
            home_pawn_data: info.hp_data,
            offset: 0, // patched after the .sg5 append
            length: blob.len() as u32,
            ..Default::default()
        };
        let mut flags = 0u32;
        if start_fen.is_some() {
            flags |= IDX_FLAG_START;
        }
        if info.promo {
            flags |= IDX_FLAG_PROMO;
        }
        if info.underpromo {
            flags |= IDX_FLAG_UPROMO;
        }
        rec.flags = flags;

        // --- append the blob, then the record ---
        let offset = self.games.seek(SeekFrom::End(0))?;
        if offset >= 1 << 47 {
            return Err(Si5WriteError::Range("games file exceeds 2^47".into()));
        }
        self.games.write_all(&blob)?;
        rec.offset = offset;

        let encoded = encode_index_entry(&rec);
        self.index.seek(SeekFrom::Start(gnum * 56))?;
        self.index.write_all(&encoded)?;
        self.next_gnum += 1;
        Ok(gnum)
    }

    /// Append the namebase records written so far to the .sn5 (the
    /// namebase file is written LAST — the index's ids point into it).
    ///
    /// THE EXPLICIT SEEK TO THE END IS THE FIX for the MEGA import's
    /// namebase corruption: `open_append` opens WITHOUT O_APPEND (the
    /// .si5/.sg5 writes seek explicitly, so they never needed it), and
    /// a fresh `File` starts at offset 0 — every checkpoint used to
    /// OVERWRITE the .sn5 from byte 0 instead of appending (the file
    /// ended up as the largest single batch with the first batch's tail
    /// left over — 1,453 B, mid-name, at 4.9M AND 13.5M games). The
    /// seek makes the append what the doc always claimed.
    pub fn flush_namebase(&mut self) -> std::io::Result<()> {
        use std::io::Seek;
        let path = format!("{}.sn5", self.stem);
        let mut f = open_append(&path)?;
        f.seek(std::io::SeekFrom::End(0))?;
        f.write_all(self.namebase.records())?;
        self.namebase.flush();
        Ok(())
    }

    /// The namebase file's CURRENT size on disk (the resume path uses
    /// it to truncate the re-interned records back off: the re-intern
    /// re-adds the existing names to the intern tables AND their
    /// records to the buffer — `records()` would re-write them; the
    /// driver instead truncates the .sn5 to this size before the new
    /// records are appended, so the file ends up exactly-once).
    pub fn namebase_disk_len(&self) -> std::io::Result<u64> {
        Ok(std::fs::metadata(format!("{}.sn5", self.stem))
            .map(|m| m.len())
            .unwrap_or(0))
    }

    /// Flush everything (the games + index are append-through; the
    /// namebase is the only buffered part).
    pub fn finish(mut self) -> Result<(), Si5WriteError> {
        self.flush_namebase()?;
        Ok(())
    }
}

fn open_append(path: &str) -> std::io::Result<File> {
    use std::fs::OpenOptions;
    // The EXPLICIT truncate(false): an existing database keeps its bytes
    // (the import/resume path appends); a fresh file is created empty.
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
}

/// The variation count (the reference's n_vars: one per `(` group,
/// root variations included).
fn stats_variations(game: &PgnGame) -> usize {
    fn count(moves: &[PgnMove]) -> usize {
        moves
            .iter()
            .map(|m| m.variations.len() + count_variants(&m.variations))
            .sum()
    }
    fn count_variants(vars: &[Vec<PgnMove>]) -> usize {
        vars.iter().map(|v| 1 + count(v)).sum()
    }
    count(&game.movetext) + game.root_variations.iter().map(|v| count(v)).sum::<usize>()
}

/// The comment count (the reference's countComments: every move with a
/// comment, the preamble included).
fn count_comments(game: &PgnGame) -> usize {
    fn count(moves: &[PgnMove]) -> usize {
        moves
            .iter()
            .map(|m| {
                m.comment.is_some() as usize + m.variations.iter().map(|v| count(v)).sum::<usize>()
            })
            .sum()
    }
    let mut n =
        count(&game.movetext) + game.root_variations.iter().map(|v| count(v)).sum::<usize>();
    if game.preamble.as_deref().is_some_and(|s| !s.is_empty()) {
        n += 1;
    }
    n
}

// Keep the unused-import warnings honest for the helper's board use.
const _: fn(&Board) -> u16 = hp_sig;

#[cfg(test)]
mod tests {
    use super::*;

    /// The round-trip over the repo's example games: PGN -> SI5 -> the
    /// Phase 1 reader, move-for-move (the acceptance test the sign-off
    /// names).
    #[test]
    fn roundtrip_examples_pgn_to_si5_to_pgn() {
        let text = include_str!("../examples/test_games.pgn");
        let games = crate::pgn::parse(text).expect("parse examples");
        assert!(!games.is_empty());

        let dir = std::env::temp_dir().join(format!("si5-writer-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let stem = dir.join("rt").to_string_lossy().to_string();

        {
            let mut w = Si5Writer::open(&stem).expect("open writer");
            for g in &games {
                w.write_game(g)
                    .unwrap_or_else(|e| panic!("write {}: {e}", g.white()));
            }
            w.finish().expect("finish");
        }

        let mut r = crate::si5::Si5Reader::open(&stem).expect("open reader");
        assert_eq!(r.game_count(), games.len() as u64);
        for (n, g) in games.iter().enumerate() {
            let d = r
                .read_game(n as u64)
                .unwrap_or_else(|e| panic!("read {n}: {e}"));
            let sans = d.mainline_sans();
            let expected: Vec<&str> = g.movetext.iter().map(|m| m.san.as_str()).collect();
            assert_eq!(sans, expected, "game {n} mainline");
            let get = |k: &str| {
                d.tags
                    .iter()
                    .find(|(t, _)| t == k)
                    .map(|(_, v)| v.clone())
                    .unwrap_or_default()
            };
            assert_eq!(get("White"), g.white(), "game {n} white");
            assert_eq!(get("Black"), g.black(), "game {n} black");
            assert_eq!(get("Result"), g.result_str(), "game {n} result");
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A ROOT VARIATION must not corrupt the mainline (the MEGA import's
    /// first failure, game "Zhou, Guoyu vs Wu, Xinliang": `1. d4 (
    /// 1. Nh3 ) 1... Nf6 ...`). The root variation replays from the
    /// start on its OWN state clone; the mainline always starts from the
    /// start position (the reference's mainlineInfo walks
    /// `FirstMove->next`). Before the fix the shared state left the
    /// position at the variation's END (Black to move) and the mainline's
    /// `d4` failed as "illegal san". The game below is the REAL one from
    ///    the Lumbras PGN (the 3rd Rooky Mini-Open 2026), mainline
    ///    verified legal move-for-move (77 plies).
    #[test]
    fn root_variation_does_not_corrupt_the_mainline() {
        let text = "[Event \"3rd The Rooky Mini-Open 2026\"]\n\
                    [Site \"Forum Park Hotel Bangkok\"]\n[Date \"2026.04.06\"]\n\
                    [Round \"6\"]\n[White \"Zhou, Guoyu\"]\n[Black \"Wu, Xinliang\"]\n\
                    [Result \"1-0\"]\n\n\
                    1. d4 ( 1. Nh3 ) 1... Nf6 2. c4 e6 3. Nf3 b6 4. Nc3 Bb4 5. e3 O-O \
                    6. Bd3 Bb7 7. O-O d5 8. a3 Bd6 9. Re1 c5 10. dxc5 bxc5 11. b3 Re8 \
                    12. Bb2 Nbd7 13. Rc1 Rc8 14. h3 Bb8 15. cxd5 exd5 16. b4 Qe7 \
                    17. bxc5 Nxc5 18. Bb1 Nce4 19. Ne2 Bc7 20. Qa4 Bb6 21. Bd4 Nc5 \
                    22. Qb4 Nfe4 23. Nf4 Ba5 24. Qxa5 Nb3 25. Qb5 Rxc1 26. Qxb3 Nd2 \
                    27. Nxd2 Rxe1+ 28. Kh2 Rc1 29. Qd3 g6 30. Bb2 Rc6 31. Nxd5 Qd6+ \
                    32. g3 Rd8 33. Qd4 f6 34. Ne4 Qxd5 35. Ba2 Qxa2 36. Qxd8+ Kg7 \
                    37. Bxf6+ Rxf6 38. Qxf6+ Kg8 39. Qd8+ 1-0\n\n";
        let games = crate::pgn::parse(text).expect("parse");
        assert_eq!(games.len(), 1);
        assert_eq!(
            games[0].root_variations.len(),
            1,
            "premise: one root variation"
        );

        let dir = std::env::temp_dir().join(format!("si5-rootvar-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let stem = dir.join("rv").to_string_lossy().to_string();

        {
            let mut w = Si5Writer::open(&stem).expect("open writer");
            w.write_game(&games[0])
                .unwrap_or_else(|e| panic!("write: {e}"));
            w.finish().expect("finish");
        }

        let mut r = crate::si5::Si5Reader::open(&stem).expect("open reader");
        let d = r.read_game(0).expect("read game 0");
        let sans = d.mainline_sans();
        let expected: Vec<&str> = games[0].movetext.iter().map(|m| m.san.as_str()).collect();
        assert_eq!(sans, expected, "mainline survives a root variation");
        // The variation's first move (Nh3) must be present in the tree
        // as a root-anchored branch (the reader attaches it under the
        // root anchor).
        let root_children: Vec<&String> = d.arena[0]
            .children
            .iter()
            .map(|c| &d.arena[*c].san)
            .collect();
        assert!(
            root_children.iter().any(|s| s.as_str() == "Nh3"),
            "the root variation's first move is attached at the root: {root_children:?}"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The index record round-trips through the reader's decode: the
    /// writer's encode + the reader's decode must agree field-for-field
    /// (the 12-word bitfield packing is hand-rolled on both sides).
    #[test]
    fn index_record_roundtrips() {
        let rec = IndexRecord {
            white_id: 0x0ABC_DEF0,
            black_id: 0x1234,
            event_id: 0x5678,
            site_id: 0x9ABC,
            round_id: 0x77,
            white_elo: 2500,
            black_elo: 2400,
            date: pack_date("2026.12.30"),
            event_date: pack_date("2026.01.01"),
            half_moves: 84,
            flags: IDX_FLAG_START | IDX_FLAG_PROMO,
            chess960: true,
            result: 3,
            white_rating_type: 2,
            black_rating_type: 5,
            eco: eco_code("B12"),
            variation_count: 11,
            comment_count: 3,
            nag_count: 1,
            stored_line_code: 42,
            final_mat_sig: 0xABCDEF,
            home_pawn_count: 5,
            home_pawn_data: [1, 2, 3, 4, 5, 6, 7, 8],
            offset: 0x1_0000_ABCD,
            length: 300,
        };
        let bytes = encode_index_entry(&rec);
        let decoded = crate::si5::Si5Entry::decode(&bytes);
        assert_eq!(decoded.white_id, rec.white_id);
        assert_eq!(decoded.black_id, rec.black_id);
        assert_eq!(decoded.event_id, rec.event_id);
        assert_eq!(decoded.site_id, rec.site_id);
        assert_eq!(decoded.round_id, rec.round_id);
        assert!(decoded.chess960);
        assert_eq!(decoded.white_elo, rec.white_elo);
        assert_eq!(decoded.black_elo, rec.black_elo);
        assert_eq!(decoded.date, rec.date);
        assert_eq!(decoded.event_date, rec.event_date);
        assert_eq!(decoded.half_moves, rec.half_moves);
        assert_eq!(decoded.result, rec.result);
        assert_eq!(decoded.eco, rec.eco);
        // The reader keeps the RAW 4-bit code (the ladder decode is a
        // search-side concern — GetVariationCount's DecodeCount).
        assert_eq!(decoded.variation_count, 11);
        assert_eq!(decoded.length, rec.length);
        assert_eq!(decoded.offset, rec.offset);
        assert_eq!(decoded.comment_count, 3);
        assert_eq!(decoded.nag_count, 1);
    }

    #[test]
    fn date_and_result_and_eco_pack() {
        assert_eq!(pack_date("2026.12.30"), (2026 << 9) | (12 << 5) | 30);
        assert_eq!(pack_date("1858.??.??"), 1858 << 9);
        assert_eq!(pack_date("????"), 0);
        assert_eq!(result_code("1-0"), 1);
        assert_eq!(result_code("0-1"), 2);
        assert_eq!(result_code("1/2-1/2"), 3);
        assert_eq!(result_code("*"), 0);
        // misc.cpp eco_FromString: A00 = 1, each basic code +131... the
        // numbering is (letter*100 + n) * 131-ish; verify against the
        // reference's own examples: A00=1, and "B12" = 1*13100 + 1*1310
        // + 2*131 + 1 = 15722... computed by the function itself.
        assert_eq!(eco_code("A00"), 1);
        assert_eq!(eco_code(""), 0);
        assert_eq!(eco_code("Z99"), 0);
        assert_eq!(eco_code("B12"), 13100 + 1310 + 262 + 1);
        // A partial code: "c4" -> C40 (the reference accepts it; the
        // letter's weight is 13100, so C4 = 26200 + 5240 + 1).
        assert_eq!(eco_code("c4"), 26200 + 5240 + 1, "C4 partial");
    }

    #[test]
    fn encode_count_ladder() {
        assert_eq!(encode_count(0), 0);
        assert_eq!(encode_count(10), 10);
        assert_eq!(encode_count(12), 10);
        assert_eq!(encode_count(13), 11);
        assert_eq!(encode_count(17), 11);
        assert_eq!(encode_count(24), 12);
        assert_eq!(encode_count(34), 13);
        assert_eq!(encode_count(44), 14);
        assert_eq!(encode_count(45), 15);
        assert_eq!(encode_count(1000), 15);
    }

    #[test]
    fn namebase_varint_roundtrips_through_the_reader() {
        let dir = std::env::temp_dir().join(format!("si5-nb-w-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("w.sn5");
        let mut nb = NamebaseWriter::default();
        let p1 = nb.player("Alice");
        let p2 = nb.player("Bob");
        let p1b = nb.player("Alice"); // dedup
        assert_eq!(p1, p2.saturating_sub(1));
        assert_eq!(p1, p1b);
        nb.set_db_info("type", "pgnreader");
        std::fs::write(&path, nb.all_records()).unwrap();
        let read =
            crate::si5::Si5Reader::open_triple(&dir.join("none.si5"), &dir.join("none.sg5"), &path);
        // The triple open needs the other two files; read the namebase
        // directly through the reader's own parser instead.
        drop(read);
        let nb_read = read_namebase_via_reader(&path);
        assert_eq!(
            nb_read.names[0],
            vec!["Alice".to_string(), "Bob".to_string()]
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// THE NAMEBASE APPEND REGRESSION (the MEGA import's namebase
    /// corruption): `flush_namebase` must APPEND to the .sn5 across
    /// checkpoints, never overwrite from byte 0. The bug: `open_append`
    /// opens WITHOUT O_APPEND (the .si5/.sg5 writes seek explicitly, so
    /// they never needed it) and a fresh `File` starts at offset 0 —
    /// every checkpoint overwrote the file's head, leaving the largest
    /// single batch with the first batch's tail (1,453 B, mid-name, at
    /// both 4.9M and 13.5M games). Two checkpoints with disjoint new
    /// names must produce a .sn5 the reader walks COMPLETELY, holding
    /// every name in order.
    #[test]
    fn namebase_flush_appends_across_checkpoints() {
        let dir = std::env::temp_dir().join(format!(
            "si5-nb-append-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let stem = dir.join("db").to_string_lossy().to_string();
        let sn5 = format!("{stem}.sn5");

        let mut w = Si5Writer::open(&stem).expect("open writer");
        // Checkpoint 1: three players + an event.
        assert_eq!(w.namebase().player("Alice"), 0);
        assert_eq!(w.namebase().player("Bob"), 1);
        assert_eq!(w.namebase().player("Cara"), 2);
        assert_eq!(w.namebase().event("Tal Memorial"), 0);
        w.flush_namebase().expect("flush 1");
        let after_one = std::fs::metadata(&sn5).unwrap().len();

        // Checkpoint 2: MORE players + an event — the flush must APPEND
        // these after checkpoint 1's records, not overwrite them.
        assert_eq!(w.namebase().player("Dane"), 3);
        assert_eq!(w.namebase().player("Erik"), 4);
        assert_eq!(w.namebase().event("Wijk aan Zee"), 1);
        w.flush_namebase().expect("flush 2");
        let after_two = std::fs::metadata(&sn5).unwrap().len();
        assert!(
            after_two > after_one,
            "the second flush must GROW the .sn5 ({after_one} -> {after_two})"
        );

        // The reader must walk the WHOLE file (no truncated record) and
        // see every name in interning order.
        let nb = read_namebase_via_reader(std::path::Path::new(&sn5));
        assert_eq!(
            nb.names[0],
            vec![
                "Alice".to_string(),
                "Bob".to_string(),
                "Cara".to_string(),
                "Dane".to_string(),
                "Erik".to_string()
            ]
        );
        assert_eq!(
            nb.names[1],
            vec!["Tal Memorial".to_string(), "Wijk aan Zee".to_string()]
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The reader's namebase parser over a writer-produced file (the
    /// varint shapes must agree).
    fn read_namebase_via_reader(path: &std::path::Path) -> crate::si5::Namebase {
        // The reader's read_namebase is private; go through the public
        // open_triple with dummy si5/sg5 files.
        let dir = path.parent().unwrap();
        let si5 = dir.join("dummy.si5");
        let sg5 = dir.join("dummy.sg5");
        std::fs::write(&si5, []).unwrap();
        std::fs::write(&sg5, []).unwrap();
        crate::si5::Si5Reader::open_triple(&si5, &sg5, path)
            .expect("open")
            .namebase
    }

    #[test]
    fn hp_change_list_records_moved_pawns() {
        // The standard start: no changes. e4 then e5: two changes (the
        // e2 and e7 pawns), packed one half-byte each.
        let mut pos: Chess = Chess::default();
        let mut hp = 0xFFFFu16;
        let mut changes: Vec<u8> = Vec::new();
        let mut half_count = 0u32;
        update_hp_change_list(&mut changes, &mut hp, pos.board(), &mut half_count);
        assert!(changes.is_empty(), "the standard start changes nothing");
        let e4 = shakmaty::san::San::from_ascii(b"e4")
            .unwrap()
            .to_move(&pos)
            .unwrap();
        pos.play_unchecked(e4);
        update_hp_change_list(&mut changes, &mut hp, pos.board(), &mut half_count);
        assert_eq!(changes.len(), 1, "e4 moves the e2 pawn off its home");
        // e2 = fyle 4 -> the e2 bit (0x0800) CLEARS -> XOR bit 11 ->
        // the high half-byte of the first byte.
        assert_eq!(changes[0] >> 4, 11);
        assert_eq!(half_count, 1, "one half-byte written");
    }

    #[test]
    fn mat_sig_of_the_start() {
        let pos: Chess = Chess::default();
        // MATSIG_StdStart: Q/R/B/N x2 each side, pawns 8 each.
        let sig = mat_sig_from_board(pos.board());
        let expected: u32 = (1 << 22)
            | (2 << 20)
            | (2 << 18)
            | (2 << 16)
            | (8 << 12)
            | (1 << 10)
            | (2 << 8)
            | (2 << 6)
            | (2 << 4)
            | 8;
        assert_eq!(sig, expected);
    }

    #[test]
    fn stored_line_classifies_the_opera_game() {
        // 1.e4 e5 2.Nf3 Nc6 3.Bb5 ... — the dictionary's Ruy Lopez lines
        // start 1.e4 e5 2.Nf3 Nc6 3.Bb5 (if present); at minimum the
        // classify must not crash and must return a code < 255.
        let text = include_str!("../examples/opera_game.pgn");
        let games = crate::pgn::parse(text).unwrap();
        let mut pos: Chess = Chess::default();
        let info = mainline_scan(&games[0], &mut pos).unwrap();
        assert_eq!(info.half_moves, 33);
        assert!(info.stored_line < 255);
        // The cap is 16 HALF-BYTES (the reference's exact cap — 16 pawns,
        // `hpVal[8]` holds 16 half-bytes); the first cut's cap was 8 (the
        // BYTE count — wrong, see the hpSig writer-fix design).
        assert!(info.hp_count <= 16);
    }

    /// The hpSig change-list packing (the hpSig writer-fix regression):
    /// the reference packs two home-pawn departures per byte, the FIRST in
    /// the HIGH nibble, and the count is the number of HALF-BYTES. The first
    /// cut had the packing condition INVERTED (`% 2 == 1` pushed a new byte
    /// when the last was half-full) and stored the BYTE count — the list
    /// diverged into garbage after the first change. These tests pin the
    /// reference's exact behaviour.
    #[test]
    fn hp_change_list_packs_two_per_byte_first_in_the_high_nibble() {
        // A synthetic change sequence through `update_hp_change_list` is not
        // possible (it recomputes the sig from the board), so the packing is
        // pinned via `mainline_scan` over a real game (below) + a direct
        // check of the packing rule here: two changes [a, b] pack to
        // `(a << 4) | b`; three changes [a, b, c] pack to `(a << 4) | b, c << 4`.
        // The rule is exercised end-to-end by the game-0 test below; this
        // test documents it.
        // The packing rule (mirroring `update_hp_change_list`): a new byte
        // starts when the HALF-BYTE count is EVEN; otherwise the change fills
        // the last byte's LOW nibble. The half-byte count is tracked (it
        // cannot be inferred from the bytes alone).
        let pack = |idxs: &[u8]| -> Vec<u8> {
            let mut counts: Vec<u8> = Vec::new();
            for (i, &idx) in idxs.iter().enumerate() {
                if i % 2 == 0 {
                    counts.push(idx << 4);
                } else {
                    let last = counts.len() - 1;
                    counts[last] |= idx;
                }
            }
            counts
        };
        // Two changes: [11, 5] -> one byte 0xB5.
        assert_eq!(pack(&[11, 5]), vec![0xB5]);
        // Three changes: [11, 5, 4] -> 0xB5, 0x40 (the last byte half-full).
        assert_eq!(pack(&[11, 5, 4]), vec![0xB5, 0x40]);
        // Four changes: [11, 5, 4, 12] -> 0xB5, 0x4C.
        assert_eq!(pack(&[11, 5, 4, 12]), vec![0xB5, 0x4C]);
    }

    /// The GROUND-TRUTH game-0 test (the hpSig writer-fix regression): the
    /// first Lumbras game (1.e4 c6 2.Nf3 d5 3.d3 Bg4 4.Be2 Nf6 5.h3 Bxf3
    /// 6.gxf3 e5 7.c3 Nbd7 8.Bg5 Be7 9.Nd2 Nh5 10.Be3 Nc5 11.Nb3 Ne6 12.d4
    /// Nhf4 13.Rh2 Bd6 14.Bxf4 Nxf4 15.Bf1 exd4 16.Qxd4 Ne6) has EIGHT
    /// home-pawn departures — bit indices [11, 5, 4, 12, 8, 9, 3, 13] — which
    /// pack (two per byte, first in the high nibble) to `b5 4c 89 3d` with
    /// hp_count = 8 (the HALF-BYTE count). The first cut produced `b0 5f` /
    /// hp_count=2 (the inverted packing + the byte count).
    #[test]
    fn hp_change_list_ground_truth_game0() {
        // Game 0's mainline (the first-51 fixture's first game).
        let text = "[Event \"T\"]\n[Site \"S\"]\n[Date \"2026.11.06\"]\n[Round \"1.1\"]\n\
                    [White \"W\"]\n[Black \"B\"]\n[Result \"0-1\"]\n\n\
                    1. e4 c6 2. Nf3 d5 3. d3 Bg4 4. Be2 Nf6 5. h3 Bxf3 6. gxf3 e5 \
                    7. c3 Nbd7 8. Bg5 Be7 9. Nd2 Nh5 10. Be3 Nc5 11. Nb3 Ne6 \
                    12. d4 Nhf4 13. Rh2 Bd6 14. Bxf4 Nxf4 15. Bf1 exd4 16. Qxd4 Ne6 0-1\n\n";
        let games = crate::pgn::parse(text).unwrap();
        assert_eq!(games.len(), 1);
        let mut pos: Chess = Chess::default();
        let info = mainline_scan(&games[0], &mut pos).unwrap();
        // The ground truth: 8 departures, packed b5 4c 89 3d, hp_count 8.
        assert_eq!(info.hp_count, 8, "the half-byte count");
        assert_eq!(
            &info.hp_data[..4],
            &[0xb5, 0x4c, 0x89, 0x3d],
            "the packed change list"
        );
        // The remaining bytes are zero (only 4 bytes = 8 half-bytes used).
        assert_eq!(&info.hp_data[4..], &[0u8; 4]);
    }

    /// The ODD-count test (the hpSig writer-fix): an ODD number of
    /// departures leaves the last byte HALF-FULL (the low nibble zero) and
    /// the count is the number of half-bytes (the changes), not the bytes.
    /// 1.e4 e5 2.Nf3 — three pawn departures? No: e4 (e2), e5 (e7) = 2
    /// departures (Nf3 is a knight). Use a line with an ODD number: 1.e4 e5
    /// 2.d4 — e4 (e2), e5 (e7), d4 (d2) = 3 departures -> 2 bytes (the last
    /// half-full), hp_count = 3.
    #[test]
    fn hp_change_list_odd_count_leaves_the_last_byte_half_full() {
        let text = "[Event \"T\"]\n[Site \"S\"]\n[Date \"2026.01.01\"]\n[Round \"-\"]\n\
                    [White \"W\"]\n[Black \"B\"]\n[Result \"*\"]\n\n1. e4 e5 2. d4 *\n\n";
        let games = crate::pgn::parse(text).unwrap();
        let mut pos: Chess = Chess::default();
        let info = mainline_scan(&games[0], &mut pos).unwrap();
        // 3 departures: e2 (bit 11), e7 (bit 3), d2 (bit 12).
        // Packed: [11, 3] -> 0xB3, [12] -> 0xC0. hp_count = 3 (half-bytes).
        assert_eq!(info.hp_count, 3, "the half-byte count (odd)");
        assert_eq!(info.hp_data[0], 0xB3, "the first byte");
        assert_eq!(info.hp_data[1], 0xC0, "the last byte (half-full)");
        assert_eq!(&info.hp_data[2..], &[0u8; 6], "the rest zero");
    }
}
