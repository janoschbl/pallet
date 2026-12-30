#!/usr/bin/env bash
# Pallet agent (v0, shell). Prepares the guest and runs the game's
# start script inside a sandbox whose root is the runtime image, with
# /home/container = game image + data disk, exactly like the Wings container.
set -euo pipefail
cfg=/pallet/config
log() { echo "[Pallet] $*"; }
trap 'log "agent failed at line $LINENO (exit $?)"' ERR

# Keep a copy of everything on the data disk for post-mortems.
exec > >(tee -a /pallet/data/agent.log /dev/ttyS0) 2>&1
[[ -n "${PALLET_TRACE:-}" ]] && set -x
[[ -f $cfg/instance.env ]] || { log "no instance config"; exit 1; }
log "agent start uptime=$(cut -d' ' -f1 /proc/uptime)"

set -a
# shellcheck disable=SC1091
. "$cfg/instance.env"
set +a

ip link set lo up
dev=$(ls /sys/class/net | grep -v '^lo$' | head -n1)
ip link set "$dev" up
ip addr add "$PALLET_IP" dev "$dev"
ip route add default via "$PALLET_GW"
rm -f /etc/hosts
printf '127.0.0.1 localhost %s\n::1 localhost\n' "$(cat /proc/sys/kernel/hostname)" > /etc/hosts
if ! grep -q '^nameserver' /etc/resolv.conf 2>/dev/null; then
  rm -f /etc/resolv.conf
  { printf 'nameserver %s\n' $PALLET_DNS; echo 'options single-request-reopen'; } > /etc/resolv.conf
fi

mkdir -p /pallet/data/upper /pallet/data/work /pallet/home
chown 1000:1000 /pallet/data/upper
mount -t overlay overlay \
  -o lowerdir=/pallet/game,upperdir=/pallet/data/upper,workdir=/pallet/data/work /pallet/home
install -d -o 1000 -g 1000 /pallet/home/.steamcmd
install -o 1000 -g 1000 -m 0755 "$cfg/runtime-dispatcher.sh" /pallet/home/.steamcmd/runtime-dispatcher-v2.sh

# Console input stays open so the dispatcher never sees EOF on stdin.
mkfifo -m 600 /run/pallet-console
chown 1000:1000 /run/pallet-console
exec 3<>/run/pallet-console

( while sleep 30; do
    log "mem used_mb=$(free -m | awk '/^Mem:/{print $3}') load=$(cut -d' ' -f1 /proc/loadavg)"
  done ) &

log "launching ${STEAM_GAME_KEY} uptime=$(cut -d' ' -f1 /proc/uptime)"
set +e
setpriv --reuid=1000 --regid=1000 --clear-groups -- \
  bwrap --ro-bind /pallet/runtime / \
        --bind /pallet/home /home/container \
        --proc /proc --dev /dev --tmpfs /tmp --tmpfs /run \
        --ro-bind /etc/resolv.conf /etc/resolv.conf \
        --ro-bind /etc/hosts /etc/hosts \
        --unshare-pid --die-with-parent \
        --chdir /home/container \
        --setenv HOME /home/container --setenv USER container \
        --setenv PATH "${RUNTIME_PATH}" \
        bash .steamcmd/runtime-dispatcher-v2.sh <&3
rc=$?
log "dispatcher exited rc=$rc"
exit $rc
