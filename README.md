<picture>
  <source media="(prefers-color-scheme: light)" srcset="docs/assets/hero-light.svg">
  <img src="docs/assets/hero-dark.svg" width="100%" alt="Pallet catalog. Describe a game server once, run it in a microVM everywhere.">
</picture>

<picture>
  <source media="(prefers-color-scheme: light)" srcset="docs/assets/belt-light.svg">
  <img src="docs/assets/belt-dark.svg" width="100%" alt="A link goes into pallet add, one readable file comes out, pallet test turns it into a verified game.">
</picture>

<p align="center">
<picture><source media="(prefers-color-scheme: light)" srcset="docs/assets/tile-add-light.svg"><img src="docs/assets/tile-add-dark.svg" width="49%" alt="Paste what you have. A link is enough for a first draft."></picture>
<picture><source media="(prefers-color-scheme: light)" srcset="docs/assets/tile-test-light.svg"><img src="docs/assets/tile-test-dark.svg" width="49%" alt="Tested by starting it twice in a real VM on the same world."></picture>
<picture><source media="(prefers-color-scheme: light)" srcset="docs/assets/tile-rootless-light.svg"><img src="docs/assets/tile-rootless-dark.svg" width="49%" alt="No root needed. Tests run as your normal user."></picture>
<picture><source media="(prefers-color-scheme: light)" srcset="docs/assets/tile-windows-light.svg"><img src="docs/assets/tile-windows-dark.svg" width="49%" alt="Windows servers too. Wine or Proton comes with the runtime."></picture>
<picture><source media="(prefers-color-scheme: light)" srcset="docs/assets/tile-config-light.svg"><img src="docs/assets/tile-config-dark.svg" width="49%" alt="Settings without code. Panels build the form from the options."></picture>
<picture><source media="(prefers-color-scheme: light)" srcset="docs/assets/tile-cache-light.svg"><img src="docs/assets/tile-cache-dark.svg" width="49%" alt="Made for small disks. Fetch on demand, share, drop the oldest."></picture>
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

<picture>
  <source media="(prefers-color-scheme: light)" srcset="docs/assets/anatomy-light.svg">
  <img src="docs/assets/anatomy-dark.svg" width="100%" alt="The parts of a game.toml: source, ports, options, launch, ready and stop.">
</picture>

<p align="center"><sub>The whole format is on one page: <a href="docs/format.md">docs/format.md</a></sub></p>

### On the shelf

<picture>
  <source media="(prefers-color-scheme: light)" srcset="docs/assets/bars-light.svg">
  <img src="docs/assets/bars-dark.svg" width="100%" alt="Start times of the verified games">
</picture>

<picture>
  <source media="(prefers-color-scheme: light)" srcset="docs/assets/wall-light.svg">
  <img src="docs/assets/wall-dark.svg" width="100%" alt="Every game in the catalog with its state">
</picture>

<p align="center"><sub>Drawn from <a href="index.json">index.json</a>. A game is verified when it started, stopped and started again on the same data in a VM, with exactly this manifest.</sub></p>

### Host with it

<picture>
  <source media="(prefers-color-scheme: light)" srcset="docs/assets/host-light.svg">
  <img src="docs/assets/host-dark.svg" width="100%" alt="A panel reads index.json, asks a node over HTTP, and the node starts a microVM from its image cache or the store.">
</picture>

<p align="center"><sub>How a small hoster runs this: <a href="docs/hosting.md">docs/hosting.md</a></sub></p>

<details>
<summary>Install from source</summary>

You need Rust, KVM, `cloud-hypervisor`, `pasta` (package `passt`), `nft`, `mkfs.ext4`, and `pallet-store` with a guest image from the other Pallet repositories.

```sh
cargo install --path .
export PALLET_CATALOG=$PWD
export PALLET_STORE_ROOT=/big/disk/store PALLET_WORK=/big/disk/work

pallet check          # finds mistakes in every manifest
pallet test valheim   # downloads, starts twice, deletes the download again
```

After a change to games or results, redraw the pictures:

```sh
pallet index && uv run --with fonttools docs/assets/make.py
```

</details>

<sub>The tool is under the MIT license. The games belong to their makers, this repository holds descriptions and no game files. The fonts in the pictures are Funnel and JetBrains Mono under the Open Font License.</sub>
