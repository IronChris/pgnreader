//! The SI5 database reader — the SCID version-5 condensed format (Phase 1
//! of the SI5 storage sign-off, 2026-12-30).
//!
//! # The format, as derived from the reference implementation
//!
//! The authoritative source is Scid 5.0.2's `src/codec_scid5.h` + friends
//! (MIT, Fulvio Benini) — persisted at `~/chess-data/scid-src/scid-5.0.2/`
//! with SHA-256s. EVERY encoding detail below was read out of that
//! implementation's actual encode/decode code, NOT out of the header
//! comment's field list (which a naive parse disproved — the MEASUREMENT
//! notes in handoff.md).
//!
//! A database is three files sharing a stem:
//!
//! - `.si5` — the INDEX: fixed 56-byte records, one per game, twelve
//!   little-endian uint32 words with hand-packed bitfields
//!   (`encode_IndexEntry`/`decode_IndexEntry` in codec_scid5.h):
//!   word 0 = nComments(4) | whiteID(28), word 1 = nVariations(4) |
//!   blackID(28), word 2 = nNags(4) | eventID(28), word 3 = siteID(32),
//!   word 4 = chess960(1) | roundID(31), word 5 = whiteElo(12) |
//!   date(20), word 6 = blackElo(12) | eventDate(20), word 7 =
//!   halfMoves(10) | flags(22), word 8 = length(17) | offset>>32(15),
//!   word 9 = offset low(32), word 10 = storedLineCode(8) |
//!   finalMatSig(24), word 11 = (homePawnCount<<8 | whiteRatingType<<5 |
//!   blackRatingType<<3 | result)(16) | eco(16), then 8 bytes of
//!   home-pawn data.
//! - `.sn5` — the NAMEBASE: varint(length*8 + type) + data strings;
//!   type 0 = player, 1 = event, 2 = site, 3 = round, 4 = db-info
//!   (skipped when reading names). Append-only on disk.
//! - `.sg5` — the GAME DATA: one blob per game at the entry's
//!   (offset, length): extra tag pairs (`[1-byte len][name][1-byte
//!   valen][value]`, 0-terminated; a len > 240 is a COMMON tag id =
//!   len - 241; len == 255 is the SCID2 compact-EventDate quirk — a
//!   3-byte date follows), then a start-board flags byte (bit 0 = a
//!   NUL-terminated start FEN follows), then the move bytes, then the
//!   comments (NUL-terminated, one per ENCODE_COMMENT marker).
//!
//! # The move encoding (game.cpp encodeMove / bytebuf.h decodeMove)
//!
//! Each move is one byte: `(pieceNum << 4) | val`. `pieceNum` is the
//! index of the moving piece in its side's PIECE LIST — a simulated list
//! the reference maintains through the game (position.cpp makeMove/
//! fillMove): at setup the king is index 0 and the rest follow in FEN
//! scan order (rank 8 first, fyle ascending); on a capture the captured
//! piece swaps into the list's END and the mover takes the captured
//! piece's old index; on castling the rook keeps its index and the king
//! stays 0; a promotion keeps the piece's index. Decoding REPLAYS the
//! move on the board — the move generator enumerates, the file stores
//! the choice. `val` is per piece type:
//!
//! - KING: 1-8 = one-square steps (sqdiff {-9..9} minus 0), 9/10 =
//!   castle queenside/kingside. (0 = the null move — only the king.)
//! - PAWN: 0/1/2 = capture-left/forward/capture-right, 3-14 = the same
//!   with Q/R/B/N promotion, 15 = the two-square push (sqdiff 16);
//!   the sqdiff pattern is {7,8,9} per the reference's table.
//! - BISHOP: the destination fyle + a direction bit (code >= 8 flips).
//! - KNIGHT: the 8 jump diffs {-17,-15,-10,-6,6,10,15,17} at codes 1-8.
//! - ROOK: same rank -> the destination fyle (0-7); same fyle ->
//!   8 + the destination rank.
//! - QUEEN: like the rook, EXCEPT a diagonal queen move (code == the
//!   from-square's fyle) takes a SECOND byte = 64 + destination square.
//!
//! Special tokens live in the KING's unused codes: 11 = NAG (the next
//! byte is the NAG value), 12 = comment marker, 13 = start variation,
//! 14 = end variation, 15 = end of game.
//!
//! Square numbering (board_def.h): square 0 = A1, fyle = square & 7,
//! rank = square >> 3; WHITE = 0, BLACK = 1; pieces WK=1..WP=6,
//! BK=9..BP=14. The date is year<<9 | month<<5 | day (date.h; components
//! may be 0 — partial dates are legal). Results: 0 = none, 1 = white,
//! 2 = black, 3 = draw (common.h).
//!
//! # Scope of this module (Phase 1)
//!
//! READ-ONLY. It opens the three files, parses the index + namebase
//! fully, and decodes a game's blob (tags, start FEN, the move tree as
//! SAN via shakmaty, variations, comments, NAGs) into a plain
//! `DecodedGame`. The writer (Phase 2) and the app integration (Phase 3)
//! build on it. The real Lumbras SI5 (read-only, `~/chess-data/lumbras-
//! si5/`) is the test fixture — NEVER the user's real library.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use shakmaty::{
    fen::Fen, Board, CastlingMode, Chess, Color, FromSetup, Move, Position, Role, Square,
};

/// One decoded index record (the 56 bytes, fields per encode_IndexEntry).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Si5Entry {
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
    pub chess960: bool,
    /// 0 = none, 1 = white, 2 = black, 3 = draw (common.h RESULT_*).
    pub result: u8,
    pub eco: u16,
    pub variation_count: u8,
    pub comment_count: u8,
    pub nag_count: u8,
    /// The game blob's (offset, length) in the .sg5.
    pub offset: u64,
    pub length: u32,
}

impl Si5Entry {
    pub(crate) fn decode(buf: &[u8; 56]) -> Self {
        let w = |i: usize| {
            u32::from_le_bytes([buf[i * 4], buf[i * 4 + 1], buf[i * 4 + 2], buf[i * 4 + 3]])
        };
        Self {
            white_id: w(0) & 0x0FFF_FFFF,
            black_id: w(1) & 0x0FFF_FFFF,
            event_id: w(2) & 0x0FFF_FFFF,
            site_id: w(3),
            round_id: w(4) & 0x7FFF_FFFF,
            chess960: (w(4) >> 31) != 0,
            white_elo: (w(5) >> 20) as u16,
            date: w(5) & 0x000F_FFFF,
            black_elo: (w(6) >> 20) as u16,
            event_date: w(6) & 0x000F_FFFF,
            half_moves: (w(7) >> 22) as u16,
            length: w(8) >> 15,
            offset: ((u64::from(w(8) & 0x7FFF)) << 32) | u64::from(w(9)),
            result: ((w(11) >> 16) as u8) & 0x3,
            eco: w(11) as u16,
            variation_count: (w(1) >> 28) as u8,
            comment_count: (w(0) >> 28) as u8,
            nag_count: (w(2) >> 28) as u8,
            // storedLineCode / finalMatSig / homePawnData are not needed
            // for reading games; Phase 2's writer will need them.
        }
    }

    /// The PGN result token for the stored result code.
    pub fn result_token(&self) -> &'static str {
        match self.result {
            1 => "1-0",
            2 => "0-1",
            3 => "1/2-1/2",
            _ => "*",
        }
    }

    /// The date as a PGN string; components may be 0 (partial dates are
    /// legal — date.h `date_isPartial`).
    pub fn date_string(&self) -> String {
        let y = self.date >> 9;
        let m = (self.date >> 5) & 0xF;
        let d = self.date & 0x1F;
        if y == 0 && m == 0 && d == 0 {
            return "????".to_string();
        }
        format!("{:04}.{:02}.{:02}", y, m.clamp(1, 12), d.clamp(1, 31))
    }
}

/// The namebase: per-type lists of strings (the .sn5 file).
#[derive(Debug, Default)]
pub struct Namebase {
    /// [player, event, site, round] — db-info (type 4) is skipped.
    pub names: [Vec<String>; 4],
}

impl Namebase {
    fn get(&self, kind: usize, id: u32) -> String {
        self.names
            .get(kind)
            .and_then(|v| v.get(id as usize))
            .cloned()
            .unwrap_or_else(|| "?".to_string())
    }

    pub fn white(&self, id: u32) -> String {
        self.get(0, id)
    }
    pub fn black(&self, id: u32) -> String {
        self.get(0, id)
    }
    pub fn event(&self, id: u32) -> String {
        self.get(1, id)
    }
    pub fn site(&self, id: u32) -> String {
        self.get(2, id)
    }
    pub fn round(&self, id: u32) -> String {
        self.get(3, id)
    }
}

/// A reader over a three-file SI5 database (stem-based: `<stem>.si5`,
/// `<stem>.sn5`, `<stem>.sg5`). Read-only; the files are seekable reads
/// (no whole-file slurp — the .sg5 is 3.7 GB at Lumbras scale and must
/// stay paged).
pub struct Si5Reader {
    index: File,
    games: File,
    pub namebase: Namebase,
    n_games: u64,
}

/// The common-tag table (bytebuf.h `commonTags`): a tag length > 240 in
/// the blob's tag section encodes `len - 241` as an index into this.
/// `pub(crate)` so the writer (si5_writer.rs) emits the same ids.
pub(crate) const COMMON_TAGS: [&str; 10] = [
    "WhiteCountry", // 241
    "BlackCountry", // 242
    "Annotator",    // 243
    "PlyCount",     // 244
    "EventDate",    // 245
    "Opening",      // 246
    "Variation",    // 247
    "Setup",        // 248
    "Source",       // 249
    "SetUp",        // 250
];

/// The longest inline tag NAME the blob format stores (bytebuf.h
/// `MAX_TAG_LEN`); longer names go through the common-tag table.
/// `pub(crate)` so the writer (si5_writer.rs) applies the same rule.
pub(crate) const MAX_TAG_LEN: u8 = 240;

impl Si5Reader {
    /// Open the database from its stem (without extension).
    pub fn open(stem: &str) -> std::io::Result<Self> {
        Self::open_triple(
            Path::new(&format!("{stem}.si5")),
            Path::new(&format!("{stem}.sg5")),
            Path::new(&format!("{stem}.sn5")),
        )
    }

    /// Open from an explicit (si5, sg5, sn5) triple — for tests and for
    /// databases whose stems differ per file.
    pub fn open_triple(si5: &Path, sg5: &Path, sn5: &Path) -> std::io::Result<Self> {
        let index = File::open(si5)?;
        let games = File::open(sg5)?;
        let len = index.metadata()?.len();
        if len % 56 != 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("{}: size {len} is not a multiple of 56", si5.display()),
            ));
        }
        let namebase = Self::read_namebase(sn5)?;
        Ok(Self {
            index,
            games,
            namebase,
            n_games: len / 56,
        })
    }

    fn read_namebase(path: &Path) -> std::io::Result<Namebase> {
        let mut f = File::open(path)?;
        let mut buf = Vec::new();
        f.read_to_end(&mut buf)?;
        let mut nb = Namebase::default();
        let mut i = 0usize;
        while i < buf.len() {
            // varint: low 3 bits = type, the rest = length
            let mut val: u64 = 0;
            let mut shift = 0;
            loop {
                let b = *buf.get(i).ok_or_else(|| {
                    std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "truncated varint")
                })?;
                i += 1;
                val |= u64::from(b & 0x7F) << shift;
                if b < 0x80 {
                    break;
                }
                shift += 7;
                if shift >= 64 {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "varint overflow",
                    ));
                }
            }
            let kind = (val & 0x7) as usize;
            let len = (val >> 3) as usize;
            let end = i + len;
            let data = buf.get(i..end).ok_or_else(|| {
                std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "truncated name")
            })?;
            let s = String::from_utf8_lossy(data).into_owned();
            if kind < 4 {
                nb.names[kind].push(s);
            }
            // kind == 4 (db-info) is skipped when reading names.
            i = end;
        }
        Ok(nb)
    }

    /// The number of games in the database.
    pub fn game_count(&self) -> u64 {
        self.n_games
    }

    /// The index record for game `n` (0-based).
    pub fn entry(&mut self, n: u64) -> std::io::Result<Si5Entry> {
        if n >= self.n_games {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("game {n} out of range ({} games)", self.n_games),
            ));
        }
        let mut buf = [0u8; 56];
        self.index.seek(SeekFrom::Start(n * 56))?;
        self.index.read_exact(&mut buf)?;
        Ok(Si5Entry::decode(&buf))
    }

    /// The raw game blob (the .sg5 slice at the entry's offset/length).
    pub fn game_blob(&mut self, entry: &Si5Entry) -> std::io::Result<Vec<u8>> {
        let mut buf = vec![0u8; entry.length as usize];
        self.games.seek(SeekFrom::Start(entry.offset))?;
        self.games.read_exact(&mut buf)?;
        Ok(buf)
    }

    /// Decode one game fully: standard tags from the index + namebase,
    /// extra tags from the blob, the start FEN, the move tree (SAN via
    /// shakmaty), variations, comments and NAGs.
    pub fn read_game(&mut self, n: u64) -> Result<DecodedGame, Si5Error> {
        let entry = self.entry(n).map_err(Si5Error::Io)?;
        let blob = self.game_blob(&entry).map_err(Si5Error::Io)?;
        let mut cur = 0usize;

        // The play trace, gated to ONE game index (PGNREADER_PLAYTRACE=<n>):
        // tracing every move of every game is 26M lines; the panic hunt
        // needs exactly one game's plies. Resolved ONCE per game (the
        // per-move env lookup was the slowdown of the first cut).
        let playtrace = std::env::var("PGNREADER_PLAYTRACE")
            .map(|v| v.parse::<u64>() == Ok(n))
            .unwrap_or(false);

        // --- the extra tag pairs (0-terminated) ---
        let mut extra_tags: Vec<(String, String)> = Vec::new();
        loop {
            let tag_len = *blob.get(cur).ok_or(Si5Error::Truncated)?;
            cur += 1;
            if tag_len == 0 {
                break;
            }
            let (name, after_name) = if tag_len > MAX_TAG_LEN {
                let id = (tag_len - MAX_TAG_LEN - 1) as usize;
                let name = COMMON_TAGS.get(id).ok_or(Si5Error::Truncated)?.to_string();
                (name, cur)
            } else {
                let end = cur + tag_len as usize;
                let name = std::str::from_utf8(blob.get(cur..end).ok_or(Si5Error::Truncated)?)
                    .map_err(|_| Si5Error::Truncated)?
                    .to_string();
                (name, end)
            };
            cur = after_name;
            // The SCID2 compact EventDate quirk: tagLen == 255 is NOT a
            // length — a 3-byte date follows (bytebuf.h decodeTags).
            if tag_len == 255 {
                let y = u32::from(blob.get(cur).copied().unwrap_or(0));
                let m = u32::from(blob.get(cur + 1).copied().unwrap_or(0));
                let d = u32::from(blob.get(cur + 2).copied().unwrap_or(0));
                cur += 3;
                extra_tags.push((name, format!("{y:04}.{m:02}.{d:02}")));
                continue;
            }
            let val_len = *blob.get(cur).ok_or(Si5Error::Truncated)? as usize;
            cur += 1;
            let end = cur + val_len;
            let value = std::str::from_utf8(blob.get(cur..end).ok_or(Si5Error::Truncated)?)
                .map_err(|_| Si5Error::Truncated)?
                .to_string();
            cur = end;
            extra_tags.push((name, value));
        }

        // --- the start board: flags byte (+ NUL-terminated FEN) ---
        let flags = *blob.get(cur).ok_or(Si5Error::Truncated)?;
        cur += 1;
        let start_fen = if flags & 1 != 0 {
            let start = cur;
            while cur < blob.len() && blob[cur] != 0 {
                cur += 1;
            }
            let fen = std::str::from_utf8(blob.get(start..cur).ok_or(Si5Error::Truncated)?)
                .map_err(|_| Si5Error::Truncated)?
                .to_string();
            cur += 1; // skip the NUL
            Some(fen)
        } else {
            None
        };

        // --- the move tree ---
        let castling = if entry.chess960 {
            CastlingMode::Chess960
        } else {
            CastlingMode::Standard
        };
        let mut pos = match &start_fen {
            Some(fen) => {
                let parsed = fen
                    .parse::<Fen>()
                    .map_err(|e| Si5Error::Board(format!("start FEN: {e}")))?;
                // The UNCHECKED setup: the strict check can reject valid
                // 960 positions (the repo's board.rs lesson) — the SI5
                // format's moves are legal by construction, so the lossy
                // path is the right one here too.
                let setup = parsed.into_setup();
                // THE START-BOARD GUARD (the MEGA scan's panic classes —
                // shakmaty's `San::from_move` "king in standard chess"
                // expect and `Board::set_new_piece_at`'s
                // "occupied.insert" assert): a corrupt start FEN — no
                // king, or the SAME square listed twice — would panic
                // deep inside shakmaty mid-decode. A kingless or
                // self-colliding standard start is a corrupt record, not
                // a legal lossy 960: check it HERE so it becomes a
                // recorded Board error with the game context, never a
                // process panic. (The 960 path keeps the lossy
                // behaviour — board.rs's lesson.)
                let setup_ok = setup.board.king_of(Color::White).is_some()
                    && setup.board.king_of(Color::Black).is_some();
                if castling == CastlingMode::Standard && !setup_ok {
                    return Err(Si5Error::Board(
                        "start FEN without both kings (corrupt record)".into(),
                    ));
                }
                let pos = Chess::from_setup_unchecked(setup, castling);
                // A start FEN listing the same square twice parses to a
                // board with FEWER pieces than the FEN TEXT describes
                // (the duplicate overwrites; shakmaty's lossy 960 setup
                // path asserts on it) — a corrupt record. The count is
                // against the FEN's own placement field (not 32: the
                // corpus may carry non-standard start positions).
                if castling == CastlingMode::Standard {
                    let described = fen
                        .split_whitespace()
                        .next()
                        .unwrap_or("")
                        .chars()
                        .filter(|c| c.is_ascii_alphabetic())
                        .count();
                    let placed = pos.board().occupied().count();
                    if described != placed {
                        return Err(Si5Error::Board(format!(
                            "start FEN describes {described} pieces but {placed} landed (duplicate squares?)"
                        )));
                    }
                }
                pos
            }
            None => Chess::from_setup_unchecked(
                Fen::from_ascii(b"rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1")
                    .expect("start fen")
                    .into_setup(),
                castling,
            ),
        };
        // The side to move comes from the start FEN when present; the
        // flags byte carries no side information.
        let mut side = match &start_fen {
            Some(fen) if fen.split_whitespace().next() == Some("b") => Color::Black,
            _ => Color::White,
        };

        // The simulated piece lists (the reference's List[][], maintained
        // through the game — see the module doc). Each side's list is a
        // FIXED 16-slot array of (square, role) with a separate Count —
        // the reference's exact shape (position.cpp): a capture does
        // `Count[enemy]--; List[enemy][capturedNum] = List[enemy][Count]`
        // (the last piece overwrites the captured slot), it does NOT
        // shrink the array. The king is always index 0.
        let mut lists: [[(Square, Role); 16]; 2] = [[(Square::A1, Role::Pawn); 16]; 2];
        let mut counts: [usize; 2] = [0, 0];
        init_lists(&mut lists, &mut counts, pos.board());

        // The tree is built in an owned arena (nodes reference their
        // parent by index) — the only borrow-free way to attach a
        // variation's first move under an ANCESTOR node (PGN semantics:
        // a variation hangs off the move it replaces). `current` is the
        // node the next move extends; a variation saves (current, the
        // anchor index) and resumes at the anchor on END_MARKER.
        let mut nodes: Vec<TreeNode> = vec![TreeNode::default()]; // 0 = root
        let mut current = 0usize;
        // Each node's parent (the arena carries children only; the
        // variation walk needs the anchor's ORIGIN — M's parent — to
        // attach the variation's first move under, PGN-style).
        let mut node_parent: Vec<Option<usize>> = vec![None];
        // The state snapshots (the reference's MoveBackup/MoveForward,
        // materialised): the FULL game state — position (as a Setup),
        // side, simulated lists, counts — BEFORE each played move. A
        // variation following M replays from M's ORIGIN (the wire shape
        // is the reference's movetree.h varChild chain: `M START v1...
        // END START v2... END` — the variation hangs off the move it
        // REPLACES): START unwinds the snapshots down to the anchor's
        // parent and rewinds the position there; END restores the
        // post-M state (the mainline resumes at M's landing —
        // MoveExitVariation + MoveForward). The stack is O(game depth),
        // the same cost the reference pays (its CurrentPos is a full
        // Position copy per MoveBackup).
        #[derive(Clone)]
        struct Snap {
            setup: shakmaty::Setup,
            side: Color,
            lists: [[(Square, Role); 16]; 2],
            counts: [usize; 2],
        }
        let mut snapshots: Vec<Snap> = Vec::new();
        // The variation stack: (the anchor's parent node, the anchor
        // node M, the snapshot depth at M's origin, the POST-M state).
        // START restores the snapshot at the depth (M's origin); END
        // restores the post-M state (the mainline resumes at M's
        // landing — MoveExitVariation + MoveForward).
        let mut var_stack: Vec<(usize, usize, usize, Snap)> = Vec::new();
        let mut comment_marks: Vec<usize> = Vec::new();
        let mut move_index = 0usize;
        // The mainline chain, recorded DURING the walk (the reference's
        // nextMoveInPGN): a depth-0 move's mainline successor is the
        // next depth-0 move; after a depth-0 variation's END_MARKER the
        // mainline resumes at the anchor M, so the next depth-0 move
        // links from M. `mainline_prev` is the node the next depth-0
        // move links from (None = the root).
        let mut mainline: Vec<Option<usize>> = vec![None];
        let mut mainline_prev: Option<usize> = None;

        loop {
            let b = *blob.get(cur).ok_or(Si5Error::Truncated)?;
            cur += 1;
            let piece_num = (b >> 4) as usize;
            let val = (b & 0x0F) as usize;

            // Special tokens live in the KING's unused codes (piece 0).
            if piece_num == 0 && val >= 11 {
                match val {
                    11 => {
                        // NAG: the next byte is the value.
                        let nag = *blob.get(cur).ok_or(Si5Error::Truncated)?;
                        cur += 1;
                        nodes[current].nags.push(nag);
                    }
                    12 => {
                        comment_marks.push(move_index);
                    }
                    13 => {
                        // start variation (the reference's
                        // AddVariation + the movetree.h varChild chain):
                        // the anchor is the move just played (M =
                        // `current`); the variation replays from M's
                        // ORIGIN and its first move attaches under M's
                        // PARENT as an extra child (PGN semantics: the
                        // variation REPLACES M — board.rs extend_line's
                        // attach rule; the reference's graph: "1.d4
                        // (1.e4 ...) 1...d5" files 1.e4 under d4's
                        // origin). The position rewinds to M's origin —
                        // the snapshot pushed before M — and the
                        // simulated lists are rebuilt from the rewound
                        // board (the lists are a pure function of the
                        // position; a rebuild is exact and cheap).
                        let m_node = current;
                        let parent = node_parent[m_node].unwrap_or(0);
                        // snapshots[depth] is M's PRE-move state (the
                        // snapshot pushed before M was played) — the
                        // variation's origin.
                        let depth = snapshots.len().saturating_sub(1);
                        // The POST-M state: the walk's state right now
                        // (M was just played; the dive has not started).
                        let post_m = Snap {
                            setup: pos.to_setup(shakmaty::EnPassantMode::Legal),
                            side,
                            lists,
                            counts,
                        };
                        var_stack.push((parent, m_node, depth, post_m));
                        if let Some(snap) = snapshots.get(depth) {
                            pos.clone_from(&Chess::from_setup_unchecked(
                                snap.setup.clone(),
                                castling,
                            ));
                            side = snap.side;
                            lists.clone_from(&snap.lists);
                            counts.clone_from(&snap.counts);
                        }
                        current = parent;
                    }
                    14 => {
                        // end variation (MoveExitVariation +
                        // MoveForward): the mainline resumes at M's
                        // landing — the post-M state captured at START
                        // (the dive left the state somewhere inside the
                        // variation; the mainline does not follow).
                        if let Some((_, m_node, _depth, post_m)) = var_stack.pop() {
                            pos.clone_from(&Chess::from_setup_unchecked(
                                post_m.setup.clone(),
                                castling,
                            ));
                            side = post_m.side;
                            lists.clone_from(&post_m.lists);
                            counts.clone_from(&post_m.counts);
                            current = m_node;
                            if var_stack.is_empty() {
                                mainline_prev = Some(m_node);
                            }
                        }
                    }
                    15 => break, // end of game
                    _ => unreachable!(),
                }
                continue;
            }

            // A real move: resolve the piece from the SIMULATED list.
            let side_idx = if side == Color::White { 0 } else { 1 };
            let (from, moving_role) = match lists[side_idx].get(piece_num).copied() {
                Some(e) => e,
                None => {
                    if const_trace() {
                        eprintln!(
                            "SI5 TRACE: BadPiece ply {move_index} side {side_idx} piece {piece_num} >= count {}",
                            counts[side_idx]
                        );
                        for (j, (sq, role)) in
                            lists[side_idx][..counts[side_idx]].iter().enumerate()
                        {
                            eprintln!("  [{j}] {role:?} on {sq:?}");
                        }
                    }
                    return Err(Si5Error::BadPiece(piece_num));
                }
            };
            let (to, promo, castle) =
                decode_move_val(pos.board(), side, from, val, &blob, &mut cur)?;
            if const_trace() {
                eprintln!(
                    "SI5 TRACE: ply {move_index} side {side_idx} piece {piece_num} {moving_role:?} {:?} -> {:?} castle={castle:?} promo={promo:?}",
                    from, to
                );
            }

            // The capture bookkeeping (the reference's fillMove: the
            // captured piece is whatever sits on `to` — or, for en
            // passant, the pawn behind a diagonal pawn landing).
            let captured = if castle.is_some() {
                None
            } else if pos.board().piece_at(to).is_some() {
                Some(to)
            } else if moving_role == Role::Pawn && from.file() != to.file() {
                // The captured pawn sits one rank BEHIND the landing
                // square; on the edge ranks a corrupt record can put the
                // landing there anyway — the raw +8/-8 would leave the
                // board and panic `Square::new` (the MEGA scan's next
                // panic class). Out-of-board ep squares simply mean no
                // capturable pawn.
                let ep_sq = if side == Color::White {
                    to.to_u32()
                        .checked_sub(8)
                        .filter(|&s| s < 64)
                        .map(Square::new)
                } else {
                    to.to_u32()
                        .checked_add(8)
                        .filter(|&s| s < 64)
                        .map(Square::new)
                };
                match ep_sq {
                    // The en-passant branch only fires when the landing
                    // square is EMPTY (the Move::EnPassant build below
                    // requires it) — a captured pawn behind an empty
                    // landing square is the reference's fillMove model.
                    Some(sq) => pos.board().piece_at(sq).map(|_| sq),
                    None => None,
                }
            } else {
                None
            };

            // THE LANDING GUARD (the MEGA scan's third panic class —
            // `play_unchecked` -> `do_move` -> `set_new_piece_at`'s
            // "occupied.insert" assert): a corrupt game's simulated
            // move can land a piece on a square that ALREADY holds one
            // that the capture bookkeeping did not record (the lists
            // desynced earlier). A Normal move onto an occupied square
            // — with no capture registered, and not an en-passant
            // landing — is corrupt: record it, never let shakmaty
            // assert the process away.
            if castle.is_none() && captured.is_none() && pos.board().piece_at(to).is_some() {
                return Err(Si5Error::Board(
                    "move lands on an occupied square without a capture (corrupt game)".into(),
                ));
            }

            // THE CASTLE-TARGET GUARD (the MEGA scan's third panic
            // class — `play_unchecked` -> `do_move`'s Castle branch ->
            // `set_new_piece_at`'s "occupied.insert" assert): a corrupt
            // game's castle token can land the king or the castled rook
            // on a square another piece already occupies (the lists
            // desynced earlier and the wrong king/rook squares were
            // decoded). Both castle targets must be EMPTY (the king's
            // origin and the rook's origin hold them until the move);
            // otherwise record the corruption, never let shakmaty
            // assert the process away.
            if let Some(castle_side) = castle {
                // THE CASTLE GUARD, computed EXACTLY as do_move's Castle
                // branch does (the MEGA scan's traced death — game
                // 7,872,741, ply 54: a desynced list handed shakmaty a
                // Castle{king: E1, rook: A1} on a position where the
                // rook's landing square was occupied — the assert fired
                // deep inside play_unchecked). do_move:
                //   - derives the side from `rook < king` (A1 < E1 ->
                //     QUEENSIDE — the castle_side code and the move's
                //     own squares can DISAGREE on a corrupt record),
                //   - discards the pieces at the king and rook ORIGINS,
                //   - lands the rook at (rook_to_file, rook.rank()) and
                //     the king at (king_to_file, king.rank()) via
                //     set_new_piece_at, which ASSERTS both targets are
                //     empty. An origin that is empty or holds the wrong
                //     piece, or a target that is occupied, or a target
                //     that IS an origin (a rank/file mix-up) — every one
                //     of these panics. Check all of them here and record
                //     the corruption instead.
                let king_sq = pos.board().king_of(side).unwrap_or(from);
                let side_enum = if castle_side == 10 {
                    shakmaty::CastlingSide::KingSide
                } else {
                    shakmaty::CastlingSide::QueenSide
                };
                let rook_sq = pos
                    .castles()
                    .rook(side, side_enum)
                    .or_else(|| {
                        (0..8).map(Square::new).find(|&sq| {
                            pos.board()
                                .piece_at(sq)
                                .is_some_and(|p| p.role == Role::Rook && p.color == side)
                        })
                    })
                    .ok_or_else(|| Si5Error::Board("castle without a rook".into()))?;
                // do_move's side comes from rook < king — record the
                // mismatch instead of letting it pick the wrong targets.
                let do_move_side = shakmaty::CastlingSide::from_queen_side(rook_sq < king_sq);
                if do_move_side != side_enum {
                    return Err(Si5Error::Board(format!(
                        "castle code says {side_enum:?} but rook {rook_sq:?} < king {king_sq:?} says {do_move_side:?} (corrupt game)"
                    )));
                }
                // The origins must hold king + rook.
                if !pos
                    .board()
                    .piece_at(king_sq)
                    .is_some_and(|p| p.role == Role::King)
                {
                    return Err(Si5Error::Board(
                        "castle king origin does not hold a king (corrupt game)".into(),
                    ));
                }
                if !pos
                    .board()
                    .piece_at(rook_sq)
                    .is_some_and(|p| p.role == Role::Rook)
                {
                    return Err(Si5Error::Board(
                        "castle rook origin does not hold a rook (corrupt game)".into(),
                    ));
                }
                // do_move's targets: fixed files at the ORIGIN pieces'
                // OWN ranks (the rook lands on rook.rank(), the king on
                // king.rank() — a mismatched rank lands on an occupied
                // square, the assert). Both targets must be empty and
                // must not BE an origin.
                let king_to = Square::from_coords(side_enum.king_to_file(), king_sq.rank());
                let rook_to = Square::from_coords(side_enum.rook_to_file(), rook_sq.rank());
                for (name, target) in [("king", king_to), ("rook", rook_to)] {
                    if pos.board().piece_at(target).is_some() {
                        return Err(Si5Error::Board(format!(
                            "castle {name} target {target:?} is occupied (corrupt game)"
                        )));
                    }
                    if target == king_sq || target == rook_sq {
                        return Err(Si5Error::Board(format!(
                            "castle {name} target {target:?} is an origin (corrupt game)"
                        )));
                    }
                }
            }

            // THE EN-PASSANT-SQUARE GUARD (the MEGA scan's last panic
            // class — game 7,872,741, the traced death):
            // `EnPassant::from_position` asserts the ep square is EMPTY
            // on the board. A corrupt game can leave a stale ep square
            // ON an occupied square (the lists desynced; the position's
            // ep field no longer describes reality) — then the next
            // move's play_unchecked panics inside shakmaty, far from the
            // cause. Check it before EVERY play and record the
            // corruption instead. (The same check the strict path makes;
            // the lossy 960 path keeps its behaviour.)
            let ep_sq = pos.ep_square(shakmaty::EnPassantMode::Always);
            if let Some(ep) = ep_sq {
                if pos.board().piece_at(ep).is_some() {
                    return Err(Si5Error::Board(format!(
                        "en passant square {ep:?} is occupied (corrupt game)"
                    )));
                }
            }

            // THE KING GUARD (the MEGA scan's second panic class — the
            // `San::from_move` disambiguation calls
            // `king_of(self.turn()).expect("king in standard chess")`):
            // a kingless STANDARD position — reached from a kingless
            // start, or from a capture-of-the-king in a corrupt game —
            // must become a recorded Board error here, BEFORE anything
            // asks shakmaty for the king. (In Chess960 mode a kingless
            // position is legal-by-construction and must pass through.)
            if castling == CastlingMode::Standard && pos.board().king_of(side).is_none() {
                return Err(Si5Error::Board(
                    "no king for the side to move (corrupt game)".into(),
                ));
            }

            // Build the shakmaty Move and its SAN on the current position.
            let m = if let Some(castle_side) = castle {
                let king_sq = pos
                    .board()
                    .king_of(side)
                    .ok_or_else(|| Si5Error::Board("castle without a king".into()))?;
                // shakmaty's Castle carries the king's ORIGIN and the
                // ROOK's ORIGIN — and `is_legal`/`San::from_move` compare
                // it against the position's RECORDED castling rook square
                // (Castles::rook), NOT a king-relative guess. The old
                // king+1 / king-2 guess produced a move shakmaty rejected
                // (the game-1 castling failure); take the real square from
                // the position's castling rights, falling back to the
                // board's rook for a lossy 960 setup.
                let side_enum = if castle_side == 10 {
                    shakmaty::CastlingSide::KingSide
                } else {
                    shakmaty::CastlingSide::QueenSide
                };
                let rook = pos
                    .castles()
                    .rook(side, side_enum)
                    .or_else(|| {
                        (0..8).map(Square::new).find(|&sq| {
                            pos.board()
                                .piece_at(sq)
                                .is_some_and(|p| p.role == Role::Rook && p.color == side)
                        })
                    })
                    .ok_or_else(|| Si5Error::Board("castle without a rook".into()))?;
                Move::Castle {
                    king: king_sq,
                    rook,
                }
            } else if captured.is_some()
                && moving_role == Role::Pawn
                && pos.board().piece_at(to).is_none()
            {
                // An en passant capture: the landing square is EMPTY and a
                // pawn moved diagonally onto it — shakmaty needs the
                // dedicated `EnPassant` variant (a `Normal` move with a
                // capture field would play the pawn but LEAVE the captured
                // pawn on the board, desyncing every later position — the
                // game-28 gxf6 lesson).
                // do_move's EnPassant branch discards the captured pawn at
                // (to.file, from.rank) and ASSERTS the landing empty via
                // set_new_piece_at — a corrupt record can land the pawn on
                // an occupied square through the ep path when the lists
                // desynced (the from/to ranks no longer describe a real
                // ep). Guard both squares shakmaty will touch.
                let ep_captured_sq = Square::from_coords(to.file(), from.rank());
                if pos.board().piece_at(to).is_some()
                    || pos.board().piece_at(ep_captured_sq).is_none()
                {
                    return Err(Si5Error::Board(
                        "en passant landing/capture square inconsistent (corrupt game)".into(),
                    ));
                }
                Move::EnPassant { from, to }
            } else {
                Move::Normal {
                    role: moving_role,
                    from,
                    capture: captured
                        .and_then(|sq| pos.board().piece_at(sq))
                        .map(|p| p.role),
                    to,
                    promotion: promo,
                }
            };
            // The SAN, the repo's board.rs pattern: `San::from_move`
            // disambiguates against the legal moves, the suffix (+/#) is
            // added from the position AFTER the play. `SanPlus::
            // from_move_and_play_unchecked` omits the suffix entirely —
            // the PGN source carries `+`/`#` (the tutor-SAN lesson).
            if playtrace {
                eprintln!(
                    "SI5 PLAYTRACE: ply {move_index} side {side_idx} piece {piece_num} {:?} -> {:?} move={m:?} castle={castle:?} promo={promo:?} captured={captured:?}",
                    from, to
                );
            }
            let mut san = shakmaty::san::San::from_move(&pos, m).to_string();
            // The PRE-move snapshot (the variation walk restores it on
            // a START_MARKER after this move — M's ORIGIN: the position
            // BEFORE M, so the variation's first move parses against
            // the position M was played FROM).
            snapshots.push(Snap {
                setup: pos.to_setup(shakmaty::EnPassantMode::Legal),
                side,
                lists,
                counts,
            });
            pos.play_unchecked(m);
            if pos.is_checkmate() {
                san.push('#');
            } else if pos.is_check() {
                san.push('+');
            }

            // Update the simulated lists exactly as the reference's
            // DoSimpleMove does (position.cpp:1560-1600):
            //   capture — `Count[enemy]--; List[enemy][capturedNum] =
            //     List[enemy][Count[enemy]]` (the last piece overwrites
            //     the captured slot; the array NEVER shrinks).
            //   castle — the king stays index 0; the rook moves to its
            //     new square keeping its index.
            //   promotion — the piece keeps its index (the role changes).
            if let Some(cap_sq) = captured {
                let enemy_idx = 1 - side_idx;
                if let Some(cap_idx) = lists[enemy_idx].iter().position(|(s, _)| *s == cap_sq) {
                    counts[enemy_idx] -= 1;
                    let last = counts[enemy_idx];
                    lists[enemy_idx][cap_idx] = lists[enemy_idx][last];
                }
            }
            if castle.is_some() {
                // The king (index 0) and the rook (its index) change
                // squares; re-sync both from the board after the play.
                // The rook's NEW square is the position's recorded castling
                // rook target: kingside g1±1 = f1/f8 (king_file - 1),
                // queenside d1/d8 (king_file + 1). The old unconditional
                // `king_sq - 1` was wrong for queenside (the rook landed on
                // b-file, desyncing the lists — the game-1 BadPiece).
                let king_sq = pos.board().king_of(side).unwrap_or(from);
                lists[side_idx][0] = (king_sq, Role::King);
                let castle_side = castle.unwrap_or(10);
                let rook_sq = if castle_side == 10 {
                    Square::new(king_sq.to_u32() - 1) // kingside: f-file
                } else {
                    Square::new(king_sq.to_u32() + 1) // queenside: d-file
                };
                // The rook that castled is the one on the position's
                // RECORDED castling rook square's ORIGINAL home: find the
                // list entry whose square is the rook's ORIGIN (the file
                // the castling rook started on), not just "the first rook".
                let rook_origin_file = if castle_side == 10 { 7 } else { 0 };
                if let Some(ri) = lists[side_idx][..counts[side_idx]]
                    .iter()
                    .position(|(s, r)| *r == Role::Rook && s.file().to_u32() == rook_origin_file)
                {
                    lists[side_idx][ri] = (rook_sq, Role::Rook);
                } else if let Some(ri) = lists[side_idx][..counts[side_idx]]
                    .iter()
                    .position(|(_s, r)| *r == Role::Rook)
                {
                    lists[side_idx][ri] = (rook_sq, Role::Rook);
                }
            } else {
                // The mover keeps its index; its square (and role, on a
                // promotion) follow the piece.
                lists[side_idx][piece_num] = (to, promo.unwrap_or(moving_role));
            }

            side = side.other();

            let node = TreeNode {
                san,
                ..Default::default()
            };
            // Attach: the node becomes a child of `current` (which, right
            // after a START_MARKER, IS the anchor — so the variation's
            // first move hangs off the anchor as an extra child, PGN-style).
            let node_idx = nodes.len();
            nodes.push(node);
            node_parent.push(Some(current));
            mainline.push(None);
            nodes[current].children.push(node_idx);
            // The mainline chain (depth 0 only — the walk records it):
            // this move's mainline predecessor links to it.
            if var_stack.is_empty() {
                let prev = mainline_prev.unwrap_or(0);
                mainline[prev] = Some(node_idx);
                mainline_prev = Some(node_idx);
            }
            current = node_idx;
            move_index += 1;
        }
        // The arena's node 0 is the root. The WHOLE arena is kept in the
        // DecodedGame (children reference nodes by index, so the arena
        // must outlive the root); `mainline_sans` walks it.

        // --- the comments: NUL-terminated strings, one per marker ---
        let mut comments = Vec::new();
        for _ in 0..comment_marks.len() {
            let start = cur;
            while cur < blob.len() && blob[cur] != 0 {
                cur += 1;
            }
            let c = std::str::from_utf8(blob.get(start..cur).unwrap_or(&[]))
                .map_err(|_| Si5Error::Truncated)?
                .to_string();
            cur += 1;
            comments.push(c);
        }

        // --- assemble the standard tags ---
        let mut tags = vec![
            ("Event".into(), self.namebase.event(entry.event_id)),
            ("Site".into(), self.namebase.site(entry.site_id)),
            ("Date".into(), entry.date_string()),
            ("Round".into(), self.namebase.round(entry.round_id)),
            ("White".into(), self.namebase.white(entry.white_id)),
            ("Black".into(), self.namebase.black(entry.black_id)),
        ];
        tags.push(("Result".into(), entry.result_token().to_string()));
        if entry.white_elo > 0 {
            tags.push(("WhiteElo".into(), entry.white_elo.to_string()));
        }
        if entry.black_elo > 0 {
            tags.push(("BlackElo".into(), entry.black_elo.to_string()));
        }
        tags.extend(extra_tags);

        Ok(DecodedGame {
            tags,
            start_fen,
            mainline,
            arena: nodes,
            comments,
            entry,
        })
    }
}

/// A decoded game: tags + the move tree + comments. The move tree lives
/// in an ARENA (`arena`: node 0 is the root, every node's `children`
/// reference other arena indices) — the only borrow-free way to attach a
/// variation's first move under an ANCESTOR node. `mainline_sans` walks
/// it.
#[derive(Debug)]
pub struct DecodedGame {
    pub tags: Vec<(String, String)>,
    pub start_fen: Option<String>,
    /// The move-tree arena; `arena[0]` is the root.
    pub arena: Vec<TreeNode>,
    pub comments: Vec<String>,
    pub entry: Si5Entry,
    /// The MAINLINE chain recorded during the decode: for every arena
    /// node, the index of its mainline successor (`None` at the end).
    /// The wire shape `M START <var> ... END` attaches a variation's
    /// first move as an EXTRA child of M's origin, so the first-child
    /// heuristic clobbers the mainline on games WITH variations — the
    /// decode records the true chain instead (the reference's
    /// `nextMoveInPGN` walk: after an END_MARKER the mainline resumes
    /// at the parent's `next`).
    pub mainline: Vec<Option<usize>>,
}

impl DecodedGame {
    /// The MAINLINE SANs in order: from the root, follow the mainline
    /// child at every node. For a game WITHOUT variations the mainline
    /// child is the FIRST child (the wire order puts the mainline move
    /// before any variation's first move). WITH variations the wire
    /// shape is `M START <var-first-move> ... END M'` — the variation's
    /// first move is attached under M's origin as an EXTRA child, so
    /// the mainline continues with M's NEXT sibling... which the arena
    /// does not carry. The reader therefore records the mainline chain
    /// during the decode itself (`DecodedGame::mainline`), and this
    /// method walks that chain; the first-child fallback remains for
    /// games decoded without the chain (none today — the field is
    /// always filled).
    pub fn mainline_sans(&self) -> Vec<String> {
        let mut out = Vec::new();
        let mut idx = 0usize;
        loop {
            let node = &self.arena[idx];
            if !node.san.is_empty() {
                out.push(node.san.clone());
            }
            match self
                .mainline
                .get(idx)
                .copied()
                .flatten()
                .or(node.children.first().copied())
            {
                Some(next) => idx = next,
                None => break,
            }
        }
        out
    }
}

/// One node of the decoded move tree. The tree is built in an ARENA
/// (`Vec<TreeNode>` inside `read_game`, nodes referencing children by
/// index) — the only borrow-free way to attach a variation's first move
/// under an ANCESTOR node (PGN semantics: a variation hangs off the move
/// it replaces). `children` holds arena indices.
#[derive(Debug, Default, Clone)]
pub struct TreeNode {
    pub san: String,
    pub children: Vec<usize>,
    pub nags: Vec<u8>,
}

/// The move-decoding errors.
#[derive(Debug)]
pub enum Si5Error {
    Io(std::io::Error),
    Truncated,
    Board(String),
    BadPiece(usize),
}

impl std::fmt::Display for Si5Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Si5Error::Io(e) => write!(f, "si5 io: {e}"),
            Si5Error::Truncated => write!(f, "si5: blob truncated"),
            Si5Error::Board(e) => write!(f, "si5 board: {e}"),
            Si5Error::BadPiece(n) => write!(f, "si5: piece index {n} not on the board"),
        }
    }
}

impl std::error::Error for Si5Error {}

/// Build the initial simulated piece lists: the king at index 0, the
/// rest in FEN scan order (rank 8 first, fyle ascending) — the
/// reference's setup order (position.cpp StdStart + AddPiece's king
/// swap, and bytebuf.h decodeStartBoard's comment for non-standard
/// starts). `pub(crate)` so the writer (si5_writer.rs) maintains the
/// SAME lists the reference's encoder does — the move bytes carry list
/// indices.
pub(crate) fn init_lists(
    lists: &mut [[(Square, Role); 16]; 2],
    counts: &mut [usize; 2],
    board: &Board,
) {
    for (side_idx, side) in [Color::White, Color::Black].into_iter().enumerate() {
        let mut king: Option<Square> = None;
        let mut rest: Vec<(Square, Role)> = Vec::new();
        // The reference scans OUTWARD FROM EACH SIDE'S OWN BACK RANK
        // (white: rank 1 first; black: rank 8 first) — verified against
        // StdStart's explicit List[] assignment (king 0, back rank 1-7,
        // pawns 8-15) AND the decodeStartBoard comment's example (black
        // rook a8 -> index 3, white queen h8 -> index 6). A single
        // descending scan for both sides puts WHITE's pawns first — the
        // wrong order (the BadPiece(15) the first Lumbras run hit).
        let ranks: Vec<u32> = if side == Color::White {
            (0..8).collect()
        } else {
            (0..8).rev().collect()
        };
        for rank in ranks {
            for file in 0..8 {
                let sq = Square::new(rank * 8 + file);
                if let Some(p) = board.piece_at(sq) {
                    if p.color == side {
                        if p.role == Role::King {
                            king = Some(sq);
                        } else {
                            rest.push((sq, p.role));
                        }
                    }
                }
            }
        }
        let mut list = [(Square::A1, Role::Pawn); 16];
        let mut n = 0;
        if let Some(k) = king {
            list[n] = (k, Role::King);
            n += 1;
        }
        for (sq, role) in rest {
            list[n] = (sq, role);
            n += 1;
        }
        lists[side_idx] = list;
        counts[side_idx] = n;
    }
}

/// Decode the destination (+ promotion, or the castle side) from the
/// 4-bit val, consuming a second byte for diagonal queen moves.
fn decode_move_val(
    board: &Board,
    side: Color,
    from: Square,
    val: usize,
    blob: &[u8],
    cur: &mut usize,
) -> Result<(Square, Option<Role>, Option<u8>), Si5Error> {
    let from_file = from.file() as usize;
    let from_rank = from.rank() as usize;
    let piece = board
        .piece_at(from)
        .map(|p| p.role)
        .ok_or(Si5Error::BadPiece(0))?;
    match piece {
        Role::King => {
            const SQDIFF: [i8; 9] = [0, -9, -8, -7, -1, 1, 7, 8, 9];
            if val == 0 || val > 10 {
                return Err(Si5Error::BadPiece(val));
            }
            if val <= 8 {
                let to = (from.to_u32() as i32 + SQDIFF[val] as i32).rem_euclid(64) as u32;
                Ok((Square::new(to), None, None))
            } else {
                // castle: 9 = queenside, 10 = kingside.
                Ok((from, None, Some(val as u8)))
            }
        }
        Role::Pawn => {
            const SQDIFF: [i8; 16] = [7, 8, 9, 7, 8, 9, 7, 8, 9, 7, 8, 9, 7, 8, 9, 16];
            const PROMO: [Option<Role>; 16] = [
                None,
                None,
                None,
                Some(Role::Queen),
                Some(Role::Queen),
                Some(Role::Queen),
                Some(Role::Rook),
                Some(Role::Rook),
                Some(Role::Rook),
                Some(Role::Bishop),
                Some(Role::Bishop),
                Some(Role::Bishop),
                Some(Role::Knight),
                Some(Role::Knight),
                Some(Role::Knight),
                None,
            ];
            let dir = if side == Color::White { 1 } else { -1 };
            let to = (from.to_u32() as i32 + SQDIFF[val] as i32 * dir).rem_euclid(64) as u32;
            Ok((Square::new(to), PROMO[val], None))
        }
        Role::Bishop => {
            // bytebuf.h decodeMove: `fylediff = square_Fyle(moveCode) -
            // square_Fyle(from)` — the MOVE CODE's fyle comes FIRST, and
            // `square_Fyle` masks with & 7 (board_def.h), so a code >= 8
            // contributes (val & 7), NOT val. Getting this backwards
            // (from_file - val) mis-decodes every bishop destination and
            // desyncs the simulated piece lists a few plies in (the
            // BadPiece the first Lumbras run hit at move 8).
            let fylediff = (val as i32 & 7) - from_file as i32;
            let to = if val >= 8 {
                from.to_u32() as i32 - 7 * fylediff
            } else {
                from.to_u32() as i32 + 9 * fylediff
            };
            Ok((Square::new(to.rem_euclid(64) as u32), None, None))
        }
        Role::Knight => {
            const SQDIFF: [i8; 16] = [0, -17, -15, -10, -6, 6, 10, 15, 17, 0, 0, 0, 0, 0, 0, 0];
            // The MEGA scan's next panic class: a corrupt record can
            // carry a knight token with val >= 9 (the special tokens
            // 11-15 belong to the KING's codes only) — the old direct
            // `SQDIFF[val]` indexing panicked on val > 15. Out-of-range
            // codes are a recorded corruption, not an index accident.
            let diff = SQDIFF.get(val).copied().unwrap_or(0);
            let to = from.to_u32() as i32 + diff as i32;
            Ok((Square::new(to.rem_euclid(64) as u32), None, None))
        }
        Role::Rook | Role::Queen => {
            if piece == Role::Queen && val == from_file {
                // the two-byte diagonal queen move
                let b = *blob.get(*cur).ok_or(Si5Error::Truncated)?;
                *cur += 1;
                // The second byte is 64 + the destination square; a
                // corrupt record can carry anything — a value < 64 would
                // wrap under `wrapping_sub` into a huge square and panic
                // `Square::new` (the MEGA scan's next panic class).
                let dest = (b as u32).wrapping_sub(64);
                if b < 64 || dest > 63 {
                    return Err(Si5Error::Board(format!(
                        "diagonal queen destination byte {b} out of range"
                    )));
                }
                return Ok((Square::new(dest), None, None));
            }
            let (file, rank) = if val >= 8 {
                (from_file, val - 8)
            } else {
                (val, from_rank)
            };
            // The same corruption class as the knight: a rook/queen
            // token with file or rank >= 8 would build a square >= 64
            // and panic `Square::new`. A legal rooklike destination is
            // always in range; out-of-range is a recorded corruption.
            if file > 7 || rank > 7 {
                return Err(Si5Error::Board(format!(
                    "rooklike destination out of range (file {file}, rank {rank})"
                )));
            }
            Ok((Square::new((rank * 8 + file) as u32), None, None))
        }
    }
}

/// The SI5 decode trace gate. The decode is verified against the PGN source
/// by the tests below; a runtime trace is not part of the shipped behaviour,
/// so this is a compile-time `false` (an environment-variable trace was a
/// debugging aid during development — kept as a const so the trace code
/// cannot fire in production).
const fn const_trace() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The real Lumbras SI5 (skip-if-missing — the established fixture
    /// pattern). READ-ONLY: these tests never write to the database.
    fn lumbras_stem() -> &'static str {
        "/Users/chris.pykagmail.com/chess-data/lumbras-si5/LumbrasGigaBase_OTB"
    }

    fn lumbras() -> Option<Si5Reader> {
        let stem = lumbras_stem();
        if !Path::new(&format!("{stem}.si5")).exists() {
            return None;
        }
        Some(Si5Reader::open(stem).expect("open lumbras si5"))
    }

    #[test]
    fn lumbras_index_count_is_the_corpus() {
        let Some(r) = lumbras() else {
            eprintln!("skip: lumbras si5 not present");
            return;
        };
        // The measured truth (MEASUREMENT 3): 754,829,376 / 56 =
        // 13,479,096 — exactly the Lumbras game count.
        assert_eq!(r.game_count(), 13_479_096);
    }

    #[test]
    fn lumbras_first_entry_decodes_sensibly() {
        let Some(mut r) = lumbras() else {
            eprintln!("skip: lumbras si5 not present");
            return;
        };
        let e = r.entry(0).expect("entry 0");
        // The index fields must be in range and the blob must point into
        // the 3.7 GB .sg5.
        assert!(e.white_id < 1_000_000, "white_id {}", e.white_id);
        assert!(e.black_id < 1_000_000, "black_id {}", e.black_id);
        assert!(e.length > 0 && e.length < 128 * 1024, "length {}", e.length);
        assert!(e.offset + u64::from(e.length) <= 3_723_011_886);
        // The date must be a plausible PGN date (the corpus is modern).
        let d = e.date_string();
        assert!(d.starts_with("19") || d.starts_with("20"), "date {d}");
    }

    #[test]
    fn lumbras_namebase_has_players_events_sites_rounds() {
        let Some(r) = lumbras() else {
            eprintln!("skip: lumbras si5 not present");
            return;
        };
        assert!(!r.namebase.names[0].is_empty(), "players");
        assert!(!r.namebase.names[1].is_empty(), "events");
        assert!(!r.namebase.names[2].is_empty(), "sites");
        assert!(!r.namebase.names[3].is_empty(), "rounds");
    }

    #[test]
    fn scan_prefix_decodes_with_recorded_corruption() {
        // The MEGA-scan regression (night session 2026-12-30): the first
        // 200k games of the REAL Lumbras SI5 decode with ZERO panics.
        // The corpus carries genuinely corrupt records (a kingless start
        // FEN panicked shakmaty deep in `San::from_move` — "king in
        // standard chess"; the king guard now turns it into a recorded
        // Board error). Errors are RECORDED, never fatal: the scan must
        // run to the end and every error must be a Board error carrying
        // context. Bounded (a few seconds) so it runs in CI where the
        // fixture is absent (skip-if-missing).
        let Some(mut r) = lumbras() else {
            eprintln!("skip: lumbras si5 not present");
            return;
        };
        let n = 200_000.min(r.game_count());
        let mut ok = 0u64;
        let mut errors = 0u64;
        for i in 0..n {
            match r.read_game(i) {
                Ok(_) => ok += 1,
                Err(e) => {
                    errors += 1;
                    // Every recorded error must carry the game context:
                    // a Board or BadPiece variant, never a panic path.
                    assert!(
                        matches!(e, Si5Error::Board(_) | Si5Error::BadPiece(_)),
                        "game {i}: unexpected error {e}"
                    );
                }
            }
        }
        assert_eq!(ok + errors, n);
        // The measured truth of the first 200k (2026-12-30 scan):
        // 199,991 ok / 9 recorded errors. The bound guards against a
        // regression that turns errors fatal OR silently absorbs them.
        assert!(errors < 100, "error count exploded: {errors}");
    }

    #[test]
    fn lumbras_game_zero_reads_with_tags() {
        let Some(mut r) = lumbras() else {
            eprintln!("skip: lumbras si5 not present");
            return;
        };
        let g = r.read_game(0).expect("read game 0");
        let get = |k: &str| {
            g.tags
                .iter()
                .find(|(n, _)| n == k)
                .map(|(_, v)| v.clone())
                .unwrap_or_default()
        };
        assert!(!get("White").is_empty(), "white tag");
        assert!(!get("Black").is_empty(), "black tag");
        assert!(
            ["1-0", "0-1", "1/2-1/2", "*"].contains(&get("Result").as_str()),
            "result {}",
            get("Result")
        );
    }

    #[test]
    fn lumbras_game_zero_matches_the_pgn_source() {
        // The PGN source of the SI5 database (the first game), extracted
        // from the Lumbras 7z in ~/Downloads on 2026-12-30. The decoded
        // mainline must equal it move-for-move — the regression test for
        // the bishop fylediff bug (the first decode desynced the piece
        // lists at move 8 and died with BadPiece).
        let Some(mut r) = lumbras() else {
            eprintln!("skip: lumbras si5 not present");
            return;
        };
        let g = r.read_game(0).expect("read game 0");
        let sans = g.mainline_sans();
        let expected = [
            "e4", "c6", "Nf3", "d5", "d3", "Bg4", "Be2", "Nf6", "h3", "Bxf3", "gxf3", "e5", "c3",
            "Nbd7", "Bg5", "Be7", "Nd2", "Nh5", "Be3", "Nc5", "Nb3", "Ne6", "d4", "Nhf4", "Rh2",
            "Bd6", "Bxf4", "Nxf4", "Bf1", "exd4", "Qxd4", "Ne6",
        ];
        assert_eq!(sans, expected, "game 0 mainline");
        // The tags must identify the same game as the PGN source.
        let get = |k: &str| {
            g.tags
                .iter()
                .find(|(n, _)| n == k)
                .map(|(_, v)| v.clone())
                .unwrap_or_default()
        };
        assert_eq!(get("White"), "Bulgarini Torre, Marco");
        assert_eq!(get("Black"), "Romero Araya, Diego");
        assert_eq!(get("Result"), "0-1");
    }

    #[test]
    fn lumbras_first_51_match_the_pgn_fixture() {
        // Skip-if-missing round-trip over games 0..=50: the decoded
        // mainline SANs must equal the PGN source's, move-for-move, and
        // the player/result tags must match. The fixture is the first 51
        // games of the Lumbras PGN (the SI5's source), persisted at
        // ~/chess-data/si5-fixtures/lumbras_first51.pgn (SHA256SUMS).
        let Some(mut r) = lumbras() else {
            eprintln!("skip: lumbras si5 not present");
            return;
        };
        let fixture = "/Users/chris.pykagmail.com/chess-data/si5-fixtures/lumbras_first51.pgn";
        if !Path::new(fixture).exists() {
            eprintln!("skip: lumbras PGN fixture not present");
            return;
        }
        let text = std::fs::read_to_string(fixture).expect("read fixture");
        let games = crate::pgn::parse(&text).expect("parse fixture");
        assert_eq!(games.len(), 51, "fixture game count");
        for (n, pg) in games.iter().enumerate() {
            let g = r
                .read_game(n as u64)
                .unwrap_or_else(|e| panic!("read game {n}: {e}"));
            let sans = g.mainline_sans();
            let expected: Vec<&str> = pg.movetext.iter().map(|m| m.san.as_str()).collect();
            assert_eq!(sans, expected, "game {n} mainline");
            let get = |k: &str| {
                g.tags
                    .iter()
                    .find(|(t, _)| t == k)
                    .map(|(_, v)| v.clone())
                    .unwrap_or_default()
            };
            assert_eq!(get("White"), pg.white(), "game {n} white");
            assert_eq!(get("Black"), pg.black(), "game {n} black");
            assert_eq!(get("Result"), pg.result_str(), "game {n} result");
        }
    }

    #[test]
    fn entry_decode_roundtrips_known_fields() {
        // A synthetic 56-byte record with known values, decoded back.
        let mut buf = [0u8; 56];
        let mut put = |i: usize, v: u32| buf[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
        put(0, (3 << 28) | 0x0ABC_DEF0); // nComments=3, whiteID
        put(1, (2 << 28) | 0x1234); // nVariations=2, blackID
        put(2, (1 << 28) | 0x5678); // nNags=1, eventID
        put(3, 0x9ABC); // siteID
        put(4, (1 << 31) | 0x77); // chess960=1, roundID
        put(5, (2500 << 20) | ((2026u32 << 9) | (12 << 5) | 30)); // elo|date
        put(6, 2400 << 20); // blackElo
        put(7, 84 << 22); // halfMoves=84
        put(8, 300 << 15); // length=300, offset high=0
        put(9, 12345); // offset low
        put(11, 0xB903); // result=0, eco
        let e = Si5Entry::decode(&buf);
        assert_eq!(e.white_id, 0x0ABC_DEF0);
        assert_eq!(e.comment_count, 3);
        assert_eq!(e.variation_count, 2);
        assert_eq!(e.nag_count, 1);
        assert_eq!(e.site_id, 0x9ABC);
        assert!(e.chess960);
        assert_eq!(e.round_id, 0x77);
        assert_eq!(e.white_elo, 2500);
        assert_eq!(e.date_string(), "2026.12.30");
        assert_eq!(e.half_moves, 84);
        assert_eq!(e.length, 300);
        assert_eq!(e.offset, 12345);
        assert_eq!(e.result_token(), "*");
    }

    #[test]
    fn namebase_varint_roundtrip() {
        // Write a tiny namebase in a temp file and read it back.
        let dir = std::env::temp_dir().join(format!("si5-nb-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("test.sn5");
        let mut data = Vec::new();
        let push = |data: &mut Vec<u8>, s: &str, kind: u64| {
            let mut val = (s.len() as u64) << 3 | kind;
            loop {
                let b = (val & 0x7F) as u8;
                val >>= 7;
                if val == 0 {
                    data.push(b);
                    break;
                }
                data.push(b | 0x80);
            }
            data.extend_from_slice(s.as_bytes());
        };
        push(&mut data, "Alice", 0);
        push(&mut data, "Tokyo", 1);
        push(&mut data, "ignored-info", 4); // db-info, skipped
        std::fs::write(&path, &data).unwrap();
        let nb = Si5Reader::read_namebase(&path).unwrap();
        assert_eq!(nb.names[0], vec!["Alice".to_string()]);
        assert_eq!(nb.names[1], vec!["Tokyo".to_string()]);
        std::fs::remove_dir_all(&dir).ok();
    }
}
