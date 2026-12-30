#!/usr/bin/env python3
"""How much of the store is duplicate content, measured from the manifests.

Every sealed image has manifests/<id>.files.json with the sha256 of each file,
so this needs no mounts. Usage: dedupe-analysis.py [store root] [--present]
--present only counts artifacts whose image is still on disk.
"""
import json, os, sys
from collections import defaultdict

root = next((a for a in sys.argv[1:] if not a.startswith("--")), "/var/lib/pallet/store")
present_only = "--present" in sys.argv
GB = 1e9

arts = []
for name in sorted(os.listdir(f"{root}/manifests")):
    if not name.endswith(".json") or name.endswith(".files.json"):
        continue
    m = json.load(open(f"{root}/manifests/{name}"))
    fp = f"{root}/manifests/{m['id']}.files.json"
    if not os.path.exists(fp):
        continue
    if present_only and not os.path.exists(f"{root}/images/{m['id']}.erofs"):
        continue
    arts.append((m, json.load(open(fp))))

def report(title, sel):
    total = 0
    uniq = {}
    for m, files in sel:
        for f in files:
            total += f["size"]
            uniq[f["sha256"]] = f["size"]
    u = sum(uniq.values())
    nfiles = sum(len(f) for _, f in sel)
    print(f"{title:44} {len(sel):3} artifacts {nfiles:8} files  "
          f"{total/GB:7.2f} GB raw  {u/GB:7.2f} GB unique  saves {100*(1-u/total) if total else 0:5.1f} %")
    return uniq

kinds = defaultdict(list)
for a in arts:
    kinds[a[0]["kind"]].append(a)

print(f"store {root}, {'present images only' if present_only else 'all manifests'}\n")
all_u = report("all", arts)
for k, sel in sorted(kinds.items()):
    report(f"kind={k}", sel)

# Latest build per game only: what a node would hold with one version each.
latest = {}
for m, files in kinds["game"]:
    k = m["key"]
    if k not in latest or m["created_at"] > latest[k][0]["created_at"]:
        latest[k] = (m, files)
lat = list(latest.values())
games_u = report("games, latest build each", lat)
rt_u = report("runtimes (all builds)", kinds["runtime"])
report("latest games + runtimes + compat", lat + kinds["runtime"] + kinds["compat"])

# Within-game dedupe across versions vs across different games.
print("\nversions of the same game (raw sum vs unique):")
by_key = defaultdict(list)
for a in kinds["game"]:
    by_key[a[0]["key"]].append(a)
for k, sel in sorted(by_key.items()):
    if len(sel) > 1:
        report(f"  {k}", sel)

# Content shared between *different* games (latest builds).
owners = defaultdict(set)
size = {}
for m, files in lat:
    for f in files:
        owners[f["sha256"]].add(m["key"])
        size[f["sha256"]] = f["size"]
cross = {h: o for h, o in owners.items() if len(o) > 1}
cross_bytes = sum(size[h] * (len(o) - 1) for h, o in cross.items())
print(f"\nacross different games (latest): {len(cross)} shared contents, "
      f"{cross_bytes/GB:.2f} GB stored more than once")

# Name the shared files: first path seen per hash.
first_path = {}
for m, files in lat:
    for f in files:
        first_path.setdefault(f["sha256"], f["path"])
top = sorted(cross.items(), key=lambda kv: size[kv[0]] * (len(kv[1]) - 1), reverse=True)[:25]
for h, o in top:
    print(f"  {size[h]/1e6:8.1f} MB x{len(o):2}  {first_path[h][:70]:70}  {','.join(sorted(o))[:60]}")

# Runtimes overlapping each other: how much a shared base would save.
rown = defaultdict(set)
for m, files in kinds["runtime"]:
    for f in files:
        rown[f["sha256"]].add(m["key"])
        size[f["sha256"]] = f["size"]
print("\nruntimes, pairwise shared bytes (MB):")
rts = sorted({m["key"] for m, _ in kinds["runtime"]})
rsets = {r: set() for r in rts}
for m, files in kinds["runtime"]:
    rsets[m["key"]].update(f["sha256"] for f in files)
rsize = {r: sum(size[h] for h in s) for r, s in rsets.items()}
for r in rts:
    print(f"  {r:16} {rsize[r]/1e6:7.0f} MB  in >=2 runtimes: "
          f"{sum(size[h] for h in rsets[r] if len(rown[h]) > 1)/1e6:6.0f} MB")

# Game content already present in a runtime (e.g. libs shipped twice).
gr = set(games_u) & set(rt_u)
print(f"\ngame files identical to runtime files: {len(gr)}, {sum(size[h] for h in gr)/1e6:.0f} MB")

# File size distribution: chunk/object granularity matters for small files.
buckets = [(4096, "<4K"), (65536, "<64K"), (1 << 20, "<1M"), (16 << 20, "<16M"), (1 << 62, ">=16M")]
cnt = defaultdict(int); byt = defaultdict(int)
for h, s in all_u.items():
    for lim, lab in buckets:
        if s < lim:
            cnt[lab] += 1; byt[lab] += s; break
print("\nunique contents by size:")
for _, lab in buckets:
    print(f"  {lab:6} {cnt[lab]:8} files {byt[lab]/GB:7.2f} GB")

# Already-compressed formats: little to gain from erofs compression there.
packed = (".pak", ".utoc", ".ucas", ".ogg", ".mp3", ".png", ".jpg", ".zip", ".jar", ".gz",
          ".xz", ".zst", ".bank", ".bik", ".webm", ".mp4", ".bnk", ".wem", ".dds", ".assets", ".resource")
ext = defaultdict(int)
for m, files in lat:
    for f in files:
        e = os.path.splitext(f["path"])[1].lower()
        ext[e] += f["size"]
tot = sum(ext.values())
pk = sum(v for e, v in ext.items() if e in packed)
print(f"\nlatest games: {pk/GB:.2f} of {tot/GB:.2f} GB in usually-compressed formats")
for e, v in sorted(ext.items(), key=lambda kv: -kv[1])[:15]:
    print(f"  {e or '(none)':10} {v/GB:6.2f} GB")
