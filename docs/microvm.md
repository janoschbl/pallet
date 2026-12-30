# The microVM

Every Pallet server runs in a virtual machine of its own. This page says what that machine is made of, why it starts fast, and what does not work yet.

<img src="assets/inside.svg" width="100%" alt="The layers of a Pallet microVM, from KVM up to the world">

## What it is made of

| Part | What we use |
|---|---|
| Hypervisor | [cloud-hypervisor](https://github.com/cloud-hypervisor/cloud-hypervisor) 53 on KVM, with a [200-line patch](../guest/cloud-hypervisor-mmap-restore.patch) for quick memory restores |
| Kernel | The NixOS kernel, 6.18, uncompressed |
| Start system | A 6 MB initramfs with a static busybox and a [139-line shell script](../guest/init) as PID 1. No systemd |
| Userland | A read-only image, flattened from an OCI image. Debian, Java, .NET, Wine or Proton |
| Game | A read-only composefs image. The files are in shared packs, so two builds with the same file store it once |
| World | An ext4 disk of the server, laid over the game image |

The project began with [microvm.nix](https://github.com/microvm-nix/microvm.nix), which builds a NixOS guest per machine. The kernel still comes from there. The rest of NixOS had to go, because its normal start took longer than the start of some games.

<img src="assets/second.svg" width="100%" alt="0.4 seconds until the VM can start the game, against 6.5 seconds with systemd">

The guest without systemd also needs 270 to 290 MB less memory on the host.

In the tests of this catalog, the game was launched 0.63 seconds after the VM started. That is the median of 20 first starts on a busy desktop computer. The slowest took 1.9 seconds.

## Why big games start in seconds

A quick VM does not help when the game itself needs minutes to load. For those games, Pallet starts a server once, waits until it answers, and takes a snapshot.

<img src="assets/freeze.svg" width="100%" alt="Start once, freeze memory and disk, wake it">

1. The guest gives unused memory back, then the VM is paused.
2. The memory is cut into 64 KB pieces. Empty pieces are dropped, equal ones are stored once, and the rest is compressed. For ARK: Survival Ascended, 12 GB become 2.15 GB.
3. A new server gets a copy of the disk and continues where the snapshot stopped. It runs at once and loads memory in the order in which the game needs it. The order was recorded when the snapshot was made.

| Game | Normal start | From a snapshot |
|---|---|---|
| Rust | about 500 s | 0.9 s |
| Sons of the Forest | 115 s | 1.5 s |
| Project Zomboid | 105 s | 1.4 s |
| ARK: Survival Evolved | 80 s | 2.4 s |
| 7 Days to Die | 60 s | 2.2 to 2.4 s |
| Arma Reforger | 46 s | 0.5 s |
| Squad | 45 s | 1.1 s |
| Unturned | 23.6 s | 0.45 s |
| Wreckfest 2 | 17.9 s | 1.0 s |

Measured in October 2026 on a Ryzen 7 1700X with a SATA disk. Ready means that the server answered a status query. For games that do not answer queries, it means that the port was open or that the server reported it in its log.

## Compared with containers

Most game panels run servers in containers. Containers share the kernel of the host, so a hole in that kernel concerns every customer on the machine. A Pallet server has its own kernel, and the processor separates it from the others. Memory is a hard limit, and a running server can be frozen as a whole.

The price is a little memory per server for that kernel.

## Limits

- Snapshots are made by [`pallet-node`](../crates/pallet-node), which needs root. `pallet test` needs none and starts normal VMs.
- Two servers from the same snapshot cannot run at the same time yet, because they would have the same address and passwords.
- A snapshot contains a finished world. Every map size and seed of Rust needs its own.
- A snapshot belongs to one build of a game. After an update it has to be made again.
- A start from a snapshot is only as good as the game's own reaction to a jump in time. Test every game before you offer it that way.
