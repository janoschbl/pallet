# The Pallet game format, version 1

A game is one file, `games/<key>/game.toml`. The key uses lower case letters, digits and dashes. Unknown fields are errors, so `pallet check` finds typing mistakes.

A complete example:

```toml
pallet = 1
name = "Valheim"
store_app = 892970
runtime = "steamrt-debian"
source = { steam = 896660, branches = ["public", "public-test"] }
ports = { game = "udp", query = { proto = "udp", offset = 1 } }

[options]
server_name = { default = "My Valheim server", max = 64 }
world_name = { default = "world", word = true }

[launch]
run = ["./valheim_server.x86_64", "-name", "${server_name}", "-port", "${port.game}", "-world", "${world_name}", "-password", "${secret.player}", "-savedir", "${root}/data"]
env = { SteamAppId = "892970" }

[ready]
timeout = 400

[stop]
signal = "INT"

[size]
memory = 4096
```

## What a program must do with it

1. Download `source` and seal it into a read-only image, after the `image` steps.
2. Start a VM with that image, the `runtime`, and a writable data disk on top.
3. Hand over a value for every port and option, in the variables listed under [names](#names).
4. Write the `file` rules, run the `prepare` steps that are not done yet, then run `launch`.
5. Report the server as ready when the `ready` rule is true.
6. On stop, use the `stop` rule and wait for the program to end.

`pallet script <key>` prints steps 4 to 6 as one Bash script. A platform that can run Bash needs no other code for them.

## Top level

| Field | Meaning |
|---|---|
| `pallet` | Format version, `1` |
| `name` | Name for people |
| `runtime` | An id from `runtimes/runtimes.toml` |
| `store_app` | Steam app of the game, for links. The server's app goes into `source` |
| `site`, `notes` | Link and a remark |
| `needs` | What you have to supply yourself: `steam-account`, `token` or `client-files` |
| `draft` | `true` when `pallet add` guessed the file and nobody confirmed it |
| `terms` | `{ url, label }`. The server does not start until someone accepted them |

With `needs = "steam-account"`, Pallet never asks for a login. Install the server with your own Steam client and set `PALLET_STEAM_LIBRARY` to that library folder. The build copies the files from there.

## source

Use one of these.

| Source | Example |
|---|---|
| Steam | `{ steam = 896660, branches = ["public", "beta"] }`. The first branch is the default, without a list it is `public`. Add `windows = true` for the Windows files |
| GitHub release | `{ github = "veloren/veloren", asset = "linux.*x86_64" }`. `asset` is a regular expression |
| Download | `{ url = "https://example.com/server-{version}.tar.gz", version = "1.2", sha256 = "..." }` |
| Minecraft | `{ minecraft = "paper-1.21.11" }`, any type and version that mcjars.app knows |

A download may also have `into` (folder in the image), `archive` (`tar_gz`, `tar_xz`, `zip`, `file`) and `latest = { url, find }`. With `latest`, `pallet update` reads the page, takes the first group of the regular expression `find` as the new version, and writes the version and its checksum into the file.

## ports

`game = "udp"`, or a table. The first port is the main one.

| Field | Meaning |
|---|---|
| `proto` | `udp`, `tcp` or `both` |
| `offset` | Always this many above the `game` port, for games that compute it |
| `fixed` | The game works on this port only |
| `private` | Used inside the VM and never forwarded, such as RCON |

## options

What a customer may change. The type comes from `default`: a number, a switch (`true`/`false`) or text.

| Field | Meaning |
|---|---|
| `min`, `max` | Limits of a number. For text, `max` is the length |
| `choices` | The allowed values |
| `word` | Letters, digits, dot, dash and underscore only |
| `required` | There is no default that works |
| `secret` | Do not show the value |
| `label` | Name for people |

The start script checks every value again and does not start with a bad one.

## launch

| Field | Meaning |
|---|---|
| `run` | Program and arguments as a list. A `.exe` runs under the runtime's Wine or Proton |
| `dir` | Folder to start in |
| `env` | Extra variables |
| `lib` | Folders for `LD_LIBRARY_PATH` |
| `display` | `true` gives the program a virtual screen |
| `log` | A log file to copy to the console. With a `*` in the name, the new file of this start |
| `tty` | `true` for servers that refuse to run without a terminal |

## file

A list of `[[file]]` blocks with a `path` and one or more of these:

| Field | Meaning |
|---|---|
| `create` | Content for a file that does not exist yet. A value the customer can change goes into `set` as well |
| `write` | Content for every start |
| `copy` | Start from a file the game ships |
| `link` | Make the path a link to this target |
| `set` | Keys to set on every start. The rest of the file stays as it is |
| `section`, `style` | Where the keys are, and how they look: `key=value`, `key: value`, `key value`, `json` or `inline` (`Key=value` pairs in one line, `Settings=(A=1,B=2)`) |

## Other steps

- **`[[extra]]`** adds one more pinned archive next to the source, before the image steps: `url`, `sha256`, `archive` (`tar_gz`, `tar_xz`, `zip`, or `file` for a single file) and `into`, a folder (or file name) the game does not have yet.
- **`[[image]]`** changes the download before it is sealed: `copy`, `move`, `chmod`, `mkdir`, `remove`, `write`.
- **`[[prepare]]`** is a command for the first start. It has `run`, `creates` (skip once this file exists) and `timeout`.
- **`[read]`** takes a value out of a shipped file: `build = { file = "version.txt", find = "([0-9]+)" }`, then `${read.build}`.

## ready

Without this table, a server is ready when its first port is open. Otherwise use `port` (another port), `query` (a Steam query on this port gets an answer) or `log` (a console line matches). `timeout` is in seconds.

## stop

Use one of `console` (a line for the server console), `signal` (`INT` or `TERM`), `rcon` (a command) or `tcp` (lines for a local port). `save` is sent first, in the same way. After `timeout` seconds the server is killed.

## size

`memory` in MB, `cpus`, `disk` in GB for the data disk. `snapshot = true` says that a memory snapshot of a running server may start new ones. Set it only after a test.

## Names

| In a manifest | Value | Variable for the start script |
|---|---|---|
| `${port.game}` | The main port | `SERVER_PORT` |
| `${port.query}` | Any other port | `QUERY_PORT` |
| `${server_name}` | An option | `SERVER_NAME` |
| `${secret.admin}` | A password made for this server | `RUNTIME_CONTROL_SECRET` |
| `${secret.player}` | A join password made for this server | `RUNTIME_PLAYER_SECRET` |
| `${root}` | Folder with the game | |
| `${heap}` | Memory in MB that a Java program may use | |

## index.json

`pallet index` writes all of this into one file for shops and panels. Every game has its ports, options, sizes, terms and test result. `status` is one of these:

| Status | Meaning |
|---|---|
| `verified` | Started, stopped, and started again on the same data, with exactly this manifest |
| `stale` | Was verified, then the manifest changed |
| `failed` | The last test failed. `result.reason` says why |
| `untested` | A person wrote it, no test yet |
| `draft` | `pallet add` wrote it, no test yet |
