#!/usr/bin/env python3
"""Draws every picture of the README from index.json.

    uv run --with fonttools docs/assets/make.py

Text is turned into outlines, so the pictures look the same on every computer.
Each one comes in a dark and a light version.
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

THEMES = {
    "dark": dict(bg="#0d0d0d", panel="#121212", raise_="#181818", line="#2a2a2a", soft="#3d3d3d", text="#ededed", mute="#9a9a9a", dim="#6a6a6a",
                 blue="#4f6dff", top="#8b9eff", left="#4f6dff", right="#3048cf", ghost_top="#1f1f1f", ghost_left="#171717", ghost_right="#121212",
                 wood_top="#3a3128", wood_left="#2b241d", wood_right="#221c17", green="#28c840", yellow="#ffbd2e", red="#ff5f57", on="#ffffff"),
    "light": dict(bg="#ffffff", panel="#fafafa", raise_="#f1f1f1", line="#dedede", soft="#c4c4c4", text="#161616", mute="#5d5d5d", dim="#7d7d7d",
                  blue="#293fc5", top="#7f93ff", left="#4f6dff", right="#3048cf", ghost_top="#fbfbfb", ghost_left="#efefef", ghost_right="#e4e4e4",
                  wood_top="#e2cfb4", wood_left="#cdb795", wood_right="#b8a180", green="#14803c", yellow="#946200", red="#c4302b", on="#ffffff"),
}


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
    def __init__(self, w, h, theme, label, css="", frame=True):
        self.w, self.h, self.t, self.label, self.css, self.out = w, h, THEMES[theme], label, css, []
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

    def crate(self, x, y, s, kind="full"):
        """One crate; (x, y) is the front bottom corner."""
        dx, dy = s * 0.866, s * 0.5
        n = lambda *p: " ".join(f"{a:.1f},{b:.1f}" for a, b in p)
        top = n((x, y - s), (x + dx, y - s - dy), (x, y - s - 2 * dy), (x - dx, y - s - dy))
        left = n((x, y), (x - dx, y - dy), (x - dx, y - dy - s), (x, y - s))
        right = n((x, y), (x + dx, y - dy), (x + dx, y - dy - s), (x, y - s))
        if kind == "dash":
            self.add(f'<g fill="none" stroke="{self.c("blue")}" stroke-width="1.4" stroke-dasharray="4 3" stroke-linejoin="round"><polygon points="{top}"/><polygon points="{left}"/><polygon points="{right}"/></g>')
            return
        a, b, c = ("top", "left", "right") if kind == "full" else ("ghost_top", "ghost_left", "ghost_right")
        edge = self.c("bg" if kind == "full" else "soft")
        self.add(f'<g stroke="{edge}" stroke-width="{0.8 if kind == "full" else 0.6}" stroke-linejoin="round"><polygon points="{top}" fill="{self.c(a)}"/><polygon points="{left}" fill="{self.c(b)}"/><polygon points="{right}" fill="{self.c(c)}"/></g>')
        # A slat on both sides makes a cube read as a crate.
        if s >= 15:
            col = self.c("on" if kind == "full" else "soft")
            self.add(f'<path d="M{x - dx * .8:.1f} {y - dy * .8 - s * .5:.1f}L{x - dx * .2:.1f} {y - dy * .2 - s * .5:.1f}M{x + dx * .2:.1f} {y - dy * .2 - s * .5:.1f}L{x + dx * .8:.1f} {y - dy * .8 - s * .5:.1f}" stroke="{col}" stroke-opacity="{.45 if kind == "full" else 1}" stroke-width="1.2" fill="none"/>')

    def slab(self, x, y, a, b, h, top, left, right):
        """A flat box: a along the right edge, b along the left edge."""
        ax, ay, bx, by = a * .866, a * .5, b * .866, b * .5
        n = lambda *p: " ".join(f"{q:.1f},{r:.1f}" for q, r in p)
        self.add(f'<polygon points="{n((x, y - h), (x + ax, y - ay - h), (x + ax - bx, y - ay - by - h), (x - bx, y - by - h))}" fill="{self.c(top)}"/>'
                 f'<polygon points="{n((x, y), (x - bx, y - by), (x - bx, y - by - h), (x, y - h))}" fill="{self.c(left)}"/>'
                 f'<polygon points="{n((x, y), (x + ax, y - ay), (x + ax, y - ay - h), (x, y - h))}" fill="{self.c(right)}"/>')

    def save(self, name, theme):
        css = f"<style>{self.css}@media (prefers-reduced-motion:reduce){{*{{animation:none!important}}}}</style>" if self.css else ""
        body = "".join(self.out)
        (HERE / f"{name}-{theme}.svg").write_text(f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {self.w} {self.h}" width="{self.w}" height="{self.h}" role="img" aria-label="{self.label}">{css}{body}</svg>\n')


# ---- pictures ----

def hero(theme):
    n, ok = len(GAMES), len(OK)
    p = Pic(880, 400, theme, f"Pallet catalog: {n} game servers described, {ok} verified in a microVM", css=".drop{animation:d 5s ease-in-out infinite}@keyframes d{0%,100%{transform:translateY(-16px)}50%{transform:translateY(-4px)}}")
    # Every crate is one game. The dashed one is the next.
    per, size, gap = 4, 25, 1.5
    layers = 2
    pallets = math.ceil((n + 1) / (per * per * layers))
    cols = 2
    rows = math.ceil(pallets / cols)
    slots = [(pc, pr, x, y, z) for pr in range(rows) for pc in range(cols) for z in range(layers) for x in range(per) for y in range(per)][: pallets * per * per * layers]
    slots = [s for s in slots if s[1] * cols + s[0] < pallets]
    # What can be seen gets filled first: the top layer, then the front faces.
    seen = sorted(slots, key=lambda s: (-(s[4] == layers - 1), -(s[2] == per - 1 or s[3] == per - 1), -(s[1] * cols + s[0]), s[2] + s[3]))
    kind = {}
    order = OK + [g for g in GAMES if g["status"] != "verified"]
    front = (cols - 1 if pallets % cols == 0 else (pallets - 1) % cols, rows - 1, per - 1, per - 1, layers - 1)
    seen.remove(front)
    for s, g in zip(seen, order):
        kind[s] = "full" if g["status"] == "verified" else "ghost"
    cx, cy, block = 616, 128, per * size + 22
    def at(pc, pr, x, y, z):
        gx, gy = pc * block + x * size, pr * block + y * size
        return cx + (gx - gy) * .866, cy + (gx + gy) * .5 - z * (size + gap * 0) + size
    for pr in range(rows):
        for pc in range(cols):
            if pr * cols + pc >= pallets:
                continue
            bx, by = at(pc, pr, per - 1, per - 1, 0)
            p.slab(bx, by + 9, per * size + 4, per * size + 4, 8, "wood_top", "wood_left", "wood_right")
            for z in range(layers):
                for x in range(per):
                    for y in range(per):
                        k = kind.get((pc, pr, x, y, z))
                        if k:
                            q = at(pc, pr, x, y, z)
                            p.crate(q[0], q[1], size - gap, k)
    q = at(*front)
    p.add('<g class="drop">')
    p.crate(q[0], q[1], size - gap, "dash")
    p.add("</g>")
    p.text("Pallet", 44, 118, 68, face="display")
    p.text("catalog", 46, 160, 34, "blue", "display")
    p.text("Describe a game server once.", 47, 206, 19)
    p.text("Run it in a microVM everywhere.", 47, 232, 19, "mute")
    p.rect(46, 262, 268, 38, "panel", "line", 7)
    x = p.text("$ ", 60, 286, 14, "dim", "mono")
    p.text("pallet add enshrouded", x, 286, 14, "text", "mono")
    p.dot(52, 345, 5, "left")
    x = p.text(f"{ok} verified", 64, 350, 14)
    p.add(f'<circle cx="{x + 23}" cy="345" r="4.5" fill="{p.c("ghost_top")}" stroke="{p.c("dim")}"/>')
    x = p.text(f"{n - ok} described", x + 34, 350, 14, "mute")
    p.save("hero", theme)


def belt(theme):
    """Link in, verified server out."""
    w, h = 880, 250
    p = Pic(w, h, theme, "A link goes in, pallet add writes a manifest, pallet test boots it in a microVM, a verified game comes out",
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
        p.rect(x - 26, 72, 52, y - 72, "bg", "blue", 6)
        p.rect(x - 14, 84, 28, 5, "blue", None, 2, ' class="s"')
        p.path(f"M{x - 14} 104h28M{x - 14} 114h28M{x - 14} 124h18", "soft", 2)
        tw = FACES["mono"].width(name, 14)
        p.rect(x - tw / 2 - 11, 28, tw + 22, 28, "panel", "line", 6)
        p.text(name, x, 47, 14, "text", "mono", "middle")
        p.line(x, 56, x, 72, "line")
    for x, a in ((112, "a link, an egg, a name"), (392, "one readable file"), (720, "started twice, stopped cleanly")):
        p.text(a, x, 226, 14, "mute", "sans", "middle")
    p.save("belt", theme)


def tile(name, title, sub, theme, draw):
    p = Pic(432, 262, theme, f"{title}. {sub}")
    draw(p)
    p.text(title, 24, 216, 21, face="display")
    p.text(sub, 24, 240, 14, "mute")
    p.save(name, theme)


def t_add(p):
    rows = ["Steam page", "game name", "Pterodactyl egg", "GitHub release", "server folder"]
    for i, r in enumerate(rows):
        y = 34 + i * 29
        p.rect(24, y - 1, 138, 23, "panel", "line", 6)
        p.text(r, 34, y + 15, 12.5, "mute")
        p.path(f"M162 {y + 10.5}C205 {y + 10.5} 205 103 248 103", "soft", 1.3)
    p.rect(250, 40, 158, 126, "panel", "blue", 8)
    p.text("game.toml", 264, 62, 12.5, "text", "mono")
    p.line(250, 73, 408, 73, "line")
    for i, (a, b) in enumerate((("source", 52), ("ports", 70), ("options", 38), ("launch", 60), ("stop", 30))):
        p.text(a, 264, 91 + i * 16, 11, "blue", "mono")
        p.rect(328, 84 + i * 16, b, 6, "soft", None, 3)


def t_test(p):
    log = sorted(OK, key=lambda g: g["result"]["second_start"])[len(OK) // 4]["result"] if OK else dict(first_start=9, second_start=5, stop=2)
    steps = [("start", f'{log["first_start"]:.1f} s'), ("ask for its status", "answers"), ("stop", f'{log["stop"]:.1f} s'), ("start on the same world", f'{log["second_start"]:.1f} s'), ("stop again", "clean")]
    p.line(34, 45, 34, 45 + 4 * 29, "soft", 1.5)
    for i, (a, b) in enumerate(steps):
        y = 45 + i * 29
        p.add(f'<circle cx="34" cy="{y}" r="8" fill="{p.c("bg")}" stroke="{p.c("green")}" stroke-width="1.5"/>')
        p.path(f"M30.5 {y}l2.6 2.8 4.6-5.2", "green", 1.6)
        p.text(a, 54, y + 5, 14)
        p.text(b, 408, y + 4.5, 12.5, "mute", "mono", "end")


def t_rootless(p):
    boxes = [("your user, no root", "soft", "mute"), ("network namespace", "soft", "mute"), ("microVM", "blue", "blue")]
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
    for w, k in ((92, "blue"), (70, "blue"), (58, "blue"), (44, "blue")):
        p.rect(x, 58, w - 3, 40, k, None, 4)
        x += w
    p.rect(x, 58, 60, 40, "none", "dim", 4, ' stroke-dasharray="4 3"')
    p.text("oldest", x + 30, 82, 12, "dim", "sans", "middle")
    p.line(408, 52, 408, 104, "yellow", 1.5)
    for i, s in enumerate((3, 2, 1, 2)):
        cx = [68, 149, 213, 264][i]
        for j in range(s):
            xx = cx + (j - (s - 1) / 2) * 22
            p.line(cx, 98, xx, 128, "line")
            p.rect(xx - 8.5, 128, 17, 17, "panel", "blue", 4)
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
            p.line(170, y + 12, 270, y + 12, "blue", 3)
            p.dot(270, y + 12, 7, "blue")
            p.text(v, 408, y + 17, 13, "text", "mono", "end")
        elif k == 2:
            for j, o in enumerate(("Easy", "Normal", "Hard")):
                p.rect(170 + j * 81, y, 76, 25, "panel" if j != 1 else "blue", "soft" if j != 1 else None, 5)
                p.text(o, 208 + j * 81, y + 17, 13, "mute" if j != 1 else "on", "sans", "middle")
        else:
            p.rect(170, y + 1, 40, 22, "blue", None, 11)
            p.dot(199, y + 12, 8, "on")


def anatomy(theme):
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
    p = Pic(880, h, theme, "A manifest names the source, ports, options, launch command, ready check and stop rule")
    p.text("games/valheim/game.toml", 24, 37, 13, "mute", "mono")
    y = 70
    for i, (lines, a, b) in enumerate(parts):
        bh = len(lines) * 21 + 10
        p.rect(24, y - 5, 450, bh, "panel", "line", 6)
        for j, (k, v) in enumerate(lines):
            x = p.text(k, 38, y + 15 + j * 21, 13.5, "blue", "mono")
            p.text(v, x, y + 15 + j * 21, 13.5, "text", "mono")
        m = y - 5 + bh / 2
        p.line(474, m, 520, m, "soft")
        p.dot(520, m, 3, "blue")
        p.text(a, 536, m - 2, 15.5, "text", "bold")
        p.text(b, 536, m + 16, 13, "mute")
        y += bh + 14
    p.save("anatomy", theme)


def bars(theme):
    """First and second start of verified games."""
    rows = sorted(OK, key=lambda g: g["result"]["second_start"] or 1e9)
    if len(rows) > 24:
        step = (len(rows) - 1) / 23
        rows = [rows[round(i * step)] for i in range(24)]
    h = 92 + len(rows) * 21 + 36
    p = Pic(880, h, theme, "Seconds from starting the microVM until the server is ready, second start: " + ", ".join(f'{g["name"]} {g["result"]["second_start"]}' for g in rows).replace("&", "and").replace('"', ""))
    p.text("Seconds until players can join", 24, 38, 19, face="display")
    p.dot(642, 33, 5, "left")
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
    p.save("bars", theme)


def wall(theme):
    """Every game with its state."""
    cols, rh = 3, 23
    games = sorted(GAMES, key=lambda g: g["name"].lower())
    rows = math.ceil(len(games) / cols)
    h = 74 + rows * rh + 18
    p = Pic(880, h, theme, f"All {len(games)} games of the catalog")
    p.text("Everything on the shelf", 24, 38, 19, face="display")
    x = 470
    for k, a in (("verified", "verified"), ("described", "described"), ("yours", "needs something from you")):
        mark(p, x, 33, k)
        x = p.text(a, x + 11, 38, 13, "mute") + 22
    cw = (880 - 48) / cols
    for i, g in enumerate(games):
        c, r = divmod(i, rows)
        x, y = 24 + c * cw, 78 + r * rh
        s = "verified" if g["status"] == "verified" else "yours" if g["needs"] else "described"
        mark(p, x + 6, y, s)
        name = g["name"] if len(g["name"]) < 34 else g["name"][:32].rstrip() + "…"
        p.text(name, x + 20, y + 4.7, 13.3, "text" if s == "verified" else "mute")
    p.save("wall", theme)


def mark(p, x, y, kind):
    if kind == "verified":
        p.rect(x - 5, y - 5, 10, 10, "left", None, 2)
    elif kind == "yours":
        p.path(f"M{x} {y - 5.5}L{x + 5.5} {y}L{x} {y + 5.5}L{x - 5.5} {y}Z", "yellow", 1.5)
    else:
        p.rect(x - 4.5, y - 4.5, 9, 9, "none", "dim", 2)


def host(theme):
    """From an order in a panel to a running server."""
    p = Pic(880, 330, theme, "A hosting panel reads index.json, asks a node over HTTP, the node takes the sealed image from its cache or the store and starts a microVM")
    def box(x, y, w, h, title, lines, on=False):
        p.rect(x, y, w, h, "panel", "blue" if on else "soft", 8)
        p.text(title, x + 14, y + 25, 15.5, "text", "bold")
        for i, l in enumerate(lines):
            p.text(l, x + 14, y + 46 + i * 18, 13, "mute")
    box(24, 34, 196, 104, "This catalog", ["index.json: options,", "ports, sizes, terms"])
    box(24, 192, 196, 104, "Store", ["fetches and seals", "every build once"])
    box(294, 34, 196, 104, "Your panel", ["shop and settings form", "come from the options"])
    p.rect(564, 34, 292, 262, "panel", "blue", 8)
    p.text("Your node", 578, 59, 15.5, "text", "bold")
    p.text("image cache, oldest out first", 578, 82, 13, "mute")
    for i, w in enumerate((74, 58, 46, 38)):
        p.rect(578 + sum((74, 58, 46, 38)[:i]), 92, w - 3, 22, "blue", None, 3)
    p.rect(797, 92, 45, 22, "none", "dim", 3, ' stroke-dasharray="4 3"')
    for i in range(6):
        x, y = 578 + (i % 3) * 90, 134 + (i // 3) * 74
        p.rect(x, y, 84, 66, "bg", "soft", 6)
        p.crate(x + 42, y + 42, 17, "full" if i < 5 else "dash")
        p.text("microVM" if i < 5 else "next", x + 42, y + 58, 11, "dim", "mono", "middle")
    p.arrow(220, 86, 290, 86)
    p.arrow(490, 86, 560, 86)
    p.text("start", 525, 78, 12, "mute", "mono", "middle")
    p.arrow(220, 244, 560, 244)
    p.text("missing images, on demand", 392, 236, 12, "mute", "mono", "middle")
    p.arrow(122, 138, 122, 188)
    p.save("host", theme)


if __name__ == "__main__":
    for t in THEMES:
        hero(t), belt(t), anatomy(t), bars(t), wall(t), host(t)
        tile("tile-add", "Paste what you have", "A link is enough for a first draft.", t, t_add)
        tile("tile-test", "Tested by starting it", "Twice, in a real VM, on the same world.", t, t_test)
        tile("tile-rootless", "No root needed", "Tests run as your normal user.", t, t_rootless)
        tile("tile-windows", "Windows servers too", "Wine or Proton comes with the runtime.", t, t_windows)
        tile("tile-config", "Settings without code", "Panels build the form from the options.", t, t_config)
        tile("tile-cache", "Made for small disks", "Fetch on demand, share, drop the oldest.", t, t_cache)
    print(f"drew {len(list(HERE.glob('*.svg')))} pictures for {len(GAMES)} games")
