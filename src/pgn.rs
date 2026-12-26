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

/// Normalize a raw movetext token into a SAN string, or `None` for tokens
/// that carry no move (pure move numbers like `12.` or `12...`).
///
/// Handles glued move numbers (`12.e4`, `12...e4`), trailing annotation
/// glyphs (`Nf3!?`) and attached NAGs (`Nf3$3`).
fn clean_move_token(tok: &str) -> Option<String> {
    let mut t = tok;
    // strip attached NAGs
    if let Some(pos) = t.find('$') {
        t = &t[..pos];
    }
    // strip trailing annotation glyphs
    t = t.trim_end_matches(|ch| matches!(ch, '!' | '?'));
    if t.is_empty() {
        return None;
    }
    // move number prefix: "12." / "12..." / glued "12.e4" / "12...e4"
    if let Some(dot) = t.find('.') {
        let (num, rest) = t.split_at(dot);
        if !num.is_empty() && num.chars().all(|c| c.is_ascii_digit()) {
            let after: String = rest.trim_start_matches('.').chars().collect();
            if after.is_empty() {
                return None; // pure move number
            }
            // `after` may still carry annotation glyphs; recurse once more.
            let after = after.trim_end_matches(|ch| matches!(ch, '!' | '?'));
            if after.is_empty() {
                return None;
            }
            return Some(after.to_string());
        }
    }
    Some(t.to_string())
}

// ---------------------------------------------------------------------------
// Movetext parsing
// ---------------------------------------------------------------------------

#[derive(Default)]
struct MovetextOut {
    moves: Movetext,
    result: Option<String>,
    root_variations: Vec<Movetext>,
    preamble: Option<String>,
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
                if out.moves.is_empty() {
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
                if let Some(san) = clean_move_token(&tok) {
                    out.moves.push(PgnMove {
                        san,
                        ..Default::default()
                    });
                }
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
}
