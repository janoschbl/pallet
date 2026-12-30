<img src="docs/assets/hero.svg" width="100%" alt="Pallet catalog. Any game server, boxed once, in a microVM of its own.">

<img src="docs/assets/wake.svg" width="100%" alt="Rust needs 500 seconds for a normal start and 0.9 seconds out of a snapshot. Eight more games start in 0.5 to 2.4 seconds.">

<img src="docs/assets/freeze.svg" width="100%" alt="Start a server once, freeze memory and disk, wake it in about a second">

### The microVM

<img src="docs/assets/inside.svg" width="100%" alt="From the ground up: KVM, cloud-hypervisor, a NixOS kernel, our own init, Linux or Wine, the game, your world">

<img src="docs/assets/second.svg" width="100%" alt="Our own init is ready after 0.4 seconds, a usual NixOS VM after 6.5 seconds">

<p align="center"><sub>How it works, how it was measured and what is missing: <a href="docs/microvm.md">docs/microvm.md</a>.</sub></p>

### The catalog

<img src="docs/assets/belt.svg" width="100%" alt="A link goes into pallet add, one readable file comes out, pallet test turns it into a verified game.">

<p align="center">
<img src="docs/assets/tile-add.svg" width="49%" alt="Paste what you have. A link is enough for a first draft.">
<img src="docs/assets/tile-test.svg" width="49%" alt="Tested by starting it twice in a real VM on the same world.">
<img src="docs/assets/tile-rootless.svg" width="49%" alt="No root needed. Tests run as your normal user.">
<img src="docs/assets/tile-windows.svg" width="49%" alt="Windows servers too. Wine or Proton comes with the runtime.">
<img src="docs/assets/tile-config.svg" width="49%" alt="Settings without code. Panels build the form from the options.">
<img src="docs/assets/tile-cache.svg" width="49%" alt="Made for small disks. Fetch on demand, share, drop the oldest.">
</p>

### Add a game

```sh
pallet add enshrouded                                  # a name
pallet add https://store.steampowered.com/app/892970   # a store page
pallet add https://github.com/veloren/veloren          # a project with releases
pallet add egg-something.json                          # a Pterodactyl or Pelican egg
pallet add ~/servers/my-server                         # a folder that already works

pallet test enshrouded
```

<img src="docs/assets/anatomy.svg" width="100%" alt="The parts of a game.toml: source, ports, options, launch, ready and stop.">

<p align="center"><sub>The whole format is on one page: <a href="docs/format.md">docs/format.md</a></sub></p>

### On the shelf

<img src="docs/assets/bars.svg" width="100%" alt="Start times of the verified games">

<a href="https://janoschbl.github.io/pallet/"><img src="docs/assets/status.png" width="100%" alt="The status page, a list of every game with its picture and status"></a>

<p align="center"><sub><a href="https://janoschbl.github.io/pallet/">Open the status page</a>. A game works when it started, stopped and started again on the same data in a VM, with exactly this manifest.</sub></p>

### What is in the box

| | |
|---|---|
| [games](games), [runtimes](runtimes) | The catalog. One file per game |
| [crates/pallet](crates/pallet) | `pallet`: add, check and test games |
| [crates/pallet-store](crates/pallet-store) | Downloads every build once and seals it |
| [crates/pallet-node](crates/pallet-node) | Runs the microVMs, takes snapshots and wakes them |
| [guest](guest) | What starts inside the VM: init, NixOS kernel, cloud-hypervisor patch |
| [dash](dash) | A small web page to start, watch and stop servers |

### Host with it

<img src="docs/assets/host.svg" width="100%" alt="A panel reads index.json, asks a node over HTTP, and the node starts a microVM from its image cache or the store.">

<p align="center"><sub>How a small hoster runs this: <a href="docs/hosting.md">docs/hosting.md</a></sub></p>

<details>
<summary>Install from source</summary>

You need Rust, KVM, `cloud-hypervisor`, `pasta` (package `passt`), `nft`, `mkfs.ext4`, `mkfs.erofs`, `mkcomposefs`, `steamcmd` and a [guest](guest).

```sh
cargo install --path crates/pallet
cargo install --path crates/pallet-store
export PALLET_CATALOG=$PWD
export PALLET_STORE_ROOT=/big/disk/store PALLET_WORK=/big/disk/work

pallet check          # finds mistakes in every manifest
pallet test valheim   # downloads, starts twice, deletes the download again
```

After a change to games or results, redraw the pictures and the status page:

```sh
pallet index
uv run --with fonttools docs/assets/make.py
python3 docs/assets/site.py
```

</details>

<sub>The tool is under the MIT license. The games belong to their makers, this repository holds descriptions and no game files. Some drafts were mapped from the community eggs of <a href="https://github.com/pelican-eggs">pelican-eggs</a>. The fonts in the pictures are Funnel and JetBrains Mono under the Open Font License.</sub>
