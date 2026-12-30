#!/usr/bin/env python3
"""Pallet dashboard: pick a game, start/stop it in a microVM, watch boot and
server log live (SSE) and type into the server console.

Stdlib only. Binds to 127.0.0.1 by default; reach it through an SSH tunnel.
Every VM the dashboard starts holds the shared test lock while it runs, so it
never competes with bench runs for the little RAM the test server has.
"""

import argparse
import fcntl
import json
import os
import re
import shutil
import socket
import struct
import subprocess
import threading
import time
import urllib.request
from http import HTTPStatus
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

HERE = Path(__file__).resolve().parent
NODE_ROOT = Path(os.environ.get("PALLET_NODE_ROOT", "/var/lib/pallet/node"))
STORE_URL = os.environ.get("PALLET_STORE_URL", "http://127.0.0.1:8090")
STORE_ROOT = Path(os.environ.get("PALLET_STORE_ROOT", "/var/lib/pallet/store"))
STORE_IMAGES = STORE_ROOT / "images"
CATALOG = Path(os.environ.get("PALLET_CATALOG_DIR", "/var/lib/pallet/catalog"))


def sealed(artifact):
    """Whether an artifact can boot without a download: its erofs image, or its
    composefs metadata image and every pack it needs. Packs get deleted to free
    space while manifests and metadata stay, so all of them are checked."""
    if not artifact:
        return False
    if (STORE_IMAGES / f"{artifact}.erofs").exists():
        return True
    try:
        cfs = json.loads((STORE_ROOT / "manifests" / f"{artifact}.json").read_text()).get("cfs")
    except (OSError, ValueError):
        return False
    return bool(cfs) and (STORE_ROOT / "metas" / f"{cfs['meta']}.cfs").exists() and packs_present(cfs["packs"])


def packs_present(packs):
    return all(any((root / "packs" / f"{p}.erofs").exists() for root in (STORE_ROOT, NODE_ROOT)) for p in packs)


GUEST = os.environ.get("PALLET_DASH_GUEST", "/etc/pallet/guest.json")
LOCK = os.environ.get("PALLET_TEST_LOCK", "/var/lib/pallet/test.lock")
PUBLIC_HOST = os.environ.get("PALLET_DASH_HOST", "")
IDLE_STOP = int(os.environ.get("PALLET_DASH_IDLE_STOP", "3600"))
ENV = dict(os.environ, PATH=":".join([os.environ.get("PATH", ""), "/root/.nix-profile/bin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"]),
           HOME=os.environ.get("HOME", "/root"))
HISTORY = NODE_ROOT / "dash-history.json"
hist_mu = threading.Lock()
# Permanent services that hold the little RAM of the test server: "unit=game,unit=game".
# The dashboard pauses them while it boots another game and starts them again afterwards.
YIELD = dict(kv.split("=", 1) for kv in os.environ.get("PALLET_DASH_YIELD", "").split(",") if "=" in kv)
MIN_FREE_MB = int(os.environ.get("PALLET_DASH_MIN_FREE_MB", "2500"))
# Name of the operator who accepts the terms of games that have some.
TERMS = ["--accept-terms", os.environ["PALLET_TERMS_BY"]] if os.environ.get("PALLET_TERMS_BY") else []
ANSI = re.compile(r"\x1b\[[0-9;]*m")

# Console lines that mark the boot milestones.
MARKS = [
    ("init", "[Pallet] agent start"),
    ("init", "PALLET: agent start"),
    ("launch", "[Pallet] launching"),
    ("launch", "PALLET: launching"),
    ("ready", "SteamCMD runtime: gameplay listener ready"),
    ("ready", "Full Startup:"),
    ("exited", "[Pallet] dispatcher exited"),
    ("exited", "PALLET: dispatcher exited"),
]


def history():
    try:
        return json.loads(HISTORY.read_text())
    except (OSError, ValueError):
        return {}


def record_run(game, marks):
    """Remember boot timings per game so the dashboard can show last and best."""
    with hist_mu:
        h = history()
        h.setdefault(game, []).append({"at": int(time.time()), **{k: v for k, v in marks.items() if k in ("vm", "init", "launch", "ready")}})
        h[game] = h[game][-20:]
        try:
            HISTORY.parent.mkdir(parents=True, exist_ok=True)
            HISTORY.write_text(json.dumps(h))
        except OSError:
            pass


def store(path):
    with urllib.request.urlopen(STORE_URL + path, timeout=10) as r:
        return json.load(r)


def unit_stats(name):
    """Cgroup counters of the VM's systemd unit: RAM, CPU time, uptime."""
    r = subprocess.run(["systemctl", "show", f"pallet-vm-{name}", "-p", "MemoryCurrent", "-p", "CPUUsageNSec",
                        "-p", "ActiveEnterTimestampMonotonic", "-p", "ActiveState"], capture_output=True, text=True)
    kv = dict(l.split("=", 1) for l in r.stdout.splitlines() if "=" in l)

    def num(k):
        v = kv.get(k, "")
        return int(v) if v.isdigit() else None
    up = None
    since = num("ActiveEnterTimestampMonotonic")
    if since and kv.get("ActiveState") == "active":
        up = round(time.clock_gettime(time.CLOCK_MONOTONIC) - since / 1e6, 1)
    return {"active": kv.get("ActiveState") == "active", "mem": num("MemoryCurrent"), "cpu_ns": num("CPUUsageNSec"),
            "uptime": up, "t": time.time()}


def unit_active(unit):
    return subprocess.run(["systemctl", "is-active", "--quiet", unit]).returncode == 0


def instance(name):
    p = NODE_ROOT / "instances" / name / "instance.json"
    return json.loads(p.read_text()) if p.exists() else None


def has_template(game):
    """A snapshot maps the packs it was taken with. Without them it cannot be
    restored, and the game has to boot normally."""
    d = NODE_ROOT / "templates" / game
    try:
        inst = json.loads((d / "instance.json").read_text())
    except (OSError, ValueError):
        return False
    return (d / "snap" / "state.json").exists() and packs_present(inst.get("packs", []))


def catalog_profiles():
    """Games of the open catalog that passed `pallet test`, as `pallet export`
    left them in CATALOG: index.json plus one start script per game."""
    try:
        games = json.loads((CATALOG / "index.json").read_text())["games"]
    except (OSError, ValueError):
        return {}
    out = {}
    for g in games:
        script = CATALOG / "scripts" / f"{g['key']}.sh"
        if g["status"] != "verified" or not script.exists():
            continue
        out[g["key"]] = {"status": "working", "mem": g["size"]["memory"], "note": g.get("notes") or "", "script": str(script),
                         "name": g["name"], "env": [f"{p['env']}={p['fixed']}" for p in g["ports"] if p.get("fixed")]}
    return out


def a2s_addr(inst):
    """Steam query endpoint of an instance: QUERY_PORT, else the game port."""
    ports = {p.get("env"): p["port"] for p in inst.get("ports", [])}
    return (f"10.20.{inst['index']}.2", ports.get("QUERY_PORT") or ports.get("SERVER_PORT") or inst["ports"][0]["port"])


def a2s_info(addr, timeout):
    """True if the game answers an A2S_INFO query (answering a challenge if asked)."""
    req = b"\xff\xff\xff\xffTSource Engine Query\x00"
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as s:
        s.settimeout(timeout)
        try:
            s.sendto(req, addr)
            data = s.recv(1400)
            if data[4:5] == b"A":  # challenge
                s.sendto(req + data[5:9], addr)
                data = s.recv(1400)
            return data[4:5] == b"I"
        except OSError:
            return False


def udp_bound(addr, timeout=0.4):
    """True if something listens on the UDP port: a closed port answers the second
    datagram with ICMP port unreachable (ConnectionRefusedError), an open one stays silent
    or replies. For games with no query protocol (Return to Moria, Wreckfest 2)."""
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as s:
        s.settimeout(timeout)
        try:
            s.connect(addr)
            s.send(b"\0")
            time.sleep(0.1)
            s.send(b"\0")
            s.recv(100)
        except socket.timeout:
            return True
        except OSError:
            return False
        return True


class Rcon:
    """Source RCON client. Clones restored from a template have no console pty,
    so the dashboard talks to their game over RCON instead."""

    def __init__(self, name):
        inst = instance(name) or {}
        port = next((p["port"] for p in inst.get("ports", []) if p.get("env") == "RCON_PORT"), None)
        if port is None:
            raise ValueError("this server has no RCON port")
        self.addr = (f"10.20.{inst['index']}.2", port)
        self.pw = json.loads((NODE_ROOT / "instances" / name / "secrets.json").read_text())["control"]
        self.sock, self.mu = None, threading.Lock()

    def _pkt(self, i, t, body):
        b = body.encode() + b"\0\0"
        return struct.pack("<iii", len(b) + 8, i, t) + b

    def _recv(self):
        def exact(n):
            d = b""
            while len(d) < n:
                c = self.sock.recv(n - len(d))
                if not c:
                    raise EOFError("RCON closed")
                d += c
            return d
        n = struct.unpack("<i", exact(4))[0]
        d = exact(n)
        i, t = struct.unpack("<ii", d[:8])
        return i, t, d[8:-2].decode("utf-8", "replace")

    def login(self, timeout):
        s = socket.create_connection(self.addr, timeout=0.3)
        s.settimeout(timeout)
        self.sock = s
        s.sendall(self._pkt(1, 3, self.pw))
        while True:
            i, t, _ = self._recv()
            if t == 2:
                if i != 1:
                    raise ValueError("RCON password rejected")
                return

    def command(self, line):
        with self.mu:
            if self.sock is None:
                self.login(15)
            try:
                # ARK sends stray replies ("Keep Alive"); skip anything not answering this id.
                self.seq = getattr(self, "seq", 1) + 1
                self.sock.sendall(self._pkt(self.seq, 2, line))
                while True:
                    i, _, body = self._recv()
                    if i == self.seq:
                        return body
            except (OSError, EOFError):
                self.sock = None
                raise ValueError("RCON connection lost, try again")


class Session:
    """One instance as seen by the dashboard: an event log that SSE clients
    replay and follow, plus (for VMs we started) the runner thread."""

    def __init__(self, name, game, owned):
        self.name, self.game, self.owned = name, game, owned
        self.events = []
        self.cond = threading.Condition()
        self.t0 = time.time()
        self.marks = {}
        self.state = "idle"
        self.stop_requested = False
        self.lock_fd = None
        self.last_input = time.time()
        self.tailer = None
        self.yielded = []
        self.rcon = None  # set for clones of a template (no console pty)
        self.restored = False

    def emit(self, kind, **data):
        with self.cond:
            data.update(kind=kind, seq=len(self.events), t=round(time.time() - self.t0, 2))
            self.events.append(data)
            if len(self.events) > 20000:
                # Keep sequence numbers stable: drop text of old log lines only.
                for e in self.events[: len(self.events) - 20000]:
                    e.pop("text", None)
            self.cond.notify_all()

    def log(self, text, src="vm"):
        self.emit("log", text=text, src=src)

    def mark(self, name, t=None):
        if name in self.marks:
            return
        self.marks[name] = round(t if t is not None else time.time() - self.t0, 2)
        self.emit("mark", name=name, at=self.marks[name])
        if name == "ready" and self.owned:
            launch = self.marks.get("launch")
            if launch is not None and self.restored:
                self.log(f"Server started: restored in {launch:.1f}s, RCON login after {self.marks['ready']:.1f}s"
                         " (ARK answers RCON ~11 s late even from a hot template)", "dash")
            elif launch is not None:
                self.log(f"Server started: Pallet boot {launch:.1f}s, game startup {self.marks['ready'] - launch:.1f}s", "dash")

    def set_state(self, state, detail=""):
        self.state = state
        self.emit("state", state=state, detail=detail)

    def summary(self):
        return {"name": self.name, "game": self.game, "owned": self.owned, "state": self.state,
                "marks": self.marks, "started": self.t0, "now": time.time()}

    # --- log follower -------------------------------------------------------

    def follow_console(self, from_start=True):
        if self.tailer and self.tailer.is_alive():
            return
        self.tailer = threading.Thread(target=self._follow, args=(from_start,), daemon=True)
        self.tailer.start()

    def _follow(self, from_start):
        path = NODE_ROOT / "instances" / self.name / "console.log"
        f, ino, buf = None, None, b""
        while True:
            if f is None:
                try:
                    f = open(path, "rb")
                    ino = os.fstat(f.fileno()).st_ino
                    if not from_start:
                        f.seek(0, os.SEEK_END)
                except FileNotFoundError:
                    time.sleep(0.3)
                    continue
            chunk = f.read(65536)
            if chunk:
                buf += chunk
                *lines, buf = buf.split(b"\n")
                for raw in lines:
                    line = raw.decode("utf-8", "replace").rstrip("\r")
                    self.log(line)
                    for name, needle in MARKS:
                        if needle in line:
                            self.mark(name)
                continue
            try:
                if os.stat(path).st_ino != ino:  # VM restarted, new console file
                    f.close()
                    f, buf, from_start = None, b"", True
                    continue
            except FileNotFoundError:
                pass
            if self.owned and self.state in ("stopped", "failed"):
                return
            time.sleep(0.2)

    # --- lifecycle of a VM we start ----------------------------------------

    def run(self, opts):
        try:
            self.set_state("waiting", "waiting for the test server (another test VM is running)")
            self.lock_fd = open(LOCK, "w")
            waited = False
            while True:
                try:
                    fcntl.flock(self.lock_fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
                    break
                except BlockingIOError:
                    if not waited:
                        self.log("test server busy, waiting for the lock ...", "dash")
                        waited = True
                    if self.stop_requested:
                        return self.set_state("stopped", "cancelled")
                    time.sleep(2)
            self.t0 = time.time()
            self.emit("reset", t0=self.t0)
            if has_template(self.game):
                if not self._spawn(opts):
                    return
                self._watch()
                return self._shutdown()
            info = store(f"/api/v1/games/{self.game}/public/builds")["data"]
            latest = info.get("latest")
            if not sealed(latest):
                free = shutil.disk_usage(STORE_IMAGES).free // 2**20
                if free < MIN_FREE_MB:
                    self.log(f"only {free} MB free on the store disk, a download needs at least {MIN_FREE_MB} MB", "dash")
                    return self.set_state("failed", "not enough disk to download this game")
                self.set_state("building", "Pallet Store: download and seal")
                if not self._stream(["pallet-store", "build", self.game, "--drop-staging", *TERMS], "build"):
                    return self.set_state("failed", "build failed")
                self.mark("built")
            if not self._runtime(opts):
                return self.set_state("failed", "runtime download failed")
            if self.stop_requested:
                return self.set_state("stopped", "cancelled")
            for unit, game in YIELD.items():
                if game != self.game and unit_active(unit):
                    self.log(f"pausing {game} to free RAM, it comes back when this VM stops", "dash")
                    subprocess.run(["systemctl", "stop", unit], env=ENV, capture_output=True)
                    self.yielded.append(unit)
            self.set_state("booting", "starting microVM")
            cmd = ["pallet-node", "--guest", GUEST, "up", self.name, "--game", self.game,
                   "--mem", str(opts.get("mem", 2048)), *TERMS]
            if opts.get("runtime"):
                cmd += ["--runtime", opts["runtime"]]
            for kv in opts.get("env", []):
                cmd += ["--env", kv]
            env = dict(ENV, PALLET_DISPATCHER=opts["script"]) if opts.get("script") else ENV
            r = subprocess.run(cmd, env=env, capture_output=True, text=True)
            if r.returncode != 0:
                self.log(r.stderr.strip(), "dash")
                return self.set_state("failed", "pallet-node up failed")
            self.follow_console(from_start=True)  # only now: before `up`, console.log is still the last run's
            self.mark("vm")
            inst = instance(self.name) or {}
            ports = ", ".join(f"{p['port']}/{p['proto']}" for p in inst.get("ports", []))
            self.log(f"VM up, ports {ports}", "dash")
            self.set_state("running", ports)
            self._watch()
            self._shutdown()
        except Exception as e:  # keep the dashboard alive, show the error
            self.log(f"error: {e}", "dash")
            self.set_state("failed", str(e))
        finally:
            for unit in self.yielded:
                subprocess.run(["systemctl", "start", "--no-block", unit], env=ENV, capture_output=True)
            self.yielded = []
            if self.lock_fd:
                self.lock_fd.close()
                self.lock_fd = None

    def _runtime(self, opts):
        """Fetch the userland the game runs on when it is not in the store."""
        latest = store(f"/api/v1/games/{self.game}/public/builds")["data"].get("latest")
        rt = opts.get("runtime") or (store(f"/api/v1/artifacts/{latest}")["data"].get("runtime") if latest else None)
        if not rt or sealed(store(f"/api/v1/runtimes/{rt}/builds")["data"].get("latest")):
            return True
        self.set_state("building", f"Pallet Store: runtime {rt}")
        return self._stream(["pallet-store", "build-runtime", rt], "build")

    def _watch(self):
        unit = f"pallet-vm-{self.name}"
        while unit_active(unit):
            if self.stop_requested:
                break
            if IDLE_STOP and time.time() - self.last_input > IDLE_STOP:
                self.log(f"no console input for {IDLE_STOP // 60} min, stopping to free the test server", "dash")
                break
            time.sleep(1)

    def _spawn(self, opts):
        """Restore the game's template snapshot instead of booting it. Marks:
        vm = pager ready and cloud-hypervisor starting, init/launch = guest
        port open again, ready = the game answers an RCON login."""
        tpl = json.loads((NODE_ROOT / "templates" / self.game / "instance.json").read_text())
        avail = int(next(l.split()[1] for l in open("/proc/meminfo") if l.startswith("MemAvailable"))) // 1024
        need = tpl["mem"] * 3 // 4 + 2048
        if avail < need:
            self.log(f"only {avail} MB RAM available, a {self.game} clone needs about {need} MB; close some programs", "dash")
            self.set_state("failed", "not enough free RAM")
            return False
        if instance(self.name):
            subprocess.run(["pallet-node", "rm", self.name], env=ENV, capture_output=True)
        self.set_state("booting", "restoring template snapshot")
        self.follow_console(from_start=True)
        at = time.time() - self.t0
        env = dict(ENV, PALLET_SPAWN_PROBE_S="0") if opts.get("ready") in ("a2s", "udp") else ENV
        r = subprocess.run(["pallet-node", "spawn", self.name, "--game", self.game], env=env, capture_output=True, text=True)
        if r.returncode != 0:
            self.log(r.stderr.strip(), "dash")
            self.set_state("failed", "pallet-node spawn failed")
            return False
        out = json.loads(r.stdout)
        self.restored = True
        how = "template RAM is hot (mmap)" if out["restore_mode"] == "mmap" else "pager fills RAM from the SATA pack while the game runs"
        self.log(f"restored from template snapshot, no boot: {how}", "dash")
        self.mark("vm", at + out["prepare_s"])
        if out.get("ready_s") is not None:
            self.mark("init", at + out["ready_s"])
            self.mark("launch", at + out["ready_s"])
        inst = instance(self.name) or {}
        ports = ", ".join(f"{p['port']}/{p['proto']}" for p in inst.get("ports", []))
        self.set_state("running", ports)
        if opts.get("ready") == "udp":
            # No Steam query and no RCON: ready = the game's UDP port is bound in the restored guest.
            want = opts.get("ready_port")
            port = next((p["port"] for p in inst["ports"] if want and p.get("env") == want), inst["ports"][0]["port"])
            addr = (f"10.20.{inst['index']}.2", port)
            self.log(f"guest running at 10.20.{inst.get('index')}.2, ports {ports}; waiting for UDP {addr[1]} to be bound", "dash")
            while time.time() - self.t0 < 180 and not self.stop_requested:
                if udp_bound(addr):
                    self.mark("ready")
                    self.log("UDP port bound; no RCON, console is read-only", "dash")
                    break
                time.sleep(0.05)
            return True
        if opts.get("ready") == "a2s" or not any(p.get("env") == "RCON_PORT" for p in inst.get("ports", [])):
            # No usable RCON (Arma Reforger, 7 Days to Die, ARK SotF): ready = the game answers a Steam query.
            addr = a2s_addr(inst)
            self.log(f"guest running at 10.20.{inst.get('index')}.2, ports {ports}; waiting for the game to answer A2S on {addr[1]}", "dash")
            while time.time() - self.t0 < 180 and not self.stop_requested:
                if a2s_info(addr, 0.3):
                    self.mark("ready")
                    self.log("A2S query answered; no RCON, console is read-only", "dash")
                    break
            return True
        self.log(f"guest running at 10.20.{inst.get('index')}.2, ports {ports}; waiting for the game to answer RCON", "dash")
        rc = Rcon(self.name)
        while time.time() - self.t0 < 180 and not self.stop_requested:
            try:
                rc.login(60)
                self.mark("ready")
                self.log("RCON login OK, console commands go over RCON", "dash")
                self.rcon = rc
                break
            except (OSError, EOFError):
                rc.sock = None
                time.sleep(0.05)
        return True

    def _stream(self, cmd, src):
        p = subprocess.Popen(cmd, env=ENV, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, errors="replace")
        for line in p.stdout:
            self.log(line.rstrip("\n"), src)
            if self.stop_requested:
                p.terminate()
        return p.wait() == 0

    def _shutdown(self):
        unit = f"pallet-vm-{self.name}"
        if self.rcon or has_template(self.game):
            # A throwaway clone of the template: nothing to save, drop it.
            self.set_state("stopping", "removing the clone")
            subprocess.run(["pallet-node", "down", self.name], env=ENV, capture_output=True)
            subprocess.run(["pallet-node", "rm", self.name], env=ENV, capture_output=True)
            if "ready" in self.marks:
                record_run(self.game, self.marks)
            self.mark("stopped")
            return self.set_state("stopped", "")
        if unit_active(unit):
            self.set_state("stopping", "asking the game to stop")
            subprocess.run(["pallet-node", "send", self.name, "__steamcmd_stop__"], env=ENV, capture_output=True)
            deadline = time.time() + 45
            while time.time() < deadline and unit_active(unit) and "exited" not in self.marks:
                time.sleep(0.5)
        subprocess.run(["pallet-node", "down", self.name], env=ENV, capture_output=True)
        if "ready" in self.marks:
            record_run(self.game, self.marks)
        self.mark("stopped")
        self.set_state("stopped", "")


class Dash:
    def __init__(self):
        self.sessions = {}
        self.mu = threading.Lock()
        self.profiles = json.loads((HERE / "games.json").read_text())
        for key, prof in catalog_profiles().items():
            self.profiles[key] = {"bench": self.profiles.get(key, {}).get("bench"), **prof}
        self.covers = json.loads((HERE / "covers.json").read_text())

    def catalog(self):
        h = history()
        games = []
        for g in store("/api/v1/games")["data"]:
            prof = self.profiles.get(g["key"], {})
            if prof.get("status") != "working":
                continue
            latest = g.get("latest_artifact")
            games.append({"key": g["key"], "name": prof.get("name") or re.sub(r"\s*(Linux\s*)?Dedicated Server.*$|\s*Server$", "", g["name"]) or g["name"],
                          "runtime": g["runtime"], "source": g["source"], "status": "working", "note": prof.get("note", ""),
                          "cover": self.covers.get(g["key"]), "bench": prof.get("bench"),
                          "runs": [r["ready"] for r in h.get(g["key"], []) if "ready" in r],
                          "cached": sealed(latest)})
        games.sort(key=lambda g: g["name"].lower())
        return games

    def instances(self):
        out = []
        d = NODE_ROOT / "instances"
        for p in sorted(d.glob("*/instance.json")) if d.exists() else []:
            i = json.loads(p.read_text())
            running = unit_active(f"pallet-vm-{i['name']}")
            s = self.sessions.get(i["name"])
            out.append({"name": i["name"], "game": i["game"], "running": running, "mem": i.get("mem"),
                        "ports": [f"{x['port']}/{x['proto']}" for x in i.get("ports", [])],
                        "owned": bool(s and s.owned), "state": s.state if s else ("running" if running else "stopped")})
        return out

    def session(self, name):
        with self.mu:
            s = self.sessions.get(name)
            if s is None:
                inst = instance(name)
                if inst is None:
                    return None
                # Attached, not started here: replayed log lines carry no timing.
                s = Session(name, inst["game"], owned=False)
                s.state = "running" if unit_active(f"pallet-vm-{name}") else "stopped"
                self.sessions[name] = s
                s.follow_console(from_start=True)
            return s

    def start(self, game):
        name = f"dash-{game}"[:40]
        with self.mu:
            s = self.sessions.get(name)
            if s and s.owned and s.state in ("waiting", "building", "booting", "running", "stopping"):
                return s
            for i in self.instances():
                if i["game"] == game and i["running"] and i["name"] != name:
                    raise ValueError(f"{game} already runs as '{i['name']}' (started outside the dashboard)")
            busy = [x for x in self.sessions.values() if x.owned and x.state in ("waiting", "building", "booting", "running", "stopping")]
            if busy:
                raise ValueError(f"{busy[0].game} is still running; stop it first (the test server fits one game VM)")
            s = Session(name, game, owned=True)
            self.sessions[name] = s
        threading.Thread(target=s.run, args=(self.profiles.get(game, {}),), daemon=True).start()
        return s

    def kill(self, name):
        """Force stop: SIGKILL the VM process, no graceful game shutdown."""
        if not instance(name):
            raise ValueError("no such server")
        s = self.sessions.get(name)
        if s:
            s.stop_requested = True
        unit = f"pallet-vm-{name}"
        if unit_active(unit):
            subprocess.run(["systemctl", "kill", "-s", "KILL", unit], env=ENV, capture_output=True)
            for _ in range(50):
                if not unit_active(unit):
                    break
                time.sleep(0.1)
        subprocess.run(["pallet-node", "down", name], env=ENV, capture_output=True, timeout=60)
        if s:
            s.log("force stopped", "dash")
            s.set_state("stopped", "")
        return {"name": name, "state": "stopped"}

    def delete(self, name):
        """Stop the VM if needed and remove the instance including its data disk."""
        self.kill(name)
        r = subprocess.run(["pallet-node", "rm", name], env=ENV, capture_output=True, text=True, timeout=120)
        if r.returncode != 0:
            raise ValueError(r.stderr.strip().splitlines()[-1] if r.stderr.strip() else "delete failed")
        with self.mu:
            self.sessions.pop(name, None)
        return {"name": name, "deleted": True}

    def stop(self, name):
        s = self.sessions.get(name)
        if not s or not s.owned:
            raise ValueError("only VMs started from the dashboard can be stopped here")
        s.stop_requested = True
        return s


DASH = None


class Handler(BaseHTTPRequestHandler):
    server_version = "pallet-dash"
    protocol_version = "HTTP/1.1"

    def log_message(self, fmt, *args):
        pass

    def send_json(self, obj, code=200):
        body = json.dumps(obj).encode()
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(body)

    def body(self):
        n = int(self.headers.get("Content-Length") or 0)
        return json.loads(self.rfile.read(n) or b"{}")

    def query(self):
        from urllib.parse import parse_qs, urlparse
        u = urlparse(self.path)
        return u.path, {k: v[0] for k, v in parse_qs(u.query).items()}

    def do_GET(self):
        path, q = self.query()
        if path == "/api/games":
            return self.send_json({"games": DASH.catalog(), "instances": DASH.instances(), "host": PUBLIC_HOST})
        if path == "/api/stats":
            return self.send_json(unit_stats(re.sub(r"[^A-Za-z0-9_.-]", "", q.get("name", ""))))
        if path == "/api/stream":
            return self.stream(q.get("name", ""), int(q.get("since", 0)))
        static = {"/": "index.html", "/app.js": "app.js", "/style.css": "style.css"}
        if path in static:
            f = HERE / "static" / static[path]
            body = f.read_bytes()
            ctype = {"html": "text/html", "js": "text/javascript", "css": "text/css"}[f.suffix[1:]]
            self.send_response(200)
            self.send_header("Content-Type", ctype + "; charset=utf-8")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            return self.wfile.write(body)
        self.send_json({"error": "not found"}, 404)

    def do_POST(self):
        path, _ = self.query()
        # Same-origin only: refuse cross-site form posts against the tunnel.
        if self.headers.get("Content-Type", "").split(";")[0] != "application/json":
            return self.send_json({"error": "json only"}, HTTPStatus.UNSUPPORTED_MEDIA_TYPE)
        try:
            b = self.body()
            if path == "/api/start":
                return self.send_json(DASH.start(b["game"]).summary())
            if path == "/api/kill":
                return self.send_json(DASH.kill(b["name"]))
            if path == "/api/delete":
                return self.send_json(DASH.delete(b["name"]))
            if path == "/api/stop":
                return self.send_json(DASH.stop(b["name"]).summary())
            if path == "/api/console":
                s = DASH.session(b["name"])
                if not s:
                    raise ValueError("no such instance")
                line = str(b.get("line", ""))[:1000]
                if s.rcon:
                    s.last_input = time.time()
                    s.log(f"> {line}", "input")
                    for l in (s.rcon.command(line).strip() or "(no reply)").splitlines():
                        s.log(l, "vm")
                    return self.send_json({"ok": True})
                r = subprocess.run(["pallet-node", "send", s.name, line], env=ENV, capture_output=True, text=True, timeout=15)
                if r.returncode != 0:
                    raise ValueError(r.stderr.strip().splitlines()[-1] if r.stderr.strip() else "send failed")
                s.last_input = time.time()
                s.log(f"> {line}", "input")
                return self.send_json({"ok": True})
        except subprocess.TimeoutExpired:
            return self.send_json({"error": "console did not answer"}, 400)
        except (ValueError, KeyError) as e:
            return self.send_json({"error": str(e)}, 400)
        self.send_json({"error": "not found"}, 404)

    def stream(self, name, since):
        s = DASH.session(name)
        if not s:
            return self.send_json({"error": "no such instance"}, 404)
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Cache-Control", "no-store")
        self.send_header("X-Accel-Buffering", "no")
        self.end_headers()
        self.wfile.write(f"event: hello\ndata: {json.dumps(s.summary())}\n\n".encode())
        i = max(since, len(s.events) - 4000)
        try:
            while True:
                with s.cond:
                    if i >= len(s.events):
                        s.cond.wait(15)
                    batch = s.events[i:]
                i += len(batch)
                if not batch:
                    self.wfile.write(b": ping\n\n")
                for e in batch:
                    if e["kind"] == "log" and "text" not in e:
                        continue
                    self.wfile.write(f"id: {e['seq']}\ndata: {json.dumps(e)}\n\n".encode())
                self.wfile.flush()
        except (BrokenPipeError, ConnectionResetError):
            pass


def main():
    global DASH
    ap = argparse.ArgumentParser()
    ap.add_argument("--bind", default="127.0.0.1:8095")
    a = ap.parse_args()
    host, port = a.bind.rsplit(":", 1)
    DASH = Dash()
    srv = ThreadingHTTPServer((host, int(port)), Handler)
    srv.daemon_threads = True
    print(f"pallet-dash on http://{a.bind}", flush=True)
    srv.serve_forever()


if __name__ == "__main__":
    main()
