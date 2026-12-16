// tasukeai admin page, in Preact + htm (ui/vendor/, no build step); uPlot draws a machine's signals over time.
// Read-only. It reads the JSON API (the same calls as the CLI and other callers) and keeps nothing on the server;
// the past of signals comes from GET /history (the metrics server).
// With an API key on the server, the key typed here is kept in this tab (sessionStorage) only.
import { h, render } from "preact";
import { useEffect, useRef, useState } from "preact/hooks";
import htm from "htm";

const html = htm.bind(h);

// ---------- words (English and Japanese; the browser's language, or the one chosen in the header) ----------

const MSG = {
  en: {
    g_now: "Now", g_records: "Records",
    overview: "Overview", jobs: "Jobs", machines: "Machines", leases: "Leases", holds: "Holds",
    refresh: "refresh every 5 s", lang: "Language", updated: "updated", loading: "loading…",
    keyNeeded: "This server needs an API key. It is kept in this tab only.", keyPlaceholder: "API key", use: "Use",
    st_free: "free", st_leased: "leased", st_held: "held", st_down: "down", st_nodata: "no data",
    tip_free: "No lease and no hold: it takes work when a job's rules pass",
    tip_leased: "Lent out: a lease of a job holds it (a whole machine for exclusive, a slot for spread)",
    tip_held: "Kept out by hand for every job",
    tip_down: "Its up signal is 0",
    tip_nodata: "Every signal is missing or older than stale_after_seconds",
    overviewHelp: "Each machine now, from the last collection. Its name opens its page, with the charts and the models it has.",
    machinesHelp: "Each machine now, from the last collection. The small lines show the last hour from the metrics server (signals from HTTP checks: since this page was opened; hover for min and max).",
    jobsHelp: "Which machines can take each job now, and why the others cannot.",
    canTake: "Can take now", nothing: "nothing now", noMachine: "no machine now", couldNotAssess: "could not assess",
    usableOf: "usable", job: "Job", mode: "Mode", order: "Order", usable: "Usable", rejected: "Not usable",
    machine: "Machine", ends: "Ends", endpoint: "Endpoint", id: "ID", note: "Note", everyJob: "every job",
    priority: "Priority", freeSlots: "Free slots", energy: "Energy (J)", reasons: "Reasons",
    noLeases: "No leases.", noHolds: "No holds.", noSignals: "No signals yet.", signal: "Signal",
    errorsN: n => `${n} signal(s) could not be collected`, staleAfter: s => `signals older than ${s} s count as stale`,
    signalsTitle: "Signals over time",
    byJob: "By job", leasesHere: "Leases on this machine", holdsHere: "Holds on this machine",
    leasesOfJob: "Leases of this job", ago: "old", untilRemoved: "until removed", now: "now",
    in_s: s => `in ${s} s`, in_min: m => `in ${m} min`, in_h: h => `in ${h} h`,
    countFree: "free", countLeased: "leased", countHeld: "held", countDown: "down / no data",
    tiles_machines: "Machines", tiles_leases: "Leases", tiles_holds: "Holds", tiles_errors: "Collection errors",
    unknown: "Unknown",
    signals: "Signals", range: "Range", allSignals: "every signal",
    chartHelp: "Drag to zoom in, double-click to zoom out; the legend reads the values under the cursor (away from the charts: the latest).",
    noHistory: "No history in this range.", checkNoHistory: "From an HTTP check: no history.",
    checksNoHistory: "From HTTP checks, no history",
    time: "Time", layout: "Layout", layout_overlay: "overlaid", layout_split: "one row per machine",
    timeline: "Timeline", usableOverTime: "Usable over time", noSpans: "Nothing in this range.",
    timelineHelp: "Hover a bar for its times and why it ended; a red dot: a lease revoked at a renew.",
    heatHelp: "For each machine, each job: green while it could take the job, grey while not (hover for the reasons). From a start of tasukeai, its first look.",
    how_lease_released: "released", how_lease_revoked: "revoked at a renew", how_lease_expired: "ran out (not renewed)", how_open: "still on",
    eventsKept: (n, since) => `${n} events since ${since} (kept 7 days).`,
    stripHelp: "Dashed lines: the bounds of the rules on this machine (its own and its jobs'), the failing side shaded; the red bar under a chart: when the signal failed one of them.",
  },
  ja: {
    g_now: "いま", g_records: "記録",
    overview: "概要", jobs: "Jobs", machines: "Machines", leases: "Leases", holds: "Holds",
    refresh: "5 秒ごとに更新", lang: "言語", updated: "更新", loading: "読み込み中…",
    keyNeeded: "このサーバーには API key が要ります。このタブの中だけに保存します。", keyPlaceholder: "API key", use: "使う",
    st_free: "free", st_leased: "lease 中", st_held: "hold", st_down: "down", st_nodata: "データなし",
    tip_free: "lease も hold もない。job の rule が通れば仕事を受ける",
    tip_leased: "貸出中: job の lease が持っている（exclusive は機械ごと、spread は slot 1 つ）",
    tip_held: "手ですべての job から外している",
    tip_down: "up の signal が 0",
    tip_nodata: "どの signal も無いか、stale_after_seconds より古い",
    overviewHelp: "最後の collect の時点の機械ごとの様子。名前を押すと、その機械のページでグラフと、入っているモデルの一覧を見られます。",
    machinesHelp: "最後の collect の時点の機械ごとの様子。小さな線（sparkline）は、metrics server から取った直近 1 時間です（HTTP check の signal は、このページを開いてから。マウスを乗せると min と max）。",
    jobsHelp: "job ごとに、今どの機械が受けられるか、ほかの機械はなぜ受けられないか。",
    canTake: "今受けられる job", nothing: "今はなし", noMachine: "今は使える機械がない", couldNotAssess: "assess できなかった",
    usableOf: "使える", job: "Job", mode: "Mode", order: "Order", usable: "使える", rejected: "使えない",
    machine: "機械", ends: "終わり", endpoint: "Endpoint", id: "ID", note: "メモ", everyJob: "すべての job",
    priority: "Priority", freeSlots: "空き slot", energy: "Energy (J)", reasons: "理由",
    noLeases: "lease はありません。", noHolds: "hold はありません。", noSignals: "signal はまだありません。", signal: "Signal",
    errorsN: n => `${n} 件の signal を collect できなかった`, staleAfter: s => `${s} 秒より古い signal は stale`,
    signalsTitle: "signal の時系列",
    byJob: "job ごと", leasesHere: "この機械の lease", holdsHere: "この機械の hold",
    leasesOfJob: "この job の lease", ago: "前", untilRemoved: "外すまで", now: "今",
    in_s: s => `${s} 秒後`, in_min: m => `${m} 分後`, in_h: h => `${h} 時間後`,
    countFree: "free", countLeased: "lease 中", countHeld: "hold", countDown: "down / データなし",
    tiles_machines: "機械", tiles_leases: "Leases", tiles_holds: "Holds", tiles_errors: "collect の失敗",
    unknown: "不明",
    signals: "Signals", range: "範囲", allSignals: "すべての signal",
    chartHelp: "ドラッグで拡大、ダブルクリックで戻す。凡例に cursor の位置の値が出ます（グラフの外では最新の値）。",
    noHistory: "この範囲に履歴はありません。", checkNoHistory: "HTTP check の signal なので、履歴はありません。",
    checksNoHistory: "HTTP check の signal（履歴なし）",
    time: "時刻", layout: "並べ方", layout_overlay: "重ねる", layout_split: "機械ごとに並べる",
    timeline: "Timeline", usableOverTime: "使えるかの移り変わり", noSpans: "この範囲には何もありません。",
    timelineHelp: "帯にマウスを乗せると、時刻と終わり方が出ます。赤い点: renew のときに revoke された lease。",
    heatHelp: "機械ごと・job ごとに、受けられた間は緑、受けられなかった間は灰（マウスを乗せると理由）。tasukeai が起動して最初に見たときから。",
    how_lease_released: "release された", how_lease_revoked: "renew のときに revoke された", how_lease_expired: "切れた（renew されなかった）", how_open: "続いている",
    eventsKept: (n, since) => `${since} からの出来事 ${n} 件（7 日分を残します）。`,
    stripHelp: "破線: この機械にかかる rule（機械のものと、その job のもの）のしきい値。落ちる側を薄く塗っています。グラフの下の赤い帯: そのどれかに落ちていた時間。",
  },
};

function storageGet(k) { try { return localStorage.getItem(k); } catch { return null; } }
function storageSet(k, v) { try { localStorage.setItem(k, v); } catch { /* no storage: kept until the tab closes */ } }
let lang = storageGet("tasukeai.lang") || ((navigator.language || "").startsWith("ja") ? "ja" : "en");
const t = (k, ...a) => { const m = MSG[lang][k] ?? MSG.en[k] ?? k; return typeof m === "function" ? m(...a) : m; };

// ---------- the API ----------

const KEY = "tasukeai-api-key";
let typed = ""; // the key when the browser keeps no session storage
function key() { try { return sessionStorage.getItem(KEY) || typed; } catch { return typed; } }

async function get(path) {
  const headers = key() ? { Authorization: "Bearer " + key() } : {};
  const r = await fetch(path, { headers });
  if (r.status === 401) throw Object.assign(new Error("API key needed"), { auth: true });
  if (!r.ok) throw new Error(path + ": " + r.status);
  return r.json();
}

let rules = null;
async function loadAll() {
  const [jobs, machines, leases, holds] = await Promise.all([get("jobs"), get("machines"), get("leases"), get("holds")]);
  const assess = {};
  await Promise.all(jobs.jobs.map(j => get("assess?job=" + encodeURIComponent(j.name))
    .then(a => { assess[j.name] = a; }, () => { assess[j.name] = null; })));
  remember(machines);
  // the rules change only with the configuration (a restart): read once
  rules ||= await get("rules").catch(() => null);
  return { jobs: jobs.jobs, stale: jobs.stale_after_seconds, m: machines, leases: leases || [], holds: holds || [], assess, rules };
}

// History for the lines, kept in this tab only: machine -> signal -> [[collected at, value], ...], one point per
// collection (the same collected-at is not added twice), the last HISTORY_SECONDS only. About 50 bytes a point:
// 75 signals x 240 points (one hour, collected every 15 s) is about 1 MB.
const HISTORY_SECONDS = 3600;
const history = {};
function remember(m) {
  for (const [machine, signals] of Object.entries(m.snapshot || {})) {
    const hm = (history[machine] ||= {});
    for (const [signal, [value, at]] of Object.entries(signals)) {
      const pts = (hm[signal] ||= []);
      if (!pts.length || pts[pts.length - 1][0] !== at) pts.push([at, value]);
      while (pts.length && pts[0][0] < m.now - HISTORY_SECONDS) pts.shift();
    }
  }
}

// The past from the metrics server (GET /history: the configured queries only), per machine, kept for one range.
// key "machine|signal" -> [[t, v], ...]. Refreshed every `every` ms; HTTP checks have no history (`none`).
const RANGES = [["1h", 3600], ["6h", 21600], ["24h", 86400], ["7d", 604800]];
function useHistory(machines, seconds, every) {
  const [st, set] = useState({ data: null, none: [], errors: [], at: null });
  const key = machines.join(",") + "|" + seconds;
  useEffect(() => {
    if (!machines.length) return;
    let alive = true;
    const go = () => Promise.all(machines.map(m => get(`history?machine=${enc(m)}&seconds=${seconds}`))).then(rs => {
      if (!alive) return;
      const data = {}, none = [], errors = [];
      for (const r of rs) {
        for (const s of r.series) data[s.machine + "|" + s.signal] = s.points;
        none.push(...r.no_history);
        errors.push(...r.errors);
      }
      set({ data, none, errors, at: Date.now() });
    }, e => alive && set(x => ({ ...x, errors: [e.message] })));
    go();
    const id = setInterval(go, every);
    return () => { alive = false; clearInterval(id); };
  }, [key]);
  return st;
}
let range = Number(storageGet("tasukeai.range")) || 3600;
function RangePicker({ value, onChange }) {
  return html`<div class="seg" role="group" aria-label=${t("range")}>${RANGES.map(([label, s]) =>
    html`<button class=${s === value ? "on" : ""} aria-pressed=${s === value} onClick=${() => { range = s; storageSet("tasukeai.range", s); onChange(s); }}>${label}</button>`)}</div>`;
}

// ---------- formatting ----------

const fmt = v => (v == null ? "–" : Number.isInteger(v) ? String(v) : v.toFixed(2));
// a signal's value in its unit, read from its name (…_bytes, …_ratio); others as they are
function fmtSignal(name, v) {
  if (v == null) return "–";
  if (name.endsWith("_bytes")) return (v / 2 ** 30).toFixed(1) + " GiB";
  if (name.endsWith("_ratio")) return (v * 100 < 10 ? (v * 100).toFixed(1) : Math.round(v * 100)) + " %";
  return fmt(v);
}
function unscaleSignal(name, v) { return name.endsWith("_bytes") ? v * 2 ** 30 : name.endsWith("_ratio") ? v / 100 : v; }
function scaleSignal(name, v) { return name.endsWith("_bytes") ? v / 2 ** 30 : name.endsWith("_ratio") ? v * 100 : v; }
function unitOf(name) { return name.endsWith("_bytes") ? "GiB" : name.endsWith("_ratio") ? "%" : ""; }

function when(until, now) {
  if (until == null) return t("untilRemoved");
  const s = until - now;
  if (s <= 0) return t("now");
  if (s < 120) return t("in_s", s);
  if (s < 7200) return t("in_min", Math.round(s / 60));
  return t("in_h", (s / 3600).toFixed(1));
}
const css = v => getComputedStyle(document.documentElement).getPropertyValue(v).trim() || undefined;
const enc = encodeURIComponent;

// ---------- what each machine is doing ----------

function machineNames(d) { return Object.keys(d.m.snapshot || {}).sort(); }

// free, leased, held (for every job), down (up = 0) or nodata (no fresh signal); first match wins
function machineState(d, name) {
  const sig = (d.m.snapshot || {})[name] || {};
  const leases = d.leases.filter(l => l.machine === name);
  const holds = d.holds.filter(x => x.machine === name);
  const fresh = Object.values(sig).filter(([, at]) => d.m.now - at <= d.stale);
  let state = "free";
  if (holds.some(x => !x.job)) state = "held";
  else if (sig.up && sig.up[0] === 0) state = "down";
  else if (!fresh.length) state = "nodata";
  else if (leases.length) state = "leased";
  const can = d.jobs.filter(j => d.assess[j.name]?.usable.some(u => u.machine === name)).map(j => j.name);
  return { state, leases, holds, can, sig };
}

function Badge({ state }) {
  return html`<span class=${"badge st-" + state} title=${t("tip_" + state)}>${t("st_" + state)}</span>`;
}

// ---------- small parts ----------

const SVG = "http://www.w3.org/2000/svg";
// A line over the points kept (up to the last hour), scaled to their minimum and maximum; with fewer than 2, nothing.
function Spark({ pts, now, name }) {
  if (!pts || pts.length < 2) return html`<span class="spark"></span>`;
  const w = 80, hh = 18, values = pts.map(p => p[1]);
  const lo = Math.min(...values), hi = Math.max(...values);
  // across the points there are (since the page was opened, up to an hour), not a fixed hour
  const t0 = pts[0][0], span = Math.max(1, now - t0);
  const x = at => (w * (at - t0)) / span;
  const y = v => (hi === lo ? hh / 2 : hh - 1 - ((hh - 2) * (v - lo)) / (hi - lo));
  const mins = Math.round((now - t0) / 60);
  return h("svg", { class: "spark", viewBox: `0 0 ${w} ${hh}`, width: w, height: hh, xmlns: SVG },
    h("polyline", { points: pts.map(([at, v]) => `${x(at).toFixed(1)},${y(v).toFixed(1)}`).join(" ") }),
    h("title", null, `${mins} min: min ${fmtSignal(name, lo)}, max ${fmtSignal(name, hi)}, now ${fmtSignal(name, values[values.length - 1])}`));
}

function Table({ head, rows, empty }) {
  if (!rows.length) return html`<p class="empty">${empty}</p>`;
  return html`<div class="scroll"><table><tr>${head.map(x => html`<th>${x}</th>`)}</tr>${rows}</table></div>`;
}

const mLink = name => html`<a href=${"#machines/" + enc(name)}>${name}</a>`;
const jLink = name => html`<a href=${"#jobs/" + enc(name)}>${name}</a>`;

function LeaseRows(d, leases) {
  return leases.map(l => html`<tr><td>${mLink(l.machine)}</td><td>${jLink(l.job)}</td><td>${when(l.until, d.m.now)}</td>
    <td>${l.endpoint || ""}</td><td class="muted">${l.id}</td></tr>`);
}
function HoldRows(d, holds) {
  return holds.map(x => html`<tr><td>${mLink(x.machine)}</td><td>${x.job ? jLink(x.job) : t("everyJob")}</td>
    <td>${when(x.until, d.m.now)}</td><td>${x.note || ""}</td><td class="muted">${x.id}</td></tr>`);
}
const leaseHead = () => [t("machine"), t("job"), t("ends"), t("endpoint"), t("id")];
const holdHead = () => [t("machine"), t("job"), t("ends"), t("note"), t("id")];

function Errors({ d }) {
  const errors = d.m.errors || [];
  if (!errors.length) return null;
  return html`<details class="errors"><summary>${t("errorsN", errors.length)}</summary><ul>${errors.map(e => html`<li>${e}</li>`)}</ul></details>`;
}

// ---------- pages ----------

const sparkPts = (h, m, k) => (h && h[m + "|" + k]) || (history[m] || {})[k];

// the values only: the lines are on the Machines and Signals pages, the models by name on the machine's (`models` counts them)
function MachineCard({ d, name }) {
  const s = machineState(d, name);
  const sigs = Object.keys(s.sig).filter(k => !k.startsWith("model:")).sort();
  return html`<div class="card">
    <div class="card-head"><a href=${"#machines/" + enc(name)}><b>${name}</b></a> <${Badge} state=${s.state} /></div>
    ${s.leases.length ? html`<div class="small">${t("leases")}: ${s.leases.map(l => html`<span class="chip lease">${l.job}</span>`)}</div>` : null}
    ${s.holds.length ? html`<div class="small">${t("holds")}: ${s.holds.map(x => html`<span class="chip held" title=${x.note || ""}>${x.job || t("everyJob")}</span>`)}</div>` : null}
    <div class="small">${t("canTake")}: ${s.can.length ? s.can.map(j => html`<span class="chip ok">${j}</span>`) : html`<span class="muted">${t("nothing")}</span>`}</div>
    <table class="sigs">${sigs.map(k => {
      const [v, at] = s.sig[k];
      const age = Math.max(0, d.m.now - at);
      return html`<tr class=${age > d.stale ? "stale" : ""} title=${`${k}: ${age} s ${t("ago")}`}><th>${k}</th><td class="num">${fmtSignal(k, v)}</td></tr>`;
    })}</table>
  </div>`;
}

function Overview({ d }) {
  const names = machineNames(d);
  const states = names.map(n => machineState(d, n).state);
  const n = s => states.filter(x => x === s).length;
  return html`
    <div class="tiles">
      <div class="tile"><div class="tile-n">${names.length}</div><div class="muted">${t("tiles_machines")}</div>
        <div class="small"><span class="dot st-free"></span>${n("free")} <span class="dot st-leased"></span>${n("leased")} <span class="dot st-held"></span>${n("held")} <span class="dot st-down"></span>${n("down") + n("nodata")}</div></div>
      <div class="tile"><a href="#leases"><div class="tile-n">${d.leases.length}</div></a><div class="muted">${t("tiles_leases")}</div></div>
      <div class="tile"><a href="#holds"><div class="tile-n">${d.holds.length}</div></a><div class="muted">${t("tiles_holds")}</div></div>
      <div class="tile"><div class=${"tile-n" + ((d.m.errors || []).length ? " warn" : "")}>${(d.m.errors || []).length}</div><div class="muted">${t("tiles_errors")}</div></div>
    </div>
    <h2>${t("machines")}</h2>
    <p class="help">${t("overviewHelp")}</p>
    ${names.length ? html`<div class="cards">${names.map(nm => html`<${MachineCard} d=${d} name=${nm} />`)}</div>` : html`<p class="empty">${t("noSignals")}</p>`}
    <${Errors} d=${d} />
    <h2>${t("jobs")}</h2>
    <p class="help">${t("jobsHelp")}</p>
    <${Table} head=${[t("job"), t("mode"), t("usable"), t("rejected")]} empty="" rows=${d.jobs.map(j => {
      const a = d.assess[j.name];
      return html`<tr><td>${jLink(j.name)}</td><td class="muted">${j.mode}</td>
        <td>${!a ? html`<span class="muted">${t("couldNotAssess")}</span>` : a.usable.length ? a.usable.map(u => html`<span class="chip ok">${u.machine}</span>`) : html`<span class="chip bad">${t("noMachine")}</span>`}</td>
        <td class="num">${a ? a.rejected.length : "–"}</td></tr>`;
    })} />`;
}

function JobCard({ d, j }) {
  const a = d.assess[j.name];
  return html`<div class="card wide">
    <div class="card-head"><a href=${"#jobs/" + enc(j.name)}><b>${j.name}</b></a> <span class="muted">${j.mode}${a ? " · " + a.order : ""}</span></div>
    ${!a ? html`<p class="reason">${t("couldNotAssess")}</p>` : html`
      <div>${a.usable.map(c => html`<span class="chip ok">${c.machine}${j.mode === "rank" ? "" : ` (${c.free_slots})`}</span>`)}
        ${a.usable.length ? null : html`<span class="chip bad">${t("noMachine")}</span>`}</div>
      ${a.rejected.map(r => html`<p class="reason"><b>${r.machine}</b>: ${r.reasons.join("; ")}</p>`)}`}
  </div>`;
}

function Jobs({ d }) {
  return html`<p class="help">${t("jobsHelp")}</p>
    <div class="cards">${d.jobs.map(j => html`<${JobCard} d=${d} j=${j} />`)}</div>`;
}

function JobDetail({ d, name }) {
  const j = d.jobs.find(x => x.name === name);
  if (!j) return html`<p class="empty">${t("unknown")}: ${name}</p>`;
  const a = d.assess[name];
  const leases = d.leases.filter(l => l.job === name);
  return html`
    <p><span class="muted">${t("mode")}</span> ${j.mode} · <span class="muted">${t("order")}</span> ${a ? a.order : "–"}</p>
    ${!a ? html`<p class="reason">${t("couldNotAssess")}</p>` : html`
      <h2>${t("usable")}</h2>
      <${Table} head=${[t("machine"), t("priority"), t("freeSlots"), t("energy"), t("endpoint")]} empty=${t("noMachine")}
        rows=${a.usable.map(u => html`<tr><td>${mLink(u.machine)}</td><td class="num">${u.priority ?? "–"}</td>
          <td class="num">${j.mode === "rank" ? "–" : u.free_slots}</td><td class="num">${u.energy_j != null ? Math.round(u.energy_j) : "–"}</td><td>${u.endpoint || ""}</td></tr>`)} />
      <h2>${t("rejected")}</h2>
      <${Table} head=${[t("machine"), t("reasons")]} empty="–"
        rows=${a.rejected.map(r => html`<tr><td>${mLink(r.machine)}</td><td class="wrap">${r.reasons.map(x => html`<div>${x}</div>`)}</td></tr>`)} />`}
    <h2>${t("leasesOfJob")}</h2>
    <${Table} head=${leaseHead()} rows=${LeaseRows(d, leases)} empty=${t("noLeases")} />`;
}

function Machines({ d }) {
  const names = machineNames(d);
  const h = useHistory(names, 3600, 60000).data;
  const snap = d.m.snapshot || {};
  const signals = [...new Set(names.flatMap(n => Object.keys(snap[n])))].sort();
  return html`<p class="help">${t("machinesHelp")} ${t("staleAfter", d.stale)}</p>
    ${!names.length ? html`<p class="empty">${t("noSignals")}</p>` : html`<div class="scroll"><table>
      <tr><th>${t("signal")}</th>${names.map(n => html`<th>${mLink(n)} <${Badge} state=${machineState(d, n).state} /></th>`)}</tr>
      ${signals.map(s => html`<tr><th>${s}</th>${names.map(n => {
        const v = snap[n][s];
        if (!v) return html`<td class="num muted">–</td>`;
        const age = Math.max(0, d.m.now - v[1]);
        return html`<td class=${"num" + (age > d.stale ? " stale" : "")} title=${`${age} s ${t("ago")}`}>
          <${Spark} pts=${sparkPts(h, n, s)} now=${d.m.now} name=${s} />${fmtSignal(s, v[0])}<span class="muted"> ${age}s</span></td>`;
      })}</tr>`)}
    </table></div>`}
    <${Errors} d=${d} />`;
}

// A machine's color follows the machine (its place among every machine, by name), never the series' rank, so a
// filter or a missing series does not repaint the others. Slots in a fixed order (style.css --s1 … --s8); past
// eight, grey.
const colorOf = (d, machine) => { const i = machineNames(d).indexOf(machine); return i < 8 ? css(`--s${i + 1}`) : css("--muted"); };
const tick = (name, v) => (v == null ? "" : name.endsWith("_bytes") || name.endsWith("_ratio") || Math.abs(v) < 100
  ? String(Number(v.toPrecision(3))) : Math.round(v).toLocaleString());

// The bounds of the rules on a signal, for one machine (its own rules and those of the jobs it has a slot for) or
// every machine (machine === null). Equal bounds are merged, with the jobs they count for.
// -> [{ kind: "min" | "max", v (raw), machine (null for a job's rule), jobs: [names] (null: every job), because }]
function thresholdsFor(d, signal, machine) {
  if (!d.rules) return [];
  const out = new Map();
  const add = (kind, v, m, jobs, because) => {
    const k = [kind, v, m, because].join("|");
    const o = out.get(k);
    if (!o) out.set(k, { kind, v, machine: m, jobs: jobs && [...jobs], because });
    else if (o.jobs && jobs) o.jobs = [...new Set([...o.jobs, ...jobs])];
    else o.jobs = null;
  };
  for (const [m, mr] of Object.entries(d.rules.machines)) {
    if (machine && m !== machine) continue;
    for (const r of mr.rules) if (r.signal === signal) {
      if (r.min != null) add("min", r.min, m, r.jobs, r.because);
      if (r.max != null) add("max", r.max, m, r.jobs, r.because);
    }
  }
  for (const [j, jr] of Object.entries(d.rules.jobs)) {
    if (machine && !jr.machines.includes(machine)) continue;
    for (const r of jr.rules) if (r.signal === signal) {
      if (r.min != null) add("min", r.min, null, [j], r.because);
      if (r.max != null) add("max", r.max, null, [j], r.because);
    }
  }
  return [...out.values()].sort((a, b) => a.v - b.v);
}
const fails = (th, raw) => (th.kind === "min" ? raw < th.v : raw > th.v);

// The rule bounds on a chart: the side that fails a rule lightly shaded, the bound a dashed line with its value; with
// `strip`, a thin bar under the plot where the (single) series failed any of them.
function drawThresholds(u, name, ths, strip) {
  const { ctx, bbox } = u, px = window.uPlot.pxRatio || 1, bad = css("--bad");
  ctx.save();
  ctx.beginPath(); ctx.rect(bbox.left, bbox.top, bbox.width, bbox.height); ctx.clip();
  for (const th of ths) {
    const y = u.valToPos(scaleSignal(name, th.v), "y", true);
    ctx.globalAlpha = 0.07; ctx.fillStyle = bad;
    if (th.kind === "max") ctx.fillRect(bbox.left, bbox.top, bbox.width, y - bbox.top);
    else ctx.fillRect(bbox.left, y, bbox.width, bbox.top + bbox.height - y);
    ctx.globalAlpha = 0.8; ctx.strokeStyle = bad; ctx.lineWidth = px; ctx.setLineDash([4 * px, 4 * px]);
    ctx.beginPath(); ctx.moveTo(bbox.left, y); ctx.lineTo(bbox.left + bbox.width, y); ctx.stroke();
    ctx.globalAlpha = 1; ctx.fillStyle = css("--muted"); ctx.font = `${11 * px}px system-ui, sans-serif`; ctx.textAlign = "right";
    // on the failing side of the line, unless that would leave the plot
    let ly = y + (th.kind === "max" ? -4 : 13) * px;
    if (ly - 11 * px < bbox.top) ly = y + 13 * px;
    else if (ly > bbox.top + bbox.height - 2 * px) ly = y - 4 * px;
    ctx.fillText(`${th.kind === "min" ? "≥" : "≤"} ${fmtSignal(name, th.v)}`, bbox.left + bbox.width - 4 * px, ly);
  }
  if (strip && u.data[1]) {
    const xs = u.data[0], ys = u.data[1], h = 4 * px;
    ctx.fillStyle = bad; ctx.setLineDash([]);
    for (let i = 0; i < xs.length; i++) {
      const v = ys[i];
      if (v == null || !ths.some(th => fails(th, unscaleSignal(name, v)))) continue;
      const x0 = u.valToPos(xs[i], "x", true), x1 = i + 1 < xs.length ? u.valToPos(xs[i + 1], "x", true) : x0 + px;
      ctx.fillRect(x0, bbox.top + bbox.height - h, Math.max(px, x1 - x0), h);
    }
  }
  ctx.restore();
}

// The legend at the last time that has a value in some series
function showLatest(u) {
  const xs = u.data[0];
  for (let i = xs.length - 1; i >= 0; i--) {
    if (u.data.slice(1).some(ys => ys[i] != null)) { u.setLegend({ idx: i }, false); return; }
  }
}

// One signal over time with uPlot: one line per series (machines), aligned on the times of the range query
// (x: local time). Drag to zoom, double-click to zoom out; cursors of every chart move together; the legend under
// the chart reads the values at the cursor. A refresh keeps a zoom.
function TimeChart({ name, series, height = 150, ths = [], strip = false, yr = null, compact = false }) {
  const box = useRef(null), plot = useRef(null);
  const xs = [...new Set(series.flatMap(s => s.points.map(p => p[0])))].sort((a, b) => a - b);
  const data = [xs, ...series.map(s => { const m = new Map(s.points); return xs.map(x => (m.has(x) ? scaleSignal(name, m.get(x)) : null)); })];
  const shape = series.map(s => s.label).join() + "|" + height + "|" + JSON.stringify(ths) + strip + "|" + yr + compact + lang;
  useEffect(() => {
    if (!box.current || !window.uPlot) return;
    const axis = { stroke: css("--muted"), grid: { stroke: css("--line"), width: 1 }, ticks: { show: false } };
    const u = new window.uPlot({
      width: box.current.clientWidth || 320, height,
      cursor: { sync: { key: "tasukeai" }, points: { size: 8 } },
      // the bounds stay in view, so a line far from the data is still drawn
      scales: { y: { range: (_, lo, hi) => {
        const vs = [...(yr || [lo, hi]), ...ths.map(th => scaleSignal(name, th.v))].filter(Number.isFinite);
        let a = Math.min(...vs), b = Math.max(...vs);
        if (a === b) { a -= 1; b += 1; }
        const pad = (b - a) * 0.08;
        return [a - pad, b + pad];
      } } },
      hooks: {
        draw: [u => ths.length && drawThresholds(u, name, ths, strip)],
        // with the cursor away, the legend reads the latest values instead of dashes
        ready: [showLatest], setCursor: [u => u.cursor.idx == null && showLatest(u)],
      },
      legend: { show: !compact, live: true },
      axes: compact ? [{ ...axis, show: false }, { ...axis, size: 52, values: (_, ts) => ts.map(v => tick(name, v)), splits: (u, _, lo, hi) => (yr ? yr : [lo, hi]) }]
        : [axis, { ...axis, size: 52, values: (_, ts) => ts.map(v => tick(name, v)) }],
      series: [{ label: t("time"), value: (_, v) => (v == null ? "–" : new Date(v * 1000).toLocaleString()) },
        ...series.map(s => ({ label: s.label, stroke: s.color, width: 2, points: { show: false },
          value: (_, v) => (v == null ? "–" : tick(name, v) + (unitOf(name) ? " " + unitOf(name) : "")) }))],
    }, data, box.current);
    plot.current = u;
    const ro = new ResizeObserver(() => box.current && u.setSize({ width: box.current.clientWidth, height }));
    ro.observe(box.current);
    return () => { ro.disconnect(); u.destroy(); plot.current = null; };
  }, [shape]);
  useEffect(() => {
    const u = plot.current;
    if (!u || !xs.length) return;
    // zoomed in when the shown x range is narrower than the data's: keep it on a refresh
    const zoomed = u.data[0].length > 1 && (u.scales.x.min > u.data[0][0] + 1 || u.scales.x.max < u.data[0][u.data[0].length - 1] - 1);
    u.setData(data, !zoomed);
    if (u.cursor.idx == null) showLatest(u);
  });
  return html`<div ref=${box} class="chart"></div>`;
}

function ChartCard({ title, href, name, series, height, note, ths = [], strip = false, split = false, thsOf = null }) {
  const has = series.some(s => s.points.length > 1);
  let body;
  if (!has) body = html`<p class="empty small">${note || t("noHistory")}</p>`;
  else if (split && series.length > 1) {
    // small multiples: one row per machine, the same y range on every row, so rows compare by height
    const vs = series.flatMap(s => s.points.map(p => scaleSignal(name, p[1])));
    const yr = [Math.min(...vs), Math.max(...vs)];
    const rowH = Math.max(46, Math.round((height || 150) / series.length));
    body = html`<div class="sm">${series.map(s => { const last = s.points.length ? s.points[s.points.length - 1][1] : null;
      return html`<div class="sm-row"><div class="sm-name"><span><span class="sw" style=${"background:" + s.color}></span>${s.label}</span>
        <span class="num">${fmtSignal(name, last)}</span></div>
        <${TimeChart} name=${name} series=${[s]} height=${rowH} ths=${thsOf ? thsOf(s.label) : ths} yr=${yr} compact=${true} /></div>`; })}</div>`;
  } else body = html`<${TimeChart} name=${name} series=${series} height=${height} ths=${ths} strip=${strip} />`;
  return html`<div class="card chart-card"><div class="card-head">
      ${href ? html`<a href=${href}><b>${title}</b></a>` : html`<b>${title}</b>`}<span class="muted">${unitOf(name)}</span></div>
    ${body}
    ${ths.length ? html`<ul class="ths">${ths.map(th => html`<li><span class="th-mark"></span><b>${th.kind === "min" ? "≥" : "≤"} ${fmtSignal(name, th.v)}</b>
      <span class="muted">${th.jobs ? th.jobs.join(", ") : t("everyJob")}${th.machine ? " · " + th.machine : ""}</span>${th.because ? html` <span>${th.because}</span>` : null}</li>`)}</ul>` : null}</div>`;
}

// #signals: every signal, each machine a line; #signals/<name>: one signal, larger
let layout = storageGet("tasukeai.layout") === "split" ? "split" : "overlay";
function LayoutPicker({ value, onChange }) {
  return html`<div class="seg" role="group" aria-label=${t("layout")}>${["overlay", "split"].map(k =>
    html`<button class=${k === value ? "on" : ""} aria-pressed=${k === value} onClick=${() => { layout = k; storageSet("tasukeai.layout", k); onChange(k); }}>${t("layout_" + k)}</button>`)}</div>`;
}

function Signals({ d, id }) {
  const names = machineNames(d);
  const [r, setR] = useState(range);
  const [lay, setLay] = useState(layout);
  const h = useHistory(names, r, r <= 3600 ? 30000 : 120000);
  if (!h.data) return html`<${RangePicker} value=${r} onChange=${setR} /><p class="muted">${t("loading")}</p>`;
  const signals = [...new Set(Object.keys(h.data).map(k => k.split("|")[1]))].sort();
  const seriesOf = s => names.filter(m => h.data[m + "|" + s]).map(m => ({ label: m, color: colorOf(d, m), points: h.data[m + "|" + s] }));
  const checks = [...new Set(h.none.map(x => x.signal))].sort();
  return html`
    <div class="toolbar"><${RangePicker} value=${r} onChange=${setR} /><${LayoutPicker} value=${lay} onChange=${setLay} /><span class="help">${t("chartHelp")}</span></div>
    ${id ? html`<${ChartCard} title=${id} name=${id} series=${seriesOf(id)} height=${360} ths=${thresholdsFor(d, id, null)} split=${lay === "split"} thsOf=${m => thresholdsFor(d, id, m)} />
        <p><a href="#signals">← ${t("allSignals")}</a></p>`
      : html`<div class="cards charts">${signals.map(s => html`<${ChartCard} title=${s} href=${"#signals/" + enc(s)} name=${s} series=${seriesOf(s)} ths=${thresholdsFor(d, s, null)} split=${lay === "split"} thsOf=${m => thresholdsFor(d, s, m)} />`)}</div>`}
    ${checks.length && !id ? html`<p class="help">${t("checksNoHistory")}: ${checks.join(", ")}</p>` : null}
    ${h.errors.length ? html`<details class="errors"><summary>${t("errorsN", h.errors.length)}</summary><ul>${h.errors.map(e => html`<li>${e}</li>`)}</ul></details>` : null}`;
}

function MachineCharts({ d, name }) {
  const [r, setR] = useState(range);
  const h = useHistory([name], r, r <= 3600 ? 30000 : 120000);
  const sigs = Object.keys(machineState(d, name).sig).sort();
  const none = new Set(h.none.map(x => x.signal));
  return html`<div class="toolbar"><${RangePicker} value=${r} onChange=${setR} /><span class="help">${t("chartHelp")}</span></div>
    ${!h.data ? html`<p class="muted">${t("loading")}</p>` : html`<div class="cards charts">${sigs.map(s => html`<${ChartCard} title=${s}
      href=${"#signals/" + enc(s)} name=${s} series=${h.data[name + "|" + s] ? [{ label: name, color: colorOf(d, name), points: h.data[name + "|" + s] }] : []}
      note=${none.has(s) ? t("checkNoHistory") : t("noHistory")} ths=${thresholdsFor(d, s, name)} strip=${true} />`)}</div>`}
    <p class="help">${t("stripHelp")}</p>`;
}

function MachineDetail({ d, name }) {
  if (!(d.m.snapshot || {})[name]) return html`<p class="empty">${t("unknown")}: ${name}</p>`;
  const s = machineState(d, name);
  return html`
    <p><${Badge} state=${s.state} /> <span class="muted">${t("canTake")}:</span> ${s.can.length ? s.can.map(j => html`<span class="chip ok">${jLink(j)}</span>`) : html`<span class="muted">${t("nothing")}</span>`}</p>
    <h2>${t("signalsTitle")}</h2>
    <${MachineCharts} d=${d} name=${name} />
    <h2>${t("byJob")}</h2>
    <${Table} head=${[t("job"), t("mode"), t("reasons")]} empty="" rows=${d.jobs.map(j => {
      const a = d.assess[j.name];
      const u = a?.usable.find(x => x.machine === name);
      const r = a?.rejected.find(x => x.machine === name);
      return html`<tr><td>${jLink(j.name)}</td><td class="muted">${j.mode}</td><td class="wrap">${!a ? t("couldNotAssess")
        : u ? html`<span class="chip ok">${t("usableOf")}</span>` : r ? r.reasons.map(x => html`<div>${x}</div>`) : "–"}</td></tr>`;
    })} />
    <h2>${t("leasesHere")}</h2>
    <${Table} head=${leaseHead()} rows=${LeaseRows(d, s.leases)} empty=${t("noLeases")} />
    <h2>${t("holdsHere")}</h2>
    <${Table} head=${holdHead()} rows=${HoldRows(d, s.holds)} empty=${t("noHolds")} />`;
}

// ---------- timeline (GET /events, drawn with Observable Plot) ----------

function useEvents(seconds, every) {
  const [st, set] = useState(null);
  useEffect(() => {
    let alive = true;
    const go = () => get(`events?seconds=${seconds}`).then(v => alive && set(v), e => alive && set(x => ({ ...(x || {}), error: e.message })));
    go();
    const id = setInterval(go, every);
    return () => { alive = false; clearInterval(id); };
  }, [seconds]);
  return st;
}

// Spans from the events: a lease from taken to released, revoked or run out (or its `until` while it lasts); a hold
// from set to ended or run out (or now); usable / not usable from one change to the next (or now). A span begun before
// the range starts at the range's start; one with no start in the events (begun before they were kept) is left out.
function spans(ev, from) {
  const now = ev.now, leases = new Map(), holds = new Map(), usable = new Map(), out = { leases: [], holds: [], usable: [] };
  const clip = (a, b) => [Math.max(a, from), Math.min(b, now)];
  for (const e of ev.events) {
    if (e.kind === "lease_taken") leases.set(e.id, e);
    else if (["lease_released", "lease_revoked", "lease_expired"].includes(e.kind) && leases.has(e.id)) {
      const b = leases.get(e.id); leases.delete(e.id);
      out.leases.push({ ...b, end: e.kind === "lease_expired" ? e.until : e.at, how: e.kind, reasons: e.reasons });
    } else if (e.kind === "hold_set") holds.set(e.id, e);
    else if (["hold_ended", "hold_expired"].includes(e.kind) && holds.has(e.id)) {
      const b = holds.get(e.id); holds.delete(e.id);
      out.holds.push({ ...b, end: e.kind === "hold_expired" ? e.until : e.at, how: e.kind });
    } else if (e.kind === "usable" || e.kind === "unusable") {
      const k = e.job + "|" + e.machine, b = usable.get(k);
      if (b) out.usable.push({ ...b, end: e.at });
      usable.set(k, e);
    }
  }
  for (const b of leases.values()) out.leases.push({ ...b, end: Math.min(b.until, now), how: "open" });
  for (const b of holds.values()) out.holds.push({ ...b, end: b.until ? Math.min(b.until, now) : now, how: "open" });
  for (const b of usable.values()) out.usable.push({ ...b, end: now });
  for (const k of ["leases", "holds", "usable"]) {
    out[k] = out[k].map(x => { const [a, b] = clip(x.at, x.end); return { ...x, x1: new Date(a * 1000), x2: new Date(b * 1000) }; }).filter(x => x.x2 > x.x1);
  }
  return out;
}

// A Plot figure that is drawn again when its data or the width changes
function PlotBox({ make, deps }) {
  const box = useRef(null);
  const [w, setW] = useState(0);
  useEffect(() => {
    const ro = new ResizeObserver(() => box.current && setW(box.current.clientWidth));
    ro.observe(box.current);
    return () => ro.disconnect();
  }, []);
  useEffect(() => {
    if (!box.current || !window.Plot || !w) return;
    const fig = make(w);
    box.current.replaceChildren(fig);
    return () => fig.remove();
  }, [w, ...deps]);
  return html`<div ref=${box} class="plotbox"></div>`;
}

const fmtTime = d => d.toLocaleString();
const dur = (a, b) => { const s = (b - a) / 1000; return s < 5400 ? `${Math.round(s / 60)} min` : `${(s / 3600).toFixed(1)} h`; };

function Timeline({ d }) {
  const [r, setR] = useState(Math.min(range, 604800));
  const ev = useEvents(r, r <= 3600 ? 15000 : 60000);
  if (!ev || !ev.events) return html`<${RangePicker} value=${r} onChange=${setR} /><p class="muted">${ev?.error || t("loading")}</p>`;
  const from = ev.now - r, sp = spans(ev, from);
  const x = { type: "time", domain: [new Date(from * 1000), new Date(ev.now * 1000)], label: null, grid: true };
  const names = machineNames(d);
  const jobs = d.jobs.map(j => j.name);
  // a job's color follows the job (its place in the configuration), as a machine's does on the charts; past the
  // eight slots, grey (never a slot used again)
  const jobColor = { domain: jobs, range: jobs.map((_, i) => (i < 8 ? css(`--s${i + 1}`) : css("--muted"))) };
  const lanes = names.flatMap(m => [m + " · " + t("leases"), m + " · " + t("holds")]);
  const rows = [...sp.leases, ...sp.holds];
  const tipLease = l => [`${l.machine} · ${l.job}`, `${fmtTime(l.x1)} – ${fmtTime(l.x2)} (${dur(l.x1, l.x2)})`, t("how_" + l.how), ...(l.reasons || [])].join("\n");
  const tipHold = h => [`${h.machine} · ${h.job || t("everyJob")}`, `${fmtTime(h.x1)} – ${fmtTime(h.x2)} (${dur(h.x1, h.x2)})`, h.note || ""].filter(Boolean).join("\n");
  const tipUse = u => [`${u.job} @ ${u.machine}: ${t(u.kind === "usable" ? "usable" : "rejected")}`, `${fmtTime(u.x1)} – ${fmtTime(u.x2)} (${dur(u.x1, u.x2)})`, ...(u.reasons || [])].join("\n");
  const bad = css("--bad"), muted = css("--line"), good = css("--free");
  return html`
    <div class="toolbar"><${RangePicker} value=${r} onChange=${setR} /><span class="help">${t("timelineHelp")}</span></div>
    <h2>${t("leases")} · ${t("holds")}</h2>
    ${rows.length ? html`<${PlotBox} deps=${[ev, r, lang]} make=${w => window.Plot.plot({
      width: w, height: 40 + lanes.length * 26, marginLeft: 130, style: { background: "transparent", color: css("--fg"), fontSize: "12px" },
      x, y: { domain: lanes, label: null }, color: { ...jobColor, legend: true },
      marks: [
        window.Plot.barX(sp.holds.map(h => ({ ...h, lane: h.machine + " · " + t("holds") })), { x1: "x1", x2: "x2", y: "lane", fill: bad, fillOpacity: 0.55, inset: 2, rx: 3, title: tipHold, tip: true }),
        window.Plot.barX(sp.leases.map(l => ({ ...l, lane: l.machine + " · " + t("leases") })), { x1: "x1", x2: "x2", y: "lane", fill: "job", inset: 2, rx: 3, title: tipLease, tip: true }),
        window.Plot.dot(sp.leases.filter(l => l.how === "lease_revoked"), { x: "x2", y: l => l.machine + " · " + t("leases"), r: 4, fill: bad, stroke: css("--panel"), strokeWidth: 2, title: tipLease }),
        window.Plot.ruleX([new Date(ev.now * 1000)], { stroke: css("--muted"), strokeDasharray: "3,3" }),
      ],
    })} />` : html`<p class="empty">${t("noSpans")}</p>`}
    <h2>${t("usableOverTime")}</h2>
    <p class="help">${t("heatHelp")}</p>
    ${sp.usable.length ? html`<${PlotBox} deps=${[ev, r, lang]} make=${w => window.Plot.plot({
      width: w, height: 30 + names.length * (jobs.length * 16 + 26), marginLeft: 100, style: { background: "transparent", color: css("--fg"), fontSize: "12px" },
      x, y: { domain: jobs, label: null }, fy: { domain: names, label: null }, marginRight: 60,
      color: { domain: ["usable", "unusable"], range: [good, muted], legend: true, tickFormat: k => t(k === "usable" ? "usable" : "rejected") },
      marks: [
        window.Plot.barX(sp.usable, { x1: "x1", x2: "x2", y: "job", fy: "machine", fill: "kind", inset: 1, title: tipUse, tip: true }),
        window.Plot.ruleX([new Date(ev.now * 1000)], { stroke: css("--muted"), strokeDasharray: "3,3" }),
      ],
    })} />` : html`<p class="empty">${t("noSpans")}</p>`}
    <p class="help">${t("eventsKept", ev.events.length, new Date(ev.since * 1000).toLocaleString())}</p>`;
}

// ---------- the frame: header, side menu, footer ----------

const NAV = [["g_now", ["overview", "jobs", "machines", "signals"]], ["g_records", ["timeline", "leases", "holds"]]];
const PAGES = ["overview", "jobs", "machines", "signals", "timeline", "leases", "holds"];

function route() {
  const p = location.hash.replace(/^#\/?/, "").split("/");
  return { name: PAGES.includes(p[0]) ? p[0] : "overview", id: p[1] ? decodeURIComponent(p[1]) : null };
}

function KeyForm({ onKey }) {
  const [v, setV] = useState("");
  return html`<form class="keyform" onSubmit=${e => { e.preventDefault(); onKey(v.trim()); setV(""); }}>
    <p>${t("keyNeeded")}</p>
    <input type="password" autocomplete="off" placeholder=${t("keyPlaceholder")} value=${v} onInput=${e => setV(e.target.value)} />
    <button>${t("use")}</button></form>`;
}

function Footer({ d }) {
  if (!d) return html`<footer class="foot"></footer>`;
  const st = machineNames(d).map(n => machineState(d, n).state);
  const n = s => st.filter(x => x === s).length;
  const errs = (d.m.errors || []).length;
  return html`<footer class="foot">
    <span><span class="dot st-free"></span>${t("countFree")} ${n("free")}</span>
    <span><span class="dot st-leased"></span>${t("countLeased")} ${n("leased")}</span>
    <span><span class="dot st-held"></span>${t("countHeld")} ${n("held")}</span>
    <span><span class="dot st-down"></span>${t("countDown")} ${n("down") + n("nodata")}</span>
    <span class="grow"></span>
    <span>${t("leases")} ${d.leases.length} · ${t("holds")} ${d.holds.length}</span>
    ${errs ? html`<a class="warn" href="#machines">${t("errorsN", errs)}</a>` : null}
  </footer>`;
}

function App() {
  const [r, setR] = useState(route());
  const [, setLang] = useState(lang);
  const [auto, setAuto] = useState(storageGet("tasukeai.auto") !== "0");
  const [s, setS] = useState({ d: null, error: null, auth: false, at: null });

  const go = () => loadAll().then(d => setS({ d, error: null, auth: false, at: new Date() }),
    e => setS(x => ({ ...x, error: e.message, auth: !!e.auth })));
  useEffect(() => { const f = () => setR(route()); addEventListener("hashchange", f); return () => removeEventListener("hashchange", f); }, []);
  useEffect(() => { go(); }, []);
  useEffect(() => { if (!auto) return; const id = setInterval(go, 5000); return () => clearInterval(id); }, [auto]);
  useEffect(() => { document.documentElement.lang = lang; document.title = "tasukeai · " + t(r.name) + (r.id ? " · " + r.id : ""); });

  const where = t(r.name) + (r.id ? " · " + r.id : "");
  const d = s.d;
  let body = html`<p class="muted">${t("loading")}</p>`;
  if (d) {
    if (r.name === "overview") body = html`<${Overview} d=${d} />`;
    else if (r.name === "jobs") body = r.id ? html`<${JobDetail} d=${d} name=${r.id} />` : html`<${Jobs} d=${d} />`;
    else if (r.name === "machines") body = r.id ? html`<${MachineDetail} d=${d} name=${r.id} />` : html`<${Machines} d=${d} />`;
    else if (r.name === "signals") body = html`<${Signals} d=${d} id=${r.id} key=${r.id || ""} />`;
    else if (r.name === "timeline") body = html`<${Timeline} d=${d} />`;
    else if (r.name === "leases") body = html`<${Table} head=${leaseHead()} rows=${LeaseRows(d, d.leases)} empty=${t("noLeases")} />`;
    else if (r.name === "holds") body = html`<${Table} head=${holdHead()} rows=${HoldRows(d, d.holds)} empty=${t("noHolds")} />`;
  }
  return html`
    <header class="top">
      <a class="brand" href="#overview"><img src="ui/icon.svg" alt="" width="28" height="28" />tasukeai</a>
      <span class="where">${where}</span>
      <div class="settings">
        <label><input type="checkbox" checked=${auto} onChange=${e => { setAuto(e.target.checked); storageSet("tasukeai.auto", e.target.checked ? "1" : "0"); }} /> ${t("refresh")}</label>
        <label>${t("lang")} <select value=${lang} onChange=${e => { lang = e.target.value; storageSet("tasukeai.lang", lang); setLang(lang); }}>
          <option value="ja">日本語</option><option value="en">English</option></select></label>
        <span class=${s.error ? "warn" : ""}>${s.error || (s.at ? `${t("updated")} ${s.at.toLocaleTimeString()}` : t("loading"))}</span>
      </div>
    </header>
    <div class="shell">
      <aside><nav>${NAV.map(([g, pages]) => html`<div class="group">${t(g)}</div>
        ${pages.map(p => html`<a href=${"#" + p} class=${p === r.name ? "on" : ""}>${t(p)}</a>`)}`)}</nav></aside>
      <main>
        ${s.auth ? html`<${KeyForm} onKey=${k => { typed = k; try { sessionStorage.setItem(KEY, k); } catch { /* memory only */ } go(); }} />` : null}
        ${body}
      </main>
    </div>
    <${Footer} d=${d} />`;
}

const root = document.getElementById("root");
root.textContent = ""; // the "loading…" shown until this script runs
render(html`<${App} />`, root);
