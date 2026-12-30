#!/usr/bin/env python3
"""Generate crates/portal-ui/src/ui/icons/lucide_data.rs from vendored Lucide SVGs.

Lucide (https://lucide.dev) is Portal's primary icon library per the
icon chapter of docs/DESIGN_SPEC.md. The pinned lucide-static SVGs are
vendored under assets/icons/lucide/ so regeneration is offline and the
diff is reviewable. This script parses each SVG with the stdlib only,
flattens every element to a polyline in the 24-unit viewBox space,
precomputes which vertices need round cap/join discs (epaint has no
line-cap API), and emits the checked-in Rust table. Runtime rendering
(crates/portal-ui/src/ui/icons/mod.rs) is then a dumb interpreter: uniform scale +
PathShape + endpoint circles.

Usage:
  python3 scripts/gen_lucide_icons.py            # regenerate lucide_data.rs
  python3 scripts/gen_lucide_icons.py --fetch    # (re)download the pinned SVGs first
"""

import math
import re
import sys
import xml.etree.ElementTree as ET
from pathlib import Path

LUCIDE_VERSION = "0.544.0"
LUCIDE_URL = "https://unpkg.com/lucide-static@{v}/icons/{name}.svg"
SVG_DIR = Path(__file__).resolve().parent.parent / "assets" / "icons" / "lucide"
OUT_PATH = Path(__file__).resolve().parent.parent / "crates" / "portal-ui" / "src" / "ui" / "icons" / "lucide_data.rs"

# Chord-height (sagitta) flattening tolerance in 24-unit space: ~0.03 px at
# 16 px render size, ~0.07 px at 32 px. Well below one device pixel.
TOLERANCE = 0.05
# Interior vertices whose deflection angle reaches this get a round-join disc.
JOINT_ANGLE_DEG = 30.0
# Tripwire against runaway tessellation; every shipped icon stays far below.
MAX_POINTS = 256

# The single source of truth: kebab-case lucide name -> Rust enum variant,
# in exactly the order of the runtime `Icon` enum (crates/portal-ui/src/ui/icons/mod.rs).
ICON_NAMES = [
    ("server", "Server"),
    ("terminal", "Terminal"),
    ("folder-tree", "FolderTree"),
    ("key-round", "KeyRound"),
    ("history", "History"),
    ("zap", "Zap"),
    ("play", "Play"),
    ("settings", "Settings"),
    ("plus", "Plus"),
    ("x", "X"),
    ("ellipsis", "Ellipsis"),
    ("radio", "Radio"),
    ("arrow-left", "ArrowLeft"),
    ("arrow-down-up", "ArrowDownUp"),
    ("arrow-up", "ArrowUp"),
    ("arrow-down", "ArrowDown"),
    ("arrow-up-right", "ArrowUpRight"),
    ("eye", "Eye"),
    ("eye-off", "EyeOff"),
    ("refresh-cw", "RefreshCw"),
    ("unplug", "Unplug"),
    ("folder", "Folder"),
    ("folder-open", "FolderOpen"),
    ("folder-plus", "FolderPlus"),
    ("link-2", "Link2"),
    ("file", "File"),
    ("file-text", "FileText"),
    ("file-code", "FileCode"),
    ("file-archive", "FileArchive"),
    ("file-key", "FileKey"),
    ("file-plus", "FilePlus"),
    ("upload", "Upload"),
    ("pencil", "Pencil"),
    ("triangle-alert", "TriangleAlert"),
    ("circle-x", "CircleX"),
    ("circle-check", "CircleCheck"),
    ("check", "Check"),
    ("info", "Info"),
    ("hard-drive", "HardDrive"),
    ("waypoints", "Waypoints"),
    ("lock", "Lock"),
    ("trash-2", "Trash2"),
    ("sparkles", "Sparkles"),
    ("chevron-left", "ChevronLeft"),
    ("chevron-right", "ChevronRight"),
    ("chevron-up", "ChevronUp"),
    ("chevron-down", "ChevronDown"),
]


def fetch_svgs() -> None:
    import urllib.request

    SVG_DIR.mkdir(parents=True, exist_ok=True)
    for kebab, _ in ICON_NAMES:
        dest = SVG_DIR / f"{kebab}.svg"
        url = LUCIDE_URL.format(v=LUCIDE_VERSION, name=kebab)
        with urllib.request.urlopen(url) as resp:  # noqa: S310 - pinned https URL
            data = resp.read()
        dest.write_bytes(data)
        print(f"fetched {kebab}.svg ({len(data)} bytes)")


# ---------------------------------------------------------------------------
# Geometry primitives
# ---------------------------------------------------------------------------

Point = tuple[float, float]


def flatten_cubic(p0: Point, c1: Point, c2: Point, p3: Point, depth: int = 0) -> list[Point]:
    """Adaptive de Casteljau subdivision until the chord error < TOLERANCE."""
    if depth > 16 or _cubic_flat(p0, c1, c2, p3):
        return [p3]
    # de Casteljau midpoints
    ab = _mid(p0, c1)
    bc = _mid(c1, c2)
    cd = _mid(c2, p3)
    abc = _mid(ab, bc)
    bcd = _mid(bc, cd)
    mid = _mid(abc, bcd)
    return flatten_cubic(p0, ab, abc, mid, depth + 1) + flatten_cubic(mid, bcd, cd, p3, depth + 1)


def _cubic_flat(p0: Point, c1: Point, c2: Point, p3: Point) -> bool:
    return (
        _point_line_dist(c1, p0, p3) < TOLERANCE
        and _point_line_dist(c2, p0, p3) < TOLERANCE
    )


def _mid(a: Point, b: Point) -> Point:
    return ((a[0] + b[0]) * 0.5, (a[1] + b[1]) * 0.5)


def _point_line_dist(p: Point, a: Point, b: Point) -> float:
    dx = b[0] - a[0]
    dy = b[1] - a[1]
    length = math.hypot(dx, dy)
    if length < 1e-12:
        return math.hypot(p[0] - a[0], p[1] - a[1])
    cross = abs((p[0] - a[0]) * dy - (p[1] - a[1]) * dx)
    return cross / length


def quad_as_cubic(p0: Point, q: Point, p1: Point) -> tuple[Point, Point]:
    """Exact quadratic -> cubic control points."""
    c1 = (p0[0] + (2.0 / 3.0) * (q[0] - p0[0]), p0[1] + (2.0 / 3.0) * (q[1] - p0[1]))
    c2 = (p1[0] + (2.0 / 3.0) * (q[0] - p1[0]), p1[1] + (2.0 / 3.0) * (q[1] - p1[1]))
    return c1, c2


def flatten_arc(
    p1: Point, p2: Point, rx: float, ry: float, x_rot_deg: float, large_arc: int, sweep: int
) -> list[Point]:
    """Flatten an elliptical arc via the SVG spec's endpoint->center
    parameterization (F.6.5) with out-of-range radius correction (F.6.6)."""
    if math.hypot(p2[0] - p1[0], p2[1] - p1[1]) < 1e-9 or rx <= 1e-9 or ry <= 1e-9:
        return [p2]  # degenerate arc per spec: treat as line
    rx, ry = abs(rx), abs(ry)
    phi = math.radians(x_rot_deg)
    cos_phi, sin_phi = math.cos(phi), math.sin(phi)

    # F.6.5.1: center-point of the pre-rotation coordinate system
    dx2, dy2 = (p1[0] - p2[0]) * 0.5, (p1[1] - p2[1]) * 0.5
    x1p = cos_phi * dx2 + sin_phi * dy2
    y1p = -sin_phi * dx2 + cos_phi * dy2

    # F.6.6: correct out-of-range radii
    lam = (x1p * x1p) / (rx * rx) + (y1p * y1p) / (ry * ry)
    if lam > 1.0:
        s = math.sqrt(lam)
        rx *= s
        ry *= s

    # F.6.5.2
    num = rx * rx * ry * ry - rx * rx * y1p * y1p - ry * ry * x1p * x1p
    den = rx * rx * y1p * y1p + ry * ry * x1p * x1p
    if den < 1e-12:
        return [p2]
    coef = math.sqrt(max(0.0, num / den))
    if large_arc == sweep:
        coef = -coef
    cxp = coef * rx * y1p / ry
    cyp = -coef * ry * x1p / rx

    # F.6.5.3
    cx = cos_phi * cxp - sin_phi * cyp + (p1[0] + p2[0]) * 0.5
    cy = sin_phi * cxp + cos_phi * cyp + (p1[1] + p2[1]) * 0.5

    # F.6.5.4
    ux, uy = (x1p - cxp) / rx, (y1p - cyp) / ry
    vx, vy = (-x1p - cxp) / rx, (-y1p - cyp) / ry
    theta1 = math.atan2(uy, ux)
    dtheta = math.atan2(ux * vy - uy * vx, ux * vx + uy * vy)
    if not sweep and dtheta > 0:
        dtheta -= 2.0 * math.pi
    elif sweep and dtheta < 0:
        dtheta += 2.0 * math.pi

    # Angular step keeping the sagitta under TOLERANCE (conservative: use the
    # smaller radius so ellipse arcs never overshoot).
    r_step = min(rx, ry)
    step = 2.0 * math.acos(max(-1.0, 1.0 - TOLERANCE / r_step))
    nseg = max(1, math.ceil(abs(dtheta) / max(step, 1e-6)))

    pts: list[Point] = []
    for i in range(1, nseg):
        t = theta1 + dtheta * i / nseg
        px = rx * math.cos(t)
        py = ry * math.sin(t)
        pts.append(
            (
                cx + cos_phi * px - sin_phi * py,
                cy + sin_phi * px + cos_phi * py,
            )
        )
    pts.append(p2)
    return pts


def rect_as_path(x: float, y: float, w: float, h: float, rx: float, ry: float) -> str:
    """Build the SVG path data for a (rounded) rect so the path machinery
    handles the corner arcs."""
    rx = min(rx, w * 0.5)
    ry = min(ry if ry > 0 else rx, h * 0.5)
    rx = min(rx if rx > 0 else ry, w * 0.5)
    if rx <= 1e-9 and ry <= 1e-9:
        return f"M {x} {y} H {x + w} V {y + h} H {x} Z"
    return (
        f"M {x + rx} {y} H {x + w - rx} A {rx} {ry} 0 0 1 {x + w} {y + ry} "
        f"V {y + h - ry} A {rx} {ry} 0 0 1 {x + w - rx} {y + h} "
        f"H {x + rx} A {rx} {ry} 0 0 1 {x} {y + h - ry} "
        f"V {y + ry} A {rx} {ry} 0 0 1 {x + rx} {y} Z"
    )


# ---------------------------------------------------------------------------
# Path data interpreter
# ---------------------------------------------------------------------------

_TOKEN_RE = re.compile(r"[MmLlHhVvCcSsQqTtAaZz]|-?(?:\d*\.\d+|\d+\.?)(?:[eE][-+]?\d+)?")
_ARG_COUNTS = {"M": 2, "L": 2, "H": 1, "V": 1, "C": 6, "S": 4, "Q": 4, "T": 2, "A": 7, "Z": 0}


def flatten_path(d: str) -> list[list[Point]]:
    """Interpret full SVG path syntax (M L H V C S Q T A Z, absolute and
    relative, with implicit repeats) into a list of subpath polylines."""
    tokens = _TOKEN_RE.findall(d)
    if not tokens:
        raise ValueError("empty path data")

    subpaths: list[list[Point]] = []
    cur: list[Point] = []
    cx = cy = 0.0
    start = (0.0, 0.0)
    last_cubic: Point | None = None
    last_quad: Point | None = None

    def close_subpath() -> None:
        nonlocal cur
        if len(cur) >= 2:
            subpaths.append(cur)
        cur = []

    i = 0
    cmd = ""
    while i < len(tokens):
        tok = tokens[i]
        if len(tok) == 1 and tok.isalpha():
            cmd = tok
            i += 1
            if cmd in "Zz":
                if cur:
                    if math.hypot(cur[-1][0] - start[0], cur[-1][1] - start[1]) > 1e-9:
                        cur.append(start)
                    close_subpath()
                cx, cy = start
                last_cubic = last_quad = None
                continue
        n = _ARG_COUNTS[cmd.upper()]
        args = [float(t) for t in tokens[i : i + n]]
        if len(args) < n:
            raise ValueError(f"truncated path data near token {i}: {d[:80]}...")
        i += n
        rel = cmd.islower()
        C = cmd.upper()

        def rx(v: float) -> float:
            return cx + v if rel else v

        def ry_(v: float) -> float:
            return cy + v if rel else v

        if C == "M":
            nx, ny = rx(args[0]), ry_(args[1])
            close_subpath()  # finish the previous subpath before the jump
            cx, cy = nx, ny
            start = (cx, cy)
            cur = [(cx, cy)]
            # implicit subsequent pairs are linetos
            cmd = "l" if rel else "L"
            last_cubic = last_quad = None
        elif C == "L":
            nx, ny = rx(args[0]), ry_(args[1])
            if not cur:
                cur = [(cx, cy)]
            cur.append((nx, ny))
            cx, cy = nx, ny
            last_cubic = last_quad = None
        elif C == "H":
            nx = args[0] if not rel else cx + args[0]
            if not cur:
                cur = [(cx, cy)]
            cur.append((nx, cy))
            cx = nx
            last_cubic = last_quad = None
        elif C == "V":
            ny = args[0] if not rel else cy + args[0]
            if not cur:
                cur = [(cx, cy)]
            cur.append((cx, ny))
            cy = ny
            last_cubic = last_quad = None
        elif C == "C":
            c1 = (rx(args[0]), ry_(args[1]))
            c2 = (rx(args[2]), ry_(args[3]))
            end = (rx(args[4]), ry_(args[5]))
            if not cur:
                cur = [(cx, cy)]
            cur.extend(flatten_cubic((cx, cy), c1, c2, end))
            cx, cy = end
            last_cubic = c2
            last_quad = None
        elif C == "S":
            c1 = (2 * cx - last_cubic[0], 2 * cy - last_cubic[1]) if last_cubic else (cx, cy)
            c2 = (rx(args[0]), ry_(args[1]))
            end = (rx(args[2]), ry_(args[3]))
            if not cur:
                cur = [(cx, cy)]
            cur.extend(flatten_cubic((cx, cy), c1, c2, end))
            cx, cy = end
            last_cubic = c2
            last_quad = None
        elif C == "Q":
            q = (rx(args[0]), ry_(args[1]))
            end = (rx(args[2]), ry_(args[3]))
            c1, c2 = quad_as_cubic((cx, cy), q, end)
            if not cur:
                cur = [(cx, cy)]
            cur.extend(flatten_cubic((cx, cy), c1, c2, end))
            cx, cy = end
            last_cubic = None
            last_quad = q
        elif C == "T":
            q = (2 * cx - last_quad[0], 2 * cy - last_quad[1]) if last_quad else (cx, cy)
            end = (rx(args[0]), ry_(args[1]))
            c1, c2 = quad_as_cubic((cx, cy), q, end)
            if not cur:
                cur = [(cx, cy)]
            cur.extend(flatten_cubic((cx, cy), c1, c2, end))
            cx, cy = end
            last_cubic = None
            last_quad = q
        elif C == "A":
            end = (rx(args[5]), ry_(args[6]))
            if not cur:
                cur = [(cx, cy)]
            cur.extend(
                flatten_arc(
                    (cx, cy),
                    end,
                    args[0],
                    args[1],
                    args[2],
                    int(args[3]),
                    int(args[4]),
                )
            )
            cx, cy = end
            last_cubic = last_quad = None

    close_subpath()
    return subpaths


# ---------------------------------------------------------------------------
# Joints (round cap / join discs)
# ---------------------------------------------------------------------------


def compute_joints(pts: list[Point]) -> list[int]:
    """Indices that need a filled disc of radius stroke_w/2: both endpoints
    (round caps) plus interior vertices whose deflection >= JOINT_ANGLE_DEG
    (round joins — epaint's miter gets cut off on sharp corners)."""
    n = len(pts)
    if n == 0:
        return []
    if n == 1:
        return [0]
    joints = [0]
    for i in range(1, n - 1):
        v1 = (pts[i][0] - pts[i - 1][0], pts[i][1] - pts[i - 1][1])
        v2 = (pts[i + 1][0] - pts[i][0], pts[i + 1][1] - pts[i][1])
        l1 = math.hypot(*v1)
        l2 = math.hypot(*v2)
        if l1 < 1e-9 or l2 < 1e-9:
            continue
        cos_a = (v1[0] * v2[0] + v1[1] * v2[1]) / (l1 * l2)
        cos_a = max(-1.0, min(1.0, cos_a))
        deflect = math.degrees(math.acos(cos_a))
        if deflect >= JOINT_ANGLE_DEG:
            joints.append(i)
    joints.append(n - 1)
    return joints


# ---------------------------------------------------------------------------
# SVG parsing
# ---------------------------------------------------------------------------


def local_name(tag: str) -> str:
    return tag.rsplit("}", 1)[-1]


def parse_points(text: str) -> list[Point]:
    nums = [float(t) for t in re.findall(r"-?(?:\d*\.\d+|\d+\.?)(?:[eE][-+]?\d+)?", text)]
    if len(nums) % 2 != 0:
        raise ValueError(f"odd point count in points attribute: {text[:60]}")
    return [(nums[i], nums[i + 1]) for i in range(0, len(nums), 2)]


def flatten_svg(path: Path, variant: str) -> list[dict]:
    """Return the element list for one icon: dicts shaped like
    {"stroke": (pts, joints)} or {"circle": ((cx, cy), r)}."""
    root = ET.parse(path).getroot()  # noqa: S314 - vendored, pinned files
    if local_name(root.tag) != "svg":
        raise ValueError(f"{path.name}: root is not <svg>")
    viewbox = (root.get("viewBox") or "").strip()
    if viewbox != "0 0 24 24":
        raise ValueError(f"{path.name}: unexpected viewBox {viewbox!r}")
    root_fill = (root.get("fill") or "none").strip().lower()
    if root_fill != "none":
        raise ValueError(f"{path.name}: root fill is {root_fill!r}, expected none")

    elems: list[dict] = []
    for child in root:
        tag = local_name(child.tag)
        fill = (child.get("fill") or root_fill).strip().lower()
        is_filled = fill not in ("", "none")
        # Lucide's "dot" idiom: <circle fill="currentColor"> renders a small
        # solid disc — support it (epaint fills circles trivially, and a
        # circle is convex). Anything concave (path/rect/polygon) stays
        # stroke-only: filled outlines are not supported by the renderer.
        if is_filled and tag != "circle":
            raise ValueError(
                f"{path.name} ({variant}): <{tag}> carries fill={fill!r}; "
                "filled non-circle geometry is not supported by the runtime renderer"
            )
        if tag == "circle":
            cx, cy, r = float(child.get("cx")), float(child.get("cy")), float(child.get("r"))
            elems.append({"circle": ((cx, cy), r, is_filled)})
        elif tag == "rect":
            d = rect_as_path(
                float(child.get("x", 0)),
                float(child.get("y", 0)),
                float(child.get("width")),
                float(child.get("height")),
                float(child.get("rx", 0)),
                float(child.get("ry", 0)),
            )
            _append_polylines(elems, flatten_path(d))
        elif tag == "line":
            pts = [
                (float(child.get("x1")), float(child.get("y1"))),
                (float(child.get("x2")), float(child.get("y2"))),
            ]
            _append_polylines(elems, [pts])
        elif tag == "polyline":
            _append_polylines(elems, [parse_points(child.get("points"))])
        elif tag == "polygon":
            pts = parse_points(child.get("points"))
            pts.append(pts[0])  # explicit closing segment (open rendering + seam caps)
            _append_polylines(elems, [pts])
        elif tag == "path":
            _append_polylines(elems, flatten_path(child.get("d")))
        else:
            raise ValueError(f"{path.name}: unsupported element <{tag}>")
    if not elems:
        raise ValueError(f"{path.name}: no drawable elements")
    return elems


def _append_polylines(elems: list[dict], subpaths: list[list[Point]]) -> None:
    for pts in subpaths:
        # Drop interior consecutive duplicates (keep the last point so a
        # closed shape's seam survives).
        dedup: list[Point] = []
        for idx, p in enumerate(pts):
            if idx < len(pts) - 1 and dedup and math.hypot(p[0] - dedup[-1][0], p[1] - dedup[-1][1]) < 1e-6:
                continue
            dedup.append(p)
        if len(dedup) < 2:
            continue
        if len(dedup) > MAX_POINTS:
            raise ValueError(f"polyline exploded to {len(dedup)} points (> {MAX_POINTS})")
        elems.append({"stroke": (dedup, compute_joints(dedup))})


# ---------------------------------------------------------------------------
# Rust emission
# ---------------------------------------------------------------------------


def fmt_num(v: float) -> str:
    s = f"{v:.3f}".rstrip("0").rstrip(".")
    if s in ("", "-", "-0"):
        s = "0"
    if "." not in s:
        s += ".0"
    return s


def fmt_pts(pts: list[Point]) -> str:
    return "&[" + ", ".join(f"({fmt_num(x)}, {fmt_num(y)})" for x, y in pts) + "]"


def fmt_joints(joints: list[int]) -> str:
    return "&[" + ", ".join(str(j) for j in joints) + "]"


def check_bounds(elems: list[dict], kebab: str) -> None:
    for e in elems:
        if "circle" in e:
            (cx, cy), r, _filled = e["circle"]
            if r <= 0:
                raise ValueError(f"{kebab}: circle with r={r}")
            if cx + r > 24.5 or cy + r > 24.5 or cx - r < -0.5 or cy - r < -0.5:
                raise ValueError(f"{kebab}: circle escapes viewBox ({cx},{cy},r={r})")
        else:
            pts, _ = e["stroke"]
            for x, y in pts:
                if x < -0.05 or x > 24.05 or y < -0.05 or y > 24.05:
                    raise ValueError(f"{kebab}: point ({x},{y}) escapes viewBox")


def emit() -> str:
    out: list[str] = []
    out.append("// GENERATED FILE — DO NOT EDIT.")
    out.append(f"// Source: lucide-static {LUCIDE_VERSION} (https://lucide.dev), ISC license.")
    out.append("// Regenerate with `make icons` (scripts/gen_lucide_icons.py).")
    out.append("//")
    out.append("// Geometry is flattened to polylines in the 24-unit viewBox space;")
    out.append("// `joints` lists vertex indices that need a round cap/join disc")
    out.append("// (both endpoints always, plus deflections >= 30 degrees).")
    out.append("")
    # Both cross-check anchors are consumed only by the invariant tests
    # (crates/portal-ui/src/ui/icons/tests.rs); gate them out of release builds.
    out.append("#[cfg(test)]")
    out.append(f"pub(crate) const ICON_COUNT: usize = {len(ICON_NAMES)};")
    out.append("")
    out.append("/// Lucide kebab names in `Icon` enum order — the cross-check anchor")
    out.append("/// between this generated table and the handwritten enum.")
    out.append("#[cfg(test)]")
    out.append("pub(crate) const ICON_NAMES: &[&str] = &[")
    for kebab, _ in ICON_NAMES:
        out.append(f'    "{kebab}",')
    out.append("];")
    out.append("")
    out.append("/// One flattened stroke outline: `pts` are (x, y) pairs in 24-unit")
    out.append("/// space; closed shapes repeat their first point at the end so the")
    out.append("/// seam corner still gets its cap/join disc.")
    out.append("pub(crate) struct Polyline {")
    out.append("    pub pts: &'static [(f32, f32)],")
    out.append("    pub joints: &'static [usize],")
    out.append("}")
    out.append("")
    out.append("pub(crate) enum IconElem {")
    out.append("    Stroke(Polyline),")
    out.append("    Circle {")
    out.append("        c: (f32, f32),")
    out.append("        r: f32,")
    out.append("        /// Lucide dot idiom: a small solid disc (fill=currentColor).")
    out.append("        filled: bool,")
    out.append("    },")
    out.append("}")
    out.append("")
    out.append("pub(crate) fn elements(icon: usize) -> &'static [IconElem] {")
    out.append("    TABLE[icon]")
    out.append("}")
    out.append("")
    out.append("#[rustfmt::skip]")
    out.append("static TABLE: &[&[IconElem]] = &[")

    max_coord = 0.0
    total_pts = 0
    for idx, (kebab, variant) in enumerate(ICON_NAMES):
        svg = SVG_DIR / f"{kebab}.svg"
        if not svg.exists():
            raise SystemExit(
                f"missing {svg}; run `python3 scripts/{Path(__file__).name} --fetch` first"
            )
        elems = flatten_svg(svg, variant)
        check_bounds(elems, kebab)
        out.append(f"    // {idx}: {kebab} ({variant})")
        out.append("    &[")
        for e in elems:
            if "circle" in e:
                (cx, cy), r, filled = e["circle"]
                max_coord = max(max_coord, abs(cx) + r, abs(cy) + r)
                out.append(
                    f"        IconElem::Circle {{ c: ({fmt_num(cx)}, {fmt_num(cy)}), r: {fmt_num(r)}, filled: {'true' if filled else 'false'} }},"
                )
            else:
                pts, joints = e["stroke"]
                total_pts += len(pts)
                max_coord = max(max_coord, max(max(abs(x), abs(y)) for x, y in pts))
                out.append(
                    f"        IconElem::Stroke(Polyline {{ pts: {fmt_pts(pts)}, joints: {fmt_joints(joints)} }}),"
                )
        out.append("    ],")
    out.append("];")
    print(f"{len(ICON_NAMES)} icons, {total_pts} points total, max coord {max_coord:.3f}")
    return "\n".join(out) + "\n"


def main() -> None:
    if "--fetch" in sys.argv:
        fetch_svgs()
    OUT_PATH.write_text(emit(), encoding="utf-8")
    print(f"wrote {OUT_PATH.relative_to(OUT_PATH.parent.parent.parent)}")


if __name__ == "__main__":
    main()
