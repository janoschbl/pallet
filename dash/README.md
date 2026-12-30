# Dashboard

A web page to pick a game, watch it start, read its log and type into its console. One Python file, no dependencies. It runs real VMs through `pallet-store` and `pallet-node`.

```sh
sudo ./pallet-dash.py --bind 127.0.0.1:8095
```

It has no login. Keep it on a local address or behind something that has one.

| Variable | Meaning |
|---|---|
| `PALLET_CATALOG_DIR` | Output of `pallet export` |
| `PALLET_DASH_GUEST` | The guest JSON |
| `PALLET_TERMS_BY` | Name that accepts the terms of games that have some |
| `PALLET_DASH_IDLE_STOP` | Seconds until an unused server stops, 0 for never |

`games.json` lists games with memory and extra settings. Verified games of the catalog appear by themselves.
