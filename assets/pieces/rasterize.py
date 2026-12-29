#!/usr/bin/env python3
"""One-time rasterizer: livius SVG chess pieces -> PNG (256x256, ARGB32).

The SVGs (kmar/chess_svg_piece_sets, CC0) use only M/L/H/V/C (+lower) and
Z, so a small hand-rolled path parser + cairo (via ctypes, no pycairo
needed) is enough. Run from the repo root:

    python3 assets/pieces/rasterize.py

Writes assets/pieces/pieces_<name>.png for each of the 12 pieces. These
PNGs are embedded into the binary (include_bytes!) and drawn with egui —
egui cannot rasterize SVG itself.
"""
import ctypes
import glob
import os
import re
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
CAIRO = "/opt/homebrew/opt/cairo/lib/libcairo.2.dylib"
SIZE = 256  # output pixels per piece (square canvas, 64-unit design space)

lib = ctypes.CDLL(CAIRO)
lib.cairo_image_surface_create.restype = ctypes.c_void_p
lib.cairo_create.restype = ctypes.c_void_p
# cairo_create takes a surface POINTER — without argtypes ctypes passes the
# int as C int and cairo dereferences garbage (segfault).
lib.cairo_create.argtypes = [ctypes.c_void_p]
lib.cairo_surface_write_to_png.argtypes = [ctypes.c_void_p, ctypes.c_char_p]
lib.cairo_set_source_rgba.argtypes = [ctypes.c_void_p] + [ctypes.c_double] * 4
lib.cairo_set_line_width.argtypes = [ctypes.c_void_p, ctypes.c_double]
lib.cairo_set_line_join.argtypes = [ctypes.c_void_p, ctypes.c_int]
lib.cairo_set_line_cap.argtypes = [ctypes.c_void_p, ctypes.c_int]
lib.cairo_scale.argtypes = [ctypes.c_void_p, ctypes.c_double, ctypes.c_double]
lib.cairo_move_to.argtypes = [ctypes.c_void_p, ctypes.c_double, ctypes.c_double]
lib.cairo_line_to.argtypes = [ctypes.c_void_p, ctypes.c_double, ctypes.c_double]
lib.cairo_curve_to.argtypes = [ctypes.c_void_p] + [ctypes.c_double] * 6
lib.cairo_close_path.argtypes = [ctypes.c_void_p]
lib.cairo_fill.argtypes = [ctypes.c_void_p]
lib.cairo_stroke.argtypes = [ctypes.c_void_p]
lib.cairo_surface_destroy.argtypes = [ctypes.c_void_p]
lib.cairo_destroy.argtypes = [ctypes.c_void_p]
# The white-body shade (see WHITE_STROKE_WIDTH above): a linear pattern.
lib.cairo_pattern_create_linear.restype = ctypes.c_void_p
lib.cairo_pattern_create_linear.argtypes = [ctypes.c_double] * 4
lib.cairo_pattern_add_color_stop_rgba.argtypes = [
    ctypes.c_void_p,
    ctypes.c_double,
    ctypes.c_double,
    ctypes.c_double,
    ctypes.c_double,
    ctypes.c_double,
]
lib.cairo_set_source.argtypes = [ctypes.c_void_p, ctypes.c_void_p]
lib.cairo_pattern_destroy.argtypes = [ctypes.c_void_p]

# cairo_format_t, verified empirically against this cairo 1.18.6 build (the
# first cut used 2, which is A8 — an ALPHA-ONLY surface — so the PNGs came
# out grayscale with no transparency):
#   ARGB32 = 0, RGB24 = 1, A8 = 2, A1 = 3, RGB16_565 = 4, RGB30 = 5.
# ARGB32 pixels are premultiplied BGRA in memory (little-endian).
ARGB32 = 0
LINE_JOIN_ROUND = 2  # CAIRO_LINE_JOIN_ROUND
LINE_CAP_ROUND = 2   # CAIRO_LINE_CAP_ROUND


def parse_color(s):
    s = s.strip()
    if s == "none":
        return None
    m = re.fullmatch(r"#([0-9a-fA-F]{6})", s)
    if not m:
        raise ValueError(f"bad color {s!r}")
    v = int(m.group(1), 16)
    return ((v >> 16) & 255) / 255, ((v >> 8) & 255) / 255, (v & 255) / 255


def tokenize(d):
    """Yield (command, [numbers]) pairs."""
    pos = 0
    n = len(d)
    while pos < n:
        c = d[pos]
        if not c.isalpha():
            pos += 1
            continue
        pos += 1
        nums = []
        while pos < n:
            m = re.match(r"\s*(-?\d*\.?\d+(?:[eE][-+]?\d+)?(?:\s*,\s*-?\d*\.?\d+(?:[eE][-+]?\d+)?)*)", d[pos:])
            if not m:
                break
            chunk = m.group(1)
            vals = [float(x) for x in re.findall(r"-?\d*\.?\d+(?:[eE][-+]?\d+)?", chunk)]
            nums.extend(vals)
            pos += m.end()
            # stop when the next char is a new command letter
            if pos < n and d[pos].isalpha():
                break
        yield c, nums


# The white-piece visibility tuning (user-signed-off 2026-12-29): the
# Livius set draws white pieces as a flat white fill + a 2px black outline,
# and the white BODY nearly vanishes on a light square (the cream 240,217,181
# board themes). Two render-parameter changes for the WHITE pieces only:
#   1. a thicker outline (2px -> 3px) — the edge reads at a glance;
#   2. a soft vertical SHADE on the body (white at the top -> a warm light
#      grey at the bottom) — the body separates from the square instead of
#      blending into it. Black pieces are untouched (dark on both colors).
WHITE_STROKE_WIDTH = 3.0
SHADE_TOP = (1.0, 1.0, 1.0)  # white
SHADE_BOTTOM = (0.82, 0.80, 0.76)  # warm light grey (reads on cream AND white squares)


def render_svg(svg_path, out_path):
    text = open(svg_path).read()
    # Collect paths in document order with fill/stroke/width attributes.
    paths = []
    for m in re.finditer(r"<path\s([^>]*)>", text, re.S):
        attrs = m.group(1)
        # \s before d= so we never match inside id="path2996-4".
        dm = re.search(r'\sd="([^"]*)"', attrs)
        if not dm:
            continue
        fill = re.search(r"fill:\s*([^;\"'\s]+)", attrs)
        stroke = re.search(r"stroke:\s*([^;\"'\s]+)", attrs)
        sw = re.search(r"stroke-width:\s*([^;\"'\s]+)", attrs)
        paths.append(
            {
                "d": dm.group(1),
                "fill": parse_color(fill.group(1)) if fill else None,
                "stroke": parse_color(stroke.group(1)) if stroke else None,
                "width": float(sw.group(1).rstrip("px")) if sw else 1.0,
            }
        )
    if not paths:
        raise ValueError(f"no paths in {svg_path}")

    surface = lib.cairo_image_surface_create(ARGB32, SIZE, SIZE)
    cr = lib.cairo_create(surface)
    scale = SIZE / 64.0
    lib.cairo_scale(cr, scale, scale)
    lib.cairo_set_line_join(cr, LINE_JOIN_ROUND)
    lib.cairo_set_line_cap(cr, LINE_CAP_ROUND)

    is_white = os.path.basename(svg_path).startswith("w")
    for p in paths:
        x = y = 0.0
        started = False
        for cmd, nums in tokenize(p["d"]):
            up = cmd.upper()
            rel = cmd.islower()
            if up == "M":
                # moveto (with implicit linetos for extra pairs)
                for i in range(0, len(nums), 2):
                    nx, ny = nums[i], nums[i + 1]
                    if rel:
                        nx += x
                        ny += y
                    if not started:
                        lib.cairo_move_to(cr, nx, ny)
                        started = True
                    else:
                        lib.cairo_line_to(cr, nx, ny)
                    x, y = nx, ny
            elif up == "L":
                for i in range(0, len(nums), 2):
                    nx, ny = nums[i], nums[i + 1]
                    if rel:
                        nx += x
                        ny += y
                    lib.cairo_line_to(cr, nx, ny)
                    x, y = nx, ny
            elif up == "H":
                for nx in nums:
                    if rel:
                        nx += x
                    lib.cairo_line_to(cr, nx, y)
                    x = nx
            elif up == "V":
                for ny in nums:
                    if rel:
                        ny += y
                    lib.cairo_line_to(cr, x, ny)
                    y = ny
            elif up == "C":
                for i in range(0, len(nums), 6):
                    x1, y1, x2, y2, x3, y3 = nums[i : i + 6]
                    if rel:
                        x1 += x
                        y1 += y
                        x2 += x
                        y2 += y
                        x3 += x
                        y3 += y
                    lib.cairo_curve_to(cr, x1, y1, x2, y2, x3, y3)
                    x, y = x3, y3
            elif up == "Z":
                lib.cairo_close_path(cr)
            else:
                raise ValueError(f"unsupported command {cmd!r} in {svg_path}")
        if p["fill"] is not None:
            if is_white and p["fill"] == (1.0, 1.0, 1.0):
                # The white-body shade: a vertical gradient from white (top)
                # to warm light grey (bottom) over the 64-unit design space.
                # (cairo_pattern_create_linear is not in the argtypes table —
                # set it up once here; the gradient is in USER space, which
                # the cairo_scale above already maps to the canvas.)
                pat = lib.cairo_pattern_create_linear(0.0, 0.0, 0.0, 64.0)
                lib.cairo_pattern_add_color_stop_rgba(
                    pat, 0.0, *SHADE_TOP, 1.0
                )
                lib.cairo_pattern_add_color_stop_rgba(
                    pat, 1.0, *SHADE_BOTTOM, 1.0
                )
                lib.cairo_set_source(cr, pat)
                lib.cairo_fill(cr)
                lib.cairo_pattern_destroy(pat)
            else:
                lib.cairo_set_source_rgba(cr, *p["fill"], 1.0)
                lib.cairo_fill(cr)
        if p["stroke"] is not None:
            lib.cairo_set_source_rgba(cr, *p["stroke"], 1.0)
            width = p["width"]
            if is_white and p["stroke"] == (0.0, 0.0, 0.0):
                # The thicker outline (tuning 1) — white pieces only.
                width = max(width, WHITE_STROKE_WIDTH)
            lib.cairo_set_line_width(cr, width)
            lib.cairo_stroke(cr)

    status = lib.cairo_surface_write_to_png(surface, out_path.encode())
    lib.cairo_surface_destroy(surface)
    lib.cairo_destroy(cr)
    if status != 0:
        raise RuntimeError(f"cairo_write_to_png failed for {svg_path}")
    print(f"  {os.path.basename(svg_path)} -> {os.path.basename(out_path)}")


def main():
    svgs = sorted(glob.glob(os.path.join(HERE, "livius", "[wb][kqrbnp].svg")))
    if len(svgs) != 12:
        sys.exit(f"expected 12 SVGs in livius/, found {len(svgs)}")
    for svg in svgs:
        name = os.path.splitext(os.path.basename(svg))[0]  # wk, bk, ...
        out = os.path.join(HERE, f"pieces_{name}.png")
        render_svg(svg, out)
    print("done")


if __name__ == "__main__":
    main()