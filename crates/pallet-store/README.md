# pallet-store

Downloads every build of a game once, seals it into a read-only image and serves it to the nodes.

```sh
pallet export /etc/pallet
pallet-store import /etc/pallet/games
pallet-store build-runtime steamrt-debian
pallet-store build valheim
pallet-store serve --bind 127.0.0.1:8090
```

Sources are SteamCMD, archives and single files with a checksum, OCI images, and [mcjars](https://mcjars.app) for Minecraft. Runtimes are flattened OCI images.

An image is a small composefs file with the names, and shared packs with the contents. Two builds with the same file store it once.

## Minecraft

Every version of every server type is a branch, for example `paper-1.21.1`. A branch that nobody has asked for yet is built on its first start. `mc-sync` builds them ahead of time.

| Branch | First build, download included |
|---|---|
| `fabric-1.20.1` | 0.4 s |
| `vanilla-1.8.9` | 0.7 s |
| `paper-1.21.1` | 3.1 s |
| `forge-1.20.1` | 5.3 s |
| `neoforge-1.21.1` | 6.0 s |

## Wine and Proton

A Windows server normally sets up its own Windows folder on the first start. `build-compat` does that once per runtime. Ground Branch then listens after 9 seconds instead of 71.

## Needs

`mkfs.erofs`, `mkcomposefs` and, for Steam games, `steamcmd`. `build-compat` needs root.
