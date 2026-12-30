#!/usr/bin/env python3
"""Writes docs/index.html, the status page on GitHub Pages, from index.json.

    uv run --with fonttools docs/assets/site.py
"""

import html
import math
from datetime import date

from make import COLORS, GAMES, OK, ROOT, Pic

REPO = "https://github.com/janoschbl/pallet-catalog"
e = html.escape
NEEDS = {"token": "a token from the maker of the game", "steam-account": "a Steam account that owns the game", "client-files": "files exported from the game client"}
LABEL = {"ok": "verified", "fail": "test failed", "todo": "waiting for a test", "you": "needs something from you"}
SHORT = {**LABEL, "you": "needs you", "todo": "waiting"}


def state(g):
    if g["status"] == "verified":
        return "ok"
    return "you" if g["needs"] else "fail" if g["status"] == "failed" else "todo"


by = {s: sorted((g for g in GAMES if state(g) == s), key=lambda g: g["name"].lower()) for s in LABEL}


def art(draw, w, h):
    p = Pic(w, h, "", frame=False)
    draw(p)
    return "".join(p.out)


def symbol(id_, kind):
    return f'<symbol id="{id_}" viewBox="0 0 38 44">{art(lambda p: p.crate(19, 42, 20.5, kind), 38, 44)}</symbol>'


def outline():
    """A crate that is only drawn, for games that wait for something."""
    x, y, s = 19, 42, 20.5
    P = lambda a, b, c: f"{x + (a - b) * .866:.1f} {y - (a + b) * .5 - c:.1f}"
    d = f"M{P(0, 0, 0)}L{P(s, 0, 0)}L{P(s, 0, s)}L{P(s, s, s)}L{P(0, s, s)}L{P(0, s, 0)}ZM{P(0, 0, 0)}V{y - s}M{P(s, 0, s)}L{P(0, 0, s)}L{P(0, s, s)}"
    return lambda c, dash: f'<path d="{d}" fill="none" stroke="{c}" stroke-width="1.5" stroke-linejoin="round" stroke-dasharray="{dash}"/>'


draw = outline()
SYMBOLS = (symbol("ok", "full") + symbol("todo", "ghost")
           + f'<symbol id="you" viewBox="0 0 38 44">{draw(COLORS["text"], "none")}</symbol><symbol id="fail" viewBox="0 0 38 44">{draw("#ff6a55", "3 2.5")}</symbol>')
MARK = f'<svg class="mark" viewBox="0 0 112 80" aria-hidden="true">{art(lambda p: p.pallet(56, 78, 58, 4), 112, 80)}</svg>'


def use(s, cls=""):
    return f'<svg class="{cls}" viewBox="0 0 38 44" aria-hidden="true"><use href="#{s}"/></svg>'


def facts(g):
    s, r = state(g), g["result"]
    if s == "ok":
        return f'{r["first_start"]:.0f} s first start, {r["second_start"] or 0:.0f} s restart, {r["memory_mb"] or 0} MB memory, {r["bytes"] / 1e9:.1f} GB download'
    if s == "you":
        return f'Needs {NEEDS[g["needs"]]}'
    if s == "fail":
        return (r["reason"] or "The last test failed").split("\n")[0]
    return "Drafted by pallet add, no test yet" if g["status"] == "draft" else "Written by hand, no current test"


def shelf():
    return "".join(f'<a href="#{g["key"]}" data-t="{e(g["name"])}. {e(LABEL[s])}" aria-label="{e(g["name"])}, {LABEL[s]}">{use(s)}</a>' for s in LABEL for g in by[s])


def starts():
    rows = sorted((g for g in OK if g["result"]["second_start"]), key=lambda g: g["result"]["second_start"])
    x0, x1, rh = 236, 816, 21
    lim = math.log10(max([100] + [g["result"][k] for g in rows for k in ("first_start", "second_start")]) * 1.12)
    X = lambda v: x0 + (x1 - x0) * math.log10(max(v, 1)) / lim
    h, out = 28 + len(rows) * rh, []
    for v in (1, 3, 10, 30, 100, 300):
        if math.log10(v) <= lim:
            out.append(f'<path d="M{X(v):.1f} 22V{h}" class="grid"/><text x="{X(v):.1f}" y="12" text-anchor="middle">{v} s</text>')
    for i, g in enumerate(rows):
        y, a, b = 28 + i * rh, g["result"]["first_start"], g["result"]["second_start"]
        w = max(X(b) - x0, 6)
        out.append(f'<g><title>{e(g["name"])}: first start {a:.1f} s, restart {b:.1f} s</title><rect x="0" y="{y - 3}" width="868" height="{rh}" class="hit"/>'
                   f'<text x="{x0 - 12}" y="{y + 11}" text-anchor="end">{e(g["name"][:31])}</text><rect x="{x0}" y="{y + 1}" width="{w:.1f}" height="13" rx="2" class="plank"/>'
                   f'<path d="M{x0 + 4} {y + 7.5}h.1M{x0 + w - 4:.1f} {y + 7.5}h.1" class="nail"/><path d="M{X(a):.1f} {y - 1}V{y + 16}" class="tick"/>'
                   f'<text x="{max(X(a), X(b)) + 8:.1f}" y="{y + 11.5}" class="v">{b:.1f}</text></g>')
    return f'<svg viewBox="0 0 868 {h}" role="img" aria-label="Seconds until each verified server is ready">{"".join(out)}</svg>'


def row(g):
    s = state(g)
    ports = ", ".join(f'{p["name"]} {p["proto"] if p["proto"] != "both" else "udp and tcp"}' + (f' {p["fixed"]}' if p["fixed"] else "") for p in g["ports"] if not p["private"])
    opts = ", ".join(o["name"] for o in g["options"])
    d = [("runs on", g["runtime"]), ("ports", ports), ("options", opts), ("plan for", f'{g["size"]["memory"]} MB memory, {g["size"]["cpus"]} CPUs')]
    if s == "ok":
        d.append(("tested", f'{g["result"]["date"]}, build {g["result"]["build"]}'))
    if g["notes"]:
        d.append(("note", g["notes"]))
    links = f'<a href="{REPO}/blob/main/games/{g["key"]}/game.toml">game.toml</a>'
    if g["store_app"]:
        links += f' <a href="https://store.steampowered.com/app/{g["store_app"]}">Steam page</a>'
    dl = "".join(f"<dt>{k}</dt><dd>{e(v)}</dd>" for k, v in d if v)
    return (f'<details class="g" id="{g["key"]}" data-s="{s}" data-n="{e(g["name"].lower())}"><summary><span class="k">{use(s, "i")}{SHORT[s]}</span>'
            f'<span><b>{e(g["name"])}</b><i>{e(facts(g)[:170])}</i></span></summary><div class="d"><dl>{dl}</dl><p>{links}</p></div></details>')


chips = "".join(f'<button data-s="{s}" aria-pressed="false">{use(s, "i")}{LABEL[s]} <em>{len(by[s])}</em></button>' for s in LABEL if by[s])
C = COLORS
css = f"""
:root{{color-scheme:dark;--bg:{C['bg']};--panel:{C['panel']};--line:{C['line']};--soft:{C['soft']};--text:{C['text']};--mute:{C['mute']};--dim:#94826e;--amber:{C['amber']};--mono:"Mono",monospace}}
@font-face{{font-family:Display;src:url(assets/fonts/FunnelDisplay.ttf);font-weight:300 800;font-display:swap}}
@font-face{{font-family:Sans;src:url(assets/fonts/FunnelSans.ttf);font-weight:300 800;font-display:swap}}
@font-face{{font-family:Mono;src:url(assets/fonts/JetBrainsMono.ttf);font-weight:100 800;font-display:swap}}
*{{box-sizing:border-box}}html{{scroll-behavior:smooth}}body{{margin:0;background:var(--bg);color:var(--text);font:15px/1.5 Sans,system-ui,sans-serif}}
main{{width:min(900px,calc(100% - 40px));margin:44px auto 40px}}a{{color:var(--amber);text-underline-offset:3px}}
header{{display:flex;gap:20px;align-items:center}}.mark{{width:96px;flex:none}}.eye{{font:12px var(--mono);color:var(--amber);margin:0 0 2px}}
h1{{font:700 30px/1.2 Display,sans-serif;margin:0;text-wrap:balance}}h2{{font:700 20px/1.3 Display,sans-serif;margin:0 0 14px}}p{{margin:6px 0 0;color:var(--mute)}}section{{margin-top:52px}}
.panel{{border:1px solid var(--line);border-radius:10px;padding:18px;background:var(--panel)}}
.shelf{{display:grid;grid-template-columns:repeat(auto-fill,minmax(37px,1fr));gap:6px 2px;justify-items:center}}.shelf a{{display:block;width:34px;border-radius:4px;transition:transform .12s}}.shelf svg{{display:block;width:100%}}
.shelf a:hover,.shelf a:focus-visible{{transform:translateY(-4px)}}:focus-visible{{outline:2px solid var(--text);outline-offset:2px}}
#say{{font:12px var(--mono);color:var(--mute);margin:16px 0 0;padding-top:12px;border-top:1px solid var(--line);min-height:31px}}
.foot,footer{{font:12px/1.6 var(--mono);color:var(--dim);margin-top:10px}}.chart{{overflow-x:auto}}.chart svg{{display:block;width:100%;min-width:600px}}
text{{font:12px var(--mono);fill:var(--mute)}}text.v{{fill:var(--text)}}.grid{{stroke:var(--line)}}.hit{{fill:transparent}}g:hover>.hit{{fill:var(--line)}}.plank{{fill:var(--amber)}}.nail{{stroke:{C['seam']};stroke-width:2.6;stroke-linecap:round}}.tick{{stroke:var(--text);stroke-width:2}}
.tools{{display:flex;flex-wrap:wrap;gap:8px;margin-bottom:14px}}input{{flex:1 1 100%;background:var(--panel);border:1px solid var(--soft);border-radius:8px;color:var(--text);font:14px var(--mono);padding:10px 13px}}input::placeholder{{color:var(--dim)}}
button{{display:flex;gap:7px;align-items:center;background:none;border:1px solid var(--line);border-radius:8px;color:var(--mute);font:14px Sans,sans-serif;padding:6px 11px;cursor:pointer;transition:background .12s}}button:hover{{background:var(--line)}}button[aria-pressed=true]{{border-color:var(--amber);color:var(--text)}}em{{font-style:normal;color:var(--text)}}
.i{{width:15px;height:17px;flex:none}}.g{{border-top:1px solid var(--line);scroll-margin-top:20px}}.g[hidden]{{display:none}}.rows{{border-bottom:1px solid var(--line)}}
summary{{display:grid;grid-template-columns:140px 1fr;gap:16px;padding:10px 8px;cursor:pointer;list-style:none;transition:background .12s}}summary::-webkit-details-marker{{display:none}}summary:hover{{background:var(--panel)}}
.k{{display:flex;gap:9px;align-items:center;align-self:start;font:12px/1.9 var(--mono);color:var(--mute)}}b{{font-weight:600}}i{{display:block;font-style:normal;color:var(--mute);font-size:14px;overflow-wrap:anywhere}}
.d{{padding:2px 8px 16px 164px}}dl{{display:grid;grid-template-columns:80px 1fr;gap:3px 14px;margin:0;font-size:14px}}dt{{font:12px/1.75 var(--mono);color:var(--dim)}}dd{{margin:0;overflow-wrap:anywhere}}.d a{{margin-right:16px;font-size:14px}}
pre{{margin:0;font:13.5px/1.9 var(--mono);overflow-x:auto;color:var(--text)}}pre s{{text-decoration:none;color:var(--dim)}}
@media(max-width:620px){{summary{{grid-template-columns:1fr;gap:2px}}.d{{padding-left:8px}}.mark{{width:68px}}h1{{font-size:23px}}}}
@media(prefers-reduced-motion:reduce){{*{{transition:none!important;scroll-behavior:auto!important}}}}
"""
js = """
const q=document.getElementById("f"),rows=[...document.querySelectorAll(".g")],chips=[...document.querySelectorAll("button")],say=document.getElementById("say"),none=document.getElementById("none"),start=say.textContent;let on="";
const draw=()=>{const t=q.value.trim().toLowerCase();let n=0;for(const r of rows){r.hidden=!(r.dataset.n.includes(t)&&(!on||r.dataset.s===on));n+=!r.hidden}none.hidden=n>0};
q.addEventListener("input",draw);
for(const c of chips)c.addEventListener("click",()=>{on=on===c.dataset.s?"":c.dataset.s;for(const x of chips)x.setAttribute("aria-pressed",x.dataset.s===on);draw()});
const open=()=>{const r=document.getElementById(decodeURIComponent(location.hash.slice(1)));if(r&&r.matches(".g")){if(r.hidden){q.value="";on="";for(const x of chips)x.setAttribute("aria-pressed",false);draw()}r.open=true;r.scrollIntoView()}};
addEventListener("hashchange",open);open();
for(const a of document.querySelectorAll(".shelf a")){for(const v of ["mouseenter","focus"])a.addEventListener(v,()=>say.textContent=a.dataset.t);for(const v of ["mouseleave","blur"])a.addEventListener(v,()=>say.textContent=start);a.addEventListener("click",()=>{if(location.hash===a.hash)open()})}
"""
today = date.today()
page = f"""<!DOCTYPE html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><title>Pallet game status</title>
<meta name="description" content="{len(OK)} of {len(GAMES)} game servers verified in a microVM"><style>{css}</style></head><body>
<svg width="0" height="0" style="position:absolute" aria-hidden="true">{SYMBOLS}</svg><main>
<header>{MARK}<div><p class="eye">Pallet, game status, {today.day} {today:%B %Y}</p><h1>{len(OK)} of {len(GAMES)} game servers are verified</h1></div></header>
<p>Verified means started, stopped and started again on the same data in a real microVM. <a href="{REPO}">Repository</a></p>
<section><div class="panel"><div class="shelf">{shelf()}</div><p id="say">One crate is one game. Point at a crate for its name, click it for the details.</p></div></section>
<section><h2>Seconds until players can join</h2><div class="panel chart">{starts()}</div>
<p class="foot">Plank: restart on existing data. Line: very first start. Logarithmic, measured on one desktop computer that was also doing other work.</p></section>
<section><h2>Every game</h2><div class="tools"><input id="f" type="search" placeholder="Filter by name" aria-label="Filter games by name">{chips}</div>
<div class="rows">{"".join(row(g) for s in LABEL for g in by[s])}</div><p id="none" hidden>No game matches this filter.</p></section>
<section><h2>Yours is missing?</h2><div class="panel"><pre>pallet add "name of the game"   <s># or a link, an egg, a folder</s>
pallet test its-key             <s># starts it twice in a microVM</s></pre></div></section>
<footer style="margin-top:52px">pallet-catalog, {today.isoformat()}, drawn from <a href="{REPO}/blob/main/index.json">index.json</a></footer>
</main><script>{js}</script></body></html>
"""
(ROOT / "docs/index.html").write_text(page)
print(f"docs/index.html: {len(page) // 1024} KB, " + ", ".join(f"{len(by[s])} {LABEL[s]}" for s in LABEL))
