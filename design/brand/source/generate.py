"""Generate Rakitra brand SVGs from the Figma "Rakitra · Sistem logo" geometry.

Usage (from the repository root):
    python3 -I design/brand/source/generate.py design/brand/source/wordmark-outline.txt design/brand
"""
import math
import os
import re
import sys

ORANGE, DARK_ORANGE, CHARCOAL, WHITE, BLACK = "#FF9100", "#A64B00", "#1F2024", "#FFFFFF", "#000000"


def fmt(v, dec=3):
    s = f"{round(v, dec):.{dec}f}".rstrip("0").rstrip(".")
    if s in ("-0", ""):
        s = "0"
    if s.startswith("0."):
        s = s[1:]
    elif s.startswith("-0."):
        s = "-" + s[2:]
    return s


def join_nums(nums):
    out = ""
    for n in nums:
        if out and not n.startswith("-") and not (n.startswith(".") and "." in re.split(r"[ \-]", out)[-1]):
            out += " "
        out += n
    return out


# ---------------------------------------------------------------- symbol
def symbol_path(m, R, t, uh):
    """Symbol outline. m: bar height/column width, R: arch outer radius,
    t: arch thickness, uh: height of the short upper-right block."""
    W = 2 * R + m
    A = m + uh          # top of the arches
    B = A + R           # baseline (bottom) of the symbol
    r = R - t           # arch inner radius
    f = fmt
    parts = [
        # top bar with rounded top-right corner, merged with the short block
        f"M0 0H{f(W - m)}A{f(m)} {f(m)} 0 0 1 {f(W)} {f(m)}V{f(A)}H{f(W - m)}V{f(m)}H0Z",
        # left arch (quarter ring)
        f"M0 {f(B)}A{f(R)} {f(R)} 0 0 1 {f(R)} {f(A)}V{f(A + t)}A{f(r)} {f(r)} 0 0 0 {f(t)} {f(B)}Z",
        # right arch
        f"M{f(R)} {f(B)}A{f(R)} {f(R)} 0 0 1 {f(2 * R)} {f(A)}V{f(A + t)}A{f(r)} {f(r)} 0 0 0 {f(R + t)} {f(B)}Z",
        # tall lower block
        f"M{f(2 * R)} {f(B - r)}H{f(W)}V{f(B)}H{f(2 * R)}Z",
    ]
    return "".join(parts), W, B


SYM_D, SYM_W, SYM_H = symbol_path(100, 250, 100, 71)   # 600 x 421, matches Figma (m = 86/6)


# ---------------------------------------------------------------- wordmark
def parse_path(d):
    toks = re.findall(r"[MLHVCZmlhvcz]|-?(?:\d+\.?\d*|\.\d+)(?:e[-+]?\d+)?", d)
    cmds, i, cur = [], 0, None
    while i < len(toks):
        if re.match(r"[A-Za-z]", toks[i]):
            cur = toks[i]
            i += 1
            if cur in "Zz":
                cmds.append(("Z", []))
                continue
        n = {"M": 2, "L": 2, "H": 1, "V": 1, "C": 6}[cur]
        cmds.append((cur, [float(x) for x in toks[i:i + n]]))
        i += n
        if cur == "M":
            cur = "L"
    return cmds


def cubic_extrema(p0, p1, p2, p3):
    a = -p0 + 3 * p1 - 3 * p2 + p3
    b = 2 * (p0 - 2 * p1 + p2)
    c = p1 - p0
    ts = []
    if abs(a) < 1e-12:
        if abs(b) > 1e-12:
            ts.append(-c / b)
    else:
        disc = b * b - 4 * a * c
        if disc >= 0:
            s = math.sqrt(disc)
            ts += [(-b + s) / (2 * a), (-b - s) / (2 * a)]
    vals = [p0, p3]
    for t in ts:
        if 0 < t < 1:
            vals.append((1 - t) ** 3 * p0 + 3 * (1 - t) ** 2 * t * p1 + 3 * (1 - t) * t * t * p2 + t ** 3 * p3)
    return min(vals), max(vals)


def bbox(cmds):
    xs, ys = [], []
    x = y = 0.0
    for c, a in cmds:
        if c in "ML":
            x, y = a
        elif c == "H":
            x = a[0]
        elif c == "V":
            y = a[0]
        elif c == "C":
            lo, hi = cubic_extrema(x, a[0], a[2], a[4])
            xs += [lo, hi]
            lo, hi = cubic_extrema(y, a[1], a[3], a[5])
            ys += [lo, hi]
            x, y = a[4], a[5]
        xs.append(x)
        ys.append(y)
    return min(xs), min(ys), max(xs), max(ys)


def optimise(cmds, dec, dx=0.0, dy=0.0):
    """Shift by (dx, dy), round absolute coordinates, emit relative commands."""
    q = lambda v: round(v, dec)
    out, prev_cmd = [], None
    cx = cy = sx = sy = 0.0
    first = True
    for c, a in cmds:
        if c == "Z":
            out.append("z")
            cx, cy = sx, sy
            prev_cmd = "z"
            continue
        if c == "M":
            x, y = q(a[0] + dx), q(a[1] + dy)
            if first:
                letter, nums = "M", [fmt(x, dec), fmt(y, dec)]
                first = False
            else:
                letter, nums = "m", [fmt(x - cx, dec), fmt(y - cy, dec)]
            cx, cy, sx, sy = x, y, x, y
        elif c == "L":
            x, y = q(a[0] + dx), q(a[1] + dy)
            letter, nums = "l", [fmt(x - cx, dec), fmt(y - cy, dec)]
            cx, cy = x, y
        elif c == "H":
            x = q(a[0] + dx)
            letter, nums = "h", [fmt(x - cx, dec)]
            cx = x
        elif c == "V":
            y = q(a[0] + dy)
            letter, nums = "v", [fmt(y - cy, dec)]
            cy = y
        else:  # C
            pts = [q(a[k] + (dx if k % 2 == 0 else dy)) for k in range(6)]
            letter = "c"
            nums = [fmt(pts[k] - (cx if k % 2 == 0 else cy), dec) for k in range(6)]
            cx, cy = pts[4], pts[5]
        body = join_nums(nums)
        if letter == prev_cmd and letter != "M":
            last = re.split(r"[ \-a-z]", out[-1])[-1]
            sep = "" if body.startswith("-") or (body.startswith(".") and "." in last) else " "
            out.append(sep + body)
        else:
            out.append(letter + body)
        prev_cmd = letter
    return "".join(out)


# ---------------------------------------------------------------- svg builders
def svg(vb_w, vb_h, body):
    return f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {fmt(vb_w)} {fmt(vb_h)}">{body}</svg>\n'


def tf(scale, tx, ty):
    return f' transform="matrix({fmt(scale, 6)} 0 0 {fmt(scale, 6)} {fmt(tx)} {fmt(ty)})"'


def main():
    raw_file, out_dir = sys.argv[1], sys.argv[2]
    dec = int(sys.argv[3]) if len(sys.argv) > 3 else 2
    cmds = parse_path(open(raw_file).read().strip())
    x0, y0, x1, y1 = bbox(cmds)
    WM_D = optimise(cmds, dec, -x0, -y0)       # wordmark normalised to (0, 0)
    WM_W, WM_H = x1 - x0, y1 - y0

    files = {}

    def sym_el(fill, scale=1.0, tx=0.0, ty=0.0):
        t = tf(scale, tx, ty) if (scale, tx, ty) != (1.0, 0.0, 0.0) else ""
        return f'<path{t} fill="{fill}" d="{SYM_D}"/>'

    def wm_el(fill, scale=1.0, tx=0.0, ty=0.0):
        t = tf(scale, tx, ty) if (scale, tx, ty) != (1.0, 0.0, 0.0) else ""
        return f'<path{t} fill="{fill}" d="{WM_D}"/>'

    # 1. symbol
    for name, fill in [("symbol", "currentColor"), ("symbol-orange", ORANGE), ("symbol-dark-orange", DARK_ORANGE),
                       ("symbol-charcoal", CHARCOAL), ("symbol-black", BLACK), ("symbol-white", WHITE)]:
        files[f"symbol/{name}.svg"] = svg(SYM_W, SYM_H, sym_el(fill))

    # Horizontal layout, from Figma frame "Logo Rakitra · Horizontal":
    # symbol 86 px wide at (0, 0); wordmark glyph box at (105, 7.2608), native size.
    hs = 86 / SYM_W
    h_wm_x, h_wm_y = 105 + x0, 7.2608 + y0
    h_w = max(86, h_wm_x + WM_W)
    h_h = max(SYM_H * hs, h_wm_y + WM_H)

    def horizontal(sf, wf, scale=1.0, ox=0.0, oy=0.0):
        return (sym_el(sf, hs * scale, ox, oy) +
                wm_el(wf, scale, ox + h_wm_x * scale, oy + h_wm_y * scale))

    # Vertical layout, from Figma frame "Logo Rakitra · Vertikal" (symbol 68 px):
    # normalised so the symbol is 86 px wide, like the horizontal logo.
    k = 86 / 68
    vs_x, vs_y = 25.5127, 10.5078
    v_wm_s = 0.582475
    v_wm_x = 3.0126 + x0 * v_wm_s
    v_wm_y = 70.4799 + y0 * v_wm_s
    left = min(vs_x, v_wm_x)
    v_sym = ((vs_x - left) * k, 0.0)
    v_wm = ((v_wm_x - left) * k, (v_wm_y - vs_y) * k, v_wm_s * k)
    v_w = max(v_sym[0] + 86, v_wm[0] + WM_W * v_wm[2])
    v_h = v_wm[1] + WM_H * v_wm[2]

    for name, sf, wf in [("light", DARK_ORANGE, CHARCOAL), ("dark", ORANGE, WHITE), ("on-orange", CHARCOAL, CHARCOAL),
                         ("black", BLACK, BLACK), ("white", WHITE, WHITE)]:
        files[f"horizontal/logo-horizontal-{name}.svg"] = svg(h_w, h_h, horizontal(sf, wf))
        files[f"vertical/logo-vertical-{name}.svg"] = svg(
            v_w, v_h, sym_el(sf, hs, *v_sym) + wm_el(wf, v_wm[2], v_wm[0], v_wm[1]))

    for name, fill in [("charcoal", CHARCOAL), ("white", WHITE), ("black", BLACK)]:
        files[f"wordmark/wordmark-{name}.svg"] = svg(WM_W, WM_H, wm_el(fill))

    # 5. app icons. Master follows "Ikon Rakitra 86 px": radius 19/86, symbol 54/86 wide, centred.
    def icon(size, radius, sym_d, sw, sh, sx, sy, scale=1.0):
        rect = f'<rect width="{size}" height="{size}" rx="{fmt(radius)}" fill="{ORANGE}"/>' if radius else \
               f'<path fill="{ORANGE}" d="M0 0h{size}v{size}H0z"/>'
        t = tf(scale, sx, sy) if scale != 1.0 else (f' transform="translate({fmt(sx)} {fmt(sy)})"' if (sx or sy) else "")
        return svg(size, size, rect + f'<path{t} fill="{CHARCOAL}" d="{sym_d}"/>')

    s = 1024 * 54 / 86 / SYM_W
    files["app-icon/app-icon.svg"] = icon(1024, 1024 * 19 / 86, SYM_D, SYM_W, SYM_H,
                                          (1024 - SYM_W * s) / 2, (1024 - SYM_H * s) / 2, s)
    # maskable: full bleed, same symbol size (half-diagonal ~393 px, inside the 409.6 px safe circle)
    files["app-icon/app-icon-maskable.svg"] = icon(1024, 0, SYM_D, SYM_W, SYM_H,
                                                   (1024 - SYM_W * s) / 2, (1024 - SYM_H * s) / 2, s)

    # pixel-snapped small icons: (canvas, radius from Figma, m, R, t, upper block, x, y)
    for size, rad, m, R, t, uh, x, y in [(16, 4, 2, 5, 2, 1, 2, 4), (24, 5, 3, 7, 3, 2, 3, 6), (32, 7, 4, 10, 4, 3, 4, 8)]:
        d, w, h = symbol_path(m, R, t, uh)
        assert x + w <= size and y + h <= size
        files[f"app-icon/app-icon-{size}.svg"] = icon(size, rad, d, w, h, x, y)

    # 6. social cards: charcoal background, dark horizontal logo centred (600 px wide)
    for name, W, H in [("og-image", 1200, 630), ("github-social", 1280, 640)]:
        sc = 600 / h_w
        body = f'<path fill="{CHARCOAL}" d="M0 0h{W}v{H}H0z"/>' + horizontal(
            ORANGE, WHITE, sc, (W - h_w * sc) / 2, (H - h_h * sc) / 2)
        files[f"social/{name}.svg"] = svg(W, H, body)

    for rel, content in files.items():
        p = os.path.join(out_dir, rel)
        os.makedirs(os.path.dirname(p), exist_ok=True)
        with open(p, "w") as fh:
            fh.write(content)
    print(f"{len(files)} files; wordmark bbox {WM_W:.3f} x {WM_H:.3f}; horizontal {h_w:.3f} x {h_h:.3f}; "
          f"vertical {v_w:.3f} x {v_h:.3f}")


if __name__ == "__main__":
    main()
