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
# The drop shadow's blur + paint (see SHADOW_ALPHA above).
lib.cairo_set_source_surface.argtypes = [ctypes.c_void_p, ctypes.c_void_p, ctypes.c_double, ctypes.c_double]
lib.cairo_paint.argtypes = [ctypes.c_void_p]
lib.cairo_translate.argtypes = [ctypes.c_void_p, ctypes.c_double, ctypes.c_double]
lib.cairo_image_surface_get_data.restype = ctypes.c_void_p
lib.cairo_image_surface_get_data.argtypes = [ctypes.c_void_p]
lib.cairo_image_surface_get_stride.argtypes = [ctypes.c_void_p]
lib.cairo_image_surface_get_width.argtypes = [ctypes.c_void_p]
lib.cairo_image_surface_get_height.argtypes = [ctypes.c_void_p]
lib.cairo_surface_flush.argtypes = [ctypes.c_void_p]
lib.cairo_image_surface_get_stride.restype = ctypes.c_int
lib.cairo_image_surface_get_width.restype = ctypes.c_int
lib.cairo_image_surface_get_height.restype = ctypes.c_int


def _blur_surface_alpha(surface, radius):
    """Box-blur a surface's ALPHA channel `radius` px (two passes ≈ a
    gaussian — plenty for a 2px drop shadow). The surface is ARGB32
    premultiplied BGRA; only the alpha byte is touched, so the silhouette's
    color stays black. The alpha is worked on as a per-PIXEL grid (w*h) —
    the byte-layout indexing that preceded it indexed past the buffer."""
    w = lib.cairo_image_surface_get_width(surface)
    h = lib.cairo_image_surface_get_height(surface)
    stride = lib.cairo_image_surface_get_stride(surface)
    data = lib.cairo_image_surface_get_data(surface)
    if not data:
        return
    buf = (ctypes.c_ubyte * (stride * h)).from_address(data)
    # Read the alpha into a per-pixel grid.
    alpha = bytearray(w * h)
    for y in range(h):
        row = y * stride
        for x in range(w):
            alpha[y * w + x] = buf[row + x * 4 + 3]

    def box_pass(src, dst, horizontal):
        r = max(1, radius // 2)
        n = w if horizontal else h
        m = h if horizontal else w
        for line in range(m):
            acc = 0
            for k in range(-r, r + 1):
                kk = min(max(k, 0), n - 1)
                acc += src[line * n + kk] if horizontal else src[kk * n + line]
            for k in range(n):
                dst[line * n + k] = min(255, acc // (2 * r + 1))
                ka = min(max(k - r, 0), n - 1)
                kb = min(max(k + r + 1, 0), n - 1)
                add = src[line * n + kb] if horizontal else src[kb * n + line]
                sub = src[line * n + ka] if horizontal else src[ka * n + line]
                acc += add - sub

    tmp = bytearray(w * h)
    box_pass(alpha, tmp, True)
    box_pass(tmp, alpha, False)
    box_pass(alpha, tmp, True)
    box_pass(tmp, alpha, False)

    # Write the blurred alpha back (premultiplied: color stays 0,0,0).
    for y in range(h):
        row = y * stride
        for x in range(w):
            buf[row + x * 4 + 3] = alpha[y * w + x]
    lib.cairo_surface_flush(surface)


def _scale_surface_alpha(surface, factor):
    """Multiply a surface's alpha by `factor` (the shadow's opacity — a
    surface source is not modulated by set_source_rgba). Per-pixel indexing
    (the byte-layout version indexed past the buffer)."""
    w = lib.cairo_image_surface_get_width(surface)
    h = lib.cairo_image_surface_get_height(surface)
    stride = lib.cairo_image_surface_get_stride(surface)
    data = lib.cairo_image_surface_get_data(surface)
    if not data:
        return
    buf = (ctypes.c_ubyte * (stride * h)).from_address(data)
    for y in range(h):
        row = y * stride
        for x in range(w):
            i = row + x * 4 + 3
            buf[i] = int(buf[i] * factor)
    lib.cairo_surface_flush(surface)


def _shade_white_bodies(surface):
    """Darken the white piece's BODY by its y position (the visibility
    tuning, second pass): every opaque pixel that is near-WHITE (the body —
    the outline is black, the shadow is transparent-grey) is blended from
    SHADE_TOP (at the piece's top) to SHADE_BOTTOM (at its bottom). Exact,
    no pattern/transform subtleties — the failure mode that ate two tuning
    passes. The piece's y-extent is the bbox of its opaque near-white
    pixels, so the gradient always spans exactly the body."""
    w = lib.cairo_image_surface_get_width(surface)
    h = lib.cairo_image_surface_get_height(surface)
    stride = lib.cairo_image_surface_get_stride(surface)
    data = lib.cairo_image_surface_get_data(surface)
    if not data:
        return
    buf = (ctypes.c_ubyte * (stride * h)).from_address(data)
    # ARGB32 premultiplied BGRA in memory: byte 0=B, 1=G, 2=R, 3=A.
    ys = []
    for y in range(h):
        row = y * stride
        for x in range(w):
            i = row + x * 4
            b, g, r, a = buf[i], buf[i + 1], buf[i + 2], buf[i + 3]
            if a > 200 and r > 230 and g > 230 and b > 230:
                ys.append(y)
    if not ys:
        return
    y0, y1 = min(ys), max(ys)
    span = max(1, y1 - y0)
    for y in range(h):
        t = (y - y0) / span
        if t < 0.0:
            t = 0.0
        elif t > 1.0:
            t = 1.0
        # Blend white (top, t=0) -> shade (bottom, t=1). (The first cut
        # had the blend inverted — the top came out dark and the base
        # stayed white, the opposite of the intended look.)
        rb = SHADE_TOP[0] * (1.0 - t) + SHADE_BOTTOM[0] * t
        gb = SHADE_TOP[1] * (1.0 - t) + SHADE_BOTTOM[1] * t
        bb = SHADE_TOP[2] * (1.0 - t) + SHADE_BOTTOM[2] * t
        row = y * stride
        for x in range(w):
            i = row + x * 4
            b, g, r, a = buf[i], buf[i + 1], buf[i + 2], buf[i + 3]
            if a > 200 and r > 230 and g > 230 and b > 230:
                # Opaque near-white body pixel: replace with the shade.
                buf[i] = int(bb * 255)
                buf[i + 1] = int(gb * 255)
                buf[i + 2] = int(rb * 255)
    lib.cairo_surface_flush(surface)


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
WHITE_STROKE_WIDTH = 3.5
SHADE_TOP = (1.0, 1.0, 1.0)  # white
# The SECOND tuning pass (user eyes-on: the first shade — 0.82/0.80/0.76 —
# was still too close to the cream square at board scale; an 11-point
# luminance difference is invisible at 50px). The base is now a clearly
# GREY — the body reads as a solid object on cream AND near-white squares.
SHADE_BOTTOM = (0.62, 0.60, 0.56)
# A soft DROP SHADOW under every white piece (the drag ghost already uses
# one — Color32::from_black_alpha(70)): the piece separates from ANY square
# color without touching the outline. Rendered as a blurred, offset copy of
# the piece's alpha, drawn BEFORE the piece itself.
SHADOW_ALPHA = 0.28
SHADOW_OFFSET = 2.0  # design units (the 64-unit space) down-right
SHADOW_BLUR = 3.0  # design units of gaussian-ish spread (multi-pass box blur)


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

    # The drop shadow (white pieces only): render the piece's silhouette
    # into a scratch surface, blur it (a few box-blur passes approximate a
    # gaussian), then draw it offset down-right UNDER the piece. Doing it
    # this way (instead of cairo's shadow API, which this cairo build does
    # not expose through the ctypes table) keeps the effect identical to the
    # drag ghost's soft shadow the app already draws.
    if is_white:
        shadow_surface = lib.cairo_image_surface_create(ARGB32, SIZE, SIZE)
        sr = lib.cairo_create(shadow_surface)
        lib.cairo_scale(sr, scale, scale)
        lib.cairo_set_line_join(sr, LINE_JOIN_ROUND)
        lib.cairo_set_line_cap(sr, LINE_CAP_ROUND)
        for p in paths:
            x = y = 0.0
            started = False
            for cmd, nums in tokenize(p["d"]):
                up = cmd.upper()
                rel = cmd.islower()
                if up == "M":
                    for i in range(0, len(nums), 2):
                        nx, ny = nums[i], nums[i + 1]
                        if rel:
                            nx += x
                            ny += y
                        if not started:
                            lib.cairo_move_to(sr, nx, ny)
                            started = True
                        else:
                            lib.cairo_line_to(sr, nx, ny)
                        x, y = nx, ny
                elif up == "L":
                    for i in range(0, len(nums), 2):
                        nx, ny = nums[i], nums[i + 1]
                        if rel:
                            nx += x
                            ny += y
                        lib.cairo_line_to(sr, nx, ny)
                        x, y = nx, ny
                elif up == "H":
                    for nx in nums:
                        if rel:
                            nx += x
                        lib.cairo_line_to(sr, nx, y)
                        x = nx
                elif up == "V":
                    for ny in nums:
                        if rel:
                            ny += y
                        lib.cairo_line_to(sr, x, ny)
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
                        lib.cairo_curve_to(sr, x1, y1, x2, y2, x3, y3)
                        x, y = x3, y3
                elif up == "Z":
                    lib.cairo_close_path(sr)
                else:
                    raise ValueError(f"unsupported command {cmd!r} in {svg_path}")
            # Fill the silhouette SOLID BLACK — the shadow's shape.
            lib.cairo_set_source_rgba(sr, 0.0, 0.0, 0.0, 1.0)
            lib.cairo_fill(sr)
        # Blur: read the surface, box-blur the alpha a few times, write it
        # back. (A pixel-level pass — 256x256 is trivial.)
        _blur_surface_alpha(shadow_surface, int(SHADOW_BLUR * scale))
        # Bake SHADOW_ALPHA into the blurred surface's alpha (a surface
        # source is NOT modulated by set_source_rgba), then paint it offset
        # down-right.
        _scale_surface_alpha(shadow_surface, SHADOW_ALPHA)
        lib.cairo_translate(cr, SHADOW_OFFSET, SHADOW_OFFSET)
        lib.cairo_set_source_surface(cr, shadow_surface, 0.0, 0.0)
        lib.cairo_paint(cr)
        lib.cairo_translate(cr, -SHADOW_OFFSET, -SHADOW_OFFSET)
        lib.cairo_surface_destroy(shadow_surface)
        lib.cairo_destroy(sr)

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
                # The white-body shade is applied as a POST-PASS (see
                # `_shade_white_bodies`): a cairo linear pattern's
                # coordinates proved unreliable under the surface's scale
                # transform (the measured base never reached the bottom
                # stop — two tuning passes lost to it). The post-pass is
                # exact: every opaque near-white pixel is darkened by its
                # y position between the piece's top and bottom.
                lib.cairo_set_source_rgba(cr, *p["fill"], 1.0)
                lib.cairo_fill(cr)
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

    if is_white:
        _shade_white_bodies(surface)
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