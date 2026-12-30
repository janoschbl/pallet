#!/usr/bin/env python3
"""Draws every picture of the README from index.json.

    uv run --with fonttools docs/assets/make.py

Text is turned into outlines, so the pictures look the same on every computer.
The colors are those of a wooden pallet: amber for what is verified, brown for the rest.
"""

import json
import math
from pathlib import Path

from fontTools.pens.svgPathPen import SVGPathPen
from fontTools.pens.transformPen import TransformPen
from fontTools.ttLib import TTFont
from fontTools.varLib.instancer import instantiateVariableFont

HERE = Path(__file__).parent
ROOT = HERE.parent.parent
GAMES = json.loads((ROOT / "index.json").read_text())["games"]
OK = [g for g in GAMES if g["status"] == "verified"]

COLORS = dict(
    bg="#120d09", panel="#1a130d", raise_="#241a12", line="#35281c", soft="#57432f", text="#f8efe4", mute="#b3a392", dim="#85735f",
    amber="#f58a1f", top="#ffb45e", left="#f08a24", right="#b95c10", seam="#5e2c05",
    ghost_top="#5b4129", ghost_left="#46301d", ghost_right="#322113", ghost_seam="#1c120a",
    wood_top="#c98a4b", wood_left="#9a6530", wood_right="#75491f", on="#1a0f05",
)


# ---- text as outlines ----

class Face:
    def __init__(self, file, weight):
        self.font = instantiateVariableFont(TTFont(HERE / "fonts" / file), {"wght": weight})
        self.glyphs, self.cmap, self.hmtx = self.font.getGlyphSet(), self.font.getBestCmap(), self.font["hmtx"]
        self.upm = self.font["head"].unitsPerEm

    def width(self, s, size):
        return sum(self.hmtx[self.name(c)][0] for c in s) * size / self.upm

    def name(self, c):
        return self.cmap.get(ord(c)) or self.cmap[ord("?")]

    def path(self, s, x, y, size):
        k, pen = size / self.upm, SVGPathPen(self.glyphs, ntos=lambda v: f"{v:.1f}".rstrip("0").rstrip("."))
        for c in s:
            n = self.name(c)
            self.glyphs[n].draw(TransformPen(pen, (k, 0, 0, -k, x, y)))
            x += self.hmtx[n][0] * k
        return pen.getCommands()


FACES = {"display": Face("FunnelDisplay.ttf", 700), "sans": Face("FunnelSans.ttf", 400), "bold": Face("FunnelSans.ttf", 600), "mono": Face("JetBrainsMono.ttf", 400)}


class Pic:
    def __init__(self, w, h, label, css="", frame=True):
        self.w, self.h, self.t, self.label, self.css, self.out = w, h, COLORS, label, css, []
        if frame:
            self.rect(0.5, 0.5, w - 1, h - 1, fill="bg", stroke="line", r=10)

    def c(self, name):
        return self.t.get(name, name)

    def add(self, s):
        self.out.append(s)

    def rect(self, x, y, w, h, fill="none", stroke=None, r=0, extra=""):
        s = f' stroke="{self.c(stroke)}"' if stroke else ""
        self.add(f'<rect x="{x:g}" y="{y:g}" width="{w:g}" height="{h:g}" rx="{r}" fill="{self.c(fill)}"{s}{extra}/>')

    def line(self, x1, y1, x2, y2, color="line", w=1, extra=""):
        self.add(f'<path d="M{x1:g} {y1:g}L{x2:g} {y2:g}" stroke="{self.c(color)}" stroke-width="{w}" fill="none"{extra}/>')

    def path(self, d, color="line", w=1, fill="none", extra=""):
        self.add(f'<path d="{d}" stroke="{self.c(color)}" stroke-width="{w}" fill="{self.c(fill)}" stroke-linejoin="round" stroke-linecap="round"{extra}/>')

    def dot(self, x, y, r, fill, extra=""):
        self.add(f'<circle cx="{x:g}" cy="{y:g}" r="{r}" fill="{self.c(fill)}"{extra}/>')

    def text(self, s, x, y, size=13, color="text", face="sans", anchor="start"):
        f = FACES[face]
        w = f.width(s, size)
        x -= {"start": 0, "middle": w / 2, "end": w}[anchor]
        self.add(f'<path d="{f.path(s, x, y, size)}" fill="{self.c(color)}"/>')
        return x + w

    def arrow(self, x1, y1, x2, y2, color="dim"):
        a = math.atan2(y2 - y1, x2 - x1)
        p = [(x2 - 6 * math.cos(a + d), y2 - 6 * math.sin(a + d)) for d in (0.5, -0.5)]
        self.path(f"M{x1:g} {y1:g}L{x2:g} {y2:g}M{p[0][0]:.1f} {p[0][1]:.1f}L{x2:g} {y2:g}L{p[1][0]:.1f} {p[1][1]:.1f}", color, 1.3)

    def box(self, x, y, u, v, z, du, dv, dz, top, left, right, edge=None):
        """A box on the isometric floor. (x, y) is the front corner, u goes right, v goes left, z up."""
        P = lambda a, b, c: f"{x + (a - b) * .866:.1f},{y - (a + b) * .5 - c:.1f}"
        a, b, c = u + du, v + dv, z + dz
        e = f' stroke="{self.c(edge)}" stroke-width=".8" stroke-linejoin="round"' if edge else ""
        self.add(f'<g{e}><polygon points="{P(u, v, c)} {P(a, v, c)} {P(a, b, c)} {P(u, b, c)}" fill="{self.c(top)}"/>'
                 f'<polygon points="{P(u, v, z)} {P(u, b, z)} {P(u, b, c)} {P(u, v, c)}" fill="{self.c(left)}"/>'
                 f'<polygon points="{P(u, v, z)} {P(a, v, z)} {P(a, v, c)} {P(u, v, c)}" fill="{self.c(right)}"/></g>')

    def crate(self, x, y, s, kind="full"):
        """One wooden crate; (x, y) is the front bottom corner."""
        g = "" if kind == "full" else "ghost_"
        self.box(x, y, 0, 0, 0, s, s, s, g + "top", g + "left", g + "right", g + "seam")
        if s < 13:
            return
        P = lambda a, b, c: f"{x + (a - b) * .866:.1f} {y - (a + b) * .5 - c:.1f}"
        d = ""
        for t in (s / 3, 2 * s / 3):
            d += f"M{P(t, 0, s)}L{P(t, s, s)}"
            if s >= 20:
                d += f"M{P(0, s * .16, t)}L{P(0, s * .84, t)}M{P(s * .16, 0, t)}L{P(s * .84, 0, t)}"
            else:
                d += f"M{P(0, 0, t)}L{P(0, s, t)}M{P(0, 0, t)}L{P(s, 0, t)}"
        if s >= 20:
            for t in (s * .16, s * .84):
                d += f"M{P(0, t, 0)}L{P(0, t, s)}M{P(t, 0, 0)}L{P(t, 0, s)}"
        self.add(f'<path d="{d}" stroke="{self.c(g + "seam")}" stroke-width="{max(.8, s / 36):.1f}" fill="none" stroke-linecap="round"/>')

    def pallet(self, x, y, a, boards=5):
        """An empty pallet with side a: runners, blocks and deck boards."""
        k = a / 100
        w = ("wood_top", "wood_left", "wood_right")
        for v in (84, 42, 0):
            self.box(x, y, 0, v * k, 0, a, 16 * k, 4 * k, *w)
            for u in (82, 41, 0):
                self.box(x, y, u * k, v * k, 4 * k, 18 * k, 16 * k, 11 * k, *w)
        step = 100 / (boards - .28)
        for i in reversed(range(boards)):
            self.box(x, y, i * step * k, 0, 15 * k, step * .72 * k, a, 5 * k, *w)

    def slab(self, x, y, a, b, h, top, left, right):
        """A flat box: a along the right edge, b along the left edge."""
        ax, ay, bx, by = a * .866, a * .5, b * .866, b * .5
        n = lambda *p: " ".join(f"{q:.1f},{r:.1f}" for q, r in p)
        self.add(f'<polygon points="{n((x, y - h), (x + ax, y - ay - h), (x + ax - bx, y - ay - by - h), (x - bx, y - by - h))}" fill="{self.c(top)}"/>'
                 f'<polygon points="{n((x, y), (x - bx, y - by), (x - bx, y - by - h), (x, y - h))}" fill="{self.c(left)}"/>'
                 f'<polygon points="{n((x, y), (x + ax, y - ay), (x + ax, y - ay - h), (x, y - h))}" fill="{self.c(right)}"/>')

    def save(self, name):
        css = f"<style>{self.css}@media (prefers-reduced-motion:reduce){{*{{animation:none!important}}}}</style>" if self.css else ""
        body = "".join(self.out)
        (HERE / f"{name}.svg").write_text(f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {self.w} {self.h}" width="{self.w}" height="{self.h}" role="img" aria-label="{self.label}">{css}{body}</svg>\n')


# ---- pictures ----

def hero():
    n, ok = len(GAMES), len(OK)
    p = Pic(880, 440, f"Pallet. Any game server, boxed once. {n} games described, {ok} verified in a microVM",
            css=".drop{animation:d 6s ease-in-out infinite}@keyframes d{0%,100%{transform:translateY(-78px)}50%{transform:translateY(-22px)}}")
    p.add('<defs><clipPath id="f"><rect x="1" y="1" width="878" height="438" rx="10"/></clipPath></defs><g clip-path="url(#f)">')
    # Every crate is one game. The one on the rope is the next.
    per, layers, size, block, side = 3, 2, 30, 128, 98
    cells = [(a, b) for a in range(3) for b in range(3)]
    cells = sorted(cells, key=lambda c: sum(c))
    slots = [(c, z, x, y) for c in cells for z in range(layers) for x in range(per) for y in range(per)]
    front = lambda s: s[2] == 0 or s[3] == 0
    # Verified games go where they can be seen: on top and at the front.
    want = sorted(slots, key=lambda s: (sum(s[0]) + (0 if s[1] else 1.5 if front(s) else 9), s[2] + s[3]))
    last = cells[-2]
    hole = ((0, 0), 1, 0, 0)
    want.remove(hole)
    for s in [s for s in want if s[0] == last and s[1] == 1]:
        want.remove(s)
    kind = {s: "full" for s, g in zip(want, OK)}
    rest = [s for s in want if s not in kind]
    # Lower crates first, so that nothing floats.
    rest.sort(key=lambda s: (s[1], sum(s[0])))
    for s in rest[: n - ok]:
        kind[s] = "ghost"
    X, Y = 684, 418
    for c in reversed(cells):
        x, y = X + (c[0] - c[1]) * block * .866, Y - (c[0] + c[1]) * block * .5
        p.pallet(x, y, side)
        x, y = x, y - 20 * side / 100 - 4
        for z in range(layers):
            for a in reversed(range(per)):
                for b in reversed(range(per)):
                    k = kind.get((c, z, a, b))
                    if k:
                        p.crate(x + (a - b) * (size + 1) * .866, y - (a + b) * (size + 1) * .5 - z * (size + .5), size, k)
    x, y = X, Y - 20 * side / 100 - 4 - size
    p.add('<g class="drop">')
    top = y - size * 2
    p.path(f"M{x} {top - 34}V-60M{x} {top - 34}L{x - size * .866:.1f} {top + size / 2:.1f}M{x} {top - 34}L{x + size * .866:.1f} {top + size / 2:.1f}M{x} {top - 34}V{top + size}", "text", 1.6)
    p.crate(x, y, size, "full")
    p.add("</g></g>")
    p.pallet(92, 148, 58, 4)
    p.text("Pallet", 160, 138, 76, face="display")
    p.text("Any game server,", 42, 224, 31, face="display")
    p.text("boxed once.", 42, 262, 31, "amber", "display")
    p.text("In a microVM that is up in half a second.", 43, 298, 17.5, "mute")
    p.crate(54, 378, 17)
    x = p.text(f"{ok}", 80, 372, 20, face="display")
    x = p.text("verified", x + 7, 371, 16, "mute")
    p.crate(x + 34, 378, 17, "ghost")
    x = p.text(f"{n - ok}", x + 60, 372, 20, face="display")
    p.text("described", x + 7, 371, 16, "mute")
    p.save("hero")


def belt():
    """Link in, verified server out."""
    w, h = 880, 250
    p = Pic(w, h, "A link goes in, pallet add writes a manifest, pallet test boots it in a microVM, a verified game comes out",
            css=".m{animation:m 9s linear infinite}@keyframes m{from{transform:translateX(0)}to{transform:translateX(150px)}}.s{animation:s 2.25s ease-in-out infinite alternate}@keyframes s{from{opacity:.25}to{opacity:1}}")
    y, gate = 178, 560
    p.line(30, y, w - 30, y, "soft", 2)
    p.line(30, y + 16, w - 30, y + 16, "soft", 2)
    for i in range(33):
        p.add(f'<circle cx="{42 + i * 25}" cy="{y + 8}" r="5" fill="{p.c("raise_")}" stroke="{p.c("soft")}"/>')
    p.add(f'<defs><clipPath id="a"><rect x="225" y="60" width="{gate - 225}" height="130"/></clipPath><clipPath id="b"><rect x="{gate}" y="60" width="{w - 31 - gate}" height="130"/></clipPath><clipPath id="c"><rect x="31" y="60" width="194" height="130"/></clipPath></defs>')
    xs = [40 + 150 * i for i in range(-1, 7)]
    for clip, k in (("a", "ghost"), ("b", "full")):
        p.add(f'<g clip-path="url(#{clip})"><g class="m">')
        for x in xs:
            p.crate(x, y, 40, k)
        p.add("</g></g>")
    p.add('<g clip-path="url(#c)"><g class="m">')
    for x in xs:
        p.rect(x - 32, y - 28, 64, 24, "panel", "soft", 12)
        p.path(f"M{x - 12} {y - 16}h24M{x - 18} {y - 20}h-3a4 4 0 0 0 0 8h3M{x + 18} {y - 20}h3a4 4 0 0 1 0 8h-3", "mute", 1.6)
    p.add("</g></g>")
    for x, name in ((225, "pallet add"), (gate, "pallet test")):
        p.rect(x - 26, 72, 52, y - 72, "bg", "amber", 6)
        p.rect(x - 14, 84, 28, 5, "amber", None, 2, ' class="s"')
        p.path(f"M{x - 14} 104h28M{x - 14} 114h28M{x - 14} 124h18", "soft", 2)
        tw = FACES["mono"].width(name, 14)
        p.rect(x - tw / 2 - 11, 28, tw + 22, 28, "panel", "line", 6)
        p.text(name, x, 47, 14, "text", "mono", "middle")
        p.line(x, 56, x, 72, "line")
    for x, a in ((112, "a link, an egg, a name"), (392, "one readable file"), (720, "started twice, stopped cleanly")):
        p.text(a, x, 226, 14, "mute", "sans", "middle")
    p.save("belt")


def tile(name, title, sub, draw):
    p = Pic(432, 262, f"{title}. {sub}")
    draw(p)
    p.text(title, 24, 216, 21, face="display")
    p.text(sub, 24, 240, 14, "mute")
    p.save(name)


def t_add(p):
    rows = ["Steam page", "game name", "Pterodactyl egg", "GitHub release", "server folder"]
    for i, r in enumerate(rows):
        y = 34 + i * 29
        p.rect(24, y - 1, 138, 23, "panel", "line", 6)
        p.text(r, 34, y + 15, 12.5, "mute")
        p.path(f"M162 {y + 10.5}C205 {y + 10.5} 205 103 248 103", "soft", 1.3)
    p.rect(250, 40, 158, 126, "panel", "amber", 8)
    p.text("game.toml", 264, 62, 12.5, "text", "mono")
    p.line(250, 73, 408, 73, "line")
    for i, (a, b) in enumerate((("source", 52), ("ports", 70), ("options", 38), ("launch", 60), ("stop", 30))):
        p.text(a, 264, 91 + i * 16, 11, "amber", "mono")
        p.rect(328, 84 + i * 16, b, 6, "soft", None, 3)


def t_test(p):
    log = sorted(OK, key=lambda g: g["result"]["second_start"])[len(OK) // 4]["result"] if OK else dict(first_start=9, second_start=5, stop=2)
    steps = [("start", f'{log["first_start"]:.1f} s'), ("ask for its status", "answers"), ("stop", f'{log["stop"]:.1f} s'), ("start on the same world", f'{log["second_start"]:.1f} s'), ("stop again", "clean")]
    p.line(34, 45, 34, 45 + 4 * 29, "soft", 1.5)
    for i, (a, b) in enumerate(steps):
        y = 45 + i * 29
        p.add(f'<circle cx="34" cy="{y}" r="8" fill="{p.c("bg")}" stroke="{p.c("amber")}" stroke-width="1.5"/>')
        p.path(f"M30.5 {y}l2.6 2.8 4.6-5.2", "amber", 1.6)
        p.text(a, 54, y + 5, 14)
        p.text(b, 408, y + 4.5, 12.5, "mute", "mono", "end")


def t_rootless(p):
    boxes = [("your user, no root", "soft", "mute"), ("network namespace", "soft", "mute"), ("microVM", "amber", "amber")]
    for i, (a, s, c) in enumerate(boxes):
        p.rect(24 + i * 26, 28 + i * 26, 384 - i * 52, 158 - i * 40, "panel" if i % 2 == 0 else "bg", s, 8)
        p.text(a, 38 + i * 26, 46 + i * 26, 12, c, "mono")
    for i in range(5):
        p.crate(140 + i * 40, 139, 17, "full")


def t_windows(p):
    y0 = 168
    layers = [("game", "full"), ("Wine or Proton", "a"), ("Linux userland", "b")]
    for i, (a, k) in enumerate(reversed(layers)):
        y = y0 - i * 42
        cols = {"full": ("top", "left", "right"), "a": ("ghost_top", "ghost_left", "ghost_right"), "b": ("ghost_top", "ghost_left", "ghost_right")}[k]
        d = 34
        p.slab(118, y + 12, 2 * d, 2 * d, 12, *cols)
        ax = 2 * d * .866
        if k != "full":
            p.path(f"M118 {y}L{118 + ax:.1f} {y - d}L118 {y - 2 * d}L{118 - ax:.1f} {y - d}ZM118 {y}v12M{118 - ax:.1f} {y - d}v12L118 {y + 12}L{118 + ax:.1f} {y - d + 12}v-12", "soft", 1)
        p.line(118 + ax + 10, y - d + 6, 228, y - d + 6, "line")
        p.text(a, 238, y - d + 11, 14, "text" if k == "full" else "mute")


def t_cache(p):
    p.text("image cache", 24, 45, 12.5, "mute", "mono")
    p.text("budget 100 GB", 408, 45, 12.5, "mute", "mono", "end")
    x = 24
    for w, k in ((92, "amber"), (70, "amber"), (58, "amber"), (44, "amber")):
        p.rect(x, 58, w - 3, 40, k, None, 4)
        x += w
    p.rect(x, 58, 60, 40, "none", "dim", 4, ' stroke-dasharray="4 3"')
    p.text("oldest", x + 30, 82, 12, "dim", "sans", "middle")
    p.line(408, 52, 408, 104, "text", 1.5)
    for i, s in enumerate((3, 2, 1, 2)):
        cx = [68, 149, 213, 264][i]
        for j in range(s):
            xx = cx + (j - (s - 1) / 2) * 22
            p.line(cx, 98, xx, 128, "line")
            p.rect(xx - 8.5, 128, 17, 17, "panel", "amber", 4)
    p.text("servers share one read-only copy", 24, 170, 13, "mute")


def t_config(p):
    rows = [("server_name", "text", 0), ("max_players", "32", 1), ("difficulty", "choice", 2), ("pvp", "switch", 3)]
    for i, (a, v, k) in enumerate(rows):
        y = 36 + i * 35
        p.text(a, 24, y + 16, 12.5, "mute", "mono")
        if k == 0:
            p.rect(170, y, 238, 25, "panel", "soft", 5)
            p.text("Friday night survival", 181, y + 17, 13)
        elif k == 1:
            p.line(170, y + 12, 372, y + 12, "soft", 3)
            p.line(170, y + 12, 270, y + 12, "amber", 3)
            p.dot(270, y + 12, 7, "amber")
            p.text(v, 408, y + 17, 13, "text", "mono", "end")
        elif k == 2:
            for j, o in enumerate(("Easy", "Normal", "Hard")):
                p.rect(170 + j * 81, y, 76, 25, "panel" if j != 1 else "amber", "soft" if j != 1 else None, 5)
                p.text(o, 208 + j * 81, y + 17, 13, "mute" if j != 1 else "on", "sans", "middle")
        else:
            p.rect(170, y + 1, 40, 22, "amber", None, 11)
            p.dot(199, y + 12, 8, "on")


def anatomy():
    """What the parts of a manifest do."""
    parts = [
        ([("name", ' = "Valheim"'), ("source", " = { steam = 896660 }")], "Where it comes from", "Steam, GitHub, Minecraft or any download"),
        ([("ports", ' = { game = "udp" }')], "What to open", "one block per server, on a shared address"),
        ([("[options]", ""), ("server_name", ' = { default = "My server" }')], "What customers may change", "checked again before every start"),
        ([("[launch]", ""), ("run", ' = ["./valheim_server.x86_64", ...]')], "How it starts", "a .exe gets Wine or Proton"),
        ([("[ready]", ""), ("timeout", " = 400")], "When it is up", "a port, a Steam query or a log line"),
        ([("[stop]", ""), ("signal", ' = "INT"')], "How it saves", "a signal, a console line or RCON"),
    ]
    h = 70 + sum(len(l) * 21 + 24 for l, _, _ in parts) + 4
    p = Pic(880, h, "A manifest names the source, ports, options, launch command, ready check and stop rule")
    p.text("games/valheim/game.toml", 24, 37, 13, "mute", "mono")
    y = 70
    for i, (lines, a, b) in enumerate(parts):
        bh = len(lines) * 21 + 10
        p.rect(24, y - 5, 450, bh, "panel", "line", 6)
        for j, (k, v) in enumerate(lines):
            x = p.text(k, 38, y + 15 + j * 21, 13.5, "amber", "mono")
            p.text(v, x, y + 15 + j * 21, 13.5, "text", "mono")
        m = y - 5 + bh / 2
        p.line(474, m, 520, m, "soft")
        p.dot(520, m, 3, "amber")
        p.text(a, 536, m - 2, 15.5, "text", "bold")
        p.text(b, 536, m + 16, 13, "mute")
        y += bh + 14
    p.save("anatomy")


def bars():
    """First and second start of verified games."""
    rows = sorted(OK, key=lambda g: g["result"]["second_start"] or 1e9)
    if len(rows) > 24:
        step = (len(rows) - 1) / 23
        rows = [rows[round(i * step)] for i in range(24)]
    h = 92 + len(rows) * 21 + 36
    p = Pic(880, h, "Seconds from starting the microVM until the server is ready, second start: " + ", ".join(f'{g["name"]} {g["result"]["second_start"]}' for g in rows).replace("&", "and").replace('"', ""))
    p.text("Seconds until players can join", 24, 38, 19, face="display")
    p.crate(642, 40, 7)
    p.text("restart", 653, 38, 13.5, "mute")
    p.line(722, 27, 722, 39, "dim", 2)
    p.text("very first start", 731, 38, 13.5, "mute")
    top = max((max(g["result"]["first_start"], g["result"]["second_start"]) for g in rows), default=60)
    x0, x1 = 250, 826
    lim = math.log10(max(top, 100) * 1.15)
    X = lambda v: x0 + (x1 - x0) * math.log10(max(v, 1)) / lim
    for v in (1, 3, 10, 30, 100, 300):
        if math.log10(v) <= lim:
            p.line(X(v), 74, X(v), h - 34, "line")
            p.text(f"{v}", X(v), 68, 12, "dim", "mono", "middle")
    for i, g in enumerate(rows):
        y, a, b = 80 + i * 21, g["result"]["first_start"], g["result"]["second_start"]
        name = g["name"] if len(g["name"]) < 31 else g["name"][:29].rstrip() + "…"
        p.text(name, 24, y + 12.5, 13, "mute")
        p.path(f"M{x0} {y + 2}h{max(X(b) - x0 - 4, 1):.1f}a4 4 0 0 1 4 4v4a4 4 0 0 1 -4 4H{x0}z", "none", 0, "left")
        p.line(X(a), y, X(a), y + 16, "dim", 2)
        p.text(f"{b:.0f}" if b >= 10 else f"{b:.1f}", max(X(a), X(b)) + 9, y + 12.5, 12, "text", "mono")
    p.text(f"{len(rows)} of {len(OK)} verified games. Logarithmic scale, measured on one desktop computer.", 24, h - 13, 12, "dim")
    p.save("bars")


# Measured in October 2026 on one desktop computer with a SATA disk: normal start
# and start from a memory snapshot, in seconds until the server answers.
WAKE = [("Rust", 500, 0.9), ("Sons of the Forest", 115, 1.5), ("Project Zomboid", 105, 1.4), ("ARK: Survival Evolved", 80, 2.4),
        ("7 Days to Die", 60, 2.4), ("Arma Reforger", 46, 0.5), ("Squad", 45, 1.1), ("Unturned", 23.6, 0.5), ("Wreckfest 2", 17.9, 1.0)]


def wake():
    """Normal start against snapshot, on a linear scale."""
    h = 104 + len(WAKE) * 34 + 30
    p = Pic(880, h, "Seconds until players can join. " + ", ".join(f"{n}: {a} normally, {b} from a snapshot" for n, a, b in WAKE))
    p.text("Big servers, awake in seconds", 24, 42, 23, face="display")
    p.crate(33, 76, 9)
    x = p.text("out of a snapshot", 48, 74, 14, "mute") + 28
    p.crate(x, 76, 9, "ghost")
    p.text("normal start", x + 16, 74, 14, "mute")
    x0, k = 290, 510 / 500
    for i, (name, cold, warm) in enumerate(WAKE):
        y = 96 + i * 34
        p.text(name, 24, y + 19, 15)
        p.text(f"{warm:.1f} s", x0 - 18, y + 20, 18, "amber", "display", "end")
        w = max(cold * k, 14)
        p.rect(x0, y + 4, w, 20, "ghost_top", None, 2)
        p.path(f"M{x0} {y + 14}h{w:.1f}", "ghost_seam", 1)
        p.rect(x0, y + 4, max(warm * k, 3), 20, "top", None, 1)
        p.text(f"{cold:g} s", x0 + w + 10, y + 19, 14, "mute", "mono")
    p.text("Linear scale. October 2026, one desktop computer with a SATA disk.", 24, h - 15, 12, "dim")
    p.save("wake")


def inside():
    """What a microVM is made of, from the ground up."""
    p = Pic(880, 512, "Layers of a Pallet microVM, from the processor up: KVM, cloud-hypervisor, a NixOS kernel, our own init, Linux or Wine, the game, the world")
    p.text("Inside the box", 24, 44, 23, face="display")
    x, d, t = 214, 62, 12
    layers = [("cloud-hypervisor", "a small program in Rust that runs the VM", "ghost_"), ("NixOS kernel", "every server has its own, version 6.18", "ghost_"),
              ("Our own init", "a 6 MB start system, nothing else in it", "ghost_"), ("Linux, Wine or Proton", "read-only, shared by all servers", "ghost_"),
              ("The game", "read-only, one copy for all servers", ""), ("Your world", "the only part that can change", None)]
    y0, step = 452, 57
    def label(y, a, b, on=False):
        p.line(x + 118, y, 380, y, "soft")
        p.dot(380, y, 3, "amber" if on else "soft")
        p.text(a, 398, y + 1, 17, "text", "bold")
        p.text(b, 398, y + 20, 14, "mute")
    p.pallet(x, y0 + 40, 118)
    label(y0 + 6, "KVM", "the processor itself keeps the servers apart")
    for i, (a, b, g) in enumerate(layers):
        y = y0 - 28 - i * step + 14
        if g is None:
            for u, v in ((1, 1), (0, 1), (1, 0), (0, 0)):
                p.crate(x + (u - v) * 25 * .866, y - 26 - (u + v) * 25 * .5, 24)
            label(y - 40, a, b, True)
        else:
            p.box(x, y, 0, 0, 0, 2 * d, 2 * d, t, g + "top", g + "left", g + "right", g + "seam")
            label(y - 40, a, b, g == "")
    p.save("inside")


def second():
    """The same guest with the usual start and with ours, played in real time."""
    p = Pic(880, 236, "Until the VM can start the game: 6.5 seconds with a normal NixOS system, 0.4 seconds with our own init",
            css=".a,.b{transform-box:fill-box;transform-origin:0 50%}.a{animation:a 9s linear infinite}.b{animation:b 9s linear infinite}@keyframes a{0%{transform:scaleX(0)}72.2%,100%{transform:scaleX(1)}}@keyframes b{0%{transform:scaleX(0)}4.7%,100%{transform:scaleX(1)}}")
    p.text("The VM itself takes half a second", 24, 42, 23, face="display")
    x0, k = 236, 86
    for v in range(8):
        p.line(x0 + v * k, 82, x0 + v * k, 196, "line")
        p.text(f"{v} s", x0 + v * k, 74, 12, "dim", "mono", "middle")
    for y, name, sub, v, col, cls in ((92, "Pallet", "kernel and our init", .42, "left", "b"), (146, "Usual NixOS VM", "same kernel, systemd", 6.5, "ghost_top", "a")):
        p.text(name, 24, y + 19, 16, "text", "bold")
        p.text(sub, 24, y + 37, 13, "mute")
        p.rect(x0, y + 6, v * k, 30, "none", "soft", 2)
        p.add(f'<g class="{cls}">')
        p.rect(x0, y + 6, v * k, 30, col, None, 2)
        p.add("</g>")
        p.text(f"{v:.1f} s", x0 + v * k + (12 if v < 5 else -12), y + 27, 17, "amber" if v < 5 else "text", "display", "start" if v < 5 else "end")
    p.text("Plays in real time. Time until the game can be launched, measured on a small server with 2 virtual cores.", 24, 222, 12, "dim")
    p.save("second")


def freeze():
    """How a snapshot start works."""
    p = Pic(880, 312, "Start a server once, freeze its memory and disk, wake it in about a second",
            css=".z{animation:z 2.4s ease-in-out infinite alternate}@keyframes z{from{transform:translateY(0)}to{transform:translateY(-9px)}}")
    cols = [("Start it once", ("Rust builds its map.", "That takes 500 seconds."), 24), ("Freeze it", ("Memory and disk are packed.", "12 GB of ARK become 2.2 GB."), 312), ("Wake it", ("The map is already there.", "It answers after 0.9 seconds."), 600)]
    for i, (a, b, x) in enumerate(cols):
        p.rect(x, 24, 256, 264, "panel", "amber" if i == 2 else "line", 8)
        cx = x + 128
        p.pallet(cx, 178, 92)
        s, y = 52, 152
        if i == 0:
            p.crate(cx, y, s, "ghost")
            p.add(f'<circle cx="{cx + 74}" cy="66" r="17" fill="none" stroke="{p.c("mute")}" stroke-width="2"/>')
            p.path(f"M{cx + 74} 56v10l7 5", "mute", 2)
        elif i == 1:
            p.crate(cx, y, s, "ghost")
            q = lambda u, v, z: f"{cx + (u - v) * .866:.1f} {y - (u + v) * .5 - z:.1f}"
            m, n = -7, s + 7
            p.path(f"M{q(m, m, m)}L{q(n, m, m)}V{y - (n + m) * .5 - n:.1f}L{q(n, n, n)}L{q(m, n, n)}L{q(m, n, m)}ZM{q(m, m, m)}L{q(m, m, n)}M{q(n, m, n)}L{q(m, m, n)}L{q(m, n, n)}", "text", 1.4, extra=' stroke-dasharray="5 4"')
        else:
            p.add('<g class="z">')
            p.crate(cx, y, s)
            p.add("</g>")
        p.text(a, x + 20, 222, 20, face="display")
        p.text(b[0], x + 20, 247, 14, "mute")
        p.text(b[1], x + 20, 267, 14, "mute")
        if i < 2:
            p.arrow(x + 262, 128, x + 282, 128, "text")
    p.save("freeze")


def host():
    """From an order in a panel to a running server."""
    p = Pic(880, 330, "A hosting panel reads index.json, asks a node over HTTP, the node takes the sealed image from its cache or the store and starts a microVM")
    def box(x, y, w, h, title, lines, on=False):
        p.rect(x, y, w, h, "panel", "amber" if on else "soft", 8)
        p.text(title, x + 14, y + 25, 15.5, "text", "bold")
        for i, l in enumerate(lines):
            p.text(l, x + 14, y + 46 + i * 18, 13, "mute")
    box(24, 34, 196, 104, "This catalog", ["index.json: options,", "ports, sizes, terms"])
    box(24, 192, 196, 104, "Store", ["fetches and seals", "every build once"])
    box(294, 34, 196, 104, "Your panel", ["shop and settings form", "come from the options"])
    p.rect(564, 34, 292, 262, "panel", "amber", 8)
    p.text("Your node", 578, 59, 15.5, "text", "bold")
    p.text("image cache, oldest out first", 578, 82, 13, "mute")
    for i, w in enumerate((74, 58, 46, 38)):
        p.rect(578 + sum((74, 58, 46, 38)[:i]), 92, w - 3, 22, "amber", None, 3)
    p.rect(797, 92, 45, 22, "none", "dim", 3, ' stroke-dasharray="4 3"')
    for i in range(6):
        x, y = 578 + (i % 3) * 90, 134 + (i // 3) * 74
        p.rect(x, y, 84, 66, "bg", "soft", 6)
        p.crate(x + 42, y + 42, 17, "full" if i < 5 else "ghost")
        p.text("microVM" if i < 5 else "next", x + 42, y + 58, 11, "dim", "mono", "middle")
    p.arrow(220, 86, 290, 86)
    p.arrow(490, 86, 560, 86)
    p.text("start", 525, 78, 12, "mute", "mono", "middle")
    p.arrow(220, 244, 560, 244)
    p.text("missing images, on demand", 392, 236, 12, "mute", "mono", "middle")
    p.arrow(122, 138, 122, 188)
    p.save("host")


if __name__ == "__main__":
    hero(), belt(), anatomy(), bars(), host(), wake(), inside(), second(), freeze()
    tile("tile-add", "Paste what you have", "A link is enough for a first draft.", t_add)
    tile("tile-test", "Tested by starting it", "Twice, in a real VM, on the same world.", t_test)
    tile("tile-rootless", "No root needed", "Tests run as your normal user.", t_rootless)
    tile("tile-windows", "Windows servers too", "Wine or Proton comes with the runtime.", t_windows)
    tile("tile-config", "Settings without code", "Panels build the form from the options.", t_config)
    tile("tile-cache", "Made for small disks", "Fetch on demand, share, drop the oldest.", t_cache)
    print(f"drew {len(list(HERE.glob('*.svg')))} pictures for {len(GAMES)} games")
