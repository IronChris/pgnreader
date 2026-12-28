//! PGN SERIALIZATION: the content-inverse of [`crate::pgn::parse`].
//!
//! Used to save a branched / free-play game back to the library (phase
//! 4-lite, `docs/library-design.md`): the board's node tree is rebuilt into
//! a `PgnGame` (`BoardState::to_pgn_game`), then written as PGN text here.
//!
//! NOT a byte-faithful re-export of an original file — whitespace and tag
//! order are normalized. It is a faithful re-expression of the game's
//! CONTENT: reparsing the output yields an equal `PgnGame` (the round-trip
//! property is tested against the corpus in `pgn.rs`).
//!
//! Kept in its own module so `pgn.rs` stays the parser and this stays the
//! writer — the two never grow into each other.

use crate::pgn::{Movetext, PgnGame};

/// Serialize one game to PGN text: the seven-pair tags in convention order,
/// then any other tags, a blank line, the preamble, root variations, the
/// mainline (move numbers, brace comments, parenthesised variations), and
/// the result token.
pub fn game_to_pgn(game: &PgnGame) -> String {
    use std::fmt::Write;
    let mut out = String::new();

    const ORDER: [&str; 7] = ["Event", "Site", "Date", "Round", "White", "Black", "Result"];
    for key in ORDER {
        if let Some(v) = game.tag(key) {
            let _ = writeln!(out, "[{key} \"{}\"]", escape_tag(v));
        }
    }
    for (k, v) in &game.tags {
        if !ORDER.contains(&k.as_str()) {
            let _ = writeln!(out, "[{k} \"{}\"]", escape_tag(v));
        }
    }
    out.push('\n');

    // The preamble is a COMMENT in PGN — it must be brace-delimited or the
    // parser reads its words as moves (the round-trip test caught exactly
    // that: "The \"Opera Game\" ..." parsed as SAN tokens).
    if let Some(preamble) = &game.preamble {
        let trimmed = preamble.trim();
        if !trimmed.is_empty() {
            out.push('{');
            out.push_str(trimmed);
            out.push('}');
            out.push(' ');
        }
    }
    // Root variations replay BEFORE the mainline (the parser files them the
    // same way), so they are written first as parenthesised groups. Each
    // group is a full alternative from move 1.
    for var in &game.root_variations {
        out.push('(');
        write_mainline(&mut out, var, 1, true);
        out.push(')');
        out.push(' ');
    }
    write_mainline(&mut out, &game.movetext, 1, true);
    out.push_str(game.result.as_deref().unwrap_or("*"));
    out.push('\n');
    out
}

/// Escape a tag value for PGN (backslashes, quotes; newlines become spaces —
/// PGN tag values are single-line).
fn escape_tag(v: &str) -> String {
    v.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', " ")
}

/// One line of moves (mainline or a variation group's content).
///
/// `number` is the white-move number of the CURRENT position's next White
/// move; `white_to_move` says whose turn the line starts on. A variation
/// that replaces BLACK's reply starts on Black with the SAME number as the
/// White move it replaces — written `n... san` (the parser's convention, and
/// what its black-numbered-vs-white-numbered discrimination reads).
fn write_mainline(out: &mut String, moves: &Movetext, mut number: u32, mut white_to_move: bool) {
    use std::fmt::Write;
    for (i, m) in moves.iter().enumerate() {
        // A number prefix goes before the FIRST move of a line and before
        // every White move after it — standard PGN elides the number on
        // Black's replies within a line (`1. e4 e5 2. Nf3 ...`). A line that
        // STARTS on Black (`i == 0`, black-numbered variation) gets its
        // `n...` prefix.
        if i == 0 || white_to_move {
            if white_to_move {
                let _ = write!(out, "{number}. ");
            } else {
                // Spaced black number (`1... d4`) — the parser reads a
                // standalone `12...` as announcing the next token's number
                // and side (see `pending_black_number` in pgn.rs).
                let _ = write!(out, "{number}... ");
            }
        }
        out.push_str(&m.san);
        if let Some(c) = &m.comment {
            let trimmed = c.trim();
            if !trimmed.is_empty() {
                let _ = write!(out, " {{{trimmed}}}");
            }
        }
        write_variations(out, &m.variations, number, white_to_move);
        out.push(' ');
        if white_to_move {
            white_to_move = false; // Black replies with the same number
        } else {
            number += 1;
            white_to_move = true;
        }
    }
}

/// Parenthesised variation groups attached to the move just written.
///
/// Each group is ONE alternative continuation line. Its numbering depends on
/// whether it replaces a WHITE move or BLACK's reply:
/// - white-numbered (`1. e4 ...`, `2. Nf3 ...`): starts on White with the
///   number of the move it replaces;
/// - black-numbered (`1... d5 ...`): starts on Black with the number of the
///   White move just played.
///
/// The board-derived `PgnMove.number` is the WHITE-move number of the move's
/// own ply (see `BoardState::to_pgn_game`); a group whose first move's
/// number is GREATER than the parent's is a fresh white-numbered block,
/// otherwise it continues/replaces on Black's side.
fn write_variations(out: &mut String, vars: &[Movetext], parent_number: u32, parent_white: bool) {
    for var in vars {
        // An empty group would serialize as `()` — the parser reads it as an
        // empty variation and mis-files everything after it. Skip it.
        if var.is_empty() {
            continue;
        }
        out.push('(');
        // The group's side is decided by its FIRST MOVE'S NUMBER against the
        // parent's: a board-derived line that replaces Black's reply carries
        // the same number as the parent White move but starts on Black (the
        // ply parity says so); a line replacing a White move starts on White
        // with that move's number. `parent_white` says whose move the parent
        // was; a group whose first move's number EQUALS the parent's number
        // and whose side differs from the parent's is a black-numbered line.
        let first_number = var.first().and_then(|m| m.number).unwrap_or(parent_number);
        // The group replaces the move just written. When the parent was
        // BLACK's reply, the alternative is to THAT reply: it starts on Black
        // with the same number (`n...`). Otherwise it replaces the White move
        // and starts on White with that move's number.
        if !parent_white {
            write_mainline(out, var, parent_number, false);
        } else {
            write_mainline(out, var, first_number, true);
        }
        out.push(')');
        out.push(' ');
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pgn;

    /// The round-trip property on the committed examples: every game parses,
    /// serializes, and reparse-equals the original (tags included). This is
    /// the guarantee the library-save path rests on.
    #[test]
    fn roundtrip_examples() {
        for text in [
            include_str!("../examples/opera_game.pgn"),
            include_str!("../examples/test_games.pgn"),
        ] {
            let games = pgn::parse(text).expect("parse example");
            for g in &games {
                let out = game_to_pgn(g);
                let reparsed = pgn::parse(&out).unwrap_or_else(|e| {
                    panic!(
                        "reparse failed for {}: {e}\n--- output ---\n{out}",
                        g.white()
                    )
                });
                assert_eq!(reparsed.len(), 1, "one game in, one game out");
                let r = &reparsed[0];
                assert_eq!(r.tags, g.tags, "tags survive the round trip");
                assert_eq!(r.movetext.len(), g.movetext.len(), "mainline length");
                assert_eq!(r.result, g.result, "result survives");
                for (a, b) in r.movetext.iter().zip(g.movetext.iter()) {
                    assert_eq!(a.san, b.san, "SAN survives");
                    assert_eq!(a.comment, b.comment, "comment survives");
                    assert_eq!(
                        a.variations.len(),
                        b.variations.len(),
                        "variation count survives"
                    );
                }
            }
        }
    }

    /// A minimal hand-built game: numbers, comments and a variation all come
    /// back out.
    #[test]
    fn roundtrip_minimal_game() {
        let g = PgnGame {
            tags: vec![
                ("Event".into(), "T".into()),
                ("White".into(), "A".into()),
                ("Black".into(), "B".into()),
                ("Result".into(), "1-0".into()),
            ],
            movetext: vec![
                pgn::PgnMove {
                    san: "e4".into(),
                    comment: None,
                    number: Some(1),
                    variations: Vec::new(),
                },
                pgn::PgnMove {
                    san: "e5".into(),
                    comment: Some("the best test".into()),
                    number: Some(1),
                    variations: vec![vec![pgn::PgnMove {
                        san: "c5".into(),
                        comment: None,
                        number: Some(1),
                        variations: Vec::new(),
                    }]],
                },
                pgn::PgnMove {
                    san: "Nf3".into(),
                    comment: None,
                    number: Some(2),
                    variations: Vec::new(),
                },
            ],
            root_variations: Vec::new(),
            preamble: None,
            result: Some("1-0".into()),
        };
        let out = game_to_pgn(&g);
        let r = pgn::parse(&out).expect("reparse")[0].clone();
        assert_eq!(r.tags, g.tags);
        assert_eq!(r.result, g.result);
        assert_eq!(r.movetext.len(), 3);
        assert_eq!(r.movetext[0].san, "e4");
        assert_eq!(r.movetext[1].comment.as_deref(), Some("the best test"));
        assert_eq!(r.movetext[1].variations.len(), 1);
        assert_eq!(r.movetext[1].variations[0][0].san, "c5");
        assert_eq!(r.movetext[2].san, "Nf3");
    }
}
