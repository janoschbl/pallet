#!/usr/bin/env python3
"""Writes docs/index.html, the status page on GitHub Pages, from index.json.

    python3 docs/assets/site.py

The page itself is status.template.html. covers.json remembers where the picture
of each game is, new games are looked up in the Steam store. The pictures stay
on the servers of the store. other-games.json lists names without a manifest.
why.json says in one sentence why a game does not run, for the tooltip.
"""

import json
import re
import urllib.parse
import urllib.request
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

HERE = Path(__file__).parent
ROOT = HERE.parent.parent
CDN = "https://shared.steamstatic.com/store_item_assets/steam/apps"
games = json.loads((ROOT / "index.json").read_text())["games"]
other = json.loads((HERE / "other-games.json").read_text())
reasons = json.loads((HERE / "why.json").read_text())
worked = {o["key"] for o in other if o["status"] in "ws"}
plain = lambda s: re.sub(r"[^a-z0-9]", "", s.lower())


def status(g):
    if g["status"] == "verified":
        r = g["result"]
        boot = r["second_start"] or r["first_start"]
        return ("w" if boot < 20 else "s"), round(boot, 1)
    if g["needs"]:
        return "b", None
    if g["key"] in reasons:
        return "x", None
    return ("t" if g["key"] in worked else "r"), None


NEEDS = {
    "token": "Needs a personal key from the publisher before it starts.",
    "steam-account": "The server files are only for Steam accounts that own the game.",
    "client-files": "Needs files exported from the game by someone who owns it.",
}


def why(key, state, needs=None):
    """Only for rows that do not run. Blocked and broken rows must have a reason."""
    if state in "ws":
        return None
    reason = reasons.get(key) or NEEDS.get(needs)
    if state in "bx" and not reason:
        raise SystemExit(f"why.json has no reason for {key}")
    return reason


keys, names = {g["key"] for g in games}, {plain(g["name"]) for g in games}
rows = [[g["key"], g["name"], *status(g), why(g["key"], status(g)[0], g["needs"])] for g in games]
rows += [[o["key"], o["name"], state := "o" if o["status"] in "ws" else o["status"], None, why(o["key"], state)] for o in other if o["key"] not in keys and plain(o["name"]) not in names]


def get(url):
    with urllib.request.urlopen(urllib.request.Request(url, headers={"User-Agent": "Mozilla/5.0 pallet"}), timeout=20) as f:
        return f.read()


def picture(key, name, app):
    try:
        if not app:
            found = json.loads(get("https://store.steampowered.com/api/storesearch/?cc=us&l=en&term=" + urllib.parse.quote(name)))["items"]
            app = next((i["id"] for i in found if plain(i["name"]) == plain(name)), None)
        if not app:
            return None
        try:
            get(f"{CDN}/{app}/capsule_231x87.jpg")
            return f"{CDN}/{app}/capsule_231x87.jpg"
        except OSError:
            d = json.loads(get(f"https://store.steampowered.com/api/appdetails?appids={app}&filters=basic"))[str(app)]
            return re.sub(r"\?.*", "", d["data"]["capsule_imagev5"]) if d["success"] else None
    except (OSError, KeyError, ValueError, TypeError):
        return None


file = HERE / "covers.json"
covers = json.loads(file.read_text()) if file.exists() else {}
apps = {g["key"]: g["store_app"] for g in games}
new = [r for r in rows if r[0] not in covers]
with ThreadPoolExecutor(5) as pool:
    covers |= dict(zip([r[0] for r in new], pool.map(lambda r: picture(r[0], r[1], apps.get(r[0])), new)))
file.write_text(json.dumps(dict(sorted(covers.items())), indent=1) + "\n")

page = (HERE / "status.template.html").read_text()
page = page.replace("/*COVERS*/", json.dumps({r[0]: covers[r[0]] for r in rows if covers.get(r[0])}))
page = page.replace("/*GAMES*/", json.dumps(rows, ensure_ascii=False))
(ROOT / "docs/index.html").write_text(page)
print(f"docs/index.html: {len(rows)} games, no picture for {', '.join(r[0] for r in rows if not covers.get(r[0])) or 'none'}")
