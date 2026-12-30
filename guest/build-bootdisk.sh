#!/usr/bin/env bash
# Build the fast-boot root disk: static busybox, pallet-exec and /init in erofs.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
out=${1:-/var/lib/pallet/fastboot}
. /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh
bb=$(nix build --no-link --print-out-paths nixpkgs#pkgsStatic.busybox | grep -v -- "-man$" | head -n1)
cc=$(nix build --no-link --print-out-paths nixpkgs#pkgsStatic.stdenv.cc | grep -v -- "-man$" | head -n1)
root=$(mktemp -d)
mkdir -p "$root"/{bin,proc,sys,dev,rt,game,data,cfg,compat,rtup,newroot}
cp "$bb/bin/busybox" "$root/bin/busybox"
for applet in $("$root/bin/busybox" --list); do ln -sf busybox "$root/bin/$applet"; done
"$cc"/bin/*-gcc -static -Os -s -o "$root/bin/pallet-exec" "$here/pallet-exec.c"
install -m 0755 "$here/init" "$root/init"
mkdir -p "$out"
nix shell nixpkgs#erofs-utils -c mkfs.erofs -zlz4hc --all-root "$out/boot.erofs" "$root" >/dev/null
rm -rf "$root"
ls -la "$out/boot.erofs"
