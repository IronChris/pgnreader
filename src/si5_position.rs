//! The SI5 position search (Phase 3c) — the replay engine: find the games
//! whose MAINLINE passes through a queried position.
//!
//! SI5 has NO position index (the SCID model — Scid replays on demand), so
//! position search IS replay: decode a game, replay its mainline with
//! shakmaty, and compare every position against the query. The 3c sign-off
//! (2026-12-31, "all six leaning") fixed the shape:
//!
//! - **MAINLINE-ONLY for v1** (the corpus is 99.6% variation-free — only
//!   54,189 of 13.5M games carry any variation; variations are a recorded
//!   v2).
//! - **The hpSig pre-filter FIRST, then matsig** (the 3b Part 2 sign-off,
//!   2026-12-31 "go on with part two then" — the reference's
//!   `hpSig_PossibleMatch`, matsig.cpp:97: the query's home-pawn signature
//!   must be reachable from the game's recorded home-pawn change list — a
//!   pure index-record check, no blob read, and the STRONG filter; the
//!   3b decision 5's order hpSig -> matsig -> replay, each counted
//!   separately). The prerequisite the 3c design recorded is SATISFIED: the
//!   MEGA store's `homePawnData` was fixed in place by `--patch-hpsig`
//!   (3b Part 1, `b996295`), and a fresh post-`99de4c2` import is correct
//!   by construction. The defensive malformed-field rule: a malformed
//!   derived field is treated as a POSSIBLE match, NEVER a wrong rejection.
//! - **The Build-2 position normalization** (library.rs `normalize_position_
//!   fen`): a position's identity is its FEN's FIRST FOUR FIELDS —
//!   placement, side to move, castling, en-passant target. The halfmove/
//!   fullmove counters are EXCLUDED (the same position reached by different
//!   move orders is one position). The stored hashes are identical to what
//!   the SQLite library's position search computes, so the two backends
//!   answer the same query the same way.
//!
//! This module is a CONSUMER of the proven reader ([`crate::si5::Si5Reader`])
//! — it changes NOTHING in the reader/writer encoding. The SI5 triple is
//! READ-ONLY; library.db and board.rs are untouched.
//!
//! # The measured cost (docs/phase3c-position-search.md)
//!
//! - Full-corpus scan: ~42,000 games/s (decode + replay + compare) ->
//!   ~5.4 min at 13.5M games, ONE query, every query.
//! - Filtered subset (the 3a filters / the namebase): seconds (a 100k-game
//!   subset replays in ~10 s).
//! - The matsig pre-filter pass: ~0.07 s over the whole index (free).

use shakmaty::{fen::Fen, CastlingMode, Chess, FromSetup, Position};

use crate::si5::{DecodedGame, Si5Reader};
use crate::si5_writer::{hp_sig, mat_sig_from_board};

/// The index record's flag bits (indexentry.h IDX_FLAG_*; the writer's
/// si5_writer.rs:106 mirrors them).
const IDX_FLAG_START: u32 = 1 << 0; // the game has its own start position
const IDX_FLAG_PROMO: u32 = 1 << 1; // the game contains promotion(s)
const IDX_FLAG_UPROMO: u32 = 1 << 2; // ... underpromotions

/// The standard-start home-pawn signature (position.cpp HPSIG_StdStart):
/// all 16 home pawns present (GetHPSig's polarity — a pawn ON its home
/// square SETS its bit).
const HPSIG_STD_START: u16 = 0xFFFF;

/// One position-search hit: a game whose mainline reached the queried
/// position, and the ply (1-based; ply 1 = after the first move) it got
/// there at. The EARLIEST ply wins (a game reaching the position twice is
/// one hit — the Build-2 rule).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PositionHit {
    /// The game's index in the store.
    pub game: u64,
    /// The 1-based ply at which the position was first reached.
    pub ply: u32,
    /// Whether the match came via a VARIATION branch rather than the
    /// mainline (the `via_variation` flag, user-signed-off 2027-01-01).
    /// The SIDECAR path cannot fill it (the sidecar stores no line info):
    /// a `false` there means "unknown", NOT "mainline" — the display must
    /// not overclaim (recorded in the scope).
    pub via_variation: bool,
}

/// The query: a position FEN + the pre-filters' derived signatures.
/// Built once per query ([`PositionQuery::new`]); the replay compares every
/// mainline position against it.
#[derive(Debug, Clone)]
pub struct PositionQuery {
    /// The normalized position key (the FEN's first four fields).
    key: String,
    /// The query's material signature (the matsig pre-filter's target).
    matsig: u32,
    /// The query's home-pawn signature (the hpSig pre-filter's target —
    /// GetHPSig's polarity: a pawn ON its home square SETS its bit).
    hpsig: u16,
}

impl PositionQuery {
    /// Build the query from a FEN. Returns None when the FEN does not parse
    /// or lacks the four identity fields (the same lenience as the SQLite
    /// library's `normalize_position_fen`).
    pub fn new(fen: &str) -> Option<Self> {
        let key = normalize_position_fen(fen)?;
        // The position itself: parse the FULL FEN (the placement + side +
        // castling + ep are the identity; the counters are ignored by the
        // key but the board needs them to compute the signatures).
        let f: Fen = fen.parse().ok()?;
        let pos = Chess::from_setup_unchecked(f.into_setup(), CastlingMode::Standard);
        Some(Self {
            key,
            matsig: mat_sig_from_board(pos.board()),
            hpsig: hp_sig(pos.board()),
        })
    }

    /// The normalized position key (the FEN's first four fields).
    pub fn key(&self) -> &str {
        &self.key
    }

    /// The query's material signature (the matsig pre-filter's target).
    pub fn matsig(&self) -> u32 {
        self.matsig
    }

    /// The query's home-pawn signature (the hpSig pre-filter's target).
    pub fn hpsig(&self) -> u16 {
        self.hpsig
    }

    /// Whether a position matches the query (the normalized key equality —
    /// the Build-2 rule: the counters are excluded).
    fn matches(&self, pos: &Chess) -> bool {
        let fen = Fen::from_position(pos, shakmaty::EnPassantMode::Always).to_string();
        normalize_position_fen(&fen).is_some_and(|k| k == self.key)
    }
}

/// The Build-2 position normalization (library.rs `normalize_position_fen`,
/// the same rule): the FEN's first four fields — placement, side to move,
/// castling, ep target. The halfmove/fullmove counters are EXCLUDED.
/// Returns None when the FEN does not parse / lacks the identity fields.
fn normalize_position_fen(fen: &str) -> Option<String> {
    let mut fields = fen.split_whitespace();
    let placement = fields.next()?;
    let turn = fields.next()?;
    let castling = fields.next()?;
    let ep = fields.next()?;
    if turn != "w" && turn != "b" {
        return None;
    }
    Some(format!("{placement} {turn} {castling} {ep}"))
}

/// The raw index-record words (the 56 bytes) — the pre-filter reads
/// finalMatSig (word 10) + the flags (word 7) straight from the record,
/// the same way the reference does (the reader's `Si5Entry` decodes away
/// both). The store's index is read sequentially by the scan (the .si5 is
/// a fixed 56-byte-per-game file), so the raw record is one slice read.
pub struct RawIndex {
    /// The raw 56-byte record.
    pub bytes: [u8; 56],
}

impl RawIndex {
    /// The final material signature (word 10, low 24 bits).
    pub fn final_matsig(&self) -> u32 {
        let w = u32::from_le_bytes([
            self.bytes[40],
            self.bytes[41],
            self.bytes[42],
            self.bytes[43],
        ]);
        w & 0x00FF_FFFF
    }

    /// The variation count (word 1's HIGH 4 bits — the writer's
    /// `pack(variation_count, 4, black_id)`; the reader's si5.rs:137).
    /// V2's pre-filter skip reads it straight from the record (no blob):
    /// the hpSig/matsig fields are MAINLINE-derived, so a game with
    /// variations cannot be filtered on them without a wrong-rejection risk
    /// (the v2 sign-off's decision 1).
    pub fn variation_count(&self) -> u32 {
        let w = u32::from_le_bytes([self.bytes[4], self.bytes[5], self.bytes[6], self.bytes[7]]);
        w >> 28
    }

    /// The raw flags (word 7, low 22 bits — the reference's flags_ field).
    pub fn raw_flags(&self) -> u32 {
        let w = u32::from_le_bytes([
            self.bytes[28],
            self.bytes[29],
            self.bytes[30],
            self.bytes[31],
        ]);
        // halfMoves occupies the high 10 bits; the flags are the low 22.
        w & 0x003F_FFFF
    }

    /// The matsig pre-filter (the reference's `matsig_isReachable`,
    /// matsig.cpp:56 — implemented faithfully, promotion flags included):
    /// the query's ("start") material must be >= the game's ("target")
    /// FINAL material per piece — a game cannot pass through a position
    /// with MORE of a piece than it ends with. The promotion flags LOOSEN
    /// the check (the reference's exact order):
    ///
    /// - pawns first (always checked);
    /// - if the game had UNDERPROMOTIONS, return true (the piece counts
    ///   below are unreliable — a promoted piece can be any role);
    /// - else check the non-queen pieces (R/B/N);
    /// - if the game had promotions, return true (the queen counts are
    ///   unreliable);
    /// - else check the queens.
    ///
    /// The flags come from the index record's word-7 field (the writer
    /// sets them; si5_writer.rs:1384). A game with a CUSTOM start
    /// (IDX_FLAG_START) cannot be checked this way (its material path
    /// differs) — the reference skips the speedups for those; here we
    /// treat a custom-start game as ALWAYS reachable (conservative — never
    /// a wrong rejection).
    pub fn matsig_reachable(&self, query_matsig: u32) -> bool {
        let flags = self.raw_flags();
        // A custom-start game: the reference skips the speedups.
        if flags & IDX_FLAG_START != 0 {
            return true;
        }
        let final_matsig = self.final_matsig();
        let count =
            |m: u32, shift: u32, width: u32| -> u32 { (m >> shift) & ((1u32 << width) - 1) };
        if count(query_matsig, 12, 4) < count(final_matsig, 12, 4) {
            return false;
        }
        if count(query_matsig, 0, 4) < count(final_matsig, 0, 4) {
            return false;
        }
        if flags & IDX_FLAG_UPROMO != 0 {
            return true;
        }
        if count(query_matsig, 20, 2) < count(final_matsig, 20, 2) {
            return false;
        }
        if count(query_matsig, 8, 2) < count(final_matsig, 8, 2) {
            return false;
        }
        if count(query_matsig, 18, 2) < count(final_matsig, 18, 2) {
            return false;
        }
        if count(query_matsig, 16, 2) < count(final_matsig, 16, 2) {
            return false;
        }
        if count(query_matsig, 4, 2) < count(final_matsig, 4, 2) {
            return false;
        }
        if flags & IDX_FLAG_PROMO != 0 {
            return true;
        }
        if count(query_matsig, 22, 2) < count(final_matsig, 22, 2) {
            return false;
        }
        if count(query_matsig, 10, 2) < count(final_matsig, 10, 2) {
            return false;
        }
        true
    }

    /// The home-pawn count (word 11's high byte — the reference's
    /// `hpCount`, the number of HALF-BYTES in the change list; the writer's
    /// `encode_index_entry` packs `home_pawn_count << 8` there).
    pub fn home_pawn_count(&self) -> u8 {
        self.bytes[47]
    }

    /// The home-pawn change list (the 8 bytes at 48..56 — two departures
    /// per byte, the first in the HIGH nibble).
    pub fn home_pawn_data(&self) -> [u8; 8] {
        let mut d = [0u8; 8];
        d.copy_from_slice(&self.bytes[48..56]);
        d
    }

    /// The hpSig pre-filter (the reference's `hpSig_PossibleMatch`,
    /// matsig.cpp:97 — implemented faithfully): can the game's recorded
    /// home-pawn change list pass through the query's home-pawn signature?
    ///
    /// The walk: start at HPSIG_StdStart (all 16 home pawns); clear one bit
    /// per change (the departure's bit index, two per byte — the FIRST in
    /// the HIGH nibble); if the running signature EVER equals the query's,
    /// the game is a possible match. The reference's early-exit fires when
    /// the query needs a home pawn the record already cleared (pawns cannot
    /// reappear on their home rank): `(hpCurrent & hpSig) != hpSig` ->
    /// reject. A query at the standard start matches ANY game (the
    /// reference's first line).
    ///
    /// THE DEFENSIVE MALFORMED-FIELD RULE (the 3b Part 2 sign-off): a
    /// malformed derived field is treated as a POSSIBLE match, NEVER a
    /// wrong rejection — a custom start (IDX_FLAG_START) skips the check
    /// (the reference's `if (!ie->GetStartFlag())`); a count above the 16
    /// half-bytes the 8 bytes can hold is malformed (the writer caps at
    /// 16 — anything else is a store this filter was not proven on) and
    /// passes; the early-exit only fires when the query's signature is a
    /// SUBSET of the standard start (a query with a pawn OFF its home rank
    /// can never match the change-list walk — treating it as a rejection
    /// would be a wrong rejection of a game the walk cannot represent).
    pub fn hpsig_possible_match(&self, query_hpsig: u16) -> bool {
        // The custom-start skip (the reference's exact guard).
        if self.raw_flags() & IDX_FLAG_START != 0 {
            return true;
        }
        // The standard start matches any game (the reference's first line).
        if query_hpsig == HPSIG_STD_START {
            return true;
        }
        let count = self.home_pawn_count();
        // The malformed-field conservatism: the count is the number of
        // HALF-BYTES the 8 change-list bytes hold (16 max); anything else
        // is malformed for this filter — pass, never wrongly reject. (A
        // query's hpSig is always a SUBSET of HPSIG_StdStart by
        // construction — hp_sig only sets the 16 home bits — so no query
        // side guard is needed.)
        if count > 16 {
            return true;
        }
        let data = self.home_pawn_data();
        let mut hp_current = HPSIG_STD_START;
        let mut half_byte = 0u8;
        for i in 0..count {
            let change = if half_byte == 0 {
                half_byte = 1;
                data[i as usize / 2] >> 4
            } else {
                half_byte = 0;
                data[i as usize / 2] & 0x0F
            };
            hp_current &= !(1u16 << change);
            if hp_current == query_hpsig {
                return true;
            }
            // The reference's optimisation: the query needs a home pawn the
            // record already cleared — pawns cannot reappear on their home
            // rank, so the game can never match.
            if (hp_current & query_hpsig) != query_hpsig {
                return false;
            }
        }
        false
    }
}

/// Replay ONE game against the query (v2: the FULL TREE — mainline AND
/// variations; the v2 sign-off of 2026-12-31). Returns the 1-based ply of
/// the EARLIEST position match over every line of the game tree (None when
/// no line reaches it), or an Err string when the game cannot be decoded /
/// replayed (the corpus's own ~0.05% corruption — the caller skips +
/// counts, never fatal).
///
/// The replay mirrors the reader's own decode discipline: the start FEN
/// (or the standard start), the game's castling mode, the SANs replayed
/// with shakmaty. A SAN that does not parse or is illegal on a line ends
/// THAT line (v1 ended the whole game — a variation's corrupt move must
/// not kill the mainline's search; the game stays replayable through its
/// other lines).
pub fn replay_mainline(
    reader: &mut Si5Reader,
    game: u64,
    query: &PositionQuery,
) -> Result<Option<u32>, String> {
    let d = reader
        .read_game(game)
        .map_err(|e| format!("read {game}: {e}"))?;
    Ok(replay_decoded(&d, query))
}

/// [`replay_mainline`]'s flag-carrying twin: the same decode + replay,
/// returning (the 1-based ply, whether the match came via a VARIATION
/// branch). [`find_positions`] uses THIS (the hit records the flag); the
/// bare-ply [`replay_mainline`] stays for the callers that only need the
/// ply (the posindex identity test, the patch tool).
pub fn replay_mainline_hit(
    reader: &mut Si5Reader,
    game: u64,
    query: &PositionQuery,
) -> Result<Option<(u32, bool)>, String> {
    let d = reader
        .read_game(game)
        .map_err(|e| format!("read {game}: {e}"))?;
    Ok(replay_decoded_hit(&d, query))
}

/// Replay an ALREADY-DECODED game against the query (the pure core —
/// testable without a store). Same rules as [`replay_mainline`].
///
/// V2's walk: the arena is visited as a TREE — every arena node is visited
/// exactly once, carrying the PATH of nodes from the root to it (the game
/// line it belongs to). A node on the mainline chain carries the MAINLINE
/// path (its predecessors' mainline successors); an off-mainline node
/// carries its ANCESTOR's path plus itself (a variation's first move hangs
/// off an ancestor as an extra child — the wire shape). Every visited
/// position is compared; the EARLIEST ply over ALL lines wins, ties broken
/// mainline-first then arena order (the sign-off's decision 4 — deterministic).
/// A game with no variations visits exactly the v1 chain, so its result is
/// IDENTICAL to v1's, and the hit set is a SUPERSET of v1's by construction.
pub fn replay_decoded(d: &DecodedGame, query: &PositionQuery) -> Option<u32> {
    replay_decoded_hit(d, query).map(|(ply, _)| ply)
}

/// The flag-carrying core (the `via_variation` fix): the same walk as
/// [`replay_decoded`], returning (the 1-based ply, whether the match came
/// via a VARIATION branch). [`replay_decoded`] is the thin bare-ply wrapper
/// over it (the public signature is unchanged — the unit tests + the
/// posindex identity test keep compiling against it).
pub fn replay_decoded_hit(d: &DecodedGame, query: &PositionQuery) -> Option<(u32, bool)> {
    let castling = if d.entry.chess960 {
        CastlingMode::Chess960
    } else {
        CastlingMode::Standard
    };
    let start = match &d.start_fen {
        Some(fen) => {
            let f = fen.parse::<Fen>().ok()?;
            Chess::from_setup_unchecked(f.into_setup(), castling)
        }
        None => Chess::default(),
    };
    // The mainline chain (the reader records the true chain — the wire
    // shape attaches a variation's first move as an EXTRA child, so the
    // first-child heuristic clobbers the mainline on games WITH
    // variations; `DecodedGame::mainline` is the recorded chain).
    let mut chain: Vec<usize> = Vec::new();
    let mut cur = d.arena[0].children.first().copied();
    while let Some(c) = cur {
        chain.push(c);
        cur = d.mainline.get(c).copied().flatten();
    }
    // The DFS stack entries: (node, the path of nodes from the root to it
    // INCLUSIVE, the position BEFORE the node's move). Every arena node is
    // visited exactly once via its parent's child edge; the path carries the
    // line it belongs to. The MAINLINE successor is pushed FIRST at every
    // node (the tie-break: mainline wins equal-ply ties), then the
    // remaining child edges (the variations) in arena order.
    // `best`: (the earliest ply, whether that match came via a VARIATION
    // branch — the `via_variation` flag: a node is ON the mainline iff it
    // is in the recorded chain above; the wire shape hangs a variation's
    // first move off an ancestor as an EXTRA child, so chain membership IS
    // the line test — no new tree knowledge needed).
    let mut best: Option<(u32, bool)> = None;
    let mut stack: Vec<(usize, Vec<usize>, Chess)> = Vec::new();
    // Seed: the root's children — the mainline child first, then the rest
    // (the root variations) in arena order.
    let mut seed: Vec<usize> = Vec::new();
    if let Some(&mc) = chain.first() {
        seed.push(mc);
    }
    for &c in &d.arena[0].children {
        if !seed.contains(&c) {
            seed.push(c);
        }
    }
    for child in seed.into_iter().rev() {
        stack.push((child, vec![child], start.clone()));
    }
    while let Some((node, path, pos_before)) = stack.pop() {
        let san = d.arena[node].san.trim_end_matches(['+', '#']);
        let parsed = match shakmaty::san::San::from_ascii(san.as_bytes()) {
            Ok(s) => s,
            Err(_) => continue, // this LINE ends here (v2: never the whole game)
        };
        let Ok(m) = parsed.to_move(&pos_before) else {
            continue; // an illegal move on this line ends the line
        };
        let mut pos = pos_before.clone();
        pos.play_unchecked(m);
        let ply = path.len() as u32; // 1-based: the path length IS the ply
                                     // The PRUNE (the v2.1 fix): once a match is found at `best`, every
                                     // DEEPER position can never improve it (the rule is EARLIEST ply),
                                     // so a line at ply >= best is dead — skip its move parse, its
                                     // compare and its whole subtree. This restores v1's early-exit
                                     // behaviour (which the first v2 cut lost: it kept expanding every
                                     // node of every matching game — the 4.7x full-scan regression) while
                                     // keeping the full-tree walk: a branch match at an EARLIER ply still
                                     // replaces `best`, and the mainline-first push order keeps the
                                     // tie-break deterministic.
        if best.is_some_and(|(b, _)| ply >= b) {
            continue;
        }
        if query.matches(&pos) {
            // The line test: the matched node is off the mainline chain iff
            // the match came via a variation branch (the root-variation case
            // included — a root variation's child is not the chain's first
            // node).
            let via = !chain.contains(&node);
            best = Some((ply, via));
            // The floor: ply 1 is the earliest possible match — nothing can
            // beat it, stop the whole game's walk.
            if ply == 1 {
                return Some((1, via));
            }
        }
        // The children: the MAINLINE successor first (when recorded), then
        // every arena child not already taken (the variations + a branch
        // node's own continuation — the true tree, so a nested variation is
        // visited too).
        let mut children: Vec<usize> = Vec::new();
        if let Some(next) = d.mainline.get(node).copied().flatten() {
            children.push(next);
        }
        for &c in &d.arena[node].children {
            if !children.contains(&c) {
                children.push(c);
            }
        }
        // Push in REVERSE so the mainline child pops first (LIFO).
        for c in children.into_iter().rev() {
            let mut child_path = path.clone();
            child_path.push(c);
            stack.push((c, child_path, pos.clone()));
        }
    }
    best
}

/// Emit EVERY position an ALREADY-DECODED game's full tree reaches (the
/// sidecar BUILD's core — the sign-off's decision 2: the v2.1 FULL-TREE walk
/// with the earliest-ply prune OFF, because the sidecar wants every position,
/// not the first match). Each emitted entry is the position's normalized KEY
/// (the FEN's first four fields — the SAME identity the search uses, so a
/// sidecar hit and a replay hit cannot drift) + the 1-based ply. The query
/// engine ([`replay_decoded`]) is NOT changed — this is a separate build-only
/// walk sharing the DFS shape (mainline-first, arena order) but with no query
/// and no prune. A SAN that does not parse / is illegal ends THAT line (never
/// the whole game), same as the query walk.
pub fn emit_all_positions(d: &DecodedGame, out: &mut Vec<(String, u32)>) {
    let castling = if d.entry.chess960 {
        CastlingMode::Chess960
    } else {
        CastlingMode::Standard
    };
    let start = match &d.start_fen {
        Some(fen) => match fen.parse::<Fen>() {
            Ok(f) => Chess::from_setup_unchecked(f.into_setup(), castling),
            // An unparseable start FEN: no positions can be replayed (the
            // build skips this game's positions — the same outcome as a
            // corrupt game, never fatal).
            Err(_) => return,
        },
        None => Chess::default(),
    };
    // The mainline chain (the recorded true chain — see `replay_decoded`).
    let mut chain: Vec<usize> = Vec::new();
    let mut cur = d.arena[0].children.first().copied();
    while let Some(c) = cur {
        chain.push(c);
        cur = d.mainline.get(c).copied().flatten();
    }
    // The DFS stack: (node, the path from the root INCLUSIVE, the position
    // BEFORE the node's move). Mainline-first, arena order — the same order
    // as the query walk (deterministic).
    let mut stack: Vec<(usize, Vec<usize>, Chess)> = Vec::new();
    let mut seed: Vec<usize> = Vec::new();
    if let Some(&mc) = chain.first() {
        seed.push(mc);
    }
    for &c in &d.arena[0].children {
        if !seed.contains(&c) {
            seed.push(c);
        }
    }
    for child in seed.into_iter().rev() {
        stack.push((child, vec![child], start.clone()));
    }
    while let Some((node, path, pos_before)) = stack.pop() {
        let san = d.arena[node].san.trim_end_matches(['+', '#']);
        let parsed = match shakmaty::san::San::from_ascii(san.as_bytes()) {
            Ok(s) => s,
            Err(_) => continue, // this LINE ends here
        };
        let Ok(m) = parsed.to_move(&pos_before) else {
            continue; // an illegal move on this line ends the line
        };
        let mut pos = pos_before.clone();
        pos.play_unchecked(m);
        let ply = path.len() as u32;
        // NO prune (decision 2): emit EVERY position this line reaches.
        if let Some(key) = position_key(&pos) {
            out.push((key, ply));
        }
        let mut children: Vec<usize> = Vec::new();
        if let Some(next) = d.mainline.get(node).copied().flatten() {
            children.push(next);
        }
        for &c in &d.arena[node].children {
            if !children.contains(&c) {
                children.push(c);
            }
        }
        for c in children.into_iter().rev() {
            let mut child_path = path.clone();
            child_path.push(c);
            stack.push((c, child_path, pos.clone()));
        }
    }
}

/// The normalized position key of a live position (the FEN's first four
/// fields — placement, side, castling, ep — the Build-2 identity). Rendered
/// with `EnPassantMode::Always` (the same mode the search's `matches` uses),
/// so the key is IDENTICAL to what `PositionQuery::matches` compares against.
fn position_key(pos: &Chess) -> Option<String> {
    let fen = Fen::from_position(pos, shakmaty::EnPassantMode::Always).to_string();
    normalize_position_fen(&fen)
}

/// The position search over a store: the matsig pre-filter pass over the
/// raw index, then the replay over the survivors. This is the FULL-CORPUS
/// scan (option 1); the filtered-subset path (option 2) feeds `indices` a
/// pre-selected index list instead of `0..count`.
///
/// `indices` is the set of game indices to scan — the WHOLE store
/// (`0..count`) or a FILTERED SUBSET (the 3a filter's `matching_indices`,
/// which is NOT contiguous, hence a slice and not a range). This is the
/// ONE scan the production paths (the CLI `--find-position`, the App's
/// worker + the sync twin) all run — the v2 pre-filter skip
/// (`variation_count() == 0`) lives HERE and nowhere else, so every
/// caller gets it by construction.
///
/// The scan's progress callback: (games_done, games_total, &the live
/// report) — the job pattern's tick (the App's frame-loop poll drives it;
/// the CLI prints it). The report rides along so the tick can read the
/// live hit/reject counters.
pub type ProgressFn<'a> = dyn Fn(u64, u64, &PositionSearchReport) + Sync + 'a;

/// `progress` (optional) is called with (games_done, games_total, &report)
/// every `progress_every` games — the job pattern's tick (the App's
/// frame-loop poll drives it; the CLI prints it). The report is passed so
/// the tick can read the live hit/reject counters.
pub fn find_positions(
    reader: &mut Si5Reader,
    index: &[u8], // the whole .si5 file (56 bytes/game)
    query: &PositionQuery,
    indices: &[u64],
    progress: Option<&ProgressFn<'_>>,
    progress_every: u64,
) -> Result<PositionSearchReport, String> {
    let count = reader.game_count();
    let mut report = PositionSearchReport::default();
    let total = indices.len() as u64;
    let mut done = 0u64;
    for &n in indices {
        // The raw index record (the pre-filters read it directly — no
        // blob read). The filter order is hpSig FIRST (the stronger),
        // then matsig (the 3b decision 5).
        let off = n as usize * 56;
        let Some(rec_bytes) = index.get(off..off + 56) else {
            report.index_errors += 1;
            done += 1;
            continue;
        };
        let mut bytes = [0u8; 56];
        bytes.copy_from_slice(rec_bytes);
        let raw = RawIndex { bytes };
        // V2's pre-filter skip (the sign-off's decision 1): the hpSig +
        // matsig fields are MAINLINE-derived — a game WITH variations can
        // reach positions their fields never recorded, so filtering it on
        // them risks a WRONG rejection. Such games skip both filters and
        // go straight to the full-tree replay (54,189 of 13.5M games —
        // seconds; the hit set stays a SUPERSET of v1's).
        if raw.variation_count() == 0 {
            if !raw.hpsig_possible_match(query.hpsig()) {
                report.rejected_by_hpsig += 1;
                done += 1;
                continue;
            }
            if !raw.matsig_reachable(query.matsig()) {
                report.rejected_by_matsig += 1;
                done += 1;
                continue;
            }
        }
        // The replay (the blob read + the shakmaty replay) — the
        // flag-carrying core, so the hit records whether the match came
        // via a variation branch (`via_variation`; the walk's line test).
        match replay_mainline_hit(reader, n, query) {
            Ok(Some((ply, via))) => {
                report.hits.push(PositionHit {
                    game: n,
                    ply,
                    via_variation: via,
                });
                report.matched += 1;
            }
            Ok(None) => report.no_match += 1,
            Err(_) => report.corrupt += 1, // the corpus's own damage — skip
        }
        done += 1;
        if let Some(p) = progress {
            if progress_every != 0 && done.is_multiple_of(progress_every) {
                p(done, total, &report);
            }
        }
    }
    if let Some(p) = progress {
        p(done, total, &report);
    }
    let _ = count;
    Ok(report)
}

/// The position search's outcome counters (the job pattern's result).
#[derive(Debug, Default, Clone)]
pub struct PositionSearchReport {
    /// The hits (game + earliest ply), in index order.
    pub hits: Vec<PositionHit>,
    /// Games the hpSig pre-filter rejected (no blob read — the stronger
    /// filter, run first).
    pub rejected_by_hpsig: u64,
    /// Games the matsig pre-filter rejected (no blob read).
    pub rejected_by_matsig: u64,
    /// Games replayed that reached the position.
    pub matched: u64,
    /// Games replayed that did NOT reach it.
    pub no_match: u64,
    /// Games that could not be decoded / replayed (the corpus's damage).
    pub corrupt: u64,
    /// Index records that could not be read (out of range / short file).
    pub index_errors: u64,
}

impl PositionSearchReport {
    /// The number of hits.
    pub fn hit_count(&self) -> usize {
        self.hits.len()
    }
}

/// Open a store's raw .si5 index bytes (the 56-byte-per-game file) for the
/// pre-filter pass. The store is READ-ONLY.
pub fn read_index_bytes(stem: &str) -> Result<Vec<u8>, String> {
    let path = format!("{stem}.si5");
    std::fs::read(&path).map_err(|e| format!("read {path}: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::si5::Si5Entry;

    /// The normalization matches the SQLite library's rule (the Build-2
    /// identity): the first four fields, the counters excluded.
    #[test]
    fn normalization_is_the_build2_rule() {
        // The same position by different move orders -> the same key.
        let a = "rnbqkbnr/pppppppp/8/8/4P3/8/PPPP1PPP/RNBQKBNR b KQkq e3 0 1";
        let b = "rnbqkbnr/pppppppp/8/8/4P3/8/PPPP1PPP/RNBQKBNR b KQkq e3 5 4";
        assert_eq!(normalize_position_fen(a), normalize_position_fen(b));
        // The side matters.
        let c = "rnbqkbnr/pppppppp/8/8/4P3/8/PPPP1PPP/RNBQKBNR w KQkq e3 0 1";
        assert_ne!(normalize_position_fen(a), normalize_position_fen(c));
        // The ep matters.
        let d = "rnbqkbnr/pppppppp/8/8/4P3/8/PPPP1PPP/RNBQKBNR b KQkq - 0 1";
        assert_ne!(normalize_position_fen(a), normalize_position_fen(d));
        // A malformed FEN -> None.
        assert_eq!(normalize_position_fen("not a fen"), None);
        assert_eq!(normalize_position_fen("8/8/8/8/8/8/8/8 x KQkq - 0 1"), None);
    }

    /// The query builds from a FEN + the key is the normalized form.
    #[test]
    fn query_builds_and_keys() {
        let q = PositionQuery::new("rnbqkbnr/pppppppp/8/8/4P3/8/PPPP1PPP/RNBQKBNR b KQkq e3 0 1")
            .expect("query");
        assert_eq!(
            q.key(),
            "rnbqkbnr/pppppppp/8/8/4P3/8/PPPP1PPP/RNBQKBNR b KQkq e3"
        );
        assert!(PositionQuery::new("garbage").is_none());
    }

    /// The matsig pre-filter: a query with MORE material than the game's
    /// final position is rejected; equal-or-less passes. The promotion
    /// flags loosen it (the reference's exact order).
    #[test]
    fn matsig_pre_filter() {
        // A raw record with the given final matsig + flags.
        let rec = |matsig: u32, flags: u32| -> RawIndex {
            let mut bytes = [0u8; 56];
            // word 7 = pack(halfMoves, 10, flags) — the flags in the low 22.
            let w7 = flags & 0x003F_FFFF;
            bytes[28..32].copy_from_slice(&w7.to_le_bytes());
            // word 10 = pack(storedLineCode, 8, finalMatSig).
            let w10 = matsig & 0x00FF_FFFF;
            bytes[40..44].copy_from_slice(&w10.to_le_bytes());
            RawIndex { bytes }
        };
        // The standard start's matsig (all pieces home).
        let start = mat_sig_from_board(Chess::default().board());
        // The check's direction (the reference's matsig_isReachable): it
        // rejects when the QUERY has LESS material than the game's FINAL
        // position — the game would have to GAIN material between the query
        // and the end, impossible without a promotion. A query with MORE or
        // equal material is fine (the game can lose pieces after the query).
        //
        // A game ending with the standard start: a query equal to it passes.
        let full = rec(start, 0);
        assert!(full.matsig_reachable(start), "equal material passes");
        // A query with a WHITE QUEEN the final position lacks: PASSES (the
        // query has more material — the game lost the queen after the query;
        // query WQ 1 >= final WQ 0).
        let no_queen_end = start & !(3u32 << 22); // the end without a WQ
        let end_no_q = rec(no_queen_end, 0);
        assert!(
            end_no_q.matsig_reachable(start),
            "a query with more material than the end passes (the game can lose it)"
        );
        // A query with FEWER queens than the final, in a NO-promotion game:
        // REJECTED (the game would have to gain a queen — query WQ 0 <
        // final WQ 1).
        let no_wq = start & !(3u32 << 22); // the query without a WQ
        assert!(
            !full.matsig_reachable(no_wq),
            "a no-promo game with a queen in the final rejects a query without it"
        );
        // The PROMO flag loosens the queen check: the SAME query passes when
        // the game had promotions (the final's queen may be a promotion, so
        // the queen count is unreliable).
        let full_promo = rec(start, IDX_FLAG_PROMO);
        assert!(
            full_promo.matsig_reachable(no_wq),
            "the promo flag loosens the queen check"
        );
        // The UPPROMO flag loosens everything below the pawns.
        let end_fewer = rec(0, IDX_FLAG_UPROMO);
        assert!(
            end_fewer.matsig_reachable(start),
            "the underpromo flag skips the piece checks"
        );
        // The START flag (custom start): always reachable (conservative).
        let custom = rec(0, IDX_FLAG_START);
        assert!(
            custom.matsig_reachable(start),
            "a custom start always passes"
        );
    }

    /// A raw record with the given home-pawn fields (byte 47 + 48..56)
    /// and flags — the hpSig pre-filter's input shape.
    fn hp_rec(count: u8, data: [u8; 8], flags: u32) -> RawIndex {
        let mut bytes = [0u8; 56];
        let w7 = flags & 0x003F_FFFF;
        bytes[28..32].copy_from_slice(&w7.to_le_bytes());
        bytes[47] = count;
        bytes[48..56].copy_from_slice(&data);
        RawIndex { bytes }
    }

    /// The hpSig pre-filter over the PATCHED game 0's bytes (the ground
    /// truth from the 3a fix / the 3b Part 1 patch): the change list
    /// `b5 4c 89 3d` / hp_count 8 = the departures [11, 5, 4, 12, 8, 9,
    /// 3, 13]. The running signature passes through every prefix of that
    /// departure sequence — a query at any prefix is a possible match;
    /// a query needing a pawn cleared LATER is rejected by the
    /// early-exit; a query at the standard start matches ANY game.
    #[test]
    fn hpsig_pre_filter_over_the_patched_game0() {
        let data = [0xb5, 0x4c, 0x89, 0x3d, 0, 0, 0, 0];
        let rec = hp_rec(8, data, 0);
        // The running signature after each departure (the walk; the bit
        // indices are the XOR's lowest set bit — the reference's ctz):
        //   start 0xFFFF; clear 11 -> 0xF7FF; 5 -> 0xF7DF; 4 -> 0xF7CF;
        //   12 -> 0xE7CF; 8 -> 0xE6CF; 9 -> 0xE4CF; 3 -> 0xE4C7;
        //   13 -> 0xC4C7. (Bit 13 is an a-FILE bit — 0x2000.)
        let after = [
            0xFFFFu16, 0xF7FF, 0xF7DF, 0xF7CF, 0xE7CF, 0xE6CF, 0xE4CF, 0xE4C7, 0xC4C7,
        ];
        for &sig in &after {
            assert!(
                rec.hpsig_possible_match(sig),
                "the signature {sig:#06x} is a prefix of the walk — a possible match"
            );
        }
        // The standard start matches ANY game (the reference's first line).
        assert!(rec.hpsig_possible_match(HPSIG_STD_START));
        // The rejection cases (the early-exit): a query whose bit set is
        // NOT a prefix of the walk. The equality check runs BEFORE the
        // early-exit each step, so a query equal to ANY prefix matches —
        // the rejections are the queries that are no prefix at all:
        //
        // - 0xDFFF (only bit 13 cleared — the query needs e2 home): at
        //   step 1 the record clears bit 11; hpCurrent = 0xF7FF, and
        //   0xF7FF & 0xDFFF = 0xD7FF != 0xDFFF -> the query needs a pawn
        //   the record already cleared -> reject.
        // - 0xF7BF (bits 5 + 13 cleared — the query keeps e2 + f7 + a7
        //   home): the record clears bit 11 at step 1 (the query needs
        //   it home — wait, the query has bit 11 SET = e2 home); at step
        //   2 the record clears bit 5 (f7) while the query still needs
        //   f7 home -> the early-exit fires -> reject.
        assert!(!rec.hpsig_possible_match(0xDFFF));
        assert!(!rec.hpsig_possible_match(0xF7BF));
    }

    /// The hpSig pre-filter's defensive rules: the custom-start skip (the
    /// reference's `if (!ie->GetStartFlag())`) + the malformed-count
    /// conservatism (a count above 16 half-bytes is malformed — treated
    /// as a possible match, NEVER a wrong rejection).
    #[test]
    fn hpsig_pre_filter_defensive_rules() {
        // The custom start: ALWAYS a possible match (the reference skips
        // the speedup for those) — even with a change list that would
        // reject a standard-start game.
        let custom = hp_rec(8, [0xb5, 0x4c, 0x89, 0x3d, 0, 0, 0, 0], IDX_FLAG_START);
        assert!(
            custom.hpsig_possible_match(!0x800u16),
            "a custom start always passes"
        );
        // The malformed count (> 16): the 8 bytes hold at most 16
        // half-bytes; a count above that is malformed — pass, never
        // wrongly reject (the conservative direction).
        let malformed = hp_rec(17, [0xb5, 0x4c, 0x89, 0x3d, 0, 0, 0, 0], 0);
        assert!(
            malformed.hpsig_possible_match(!0x800u16),
            "a malformed count passes (never a wrong rejection)"
        );
        // The empty change list (count 0): only the standard start matches
        // (the walk never leaves 0xFFFF).
        let empty = hp_rec(0, [0; 8], 0);
        assert!(empty.hpsig_possible_match(HPSIG_STD_START));
        assert!(
            !empty.hpsig_possible_match(0xFFFE),
            "no departures, no match"
        );
    }

    /// The hpSig pre-filter runs BEFORE the matsig check in
    /// `find_positions` (the 3b decision 5's order) and the hit set is
    /// UNCHANGED — the pre-filter only rejects games that cannot match.
    /// Over a synthetic store: a query whose hpSig rejects the game is
    /// counted in `rejected_by_hpsig` and never replayed.
    #[test]
    fn hpsig_pre_filter_in_find_positions() {
        let text = "[Event \"T\"]\n[Site \"S\"]\n[Date \"2026.01.01\"]\n[Round \"-\"]\n\
                    [White \"W\"]\n[Black \"B\"]\n[Result \"*\"]\n\n1. e4 e5 2. Nf3 *\n\n";
        let dir = unique_test_dir("pos3c-hpsig");
        let pgn = dir.join("in.pgn");
        std::fs::write(&pgn, text).unwrap();
        let stem = dir.join("db").to_string_lossy().to_string();
        crate::si5_import::import_pgn_to_si5(&pgn, &stem, None).expect("import");

        let mut reader = Si5Reader::open(&stem).expect("open");
        let index = read_index_bytes(&stem).expect("index");
        let total = reader.game_count();
        // The position after 1.e4 e5 2.Nf3 — the FINAL position. Its hpSig
        // needs e2 + e7 gone (bits 11, 3) — the record's walk passes
        // through exactly that state (departure 2 clears bit 3), so the
        // game is a possible match and the replay finds it.
        let q =
            PositionQuery::new("rnbqkbnr/pppp1ppp/8/4p3/4P3/5N2/PPPP1PPP/RNBQKB1R b KQkq - 2 3")
                .expect("query");
        let report = find_positions(
            &mut reader,
            &index,
            &q,
            &(0..total).collect::<Vec<_>>()[..],
            None,
            0,
        )
        .expect("search");
        assert_eq!(report.hit_count(), 1, "the game is found");
        assert_eq!(
            report.rejected_by_hpsig, 0,
            "the game passes the hpSig filter"
        );

        // The standard start — matches ANY game (the reference's first
        // line); the replay finds it at... nowhere (the start is not IN
        // the chain) — but the hpSig filter rejects NOTHING.
        let q2 = PositionQuery::new("rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1")
            .expect("query2");
        let report2 = find_positions(
            &mut reader,
            &index,
            &q2,
            &(0..total).collect::<Vec<_>>()[..],
            None,
            0,
        )
        .expect("search2");
        assert_eq!(report2.rejected_by_hpsig, 0, "the standard start passes");
        // A query with the d2 pawn off home only (bit 12) — the record
        // (1.e4 e5: departures [11, 3]) clears bit 11 first; the query
        // needs bit 11 home -> early-exit rejects (never replayed).
        let q3 = PositionQuery::new("rnbqkbnr/pppppppp/8/8/8/8/PPP1PPPP/RNBQKBNR w KQkq - 0 1")
            .expect("query3");
        let report3 = find_positions(
            &mut reader,
            &index,
            &q3,
            &(0..total).collect::<Vec<_>>()[..],
            None,
            0,
        )
        .expect("search3");
        assert_eq!(
            report3.rejected_by_hpsig, 1,
            "the hpSig pre-filter rejects the game (the early-exit)"
        );
        assert_eq!(report3.hit_count(), 0);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The replay core: a decoded game's mainline is walked and the query
    /// matched at the right ply. Uses a synthetic DecodedGame built from a
    /// tiny PGN through the writer + reader (the same path the store tests
    /// use) — but the PURE core is tested here with a hand-built arena.
    #[test]
    fn replay_matches_at_the_right_ply() {
        // A game: 1.e4 e5 2.Nf3 — the query is the position after 1.e4.
        // Build the arena by hand: root -> e4 -> e5 -> Nf3. The ROOT must
        // list its child (the walk starts at `arena[0].children.first()`).
        use crate::si5::TreeNode;
        let mut arena = vec![TreeNode {
            san: String::new(),
            children: vec![1],
            nags: vec![],
        }];
        // node 1: e4 (child of root)
        arena.push(TreeNode {
            san: "e4".into(),
            children: vec![2],
            nags: vec![],
        });
        // node 2: e5 (child of 1)
        arena.push(TreeNode {
            san: "e5".into(),
            children: vec![3],
            nags: vec![],
        });
        // node 3: Nf3 (child of 2)
        arena.push(TreeNode {
            san: "Nf3".into(),
            children: vec![],
            nags: vec![],
        });
        // The mainline chain: node 0 (root) -> 1 -> 2 -> 3 (the reader's
        // `mainline` maps each node to its successor; the root's entry is
        // the root itself, then the chain).
        let mainline = vec![Some(1), Some(2), Some(3), None];
        let d = DecodedGame {
            tags: vec![],
            start_fen: None,
            arena,
            comments: vec![],
            entry: Si5Entry {
                white_id: 0,
                black_id: 0,
                event_id: 0,
                site_id: 0,
                round_id: 0,
                white_elo: 0,
                black_elo: 0,
                date: 0,
                event_date: 0,
                half_moves: 0,
                chess960: false,
                result: 0,
                eco: 0,
                variation_count: 0,
                comment_count: 0,
                nag_count: 0,
                offset: 0,
                length: 0,
            },
            mainline,
        };
        let q = PositionQuery::new("rnbqkbnr/pppppppp/8/8/4P3/8/PPPP1PPP/RNBQKBNR b KQkq e3 0 1")
            .expect("query");
        let ply = replay_decoded(&d, &q);
        assert_eq!(ply, Some(1), "the position after 1.e4 is ply 1");
        // A query for the position after 2 moves.
        let q2 =
            PositionQuery::new("rnbqkbnr/pppp1ppp/8/4p3/4P3/8/PPPP1PPP/RNBQKBNR w KQkq e6 0 2")
                .expect("query2");
        assert_eq!(replay_decoded(&d, &q2), Some(2));
        // A query for a position the game never reaches.
        let q3 = PositionQuery::new("rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1")
            .expect("query3");
        assert_eq!(
            replay_decoded(&d, &q3),
            None,
            "the start is not in the chain"
        );
    }

    /// V2 (the sign-off of 2026-12-31 ~19:30): the replay walks the FULL
    /// TREE, not just the mainline — a position reached ONLY inside a
    /// variation is a hit. THE FAILING TEST FIRST: this test FAILS on the
    /// v1 mainline-only engine (the variation's position is never visited)
    /// and must pass after the engine change.
    ///
    /// The game: 1.e4 e5 2.Nf3 (the mainline) with the variation 2.Bc4 (the
    /// Bishop's Opening) hanging off 1...e5. The arena's wire shape: a
    /// variation's first move is an EXTRA child of the node it replaces —
    /// here Bc4 is an extra child of node 2 (e5), alongside the mainline's
    /// Nf3. (A variation off a BLACK move is a WHITE move — the first cut
    /// of this test used `c5`, a Black move, which shakmaty correctly
    /// rejected; the probe pinned the legal `Bc4` + its exact FEN.) The
    /// query is the position after 2.Bc4 — reachable ONLY through the
    /// variation.
    #[test]
    fn replay_finds_a_position_inside_a_variation() {
        use crate::si5::TreeNode;
        let mut arena = vec![TreeNode {
            san: String::new(),
            children: vec![1],
            nags: vec![],
        }];
        // node 1: e4 (child of root)
        arena.push(TreeNode {
            san: "e4".into(),
            children: vec![2],
            nags: vec![],
        });
        // node 2: e5 (child of 1) — carries the variation's first move as
        // an EXTRA child (node 4, Bc4) alongside the mainline's Nf3 (node 3).
        arena.push(TreeNode {
            san: "e5".into(),
            children: vec![3, 4],
            nags: vec![],
        });
        // node 3: Nf3 (the mainline continuation of node 2)
        arena.push(TreeNode {
            san: "Nf3".into(),
            children: vec![],
            nags: vec![],
        });
        // node 4: Bc4 (the VARIATION's first move — off node 2)
        arena.push(TreeNode {
            san: "Bc4".into(),
            children: vec![],
            nags: vec![],
        });
        // The mainline chain: 0 -> 1 -> 2 -> 3 (the variation node 4 is NOT
        // on it — that is the whole point).
        let mainline = vec![Some(1), Some(2), Some(3), None, None];
        let d = DecodedGame {
            tags: vec![],
            start_fen: None,
            arena,
            comments: vec![],
            entry: Si5Entry {
                white_id: 0,
                black_id: 0,
                event_id: 0,
                site_id: 0,
                round_id: 0,
                white_elo: 0,
                black_elo: 0,
                date: 0,
                event_date: 0,
                half_moves: 0,
                chess960: false,
                result: 0,
                eco: 0,
                variation_count: 1,
                comment_count: 0,
                nag_count: 0,
                offset: 0,
                length: 0,
            },
            mainline,
        };
        // The position after 1.e4 e5 2.Bc4 — VERIFIED by probe (shakmaty
        // 0.31, inside the crate): `rnbqkbnr/pppp1ppp/8/4p3/2B1P3/8/
        // PPPP1PPP/RNBQK1NR b KQkq - 1 2`. Black to move.
        let q =
            PositionQuery::new("rnbqkbnr/pppp1ppp/8/4p3/2B1P3/8/PPPP1PPP/RNBQK1NR b KQkq - 1 2")
                .expect("query");
        assert_eq!(
            replay_decoded(&d, &q),
            Some(3),
            "the position after 2.Bc4 is reached at ply 3 — via the variation (v2)"
        );
        // The no-regression half: a position ONLY on the mainline is still
        // found at the same ply as v1 (the position after 2.Nf3).
        let q2 =
            PositionQuery::new("rnbqkbnr/pppp1ppp/8/4p3/4P3/5N2/PPPP1PPP/RNBQKB1R b KQkq - 2 3")
                .expect("query2");
        assert_eq!(
            replay_decoded(&d, &q2),
            Some(3),
            "the mainline position after 2.Nf3 is still ply 3"
        );
    }

    /// THE FAILING TEST FIRST (the `via_variation` flag, user-signed-off
    /// 2027-01-01): the hit record carries whether the match came via a
    /// VARIATION branch or the mainline. Same arena as the v2 test above
    /// (1.e4 e5 2.Nf3 with the 2.Bc4 variation off 1...e5): the branch-only
    /// position (after 2.Bc4) reports `via_variation: true`; the mainline
    /// position (after 2.Nf3) reports `false`. THE WRAPPER PIN: the public
    /// `replay_decoded` keeps its `Option<u32>` (bare-ply) signature — the
    /// flag rides on the private `replay_decoded_hit` helper.
    #[test]
    fn replay_reports_via_variation() {
        use crate::si5::TreeNode;
        let mut arena = vec![TreeNode {
            san: String::new(),
            children: vec![1],
            nags: vec![],
        }];
        arena.push(TreeNode {
            san: "e4".into(),
            children: vec![2],
            nags: vec![],
        });
        // node 2: e5 — the variation's first move (Bc4, node 4) is an EXTRA
        // child alongside the mainline's Nf3 (node 3).
        arena.push(TreeNode {
            san: "e5".into(),
            children: vec![3, 4],
            nags: vec![],
        });
        arena.push(TreeNode {
            san: "Nf3".into(),
            children: vec![],
            nags: vec![],
        });
        arena.push(TreeNode {
            san: "Bc4".into(),
            children: vec![],
            nags: vec![],
        });
        let mainline = vec![Some(1), Some(2), Some(3), None, None];
        let d = DecodedGame {
            tags: vec![],
            start_fen: None,
            arena,
            comments: vec![],
            entry: Si5Entry {
                white_id: 0,
                black_id: 0,
                event_id: 0,
                site_id: 0,
                round_id: 0,
                white_elo: 0,
                black_elo: 0,
                date: 0,
                event_date: 0,
                half_moves: 0,
                chess960: false,
                result: 0,
                eco: 0,
                variation_count: 1,
                comment_count: 0,
                nag_count: 0,
                offset: 0,
                length: 0,
            },
            mainline,
        };
        // The branch-only position (after 2.Bc4 — the probe-verified FEN
        // from the v2 test above).
        let q =
            PositionQuery::new("rnbqkbnr/pppp1ppp/8/4p3/2B1P3/8/PPPP1PPP/RNBQK1NR b KQkq - 1 2")
                .expect("query");
        let hit = replay_decoded_hit(&d, &q).expect("the branch position is found");
        assert_eq!(hit.0, 3, "the position after 2.Bc4 is ply 3");
        assert!(hit.1, "the match is via the VARIATION branch");
        // The mainline position (after 2.Nf3) — the same ply, NOT a branch.
        let q2 =
            PositionQuery::new("rnbqkbnr/pppp1ppp/8/4p3/4P3/5N2/PPPP1PPP/RNBQKB1R b KQkq - 2 3")
                .expect("query2");
        let hit2 = replay_decoded_hit(&d, &q2).expect("the mainline position is found");
        assert_eq!(hit2.0, 3, "the position after 2.Nf3 is ply 3");
        assert!(!hit2.1, "the match is on the MAINLINE, not a branch");
        // THE WRAPPER PIN: the public `replay_decoded` still returns the
        // bare ply (the signature is unchanged — the tests + the posindex
        // identity test keep compiling against it).
        assert_eq!(replay_decoded(&d, &q), Some(3));
        assert_eq!(replay_decoded(&d, &q2), Some(3));
    }

    /// The round-trip over a SYNTHETIC store (the writer -> reader path):
    /// import a tiny PGN, search for a position it contains, and the hit
    /// lands on the right game + ply. (The 51-game fixture test below is
    /// the real-corpus companion.)
    #[test]
    fn search_over_a_synthetic_store() {
        let text = "[Event \"T\"]\n[Site \"S\"]\n[Date \"2026.01.01\"]\n[Round \"-\"]\n\
                    [White \"W\"]\n[Black \"B\"]\n[Result \"*\"]\n\n1. e4 e5 2. Nf3 *\n\n";
        let dir = unique_test_dir("pos3c");
        let pgn = dir.join("in.pgn");
        std::fs::write(&pgn, text).unwrap();
        let stem = dir.join("db").to_string_lossy().to_string();
        crate::si5_import::import_pgn_to_si5(&pgn, &stem, None).expect("import");

        let mut reader = Si5Reader::open(&stem).expect("open");
        let index = read_index_bytes(&stem).expect("index");
        let total = reader.game_count();
        let q = PositionQuery::new("rnbqkbnr/pppp1ppp/8/4p3/4P3/8/PPPP1PPP/RNBQKBNR w KQkq e6 0 2")
            .expect("query");
        let report = find_positions(
            &mut reader,
            &index,
            &q,
            &(0..total).collect::<Vec<_>>()[..],
            None,
            0,
        )
        .expect("search");
        assert_eq!(report.hit_count(), 1, "one game contains the position");
        assert_eq!(report.hits[0].game, 0);
        assert_eq!(report.hits[0].ply, 2, "the position after 2 plies");
        assert_eq!(report.matched, 1);
        assert_eq!(report.corrupt, 0);
        // The mainline-only game: the hit is NOT via a variation.
        assert!(
            !report.hits[0].via_variation,
            "a variation-free game's hit is on the mainline"
        );

        std::fs::remove_dir_all(&dir).ok();
    }

    /// The `via_variation` flag over a SYNTHETIC store (the writer ->
    /// reader path — the store round-trip half of the flag's test plan):
    /// the variation fixture 1.e4 e5 (1... c5 2. Nf3) 2.Nf3 Nf6 — the
    /// branch-only position (after 2...c5 3.Nf3) reports
    /// `via_variation: true`; the mainline position (after 2...Nf6) reports
    /// `false`. (The FENs are the probe-verified ones from the jump-fix
    /// session's test — the branch position sits at ply 3, the mainline's
    /// 2...Nf6 at ply 4.)
    #[test]
    fn search_reports_via_variation_over_a_store() {
        let text = "[Event \"T\"]\n[Site \"S\"]\n[Date \"2026.01.01\"]\n[Round \"-\"]\n\
                    [White \"alice\"]\n[Black \"bob\"]\n[Result \"*\"]\n\n\
                    1. e4 e5 (1... c5 2. Nf3) 2. Nf3 Nf6 *\n\n";
        let dir = unique_test_dir("posv2-flag");
        let pgn = dir.join("in.pgn");
        std::fs::write(&pgn, text).unwrap();
        let stem = dir.join("db").to_string_lossy().to_string();
        crate::si5_import::import_pgn_to_si5(&pgn, &stem, None).expect("import");

        let mut reader = Si5Reader::open(&stem).expect("open");
        let index = read_index_bytes(&stem).expect("index");
        let total = reader.game_count();
        let all: Vec<u64> = (0..total).collect();

        // The BRANCH-only position (after 2...c5 3.Nf3 — ply 3).
        let q =
            PositionQuery::new("rnbqkbnr/pp1ppppp/8/2p5/4P3/5N2/PPPP1PPP/RNBQKB1R b KQkq - 0 2")
                .expect("query");
        let report = find_positions(&mut reader, &index, &q, &all, None, 0).expect("search");
        assert_eq!(report.hit_count(), 1, "the branch position is found");
        assert_eq!(report.hits[0].ply, 3);
        assert!(
            report.hits[0].via_variation,
            "the branch-only position is flagged via a variation"
        );

        // The MAINLINE position (after 2...Nf6 — ply 4): NOT a branch.
        let q2 =
            PositionQuery::new("rnbqkb1r/pppp1ppp/5n2/4p3/4P3/5N2/PPPP1PPP/RNBQKB1R w KQkq - 2 3")
                .expect("query2");
        let report2 = find_positions(&mut reader, &index, &q2, &all, None, 0).expect("search2");
        assert_eq!(report2.hit_count(), 1, "the mainline position is found");
        assert_eq!(report2.hits[0].ply, 4);
        assert!(
            !report2.hits[0].via_variation,
            "the mainline position is NOT flagged via a variation"
        );

        std::fs::remove_dir_all(&dir).ok();
    }

    /// The 51-game fixture (skip-if-missing): search the real corpus for a
    /// position the first game contains, and the hit lands on game 0.
    #[test]
    fn search_over_the_first51_fixture() {
        let fixture = "/Users/chris.pykagmail.com/chess-data/si5-fixtures/lumbras_first51.pgn";
        if !std::path::Path::new(fixture).exists() {
            eprintln!("skip: fixture not present");
            return;
        }
        let dir = unique_test_dir("pos3c-fix");
        let stem = dir.join("db").to_string_lossy().to_string();
        crate::si5_import::import_pgn_to_si5(std::path::Path::new(fixture), &stem, None)
            .expect("import fixture");
        let mut reader = Si5Reader::open(&stem).expect("open");
        let index = read_index_bytes(&stem).expect("index");
        let total = reader.game_count();
        // Game 0 opens 1.e4 c6 — the position after 1.e4.
        let q = PositionQuery::new("rnbqkbnr/pppppppp/8/8/4P3/8/PPPP1PPP/RNBQKBNR b KQkq e3 0 1")
            .expect("query");
        let report = find_positions(
            &mut reader,
            &index,
            &q,
            &(0..total).collect::<Vec<_>>()[..],
            None,
            0,
        )
        .expect("search");
        assert!(
            report.hits.iter().any(|h| h.game == 0 && h.ply == 1),
            "game 0 reaches the position after 1.e4 at ply 1: {:?}",
            report.hits
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// V2's pre-filter skip (the sign-off's decision 1): a game WITH
    /// variations is NEVER counted in `rejected_by_hpsig` / `rejected_by_
    /// matsig` — the mainline-derived filter fields do not cover the
    /// variation positions, so such games go straight to the full-tree
    /// replay. A game WITHOUT variations is filtered exactly as v1 (the
    /// hpSig early-exit still rejects it when the query's signature needs a
    /// home pawn the mainline already cleared).
    #[test]
    fn variation_games_skip_the_pre_filters() {
        // Game 0: 1.e4 e5 2.Nf3 with the variation 2.Bc4 off 1...e5 (the
        // same arena shape as the unit test above, through the real writer
        // -> reader path). Game 1: the SAME mainline WITHOUT the variation.
        let text = "[Event \"T\"]\n[Site \"S\"]\n[Date \"2026.01.01\"]\n[Round \"-\"]\n\
                    [White \"W\"]\n[Black \"B\"]\n[Result \"*\"]\n\n1. e4 e5 2. Nf3 (2. Bc4) *\n\
                    \n[Event \"T2\"]\n[Site \"S\"]\n[Date \"2026.01.01\"]\n[Round \"-\"]\n\
                    [White \"W\"]\n[Black \"B\"]\n[Result \"*\"]\n\n1. e4 e5 2. Nf3 *\n\n";
        let dir = unique_test_dir("posv2-skip");
        let pgn = dir.join("in.pgn");
        std::fs::write(&pgn, text).unwrap();
        let stem = dir.join("db").to_string_lossy().to_string();
        crate::si5_import::import_pgn_to_si5(&pgn, &stem, None).expect("import");

        let mut reader = Si5Reader::open(&stem).expect("open");
        let index = read_index_bytes(&stem).expect("index");
        let total = reader.game_count();
        assert_eq!(total, 2, "two games imported");

        // The position after 1.e4 e5 2.Bc4 — ONLY the variation game reaches
        // it. The variation game must NOT be pre-filter-rejected (it is
        // replayed and hits); the mainline-only game is replayed and misses.
        let q =
            PositionQuery::new("rnbqkbnr/pppp1ppp/8/4p3/2B1P3/8/PPPP1PPP/RNBQK1NR b KQkq - 1 2")
                .expect("query");
        let report = find_positions(
            &mut reader,
            &index,
            &q,
            &(0..total).collect::<Vec<_>>()[..],
            None,
            0,
        )
        .expect("search");
        assert_eq!(
            report.hit_count(),
            1,
            "exactly one game reaches 2.Bc4: {:?}",
            report.hits
        );
        assert_eq!(report.hits[0].game, 0, "the variation game (index 0)");
        assert_eq!(report.hits[0].ply, 3, "2.Bc4 is ply 3");
        assert_eq!(
            report.rejected_by_hpsig + report.rejected_by_matsig, 0,
            "NEITHER game is pre-filter-rejected for this query (the hpSig of\n            // 2.Bc4's position is reachable from both games' mainlines)"
        );

        // The hpSig early-exit case (the v1 behaviour, preserved for games
        // WITHOUT variations): a query whose hpSig needs a home pawn the
        // mainline already cleared rejects the variation-free game — but the
        // VARIATION game is never rejected (it skips the filters).
        let q2 = PositionQuery::new("rnbqkbnr/pppppppp/8/8/8/8/PPP1PPPP/RNBQKBNR w KQkq - 0 1")
            .expect("query2");
        let report2 = find_positions(
            &mut reader,
            &index,
            &q2,
            &(0..total).collect::<Vec<_>>()[..],
            None,
            0,
        )
        .expect("search2");
        assert_eq!(
            report2.rejected_by_hpsig, 1,
            "the variation-FREE game is hpSig-rejected; the variation game skips\n            // the filter (the sign-off's decision 1): {:?}",
            report2
        );
        assert_eq!(report2.hit_count(), 0, "neither game reaches that position");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The CORRECTED-FEN pins (the lesson of the baseline-FEN discrepancy:
    /// every position-search record must pin the EXACT FEN). These two
    /// FENs are the VERIFIED positions behind the 2026-12-31 corrected-FEN
    /// re-runs — pinned here so a future session cannot rebuild a wrong FEN
    /// (a bogus ep square, a wrong placement) and chase a ghost again. The
    /// assertions are on the QUERY's derived signatures (deterministic, no
    /// store needed) + that the FENs parse.
    #[test]
    fn corrected_fen_pins() {
        // The Carlsbad position after 1.e4 c6 2.d4 — ep d3 (NOT c3: 2.d4 is
        // a two-square push from d2). Verified 2026-12-31: 430,572 matched
        // on the MEGA store at ply 3.
        let carlsbad =
            PositionQuery::new("rnbqkbnr/pp1ppppp/2p5/8/3PP3/8/PPP2PPP/RNBQKBNR b KQkq d3 0 2")
                .expect("carlsbad");
        assert_eq!(
            carlsbad.key(),
            "rnbqkbnr/pp1ppppp/2p5/8/3PP3/8/PPP2PPP/RNBQKBNR b KQkq d3"
        );
        // The hpSig (the bit layout PROBED against hp_sig itself: a2..h2 =
        // bits 15..8, a7..h7 = bits 7..0): after 1.e4 c6 2.d4 THREE home
        // pawns are gone — White's e2 (bit 11) + d2 (bit 12), AND Black's c7
        // (bit 5, moved to c6). 0xFFFF & !(0x0800|0x1000|0x0020) = 0xE7DF.
        // (The 3b record's 0xF7BF belongs to a DIFFERENT position — the
        // unattributable baseline; this is the VERIFIED one.)
        assert_eq!(
            carlsbad.hpsig(),
            0xE7DF,
            "the Carlsbad hpSig (e2 + d2 + c7 gone)"
        );

        // The deep position after 1.d4 Nf6 2.c4 — the c-pawn HAS moved (c3),
        // the knight IS on f6. Verified 2026-12-31: 1,509,522 matched on the
        // MEGA store at ply 3.
        let deep =
            PositionQuery::new("rnbqkb1r/pppppppp/5n2/8/2PP4/8/PP2PPPP/RNBQKBNR b KQkq c3 0 2")
                .expect("deep");
        assert_eq!(
            deep.key(),
            "rnbqkb1r/pppppppp/5n2/8/2PP4/8/PP2PPPP/RNBQKBNR b KQkq c3"
        );
        // The hpSig: 1.d4 + 2.c4 = the d2 (bit 12) + c2 (bit 13) pawns gone
        // (no Black pawn has moved yet — Nf6 is a knight). 0xFFFF &
        // !(0x1000|0x2000) = 0xCFFF.
        assert_eq!(deep.hpsig(), 0xCFFF, "the deep hpSig (d2 + c2 gone)");
    }

    /// The unique test dir (the repo's discipline — /tmp is SHARED; PID +
    /// nanos + a counter, the si5_import.rs pattern).
    fn unique_test_dir(tag: &str) -> std::path::PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("si5-{tag}-{}-{nanos}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
}
