"""Renders a `tmux capture-pane -p -e -N` dump (ANSI SGR text) as an SVG terminal screen.

usage: ansi2svg.py IN.ans OUT.svg COLS ROWS
Box-drawing characters are drawn as lines so they join up like in a terminal.
"""
import re
import sys
from html import escape

CW, CH, FS, PAD = 9, 19, 15, 12  # cell width/height, font size, border padding (px)
FG, BG = "#d4d4d4", "#1e1e1e"
PALETTE = [  # 0-7 normal, 8-15 bright (a dark xterm-like theme)
    "#1e1e1e", "#e05561", "#8cc265", "#d18f52", "#4aa5f0", "#c162de", "#42b3c2", "#d4d4d4",
    "#767676", "#ff616e", "#a5e075", "#f0a45d", "#4dc4ff", "#de73ff", "#4cd1e0", "#ffffff",
]
# up, down, left, right
BOX = {
    "─": "..lr", "│": "ud..", "┌": ".d.r", "┐": ".dl.", "└": "u..r", "┘": "u.l.",
    "├": "ud.r", "┤": "udl.", "┬": ".dlr", "┴": "u.lr", "┼": "udlr",
    "╭": ".d.r", "╮": ".dl.", "╰": "u..r", "╯": "u.l.",
}


def color256(n):
    if n < 16:
        return PALETTE[n]
    if n < 232:
        n -= 16
        v = [0, 95, 135, 175, 215, 255]
        return "#%02x%02x%02x" % (v[n // 36], v[n // 6 % 6], v[n % 6])
    g = 8 + (n - 232) * 10
    return "#%02x%02x%02x" % (g, g, g)


def sgr(state, params):
    p = [int(x) if x else 0 for x in params.replace(":", ";").split(";")] or [0]
    i = 0
    while i < len(p):
        c = p[i]
        if c == 0:
            state.clear()
        elif c in (1, 2, 3, 4, 7):
            state[c] = True
        elif c == 22:
            state.pop(1, None), state.pop(2, None)
        elif c in (23, 24, 27):
            state.pop(c - 20, None)
        elif 30 <= c <= 37 or 90 <= c <= 97:
            state["fg"] = PALETTE[c - 30 if c < 90 else c - 82]
        elif 40 <= c <= 47 or 100 <= c <= 107:
            state["bg"] = PALETTE[c - 40 if c < 100 else c - 92]
        elif c in (39, 49):
            state.pop("fg" if c == 39 else "bg", None)
        elif c in (38, 48):
            key = "fg" if c == 38 else "bg"
            if p[i + 1] == 5:
                state[key] = color256(p[i + 2])
                i += 2
            elif p[i + 1] == 2:
                state[key] = "#%02x%02x%02x" % tuple(p[i + 2:i + 5])
                i += 4
        i += 1


def parse(text, cols, rows):
    """Grid of (char, style) cells."""
    grid = [[(" ", ()) for _ in range(cols)] for _ in range(rows)]
    state = {}
    for y, line in enumerate(text.split("\n")[:rows]):
        x = 0
        for m in re.finditer(r"\x1b\[([0-9;:]*)([A-Za-z])|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|(.)", line):
            if m.group(2) == "m":
                sgr(state, m.group(1))
            elif m.group(3) is not None and x < cols:
                grid[y][x] = (m.group(3), tuple(sorted(state.items(), key=str)))
                x += 1
    return grid


def resolve(style):
    s = dict(style)
    fg, bg = s.get("fg", FG), s.get("bg", None)
    if s.get(7):
        fg, bg = bg or BG, fg
    return fg, bg, s.get(1), s.get(2), s.get(3), s.get(4)


def render(grid, cols, rows):
    w, h = cols * CW + 2 * PAD, rows * CH + 2 * PAD
    out = [
        f'<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}">',
        f'<rect width="{w}" height="{h}" fill="{BG}"/>',
        f'<g font-family="\'Cascadia Mono\', Consolas, \'DejaVu Sans Mono\', monospace" '
        f'font-size="{FS}" xml:space="preserve" style="white-space:pre">',
    ]
    for y, row in enumerate(grid):
        top = PAD + y * CH
        x = 0
        while x < cols:  # runs of same style
            style = row[x][1]
            end = x
            while end < cols and row[end][1] == style:
                end += 1
            fg, bg, bold, dim, italic, under = resolve(style)
            left = PAD + x * CW
            if bg:
                out.append(f'<rect x="{left}" y="{top}" width="{(end - x) * CW}" height="{CH}" fill="{bg}"/>')
            attrs = f'fill="{fg}"'
            attrs += ' font-weight="bold"' if bold else ""
            attrs += ' opacity="0.6"' if dim else ""
            attrs += ' font-style="italic"' if italic else ""
            attrs += ' text-decoration="underline"' if under else ""
            # Text in sub-runs between box characters; box characters as lines.
            i = x
            while i < end:
                ch = row[i][0]
                if ch in BOX:
                    cx, cy = PAD + i * CW + CW / 2, top + CH / 2
                    seg = BOX[ch]
                    d = ""
                    if seg[0] == "u": d += f"M{cx} {top}V{cy}"
                    if seg[1] == "d": d += f"M{cx} {cy}V{top + CH}"
                    if seg[2] == "l": d += f"M{PAD + i * CW} {cy}H{cx}"
                    if seg[3] == "r": d += f"M{cx} {cy}H{PAD + (i + 1) * CW}"
                    sw = 2 if bold else 1
                    out.append(f'<path d="{d}" stroke="{fg}" stroke-width="{sw}" shape-rendering="crispEdges" stroke-linecap="square"'
                               f'{" opacity=\"0.6\"" if dim else ""} fill="none"/>')
                    i += 1
                    continue
                j = i
                while j < end and row[j][0] not in BOX:
                    j += 1
                txt = "".join(c for c, _ in row[i:j])
                # One <text> per word at its own column: renderers collapse spaces in SVG.
                for w in re.finditer(r"\S+", txt):
                    out.append(
                        f'<text x="{PAD + (i + w.start()) * CW}" y="{top + CH - 5}" '
                        f'textLength="{len(w.group()) * CW}" lengthAdjust="spacingAndGlyphs" '
                        f'{attrs}>{escape(w.group(), quote=False)}</text>')
                i = j
            x = end
    out.append("</g></svg>")
    return "\n".join(out)


def main():
    src, dst, cols, rows = sys.argv[1], sys.argv[2], int(sys.argv[3]), int(sys.argv[4])
    with open(src, encoding="utf-8") as f:
        grid = parse(f.read(), cols, rows)
    with open(dst, "w", encoding="utf-8") as f:
        f.write(render(grid, cols, rows))


if __name__ == "__main__":
    # Self-check: colours, reverse and a box corner survive the round trip.
    g = parse("\x1b[32;1m┌─\x1b[0m\x1b[7mab\x1b[0m", 4, 1)
    assert g[0][0][0] == "┌" and dict(g[0][0][1]).get("fg") == PALETTE[2]
    assert resolve(g[0][2][1])[:2] == (BG, FG)
    main()
