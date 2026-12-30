#!/usr/bin/env bash
# Tiny initramfs for the stock NixOS guest kernel: the virtio/erofs/ext4/overlay
# modules (plus ntsync when the kernel has it), static busybox, pallet-exec and
# the fast /init. No NixOS stage 1, no systemd.
# Usage: build-initrd.sh <modules-dir> <out-dir>
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
moddir=$1; out=$2
kver=$(ls "$moddir/lib/modules")
. /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh
bb=$(nix build --no-link --print-out-paths nixpkgs#pkgsStatic.busybox | grep -v -- "-man$" | head -n1)
cc=$(nix build --no-link --print-out-paths nixpkgs#pkgsStatic.stdenv.cc | grep -v -- "-man$" | head -n1)
root=$(mktemp -d)
mkdir -p "$root"/{bin,proc,sys,dev,rt,game,data,cfg,compat,rtup,newroot,lib/modules}
cp "$bb/bin/busybox" "$root/bin/busybox"
for applet in $("$root/bin/busybox" --list); do ln -sf busybox "$root/bin/$applet"; done
"$cc"/bin/*-gcc -static -Os -s -o "$root/bin/pallet-exec" "$here/pallet-exec.c"
: > "$root/lib/modules/load.order"
for m in virtio_pci virtio_blk virtio_net virtio_console virtio_balloon erofs ext4 overlay ntsync; do
  if ! deps=$(/sbin/modprobe --show-depends -S "$kver" -d "$moddir" "$m"); then
    [[ $m == ntsync ]] && continue
    exit 1
  fi
  awk '$1=="insmod"{print $2}' <<<"$deps" | while read -r ko; do
    name=$(basename "$ko"); name=${name%.xz}; name=${name%.zst}
    [[ -f "$root/lib/modules/$name" ]] && continue
    case "$ko" in
      *.xz) xz -dc "$ko" > "$root/lib/modules/$name" ;;
      *.zst) zstd -qdc "$ko" > "$root/lib/modules/$name" ;;
      *) cp "$ko" "$root/lib/modules/$name" ;;
    esac
    echo "$name" >> "$root/lib/modules/load.order"
  done
done
sed 's|^mount -t proc proc /proc$|mount -t proc proc /proc\nfor m in $(cat /lib/modules/load.order); do insmod /lib/modules/$m 2>/dev/null; done|' "$here/init" > "$root/init"
chmod 755 "$root/init"
mkdir -p "$out"
(cd "$root" && find . | cpio -o -H newc --quiet) > "$out/initrd.cpio"
rm -rf "$root"
ls -la "$out/initrd.cpio"
