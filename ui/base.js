// Shared pieces. Agent text is untrusted, so it only ever goes in as text nodes.

export function h(tag, props, ...children) {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(props || {})) {
    if (v == null || v === false) continue;
    if (k.startsWith("on")) el.addEventListener(k.slice(2), v);
    else if (k === "style") for (const [p, x] of Object.entries(v)) el.style.setProperty(p, x);
    else if (k === "title") { if (v) el.dataset.tip = v; }
    else if (k in el && k !== "list") el[k] = v;
    else el.setAttribute(k, v === true ? "" : v);
  }
  el.append(...children.flat(Infinity).filter((c) => c != null && c !== false).map((c) => (c instanceof Node ? c : String(c))));
  return el;
}

const PATHS = {
  grid: "M4 4h6v6H4zM14 4h6v6h-6zM4 14h6v6H4zM14 14h6v6h-6z",
  bell: "M6 9a6 6 0 0 1 12 0c0 6 2 7 2 7H4s2-1 2-7M10 20a2 2 0 0 0 4 0",
  belloff: "M6 9a6 6 0 0 1 9-5M18 9c0 6 2 7 2 7H8M10 20a2 2 0 0 0 4 0M3 3l18 18",
  chart: "M5 20v-7M12 20V5M19 20v-11",
  gear: "M4 7h9M17 7h3M4 17h3M11 17h9M15 5v4M9 15v4",
  shield: "M12 3l8 3v6c0 5-3.5 8-8 9-4.5-1-8-4-8-9V6zM12 8v5M12 16v.01",
  question: "M9 9a3 3 0 1 1 4.5 2.6c-1 .6-1.5 1.2-1.5 2.4M12 17.5v.01M12 3a9 9 0 1 0 0 18 9 9 0 0 0 0-18",
  alert: "M12 4l9 16H3zM12 10v4M12 17v.01",
  check: "M5 12.5l4.5 4.5L19 7.5",
  spark: "M12 3v4M12 17v4M3 12h4M17 12h4M6 6l2.5 2.5M15.5 15.5L18 18M18 6l-2.5 2.5M8.5 15.5L6 18",
  pause: "M9 6v12M15 6v12",
  power: "M12 3.5V12M7.5 6.5a7.5 7.5 0 1 0 9 0",
  mute: "M3 3l18 18M8 5.2A5.5 5.5 0 0 1 17.500 10c0 2 .5 3.800 1.300 5.200M6.600 8.700 6.500 10c0 4-1 5.500-2 7h12.500M10 20.500h4",
  moon: "M19 14a8 8 0 1 1-9-10 6.5 6.5 0 0 0 9 10",
  eye: "M2.5 12S6 5.5 12 5.5 21.5 12 21.5 12 18 18.5 12 18.5 2.5 12 2.5 12M12 9.5a2.5 2.5 0 1 0 0 5 2.5 2.5 0 0 0 0-5",
  hide: "M3 3l18 18M10 5.7A9 9 0 0 1 12 5.5c6 0 9.5 6.5 9.5 6.5a17 17 0 0 1-3 3.7M6.5 7.3A17 17 0 0 0 2.5 12S6 18.5 12 18.5a9 9 0 0 0 4-1M10 10.3a2.5 2.5 0 0 0 3.6 3.5",
  pencil: "M4 20l1-4L16 5l3 3L8 19z",
  terminal: "M4 6l6 6-6 6M12 18h8",
  globe: "M12 3a9 9 0 1 0 0 18 9 9 0 0 0 0-18M3 12h18M12 3c3 3 3 15 0 18M12 3c-3 3-3 15 0 18",
  branch: "M6 4v16M6 14c8 0 11-2 11-7M17 4a1.5 1.5 0 1 0 0 3 1.5 1.5 0 0 0 0-3",
  agents: "M12 4v5M12 9H6v6M12 9h6v6M4 15h4v4H4zM16 15h4v4h-4z",
  user: "M12 4a4 4 0 1 0 0 8 4 4 0 0 0 0-8M4.5 20c.5-4 3.5-6 7.5-6s7 2 7.5 6",
  book: "M5 4h12a2 2 0 0 1 2 2v14H7a2 2 0 0 1-2-2zM5 17a2 2 0 0 1 2-2h12",
  layers: "M12 4l9 5-9 5-9-5zM3 14l9 5 9-5",
  dot: "M12 9a3 3 0 1 0 0 6 3 3 0 0 0 0-6",
  x: "M6 6l12 12M18 6L6 18",
  target: "M12 4a8 8 0 1 0 0 16 8 8 0 0 0 0-16M12 9a3 3 0 1 0 0 6 3 3 0 0 0 0-6",
  plus: "M12 5v14M5 12h14",
  minus: "M5 12h14",
  sidebar: "M4 5h16v14H4zM9.500 5v14",
  tree: "M4 4h6v4H4zM14 10h6v4h-6zM14 17h6v4h-6zM7 8v11h7M7 12h7",
  unfold: "M7 9l5-5 5 5M7 15l5 5 5-5",
  refold: "M7 4l5 5 5-5M7 20l5-5 5 5",
  fit: "M4 9V4h5M20 9V4h-5M4 15v5h5M20 15v5h-5",
  chevron: "M9 6l6 6-6 6",
  pin: "M9 4h6l-1 6 3.500 3.500H6.500L10 10zM12 13.500V20",
  wide: "M14 4h6v6M10 20H4v-6M20 4l-7 7M4 20l7-7",
  clock: "M12 4a8 8 0 1 0 0 16 8 8 0 0 0 0-16M12 8v4l3 2",
  note: "M5 4h14v10l-6 6H5zM19 14h-6v6",
  archive: "M4 5h16v4H4zM6 9v10h12V9M10 13h4",
  download: "M12 4v11M7 11l5 5 5-5M5 20h14",
  drop: "M12 3.5s6 6 6 10.5a6 6 0 0 1-12 0c0-4.5 6-10.5 6-10.5",
  copy: "M9 9h11v11H9zM5 15H4V4h11v1",
  trash: "M5 7h14M10 7V4h4v3M7 7l1 13h8l1-13",
  list: "M9 6h11M9 12h11M9 18h11M4.5 6v.01M4.5 12v.01M4.5 18v.01",
  line: "M3 12h4M11 12h2M17 12h4M9 10a2 2 0 1 0 0 4 2 2 0 0 0 0-4M15 10a2 2 0 1 0 0 4 2 2 0 0 0 0-4",
  folder: "M3 6h6l2 2h10v11H3z",
  undo: "M9 6L4 11l5 5M4 11h10a6 6 0 0 1 6 6v1",
  move: "M12 3v18M3 12h18M9 6l3-3 3 3M9 18l3 3 3-3M6 9l-3 3 3 3M18 9l3 3-3 3",
  refresh: "M19 12a7 7 0 1 1-2-5M19 4v4h-4",
  filter: "M4 6h16M7 12h10M10 18h4",
  machine: "M4 5h16v11H4zM9 20h6M12 16v4",
  away: "M4 5h16v11H4zM9 20h6M12 16v4M3 3l18 18",
};
// By harness. One color, because on the map color says what needs you. From Lobe Icons (MIT license); the marks belong to their owners.
const LOGOS = {
  "claude-code": "M20.998 10.949H24v3.102h-3v3.028h-1.487V20H18v-2.921h-1.487V20H15v-2.921H9V20H7.488v-2.921H6V20H4.487v-2.921H3V14.05H0V10.95h3V5h17.998v5.949zM6 10.949h1.488V8.102H6v2.847zm10.51 0H18V8.102h-1.49v2.847z",
  codex: "M8.086.457a6.105 6.105 0 013.046-.415c1.333.153 2.521.72 3.564 1.7a.117.117 0 00.107.029c1.408-.346 2.762-.224 4.061.366l.063.03.154.076c1.357.703 2.33 1.77 2.918 3.198.278.679.418 1.388.421 2.126a5.655 5.655 0 01-.18 1.631.167.167 0 00.04.155 5.982 5.982 0 011.578 2.891c.385 1.901-.01 3.615-1.183 5.14l-.182.22a6.063 6.063 0 01-2.934 1.851.162.162 0 00-.108.102c-.255.736-.511 1.364-.987 1.992-1.199 1.582-2.962 2.462-4.948 2.451-1.583-.008-2.986-.587-4.21-1.736a.145.145 0 00-.14-.032c-.518.167-1.04.191-1.604.185a5.924 5.924 0 01-2.595-.622 6.058 6.058 0 01-2.146-1.781c-.203-.269-.404-.522-.551-.821a7.74 7.74 0 01-.495-1.283 6.11 6.11 0 01-.017-3.064.166.166 0 00.008-.074.115.115 0 00-.037-.064 5.958 5.958 0 01-1.38-2.202 5.196 5.196 0 01-.333-1.589 6.915 6.915 0 01.188-2.132c.45-1.484 1.309-2.648 2.577-3.493.282-.188.55-.334.802-.438.286-.12.573-.22.861-.304a.129.129 0 00.087-.087A6.016 6.016 0 015.635 2.31C6.315 1.464 7.132.846 8.086.457zm-.804 7.85a.848.848 0 00-1.473.842l1.694 2.965-1.688 2.848a.849.849 0 001.46.864l1.94-3.272a.849.849 0 00.007-.854l-1.94-3.393zm5.446 6.24a.849.849 0 000 1.695h4.848a.849.849 0 000-1.696h-4.848z",
};
export function icon(name, className = "") {
  const ns = "http://www.w3.org/2000/svg";
  const svg = document.createElementNS(ns, "svg");
  svg.setAttribute("viewBox", "0 0 24 24");
  svg.setAttribute("class", "icon " + className);
  svg.setAttribute("aria-hidden", "true");
  const p = document.createElementNS(ns, "path");
  p.setAttribute("d", name[0] === "M" ? name : LOGOS[name] || PATHS[name] || PATHS.dot);
  svg.append(p);
  // Redraws replace every icon, so one that spins picks up where the clock says it should be.
  if (name === "spark") svg.style.animationDelay = `-${Date.now() % 5000}ms`;
  return svg;
}

const token = (() => {
  const m = location.hash.match(/^#token=([0-9a-f]+)/);
  if (m) {
    localStorage.setItem("token", m[1]);
    history.replaceState(null, "", "/#/");
  }
  return localStorage.getItem("token") || "";
})();
export const auth = { Authorization: "Bearer " + token };

export async function api(path, body, method = body === undefined ? "GET" : "POST") {
  const r = await fetch("/api/v1" + path, {
    method,
    headers: body === undefined ? auth : { ...auth, "Content-Type": "application/json" },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const v = await r.json();
  if (!r.ok) throw Object.assign(new Error(v.error || r.statusText), { status: r.status });
  return v;
}

// Everything the user can name, focus or move has a key: "project:1", "group:2" or "session:abc".
const names = new Map();
export function setNames({ projects, groups }) {
  names.clear();
  for (const x of [...projects, ...groups]) names.set(x.key, x);
}
/** Where the user put a project on the map, or null if it is arranged automatically. */
export const position = (key) => names.get(key)?.at || null;
export const known = (key) => names.has(key);
/** Where sessions without a project are. It cannot be named, focused or moved. */
export const UNSORTED = "unsorted";
/** The user's name for a project or group, or "Project N". */
export const name = (key) => names.get(key)?.name || (key === UNSORTED ? "Unsorted" : "No project");
/** A project the user made, which stays while it is empty. */
export const kept = (key) => !!names.get(key)?.kept;
export const renamed = (key) => !!names.get(key)?.renamed;
/** Every folder its sessions were started in, with how many: { path, sessions }. */
export const folders = (key) => names.get(key)?.folders || [];
/** A project's folders in a few characters: the name of the only one, if it says more than the project's name, or a count. */
export const folder = (key) => {
  if (kindOf(key) === "group") return "";
  const all = folders(key);
  if (all.length > 1) return `${all.length} folders`;
  const f = (all[0]?.path || "").split("/").filter(Boolean).pop() || "";
  return f === name(key) ? "" : f;
};
/** The user's tint for a project or group, or null. A session has its own in `color`. */
export const colorOf = (key) => names.get(key)?.color || null;
export const description = (key) => names.get(key)?.description || "";
/** How many sessions it has, the older ones included. */
export const size = (key) => names.get(key)?.sessions || 0;
/** What to say about a session on hover: the full request if `shown` cuts it short, and where it was started. */
// Which agent a session runs in.
let agents = {};
export const setAgents = (kinds) => { agents = kinds; };
export const agentName = (n) => agents[n.harness]?.name || n.harness;
/** Its logo, or its name if there is none. With `full`, both. */
export const agentMark = (n, full) => {
  const logo = Object.hasOwn(LOGOS, n.harness);
  return h("span", { className: "agent-mark", title: full ? "" : `Runs in ${agentName(n)}` }, logo && icon(n.harness, "logo-mark"), (full || !logo) && h("span", {}, agentName(n)));
};
export const sessionTip = (n, shown) => [n.goal && shown !== n.goal.trim() && n.goal, n.cwd && `Started in ${n.cwd}`].filter(Boolean).join("\n\n");

// The machines with sessions here, this one first. What a session's id starts with says which one it is on.
let machines = [];
export const setMachines = (all) => { machines = all; };
export const machineOf = (id) => machines.find((m) => m.key && id.startsWith(m.key)) || machines[0] || { key: "", name: "this machine", up: true };
/** The machine's name, or nothing while there is only one. */
export const where = (id) => (machineOf(id).key || machines.some((m) => m.key && !m.removed)) && machineOf(id).name;
/** " on <machine>" for a session that is not on this one. */
export const elsewhere = (id) => { const m = machineOf(id); return m.key ? ` on ${m.name}` : ""; };
/** Why there is no terminal here, for a session that has not ended. */
export const noTerminal = (id) => { const m = machineOf(id); return !m.up ? `Its terminal is on ${m.name}, which is not connected.` : `No live terminal. Start the agent in herdr or tmux${elsewhere(id)} to use it here.`; };
export const lastSeen = (m) => (m.seen ? ` Last heard from ${since(m.seen)}.` : "");
export const machineMark = (id) => {
  const m = machineOf(id);
  return where(id) && h("span", { className: "machine", title: m.up ? `Runs on ${m.name}` : `${m.name} is not connected, so this is how it was.${lastSeen(m)}` }, icon(m.up ? "machine" : "away"), h("span", {}, m.up ? m.name : `${m.name}, last known`));
};
export const kindOf = (key) => key.split(":")[0];
export const keysOf = (n) => ({ session: "session:" + n.session_id, group: n.group ? "group:" + n.group : null, project: n.project ? "project:" + n.project : UNSORTED });
export const inside = (key, n) => Object.values(keysOf(n)).includes(key);
/** Whether the focus leaves a session alone. Without a focus, nothing is held back. */
export const inFocus = (focus, n) => !focus.length || focus.some((key) => inside(key, n));
/** A session's name: the user's own, or the start of its first prompt. */
export const label = (n, max = 80) => n.name || brief(n.goal, max) || "New session";
export const placeUrl = (key) => `#/${kindOf(key)[0]}/${key.split(":")[1]}`;

/** Swaps an element for a text box until the user is done. */
export function renameIn(el, key, value, fallback, done) {
  let over = false;
  const close = async (save) => {
    if (over) return;
    over = true;
    const text = input.value.trim();
    input.replaceWith(el);
    if (save && text !== value) await api("/names", { key, name: text }).catch(() => {});
    done();
  };
  const input = h("input", { className: "rename", value, placeholder: fallback, maxLength: 60, "aria-label": `New name for this ${kindOf(key)}`, onblur: () => close(true),
    onkeydown: (e) => { if (e.key === "Enter") close(true); else if (e.key === "Escape") close(false); else return; e.stopPropagation(); } });
  el.replaceWith(input);
  input.focus();
  input.select();
}
export function renameButton(key, start) {
  return h("button", { className: "icon-btn", title: `Rename this ${kindOf(key)}. Leave it empty to go back to the default name`, "aria-label": `Rename this ${kindOf(key)}`, onclick: start }, icon("pencil"));
}
/** `focus` lists everything in focus, and `toggle` adds or removes this one. */
export function focusButton(key, focus, toggle) {
  const on = focus.includes(key);
  return h("button", { className: "icon-btn" + (on ? " on" : ""), "aria-pressed": String(on), title: on ? `Stop focusing on this ${kindOf(key)}` : focus.length ? `Focus on this ${kindOf(key)} too` : `Focus on this ${kindOf(key)}. Everything else is held back, except critical approvals`, "aria-label": `Focus on this ${kindOf(key)}`, onclick: () => toggle(key) }, icon("target"));
}

export const clock = (ts) => new Date(ts).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
export function ago(ts) {
  const s = Math.max(0, Math.round((Date.now() - ts) / 1000));
  if (s < 60) return "just now";
  if (s < 3600) return `${Math.floor(s / 60)} min`;
  if (s < 86400) return `${Math.floor(s / 3600)} h`;
  return `${Math.floor(s / 86400)} d`;
}
/** "just now" or "5 min ago" */
export const since = (ts) => { const t = ago(ts); return t === "just now" ? t : t + " ago"; };
export const duration = (ms) => (ms == null ? "" : ms < 1000 ? `${ms} ms` : ms < 90_000 ? `${(ms / 1000).toFixed(1)} s` : `${Math.round(ms / 60_000)} min`);
export const count = (n, word) => `${n} ${word}${n === 1 ? "" : "s"}`;
/** The first sentence, short enough for a card. The full text is always one click away. */
export function brief(text, max = 90) {
  const t = (text || "").trim().split(/\n|(?<=[.!?])\s/)[0];
  return t.length > max ? t.slice(0, max).replace(/\s+\S*$/, "") + "…" : t;
}

/** Every state a session can be in. Colour never carries the meaning alone: each has an icon and a label. */
export const STATUS = {
  approval: { label: "Needs approval", icon: "shield", tone: "ask", hint: "The agent wants to do something and is waiting for your yes or no" },
  question: { label: "Has a question", icon: "question", tone: "ask", hint: "The agent asked you something and is waiting for an answer" },
  failure: { label: "Stopped on an error", icon: "alert", tone: "bad", hint: "The turn ended because of an error, such as a rate limit" },
  finished: { label: "Ready to review", icon: "check", tone: "done", hint: "The agent finished its turn and you have not looked at the result yet" },
  working: { label: "Working", icon: "spark", tone: "busy", hint: "The agent is busy and needs nothing from you" },
  interrupted: { label: "Paused by you", icon: "pause", tone: "calm", hint: "You stopped the agent. It waits for your next prompt" },
  quiet: { label: "Idle", icon: "moon", tone: "calm", hint: "Nothing is running and nothing is waiting" },
  ended: { label: "Closed", icon: "power", tone: "calm", hint: "This session was closed" },
};
export const statusOf = (kind, level) => (kind === "approval" && level === "critical" ? { label: "Critical approval", icon: "shield", tone: "critical", hint: "The agent wants to do something that is hard to undo. Check it before you answer" } : STATUS[kind] || STATUS.quiet);

/** Groups of categories, in a fixed order so the colours always mean the same thing. */
export const DID = [
  { key: "read", label: "Read", icon: "eye", cats: ["read"] },
  { key: "changed", label: "Changed", icon: "pencil", cats: ["edit", "memory"] },
  { key: "ran", label: "Ran", icon: "terminal", cats: ["execute"] },
  { key: "remote", label: "Git and web", icon: "globe", cats: ["vcs", "network"] },
  { key: "other", label: "Other", icon: "dot", cats: ["delegate", "other", "user"] },
];

const base = (p) => (p || "").split("/").pop();
const files = (d) => base(d.path) + (d.paths ? ` and ${d.paths.length - 1} more` : "");
/** One event in a few words: an icon, a verb and the thing it acted on. */
export function describe(e) {
  const d = e.detail || {};
  const cmd = (d.command || "").split("\n")[0];
  const tool = d.tool || "";
  const what = () => {
    if (d.command != null) return ["Ran", cmd, "terminal", true];
    if (tool === "Agent" || tool === "Task" || (e.category === "delegate" && tool.endsWith("spawn_agent"))) return ["Started a subagent", d.description || "", "agents"];
    if (e.category === "edit" || e.category === "memory") return [{ Write: "Wrote", Delete: "Deleted" }[d.verb || tool] || "Edited", files(d), "pencil"];
    if (e.category === "read") return [{ Grep: "Searched", Glob: "Looked for files" }[tool] || "Read", base(d.path) || e.summary.replace(/^\S+\s?/, ""), "eye"];
    if (e.category === "network") return [tool === "WebSearch" ? "Searched the web" : "Fetched", e.summary.replace(/^\S+\s?/, ""), "globe"];
    return [e.summary, "", "dot"];
  };
  switch (e.kind) {
    case "prompt": return { icon: e.actor === "user" ? "user" : "spark", verb: e.actor === "user" ? "You" : "System", text: d.text || e.summary, mine: e.actor === "user" };
    case "tool_start": case "tool_end": case "tool_error": { const [verb, text, icon, code] = what(); return { icon, verb, text, code }; }
    case "approval_requested": { const [verb, text, , code] = what(); return { icon: "shield", verb: "Asked to " + ({ Ran: "run", Edited: "edit", Wrote: "write", Deleted: "delete", Read: "read" }[verb] || "use " + (tool || "a tool")), text, code }; }
    case "approval_resolved": return { icon: d.decision === "allowed" ? "check" : "x", verb: { allowed: "You allowed it", denied: "You denied it" }[d.decision] || "Closed without an answer", text: "", mine: e.actor === "user" };
    case "question_asked": return { icon: "question", verb: "Asked you", text: e.summary };
    case "question_answered": return { icon: "user", verb: d.decision ? "Not answered" : "You answered", text: d.decision ? "" : e.summary, mine: e.actor === "user" };
    case "turn_end": return d.outcome === "failed" ? { icon: "alert", verb: "Stopped on an error", text: brief(e.summary, 140) } : { icon: "check", verb: "Finished", text: brief(d.message || e.summary, 140) };
    case "interrupted": return { icon: "pause", verb: d.reason === "permission_denied" ? "You denied it and stopped the turn" : "Interrupted", text: "", mine: e.actor === "user" };
    case "subagent_start": return { icon: "agents", verb: "Subagent started", text: d.agent_type };
    case "subagent_stop": return { icon: "agents", verb: "Subagent finished", text: d.agent_type };
    case "context_compacted": return { icon: "layers", verb: "Context compacted", text: d.trigger === "manual" ? "by you" : "automatically" };
    case "instructions_loaded": return { icon: "book", verb: "Loaded", text: base(d.path) };
    case "session_start": return { icon: "dot", verb: "Session started", text: "" };
    case "session_end": return { icon: "power", verb: "Session closed", text: "" };
    default: return { icon: "dot", verb: e.kind.replaceAll("_", " "), text: e.summary };
  }
}

/** What an inbox item asks for, as a short headline. */
export function headline(item) {
  const e = item.event;
  if (e.detail.plan_text !== undefined) return "Wants you to approve its plan";
  if (item.kind === "approval") return e.risk.rules[0]?.why || { "Asked to run": "Wants to run a command", "Asked to edit": "Wants to edit a file", "Asked to write": "Wants to write a file", "Asked to delete": "Wants to delete a file" }[describe(e).verb] || "Wants to use " + (e.detail.tool || "a tool");
  if (item.kind === "question") return e.summary;
  if (item.kind === "failure") return "Stopped on an error";
  return item.name || brief(item.goal, 110) || "Finished its work";
}

export const sessionUrl = (id, view = "", query) => {
  const q = new URLSearchParams(query || {}).toString();
  return `#/s/${encodeURIComponent(id)}${view ? "/" + view : ""}${q ? "?" + q : ""}`;
};
export function route() {
  const [path, query] = location.hash.replace(/^#/, "").split("?");
  const parts = path.split("/").filter(Boolean).map(decodeURIComponent);
  return { parts, query: new URLSearchParams(query || ""), session: parts[0] === "s" ? parts[1] : null, place: { p: "project:", g: "group:" }[parts[0]] ? { p: "project:", g: "group:" }[parts[0]] + parts[1] : null, view: parts[2] || "" };
}
export const go = (hash) => { location.hash = hash; };

// ---------- folding ----------

export const open = new Set(); // what the user has unfolded, kept across redraws

/** A titled section that starts folded and remembers being opened. */
export function fold(key, summary, body, startOpen = false) {
  if (startOpen && !open.has("-" + key)) open.add(key);
  const el = h("details", { className: "fold", open: open.has(key) }, h("summary", {}, icon("chevron", "turn"), h("span", {}, summary)), open.has(key) && body());
  el.addEventListener("toggle", () => {
    if (el.open === open.has(key)) return;
    if (el.open) { open.add(key); open.delete("-" + key); el.append(...[body()].flat(Infinity).filter(Boolean)); }
    else { open.delete(key); open.add("-" + key); while (el.childNodes.length > 1) el.lastChild.remove(); }
    for (const b of document.querySelectorAll(".fold-all")) b.follow();
  });
  return el;
}

/** One button that opens everything in `keys`, or closes it if all of it is open. Closing also closes what is in `within`. */
export function foldAll(what, keys, within, done) {
  const all = () => keys.every((k) => open.has(k));
  const el = h("button", { className: "icon-btn fold-all", disabled: !keys.length, onclick: () => {
    const shut = all();
    for (const k of shut ? [...keys, ...within] : keys) {
      const [from, to] = shut ? [k, "-" + k] : ["-" + k, k];
      if (open.delete(from) || keys.includes(k)) open.add(to);
    }
    done();
  } });
  el.follow = () => {
    const text = all() && keys.length ? `Collapse ${what}` : `Expand ${what}`;
    el.dataset.tip = text;
    el.setAttribute("aria-label", text);
    el.replaceChildren(icon(text.startsWith("C") ? "refold" : "unfold"));
  };
  el.follow();
  return el;
}

// ---------- tooltips ----------

// Any element made with a `title` explains itself on hover or keyboard focus.
const tip = h("div", { id: "tip", role: "tooltip", hidden: true });
document.body.append(tip);
let tipFor = null;
let tipTimer;
const mouse = { x: -1, y: -1 };

function hideTip() {
  clearTimeout(tipTimer);
  tipFor?.removeAttribute("aria-describedby");
  tipFor = null;
  tip.hidden = true;
}
function showTip(el) {
  tip.textContent = el.dataset.tip;
  tip.hidden = false;
  el.setAttribute("aria-describedby", "tip");
  const [a, b] = [el.getBoundingClientRect(), tip.getBoundingClientRect()];
  const below = a.bottom + 8 + b.height < innerHeight - 8;
  tip.style.left = Math.max(8, Math.min(innerWidth - b.width - 8, a.left + a.width / 2 - b.width / 2)) + "px";
  tip.style.top = Math.max(8, below ? a.bottom + 8 : a.top - b.height - 8) + "px";
}
function aim(el, wait) {
  if (el === tipFor) return;
  hideTip();
  if (!el) return;
  tipFor = el;
  tipTimer = setTimeout(() => (el.isConnected ? showTip(el) : hideTip()), wait);
}
addEventListener("pointerover", (e) => { if (e.pointerType !== "touch" && !e.buttons) aim(e.target.closest?.("[data-tip]"), 350); });
addEventListener("pointermove", (e) => { mouse.x = e.clientX; mouse.y = e.clientY; });
addEventListener("focusin", (e) => { if (e.target.matches(":focus-visible")) aim(e.target.closest("[data-tip]"), 350); });
for (const type of ["pointerdown", "focusout", "scroll", "wheel"]) addEventListener(type, hideTip, { capture: true, passive: true });
/** After a redraw, moves the tooltip to the new copy of its element or hides it. */
export function keepTip() {
  if (!tipFor || tipFor.isConnected) return;
  const el = document.elementFromPoint(mouse.x, mouse.y)?.closest("[data-tip]");
  const same = el && !tip.hidden && el.dataset.tip === tip.textContent;
  aim(el, same ? 0 : 350);
}
