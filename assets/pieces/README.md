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

## The piece-set library — CC0/public domain + ONE explicit MIT-0 exception

**The library rule (user-signed-off 2027-01-01): only license-free
(CC0 / public-domain) piece sets ship.** No attribution conditions,
no license notices — the set's folder carries its license statement
and nothing else is required. **The one exception (user-signed-off
2027-01-01, the signed-off scope record): sahne is MIT-0** — functionally
CC0-equivalent (zero conditions, redistribution permitted, no
attribution required) but NOT the CC0 label; the rule was widened for
it by the user's explicit word, and the credits row + the set's
PROVENANCE say MIT-0 truthfully.

| set     | author / source                            | license  | output                  |
|---------|--------------------------------------------|----------|-------------------------|
| livius  | Martin Sedlák — kmar/chess_svg_piece_sets  | CC0      | `pieces_<wb><role>.png` |
| rhosgfx | RhosGFX — lichess `public/piece/rhosgfx`   | CC0 1.0  | `rhosgfx_<wb><role>.png` |
| arifantasy | ari — github.com/arifantasy/chess-pieces | CC0 1.0  | `arifantasy_<wb><role>.png` |
| sahne   | BarioIsCoding — github.com/BarioIsCoding/Sahne-Chess-Checkers-Pieces | **MIT-0** (NOT CC0 — the explicit exception) | `sahne_<wb><role>.png` |

The history, all dropped 2027-01-01 by the user's words:

- fantasy + staunton — "eliminate the staunton and fantasy sets, they
  are looking not good" (eyes-on verdict).
- firi (CC BY 4.0) + chessnut (Apache 2.0) — "only take licence free
  pieces" (permissive-but-not-CC0 sets excluded by the rule; the
  CC BY 4.0 attribution requirement is exactly what the rule removes).

rhosgfx was added at the user's word "add it if it is free" (CC0 1.0 —
the one genuinely license-free set found; see its PROVENANCE).

arifantasy was added after a fresh CC0 upstream sweep (the license gate
read clean before any file landed — the repo's LICENSE.txt is
byte-identical to the canonical CC0 1.0 legal code; see its PROVENANCE
for the pinned commit + the per-file sha256). The set is the author's
angular "spider pieces" design ("Designed in Figma").

sahne was added after a fresh CC0 sweep CONFIRMED THE CC0 POOL IS
EXHAUSTED (arifantasy was the last find) — sahne is the sweeps'
highest-quality candidate but is **MIT-0, not CC0**, so it needed the
user's EXPLICIT exception to the CC0-only rule (signed off 2027-01-01,
the scope record). The repo's GitHub license FIELD says CC0-1.0 but the
LICENSE FILE is the MIT-0 text — the FILE is the proof (the recorded
discipline: the field is a claim). See its PROVENANCE for the pinned
commit + the per-file sha256 + the honest caveat (9 stars, a young
repo; the quality is the eyes-on's call).

A persisted `piece_set` value of any dropped set in an old config falls
back to Livius (`PieceSet::parse`).

Regenerating (all sets need only cairo via ctypes — no Pillow):

```sh
python3 assets/pieces/rasterize.py            # all sets
python3 assets/pieces/rasterize.py rhosgfx    # one set
python3 assets/pieces/rasterize.py arifantasy # one set
python3 assets/pieces/rasterize.py sahne      # one set
```

**Credits:**
- livius — Martin Sedlák, kmar/chess_svg_piece_sets, **CC0 / public
  domain**.
- rhosgfx — **RhosGFX**, https://rhosgfx.itch.io/, **CC0 1.0**
  (https://creativecommons.org/publicdomain/zero/1.0/) — sourced from
  lichess `public/piece/rhosgfx` (no attribution required; the credit
  is recorded in the set's PROVENANCE for provenance only).
- arifantasy — **ari** (sungzozo@naver.com),
  github.com/arifantasy/chess-pieces, **CC0 1.0** — the angular "spider
  pieces" set, "Designed in Figma" (no attribution required; the credit
  + the pinned commit + the per-file sha256 are recorded in the set's
  PROVENANCE for provenance only).
- sahne — **BarioIsCoding**,
  github.com/BarioIsCoding/Sahne-Chess-Checkers-Pieces, **MIT-0 (NOT
  CC0 — the library's CC0-only rule is widened by the user's explicit
  exception; the GitHub license field says CC0-1.0 but the LICENSE file
  is MIT-0 and the FILE is the proof)** — the two-tone shaded set,
  "inspired by sadsnake1's Staunty and Tatiana" (no attribution
  required; the credit + the pinned commit + the per-file sha256 + the
  honest caveat are recorded in the set's PROVENANCE for provenance
  only).

Each set's folder carries its license text + a PROVENANCE file with
the pinned source commit and the credit lines.