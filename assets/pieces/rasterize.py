#!/usr/bin/env python3
"""Rasterize the vendored chess piece sets to 256x256 RGBA PNGs.

Sets (each with its own vendored sources + LICENSE under assets/pieces/):
  livius    (default set)  — 12 SVGs, simple M/L/H/V/C paths; the original
                             hand-rolled path parser + cairo path below.
                             Output: pieces_<wb><role>.png (the historical
                             names, embedded by PIECE_PNGS in app.rs).

(The library history, all dropped 2027-01-01 by the user's words: the
fantasy + staunton sets ("eliminate the staunton and fantasy sets, they
are looking not good" — eyes-on verdict), then firi + chessnut ("only
take licence free pieces" — the library narrowed to CC0/public-domain
sets only). Their render paths are gone with them; see handoff.md.)

Run from anywhere:

    python3 assets/pieces/rasterize.py            # all sets
    python3 assets/pieces/rasterize.py livius     # one set

The livius path needs only cairo (via ctypes — no pycairo). egui cannot
rasterize SVG, hence this one-time step; the PNGs are embedded into the
binary (include_bytes!) and drawn with egui.
"""
import ctypes
import glob
import math
import os
import re
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
CAIRO = "/opt/homebrew/opt/cairo/lib/libcairo.2.dylib"
SIZE = 256  # output pixels per piece (square canvas)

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
lib.cairo_translate.argtypes = [ctypes.c_void_p, ctypes.c_double, ctypes.c_double]
lib.cairo_rotate.argtypes = [ctypes.c_void_p, ctypes.c_double]
lib.cairo_move_to.argtypes = [ctypes.c_void_p, ctypes.c_double, ctypes.c_double]
lib.cairo_line_to.argtypes = [ctypes.c_void_p, ctypes.c_double, ctypes.c_double]
lib.cairo_curve_to.argtypes = [ctypes.c_void_p] + [ctypes.c_double] * 6
lib.cairo_arc.argtypes = [ctypes.c_void_p] + [ctypes.c_double] * 3
lib.cairo_close_path.argtypes = [ctypes.c_void_p]
lib.cairo_fill.argtypes = [ctypes.c_void_p]
lib.cairo_fill_preserve.argtypes = [ctypes.c_void_p]
lib.cairo_stroke.argtypes = [ctypes.c_void_p]
lib.cairo_surface_destroy.argtypes = [ctypes.c_void_p]
lib.cairo_destroy.argtypes = [ctypes.c_void_p]
lib.cairo_save.argtypes = [ctypes.c_void_p]
lib.cairo_restore.argtypes = [ctypes.c_void_p]
# The clip-path capability (the Sahne set's <clipPath>/<use> — scope record
# 2027-01-01). cairo_clip CLIPS to the current path (the path is NOT cleared
# by clipping, but the clip is consumed by the next save/restore pair); the
# argtypes are declared on EVERY call — the recorded ctypes trap (a wrapper
# without argtypes segfaults).
lib.cairo_clip.argtypes = [ctypes.c_void_p]
lib.cairo_clip_preserve.argtypes = [ctypes.c_void_p]
lib.cairo_reset_clip.argtypes = [ctypes.c_void_p]


# cairo_matrix_t as a REAL struct (cxx.h: double xx, yx, xy, yy, x0, y0).
# The first cut passed ctypes.create_string_buffer(48) where cairo wants a
# POINTER to the matrix — the writes went nowhere, the matrix read back all
# zeros, cairo_transform poisoned the CTM and every subsequent fill failed
# with CAIRO_STATUS_INVALID_MATRIX (status 5) — the empty-firi-pieces bug.
class CairoMatrix(ctypes.Structure):
    _fields_ = [
        ("xx", ctypes.c_double),
        ("yx", ctypes.c_double),
        ("xy", ctypes.c_double),
        ("yy", ctypes.c_double),
        ("x0", ctypes.c_double),
        ("y0", ctypes.c_double),
    ]


lib.cairo_matrix_init_identity.argtypes = [ctypes.POINTER(CairoMatrix)]
lib.cairo_matrix_scale.argtypes = [ctypes.POINTER(CairoMatrix), ctypes.c_double, ctypes.c_double]
lib.cairo_matrix_translate.argtypes = [ctypes.POINTER(CairoMatrix), ctypes.c_double, ctypes.c_double]
lib.cairo_matrix_rotate.argtypes = [ctypes.POINTER(CairoMatrix), ctypes.c_double]
lib.cairo_matrix_multiply.argtypes = [
    ctypes.POINTER(CairoMatrix),
    ctypes.POINTER(CairoMatrix),
    ctypes.POINTER(CairoMatrix),
]
lib.cairo_transform.argtypes = [ctypes.c_void_p, ctypes.POINTER(CairoMatrix)]
# Gradient patterns (firi/chessnut SVG fills).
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
    """Darken the white piece's BODY by its y position (the livius
    visibility tuning, second pass): every opaque pixel that is near-WHITE
    (the body — the outline is black, the shadow is transparent-grey) is
    blended from SHADE_TOP (at the piece's top) to SHADE_BOTTOM (at its
    bottom). Exact, no pattern/transform subtleties — the failure mode that
    ate two tuning passes. The piece's y-extent is the bbox of its opaque
    near-white pixels, so the gradient always spans exactly the body."""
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

# The SVG named colors the piece sets actually use (enumerated 2027-01-01:
# the arifantasy set's fill=/stroke= values are exactly white/black/none —
# no other color-carrying attributes). NOT the full CSS named-color list —
# a tiny table keeps the failure mode honest: an UNKNOWN keyword still raises
# below ("bad color ..."), NEVER a silent fallback (a wrong piece must not
# paint where the source asked for a color we don't know).
_NAMED_COLORS = {"white": "#ffffff", "black": "#000000"}


def parse_color(s):
    s = s.strip()
    if s == "none":
        return None
    # SVG named colors (case-insensitive — the two needed are canonically
    # lowercase; forgiving of a hand-edited SVG). An unknown keyword falls
    # through to the ValueError at the end — fail loudly, never guess.
    named = _NAMED_COLORS.get(s.lower())
    if named is not None:
        s = named
    m = re.fullmatch(r"#([0-9a-fA-F]{6})", s)
    if m:
        v = int(m.group(1), 16)
        return ((v >> 16) & 255) / 255, ((v >> 8) & 255) / 255, (v & 255) / 255
    # 3-digit hex (the firi set's `#000`): each digit doubles (#abc ->
    # #aabbcc).
    m = re.fullmatch(r"#([0-9a-fA-F]{3})", s)
    if m:
        d = m.group(1)
        v = int(d[0] * 2 + d[1] * 2 + d[2] * 2, 16)
        return ((v >> 16) & 255) / 255, ((v >> 8) & 255) / 255, (v & 255) / 255
    # 8-digit hex (#rrggbbaa — the firi gradient stops carry an alpha
    # suffix, `#999999ff`): the alpha is dropped (cairo paints the stops
    # at full opacity; the firi gradients are opaque anyway).
    m = re.fullmatch(r"#([0-9a-fA-F]{8})", s)
    if m:
        v = int(m.group(1)[:6], 16)
        return ((v >> 16) & 255) / 255, ((v >> 8) & 255) / 255, (v & 255) / 255
    raise ValueError(f"bad color {s!r}")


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


def _run_commands(cr, paths, scale):
    """Execute the path commands on context `cr` (the shared executor).
    Commands: M/L/H/V/C/S/Z (absolute + relative). Elliptical arcs (A/a,
    the fantasy set) are NOT handled here — the fantasy renderer flattens
    them into line segments beforehand."""
    for p in paths:
        x = y = 0.0
        started = False
        # Last cubic control point (for S: the reflection).
        prev_c2 = None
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
                        lib.cairo_move_to(cr, nx, ny)
                        started = True
                    else:
                        lib.cairo_line_to(cr, nx, ny)
                    x, y = nx, ny
                prev_c2 = None
            elif up == "L":
                for i in range(0, len(nums), 2):
                    nx, ny = nums[i], nums[i + 1]
                    if rel:
                        nx += x
                        ny += y
                    lib.cairo_line_to(cr, nx, ny)
                    x, y = nx, ny
                prev_c2 = None
            elif up == "H":
                for nx in nums:
                    if rel:
                        nx += x
                    lib.cairo_line_to(cr, nx, y)
                    x = nx
                prev_c2 = None
            elif up == "V":
                for ny in nums:
                    if rel:
                        ny += y
                    lib.cairo_line_to(cr, x, ny)
                    y = ny
                prev_c2 = None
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
                    prev_c2 = (x2, y2)
                    x, y = x3, y3
            elif up in ("Q", "T"):
                # SVG 2 quadratic curves (the rhosgfx set's q commands).
                # Q/T take ONE control point (+ endpoint); a quadratic is
                # converted to an equivalent cubic:
                #   C1 = P0 + 2/3 (Q - P0),  C2 = P1 + 2/3 (Q - P1).
                # T reflects the previous quadratic control point (like S
                # for cubics); without one, the control IS the endpoint.
                # prev_c2 doubles as "last control point" for the T
                # reflection (a Q's control plays the S role).
                for i in range(0, len(nums), 4):
                    if up == "Q":
                        x1, y1, x3, y3 = nums[i : i + 4]
                        if rel:
                            x1 += x
                            y1 += y
                            x3 += x
                            y3 += y
                    else:  # T
                        x3, y3 = nums[i : i + 2]
                        if rel:
                            x3 += x
                            y3 += y
                        if prev_c2 is None:
                            x1, y1 = x3, y3
                        else:
                            x1 = 2 * x - prev_c2[0]
                            y1 = 2 * y - prev_c2[1]
                    c1x = x + 2.0 / 3.0 * (x1 - x)
                    c1y = y + 2.0 / 3.0 * (y1 - y)
                    c2x = x3 + 2.0 / 3.0 * (x1 - x3)
                    c2y = y3 + 2.0 / 3.0 * (y1 - y3)
                    lib.cairo_curve_to(cr, c1x, c1y, c2x, c2y, x3, y3)
                    prev_c2 = (x1, y1)
                    x, y = x3, y3
            elif up == "S":
                for i in range(0, len(nums), 4):
                    x2, y2, x3, y3 = nums[i : i + 4]
                    if rel:
                        x2 += x
                        y2 += y
                        x3 += x
                        y3 += y
                    # Reflect the previous control point through the
                    # current point; if the previous command was not a C/S,
                    # the reflection is the current point itself.
                    if prev_c2 is None:
                        x1, y1 = x, y
                    else:
                        x1 = 2 * x - prev_c2[0]
                        y1 = 2 * y - prev_c2[1]
                    lib.cairo_curve_to(cr, x1, y1, x2, y2, x3, y3)
                    prev_c2 = (x2, y2)
                    x, y = x3, y3
            elif up == "Z":
                lib.cairo_close_path(cr)
                prev_c2 = None
            else:
                raise ValueError(f"unsupported command {cmd!r}")


def render_svg(svg_path, out_path):
    text = open(svg_path).read()
    # Collect paths in document order with fill/stroke/width attributes.
    paths = []
    for m in re.finditer(r"<path\s([^>]*)>", text, re.S):
        attrs = m.group(1)
        # d= anchored to the START of the attrs blob or after whitespace, so
        # we never match inside id="path2996-4" — but a path whose FIRST
        # attribute is d= (chessnut bN.svg's body) still matches. The plain
        # \sd= guard silently dropped that path (zero pixels for the body).
        dm = re.search(r'(?:(?<=\s)|^)d="([^"]*)"', attrs)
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
    # not expose through the ctypes table) keeps the effect identical to
    # the drag ghost's soft shadow the app already draws.
    if is_white:
        shadow_surface = lib.cairo_image_surface_create(ARGB32, SIZE, SIZE)
        sr = lib.cairo_create(shadow_surface)
        lib.cairo_scale(sr, scale, scale)
        lib.cairo_set_line_join(sr, LINE_JOIN_ROUND)
        lib.cairo_set_line_cap(sr, LINE_CAP_ROUND)
        # Fill the silhouette SOLID BLACK — the shadow's shape.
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


# ---------------------------------------------------------------------------
# The general SVG renderer (firi / chessnut sets).
#
# Supports the subset the vendored sets actually use:
#   * viewBox-fitted scaling (the source design space is whatever the
#     viewBox says — 100 / 800 units across the sets);
#   * path commands M/L/H/V/C/S/Z + elliptical arcs A (flattened into
#     line segments by cairo_arc);
#   * linear gradients (with xlink:href inheritance — the firi files
#     define one gradient and reference it through several), in both
#     objectBoundingBox (the default) and userSpaceOnUse units;
#   * per-path transform="translate(...)scale(...)" (the firi files);
#   * inline style="fill:...;stroke:...;stroke-width:..." AND attribute
#     fill/stroke/stroke-width (the chessnut files mix both);
#   * CSS class rules from <style> blocks + a colorway override + a
#     filter-reference skip (all three exercised by the dropped fantasy
#     set; the machinery stays — it is correct, and the firi/chessnut
#     renders are byte-identical with or without it).
# ---------------------------------------------------------------------------


def _parse_style_attrs(attrs):
    """fill/stroke/stroke-width from an attribute blob: inline style= first,
    then presentation attributes (both orders occur across the sets)."""
    out = {}
    style = re.search(r'style="([^"]*)"', attrs)
    if style:
        for decl in style.group(1).split(";"):
            if ":" in decl:
                k, v = decl.split(":", 1)
                out[k.strip()] = v.strip()
    for key in ("fill", "stroke", "stroke-width", "stroke-linecap", "stroke-linejoin"):
        m = re.search(rf'\b{key}="([^"]*)"', attrs)
        if m and key not in out:
            out[key] = m.group(1)
    return out


def _collect_style_rules(text):
    """Parse <style> blocks into {selector: {prop: value}} (keyed by the
    FULL selector, dot included — the lookup in render_svg_general
    prefixes the bare class name). Only simple class selectors."""
    rules = {}
    for m in re.finditer(r"<style[^>]*>(.*?)</style>", text, re.S):
        for sel, body in re.findall(r"([^{}]+)\{([^{}]*)\}", m.group(1)):
            sel = sel.strip()
            if not sel.startswith("."):
                continue
            decls = {}
            for decl in body.split(";"):
                if ":" in decl:
                    k, v = decl.split(":", 1)
                    decls[k.strip()] = v.strip()
            rules.setdefault(sel, {}).update(decls)
    return rules


def _collect_gradients(text):
    """{id: gradient dict} from <linearGradient> definitions. Stops keep
    their offset + color; the geometry (x1/y1/x2/y2, gradientUnits, the
    xlink:href chain) is resolved at paint time."""
    grads = {}
    # Two element forms occur across the vendored sets: the full form with
    # a closing tag and inner <stop> children (fantasy), and the
    # SELF-CLOSING form `<linearGradient ... />` with geometry only (the
    # firi defs' b/c/d — they carry coords + an xlink:href and no stops of
    # their own). The old regex required a closing tag, so every self-
    # closing gradient was skipped entirely.
    for m in re.finditer(
        r"<(linearGradient|radialGradient)((?:[^>\"']|\"[^\"]*\")*?)(/>|>(.*?)</\1>)", text, re.S
    ):
        attrs = m.group(2)
        inner = m.group(4) or ""
        gid = re.search(r'id="([^"]+)"', attrs)
        if not gid:
            continue
        stops = []
        for sm in re.finditer(r"<stop([^>]*)/>", inner):
            sa = sm.group(1)
            off = re.search(r'offset="([^"]+)"', sa)
            col = re.search(r'stop-color="([^"]+)"', sa)
            if not col:
                col = re.search(r'stop-color:\s*([^;"]+)', sa)
            if off and col:
                stops.append((float(off.group(1)), col.group(1).strip()))
        href = re.search(r'xlink:href="#([^"]+)"', attrs)
        units_m = re.search(r'gradientUnits="([^"]+)"', attrs)
        grads[gid.group(1)] = {
            "stops": stops,
            "href": href.group(1) if href else None,
            "x1": re.search(r'x1="([^"]+)"', attrs),
            "x2": re.search(r'x2="([^"]+)"', attrs),
            "y1": re.search(r'y1="([^"]+)"', attrs),
            "y2": re.search(r'y2="([^"]+)"', attrs),
            # `units_explicit` distinguishes an EXPLICIT gradientUnits from
            # the omitted default: per SVG 1.1, gradientUnits is NOT
            # inherited through xlink:href (only the geometry/stop refs
            # are), so the merge below must not carry it along the chain.
            "units": units_m.group(1) if units_m else "objectBoundingBox",
            "units_explicit": units_m is not None,
        }
    return grads


def _resolve_gradient(grads, gid, depth=0):
    """Follow the xlink:href chain to a gradient with stops, inheriting
    the GEOMETRY (x1/y1/x2/y2, gradientUnits) along the chain the same
    way the stops are inherited. The firi files define one base gradient
    (`a`, with the stops but no coords on the referrers) and reference it
    through `b`/`c`/`d` that carry only coords/units — reading the coords
    from the referencing element alone collapsed the gradient to a
    zero-length vector at (0,0) and the piece painted empty. (The
    gradientTransform on `d` is ignored for now — the eyes-on check
    catches any visible drift.)"""
    if gid not in grads or depth > 8:
        return None
    g = grads[gid]
    if not g["href"]:
        return g
    base = _resolve_gradient(grads, g["href"], depth + 1)
    if base is None:
        return g
    merged = dict(g)
    if not g["stops"]:
        merged["stops"] = base["stops"]
    for key in ("x1", "x2", "y1", "y2"):
        if g[key] is None and base[key] is not None:
            merged[key] = base[key]
    # gradientUnits is NOT inherited through xlink:href (SVG 1.1): the
    # referrer keeps its own explicit value or the objectBoundingBox
    # default. (The firi referrers carry an explicit userSpaceOnUse, so
    # this only matters for correctness of the rule, not for the output.)
    return merged


def _apply_transform(cr, transform):
    """Apply a transform="translate(x y) scale(s) rotate(a [cx cy])" string
    (the firi files use translate/scale; the rhosgfx king's cross-arm rect
    uses rotate(90 cx cy)). The matrices are REAL CairoMatrix structs passed
    by reference (see the struct's comment — a string buffer made every
    matrix read back zeros and poisoned the CTM with CAIRO_STATUS_INVALID
    _MATRIX)."""
    if not transform:
        return
    mat = CairoMatrix()
    lib.cairo_matrix_init_identity(ctypes.byref(mat))
    for m in re.finditer(r"(translate|scale|rotate)\(([^)]*)\)", transform):
        vals = [float(v) for v in re.findall(r"-?\d*\.?\d+(?:[eE][-+]?\d+)?", m.group(2))]
        # `tmp` MUST be initialized to identity before translate/scale/rotate:
        # all three MUTATE the matrix in place, so applying them to a
        # zeroed struct leaves it zeroed — the multiplied CTM became the
        # zero matrix and cairo_transform poisoned the context with
        # CAIRO_STATUS_INVALID_MATRIX (the empty-firi-pieces bug, second
        # cause after the string-buffer one).
        tmp = CairoMatrix()
        lib.cairo_matrix_init_identity(ctypes.byref(tmp))
        fn = m.group(1)
        if fn == "translate":
            lib.cairo_matrix_translate(ctypes.byref(tmp), vals[0], vals[1] if len(vals) > 1 else 0.0)
        elif fn == "scale":
            lib.cairo_matrix_scale(ctypes.byref(tmp), vals[0], vals[1] if len(vals) > 1 else vals[0])
        else:  # rotate(a) or rotate(a cx cy): rotation about (cx, cy)
            cx = vals[1] if len(vals) > 2 else 0.0
            cy = vals[2] if len(vals) > 2 else 0.0
            if cx or cy:
                lib.cairo_matrix_translate(ctypes.byref(tmp), cx, cy)
            lib.cairo_matrix_rotate(ctypes.byref(tmp), math.radians(vals[0]))
            if cx or cy:
                lib.cairo_matrix_translate(ctypes.byref(tmp), -cx, -cy)
        lib.cairo_matrix_multiply(ctypes.byref(mat), ctypes.byref(mat), ctypes.byref(tmp))
    lib.cairo_transform(cr, ctypes.byref(mat))


def _flatten_arc(nums, x, y, rel=False):
    """Yield the endpoint pairs of an elliptical arc flattened into line
    segments (the fantasy set's A commands). `nums` is the full parameter
    list (rx ry x-axis-rotation large-arc-flag sweep-flag x y, repeated).
    With `rel` the endpoint pairs are OFFSETS from the current point and
    are converted to absolute SEQUENTIALLY — each implicit repeated arc
    segment is relative to the PREVIOUS segment's endpoint, NOT to the
    command's starting point (the rhosgfx rook's battlement `a` commands
    carry two segments each; a batch conversion against the initial point
    threw the second segment off to negative coordinates — the phantom
    offset dark blob). Returns (points, end_x, end_y) in absolute user
    units."""
    pts = []
    i = 0
    while i + 7 <= len(nums):
        rx, ry, rot, large, sweep, tx, ty = nums[i : i + 7]
        if rel:
            tx += x
            ty += y
        large, sweep = int(large), int(sweep)
        rot = math.radians(rot)
        # Endpoint -> center parameterization (SVG spec F.6.5, as implemented
        # by resvg/skia). x1p/y1p is the START point relative to the chord
        # MIDPOINT in the rotated frame: (x1-x2)/2, NOT (x2-x1)/2. The
        # original code had this sign FLIPPED ((tx-x)/2), which put th1 at
        # the END point's angle — every arc was generated backwards (the
        # rhosgfx queen's cup showed a spike where the arc jumped from the
        # start to the end and traced back). With the correct sign the whole
        # F.6.5 chain is consistent and matches WebKit on all four flag
        # combinations of the queen's cup arc plus the king's base arc.
        dx2, dy2 = (x - tx) / 2.0, (y - ty) / 2.0
        cos_r, sin_r = math.cos(rot), math.sin(rot)
        x1p = cos_r * dx2 + sin_r * dy2
        y1p = -sin_r * dx2 + cos_r * dy2
        rx, ry = abs(rx), abs(ry)
        lam = (x1p * x1p) / (rx * rx) + (y1p * y1p) / (ry * ry)
        if lam > 1.0:
            s = math.sqrt(lam)
            rx, ry = rx * s, ry * s
        num = rx * rx * ry * ry - rx * rx * y1p * y1p - ry * ry * x1p * x1p
        den = rx * rx * y1p * y1p + ry * ry * x1p * x1p
        co = 0.0 if den == 0 else max(0.0, num / den)
        sq = math.sqrt(co)
        # The sign of sq picks WHICH of the two candidate centers: negative
        # when fA == fS, positive otherwise (spec F.6.5.3; verified against
        # WebKit on all four flag combinations).
        if large == sweep:
            sq = -sq
        cxp = sq * rx * y1p / ry
        cyp = -sq * ry * x1p / rx
        cx = cos_r * cxp - sin_r * cyp + (tx + x) / 2.0
        cy = sin_r * cxp + cos_r * cyp + (ty + y) / 2.0

        # Start angle (the START point relative to the center, in the rotated
        # frame) and the sweep delta. th1 is the start, th2 the end; the
        # sweep flag picks the direction — fS=1 sweeps the positive-angle
        # (increasing-theta) way, fS=0 the negative one. The large-arc flag
        # is already encoded in the center choice (the sq sign), so no
        # further dth adjustment is made. (Verified against WebKit's
        # rendering of all four flag combinations of the rhosgfx queen's cup
        # arc AND the king's base arc: every one reproduces to within a
        # pixel, and the first generated point lands on the start point.)
        ux1, uy1 = (x1p - cxp) / rx, (y1p - cyp) / ry
        ux2, uy2 = (-x1p - cxp) / rx, (-y1p - cyp) / ry
        th1 = math.atan2(uy1, ux1)
        th2 = math.atan2(uy2, ux2)
        dth = (th2 - th1) % (2 * math.pi)
        if not sweep:
            dth -= 2 * math.pi
        # Flatten with ~1 degree steps (a 933-unit viewBox -> sub-pixel
        # segments at 256 px output).
        steps = max(2, int(abs(dth) / math.radians(1.0)) + 1)
        for k in range(1, steps + 1):
            t = th1 + dth * k / steps
            px = cx + rx * math.cos(t) * cos_r - ry * math.sin(t) * sin_r
            py = cy + rx * math.cos(t) * sin_r + ry * math.sin(t) * cos_r
            pts.append((px, py))
        x, y = tx, ty
        i += 7
    return pts, x, y


def _rounded_rect_d(x, y, w, h, rx, ry):
    """A closed rounded-rectangle path (SVG <rect rx ry>). The corners are
    quarter elliptical arcs flattened to ~1-degree line segments (the same
    flattening _flatten_arc uses); rx/ry of 0 give sharp corners."""
    rx = min(rx, w / 2.0)
    ry = min(ry, h / 2.0)
    if rx <= 0 or ry <= 0:
        return f"M{x} {y}h{w}v{h}h{-w}z"
    pts = []

    def corner(cx, cy, a0, a1):
        steps = max(2, int(abs(a1 - a0) / math.radians(1.0)) + 1)
        for k in range(steps + 1):
            t = a0 + (a1 - a0) * k / steps
            pts.append((cx + rx * math.cos(t), cy + ry * math.sin(t)))

    # Start at the top edge just right of the top-left corner; go clockwise
    # (top -> right -> bottom -> left), SVG y-down.
    pts.append((x + rx, y))
    pts.append((x + w - rx, y))
    corner(x + w - rx, y + ry, -math.pi / 2, 0.0)  # top-right
    pts.append((x + w, y + h - ry))
    corner(x + w - rx, y + h - ry, 0.0, math.pi / 2)  # bottom-right
    pts.append((x + rx, y + h))
    corner(x + rx, y + h - ry, math.pi / 2, math.pi)  # bottom-left
    pts.append((x, y + ry))
    corner(x + rx, y + ry, math.pi, 3 * math.pi / 2)  # top-left
    d = f"M{pts[0][0]:.4f} {pts[0][1]:.4f}"
    for px, py in pts[1:]:
        d += f"L{px:.4f} {py:.4f}"
    return d + "Z"


def _circle_d(cx, cy, r):
    """A closed circle path (SVG <circle>), flattened to ~1-degree segments."""
    steps = max(8, int(2 * math.pi / math.radians(1.0)) + 1)
    pts = []
    for k in range(steps):
        t = 2 * math.pi * k / steps
        pts.append((cx + r * math.cos(t), cy + r * math.sin(t)))
    d = f"M{pts[0][0]:.4f} {pts[0][1]:.4f}"
    for px, py in pts[1:]:
        d += f"L{px:.4f} {py:.4f}"
    return d + "Z"


def _ellipse_d(cx, cy, rx, ry):
    """An <ellipse> as path data: two elliptical-arc halves (the SVG arc
    parameterization _flatten_arc already implements). The Sahne knights'
    eye is an <ellipse> with a rotate(a cx cy) transform — the transform is
    applied by the paint loop (the same contract as <rect>/<circle>), NOT
    baked into the path."""
    if rx <= 0 or ry <= 0:
        return None
    # Start at the leftmost point; sweep 180 deg to the right, then back.
    return (
        f"M{cx - rx:.4f} {cy:.4f}"
        f"A{rx:.4f} {ry:.4f} 0 0 1 {cx + rx:.4f} {cy:.4f}"
        f"A{rx:.4f} {ry:.4f} 0 0 1 {cx - rx:.4f} {cy:.4f}Z"
    )


def _shape_to_d(rect_attrs=None, circle_attrs=None, ellipse_attrs=None):
    """Convert a <rect>, <circle> or <ellipse> attribute blob to equivalent
    path data. Returns None if the element is missing/invalid. Only the
    attributes the vendored sets actually use are handled: rect x/y/width/
    height/rx/ry, circle cx/cy/r, ellipse cx/cy/rx/ry (the transform= is
    applied separately by the paint loop, NOT baked into the path)."""

    def num(attrs, name, default=0.0):
        m = re.search(rf'\b{name}="([^"+]*)"', attrs)
        return float(m.group(1)) if m else default

    if rect_attrs is not None:
        x = num(rect_attrs, "x")
        y = num(rect_attrs, "y")
        w = num(rect_attrs, "width")
        h = num(rect_attrs, "height")
        rx = num(rect_attrs, "rx", num(rect_attrs, "ry"))
        ry = num(rect_attrs, "ry", rx)
        if w <= 0 or h <= 0:
            return None
        return _rounded_rect_d(x, y, w, h, rx, ry)
    if circle_attrs is not None:
        cx = num(circle_attrs, "cx")
        cy = num(circle_attrs, "cy")
        r = num(circle_attrs, "r")
        if r <= 0:
            return None
        return _circle_d(cx, cy, r)
    if ellipse_attrs is not None:
        cx = num(ellipse_attrs, "cx")
        cy = num(ellipse_attrs, "cy")
        rx = num(ellipse_attrs, "rx")
        ry = num(ellipse_attrs, "ry")
        return _ellipse_d(cx, cy, rx, ry)
    return None


def _build_path(cr, d, svg_path):
    """Build the cairo current path from SVG path data `d` (M/L/H/V/C/S/Q/T/
    A/Z, relative and absolute). Used by BOTH the main paint loop and the
    clip-path builder — ONE implementation of the command set (the recorded
    S-double-offset / Q-cubic-conversion / sequential-relative-arc lessons
    live here, once)."""
    x = y = 0.0
    started = False
    prev_c2 = None
    for cmd, nums in tokenize(d):
        up = cmd.upper()
        rel = cmd.islower()
        if up == "M":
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
            prev_c2 = None
        elif up == "L":
            for i in range(0, len(nums), 2):
                nx, ny = nums[i], nums[i + 1]
                if rel:
                    nx += x
                    ny += y
                lib.cairo_line_to(cr, nx, ny)
                x, y = nx, ny
            prev_c2 = None
        elif up == "H":
            for nx in nums:
                if rel:
                    nx += x
                lib.cairo_line_to(cr, nx, y)
                x = nx
            prev_c2 = None
        elif up == "V":
            for ny in nums:
                if rel:
                    ny += y
                lib.cairo_line_to(cr, x, ny)
                y = ny
            prev_c2 = None
        elif up in ("C", "S"):
            stride = 6 if up == "C" else 4
            for i in range(0, len(nums), stride):
                if up == "C":
                    x1, y1, x2, y2, x3, y3 = nums[i : i + 6]
                    if rel:
                        x1 += x
                        y1 += y
                        x2 += x
                        y2 += y
                        x3 += x
                        y3 += y
                else:
                    # S (smooth cubic): the FIRST control point is the
                    # reflection of the previous cubic's second control
                    # point through the current point — already an
                    # ABSOLUTE coordinate; it must NOT get the relative
                    # offset added again (the double-offset threw the
                    # control point ~33 units away and smeared a spike
                    # across the piece — the rhosgfx bishop/queen/king
                    # artifacts). Only the command's OWN parameters
                    # (x2/y2/x3/y3) are relative offsets.
                    x2, y2, x3, y3 = nums[i : i + 4]
                    if rel:
                        x2 += x
                        y2 += y
                        x3 += x
                        y3 += y
                    if prev_c2 is None:
                        x1, y1 = x, y
                    else:
                        x1 = 2 * x - prev_c2[0]
                        y1 = 2 * y - prev_c2[1]
                lib.cairo_curve_to(cr, x1, y1, x2, y2, x3, y3)
                prev_c2 = (x2, y2)
                x, y = x3, y3
        elif up in ("Q", "T"):
            # SVG 2 quadratic curves (the rhosgfx set's q commands).
            # Q/T take ONE control point (+ endpoint); a quadratic is
            # converted to an equivalent cubic:
            #   C1 = P0 + 2/3 (Q - P0),  C2 = P1 + 2/3 (Q - P1).
            # T reflects the previous quadratic control point (like S
            # for cubics); without one, the control IS the endpoint.
            # prev_c2 doubles as "last control point" for the T
            # reflection (a Q's control plays the S role).
            for i in range(0, len(nums), 4):
                if up == "Q":
                    x1, y1, x3, y3 = nums[i : i + 4]
                    if rel:
                        x1 += x
                        y1 += y
                        x3 += x
                        y3 += y
                else:  # T
                    x3, y3 = nums[i : i + 2]
                    if rel:
                        x3 += x
                        y3 += y
                    if prev_c2 is None:
                        x1, y1 = x3, y3
                    else:
                        x1 = 2 * x - prev_c2[0]
                        y1 = 2 * y - prev_c2[1]
                c1x = x + 2.0 / 3.0 * (x1 - x)
                c1y = y + 2.0 / 3.0 * (y1 - y)
                c2x = x3 + 2.0 / 3.0 * (x1 - x3)
                c2y = y3 + 2.0 / 3.0 * (y1 - y3)
                lib.cairo_curve_to(cr, c1x, c1y, c2x, c2y, x3, y3)
                prev_c2 = (x1, y1)
                x, y = x3, y3
        elif up == "A":
            # The relative form (a) carries endpoint OFFSETS —
            # _flatten_arc converts them SEQUENTIALLY (each implicit
            # repeated segment is relative to the previous segment's
            # endpoint; a batch conversion against the command's start
            # point threw multi-segment `a` commands off — the rhosgfx
            # rook's phantom offset blob).
            pts, x, y = _flatten_arc(nums, x, y, rel=rel)
            for px, py in pts:
                lib.cairo_line_to(cr, px, py)
            prev_c2 = None
        elif up == "Z":
            lib.cairo_close_path(cr)
            prev_c2 = None
        else:
            raise ValueError(f"unsupported command {cmd!r} in {svg_path}")


def _collect_defs(text):
    """Collect the <defs> shapes and <clipPath> definitions by id (the Sahne
    set's <use href="#id"> / clip-path="url(#id)" — scope record 2027-01-01).

    Returns (shapes, clips): shapes maps an id to {"d", "transform"} (the
    referenced <path>/<rect>/<circle>/<ellipse> — the transform= is kept and
    applied by the paint loop, the same contract as a direct shape element);
    clips maps an id to the list of its child shape ids (a <clipPath> wraps
    a <use href="#x"> or a bare shape — the child ids resolve through the
    SAME shapes map, so a clip of a <use> works).

    The defs are scanned in a PRE-PASS, separate from the document-order
    collector: the <defs> block must NOT paint (an SVG <defs> child is never
    rendered directly — it exists to be referenced), and a <use> may forward-
    reference a shape defined LATER in the file. The shipped sets are
    UNAFFECTED by this pass: rhosgfx's <defs> hold only <style> rules (no
    shapes), livius/arifantasy have no <defs> shapes at all, and NO shipped
    SVG references a def by id (url(#/href="# = 0 files — verified
    2027-01-01) — the new code paths are unreachable for them; the
    byte-identity gate is the proof)."""
    shapes = {}
    clips = {}
    defs_blocks = [
        m.group(1)
        for m in re.finditer(r"<defs[^>]*>(.*?)</defs>", text, re.S)
    ]
    # A <clipPath> may live outside <defs> in principle; scan the whole text
    # for clipPath elements (the shipped sets have none — unreachable).
    search_texts = defs_blocks + [text]
    for block in search_texts:
        for m in re.finditer(r'<clipPath\b([^>]*)>(.*?)</clipPath>', block, re.S):
            cid = re.search(r'\bid="([^"]+)"', m.group(1))
            if not cid:
                continue
            child_ids = []
            for um in re.finditer(
                r'<use\b[^>]*?(?:href|xlink:href)="#([^"]+)"', m.group(2)
            ):
                child_ids.append(um.group(1))
            for sm in re.finditer(
                r'<(path|rect|circle|ellipse)\b[^>]*?\bid="([^"]+)"', m.group(2)
            ):
                child_ids.append(sm.group(2))
            clips[cid.group(1)] = child_ids
    for block in defs_blocks:
        for m in re.finditer(
            r'<(path|rect|circle|ellipse)\b([^>]*?\bid="([^"]+)"[^>]*)>', block
        ):
            tag, attrs, sid = m.group(1), m.group(2), m.group(3)
            if tag == "path":
                dm = re.search(r'(?:(?<=\s)|^)d="([^"]*)"', attrs)
                if not dm:
                    continue
                d = dm.group(1)
            else:
                rect_a = attrs if tag == "rect" else None
                circ_a = attrs if tag == "circle" else None
                ell_a = attrs if tag == "ellipse" else None
                d = _shape_to_d(rect_a, circ_a, ell_a)
                if d is None:
                    continue
            tm = re.search(r'transform="([^"]+)"', attrs)
            shapes[sid] = {"d": d, "transform": tm.group(1) if tm else None}
    return shapes, clips


def render_svg_general(svg_path, out_path, colorway=None, margin_frac=0.0):
    """Render one SVG of the firi/chessnut/fantasy sets to SIZE x SIZE.

    `colorway` (optional): {placeholder_hex: real_color} substitutions —
    the fantasy set's configure-page markers (#ff0000/#00ff00).
    `margin_frac`: the piece is scaled to (1 - 2*margin_frac) of the
    canvas and centered (the fantasy renders breathe a little).
    """
    text = open(svg_path).read()
    vb = re.search(r'viewBox="([^"]+)"', text)
    if not vb:
        raise ValueError(f"no viewBox in {svg_path}")
    vx, vy, vw, vh = [float(v) for v in vb.group(1).replace(",", " ").split()]

    rules = _collect_style_rules(text)
    grads = _collect_gradients(text)
    # The <defs> shapes + <clipPath> defs by id (the Sahne set's
    # <use href="#id"> / clip-path="url(#id)" — scope record 2027-01-01).
    # Empty for the shipped sets (verified: rhosgfx's defs hold only <style>
    # rules; livius/arifantasy have no defs shapes; no shipped SVG references
    # a def by id) — the new branches below are unreachable for them.
    def_shapes, def_clips = _collect_defs(text)

    # Inherited presentation attributes from the ROOT <svg> tag first: SVG
    # presentation attributes inherit from the root (the arifantasy set's
    # root is `<svg ... fill="none">` and its outline/detail paths carry NO
    # fill attribute — they rely on that inheritance; without the seed they
    # fell through to the missing-fill default below and the white pieces
    # rendered as black blobs — the Gap-2 root-cause, traced + pixel-proven
    # 2027-01-01). Attribute form only (fill/stroke/stroke-width — NOT
    # style=, matching _parse_style_attrs' attribute parsing); the
    # `"</svg>" in attrs` guard skips a false match when there is no root
    # open tag. All 12 vendored SVGs have NO root presentation attributes,
    # so the seed is {} for them — structurally byte-identical (verified:
    # livius 12/12 + rhosgfx 12/12 re-render byte-identical after the change).
    group_style = {}
    svg_root = re.search(r"<svg\b([^>]*)>", text)
    if svg_root and "</svg>" not in svg_root.group(1):
        for k in ("fill", "stroke", "stroke-width"):
            km = re.search(rf'\b{k}="([^"]*)"', svg_root.group(1))
            if km:
                group_style[k] = km.group(1)

    # Inherited presentation attributes from ancestor <g> elements: the
    # firi files wrap their paths in `<g stroke="#000">` and the paths
    # carry NO stroke of their own — without this inheritance every firi
    # piece rendered as a bare gradient fill with no outline (and the
    # 8-digit-hex gradient stops failed, leaving the canvases empty).
    # The vendored sets use flat, non-nested groups, so a running dict of
    # the innermost enclosing group's style attrs is enough. A <g> open
    # OVERWRITES the root seed per key (the existing semantics — the root
    # is the base of the inheritance chain, a <g> narrows it).
    paths = []
    # <g> open/close, <path>, <rect> and <circle> are all collected in
    # DOCUMENT ORDER (the rhosgfx king's cross-arm <rect> and the pawn/queen
    # <circle> details paint BETWEEN the <path> layers — a path-only
    # collector dropped them and the cross lost its horizontal arm).
    for m in re.finditer(
        r"<g\b([^>]*)>|</g>|<path\s([^>]*)>|<rect\s([^>]*)>|<circle\s([^>]*)>"
        r"|<ellipse\s([^>]*)>|<use\b([^>]*)>|<clipPath\b([^>]*)>",
        text,
        re.S,
    ):
        if m.group(0) == "</g>":
            group_style = {}
            continue
        if m.group(1) is not None:
            gs = _parse_style_attrs(m.group(1))
            for k in ("fill", "stroke", "stroke-width"):
                if k in gs:
                    group_style[k] = gs[k]
            continue
        # <clipPath> is a DEFINITION container (the Sahne set's clips wrap a
        # <use href="#x">) — it never paints; the clip is applied at the
        # referencing element's paint time (the clip_id arm below).
        # (Group 7 = clipPath — `</g>` carries NO capture group, so the
        # alternation's groups are g=1, path=2, rect=3, circle=4, ellipse=5,
        # use=6, clipPath=7.)
        if m.group(7) is not None:
            continue
        # <use href="#id"> (the Sahne set's paint idiom: a <use> of a <defs>
        # shape carrying its OWN fill/stroke — the referenced shape has none)
        # resolves to the referenced shape's path data, painted in document
        # order with the use element's style winning (the merged style below
        # already gives the element's own attrs precedence over the group).
        if m.group(6) is not None:
            attrs = m.group(6)
            hm = re.search(r'(?:href|xlink:href)="#([^"]+)"', attrs)
            if not hm:
                continue
            ref = def_shapes.get(hm.group(1))
            if ref is None:
                continue
            dm = ref["d"]
            # The referenced shape's OWN transform composes with the <use>'s
            # (the Sahne knights' eye: an ellipse with rotate(a cx cy),
            # referenced by a <use> inside a clipPath).
            use_tm = re.search(r'transform="([^"]+)"', attrs)
            tms = [t for t in (ref["transform"], use_tm.group(1) if use_tm else None) if t]
            attrs = attrs + (" transform=\"" + " ".join(tms) + "\"" if tms else "")
            # The <use> arm resolved `dm` itself — skip the shape/path
            # conversion branches below (a <use> match has m.group(2) = None,
            # which would crash the d= extraction).
            use_resolved = True
        else:
            use_resolved = False
        # <rect> / <circle> / <ellipse> carry NO d= — convert them to an
        # equivalent path `d` here so the single paint loop below stays
        # unchanged. The rhosgfx set uses <rect rx ry [transform=rotate]>
        # (the king's cross arm) and <circle> (the pawn/queen head details);
        # the Sahne knights' eye is an <ellipse> (the transform= rides the
        # same paint-loop contract).
        if use_resolved:
            pass
        elif m.group(3) is not None or m.group(4) is not None or m.group(5) is not None:
            dm = _shape_to_d(m.group(3), m.group(4), m.group(5))
            attrs = (
                m.group(3)
                if m.group(3) is not None
                else (m.group(4) if m.group(4) is not None else m.group(5))
            )
            if dm is None:
                continue
        else:
            attrs = m.group(2)
            # d= anchored to the START of the attrs blob or after whitespace
            # (never inside id="path2996-4") — a path whose FIRST attribute is
            # d= (chessnut bN.svg's body) must still match; the plain \sd= guard
            # silently dropped it (the zero-pixel knight body).
            dm = re.search(r'(?:(?<=\s)|^)d="([^"]*)"', attrs)
            if not dm:
                continue
        # Group-inherited attrs are the LOWEST precedence; the path's own
        # inline style / attributes / CSS classes win over them.
        merged = dict(group_style)
        merged.update(_parse_style_attrs(attrs))
        # CSS class rules (lowest precedence among the path's own), then
        # inline/attribute wins. The rules dict is keyed by the FULL
        # selector (`.base`, `.shadow` — _collect_style_rules keeps the
        # dot), while the class attribute carries the BARE name (`base
        # shadow`): the lookup MUST prefix the dot. The missing prefix
        # meant NO class rule ever applied — the fantasy set's stroke
        # widths, its #ff0000 stroke placeholder AND its `.shadow` filter
        # rule were all silently dropped (the black-knight bug: the
        # blurred drop-shadow path painted as a hard black silhouette).
        for cls in (re.search(r'class="([^"]+)"', attrs) or [None, ""])[1].split():
            sel = "." + cls
            if sel in rules:
                base = rules[sel]
                for k, v in base.items():
                    merged.setdefault(k, v)
        fill = merged.get("fill")
        stroke = merged.get("stroke")
        width = float(merged.get("stroke-width", "1").rstrip("px"))
        # SVG semantics: a path with NO fill declaration defaults to BLACK
        # (fill:#000000). The chessnut black files rely on exactly this —
        # their paths carry no fill at all, only light #F2F2F2 detail
        # strokes over a black body; treating "missing fill" as "no fill"
        # rendered the black pieces as bare light strokes (near-white on
        # both squares — the luminance check flagged them).
        if fill is None:
            fill = "#000000"
        if colorway:
            for ph, real in colorway.items():
                if fill == ph:
                    fill = real
                if stroke == ph:
                    stroke = real
        # SKIP filter-referencing paths (the fantasy set's `shadow` path:
        # class "base shadow" -> .shadow { filter:url(#filterBlur) }, a
        # Gaussian-blurred drop shadow). cairo has no filter support, so
        # the shadow painted as a HARD black silhouette; for most letters
        # the body covers it, but the KNIGHT's silhouette is asymmetric —
        # the black shadow peeked out around the whole piece and rendered
        # BOTH knights as black blobs (the user's eyes-on report: "all
        # knights are black ... only in fantasy"). The blur is
        # decorative; skipping it is faithful to the SVG's intent (a
        # soft, barely-visible shadow) — a hard-edged one never is.
        if "filter:" in merged or "filter" in merged:
            continue
        # `dm` is a Match for <path> (group 1 = the d= value) and a plain
        # string for <rect>/<circle> (the converted path data).
        d_attr = dm.group(1) if hasattr(dm, "group") else dm
        # clip-path="url(#id)" (the Sahne set's shading accents: a <g> or a
        # path clipped to a <defs> shape's outline). The id is resolved at
        # paint time against def_clips; an unresolved clip paints UNCLIPPED
        # (the magenta-unresolved-gradient precedent — loud in the eyes-on,
        # never a crash).
        clip_m = re.search(r'clip-path="url\(#([^)]+)\)"', attrs)
        paths.append(
            {
                "d": d_attr,
                "fill": fill,
                "stroke": stroke,
                "width": width,
                "transform": (re.search(r'transform="([^"]+)"', attrs) or [None, None])[1],
                "clip": clip_m.group(1) if clip_m else None,
            }
        )
    if not paths:
        raise ValueError(f"no paths in {svg_path}")

    surface = lib.cairo_image_surface_create(ARGB32, SIZE, SIZE)
    cr = lib.cairo_create(surface)
    lib.cairo_set_line_join(cr, LINE_JOIN_ROUND)
    lib.cairo_set_line_cap(cr, LINE_CAP_ROUND)
    scale = SIZE / max(vw, vh)
    off = (SIZE - vw * scale) / 2.0, (SIZE - vh * scale) / 2.0
    if margin_frac > 0:
        scale *= 1.0 - 2.0 * margin_frac
        off = (SIZE - vw * scale) / 2.0, (SIZE - vh * scale) / 2.0
    lib.cairo_translate(cr, off[0] - vx * scale, off[1] - vy * scale)
    lib.cairo_scale(cr, scale, scale)

    for p in paths:
        lib.cairo_save(cr)
        _apply_transform(cr, p["transform"])
        # --- the clip (the Sahne set's clip-path="url(#id)") ---
        # The clip geometry is built in USER space (the CTM is already
        # transformed — the same space the path is painted in), clipped,
        # then the path is painted inside the clip. cairo_clip consumes the
        # current path, so the path is (re)b BELOW the clip call.
        clip_id = p.get("clip")
        if clip_id and clip_id in def_clips:
            for cid in def_clips[clip_id]:
                ref = def_shapes.get(cid)
                if ref is None:
                    continue
                lib.cairo_save(cr)
                _apply_transform(cr, ref["transform"])
                _build_path(cr, ref["d"], svg_path)
                lib.cairo_clip(cr)
                lib.cairo_restore(cr)
        # --- the path ---
        _build_path(cr, p["d"], svg_path)
        # --- paint ---
        # `pat` must exist for the post-fill cleanup below on EVERY path
        # (not just gradient fills) — the UnboundLocalError on chessnut's
        # plain-color fills was exactly this.
        pat = None
        if p["fill"] and p["fill"] not in ("none",):
            if p["fill"].startswith("url("):
                # `url(#a)` -> the id WITHOUT the hash (the grads dict is
                # keyed by the bare id — keeping the '#' made every firi
                # gradient resolve to None and the pieces paint empty).
                gid = p["fill"][4 : p["fill"].index(")")].lstrip("#")
                g = _resolve_gradient(grads, gid)
                if g:
                    if g["units"] == "userSpaceOnUse":
                        x1 = float(g["x1"].group(1)) if g["x1"] else 0.0
                        x2 = float(g["x2"].group(1)) if g["x2"] else 1.0
                        y1 = float(g["y1"].group(1)) if g["y1"] else 0.0
                        y2 = float(g["y2"].group(1)) if g["y2"] else 0.0
                    else:
                        # objectBoundingBox: the path's bbox is unknown to
                        # the parser without executing it — approximate with
                        # the whole viewBox (the vendored gradients span the
                        # piece anyway; the eyes-on check catches drift).
                        x1, y1 = vx, vy
                        x2 = vx + vw
                        y2 = vy
                    pat = lib.cairo_pattern_create_linear(x1, y1, x2, y2)
                    for off_f, col in g["stops"]:
                        c = parse_color(col)
                        lib.cairo_pattern_add_color_stop_rgba(pat, off_f, *c, 1.0)
                    lib.cairo_set_source(cr, pat)
                else:
                    lib.cairo_set_source_rgba(cr, 1.0, 0.0, 1.0, 1.0)  # magenta = unresolved
            else:
                lib.cairo_set_source_rgba(cr, *parse_color(p["fill"]), 1.0)
            # cairo_fill CLEARS the current path after painting — a stroke
            # AFTER a fill on the SAME path would stroke an empty path (the
            # blank-stroke gap: root-caused 2027-01-01, path-extents trace +
            # pixel proof). Use fill_preserve ONLY when this path also carries
            # a stroke; plain fill otherwise — UNCONDITIONAL fill_preserve is
            # NOT safe (it accumulates paths across the whole render: traced,
            # livius wk's fills all see growing extents). The vendored sets
            # have no fill+stroke paths today, so this is byte-identity-safe
            # for them (verified: livius 12/12 + rhosgfx 12/12 byte-identical
            # after the change).
            if p["stroke"] and p["stroke"] != "none":
                lib.cairo_fill_preserve(cr)
            else:
                lib.cairo_fill(cr)
            if pat:
                lib.cairo_pattern_destroy(pat)
        if p["stroke"] and p["stroke"] != "none":
            lib.cairo_set_source_rgba(cr, *parse_color(p["stroke"]), 1.0)
            lib.cairo_set_line_width(cr, p["width"])
            lib.cairo_stroke(cr)
        lib.cairo_restore(cr)

    status = lib.cairo_surface_write_to_png(surface, out_path.encode())
    lib.cairo_surface_destroy(surface)
    lib.cairo_destroy(cr)
    if status != 0:
        raise RuntimeError(f"cairo_write_to_png failed for {svg_path}")
    print(f"  {os.path.basename(svg_path)} -> {os.path.basename(out_path)}")


# NOTE: the library history, all dropped 2027-01-01 by the user's words:
# fantasy + staunton ("eliminate the staunton and fantasy sets, they are
# looking not good" — eyes-on verdict), then firi + chessnut ("only take
# licence free pieces" — narrowed to CC0/public-domain sets only). The
# general renderer (render_svg_general) and its CSS-class / filter /
# colorway machinery STAY — it is correct, tested against the dropped
# sets' sources, and the livius path is byte-identical with or without
# it (livius uses the separate hand-rolled render_svg below).


def render_set_livius():
    svgs = sorted(glob.glob(os.path.join(HERE, "livius", "[wb][kqrbnp].svg")))
    if len(svgs) != 12:
        sys.exit(f"expected 12 SVGs in livius/, found {len(svgs)}")
    for svg in svgs:
        name = os.path.splitext(os.path.basename(svg))[0]  # wk, bk, ...
        out = os.path.join(HERE, f"pieces_{name}.png")
        render_svg(svg, out)


def render_set_rhosgfx():
    # rhosgfx (RhosGFX, CC0 1.0 — the library's "license-free" set; see
    # assets/pieces/rhosgfx/PROVENANCE). The general renderer handles
    # everything these SVGs use: the 72-unit viewBox, the CSS class fills
    # (.cls-2/.cls-3), the SVG 2 `q` quadratic curves, the relative `a`
    # arcs (multi-segment), the <rect> cross-arm and <circle> head details,
    # and the rotate(90 cx cy) transform. Verified piece-for-piece against
    # WebKit's rendering (the set is designed for it).
    src = os.path.join(HERE, "rhosgfx")
    svgs = sorted(glob.glob(os.path.join(src, "[wb][KQRBNP].svg")))
    if len(svgs) != 12:
        sys.exit(f"expected 12 SVGs in rhosgfx/, found {len(svgs)}")
    for svg in svgs:
        name = os.path.splitext(os.path.basename(svg))[0].lower()  # wK -> wk
        out = os.path.join(HERE, f"rhosgfx_{name}.png")
        render_svg_general(svg, out)


def render_set_arifantasy():
    # arifantasy (the author "ari", CC0 1.0 — the sweep's gate-passing find;
    # see assets/pieces/arifantasy/PROVENANCE). The general renderer handles
    # everything these SVGs use AFTER the three Gap fixes: the named colors
    # white/black (Gap 1, 32efb14), the root `<svg fill="none">` inheritance
    # (Gap 2, 1c779d6) and the fill+stroke-on-one-path stroke (Gap 3,
    # d0702c3). The upstream SVG names carry spaces ("white king.svg") — the
    # vendored copies are RENAMED to the [wb][KQRBNP].svg convention (the
    # content is byte-identical; the per-file sha256 is in PROVENANCE). The
    # 12/12 AS-IS positive proof is recorded in handoff.md at 32efb14.
    src = os.path.join(HERE, "arifantasy")
    svgs = sorted(glob.glob(os.path.join(src, "[wb][KQRBNP].svg")))
    if len(svgs) != 12:
        sys.exit(f"expected 12 SVGs in arifantasy/, found {len(svgs)}")
    for svg in svgs:
        name = os.path.splitext(os.path.basename(svg))[0].lower()  # wK -> wk
        out = os.path.join(HERE, f"arifantasy_{name}.png")
        render_svg_general(svg, out)


def render_set_sahne():
    # sahne (BarioIsCoding, MIT-0 — NOT CC0; the library's CC0-only rule is
    # widened by the user's explicit exception, see
    # assets/pieces/sahne/PROVENANCE). The general renderer handles
    # everything these SVGs use AFTER the use/clipPath capability (commit
    # fa07888): the <use href="#id"> resolution, the clip-path="url(#id)"
    # shading accents, and the knights' <ellipse> eye with rotate(a cx cy).
    # The upstream names already carry the [wb][kqrbnp].svg convention (no
    # rename). The repo ALSO carries a root duplicate + a checkers/ dir —
    # vendored from the set folder ONLY.
    src = os.path.join(HERE, "sahne")
    svgs = sorted(glob.glob(os.path.join(src, "[wb][kqrbnp].svg")))
    if len(svgs) != 12:
        sys.exit(f"expected 12 SVGs in sahne/, found {len(svgs)}")
    for svg in svgs:
        name = os.path.splitext(os.path.basename(svg))[0].lower()  # wK -> wk
        out = os.path.join(HERE, f"sahne_{name}.png")
        render_svg_general(svg, out)


def main():
    which = sys.argv[1] if len(sys.argv) > 1 else "all"
    sets = {
        "livius": render_set_livius,
        "rhosgfx": render_set_rhosgfx,
        "arifantasy": render_set_arifantasy,
        "sahne": render_set_sahne,
    }
    if which == "all":
        for fn in sets.values():
            print(f"== {fn.__name__} ==")
            fn()
    elif which in sets:
        print(f"== {which} ==")
        sets[which]()
    else:
        sys.exit(f"unknown set {which!r} (choose from {', '.join(sets)})")
    print("done")


if __name__ == "__main__":
    main()