# Piece assets

## pieces_*.png (the embedded default pieces)

Twelve 256×256 RGBA PNGs (`pieces_wk.png` … `pieces_bp.png`, white and
black King/Queen/Rook/Bishop/Knight/Pawn), embedded into the binary via
`include_bytes!` in `src/app.rs` (`PIECE_PNGS`) and drawn with egui.

**Design:** the *livius* set from [kmar/chess_svg_piece_sets]
(https://github.com/kmar/chess_svg_piece_sets), Martin Sedlák — **CC0 /
public domain** (see `livius/LICENSE`). Solid white bodies with black
outlines and filled black bodies: readable on every square and board
theme. (Earlier attempts with chess *fonts* — system Unicode glyphs, then
an embedded Merida font — all rendered white pieces as thin hollow
outlines that washed into light squares; images with real fills were the
fix.)

**Regenerating:** `livius/*.svg` are the sources. egui cannot rasterize
SVG, so `rasterize.py` converts them to PNG with cairo (loaded via
ctypes — no pycairo needed):

```sh
python3 assets/pieces/rasterize.py
```

Gotchas found the hard way (all fixed in the script):
- `cairo_create` needs `argtypes = [c_void_p]` or ctypes passes the
  surface pointer as an int and cairo segfaults.
- This cairo build's `cairo_format_t` is NOT the cairo.h numbering —
  `ARGB32 = 0` (2 is A8, an alpha-only surface; the first cut produced
  grayscale PNGs with no transparency).
- `stroke-width` values can carry a `px` suffix.
- The `d="…"` regex must not match inside `id="path2996-4"`.

[kmar/chess_svg_piece_sets]: https://github.com/kmar/chess_svg_piece_sets

## livius/

The original CC0 SVG sources (plus their LICENSE), kept for attribution
and regeneration.