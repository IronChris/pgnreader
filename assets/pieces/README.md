# Piece assets

## chess_merida_unicode.ttf

**Chess Merida Unicode** — a TrueType chess-piece font originally designed
by Armando Hernandez Marroquin (1998), in the Unicode-mapped build by
xeyownt (https://github.com/xeyownt/chess_merida_unicode). Released into
the **public domain** (Unlicense — see
`LICENSE-xeyownt-chess-merida-unicode.txt`).

Used by pgnreader as the embedded default piece set (`PieceStyle::Merida`
in `src/app.rs`): the font maps white King..Pawn to U+E154..U+E159 and the
BLACK pieces to U+E254..U+E259 — distinct outline drawings per color, which
is what makes the pieces readable on every board theme (the historical
single-glyph rendering colored a white outline near-white).

The file is embedded into the binary via `include_bytes!`, so piece
rendering is identical on every machine — no system-font dependency, and no
letters fallback anymore. The `PieceStyle::Unicode` option keeps the old
standard-codepoint (U+2654..265F) rendering from a system font.