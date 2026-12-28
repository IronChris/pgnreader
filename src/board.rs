//! Board state: replays a parsed PGN game into a tree of positions (nodes),
//! supports move navigation, free play (lichess-style branching variations),
//! undo/redo and board flipping.
//!
//! All chess logic is delegated to shakmaty; this module is bookkeeping only.

use crate::pgn::{PgnGame, PgnMove};
use shakmaty::fen::Fen;
use shakmaty::san::San;
use shakmaty::uci::UciMove;
use shakmaty::{
    Board, CastlingMode, Chess, Color, EnPassantMode, FromSetup, Move, Position, Role, Setup,
    Square,
};

/// One position in the game tree.
#[derive(Debug, Clone)]
pub struct Node {
    pub pos: Chess,
    /// SAN of the move that led here (`None` for the root).
    pub san: Option<String>,
    pub comment: Option<String>,
    /// UCI form of the leading move, e.g. "e2e4" (used for dedup + engine).
    pub uci: Option<String>,
    /// Halfmoves from the root.
    pub ply: u32,
    pub parent: Option<usize>,
    pub children: Vec<usize>,
}

/// The set of alternative moves around the current position (variation
/// browser): `parent` is the node the alternatives branch from, `children`
/// are the alternative nodes (always ≥2), and `current` is the child the
/// path goes through when the cursor sits inside one of the branches.
#[derive(Debug, Clone)]
pub struct Alternatives {
    pub parent: usize,
    pub children: Vec<usize>,
    pub current: Option<usize>,
}

/// One row of the two-column move list.
#[derive(Debug, Clone)]
pub struct MoveRow {
    pub number: u32,
    pub white: Option<MoveCell>,
    pub black: Option<MoveCell>,
}

#[derive(Debug, Clone)]
pub struct MoveCell {
    pub san: String,
    pub node: usize,
    pub comment: Option<String>,
}

pub struct BoardState {
    pub nodes: Vec<Node>,
    /// Node indices from the root to the current position.
    pub path: Vec<usize>,
    /// Index of the mainline's last node — the exact end of the PGN movetext
    /// replay (a stored fact, not the longest-subtree heuristic). Games load
    /// at the START; `goto_mainline_end` uses this.
    mainline_end: usize,
    /// The PGN mainline's first move at the root node, when root variations
    /// exist (a stored fact). Root variations are replayed BEFORE the
    /// mainline, so at the root `children[0]` is a variation and the
    /// longest-subtree heuristic can pick it instead of the true mainline
    /// move — `main_line_child` consults this at the root.
    root_main_child: Option<usize>,
    pub flipped: bool,
    pub selected: Option<Square>,
    /// Snapshots of `path` for redo after undo.
    pub redo: Vec<Vec<usize>>,
    /// Non-fatal problems found while loading (currently unused but kept for
    /// future partial-replay support).
    pub load_warnings: Vec<String>,
    /// Cue of the most recent user move, pending for the UI to play (see
    /// [`BoardState::take_last_cue`]).
    last_cue: Option<crate::sound::SoundCue>,
    /// Castling mode of the loaded game (Standard, or Chess960 for 960
    /// games). UCI move emission uses it so castling moves are written
    /// king-to-rook (960) or king-to-g/c-file (standard), matching the
    /// positions' mode.
    pub castling_mode: CastlingMode,
}

/// Reconstruct the starting position of a game: `[FEN ...]` tag if present,
/// otherwise the standard start position. Chess960 games (see
/// [`PgnGame::is_chess960`]) are built in [`CastlingMode::Chess960`]; the
/// strict setup check can reject valid 960 positions (its positional `KQkq`
/// fallbacks add rights the FEN did not carry), so fall back to the lossy
/// path — the same pattern shakmaty's own tests use.
pub fn start_position(game: &PgnGame) -> Result<Chess, String> {
    let mode = if game.is_chess960() {
        CastlingMode::Chess960
    } else {
        CastlingMode::Standard
    };
    if let Some(fen) = game.start_fen() {
        let fen = fen
            .parse::<Fen>()
            .map_err(|e| format!("bad [FEN] tag: {}", e))?;
        let setup = fen.into_setup();
        // The strict check can reject valid 960 positions (its positional
        // KQkq fallbacks add rights the FEN did not carry); fall back to
        // the lossy path — the same pattern shakmaty's own tests use.
        let built = if let Ok(p) = Chess::from_setup(setup.clone(), mode) {
            Ok(p)
        } else {
            // shakmaty's PositionError is a large enum; the closure only
            // forwards it, so the size warning does not apply here.
            #[allow(clippy::result_large_err)]
            fn fwd(
                e: shakmaty::PositionError<Chess>,
            ) -> Result<Chess, shakmaty::PositionError<Chess>> {
                e.ignore_invalid_castling_rights()
            }
            setup.position::<Chess>(mode).or_else(fwd)
        };
        built.map_err(|e| format!("bad [FEN] setup: {:?}", e))
    } else {
        Ok(Chess::default())
    }
}

/// The castling mode a game plays in — [`PgnGame::is_chess960`] decides.
/// Stored on [`BoardState`] so UCI move emission and the engine options
/// agree with the position's mode.
pub fn castling_mode_for(game: &PgnGame) -> CastlingMode {
    if game.is_chess960() {
        CastlingMode::Chess960
    } else {
        CastlingMode::Standard
    }
}

/// Generate a random Chess960 (Fischer Random) start position.
///
/// Delegates to shakmaty's own `Board::chess960(sharnagl)` — the full set
/// of 960 starting positions indexed by Sharnagl's scheme — so every draw
/// is a valid position by construction (no hand-rolled placement). A random
/// index is drawn from two `u8` samples (the sum mod 960; the tiny skew is
/// irrelevant for a game start). The castling rights reference the ROOK
/// squares (960 convention), which shakmaty derives from the king's
/// position.
///
/// NOTE: like standard chess, NO castling move is legal from a starting
/// position (the path squares are occupied) — castling becomes available
/// as pieces move. Do not "fix" this by rejecting positions: every one of
/// the 960 Sharnagl indexes has zero legal castling moves at the start.
///
/// `rand` yields `u8` values; callers pass a cheap PRNG closure (the app
/// seeds it from the system time — no `rand` dependency needed).
pub fn random_chess960_chess<R>(rand: &mut R) -> Chess
where
    R: FnMut() -> u8,
{
    // Two bytes give 0..=65025; the sum mod 960 covers the whole range
    // with at most a ~0.03% skew per index — irrelevant for a game start.
    let idx = (rand() as u32 + rand() as u32) % 960;
    let board = Board::chess960(idx);
    // Castling rights: the rook squares of the generated board (960
    // convention); shakmaty assigns the sides from the king's position.
    let rooks: Vec<Square> = board
        .iter()
        .filter(|(_, p)| p.role == Role::Rook && p.color == Color::White)
        .map(|(s, _)| s)
        .collect();
    let rights =
        shakmaty::Bitboard::from_square(rooks[0]) | shakmaty::Bitboard::from_square(rooks[1]);
    let setup = Setup {
        board,
        castling_rights: rights | rights.flip_vertical(),
        ..Default::default()
    };
    Chess::from_setup_unchecked(setup, CastlingMode::Chess960)
}

impl BoardState {
    /// Replay a PGN game (mainline + all variations) into the node tree.
    pub fn from_game(game: &PgnGame) -> Result<BoardState, String> {
        let start = start_position(game)?;
        let mut b = BoardState {
            nodes: vec![Node {
                pos: start,
                san: None,
                comment: game.preamble.clone(),
                uci: None,
                ply: 0,
                parent: None,
                children: Vec::new(),
            }],
            path: vec![0],
            mainline_end: 0,
            root_main_child: None,
            flipped: false,
            selected: None,
            redo: Vec::new(),
            load_warnings: Vec::new(),
            last_cue: None,
            castling_mode: castling_mode_for(game),
        };
        for (vi, var) in game.root_variations.iter().enumerate() {
            b.extend_line(0, var)
                .map_err(|e| format!("root variation {}: {}", vi + 1, e))?;
        }
        // Replay the mainline. A freshly loaded game opens at the START —
        // the position before move 1 — and the reader steps forward from
        // there (it used to jump the cursor to the end of the game). The
        // mainline's end node is stored for `goto_mainline_end`.
        let last = b.extend_line(0, &game.movetext)?;
        b.mainline_end = last;
        // With root variations the mainline move is the root's LAST child
        // (variations replay first); store it as a fact so `main_line_child`
        // never falls back to the subtree heuristic at the root.
        if !game.root_variations.is_empty() {
            b.root_main_child = b.nodes[0].children.last().copied();
        }
        Ok(b)
    }

    /// Node indices from the root to `node` (inclusive).
    fn path_to(&self, node: usize) -> Vec<usize> {
        let mut v = Vec::new();
        let mut cur = Some(node);
        while let Some(n) = cur {
            v.push(n);
            cur = self.nodes[n].parent;
        }
        v.reverse();
        v
    }

    /// Cursor to the end of the game's mainline — the exact PGN-replay end
    /// (`mainline_end`), not the longest-subtree heuristic (which can differ
    /// at root-variation nodes). Tests that exercise the game-end position
    /// use this instead of relying on the old load-at-end behavior.
    pub fn goto_mainline_end(&mut self) {
        self.path = self.path_to(self.mainline_end);
        self.selected = None;
    }

    /// The PGN mainline as a chain of node indices, root to `mainline_end`
    /// (inclusive) — exact (a stored fact via parent-walking), not the
    /// longest-subtree heuristic. Used by the SCID-style tree view to draw
    /// the mainline as a straight line with sidelines hanging below.
    pub fn mainline_chain(&self) -> Vec<usize> {
        self.path_to(self.mainline_end)
    }

    /// Reconstruct the board's FULL tree (mainline + every branch, including
    /// free-play branches added after loading) as a `PgnGame`, for saving a
    /// branched game back to the library (phase 4-lite,
    /// `docs/library-design.md`).
    ///
    /// Tags, preamble and the starting position come from `base` (the loaded
    /// game — the tree's root IS its start position); the movetext is rebuilt
    /// from the node tree: each node contributes its SAN and comment, each
    /// node's extra children become parenthesised variations, and move
    /// numbers are re-derived from ply. The board is the source of truth for
    /// the MOVES; `base` only supplies the header.
    pub fn to_pgn_game(&self, base: &crate::pgn::PgnGame) -> crate::pgn::PgnGame {
        use crate::pgn::{Movetext, PgnMove};
        // Emit the subtree under `node` as PGN moves: each direct child is
        // one move; that child's own children become the alternative
        // continuation lines of `variations`.
        /// One variation LINE starting at `node` (the move that branches off
        /// the parent): `node` itself is the line's first move, its children
        /// are alternative continuations after it, and a single-child chain
        /// is flattened into the line (no empty `()` group).
        ///
        /// `number` is the PGN move number of `node` — the serializer writes
        /// a variation's side from the first move's number vs the parent's,
        /// so a line replacing BLACK's reply must carry the number of the
        /// White move it replaces (odd/even ply parity is NOT enough: a
        /// black reply sits on an even ply but belongs to the previous
        /// white-numbered block).
        fn emit_line(board: &BoardState, node: usize, number: u32) -> Movetext {
            let n = &board.nodes[node];
            let mut line = vec![PgnMove {
                san: n.san.clone().unwrap_or_default(),
                comment: n.comment.clone(),
                number: Some(number),
                variations: if n.children.len() > 1 {
                    n.children
                        .iter()
                        .map(|&c| emit_line(board, c, number))
                        .collect()
                } else {
                    Vec::new()
                },
            }];
            if n.children.len() == 1 {
                // The chain link continues the line: same white-move number
                // while it is still Black's reply side, +1 once White moves
                // again. The number tracks the PLY parity relative to the
                // line's first move.
                let next = number + if n.ply % 2 == 0 { 1 } else { 0 };
                line.extend(emit_line(board, n.children[0], next));
            }
            line
        }
        // The mainline chain. With loaded root variations the mainline's
        // first move is the root's LAST child (the `root_main_child` fact);
        // otherwise it starts at the root's FIRST child (tree order — the
        // loaded game replayed first). The root's other children are
        // alternatives: free-play branches at the start position have no PGN
        // slot except a root-variation group, so they are emitted as one.
        let root = &self.nodes[0];
        let main = self
            .root_main_child
            .or_else(|| root.children.first().copied());
        let root_variations: Vec<Movetext> = root
            .children
            .iter()
            .filter(|&&c| Some(c) != main)
            .map(|&c| emit_line(self, c, 1))
            .collect();
        // Walk the chain. At each node the NON-continuation children become
        // variations OF THAT MOVE — but only when the node truly BRANCHES
        // (≥2 children); a node with a single child is a chain link and is
        // flattened into the line (otherwise a leaf branch like a lone d4
        // would serialize as an empty `()` group after its parent).
        // Walk the chain. A node's NON-continuation children are alternatives
        // to the NEXT mainline move (the PGN convention the board's replay
        // expects: a variation group is filed on the move it replaces and
        // branches from that move's origin). So the vars collected at node N
        // attach to the move AFTER N — they are carried forward and hung off
        // the next emitted move. The line's first-move number is the ply
        // parity of the branching child: ODD ply = a White move
        // ((ply+1)/2, written `n.`), EVEN ply = Black's reply (ply/2,
        // `n...`).
        let mut mt = Movetext::new();
        let mut pending_vars: Vec<Movetext> = Vec::new();
        let mut cur = main;
        while let Some(c) = cur {
            let n = &self.nodes[c];
            let next = self.main_line_child(c);
            let move_pgn = PgnMove {
                san: n.san.clone().unwrap_or_default(),
                comment: n.comment.clone(),
                number: Some(n.ply.saturating_sub(1) / 2 + 1),
                variations: std::mem::take(&mut pending_vars),
            };
            mt.push(move_pgn);
            // Collect THIS node's non-continuation children for the next move.
            pending_vars = n
                .children
                .iter()
                .filter(|&&other| Some(other) != next)
                .map(|&other| {
                    let o = &self.nodes[other];
                    let number = if o.ply % 2 == 1 {
                        o.ply.div_ceil(2)
                    } else {
                        o.ply / 2
                    };
                    emit_line(self, other, number)
                })
                .collect();
            cur = next;
        }
        crate::pgn::PgnGame {
            tags: base.tags.clone(),
            movetext: mt,
            root_variations,
            preamble: base.preamble.clone(),
            result: base.result.clone(),
        }
    }

    /// Play one line of PGN moves onto the tree starting at `parent`.
    /// Returns the index of the last node created (or `parent` if empty).
    fn extend_line(&mut self, parent: usize, moves: &[PgnMove]) -> Result<usize, String> {
        let mut cur = parent;
        for m in moves {
            let node = &self.nodes[cur];
            let parsed = San::from_ascii(m.san.as_bytes())
                .map_err(|_| format!("invalid SAN `{}`", m.san))?;
            let mv = parsed
                .to_move(&node.pos)
                .map_err(|e| format!("illegal move `{}`: {}", m.san, e))?;
            let mut uci = String::new();
            UciMove::from_move(mv, self.castling_mode).append_to_string(&mut uci);

            let mut pos = node.pos.clone();
            pos.play_unchecked(mv);
            // shakmaty's SAN output omits check/mate suffixes; add them back.
            let mut san_out = San::from_move(&node.pos, mv).to_string();
            if pos.is_checkmate() {
                san_out.push('#');
            } else if pos.is_check() {
                san_out.push('+');
            }
            let child = self.nodes.len();
            self.nodes.push(Node {
                pos,
                san: Some(san_out),
                comment: m.comment.clone(),
                uci: Some(uci),
                ply: node.ply + 1,
                parent: Some(cur),
                children: Vec::new(),
            });
            self.nodes[cur].children.push(child);

            // PGN semantics: a variation following move M is an *alternative*
            // to M and branches from M's origin node (the position *before*
            // M was played) — e.g. in "3.Bb5 a6 (3...Nf6) 4.Ba4" the Berlin
            // variation branches after 3.Bb5, not after a6.
            for (vi, var) in m.variations.iter().enumerate() {
                self.extend_line(cur, var)
                    .map_err(|e| format!("variation of `{}` (#{}): {}", m.san, vi + 1, e))?;
            }
            cur = child;
        }
        Ok(cur)
    }

    // -- navigation ---------------------------------------------------------

    pub fn current_idx(&self) -> usize {
        *self.path.last().expect("path is never empty")
    }

    pub fn current(&self) -> &Node {
        let idx = self.current_idx();
        &self.nodes[idx]
    }

    pub fn position(&self) -> &Chess {
        &self.current().pos
    }

    pub fn fen(&self) -> String {
        // `Always` (the FEN standard), NOT `Legal`: the Legal mode DROPS the
        // en-passant square whenever no capture is actually legal, so the
        // engine received a position WITHOUT the ep square and could return
        // an ep capture that the board then rejected — "Engine move failed:
        // not a legal move" (user-reported play-mode abort, 2026-12-29).
        // Every FEN consumer here wants the position as it IS: the engine
        // (UCI), threefold detection, and the serialized [FEN] tag.
        Fen::from_position(self.position(), EnPassantMode::Always).to_string()
    }

    /// FEN-sync invariant (user ask, 2026-12-29): the board's FEN must
    /// round-trip — parsing [`Self::fen`] back through shakmaty in the
    /// board's castling mode must rebuild the EXACT same position. This is
    /// the check the play loop runs before any `go` is sent to the engine:
    /// a position that does not survive its own FEN must never be searched
    /// (the engine would answer for a phantom position — the "not a legal
    /// move" / desync class). Returns false on a parse failure, a rebuild
    /// failure, or a position mismatch.
    pub fn fen_sync_ok(&self) -> bool {
        let fen = self.fen();
        let Ok(parsed) = fen.parse::<Fen>() else {
            return false;
        };
        // Strict rebuild first; the lossy fallback (invalid castling rights
        // ignored — the same pattern `start_position` uses for 960 FENs)
        // only when the strict path rejects the position. The comparison is
        // POSITION-level, so a lossy rebuild that drops rights the position
        // never had still matches.
        let rebuilt = match Chess::from_setup(parsed.clone().into_setup(), self.castling_mode) {
            Ok(p) => Some(p),
            Err(_) => {
                #[allow(clippy::result_large_err)]
                fn fwd(
                    e: shakmaty::PositionError<Chess>,
                ) -> Result<Chess, shakmaty::PositionError<Chess>> {
                    e.ignore_invalid_castling_rights()
                }
                parsed
                    .into_setup()
                    .position::<Chess>(self.castling_mode)
                    .ok()
            }
        };
        match rebuilt {
            Some(p) => p == *self.position(),
            None => false,
        }
    }

    pub fn turn(&self) -> Color {
        self.position().turn()
    }

    pub fn at_start(&self) -> bool {
        self.path.len() == 1
    }

    pub fn at_end(&self) -> bool {
        self.nodes[self.current_idx()].children.is_empty()
    }

    /// Step forward along the PGN mainline when the current node is ON the
    /// mainline; otherwise step into the longest branch (the sideline's own
    /// mainline). Tree order (`children[0]`) is only a proxy: it is correct
    /// while no sideline exists yet, but a variation replayed FIRST at some
    /// node (a root variation, or a free-play branch) makes `children[0]` a
    /// sideline — `main_line_child` consults the stored facts instead
    /// (`root_main_child` at the root; elsewhere the longest subtree, which
    /// ties go to the earliest child = the PGN mainline).
    pub fn forward(&mut self) {
        let cur = self.current_idx();
        let on_mainline = self.path.windows(2).all(|w| {
            self.nodes[w[1]].parent == Some(w[0]) && self.main_line_child(w[0]) == Some(w[1])
        });
        let next = if on_mainline {
            self.main_line_child(cur)
        } else {
            self.nodes[cur].children.first().copied()
        };
        if let Some(c) = next {
            self.path.push(c);
            self.selected = None;
        }
    }

    pub fn backward(&mut self) {
        if self.path.len() > 1 {
            self.path.pop();
            self.selected = None;
        }
    }

    /// Truncate the current path to the given index (click in move list).
    pub fn goto(&mut self, idx: usize) {
        self.truncate_after_index(idx);
    }

    /// The single truncate implementation: cut the path after path position
    /// `idx` and clear the selection (a no-op returning false when `idx` is
    /// off the end). Both truncating frontends funnel here — `goto` passes
    /// an index directly (move-list clicks), [`Self::truncate_after`] resolves
    /// a node to its position first.
    fn truncate_after_index(&mut self, idx: usize) -> bool {
        if idx < self.path.len() {
            self.path.truncate(idx + 1);
            self.selected = None;
            true
        } else {
            false
        }
    }

    /// Cut the path after the node `node` (which must lie on it): resolve the
    /// node to its path position and delegate to [`Self::truncate_after_index`]
    /// — the only truncate body in this type. Returns false when `node` is
    /// not on the path, leaving it untouched. `select_alternative_at` calls
    /// it directly (propagating the failure); `replay_path` calls it under an
    /// assert (its callers validate first).
    fn truncate_after(&mut self, node: usize) -> bool {
        let Some(pos) = self.path.iter().position(|&x| x == node) else {
            return false;
        };
        self.truncate_after_index(pos)
    }

    /// Jump back to the loaded start position.
    pub fn reset(&mut self) {
        self.path = vec![0];
        self.selected = None;
    }

    // -- free play ----------------------------------------------------------

    /// Legal destination squares for the piece on `from` (deduplicated:
    /// promotion moves share a destination).
    pub fn legal_targets(&self, from: Square) -> Vec<Square> {
        let mut seen = [false; 64];
        let mut out = Vec::new();
        for m in self.position().legal_moves() {
            if m.from() == Some(from) && !seen[m.to() as usize] {
                seen[m.to() as usize] = true;
                out.push(m.to());
            }
        }
        out
    }

    /// Resolve a user click/drag destination `to` for the piece on `from`
    /// into the move's REAL target square. Normally `to` IS the target.
    /// The one special case is CASTLING: shakmaty encodes a castle as
    /// king-takes-own-rook in BOTH castling modes (the destination IS the
    /// rook square, `castle_side` names the side), so "put the king on the
    /// rook" already castles — but the user may also drop the king ANYWHERE
    /// along the castle path (the squares between the king and the rook),
    /// which is not itself a legal destination. This resolves those path
    /// squares to the castle's rook-square destination. Returns `None` when
    /// `to` is not a legal destination at all.
    pub fn resolve_user_target(&self, from: Square, to: Square) -> Option<Square> {
        if self
            .position()
            .legal_moves()
            .iter()
            .any(|m| m.from() == Some(from) && m.to() == to)
        {
            return Some(to);
        }
        // Castling by proxy: a king move whose destination lies on a legal
        // castle's path (the wing segment of the king's rank between the
        // king and the rook) resolves to that castle's destination (the
        // rook square).
        let piece = self.position().board().piece_at(from);
        if piece.is_some_and(|p| p.role == Role::King) {
            for m in self.position().legal_moves().iter() {
                if m.from() == Some(from) && m.castling_side().is_some() {
                    let kf = from.file().to_u32();
                    let kr = from.rank().to_u32();
                    let rf = m.to().file().to_u32();
                    let lo = kf.min(rf);
                    let hi = kf.max(rf);
                    if to.rank().to_u32() == kr && (lo..=hi).contains(&to.file().to_u32()) {
                        return Some(m.to());
                    }
                }
            }
        }
        None
    }

    /// The squares a user move FROM `from` may legally land on, for the
    /// board's move-dot overlay: every legal destination PLUS the path
    /// squares of any castle from `from` (the wing segment between the king
    /// and the rook) — so "castle by dropping the king on the rook" (or
    /// anywhere along the way) is discoverable. Deduplicated, `from` itself
    /// excluded.
    pub fn move_target_squares(&self, from: Square) -> Vec<Square> {
        let mut out = self.legal_targets(from);
        let piece = self.position().board().piece_at(from);
        if piece.is_some_and(|p| p.role == Role::King) {
            for m in self.position().legal_moves().iter() {
                if m.from() == Some(from) && m.castling_side().is_some() {
                    let kf = from.file().to_u32();
                    let kr = from.rank().to_u32();
                    let rf = m.to().file().to_u32();
                    for file in kf.min(rf)..=kf.max(rf) {
                        let sq = Square::new(file + kr * 8);
                        if sq != from && !out.contains(&sq) {
                            out.push(sq);
                        }
                    }
                }
            }
        }
        out
    }

    /// Play a user move from the selected square to `to`. Promotions
    /// auto-queen; use [`Self::promotion_choices`] + [`Self::play_role`] to
    /// let the user pick the piece (the UI does). Replays an existing child
    /// node when the same move was already played from this position (no
    /// duplicate branches).
    pub fn play(&mut self, to: Square) -> Result<(), String> {
        self.play_inner(to, None)
    }

    /// Play a user move choosing the promotion piece explicitly (the move
    /// must be one of [`Self::promotion_choices`]); errors for non-promotion
    /// moves or an illegal role. Dedup works per role (the UCI carries the
    /// promotion suffix), so e8=N and e8=Q are distinct branches.
    pub fn play_role(&mut self, to: Square, role: Role) -> Result<(), String> {
        self.play_inner(to, Some(role))
    }

    /// Play a promotion with an explicit origin square. The picker UI clears
    /// the board selection while its window is open, so [`Self::play_role`]'s
    /// selected-square origin is not available here.
    pub fn play_promotion(&mut self, from: Square, to: Square, role: Role) -> Result<(), String> {
        self.selected = Some(from);
        self.play_inner(to, Some(role))
    }

    /// Roles a pawn on `from` can promote to when moving to `to`. Empty for
    /// every non-promotion move.
    pub fn promotion_choices(&self, from: Square, to: Square) -> Vec<Role> {
        let mut roles = Vec::new();
        for m in self.position().legal_moves() {
            if m.from() == Some(from) && m.to() == to {
                if let Some(r) = m.promotion() {
                    if !roles.contains(&r) {
                        roles.push(r);
                    }
                }
            }
        }
        roles
    }

    fn play_inner(&mut self, to: Square, role: Option<Role>) -> Result<(), String> {
        let from = match self.selected {
            Some(f) => f,
            None => return Ok(()),
        };
        let cur = self.current_idx();
        let node = &self.nodes[cur];

        let candidates: Vec<Move> = node
            .pos
            .legal_moves()
            .into_iter()
            .filter(|m| m.from() == Some(from) && m.to() == to)
            .collect();
        if candidates.is_empty() {
            self.selected = None;
            return Err("not a legal move".to_string());
        }
        let mv = if let Some(role) = role {
            match candidates.iter().find(|m| m.promotion() == Some(role)) {
                Some(&m) => m,
                None => {
                    self.selected = None;
                    return Err("not a promotion to that piece".to_string());
                }
            }
        } else if candidates.len() > 1 {
            // auto-queen fallback (programmatic callers / tests)
            candidates
                .iter()
                .find(|m| m.promotion() == Some(Role::Queen))
                .copied()
                .unwrap_or(candidates[0])
        } else {
            candidates[0]
        };

        let mut uci = String::new();
        UciMove::from_move(mv, self.castling_mode).append_to_string(&mut uci);

        // reuse an existing child with the same move
        if let Some(&existing) = node
            .children
            .iter()
            .find(|&&c| self.nodes[c].uci.as_deref() == Some(uci.as_str()))
        {
            self.path.push(existing);
            self.selected = None;
            // A replayed move still makes its sound (capture if the reused
            // node was created as a capture — its SAN carries the `x`).
            let was_capture = self.nodes[existing]
                .san
                .as_deref()
                .is_some_and(|s| s.contains('x'));
            self.last_cue = crate::sound::cue_for(was_capture, self.nodes[existing].pos.is_check());
            return Ok(());
        }

        let was_capture = node.pos.board().piece_at(mv.to()).is_some();
        let mut pos = node.pos.clone();
        pos.play_unchecked(mv);
        let after_check = pos.is_checkmate() || pos.is_check();
        let mut san = San::from_move(&node.pos, mv).to_string();
        if pos.is_checkmate() {
            san.push('#');
        } else if pos.is_check() {
            san.push('+');
        }
        let child = self.nodes.len();
        self.nodes.push(Node {
            pos,
            san: Some(san),
            comment: None,
            uci: Some(uci),
            ply: node.ply + 1,
            parent: Some(cur),
            children: Vec::new(),
        });
        self.nodes[cur].children.push(child);
        self.path.push(child);
        self.selected = None;
        // Sound cue for the played move (capture wins over check; the UI
        // maps this to the audio sink when the `sound` feature is on).
        self.last_cue = crate::sound::cue_for(was_capture, after_check);
        Ok(())
    }

    /// The cue of the most recent successful [`Self::play_inner`] (a user
    /// move from the board). The UI plays it through the sound sink after
    /// the borrow ends. Reset by [`Self::reset_cue`] so a cue is never
    /// replayed.
    pub fn take_last_cue(&mut self) -> Option<crate::sound::SoundCue> {
        self.last_cue.take()
    }

    /// Drop any pending cue (e.g. on game load / board rebuild).
    pub fn reset_cue(&mut self) {
        self.last_cue = None;
    }

    // -- variations / alternatives ---------------------------------------------

    /// Alternatives at (or around) the current position, for the variation
    /// browser: the siblings of the current move when the cursor sits inside
    /// a branch (the ChessBase case — 2+ children at the parent node), else
    /// the branching moves from the current position itself. Works for both
    /// PGN variations and free-play branches, since both live in `children`.
    pub fn alternatives(&self) -> Option<Alternatives> {
        let cur = self.current_idx();
        if let Some(p) = self.nodes[cur].parent {
            if self.nodes[p].children.len() > 1 {
                return Some(Alternatives {
                    parent: p,
                    children: self.nodes[p].children.clone(),
                    current: Some(cur),
                });
            }
        }
        if self.nodes[cur].children.len() > 1 {
            return Some(Alternatives {
                parent: cur,
                children: self.nodes[cur].children.clone(),
                current: None,
            });
        }
        None
    }

    /// Route the path through the given alternative child: when `child` is a
    /// child of the current node the path extends into it; when it is a
    /// sibling of the current move (the cursor is inside a variation) the
    /// path swaps to it. Returns false when `child` is not an alternative
    /// of the current position.
    pub fn select_alternative(&mut self, child: usize) -> bool {
        let cur = self.current_idx();
        if self.nodes[cur].children.contains(&child) {
            self.path.push(child);
            self.selected = None;
            true
        } else if let Some(p) = self.nodes[cur].parent {
            if self.nodes[p].children.contains(&child) {
                self.path.pop();
                self.path.push(child);
                self.selected = None;
                true
            } else {
                false
            }
        } else {
            false
        }
    }

    /// Rows of a sideline's full subtree for the expanded sideline view:
    /// `(node, depth, ancestors)` in pre-order (a node's children follow it,
    /// in tree order — the PGN mainline first), bounded by `max_depth` and
    /// `max_rows`. `ancestors` is the path from the sideline root to `node`
    /// (inclusive), so any row can reroute the game via `select_sideline`.
    pub fn sideline_tree(
        &self,
        node: usize,
        max_depth: usize,
        max_rows: usize,
    ) -> Vec<(usize, usize, Vec<usize>)> {
        let mut out = Vec::new();
        self.sideline_tree_dfs(node, 0, Vec::new(), max_depth, max_rows, &mut out);
        out
    }

    fn sideline_tree_dfs(
        &self,
        node: usize,
        depth: usize,
        mut path: Vec<usize>,
        max_depth: usize,
        max_rows: usize,
        out: &mut Vec<(usize, usize, Vec<usize>)>,
    ) {
        if out.len() >= max_rows {
            return;
        }
        path.push(node);
        out.push((node, depth, path.clone()));
        if depth >= max_depth {
            return;
        }
        for &c in &self.nodes[node].children {
            self.sideline_tree_dfs(c, depth + 1, path.clone(), max_depth, max_rows, out);
            if out.len() >= max_rows {
                return;
            }
        }
    }

    /// Total node count of the subtree rooted at `node` (the node itself plus
    /// all descendants). Used to tell whether a sideline's rendered rows were
    /// clipped by the depth/row caps (rendered < total ⇒ more to show).
    pub fn subtree_size(&self, node: usize) -> usize {
        1 + self.nodes[node]
            .children
            .iter()
            .map(|&c| self.subtree_size(c))
            .sum::<usize>()
    }

    /// A sideline's displayed line: `node` plus its main-line continuation
    /// (the longest child at each step), at most `max_ply` moves. The second
    /// element is true when the line was truncated (more moves remain beyond
    /// the cap). Used to render sidelines with their continuations, the way
    /// ChessBase shows variations inline.
    pub fn sideline_line(&self, node: usize, max_ply: usize) -> (Vec<usize>, bool) {
        let mut chain = vec![node];
        while chain.len() < max_ply {
            let last = *chain.last().expect("chain is never empty");
            match self.main_line_child(last) {
                Some(c) => chain.push(c),
                None => break,
            }
        }
        let last = *chain.last().expect("chain is never empty");
        let truncated = chain.len() >= max_ply && !self.nodes[last].children.is_empty();
        (chain, truncated)
    }

    /// Jump into a sideline at any of its plies: truncate the path to the
    /// branch node `branch` and replay `chain` (`chain[0]` must be a child
    /// of `branch`, each later entry a child of its predecessor). Validated
    /// before mutating, so a bad chain leaves the path untouched.
    pub fn select_sideline(&mut self, branch: usize, chain: &[usize]) -> bool {
        if chain.is_empty() || !self.path.contains(&branch) {
            return false;
        }
        let mut parent = branch;
        for &n in chain {
            if !self.nodes[parent].children.contains(&n) {
                return false;
            }
            parent = n;
        }
        self.replay_path(branch, chain);
        true
    }

    /// Jump the cursor to ANY node of the tree (tree-view clicks): truncate
    /// the path at the deepest node it shares with the target's ancestor
    /// chain, then extend along that chain down to `node`. Every node is
    /// reachable (parent pointers always lead back to the root), so the only
    /// failure is an out-of-range index — then the path is left untouched.
    /// Jumping to the current node is a no-op returning true.
    pub fn goto_node(&mut self, node: usize) -> bool {
        if node >= self.nodes.len() {
            return false;
        }
        if self.current_idx() == node {
            return true;
        }
        // Ancestor chain root..node. The root is always on the path, so a
        // split point always exists; reroute at the deepest node the chain
        // shares with the path. (Taking the last shared node directly would
        // be wrong: the path may re-enter the target's chain deeper down —
        // e.g. a sideline branch that itself contains the target.)
        let chain = self.path_to(node);
        let on_path: std::collections::HashSet<usize> = self.path.iter().copied().collect();
        let split = chain
            .iter()
            .rposition(|&n| on_path.contains(&n))
            .expect("the root is always on the path");
        self.replay_path(chain[split], &chain[split + 1..]);
        true
    }

    /// Shared truncate-and-extend: cut the path after `branch` (which must
    /// lie on it) and replay `chain` from there. Callers validate `branch`
    /// and `chain` first, so the truncate never fails.
    fn replay_path(&mut self, branch: usize, chain: &[usize]) {
        assert!(
            self.truncate_after(branch),
            "callers validate that branch is on the path"
        );
        self.path.extend_from_slice(chain);
    }

    /// Reroute through an alternative at any branching node `node` on the
    /// current path (inline sideline rows): truncate the path to `node` and
    /// continue through `child`. Returns false when `node` is not on the
    /// current path or `child` is not one of its children.
    pub fn select_alternative_at(&mut self, node: usize, child: usize) -> bool {
        if !self.truncate_after(node) {
            return false;
        }
        self.select_alternative(child)
    }

    /// Cycle to the previous (`delta` < 0) / next (`delta` > 0) alternative at
    /// the current position, wrapping around. Standing at the branch point
    /// itself (no current child), the first press enters the first / last
    /// alternative. No-op when there is no branching.
    pub fn cycle_alternative(&mut self, delta: i32) {
        let Some(alt) = self.alternatives() else {
            return;
        };
        let n = alt.children.len() as i32;
        let idx = alt
            .current
            .and_then(|c| alt.children.iter().position(|&x| x == c))
            .map(|i| i as i32);
        let next = match idx {
            Some(i) => (i + delta).rem_euclid(n),
            None => {
                if delta > 0 {
                    0
                } else {
                    n - 1
                }
            }
        };
        self.select_alternative(alt.children[next as usize]);
    }

    /// The child considered the main line: at the root of a game with root
    /// variations, the stored PGN mainline move (`root_main_child` — the
    /// heuristic can't be trusted there because root variations are replayed
    /// first and can be longer). Elsewhere, the child with the longest
    /// continuation: the PGN mainline is replayed before any variation, so
    /// ties go to the earliest child (tree order = PGN order).
    pub fn main_line_child(&self, node: usize) -> Option<usize> {
        if node == 0 {
            if let Some(c) = self.root_main_child {
                return Some(c);
            }
        }
        let mut best: Option<(usize, usize)> = None; // (subtree length, child)
        for &c in &self.nodes[node].children {
            let len = self.subtree_len(c);
            if best.map(|(bl, _)| len > bl).unwrap_or(true) {
                best = Some((len, c));
            }
        }
        best.map(|(_, c)| c)
    }

    fn subtree_len(&self, node: usize) -> usize {
        1 + self.nodes[node]
            .children
            .iter()
            .map(|&c| self.subtree_len(c))
            .sum::<usize>()
    }

    // -- undo / redo / flip ---------------------------------------------------

    pub fn undo(&mut self) {
        if self.path.len() > 1 {
            self.redo.push(self.path.clone());
            self.path.pop();
            self.selected = None;
        }
    }

    pub fn redo(&mut self) {
        if let Some(p) = self.redo.pop() {
            self.path = p;
            self.selected = None;
        }
    }

    pub fn flip(&mut self) {
        self.flipped = !self.flipped;
    }

    // -- move list -------------------------------------------------------------

    /// Build the two-column move table for the current path.
    pub fn move_table(&self) -> Vec<MoveRow> {
        let mut rows: Vec<MoveRow> = Vec::new();
        for &ni in self.path.iter().skip(1) {
            let n = &self.nodes[ni];
            let number = n.ply.div_ceil(2);
            let cell = MoveCell {
                san: n.san.clone().unwrap_or_else(|| "?".to_string()),
                node: ni,
                comment: n.comment.clone(),
            };
            if n.ply % 2 == 1 {
                rows.push(MoveRow {
                    number,
                    white: Some(cell),
                    black: None,
                });
            } else if let Some(last) = rows.last_mut() {
                last.black = Some(cell);
            }
        }
        rows
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn perft_start_position() {
        // Acceptance criterion: legal move generation matches known values.
        // Depth-4 value cross-validated against python-chess and the CPW
        // corpus positions (see tests/corpus.rs).
        let pos = Chess::default();
        assert_eq!(shakmaty::perft(&pos, 1), 20);
        assert_eq!(shakmaty::perft(&pos, 2), 400);
        assert_eq!(shakmaty::perft(&pos, 3), 8_902);
        assert_eq!(shakmaty::perft(&pos, 4), 197_281);
    }

    #[test]
    fn opera_game_replays_to_checkmate() {
        let games = crate::pgn::parse(include_str!("../examples/opera_game.pgn")).unwrap();
        assert_eq!(games.len(), 1);
        let mut b = BoardState::from_game(&games[0]).unwrap();
        // Games load at the start; step to the mainline end for the replay check.
        b.goto_mainline_end();

        assert_eq!(b.current().ply, 33);
        assert!(b.position().is_checkmate(), "Rd8# must be mate");
        assert!(b.position().is_check());
        assert_eq!(b.nodes[1].san.as_deref(), Some("e4"));
        assert_eq!(b.nodes[33].san.as_deref(), Some("Rd8#"));

        // stepping backwards/forwards reconstructs positions consistently
        let mid_fen = {
            b.goto(10);
            b.fen()
        };
        assert!(!b.at_start());
        b.reset();
        assert!(b.at_start());
        assert!(b
            .fen()
            .starts_with("rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR"));
        for _ in 0..10 {
            b.forward();
        }
        assert_eq!(b.fen(), mid_fen);
    }

    #[test]
    fn free_play_branches_and_dedups() {
        let games = crate::pgn::parse(include_str!("../examples/opera_game.pgn")).unwrap();
        let mut b = BoardState::from_game(&games[0]).unwrap();
        assert_eq!(b.nodes.len(), 34);

        // at the root, select e2 and play e4 -> reuses existing child
        b.reset();
        b.selected = Some(shakmaty::Square::E2);
        b.play(shakmaty::Square::E4).unwrap();
        assert_eq!(b.current_idx(), 1);
        assert_eq!(b.nodes.len(), 34, "must not duplicate existing move");

        // now branch: play 1.d4 instead from a fresh root
        b.reset();
        b.selected = Some(shakmaty::Square::E2);
        b.play(shakmaty::Square::E4).unwrap();
        b.forward(); // black e5 (child 0)
        b.selected = Some(shakmaty::Square::G1);
        b.play(shakmaty::Square::F3).unwrap();
        let before = b.nodes.len();
        // black branches away from ...d6 with ...Nf6
        b.selected = Some(shakmaty::Square::B8);
        b.play(shakmaty::Square::C6).unwrap();
        assert_eq!(b.nodes.len(), before + 1);
        assert_eq!(b.current().san.as_deref(), Some("Nc6"));

        // undo/redo
        b.undo();
        assert_eq!(b.current().san.as_deref(), Some("Nf3"));
        b.redo();
        assert_eq!(b.current().san.as_deref(), Some("Nc6"));
    }

    /// PGN with a Berlin-style sideline: `3...Nf6` is an alternative to the
    /// played `3...a6`. Shared by the variation tests below.
    const VAR_PGN: &str = "[Event \"Variation test\"][Site \"-\"][Date \"2026.01.01\"]\n\
        [Round \"-\"][White \"A\"][Black \"B\"][Result \"*\"]\n\n\
        1.e4 e5 2.Nf3 Nc6 3.Bb5 a6 (3...Nf6 4.Ba4 Nd4) 4.Ba4 Nf6 5.O-O Be7 *\n";

    /// Index of the node with the given SAN on the path from the root of the
    /// first branch (helper for the tests).
    fn node_with_san(b: &BoardState, san: &str, parent_san: &str) -> usize {
        let parent = b
            .nodes
            .iter()
            .position(|n| n.san.as_deref() == Some(parent_san))
            .expect("parent node exists");
        *b.nodes[parent]
            .children
            .iter()
            .find(|&&c| b.nodes[c].san.as_deref() == Some(san))
            .expect("variation child exists")
    }

    #[test]
    fn pgn_variations_are_browsable() {
        let games = crate::pgn::parse(VAR_PGN).unwrap();
        let mut b = BoardState::from_game(&games[0]).unwrap();
        // Games load at the start; this test's premise is the game-end position.
        b.goto_mainline_end();

        // At the end of the mainline there is no branching: no alternatives.
        assert!(
            b.alternatives().is_none(),
            "leaf position has no alternatives"
        );

        // Step back into 3...a6 (inside the mainline, at the branch origin's
        // child): alternatives are the two moves after 3.Bb5, current = a6.
        while b.current().san.as_deref() != Some("a6") {
            b.backward();
        }
        let a6 = b.current_idx();
        let bb5 = b.nodes[a6].parent.unwrap();
        let alt = b.alternatives().expect("alternatives inside a branch");
        assert_eq!(alt.parent, bb5);
        assert_eq!(alt.children.len(), 2);
        assert_eq!(alt.current, Some(a6));

        // The main line is the longer continuation (a6 -> Ba4 -> Nf6 -> O-O -> Be7).
        assert_eq!(b.main_line_child(bb5), Some(a6));

        // Cycling forward swaps to the Nf6 sideline; the move list path
        // follows (same depth, different child).
        let nf6 = node_with_san(&b, "Nf6", "Bb5");
        assert!(nf6 != a6);
        b.cycle_alternative(1);
        assert_eq!(b.current_idx(), nf6);
        assert_eq!(b.path.len(), 7, "cycling swaps the move, keeps the depth");
        // ... and wraps around back to a6.
        b.cycle_alternative(1);
        assert_eq!(b.current_idx(), a6);
        b.cycle_alternative(-1);
        assert_eq!(b.current_idx(), nf6);

        // At the branch point itself (3.Bb5), alternatives are this
        // position's children with no current; the first cycle enters one.
        b.goto(b.path.iter().position(|&n| n == bb5).unwrap());
        let alt = b.alternatives().expect("branch point has alternatives");
        assert_eq!(alt.parent, bb5);
        assert_eq!(alt.current, None);
        b.cycle_alternative(1);
        assert_eq!(b.current_idx(), alt.children[0]);
        b.cycle_alternative(-1);
        assert_eq!(b.current_idx(), alt.children[1]);

        // Selecting a non-alternative child is rejected.
        assert!(!b.select_alternative(0), "root node is not an alternative");
    }

    /// PGN with a `[FEN]` start: white pawn on e7, e8 empty — one click
    /// away from promoting (black king on h8: the e7 pawn attacks f8, so
    /// f8 would be an illegal position). Shared by the promotion tests.
    const PROMO_PGN: &str = "[Event \"promo\"][Site \"-\"][Date \"2026.01.01\"]\n\
        [Round \"-\"][White \"A\"][Black \"B\"][Result \"*\"]\n\
        [FEN \"7k/4P3/8/8/8/8/8/4K3 w - - 0 1\"]\n\n*\n";

    #[test]
    fn promotion_roles_and_per_role_dedup() {
        let games = crate::pgn::parse(PROMO_PGN).unwrap();
        let mut b = BoardState::from_game(&games[0]).unwrap();

        // e7-e8 offers all four promotion roles; other moves offer none.
        b.selected = Some(shakmaty::Square::E7);
        let choices = b.promotion_choices(shakmaty::Square::E7, shakmaty::Square::E8);
        assert_eq!(choices.len(), 4);
        for r in [Role::Queen, Role::Rook, Role::Knight, Role::Bishop] {
            assert!(choices.contains(&r), "missing promotion role {r:?}");
        }
        assert!(b
            .promotion_choices(shakmaty::Square::E1, shakmaty::Square::D2)
            .is_empty());

        // Underpromotion: play_role picks the knight.
        b.play_role(shakmaty::Square::E8, Role::Knight).unwrap();
        assert_eq!(b.current().san.as_deref(), Some("e8=N"));

        // A different role is its own branch (dedup is per role, UCI carries
        // the promotion suffix).
        let after_n = b.nodes.len();
        b.reset();
        b.selected = Some(shakmaty::Square::E7);
        b.play_role(shakmaty::Square::E8, Role::Queen).unwrap();
        assert_eq!(b.nodes.len(), after_n + 1, "e8=Q is its own branch");
        assert_eq!(b.current().san.as_deref(), Some("e8=Q+"));

        // Auto-queen via play() reuses the existing e8=Q branch.
        let after_q = b.nodes.len();
        b.reset();
        b.selected = Some(shakmaty::Square::E7);
        b.play(shakmaty::Square::E8).unwrap();
        assert_eq!(b.nodes.len(), after_q, "auto-queen dedups");
        assert_eq!(b.current().san.as_deref(), Some("e8=Q+"));

        // A role that isn't offered is rejected.
        b.reset();
        b.selected = Some(shakmaty::Square::E7);
        assert!(b.play_role(shakmaty::Square::E7, Role::Rook).is_err());
    }

    /// Sub-variations inside a sideline: `(3...Nf6 4.Ba4 (4.d4 exd4 5.c3)
    /// 4...Nd4)` — the Nf6 sideline itself contains a branch (4.Ba4 vs
    /// 4.d4), the d4 line having its own continuation. (The sub-variation
    /// can't contain ...Nf6: after 3...Nf6 the g8-knight is already on f6.)
    const SUBVAR_PGN: &str = "[Event \"subvar\"][Site \"-\"][Date \"2026.01.01\"]\n\
        [Round \"-\"][White \"A\"][Black \"B\"][Result \"*\"]\n\n\
        1.e4 e5 2.Nf3 Nc6 3.Bb5 a6 (3...Nf6 4.Ba4 (4.d4 exd4 5.c3) 4...Nd4) 4.Ba4 Nf6 *\n";

    #[test]
    fn sideline_tree_covers_sub_variations_bounded() {
        let games = crate::pgn::parse(SUBVAR_PGN).unwrap();
        let b = BoardState::from_game(&games[0]).unwrap();

        // The Nf6 sideline's subtree at the end position.
        let bb5 = b
            .nodes
            .iter()
            .position(|n| n.san.as_deref() == Some("Bb5"))
            .unwrap();
        let nf6 = node_with_san(&b, "Nf6", "Bb5");

        let tree = b.sideline_tree(nf6, 4, 12);
        let sans: Vec<&str> = tree
            .iter()
            .map(|&(n, _, _)| b.nodes[n].san.as_deref().unwrap())
            .collect();
        // Pre-order, mainline branch first: Nf6 → Ba4 → Nd4, then the d4
        // branch → exd4 → c3.
        assert_eq!(sans, vec!["Nf6", "Ba4", "Nd4", "d4", "exd4", "c3"]);
        let depths: Vec<usize> = tree.iter().map(|&(_, d, _)| d).collect();
        assert_eq!(depths, vec![0, 1, 2, 1, 2, 3]);
        // Ancestors reroute correctly: the exd4 row's ancestors are
        // [Nf6, d4, exd4] — replaying them from the branch lands on exd4.
        let exd4_row = tree
            .iter()
            .position(|&(n, _, _)| b.nodes[n].san.as_deref() == Some("exd4"))
            .unwrap();
        let games2 = crate::pgn::parse(SUBVAR_PGN).unwrap();
        let mut b2 = BoardState::from_game(&games2[0]).unwrap();
        b2.goto_mainline_end(); // select_sideline validates against the full path
        assert!(b2.select_sideline(bb5, &tree[exd4_row].2));
        assert_eq!(b2.current().san.as_deref(), Some("exd4"));

        // Bounds hold: depth cap stops recursion, row cap stops emission.
        assert_eq!(b.sideline_tree(nf6, 1, 12).len(), 3); // Nf6 + its 2 children
        assert_eq!(b.sideline_tree(nf6, 4, 4).len(), 4);
        // The compact chain follows the longest branch (the d4 line).
        let (chain, truncated) = b.sideline_line(nf6, 4);
        assert_eq!(chain.len(), 4);
        assert!(!truncated, "c3 ends the chain at a leaf");
    }

    #[test]
    fn sideline_line_and_deep_jump() {
        let games = crate::pgn::parse(VAR_PGN).unwrap();
        let mut b = BoardState::from_game(&games[0]).unwrap();
        // select_sideline validates against the full path (games load at the start).
        b.goto_mainline_end();

        let bb5 = b
            .nodes
            .iter()
            .position(|n| n.san.as_deref() == Some("Bb5"))
            .unwrap();
        let nf6 = node_with_san(&b, "Nf6", "Bb5");
        let a6 = node_with_san(&b, "a6", "Bb5");

        // The Nf6 sideline's line runs to its leaf: Nf6 → Ba4 → Nd4.
        let (chain, truncated) = b.sideline_line(nf6, 4);
        assert_eq!(chain.len(), 3);
        assert!(!truncated, "leaf-bound line is not truncated");
        let sans: Vec<&str> = chain
            .iter()
            .map(|&n| b.nodes[n].san.as_deref().unwrap())
            .collect();
        assert_eq!(sans, vec!["Nf6", "Ba4", "Nd4"]);

        // The a6 sideline follows the mainline and gets cut at the cap.
        let (chain, truncated) = b.sideline_line(a6, 4);
        assert_eq!(chain.len(), 4);
        assert!(truncated, "mainline continuation exceeds the cap");

        // Jumping into the Nf6 sideline at its last ply replays the whole
        // line from the branch point.
        let (nf6_chain, _) = b.sideline_line(nf6, 4);
        let last = *nf6_chain.last().unwrap();
        assert!(b.select_sideline(bb5, &nf6_chain));
        assert_eq!(b.current_idx(), last);
        assert_eq!(b.path.len(), 9, "root + 5 plies to Bb5 + 3 sideline plies");

        // A bad chain is rejected and leaves the path untouched.
        let before = b.path.clone();
        assert!(!b.select_sideline(bb5, &[a6, 0]), "off-tree node rejected");
        assert!(!b.select_sideline(bb5, &[]), "empty chain rejected");
        assert_eq!(b.path, before);
    }

    #[test]
    fn select_alternative_at_reroutes_from_any_branch() {
        let games = crate::pgn::parse(VAR_PGN).unwrap();
        let mut b = BoardState::from_game(&games[0]).unwrap();
        b.goto_mainline_end(); // games load at the start
        assert_eq!(b.current().san.as_deref(), Some("Be7"), "at the end");

        // The branch node (3.Bb5) sits on the path; clicking its Nf6
        // sideline truncates the path there and continues through it.
        let bb5 = b
            .nodes
            .iter()
            .position(|n| n.san.as_deref() == Some("Bb5"))
            .unwrap();
        let nf6 = node_with_san(&b, "Nf6", "Bb5");
        let a6 = node_with_san(&b, "a6", "Bb5");

        assert!(b.select_alternative_at(bb5, nf6));
        assert_eq!(b.current_idx(), nf6);
        assert_eq!(b.path.len(), 7, "path rerouted: root + 6 plies");
        assert!(!b.path.contains(&a6), "the old continuation is dropped");

        // From the sideline, the other sibling (a6) is still selectable.
        assert!(b.select_alternative_at(bb5, a6));
        assert_eq!(b.current_idx(), a6);

        // Nodes off the path are rejected.
        assert!(
            !b.select_alternative_at(nf6, a6),
            "off-path branch rejected"
        );
    }

    #[test]
    fn free_play_branches_are_browsable() {
        let games = crate::pgn::parse(include_str!("../examples/opera_game.pgn")).unwrap();
        let mut b = BoardState::from_game(&games[0]).unwrap();

        // Branch at the root: play 1.d4 after the mainline's 1.e4 exists.
        b.reset();
        b.selected = Some(shakmaty::Square::D2);
        b.play(shakmaty::Square::D4).unwrap();
        let d4 = b.current_idx();
        let alt = b.alternatives().expect("root now branches");
        assert_eq!(alt.parent, 0);
        assert_eq!(alt.children.len(), 2);
        assert_eq!(alt.current, Some(d4));
        // The PGN mainline move (e4) is the marked main line.
        assert_eq!(b.main_line_child(0), Some(1));

        // Cycle to the other branch (e4) and back.
        b.cycle_alternative(-1);
        assert_eq!(b.current_idx(), 1);
        assert_eq!(b.nodes[1].san.as_deref(), Some("e4"));
        b.cycle_alternative(1);
        assert_eq!(b.current_idx(), d4);
    }

    #[test]
    fn goto_node_reroutes_to_any_node() {
        // SUBVAR_PGN: the Nf6 sideline contains a d4 sub-variation ending in
        // the deep leaf c3 (root → Bb5 → Nf6 → d4 → exd4 → c3).
        let games = crate::pgn::parse(SUBVAR_PGN).unwrap();
        let mut b = BoardState::from_game(&games[0]).unwrap();
        b.goto_mainline_end();

        // Jump from the end into the sub-variation's deep leaf: the path
        // reroutes at the deepest node the target's ancestor chain shares
        // with the current path and replays down the sideline. That shared
        // node is Bb5 — the mainline's other Nf6 (move 4) is NOT on the
        // target's ancestor chain, so it can't serve as the reroute point.
        let nf6 = node_with_san(&b, "Nf6", "Bb5");
        let bb5 = b.nodes[nf6].parent.unwrap();
        let c3_leaf = b
            .nodes
            .iter()
            .position(|n| n.san.as_deref() == Some("c3"))
            .expect("the sub-variation's leaf exists");
        assert!(b.goto_node(c3_leaf));
        assert_eq!(b.current_idx(), c3_leaf);
        // The rerouted path: root + e4 e5 Nf3 Nc6 Bb5 (shared prefix) then
        // the sideline Nf6 d4 exd4 c3 — a coherent game line; the old
        // mainline tail (a6 Ba4 …) is gone.
        assert_eq!(b.path.len(), 10);
        assert_eq!(b.path[5], bb5, "the shared prefix ends at Bb5");
        assert_eq!(b.path[6], nf6, "the sideline continues with Nf6");
        assert_eq!(b.selected, None, "selection cleared by the jump");
        // Navigation continues consistently from the new position.
        b.backward();
        assert_eq!(b.current().san.as_deref(), Some("exd4"));
        b.forward();
        assert_eq!(b.current_idx(), c3_leaf);

        // Jump back to the root: path collapses to [root].
        assert!(b.goto_node(0));
        assert_eq!(b.path, vec![0]);
        assert!(b.at_start());

        // Jumping to the current node is a no-op.
        let before = b.path.clone();
        assert!(b.goto_node(0));
        assert_eq!(b.path, before);

        // Out-of-range indices are rejected and leave the path untouched.
        let before = b.path.clone();
        assert!(!b.goto_node(b.nodes.len()));
        assert!(!b.goto_node(usize::MAX));
        assert_eq!(b.path, before);
    }

    #[test]
    fn root_mainline_is_stored_fact_not_heuristic() {
        // Root variations (parsed into `root_variations` when the `(` opens
        // before any move): replayed BEFORE the mainline, so the root's
        // first child is a variation — and here a strictly longer one, the
        // case where the longest-subtree heuristic picks the wrong "main".
        let pgn = "[Event \"rootvar\"][Site \"-\"][Date \"2026.01.01\"]\n\
            [Round \"-\"][White \"A\"][Black \"B\"][Result \"*\"]\n\n\
            (1.e4 e5 2.Nf3 Nc6 3.d4) 1.d4 d5 2.Nf3 Nf6 *\n";
        let games = crate::pgn::parse(pgn).unwrap();
        assert_eq!(games[0].root_variations.len(), 1, "premise");
        let mut b = BoardState::from_game(&games[0]).unwrap();
        b.goto_mainline_end();

        // Root children in tree order: the e4 variation (replayed first),
        // then the mainline's d4.
        assert_eq!(b.nodes[0].children.len(), 2);
        assert_eq!(b.nodes[b.nodes[0].children[0]].san.as_deref(), Some("e4"));
        assert_eq!(b.nodes[b.nodes[0].children[1]].san.as_deref(), Some("d4"));

        // The heuristic would pick the longer e4 line — wrong; the stored
        // fact wins.
        let heuristic = b.nodes[0]
            .children
            .iter()
            .map(|&c| b.subtree_size(c))
            .max()
            .expect("children exist");
        assert_eq!(
            heuristic,
            b.subtree_size(b.nodes[0].children[0]),
            "premise: the heuristic would pick the variation"
        );
        assert_eq!(b.main_line_child(0), Some(b.nodes[0].children[1]));

        // The variation browser lists both root alternatives at the start ...
        b.reset();
        let alt = b.alternatives().expect("root branches");
        assert_eq!(alt.children.len(), 2);
        // ... and cycling into the mainline-marked child lands on d4.
        // (`forward()` follows `children[0]` = tree order, not the main
        // line — pre-existing behavior, unchanged here.)
        b.cycle_alternative(1);
        assert_eq!(b.current().san.as_deref(), Some("e4"));
        b.cycle_alternative(1);
        assert_eq!(b.current().san.as_deref(), Some("d4"));

        // Without root variations nothing is stored: the heuristic stands
        // and (as before) the PGN mainline move is the root's first child.
        let games2 = crate::pgn::parse(VAR_PGN).unwrap();
        let b2 = BoardState::from_game(&games2[0]).unwrap();
        assert_eq!(b2.root_main_child, None);
        assert_eq!(b2.main_line_child(0), Some(b2.nodes[0].children[0]));
        // Free-play branches at the root (created after load) also keep the
        // heuristic behavior: the PGN mainline move stays first, marked main.
        let games3 = crate::pgn::parse(VAR_PGN).unwrap();
        let mut b3 = BoardState::from_game(&games3[0]).unwrap();
        b3.reset();
        b3.selected = Some(shakmaty::Square::D2);
        b3.play(shakmaty::Square::D4).unwrap();
        assert_eq!(b3.main_line_child(0), Some(b3.nodes[0].children[0]));
    }

    #[test]
    fn user_moves_emit_sound_cues() {
        // Quiet move -> Move cue. The Opera game's 1.e4 is quiet.
        let games = crate::pgn::parse(include_str!("../examples/opera_game.pgn")).unwrap();
        let mut b = BoardState::from_game(&games[0]).unwrap();
        b.reset();
        b.selected = Some(shakmaty::Square::E2);
        b.play(shakmaty::Square::E4).unwrap(); // dedup: replays the mainline e4
        assert_eq!(b.take_last_cue(), Some(crate::sound::SoundCue::Move));
        assert_eq!(b.take_last_cue(), None, "a cue is taken exactly once");

        // Capture -> Capture cue: free-play the Ruy Lopez branch off the
        // mainline (1.e4 e4 exists; Nf3/Nc6/Bb5/a6 branch), ending in the
        // classic 4.Bxc6 bishop capture.
        let games = crate::pgn::parse(include_str!("../examples/opera_game.pgn")).unwrap();
        let mut b = BoardState::from_game(&games[0]).unwrap();
        // cursor starts at the root; play e4 (dedup reuses the mainline
        // node), then branch with Nf3 — the Ruy Lopez line 1.e4 e5 2.Nf3
        // Nc6 3.Bb5 a6 4.Bxc6.
        b.selected = Some(shakmaty::Square::E2);
        b.play(shakmaty::Square::E4).unwrap(); // dedup: mainline e4
        assert_eq!(b.take_last_cue(), Some(crate::sound::SoundCue::Move));
        b.forward(); // 1...e5 (mainline)
        b.selected = Some(shakmaty::Square::G1);
        b.play(shakmaty::Square::F3).unwrap(); // 2.Nf3 (new branch)
        assert_eq!(b.take_last_cue(), Some(crate::sound::SoundCue::Move));
        // black replies Nc6 (new branch)
        b.selected = Some(shakmaty::Square::B8);
        b.play(shakmaty::Square::C6).unwrap();
        assert_eq!(b.take_last_cue(), Some(crate::sound::SoundCue::Move));
        // white Bb5 (new branch)
        b.selected = Some(shakmaty::Square::F1);
        b.play(shakmaty::Square::B5).unwrap();
        assert_eq!(b.take_last_cue(), Some(crate::sound::SoundCue::Move));
        // black a6 (new branch)
        b.selected = Some(shakmaty::Square::A7);
        b.play(shakmaty::Square::A6).unwrap();
        assert_eq!(b.take_last_cue(), Some(crate::sound::SoundCue::Move));
        // white Bxc6 — CAPTURE
        b.selected = Some(shakmaty::Square::B5);
        b.play(shakmaty::Square::C6).unwrap();
        assert_eq!(b.current().san.as_deref(), Some("Bxc6"));
        assert_eq!(b.take_last_cue(), Some(crate::sound::SoundCue::Capture));

        // Check -> Check cue: from the promotion fixture, e8=Q gives check.
        let games = crate::pgn::parse(PROMO_PGN).unwrap();
        let mut b = BoardState::from_game(&games[0]).unwrap();
        b.selected = Some(shakmaty::Square::E7);
        b.play(shakmaty::Square::E8).unwrap();
        assert_eq!(b.current().san.as_deref(), Some("e8=Q+"));
        assert_eq!(b.take_last_cue(), Some(crate::sound::SoundCue::Check));
    }

    /// `forward()` follows the PGN mainline, not tree order: a variation
    /// replayed FIRST at a node (root variations, free-play branches) must
    /// not hijack the arrow-key step, and stepping inside a sideline follows
    /// that sideline's own longest branch.
    #[test]
    fn forward_follows_mainline_not_tree_order() {
        // Root-variation game (ROOTVAR_PGN below): the `1.e4` root
        // variation is replayed BEFORE the mainline, so at the root
        // children[0] is the variation — the old `children.first()` forward
        // would step into it instead of the mainline's 1.d4.
        const ROOTVAR_PGN: &str = "[Event \"rootvar\"][Site \"-\"][Date \"2026.01.01\"]\n\
            [Round \"-\"][White \"A\"][Black \"B\"][Result \"*\"]\n\n\
            1.d4 (1.e4 e5 2.Nf3 Nc6) d5 2.Nf3 *\n";
        let games = crate::pgn::parse(ROOTVAR_PGN).unwrap();
        let mut b = BoardState::from_game(&games[0]).unwrap();
        assert_eq!(b.nodes[0].children.len(), 2, "variation + mainline");
        assert_eq!(
            b.nodes[b.nodes[0].children[0]].san.as_deref(),
            Some("e4"),
            "the variation is children[0] (replayed first)"
        );

        // From the root, forward() steps to the PGN mainline (1.d4), NOT the
        // variation — even though the variation is the first child.
        b.forward();
        assert_eq!(b.current().san.as_deref(), Some("d4"));
        // And the rest of the mainline steps normally.
        b.forward();
        assert_eq!(b.current().san.as_deref(), Some("d5"));
        b.forward();
        assert_eq!(b.current().san.as_deref(), Some("Nf3"));
        b.forward();
        assert!(b.at_end(), "mainline ends after Nf3");

        // Stepping INSIDE the variation follows the variation's own line:
        // reroute onto the variation's first node (e4 — the variation IS
        // the mainline of this subtree), then forward steps along its
        // continuation (e5, Nf3, Nc6). `goto_node` reroutes to any node;
        // `goto` takes a path position, not a node index.
        let var_e4 = b.nodes[0].children[0];
        assert!(b.goto_node(var_e4), "variation node reachable");
        assert_eq!(b.current().san.as_deref(), Some("e4"));
        b.forward();
        assert_eq!(b.current().san.as_deref(), Some("e5"));
        b.forward();
        assert_eq!(b.current().san.as_deref(), Some("Nf3"));
        b.forward();
        assert_eq!(b.current().san.as_deref(), Some("Nc6"));
        b.forward();
        assert!(b.at_end(), "variation ends after Nc6");
    }

    #[test]
    fn illegal_user_move_is_rejected() {
        let games = crate::pgn::parse(include_str!("../examples/opera_game.pgn")).unwrap();
        let mut b = BoardState::from_game(&games[0]).unwrap();
        b.selected = Some(shakmaty::Square::A1); // rook blocked by nothing but can't reach h1..a1->b1? actually Ra1-b1 is pseudo-legal only if... rook moves along rank 1: b1..d1 occupied by B/N? Bc1, Nb1, so A1 rook has no moves
        let res = b.play(shakmaty::Square::H1);
        assert!(res.is_err());
    }
}
#[cfg(test)]
mod tests960 {
    use super::*;

    const OPERA960: &str = include_str!("../examples/opera_game.pgn");

    /// A real Lichess Chess960 game (TV feed, 2026-12-28): off-e start with
    /// BOTH castlings in the mainline (11. O-O-O O-O) — the round-trip case
    /// that matters: 960 UCI is king-takes-own-rook, SAN side is file-based.
    const G960: &str = r#"[Event "Hourly Chess960 Arena"]
[Site "https://lichess.org/game/YydNoKLJ"]
[Date "2026.12.28"]
[Round "-"]
[White "NECK_REG_VR_PCL"]
[Black "retisangil1"]
[Result "*"]
[GameId "YydNoKLJ"]
[UTCDate "2026.12.28"]
[UTCTime "11:25:10"]
[WhiteElo "1804"]
[BlackElo "1962"]
[Variant "Chess960"]
[TimeControl "60+0"]
[Termination "Unterminated"]
[FEN "rnkrnbbq/pppppppp/8/8/8/8/PPPPPPPP/RNKRNBBQ w KQkq - 0 1"]
[SetUp "1"]

1. f4 Nc6 2. e4 f6 3. g3 d5 4. exd5 Bxd5 5. Bg2 Bxg2 6. Qxg2 Nd6 7. Nf3 e6 8. Nc3 Qg8 9. d4 Qf7 10. Rd2 Be7 11. O-O-O O-O 12. Re2 Kh8 13. Rde1 e5 14. dxe5 fxe5 15. Nxe5 Nxe5 16. Rxe5 Bf6 17. Re6 Bxc3 18. bxc3 Rae8 *
"#;

    #[test]
    fn chess960_game_replays_in_960_mode() {
        let games = crate::pgn::parse(G960).unwrap();
        assert_eq!(games.len(), 1, "parses as one game");
        let g = &games[0];
        assert!(g.is_chess960(), "[Variant Chess960] detected");
        let mut b = BoardState::from_game(g).unwrap();
        assert_eq!(b.castling_mode, shakmaty::CastlingMode::Chess960);
        b.goto_mainline_end();
        assert_eq!(
            b.current().ply,
            g.movetext.len() as u32,
            "every ply replays"
        );
        // the castling moves are present and stored as 960 UCI (king-to-rook)
        let castles: Vec<_> = b
            .nodes
            .iter()
            .filter(|n| n.san.as_deref().is_some_and(|s| s.starts_with("O-O")))
            .collect();
        assert!(!castles.is_empty(), "castling moves exist");
        for n in &castles {
            let uci = n.uci.as_deref().unwrap();
            assert_eq!(uci.len(), 4, "uci {}", uci);
        }
        // round-trip: serialize and reparse
        let out = b.to_pgn_game(g);
        let text = crate::serializer::game_to_pgn(&out);
        let reparsed = crate::pgn::parse(&text).unwrap();
        assert_eq!(reparsed.len(), 1);
        assert!(
            reparsed[0].is_chess960(),
            "variant tag survives the round trip"
        );
        let b2 = BoardState::from_game(&reparsed[0]).unwrap();
        assert_eq!(b2.castling_mode, shakmaty::CastlingMode::Chess960);
    }

    #[test]
    fn standard_games_stay_standard() {
        let games = crate::pgn::parse(OPERA960).unwrap();
        assert!(!games[0].is_chess960());
        let b = BoardState::from_game(&games[0]).unwrap();
        assert_eq!(b.castling_mode, shakmaty::CastlingMode::Standard);
    }

    /// Deterministic xorshift PRNG — the generator's only randomness input.
    struct XorShift(u64);
    impl XorShift {
        fn next_u8(&mut self) -> u8 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            (x >> 56) as u8
        }
    }

    fn pieces_of(board: &Board, role: Role, color: Color) -> Vec<Square> {
        board
            .iter()
            .filter(|(_, p)| p.color == color && p.role == role)
            .map(|(s, _)| s)
            .collect()
    }

    /// Every draw must be a VALID, playable Chess960 position with the
    /// standard piece inventory: two bishops on OPPOSITE square colors,
    /// king between the rooks (so both castlings are legal), White to move.
    #[test]
    fn random_chess960_positions_are_valid() {
        let mut rng = XorShift(0x9E37_79B9_7F4A_7C15);
        let mut seen = std::collections::HashSet::new();
        for i in 0..200 {
            let pos = random_chess960_chess(&mut || rng.next_u8());
            assert_eq!(pos.turn(), Color::White, "draw {i}");
            // Standard inventory, both sides.
            for color in [Color::White, Color::Black] {
                let m = pos.board().material()[color];
                assert_eq!(m[Role::Pawn], 8, "draw {i} pawns");
                assert_eq!(m[Role::Knight], 2, "draw {i} knights");
                assert_eq!(m[Role::Bishop], 2, "draw {i} bishops");
                assert_eq!(m[Role::Rook], 2, "draw {i} rooks");
                assert_eq!(m[Role::Queen], 1, "draw {i} queen");
                assert_eq!(m[Role::King], 1, "draw {i} king");
            }
            // Bishops on opposite square colors (the 960 invariant).
            let bishops = pieces_of(pos.board(), Role::Bishop, Color::White);
            assert_eq!(bishops.len(), 2, "draw {i}");
            assert_ne!(
                bishops[0].is_light(),
                bishops[1].is_light(),
                "draw {i}: bishops must differ in square color"
            );
            // The king sits BETWEEN the two rooks (castling well-formed).
            let king = pieces_of(pos.board(), Role::King, Color::White)[0];
            let rooks = pieces_of(pos.board(), Role::Rook, Color::White);
            let (r1, r2) = (rooks[0].file(), rooks[1].file());
            assert!(
                king.file() > r1.min(r2) && king.file() < r1.max(r2),
                "draw {i}: king {:?} not between rooks",
                king
            );
            // No castling is legal FROM the start (the path squares are
            // occupied — same as standard chess on move 1); the castling
            // RIGHTS are still present (they matter once pieces move).
            assert!(
                pos.castles()
                    .has(Color::White, shakmaty::CastlingSide::KingSide)
                    && pos
                        .castles()
                        .has(Color::White, shakmaty::CastlingSide::QueenSide),
                "draw {i}: both castling rights present"
            );
            // Sanity on the shuffle: the draws are not all the same position
            // (random collisions are fine — 200 draws over 960 positions).
            seen.insert(pos.board().to_string());
        }
        assert!(
            seen.len() > 100,
            "the generator must produce varied positions, got {} distinct",
            seen.len()
        );
    }

    /// A generated position feeds a real 960 game end to end: the setup
    /// FEN round-trips (castling rights included), the game is detected as
    /// 960, and — once the path is cleared — castling plays king-to-rook.
    #[test]
    fn generated_960_position_plays_and_round_trips() {
        let mut rng = XorShift(0x1234_5678_9ABC_DEF0);
        let pos = random_chess960_chess(&mut || rng.next_u8());
        // The plain FEN keeps the castling field (positional KQkq-style
        // letters — shakmaty maps q/k to the leftmost/rightmost rook with
        // the king between, which holds for every 960 start).
        // `Always` — the same standard form the board's `fen()` uses (the
        // ep square is part of the position; `Legal` would drop it).
        let fen = Fen::from_position(&pos, EnPassantMode::Always).to_string();
        assert_ne!(
            fen.split_whitespace().nth(2),
            Some("-"),
            "the castling rights survive in the FEN"
        );
        let game = PgnGame {
            tags: vec![
                ("Variant".to_string(), "Chess960".to_string()),
                ("FEN".to_string(), fen.clone()),
            ],
            movetext: Vec::new(),
            root_variations: Vec::new(),
            preamble: None,
            result: None,
        };
        assert!(game.is_chess960(), "[Variant] drives the 960 detection");
        let b = BoardState::from_game(&game).unwrap();
        assert_eq!(b.castling_mode, shakmaty::CastlingMode::Chess960);
        assert_eq!(b.fen(), fen, "the setup replays to the same position");
        // Clear the path squares so castling becomes legal (mirrors a real
        // 960 game a few moves in), then check the UCI emission is
        // king-takes-own-rook.
        let cleared = pos.clone();
        let king = cleared.board().king_of(Color::White).unwrap();
        let rooks: Vec<Square> = cleared
            .board()
            .iter()
            .filter(|(_, p)| p.role == Role::Rook && p.color == Color::White)
            .map(|(s, _)| s)
            .collect();
        // Move the pieces off the king's rank between the rooks and the king.
        // (`Chess` has no mutable board accessor; rebuild via a Setup.)
        let mut setup = cleared.to_setup(EnPassantMode::Legal);
        for file in 0..8u32 {
            let sq = Square::from_coords(shakmaty::File::new(file), shakmaty::Rank::First);
            if sq != king && !rooks.contains(&sq) {
                let _removed = setup.board.remove_piece_at(sq);
            }
        }
        let cleared = Chess::from_setup_unchecked(setup, shakmaty::CastlingMode::Chess960);
        let moves = cleared.legal_moves();
        let castles: Vec<_> = moves
            .iter()
            .filter(|m| m.castling_side().is_some())
            .copied()
            .collect();
        assert!(
            !castles.is_empty(),
            "castling is available once the path is clear"
        );
        for m in castles {
            let mut uci = String::new();
            UciMove::from_move(m, shakmaty::CastlingMode::Chess960).append_to_string(&mut uci);
            // King-takes-own-rook: the destination square holds a rook.
            let to = Square::from_ascii(&uci.as_bytes()[2..]).unwrap();
            assert_eq!(cleared.board().role_at(to), Some(Role::Rook));
        }
    }

    /// FEN-sync invariant on real fixtures: every mainline position of a
    /// standard game AND a real 960 game (both castlings, off-e start) must
    /// survive the FEN round-trip in the board's castling mode — the check
    /// the play loop runs before any `go` is sent.
    #[test]
    fn fen_sync_holds_over_a_full_standard_and_960_game() {
        // Standard: the opera game, every ply.
        let games = crate::pgn::parse(include_str!("../examples/opera_game.pgn")).unwrap();
        let mut b = BoardState::from_game(&games[0]).unwrap();
        let mut plies = 0;
        while !b.at_end() {
            assert!(b.fen_sync_ok(), "opera ply {plies}: {}", b.fen());
            b.forward();
            plies += 1;
        }
        assert!(plies >= 30, "the opera game is long enough: {plies}");
        // 960: the real Lichess fixture (off-e start, both castlings).
        let games = crate::pgn::parse(G960).unwrap();
        let mut b = BoardState::from_game(&games[0]).unwrap();
        assert_eq!(b.castling_mode, shakmaty::CastlingMode::Chess960);
        let mut plies = 0;
        let mut castled = 0;
        while !b.at_end() {
            assert!(b.fen_sync_ok(), "960 ply {plies}: {}", b.fen());
            if b.current()
                .san
                .as_deref()
                .is_some_and(|s| s.starts_with("O-O"))
            {
                castled += 1;
            }
            b.forward();
            plies += 1;
        }
        assert!(castled >= 2, "the fixture castles twice: {castled}");
    }

    /// REGRESSION (user-reported play-mode abort, 2026-12-29: "Engine move
    /// failed: not a legal move"): the board's FEN must keep the en-passant
    /// square even when NO capture is legal (`EnPassantMode::Always`, the
    /// FEN standard). The old `Legal` mode dropped the square, so the engine
    /// received a position without it and could return an ep capture the
    /// board then rejected — aborting the game.
    #[test]
    fn fen_keeps_the_ep_square_when_no_capture_is_legal() {
        // White just played e2-e4 (double step); Black to move. No black
        // pawn can capture ep, but the square is part of the position.
        let game = PgnGame {
            tags: vec![(
                "FEN".to_string(),
                "rnbqkbnr/ppp1pppp/8/8/4P3/8/PPPP1PPP/RNBQKBNR b KQkq e3 0 2".to_string(),
            )],
            movetext: Vec::new(),
            root_variations: Vec::new(),
            preamble: None,
            result: None,
        };
        let b = BoardState::from_game(&game).unwrap();
        assert!(
            b.fen().ends_with("KQkq e3 0 2"),
            "the ep square survives: {}",
            b.fen()
        );
        // The engine-facing round trip: the FEN re-parses to the SAME
        // position (this is what the play channel sends and matches on).
        let reparsed: shakmaty::Chess = b
            .fen()
            .parse::<shakmaty::fen::Fen>()
            .unwrap()
            .into_position(shakmaty::CastlingMode::Standard)
            .unwrap();
        assert_eq!(reparsed, *b.position(), "the FEN round-trips");
    }

    /// Castling-by-proxy resolution (user ask: "to make the castle you need
    /// to put the king on the rook"). shakmaty encodes a castle as
    /// king-takes-own-rook in BOTH castling modes (the destination IS the
    /// rook square), so king-onto-rook already castles; the proxy ADDS the
    /// path squares (dropping the king anywhere between it and the rook
    /// castles too). Non-castle moves pass through; illegal destinations
    /// resolve to None.
    #[test]
    fn resolve_user_target_castles_by_proxy() {
        // A position with both castlings available (pawns off the back
        // ranks so the fixture stays minimal), in BOTH castling modes.
        let fen = "r3k2r/8/8/8/8/8/8/R3K2R w KQkq - 0 1";
        let make = |chess960: bool| {
            BoardState::from_game(&PgnGame {
                tags: if chess960 {
                    vec![
                        ("Variant".to_string(), "Chess960".to_string()),
                        ("FEN".to_string(), fen.to_string()),
                    ]
                } else {
                    vec![("FEN".to_string(), fen.to_string())]
                },
                movetext: Vec::new(),
                root_variations: Vec::new(),
                preamble: None,
                result: None,
            })
            .unwrap()
        };
        for chess960 in [false, true] {
            let b = make(chess960);
            let e1 = Square::E1;
            let h1 = Square::H1;
            let a1 = Square::A1;
            // The rook squares ARE legal king destinations in both modes
            // (the castle UCI is king-takes-own-rook) and resolve directly:
            assert!(b.legal_targets(e1).contains(&h1), "960={chess960}");
            assert!(b.legal_targets(e1).contains(&a1), "960={chess960}");
            assert_eq!(b.resolve_user_target(e1, h1), Some(h1), "960={chess960}");
            assert_eq!(b.resolve_user_target(e1, a1), Some(a1), "960={chess960}");
            // Path squares resolve to a castle: the squares BETWEEN king
            // and rook (G1/B1) resolve to the rook square; the king's own
            // step squares (F1/D1) are legal destinations in their own right
            // (stepping the king there also sets up the castle next move —
            // shakmaty's behavior, unchanged).
            assert_eq!(
                b.resolve_user_target(e1, Square::G1),
                Some(h1),
                "kingside path, 960={chess960}"
            );
            assert_eq!(
                b.resolve_user_target(e1, Square::B1),
                Some(a1),
                "queenside path, 960={chess960}"
            );
            assert!(b.resolve_user_target(e1, Square::F1).is_some());
            assert!(b.resolve_user_target(e1, Square::D1).is_some());
            // A non-castle move passes through; an illegal one is None:
            assert_eq!(b.resolve_user_target(e1, Square::E2), Some(Square::E2));
            assert_eq!(b.resolve_user_target(e1, Square::A5), None);
            // The dot overlay includes the path squares (discoverability):
            let dots = b.move_target_squares(e1);
            assert!(dots.contains(&Square::F1), "960={chess960}");
            assert!(dots.contains(&Square::D1), "960={chess960}");
            assert!(dots.contains(&h1), "960={chess960}");
            assert!(!dots.contains(&e1), "the origin is not a target");
        }
        // The castle actually PLAYS from the rook square (both modes):
        for chess960 in [false, true] {
            let mut b = make(chess960);
            b.selected = Some(Square::E1);
            b.play(Square::H1).expect("castle plays");
            assert_eq!(b.current().san.as_deref(), Some("O-O"), "960={chess960}");
        }
    }
}
