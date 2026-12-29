//! PGN parsing: tag pairs, SAN movetext with comments, NAGs, variations and
//! multi-game files.
//!
//! Moves are kept as raw SAN strings here; legality is resolved during replay
//! in `board.rs` using shakmaty, which keeps this parser dependency-free and
//! lets us report friendly "illegal move" errors with position context.

/// One movetext entry: a SAN move plus optional attached comment and the
/// variations that spring from it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PgnMove {
    pub san: String,
    pub comment: Option<String>,
    /// The move number the SAN token carried (`12` for `12.e4`, `13` for
    /// `12...e4` / `13.e4`; `None` when no number was attached). Used to
    /// discriminate root variations from mid-game alternatives.
    pub number: Option<u32>,
    /// Variations that begin immediately after this move (each is a full
    /// alternative continuation).
    pub variations: Vec<Movetext>,
}

pub type Movetext = Vec<PgnMove>;

/// A single game: tag pairs plus the parsed movetext.
#[derive(Debug, Clone, Default)]
pub struct PgnGame {
    pub tags: Vec<(String, String)>,
    /// The mainline.
    pub movetext: Movetext,
    /// Variations that start before the first move (rare but legal PGN).
    pub root_variations: Vec<Movetext>,
    /// Comment(s) placed before the first move.
    pub preamble: Option<String>,
    /// Result token as it appeared: "1-0", "0-1", "1/2-1-2" or "*".
    pub result: Option<String>,
}

impl PgnGame {
    pub fn tag(&self, key: &str) -> Option<&str> {
        self.tags
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    pub fn white(&self) -> &str {
        self.tag("White").unwrap_or("?")
    }
    pub fn black(&self) -> &str {
        self.tag("Black").unwrap_or("?")
    }
    pub fn event(&self) -> &str {
        self.tag("Event").unwrap_or("?")
    }
    pub fn site(&self) -> &str {
        self.tag("Site").unwrap_or("?")
    }
    pub fn date(&self) -> &str {
        self.tag("Date").unwrap_or("?")
    }
    pub fn round(&self) -> &str {
        self.tag("Round").unwrap_or("?")
    }
    pub fn eco(&self) -> Option<&str> {
        self.tag("ECO").or_else(|| self.tag("ECOCode"))
    }
    pub fn result_str(&self) -> &str {
        self.result.as_deref().unwrap_or("*")
    }
    /// Optional `[FEN ...]` start position tag.
    pub fn start_fen(&self) -> Option<&str> {
        self.tag("FEN")
    }

    /// Whether this game is a Chess960 (Fischer Random) game: the `[Variant]`
    /// tag says so (`Chess960`, `Fischer Random Chess`, `From Position` — the
    /// latter with a non-standard `[FEN]`), or the `[FEN]` castling field
    /// carries non-positional rights (Shredder-style file letters such as
    /// `AHah`, which only occur in 960 games). Standard `KQkq`-style rights
    /// are positional (a1/h1) and never trigger this.
    pub fn is_chess960(&self) -> bool {
        if let Some(v) = self.tag("Variant") {
            let v = v.trim();
            if v.eq_ignore_ascii_case("Chess960")
                || v.eq_ignore_ascii_case("Fischer Random Chess")
                || v.eq_ignore_ascii_case("CRC")
            {
                return true;
            }
            if v.eq_ignore_ascii_case("From Position") {
                // `From Position` alone is ambiguous (any start position);
                // only treat it as 960 when the FEN says so.
                return self.fen_castling_is_nonstandard();
            }
        }
        self.fen_castling_is_nonstandard()
    }

    /// True when the `[FEN]` tag's castling field contains letters outside
    /// the positional `KQkq` set (Shredder-style 960 notation).
    fn fen_castling_is_nonstandard(&self) -> bool {
        let Some(fen) = self.start_fen() else {
            return false;
        };
        // Castling field = 5th space-separated token (board, turn, move
        // number is NOT in a FEN — tokens: board, turn, castling, ep,
        // halfmove, fullmove); `-` means no rights.
        let Some(field) = fen.split_whitespace().nth(2) else {
            return false;
        };
        if field == "-" || field.is_empty() {
            return false;
        }
        !field.chars().all(|c| matches!(c, 'K' | 'Q' | 'k' | 'q'))
    }
}

// ---------------------------------------------------------------------------
// Tokenizer
// ---------------------------------------------------------------------------

struct Parser {
    c: Vec<char>,
    i: usize,
}

impl Parser {
    fn new(s: &str) -> Self {
        Self {
            c: s.chars().collect(),
            i: 0,
        }
    }

    fn peek(&self) -> Option<char> {
        self.c.get(self.i).copied()
    }

    fn bump(&mut self) -> Option<char> {
        let ch = self.peek();
        if ch.is_some() {
            self.i += 1;
        }
        ch
    }

    fn at_end(&self) -> bool {
        self.i >= self.c.len()
    }

    fn eat_ws(&mut self) {
        while matches!(self.peek(), Some(ch) if ch.is_whitespace()) {
            self.i += 1;
        }
    }

    /// Parse a double-quoted PGN string (current char must be `"`).
    fn parse_quoted(&mut self) -> String {
        let mut out = String::new();
        self.bump(); // opening quote
        while let Some(ch) = self.bump() {
            if ch == '\\' {
                if let Some(esc) = self.bump() {
                    out.push(esc);
                }
            } else if ch == '"' {
                break;
            } else {
                out.push(ch);
            }
        }
        out
    }

    /// Parse a `[Key "Value"]` tag pair (current char must be `[`).
    fn parse_tag(&mut self) -> (String, String) {
        self.bump(); // '['
        let mut key = String::new();
        while let Some(ch) = self.peek() {
            if ch == ']' || ch == '"' || ch.is_whitespace() {
                break;
            }
            key.push(ch);
            self.i += 1;
        }
        self.eat_ws();
        let value = if self.peek() == Some('"') {
            self.parse_quoted()
        } else {
            String::new()
        };
        // consume anything up to and including the closing ']'
        while let Some(ch) = self.bump() {
            if ch == ']' {
                break;
            }
        }
        (key.trim().to_string(), value)
    }

    /// Parse a `{ ... }` comment; comments may nest per the spec.
    fn parse_braced(&mut self) -> String {
        let mut out = String::new();
        let mut depth = 0;
        self.bump(); // opening '{'
        while let Some(ch) = self.bump() {
            if ch == '{' {
                depth += 1;
                out.push(ch);
            } else if ch == '}' {
                depth -= 1;
                if depth <= 0 {
                    break;
                }
                out.push(ch);
            } else {
                out.push(ch);
            }
        }
        out.trim().to_string()
    }

    /// Parse a `; comment to end of line`.
    fn parse_line_comment(&mut self) -> String {
        self.bump(); // ';'
        let mut out = String::new();
        while let Some(ch) = self.peek() {
            if ch == '\n' {
                break;
            }
            out.push(ch);
            self.i += 1;
        }
        out.trim().to_string()
    }

    /// Read a whitespace/special-delimited token (moves, results, NAGs ...).
    fn parse_token(&mut self) -> String {
        let mut out = String::new();
        while let Some(ch) = self.peek() {
            if ch.is_whitespace() || matches!(ch, '(' | ')' | '{' | '}' | ';' | '[') {
                break;
            }
            out.push(ch);
            self.i += 1;
        }
        out
    }
}

fn is_result_token(tok: &str) -> bool {
    matches!(tok, "1-0" | "0-1" | "1/2-1/2" | "*")
}

/// Normalize a raw movetext token into (SAN, move number), or `None` for
/// tokens that carry no move (pure move numbers like `12.` or `12...`).
///
/// Handles glued move numbers (`12.e4`, `12...e4`), trailing annotation
/// glyphs (`Nf3!?`) and attached NAGs (`Nf3$3`). The move number is
/// reported separately (it is stripped from the SAN) because root
/// variations are discriminated by their numbering (see `is_root_start`).
fn clean_move_token(tok: &str) -> Option<(String, Option<u32>, bool)> {
    let mut t = tok;
    // strip attached NAGs
    if let Some(pos) = t.find('$') {
        t = &t[..pos];
    }
    // strip trailing annotation glyphs
    t = t.trim_end_matches(['!', '?']);
    if t.is_empty() {
        return None;
    }
    // move number prefix: "12." / "12..." / glued "12.e4" / "12...e4"
    if let Some(dot) = t.find('.') {
        let (num, rest) = t.split_at(dot);
        if !num.is_empty() && num.chars().all(|c| c.is_ascii_digit()) {
            let n: u32 = num.parse().ok()?;
            // `12...e4` (2+ dots after the number) is a black move.
            let black = rest.chars().filter(|c| *c == '.').count() >= 2;
            let after: String = rest.trim_start_matches('.').chars().collect();
            if after.is_empty() {
                return None; // pure move number
            }
            // `after` may still carry annotation glyphs; recurse once more.
            let after = after.trim_end_matches(['!', '?']);
            if after.is_empty() {
                return None;
            }
            return Some((after.to_string(), Some(n), black));
        }
    }
    Some((t.to_string(), None, false))
}

// ---------------------------------------------------------------------------
// Movetext parsing
// ---------------------------------------------------------------------------

#[derive(Default)]
struct MovetextOut {
    moves: Movetext,
    /// A standalone black move number (`12...`) seen just before the current
    /// token — the next SAN token is Black's move of that number.
    pending_black_number: Option<(u32, bool)>,
    result: Option<String>,
    root_variations: Vec<Movetext>,
    preamble: Option<String>,
    /// The first move NUMBER seen in this movetext — a standalone number
    /// token (`1...` on its own line) or one glued to a move. The root
    /// -variation discriminator (see `parse_movetext`): a group whose
    /// numbering restarts at 1 replays from the initial position.
    first_number: Option<u32>,
    /// Whether that first number was BLACK-numbered (`1...`). Black-first
    /// groups (`1.d4 Nf6 (1...d5 ...)`) are NOT root variations: they are
    /// alternatives to Black's reply. PGN files them on the ORIGIN of the
    /// replaced move (Nf6's origin — the position after `1.d4`, White to
    /// move), which is exactly where the board's attach-to-last-move path
    /// replays them; replaying `d5` from the ROOT instead would misfile a
    /// legal Black alternative as a root branch (and the corpus's
    /// `(1...d5)` groups then failed replay as illegal White moves).
    first_number_black: bool,
}

fn attach_comment(out: &mut MovetextOut, comment: String) {
    if comment.is_empty() {
        return;
    }
    if let Some(last) = out.moves.last_mut() {
        match &mut last.comment {
            Some(existing) => {
                existing.push(' ');
                existing.push_str(&comment);
            }
            None => last.comment = Some(comment),
        }
    } else {
        match &mut out.preamble {
            Some(existing) => {
                existing.push(' ');
                existing.push_str(&comment);
            }
            None => out.preamble = Some(comment),
        }
    }
}

/// Parse movetext until a result token, EOF, or the closing `)` of a
/// variation. Tag-pair starts (`[`) also terminate (start of next game).
fn parse_movetext(p: &mut Parser, out: &mut MovetextOut) {
    loop {
        p.eat_ws();
        match p.peek() {
            None => break,
            Some(')') => {
                p.bump();
                break;
            }
            // (movetext parsing continues below)
            Some('[') => break, // next game's tag section
            Some('{') => {
                let c = p.parse_braced();
                attach_comment(out, c);
            }
            Some(';') => {
                let c = p.parse_line_comment();
                attach_comment(out, c);
            }
            Some('(') => {
                p.bump();
                let mut sub = MovetextOut::default();
                parse_movetext(p, &mut sub);
                // Spec-compliant root variations: a group that opens after a
                // run of moves can still replay FROM THE START — an earlier
                // WHITE alternative (`1.d4 (1.e4 e5 2.Nf3 ...) d5`). The
                // reliable marker is the move NUMBER inside the group: a
                // root restarts numbering at 1 with a WHITE-numbered first
                // token (`1.` or `1.x`), while a mid-game alternative
                // continues the outer numbering (`12. h4 (12. Bd3 ...)`,
                // `(15...Ne7 ...)`). Bare SAN can NOT discriminate — a
                // mid-game `12.h4` alternative also starts with a
                // white-looking move, and every real corpus game would then
                // mis-file as root.
                //
                // BLACK-numbered first tokens (`1...d5`) are NOT roots: PGN
                // files them as alternatives to Black's reply on the ORIGIN
                // of the replaced move (the board's attach-to-last-move
                // path replays them from exactly that position).
                if out.moves.is_empty() || (sub.first_number == Some(1) && !sub.first_number_black)
                {
                    out.root_variations.push(sub.moves);
                } else if let Some(last) = out.moves.last_mut() {
                    last.variations.push(sub.moves);
                }
            }
            _ => {
                let tok = p.parse_token();
                if tok.is_empty() {
                    // Defensive: never spin forever on an unexpected char.
                    p.bump();
                    continue;
                }
                if tok.starts_with('$') {
                    continue; // standalone NAG, ignored
                }
                if is_result_token(&tok) {
                    out.result = Some(tok.to_string());
                    break;
                }
                // A standalone move number (`1.`, `12...`) carries no move
                // but still updates the numbering context.
                if is_pure_number_token(&tok) {
                    if let Some((n, black)) = token_number(&tok) {
                        if out.first_number.is_none() {
                            out.first_number = Some(n);
                            out.first_number_black = black;
                        }
                        // A STANDALONE black number (`12...`) announces that
                        // the NEXT token is Black's move: remember it so the
                        // move carries its number/side (the spaced form
                        // `1... d4` is as legal as the glued `1...d4`, and
                        // losing the side mis-files variations on replay).
                        out.pending_black_number = Some((n, black));
                    }
                    continue;
                }
                if let Some((san, number, black)) = clean_move_token(&tok) {
                    // A glued number wins; otherwise a preceding standalone
                    // `12...` supplies the number and the black side.
                    let (number, black) = match (number, out.pending_black_number.take()) {
                        (Some(n), _) => (Some(n), black),
                        (None, Some((n, b))) => (Some(n), b),
                        (None, None) => (None, black),
                    };
                    if let Some(n) = number {
                        if out.first_number.is_none() {
                            out.first_number = Some(n);
                            out.first_number_black = black;
                        }
                    }
                    out.moves.push(PgnMove {
                        san,
                        number,
                        ..Default::default()
                    });
                }
            }
        }
    }
}

/// Whether a token is a pure move number (`1.`, `12...`) — no SAN, just
/// numbering context.
fn is_pure_number_token(tok: &str) -> bool {
    let (num, rest) = match tok.split_once('.') {
        Some(nr) => nr,
        None => return false,
    };
    !num.is_empty() && num.chars().all(|c| c.is_ascii_digit()) && rest.chars().all(|c| c == '.')
}

/// The move number a token carries, glued (`12.e4`) or standalone (`12...`),
/// plus whether it is BLACK-numbered (2+ dots after the number: `12...`).
fn token_number(tok: &str) -> Option<(u32, bool)> {
    let dot = tok.find('.')?;
    let num = &tok[..dot];
    if num.is_empty() || !num.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let black = tok[dot..].chars().filter(|c| *c == '.').count() >= 2;
    Some((num.parse().ok()?, black))
}

/// Read a PGN file's text with a LATIN-1 FALLBACK (the encoding-gap fix,
/// user-signed-off 2026-12-29): real-world collections are full of stray
/// non-UTF-8 bytes (a 35k-game KingBase part had 10 Latin-1 `í` bytes in
/// Icelandic place names — the whole file was refused). When the strict
/// UTF-8 read fails, the bytes are re-read and decoded as Latin-1 (every
/// byte 0x00-0xFF maps to a character, so it NEVER fails); non-ASCII
/// names may then show oddly (mojibake), which the caller reports. A
/// genuine I/O error (missing file, permissions) is still an error — only
/// the ENCODING failure falls back.
pub fn read_file_tolerant(path: &std::path::Path) -> Result<(String, bool), String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok((text, false)),
        Err(e) => {
            // `InvalidData` is what `read_to_string` returns for a UTF-8
            // violation; anything else (NotFound, PermissionDenied) stays
            // an error.
            if e.kind() == std::io::ErrorKind::InvalidData {
                let bytes = std::fs::read(path)
                    .map_err(|e2| format!("cannot read {}: {}", path.display(), e2))?;
                // Latin-1: byte == code point, total and lossless at the
                // byte level.
                let text = bytes.iter().map(|&b| b as char).collect();
                Ok((text, true))
            } else {
                Err(format!("cannot read {}: {}", path.display(), e))
            }
        }
    }
}

/// Parse a (possibly multi-game) PGN string into games.
pub fn parse(text: &str) -> Result<Vec<PgnGame>, String> {
    let mut p = Parser::new(text);
    let mut games: Vec<PgnGame> = Vec::new();

    loop {
        p.eat_ws();
        if p.at_end() {
            break;
        }

        let mut tags: Vec<(String, String)> = Vec::new();
        while p.peek() == Some('[') {
            tags.push(p.parse_tag());
            p.eat_ws();
        }

        if p.at_end() {
            // trailing tag section without movetext
            if !tags.is_empty() {
                games.push(PgnGame {
                    tags,
                    ..Default::default()
                });
            }
            break;
        }

        let mut out = MovetextOut::default();
        let before = p.i;
        parse_movetext(&mut p, &mut out);
        if p.i == before && !p.at_end() {
            return Err(format!(
                "parse stalled at offset {} (char {:?})",
                p.i,
                p.peek().unwrap_or('\0')
            ));
        }

        games.push(PgnGame {
            tags,
            movetext: out.moves,
            root_variations: out.root_variations,
            preamble: out.preamble,
            result: out.result,
        });
    }

    if games.is_empty() {
        return Err("no PGN games found".to_string());
    }
    Ok(games)
}

#[cfg(test)]
mod tests {
    use super::*;

    const OPERA: &str = include_str!("../examples/opera_game.pgn");
    const MULTI: &str = include_str!("../examples/test_games.pgn");

    #[test]
    fn parses_tags_and_result() {
        let games = parse(OPERA).unwrap();
        assert_eq!(games.len(), 1);
        let g = &games[0];
        assert_eq!(g.white(), "Paul Morphy");
        assert!(g.black().contains("Duke"));
        assert_eq!(g.result_str(), "1-0");
        assert_eq!(g.date(), "1858.??.??");
    }

    #[test]
    fn parses_mainline_length() {
        let games = parse(OPERA).unwrap();
        // Opera game: 17 white moves, 16 black replies => 33 plies.
        assert_eq!(games[0].movetext.len(), 33);
        assert_eq!(games[0].movetext[0].san, "e4");
        assert_eq!(games[0].movetext[32].san, "Rd8#");
    }

    #[test]
    fn parses_multi_game_file() {
        let games = parse(MULTI).unwrap();
        assert_eq!(games.len(), 2);
        assert_eq!(games[1].white(), "Test White 2");
    }

    #[test]
    fn parses_comments_and_variations() {
        let games = parse(MULTI).unwrap();
        let g = &games[0];
        // find the move carrying the comment
        let commented = g.movetext.iter().find(|m| m.comment.is_some());
        assert!(commented.is_some(), "expected an attached comment");
        // and one carrying a variation
        let with_var = g.movetext.iter().find(|m| !m.variations.is_empty());
        assert!(with_var.is_some(), "expected a variation");
        // variation moves must be sane SAN
        let var = &with_var.unwrap().variations[0];
        assert!(!var.is_empty());
    }

    #[test]
    fn handles_glued_move_numbers_and_nags() {
        let pgn = concat!(
            "[Event \"t\"]\n",
            "{preamble comment}\n",
            "1.e4 {on e4} 2... e5 $3 3.Nf3!? c5 4.d3 *\n"
        );
        let games = parse(pgn).unwrap();
        let sans: Vec<&str> = games[0].movetext.iter().map(|m| m.san.as_str()).collect();
        assert_eq!(sans, vec!["e4", "e5", "Nf3", "c5", "d3"]);
        assert_eq!(games[0].preamble.as_deref(), Some("preamble comment"));
        assert_eq!(games[0].movetext[0].comment.as_deref(), Some("on e4"));
    }

    /// Spec-compliant ROOT variations: a `(...)` group that opens after a
    /// run of moves is a root variation when its move numbering restarts at
    /// 1 with a WHITE-numbered first token — an earlier white alternative
    /// `1.d4 (1.e4 e5 2.Nf3 ...) d5`. A BLACK-numbered first token
    /// (`1.d4 Nf6 (1...d5 ...)`) is NOT a root: it is an alternative to
    /// Black's reply, filed on the replaced move's origin (the attach
    /// path). Mid-game alternatives keep the outer numbering
    /// (`12. h4 (12. Bd3 ...)`) and still attach to the last move.
    /// Discriminator: the group's first move NUMBER (tracked in
    /// `MovetextOut::first_number`), which `clean_move_token` reports
    /// separately because it strips the number from the SAN.
    #[test]
    fn root_variations_opening_mid_game_are_filed_at_the_root() {
        // An earlier WHITE alternative after White's first move.
        let games = parse("[Event \"t\"]\n\n1.d4 (1.e4 e5 2.Nf3 *) d5 *").unwrap();
        assert_eq!(games[0].root_variations.len(), 1, "white root alternative");
        assert_eq!(games[0].root_variations[0][0].san, "e4");

        // A BLACK-numbered group (`1...c5`) after White's 1.e4 is an
        // alternative to Black's reply, NOT a root variation: it attaches
        // to the last move (e4), whose ORIGIN is the root — the board
        // replays it from there (Berlin semantics).
        let games = parse("[Event \"t\"]\n\n1.e4 (1...c5 2.Nf3 d5 *) 1...e5 *").unwrap();
        assert_eq!(
            games[0].root_variations.len(),
            0,
            "black-numbered groups are not roots"
        );
        assert_eq!(
            games[0].movetext[0].variations.len(),
            1,
            "the black group attaches to e4 (its origin is the root)"
        );
        assert_eq!(games[0].movetext[0].variations[0][0].san, "c5");

        // Mid-game alternatives keep attaching to the last move: the group
        // continues the outer numbering (12.Bd3 inside 12.h4, and the
        // black-anchored 15...Ne7 after move 15).
        let games =
            parse("[Event \"t\"]\n\n1.e4 e5 2.Nf3 Nc6 3.Bb5 a6 (3...Nf6 4.Ba4 *) 4.Ba4 Nf6 *")
                .unwrap();
        // Berlin semantics: the (3...Nf6 ...) group is an alternative to
        // 3...Nf6 and is filed on 3...Nf6's ORIGIN — the a6 move (the
        // position before Nf6).
        assert_eq!(games[0].root_variations.len(), 0, "no root variations");
        let with_var = games[0]
            .movetext
            .iter()
            .filter(|m| !m.variations.is_empty())
            .count();
        assert_eq!(with_var, 1, "the mid-game alternative attaches");
        assert_eq!(games[0].movetext[5].san, "a6");
        assert_eq!(games[0].movetext[5].variations[0][0].san, "Nf6");
    }

    /// The move NUMBER is captured per move (glued/prefixed forms) and is
    /// the discriminator for root-variation filing.
    #[test]
    fn move_numbers_are_captured() {
        let games = parse("[Event \"t\"]\n\n1.e4 e5 12.Bd3 *\n").unwrap();
        let nums: Vec<Option<u32>> = games[0].movetext.iter().map(|m| m.number).collect();
        assert_eq!(nums, vec![Some(1), None, Some(12)]);
    }
}

#[cfg(test)]
mod downloads_check {
    #[test]
    fn replays_all_downloads_games() {
        let path = "/Users/chris.pykagmail.com/Downloads/Mastering_the_Isolated_Pawn_A_Universal_System_for_White_GM_Ioannis.pgn";
        let Ok(text) = std::fs::read_to_string(path) else {
            eprintln!("SKIP: file not present");
            return;
        };
        let games = super::parse(&text).unwrap();
        println!("games: {}", games.len());
        let mut errs = 0;
        for (i, g) in games.iter().enumerate() {
            if let Err(e) = crate::board::BoardState::from_game(g) {
                errs += 1;
                if errs <= 8 {
                    println!("game {} ({} vs {}): {}", i, g.white(), g.black(), e);
                }
            }
        }
        println!("replay errors: {} / {}", errs, games.len());
        assert_eq!(errs, 0, "some games failed to replay");
    }

    #[test]
    fn chess960_detection() {
        use crate::pgn::PgnGame;
        let g = |tags: &[(&str, &str)]| -> PgnGame {
            PgnGame {
                tags: tags
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect(),
                movetext: Vec::new(),
                root_variations: Vec::new(),
                preamble: None,
                result: None,
            }
        };
        // [Variant] tag says 960
        assert!(g(&[("Variant", "Chess960")]).is_chess960());
        assert!(g(&[("Variant", "Fischer Random Chess")]).is_chess960());
        assert!(g(&[("Variant", "chess960")]).is_chess960());
        // standard variants are not
        assert!(!g(&[("Variant", "Standard")]).is_chess960());
        assert!(!g(&[("Variant", "From Position")]).is_chess960());
        // no tags at all
        assert!(!g(&[]).is_chess960());
        // Shredder-style FEN castling letters (non-positional) => 960,
        // even without a Variant tag. (The letters must agree with the
        // board's rook files — a/h here.)
        assert!(g(&[(
            "FEN",
            "rbbqknnr/pppppppp/8/8/8/8/PPPPPPPP/RBBQKNNR w AHah - 0 1"
        )])
        .is_chess960());
        // positional KQkq is NOT 960
        assert!(!g(&[(
            "FEN",
            "rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1"
        )])
        .is_chess960());
        assert!(!g(&[(
            "FEN",
            "rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w - - 0 1"
        )])
        .is_chess960());
        // "From Position" + Shredder FEN => 960 (a non-standard [FEN] under
        // an ambiguous variant tag is the 960 signal)
        assert!(g(&[
            ("Variant", "From Position"),
            (
                "FEN",
                "rbbqknnr/pppppppp/8/8/8/8/PPPPPPPP/RBBQKNNR w AHah - 0 1"
            )
        ])
        .is_chess960());
        // "From Position" + standard FEN => not 960 (ambiguous tag alone)
        assert!(!g(&[
            ("Variant", "From Position"),
            (
                "FEN",
                "rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1"
            )
        ])
        .is_chess960());
    }
}
