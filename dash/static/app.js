const $ = (id) => document.getElementById(id);
const ACTIVE = ["waiting", "building", "booting", "running", "stopping"];
const POINTS = 60;

let games = [], instances = [], host = "", current = null, es = null;
let clock = fresh();
let series = { cpu: [], mem: [] }, lastStat = null;

function fresh() { return { offset: 0, t0: null, owned: false, state: "idle", detail: "", marks: {} }; }
const store = {
  get: (k) => { try { return localStorage.getItem(k); } catch (_) { return null; } },
  set: (k, v) => { try { localStorage.setItem(k, v); } catch (_) {} },
};

const term = new Terminal({
  convertEol: true, disableStdin: true, scrollback: 20000, fontSize: 12.5, lineHeight: 1.25, cursorBlink: false,
  fontFamily: 'ui-monospace, "SF Mono", Menlo, "DejaVu Sans Mono", monospace',
  theme: { background: "#191728", foreground: "#e4e0f4", cursor: "#191728", selectionBackground: "#4a3f78",
           blue: "#7fa6ff", brightBlue: "#7fa6ff", yellow: "#f5c46e", brightYellow: "#f5c46e", red: "#f0788f", brightRed: "#f0788f",
           green: "#86d9b4", brightGreen: "#86d9b4", magenta: "#c3a8f8", brightMagenta: "#c3a8f8", brightBlack: "#7a7599", cyan: "#9fd8e8" },
});
const fit = new FitAddon.FitAddon();
term.loadAddon(fit);
term.open($("term"));
new ResizeObserver(() => { try { fit.fit(); } catch (_) {} }).observe($("term"));

async function api(path, body) {
  const r = await fetch(path, body ? { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) } : {});
  const j = await r.json();
  if (!r.ok) throw new Error(j.error || r.statusText);
  return j;
}

const coverUrl = (g) => g.cover ? `https://cdn.akamai.steamstatic.com/steam/apps/${g.cover}/header.jpg` : null;
const instanceFor = (key) => instances.find((i) => i.game === key && i.running) || instances.find((i) => i.name === `dash-${key}`);
const fmt = (s) => (s == null ? "-" : `${s.toFixed(1)}s`);
const fmtBytes = (b) => b >= 2 ** 30 ? `${(b / 2 ** 30).toFixed(2)} GiB` : `${Math.round(b / 2 ** 20)} MiB`;
const fmtDur = (s) => { s = Math.floor(s); const h = Math.floor(s / 3600), m = Math.floor(s % 3600 / 60); return `${h}h ${m}m ${s % 60}s`; };

function tileColor(name) {
  let h = 0;
  for (const c of name) h = (h * 31 + c.charCodeAt(0)) % 360;
  return `hsl(${h} 22% 20%)`;
}

// Steam client start-up chatter that looks like errors but is not. Hidden here only;
// the full log stays in console.log on the server.
const NOISE = /^\[S_API( FAIL)?\]|breakpad|Breakpad|MinidumpSteamID|failed to shm_open|steamerrorreporter/;

// ---- console formatting ---------------------------------------------------------

const C = { lilac: "\x1b[1;95m", dim: "\x1b[90m", blue: "\x1b[94m", yellow: "\x1b[93m", red: "\x1b[91m", green: "\x1b[92m", off: "\x1b[0m" };
const TOKENS = new RegExp([
  "(\\[Pallet Store\\]|\\[Pallet\\])",                       // 1 project tags
  "(\\[\\s*\\d+\\.\\d{2,}\\])",                          // 2 kernel uptime
  "(\\b\\d{2}:\\d{2}:\\d{2}(?:[.,]\\d+)?\\b)",             // 3 clock time
  "(\\bINFO\\b|\\bInfo\\b)",                                 // 4
  "(\\bWARN(?:ING)?\\b|\\bWarning\\b)",                      // 5
  "(\\bERROR\\b|\\bSEVERE\\b|\\bFATAL\\b|\\bError\\b|\\bFAIL\\b|\\w+Exception\\b)", // 6
  "(listener ready.*|\\bDone \\([^)]*\\)!?|\\bServer started.*)", // 7
].join("|"), "g");

function pretty(text, src) {
  text = text.replace(/\bPALLET:\s*/g, "[Pallet] ").replace(/^SteamCMD runtime:\s*/, "[Pallet] ");
  if (src === "build") return `${C.lilac}[Pallet Store]${C.off} ${text}`;
  if (src === "dash") return `${C.lilac}[Pallet]${C.off} ${text.startsWith("Server started") ? C.green + text + C.off : text}`;
  if (src === "input") return `${C.lilac}>${C.off} \x1b[1m${text.replace(/^> /, "")}${C.off}`;
  return text.replace(TOKENS, (m, tag, kern, time, info, warn, err, ok) =>
    tag ? C.lilac + m + C.off : kern ? C.dim + m + C.off : time ? C.dim + m + C.off : info ? C.blue + m + C.off :
    warn ? C.yellow + m + C.off : err ? C.red + m + C.off : ok ? C.green + m + C.off : m);
}

// ---- game modal -------------------------------------------------------------

const modal = $("modal");
const cards = new Map();

function buildCard(g) {
  const el = document.createElement("button");
  el.type = "button";
  el.className = "tilebtn" + (g.status === "blocked" ? " off" : "");
  el.innerHTML = `<span class="art"><span class="tile"></span></span><span class="tname"><span></span></span><span class="hint">Downloads on first start</span>`;
  const art = el.querySelector(".art"), tile = el.querySelector(".tile");
  tile.textContent = g.name;
  art.style.background = tileColor(g.name);
  el.querySelector(".tname span").textContent = g.name;
  if (g.status === "blocked" && g.note) el.title = g.note;
  const url = coverUrl(g);
  if (url) {
    const img = new Image();
    img.alt = "";
    img.onload = () => { tile.remove(); art.append(img); };
    img.src = url;
  }
  el.onclick = () => { select(games.find((x) => x.key === g.key)); modal.close(); };
  return el;
}

function renderGrid() {
  const f = $("filter").value.trim().toLowerCase();
  const grid = $("grid");
  const keys = games.map((g) => g.key).join();
  if (grid.dataset.keys !== keys) {
    grid.replaceChildren();
    cards.clear();
    for (const g of games) { const el = buildCard(g); cards.set(g.key, el); grid.appendChild(el); }
    grid.dataset.keys = keys;
  }
  let shown = 0;
  for (const g of games) {
    const el = cards.get(g.key);
    const live = instances.some((i) => i.game === g.key && i.running);
    el.hidden = !!f && !g.name.toLowerCase().includes(f) && !g.key.includes(f);
    if (!el.hidden) shown++;
    el.classList.toggle("cached", !!g.cached);
    const name = el.querySelector(".tname");
    if (live && !name.querySelector("i")) name.prepend(document.createElement("i"));
    if (!live) name.querySelector("i")?.remove();
  }
  grid.querySelector(".empty")?.remove();
  if (!shown) grid.insertAdjacentHTML("beforeend", '<div class="empty">No game matches.</div>');
}

function openModal() {
  $("filter").value = "";
  renderGrid();
  modal.showModal();
  $("filter").focus();
}
$("pick").onclick = openModal;
$("close").onclick = () => modal.close();
modal.addEventListener("click", (e) => { if (e.target === modal) modal.close(); });
$("filter").oninput = renderGrid;

// ---- data -------------------------------------------------------------------

async function refresh() {
  try {
    const j = await api("/api/games");
    games = j.games; instances = j.instances; host = j.host || "";
    if (current) { const inst = current.instance; current = games.find((g) => g.key === current.key) || current; current.instance = inst; }
    if (modal.open) renderGrid();
    if (current) renderPanel();
    return true;
  } catch (e) { console.warn(e); return false; }
}

function select(g) {
  if (!g) return;
  current = g;
  store.set("game", g.key);
  $("pname").textContent = g.name;
  const url = coverUrl(g);
  $("pthumb").style.backgroundImage = url ? `url(${url})` : "none";
  attach();
}

function attach() {
  if (es) { es.close(); es = null; }
  term.reset();
  clock = fresh();
  series = { cpu: [], mem: [] }; lastStat = null;
  const inst = instanceFor(current.key);
  current.instance = inst ? inst.name : `dash-${current.key}`;
  renderMarks(); renderPanel(); drawCharts();
  if (!inst) {
    term.writeln(pretty(current.cached ? "Stopped. Start it to boot the server." : "Stopped. Start it to download and boot the server.", "dash"));
    return;
  }
  connect(current.instance);
}

function connect(name) {
  es = new EventSource(`/api/stream?name=${encodeURIComponent(name)}`);
  es.addEventListener("hello", (m) => {
    const s = JSON.parse(m.data);
    clock = { offset: Date.now() / 1000 - s.now, t0: s.started, owned: s.owned, state: s.state, detail: "", marks: s.owned ? s.marks : {} };
    term.reset(); renderMarks(); renderPanel();
  });
  es.onmessage = (m) => {
    const e = JSON.parse(m.data);
    if (e.kind === "log") {
      if (e.src === "vm" && NOISE.test(e.text)) return;
      term.writeln(pretty(e.text, e.src));
    } else if (e.kind === "mark") {
      if (clock.owned) { clock.marks[e.name] = e.at; renderMarks(); }
    } else if (e.kind === "state") {
      clock.state = e.state; clock.detail = e.detail; renderPanel();
      if (!ACTIVE.includes(e.state)) refresh();
    } else if (e.kind === "reset") {
      clock.t0 = e.t0; clock.marks = {}; term.reset(); renderMarks();
    }
  };
}

function renderMarks() {
  for (const li of $("marks").children) {
    const t = clock.marks[li.dataset.m];
    li.classList.toggle("hit", t != null);
    li.querySelector("b").textContent = t != null ? fmt(t) : "-";
  }
  const m = clock.marks;
  $("total").textContent = fmt(m.ready);
  $("gtime").textContent = m.ready != null && m.launch != null ? fmt(m.ready - m.launch) : "-";
}

function renderPanel() {
  if (!current) return;
  const active = ACTIVE.includes(clock.state);
  const btn = $("action");
  const inst0 = instanceFor(current.key);
  const foreign = !clock.owned && clock.state !== "failed" && !!inst0 && inst0.running && !inst0.owned;  // started outside the dashboard (a permanent service)
  btn.textContent = foreign ? "Running" : active ? "Stop" : "Start";
  btn.classList.toggle("stop", active && !foreign);
  btn.disabled = foreign;
  const known = instances.find((i) => i.name === current.instance);   // has an instance on the server
  $("kill").hidden = !(active || (known && known.running));
  $("del").hidden = !known;
  btn.title = foreign ? "Started by a system service, not by the dashboard" : "";
  $("cmdline").disabled = clock.state !== "running";
  $("pdot").classList.toggle("on", clock.state === "running");
  const detail = clock.state === "building" || clock.state === "waiting" ? clock.detail : "";
  $("addr").textContent = clock.state === "running" ? (instanceFor(current.key)?.ports.map((p) => (host ? `${host}:` : ":") + p.split("/")[0]).join("  ") || "-") : (detail || "-");
  const runs = current.runs || [];
  const bits = [];
  if (runs.length) bits.push(`Last total <b>${fmt(runs[runs.length - 1])}</b>`, `Best <b>${fmt(Math.min(...runs))}</b>`);
  if (current.bench != null) bits.push(`Bench total <b>${fmt(current.bench)}</b>`);
  $("hist").innerHTML = bits.join("");
}

// ---- live timer and stats -----------------------------------------------------

// The headline is what Pallet itself needs (VM, init, launch). The game's own
// startup after launch is shown apart, so slow games do not hide the fast part.
function tick() {
  const running = ACTIVE.includes(clock.state);
  const m = clock.marks;
  const owned = clock.owned && clock.t0;
  const now = owned ? Date.now() / 1000 - clock.offset - clock.t0 : null;
  const elapsed = !owned ? null : m.ready ?? m.exited ?? (running ? now : null);
  const pallet = m.launch ?? (running ? now : null);
  const live = owned && running && m.launch == null;
  const timer = $("timer");
  timer.innerHTML = `${(owned ? pallet ?? 0 : 0).toFixed(1)}<small>s</small>`;
  timer.classList.toggle("run", !!live);
  timer.classList.toggle("idle", !owned || pallet == null);

  // Pallet segments: vm, init, launch as consecutive spans on a fixed 2 s scale.
  const vm = m.vm ?? (live ? now : 0);
  const init = Math.max(m.init ?? (m.vm != null && live ? now : vm), vm);
  const launch = Math.max(m.launch ?? (m.init != null && live ? now : init), init);
  const scale = Math.max(2, launch);
  const w = [vm, init - vm, launch - init].map((d) => (owned ? (d / scale) * 100 : 0));
  [...$("seg").children].forEach((el, i) => { el.style.width = `${w[i]}%`; });

  // Game startup: time since launch, against the slowest known run or the bench.
  const ref = Math.max(...(current?.runs || []), current?.bench || 0, 5) * 1.1;
  const gs = !owned || m.launch == null ? null : (m.ready ?? m.exited ?? (running ? now : m.launch)) - m.launch;
  $("gfill").style.width = gs == null ? "0%" : `${Math.min(100, (gs / ref) * 100)}%`;
  if (m.ready == null) {
    $("gtime").textContent = gs == null ? "-" : fmt(gs);
    $("total").textContent = elapsed == null ? "-" : fmt(elapsed);
  }
  requestAnimationFrame(tick);
}

function path(vals, max) {
  if (!vals.length) return ["", ""];
  const off = ((POINTS - vals.length) / (POINTS - 1)) * 200;
  const pts = vals.map((v, i) => [off + (i / (POINTS - 1)) * 200, 54 - Math.min(1, v / max) * 50]);
  const d = pts.map(([x, y], i) => `${i ? "L" : "M"}${x.toFixed(1)} ${y.toFixed(1)}`).join("");
  return [d, `${d}L${pts[pts.length - 1][0].toFixed(1)} 56L${off.toFixed(1)} 56Z`];
}

function drawCharts() {
  const memMax = (instanceFor(current?.key)?.mem || 2048) * 2 ** 20;
  for (const [id, vals, max] of [["cpu", series.cpu, 100], ["mem", series.mem, memMax]]) {
    const [line, area] = path(vals, id === "cpu" ? Math.max(100, ...vals) : max);
    const svg = $(id);
    svg.querySelector(".line").setAttribute("d", line);
    svg.querySelector(".area").setAttribute("d", area);
  }
  const c = series.cpu.at(-1), m = series.mem.at(-1);
  $("cpuv").innerHTML = c == null ? "-" : `${c.toFixed(1)}%`;
  $("memv").innerHTML = m == null ? "-" : `${fmtBytes(m)} <small>/ ${fmtBytes(memMax)}</small>`;
}

async function pollStats() {
  if (!current || clock.state !== "running") { if (series.cpu.length) { series = { cpu: [], mem: [] }; lastStat = null; drawCharts(); } $("uptime").textContent = "-"; return; }
  try {
    const s = await api(`/api/stats?name=${encodeURIComponent(current.instance)}`);
    if (!s.active) return;
    if (lastStat && s.cpu_ns != null && lastStat.cpu_ns != null) {
      const pct = ((s.cpu_ns - lastStat.cpu_ns) / 1e9 / (s.t - lastStat.t)) * 100;
      series.cpu.push(Math.max(0, pct));
    }
    if (s.mem != null) series.mem.push(s.mem);
    for (const k of ["cpu", "mem"]) if (series[k].length > POINTS) series[k].shift();
    lastStat = s;
    $("uptime").textContent = s.uptime != null ? fmtDur(s.uptime) : "-";
    drawCharts();
  } catch (e) { console.warn(e); }
}

// ---- force stop and delete ------------------------------------------------------

$("kill").onclick = async () => {
  const b = $("kill");
  b.disabled = true;
  try { await api("/api/kill", { name: current.instance }); }
  catch (e) { term.writeln(pretty(e.message, "dash")); }
  b.disabled = false;
  await refresh();
};

const confirmDlg = $("confirm");
$("del").onclick = () => {
  $("cbody").textContent = `${current.name} (${current.instance}) will be stopped and its data disk, including the world and saves, will be removed. The game image stays in the store.`;
  confirmDlg.showModal();
};
$("cno").onclick = () => confirmDlg.close();
$("cyes").onclick = async () => {
  const b = $("cyes");
  b.disabled = true;
  try {
    await api("/api/delete", { name: current.instance });
    confirmDlg.close();
    await refresh();
    attach();
    term.writeln(pretty("Server deleted.", "dash"));
  } catch (e) {
    confirmDlg.close();
    term.writeln(pretty(e.message, "dash"));
  }
  b.disabled = false;
};

// ---- actions -------------------------------------------------------------------

$("action").onclick = async () => {
  if (!current) return;
  const btn = $("action");
  btn.disabled = true;
  try {
    if (ACTIVE.includes(clock.state)) {
      await api("/api/stop", { name: current.instance });
    } else {
      const s = await api("/api/start", { game: current.key });
      current.instance = s.name;
      if (es) es.close();
      term.reset();
      clock = { ...fresh(), owned: true, state: s.state };
      connect(s.name);
      setTimeout(refresh, 1500);
    }
  } catch (e) {
    term.writeln(pretty(e.message, "dash"));
  } finally { btn.disabled = false; renderPanel(); }
};

$("cmd").onsubmit = async (ev) => {
  ev.preventDefault();
  const input = $("cmdline");
  const line = input.value;
  if (!line || !current) return;
  input.value = "";
  try { await api("/api/console", { name: current.instance, line }); }
  catch (e) { term.writeln(pretty(e.message, "dash")); }
};

(async () => {
  await refresh();
  const last = games.find((g) => g.key === store.get("game"));
  const running = games.find((g) => instances.some((i) => i.game === g.key && i.running));
  const start = running || last;
  if (start) select(start); else openModal();
})();
setInterval(refresh, 5000);
setInterval(pollStats, 2000);
requestAnimationFrame(tick);
