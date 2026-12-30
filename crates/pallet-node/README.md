# pallet-node

Runs game servers in microVMs from the images of `pallet-store`. It needs root, because it creates network devices and firewall rules.

```sh
pallet export /etc/pallet                      # catalog entries and start scripts
pallet-node up mc1 --game minecraft-java --mem 2048 --accept-terms NAME
pallet-node ls
pallet-node send mc1 "say hello"
pallet-node down mc1
```

`up` boots a server and keeps its data disk. `bench` boots one, waits until it is ready and prints the times.

## Snapshots

```sh
pallet-node template tpl-rust --game rust --mem 8192 --cpus 4 --accept-terms NAME
pallet-node spawn rust-1 --game rust
```

`template` starts the game until it is ready, takes unused memory back, pauses the VM and stores memory and disk. Memory is cut into 64 KB pieces. Empty ones are dropped, equal ones are stored once across all games, and the rest is compressed.

`spawn` copies the disk and restores the VM. The guest runs at once, and its memory arrives while it runs, in the order recorded with the snapshot. `warm` keeps the memory of a game in RAM, `cool` drops it again.

ARK: Survival Ascended with 12 GB of memory:

| | Size |
|---|---|
| Memory of the VM | 12 GB |
| In use after the balloon | 8.8 GB |
| On disk | 2.15 GB |
| Own memory of a server after a minute | 0.9 to 2.4 GB |

A server from a snapshot has the address, ports and passwords of the snapshot. Only one per snapshot can run at a time.

## Needs

- cloud-hypervisor 53 with [the patch](../../guest/cloud-hypervisor-mmap-restore.patch). Without it only `up` works.
- `nft`, `ip`, `systemd-run` and `mkfs.ext4`.
- A running `pallet-store serve`.
- The guest described in [guest](../../guest).
