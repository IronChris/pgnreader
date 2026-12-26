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
    CastlingMode, Chess, Color, EnPassantMode, FromSetup, Move, Position, Role, Square,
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
    pub flipped: bool,
    pub selected: Option<Square>,
    /// Snapshots of `path` for redo after undo.
    pub redo: Vec<Vec<usize>>,
    /// Non-fatal problems found while loading (currently unused but kept for
    /// future partial-replay support).
    pub load_warnings: Vec<String>,
}

/// Reconstruct the starting position of a game: `[FEN ...]` tag if present,
/// otherwise the standard start position.
pub fn start_position(game: &PgnGame) -> Result<Chess, String> {
    if let Some(fen) = game.start_fen() {
        let fen = fen
            .parse::<Fen>()
            .map_err(|e| format!("bad [FEN] tag: {}", e))?;
        Chess::from_setup(fen.into_setup(), CastlingMode::Standard)
            .map_err(|e| format!("bad [FEN] setup: {:?}", e))
    } else {
        Ok(Chess::default())
    }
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
            flipped: false,
            selected: None,
            redo: Vec::new(),
            load_warnings: Vec::new(),
        };
        for (vi, var) in game.root_variations.iter().enumerate() {
            b.extend_line(0, var)
                .map_err(|e| format!("root variation {}: {}", vi + 1, e))?;
        }
        // Replay the mainline and leave the cursor at its end.
        let last = b.extend_line(0, &game.movetext)?;
        b.path = b.path_to(last);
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
            UciMove::from_move(mv, CastlingMode::Standard).append_to_string(&mut uci);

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
        Fen::from_position(self.position(), EnPassantMode::Legal).to_string()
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

    /// Follow the first child (mainline preference: PGN mainline is built
    /// first, so `children[0]` is the mainline move when no branching
    /// happened yet).
    pub fn forward(&mut self) {
        let cur = self.current_idx();
        if let Some(&c) = self.nodes[cur].children.first() {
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
        if idx < self.path.len() {
            self.path.truncate(idx + 1);
            self.selected = None;
        }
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

    /// Play a user move from the selected square to `to`. Promotions
    /// auto-queen (a promotion picker is a future improvement).
    /// Replays an existing child node when the same move was already played
    /// from this position (no duplicate branches).
    pub fn play(&mut self, to: Square) -> Result<(), String> {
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
        let mv = if candidates.len() > 1 {
            candidates
                .iter()
                .find(|m| m.promotion() == Some(Role::Queen))
                .copied()
                .unwrap_or(candidates[0])
        } else {
            candidates[0]
        };

        let mut uci = String::new();
        UciMove::from_move(mv, CastlingMode::Standard).append_to_string(&mut uci);

        // reuse an existing child with the same move
        if let Some(&existing) = node
            .children
            .iter()
            .find(|&&c| self.nodes[c].uci.as_deref() == Some(uci.as_str()))
        {
            self.path.push(existing);
            self.selected = None;
            return Ok(());
        }

        let mut pos = node.pos.clone();
        pos.play_unchecked(mv);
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
        Ok(())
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

    #[test]
    fn illegal_user_move_is_rejected() {
        let games = crate::pgn::parse(include_str!("../examples/opera_game.pgn")).unwrap();
        let mut b = BoardState::from_game(&games[0]).unwrap();
        b.selected = Some(shakmaty::Square::A1); // rook blocked by nothing but can't reach h1..a1->b1? actually Ra1-b1 is pseudo-legal only if... rook moves along rank 1: b1..d1 occupied by B/N? Bc1, Nb1, so A1 rook has no moves
        let res = b.play(shakmaty::Square::H1);
        assert!(res.is_err());
    }
}
