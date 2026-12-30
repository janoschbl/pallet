#!/usr/bin/env bash
# Build each game with Pallet Store, boot it with pallet-node, record the
# result, remove the instance. Usage: bench-all.sh key[:mem[:runtime[:K=V,K=V]]] ...
set -uo pipefail
who=${PALLET_TERMS_BY:?set PALLET_TERMS_BY to the name that accepts the terms of the games}
export PATH=/root/.nix-profile/bin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
export HOME=/root
out=/var/lib/pallet/node/bench
mkdir -p "$out/logs"
for spec in "$@"; do
  IFS=: read -r key mem runtime extra <<<"$spec"
  mem=${mem:-2048}
  echo "=== $(date -u +%H:%M:%S) $key mem=$mem runtime=${runtime:-catalog}"
  # Build in the background and abort it if the disk is about to run full.
  pallet-store build "$key" --drop-staging --accept-terms "$who" >"$out/logs/$key.build.log" 2>&1 &
  bpid=$!; toobig=0
  while kill -0 "$bpid" 2>/dev/null; do
    if (( $(df --output=avail -BM / | tail -1 | tr -dc 0-9) < 2500 )); then
      toobig=1; pkill -P "$bpid" 2>/dev/null; pkill -x steamcmd 2>/dev/null; pkill -f steamcmd.sh 2>/dev/null; kill "$bpid" 2>/dev/null
    fi
    sleep 5
  done
  wait "$bpid"; brc=$?
  if (( toobig )); then
    rm -rf "/var/lib/pallet/store/staging/games/$key" /var/lib/pallet/store/images/.building-*
    echo "    too big for this disk (aborted below 2.5 GB free)"
    printf '{"game":"%s","outcome":"too-big-for-disk"}\n' "$key" >"$out/$key.json"
    continue
  fi
  if (( brc != 0 )); then
    echo "    build failed: $(tail -n 3 "$out/logs/$key.build.log" | tr '\n' ' ' | cut -c1-300)"
    printf '{"game":"%s","outcome":"build-failed"}\n' "$key" >"$out/$key.json"
    continue
  fi
  echo "    built $(grep -m1 '"id"' "$out/logs/$key.build.log" | cut -d'"' -f4 | cut -c1-12) in $(grep -m1 'real' "$out/logs/$key.build.log" || true)"
  args=(bench "b-$key" --game "$key" --mem "$mem" --accept-terms "$who" --timeout "${BENCH_TIMEOUT:-600}")
  [[ -n "${runtime:-}" ]] && args+=(--runtime "$runtime")
  if [[ -n "${extra:-}" ]]; then
    IFS=, read -r -a kvs <<<"$extra"
    for kv in "${kvs[@]}"; do args+=(--env "$kv"); done
  fi
  pallet-node "${args[@]}" >"$out/logs/$key.bench.log" 2>&1
  pallet-node rm "b-$key" >/dev/null 2>&1
  python3 - "$out/$key.json" <<'PY'
import json,sys
d=json.load(open(sys.argv[1]))
s=d.get("seconds",{})
print(f'    {d["outcome"]:<10} ready={s.get("ready","-")} launch={s.get("launch","-")} mem={d.get("guest_mem_used_mb")}MB img={d.get("game_image_mb")}MB {d.get("first_runtime_message") or ""}'[:300])
PY
  # Keep only small images around; big ones are rebuilt on demand.
  id=$(python3 -c "import json;print(json.load(open('$out/$key.json')).get('artifact',''))")
  if [[ -n "$id" && -f "/var/lib/pallet/store/images/$id.erofs" ]] && (( $(stat -c %s "/var/lib/pallet/store/images/$id.erofs") > 600000000 )); then
    rm -f "/var/lib/pallet/store/images/$id.erofs"
  fi
done
echo "=== done $(date -u +%H:%M:%S)"
