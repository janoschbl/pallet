# Guest

What runs inside a Pallet microVM. Every game uses the same guest.

| File | Job |
|---|---|
| `init` | PID 1. Mounts the disks, sets up the network, starts the game's script |
| `pallet-exec.c` | Enters the runtime image and drops to user 1000 |
| `build-initrd.sh` | Packs both with busybox and nine kernel modules into a 6 MB initramfs |
| `build-bootdisk.sh` | The same as a boot disk, for a kernel with everything built in |
| `cloud-hypervisor-mmap-restore.patch` | Two restore modes for cloud-hypervisor 53, `mmap` and `external` |
| `nixos/` | The first guest, with systemd. The kernel still comes from this flake |

## Disks

| Disk | Content | Writable |
|---|---|---|
| vda | Boot disk | no |
| vdb | Runtime: Debian, Java, Wine and so on | no |
| vdc | Game | no |
| vdd | Data of the server | yes |
| vde | Settings and start script | no |
| vdf | Prebuilt Wine or Proton prefix, when the runtime has one | no |
| after that | Packs with the file contents of vdb, vdc and vdf | no |

`init` finds the packs by their serial number `pallet-pack`. The game and the data disk become one folder, `/home/container`, through overlayfs.

## Build

```sh
nix build ./nixos                              # kernel path and a NixOS boot disk
./build-initrd.sh <kernel-modules-dir> <out>   # the fast initramfs
```

`pallet-node` reads a JSON file with the paths:

```json
{
  "kernel": "/var/lib/pallet/guest/vmlinux",
  "initrd": "/var/lib/pallet/guest/initrd.cpio",
  "store_disk": "/var/lib/pallet/guest/boot.erofs",
  "cmdline": "console=ttyS0 reboot=t panic=-1 8250.nr_uarts=1 rdinit=/init quiet",
  "console": "pty"
}
```

## Measured

Start of the VM until the game was ready, on a small server with 2 virtual cores:

| | NixOS with systemd | `init` |
|---|---|---|
| `init` or the agent runs | 6.4 to 6.6 s | 0.40 to 0.42 s |
| Counter-Strike 1.6 | 9.3 s | 3.2 s |
| Factorio | 15.9 s | 9.3 s |
| Minecraft Java | 27.8 s | 13.4 s |
| Memory on the host | 270 to 290 MB more | |

The patch changes cloud-hypervisor and is under the licenses of that project, Apache 2.0 and BSD 3-Clause.
