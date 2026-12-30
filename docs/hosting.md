# Hosting with a small budget

<picture>
  <source media="(prefers-color-scheme: light)" srcset="assets/host-light.svg">
  <img src="assets/host-dark.svg" width="100%" alt="A panel reads index.json, asks a node over HTTP, and the node starts a microVM from its image cache or the store.">
</picture>

This page is a design for one to a few nodes and an existing shop or panel. The catalog, the store and the VM side exist. The parts marked as open do not.

## Who does what

| Part | Job |
|---|---|
| Catalog | Says what can be sold and which settings exist. A git repository, no server |
| Panel | Accounts, payment, the settings form. Reads `index.json`, never a game file |
| Store | Downloads each build once and seals it |
| Node | Keeps images in a cache, runs VMs, forwards ports, owns the data disks |

## What to sell

Offer the games with `status = "verified"` and nothing else. `size.memory` is the smallest plan that makes sense. Games with `needs` can be sold when the customer supplies the token in a `required` option. Show `terms` as a checkbox and keep the name and time.

Not every game allows commercial hosting. Some makers only permit approved partners. The catalog cannot check that for you, so read the server license of a game before you put it in a shop.

## Disk

The images of a full catalog are several hundred GB. A node does not need them at once.

1. Give the cache a budget, for example 100 GB.
2. On an order, fetch the image if it is missing. Tell the customer that the first start takes longer.
3. Over budget, delete the image that was used last the longest time ago. Never delete one that a server still references.
4. Keep the few games you sell most.

All servers of one game share a single read-only image. Ten Valheim servers need one image and ten data disks.

Files are shared between images. While a build runs, delete nothing: the build may reuse a file you are removing. `pallet test` uses a lock for this, and a node has to do the same.

## Address and ports

One public IPv4 address is enough. Give every server a block of ports, for example ten, and forward the block to its VM. In an entry written by `pallet export`, `allocation_index` says which place in the block a port has. Two cases need care:

- `offset` ports have to stay next to the game port, so forward the block in one piece.
- `fixed` ports work once per address. Sell such a game once per node, or add an address.

## Updates

`pallet update` pins new versions of downloads. For Steam games the store sees new builds. Update in this order: fetch the new image, start one test server, then restart customers in a quiet hour. Keep the old image until everyone has moved, so that going back is a restart.

## Backups

Only the data disk is worth a backup. Stop or freeze the server, copy the disk, continue. The image can always be fetched again, as long as the maker still offers that build.

## Between panel and node

A driver in a panel needs six calls:

| Call | Meaning |
|---|---|
| `create(game, options, size)` | Reserve ports and a data disk |
| `start`, `stop` | `start` fetches the image when it is missing |
| `status` | State, ports, memory, last console lines |
| `console` | Read and type |
| `change(options, size)` | Applied on the next start |
| `delete` | Remove the data disk, after a grace period |

## Open

- The node has a command line and no HTTP interface yet.
- The cache with a budget is a rule here, and not yet code in the node.
- There is no protection against network attacks. A provider with filtering in front is the usual answer for a small host.
