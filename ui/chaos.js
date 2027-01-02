// Chaos mode: every session's terminal at once, in tiles, with a tab for each project. Takes the place of the map.
import { agentMark, api, brief, elsewhere, h, icon, inside, keysOf, label, name, sessionUrl, statusOf, where } from "./base.js";
import { words } from "./markdown.js";
import { answering, asker, asks, controls, what } from "./requests.js";
import { Live } from "./terminal.js";

let context = {};
export const setup = (c) => { context = c; };
export const on = () => localStorage.getItem("mode") === "chaos";

const root = h("div", { id: "chaos", hidden: true });
document.getElementById("canvas").after(root);
const bar = h("nav", { className: "chaos-tabs", "aria-label": "Projects" });
const grid = h("div", { className: "tiles" });
root.append(bar, grid);

let tab = ""; // the key of a project, or "unsorted"
let pane = ""; // the session that has the keys
let big = ""; // the session that fills the tab
let prefix = false; // Ctrl+B was pressed, so the next key is for Switchboard
let last = { tabs: [], list: [] };
const panes = new Map(); // by session

/** Ctrl+B, then a key, as in tmux and herdr. Everything else goes to the agent. */
function keys(e) {
  if (e.type !== "keydown") return prefix && e.type === "keypress";
  if (["Control", "Shift", "Alt", "Meta"].includes(e.key)) return false;
  const start = e.ctrlKey && !e.metaKey && !e.altKey && e.key.toLowerCase() === "b";
  if (!prefix) {
    if (start) waiting(true);
    return start;
  }
  waiting(false);
  if (start) return false; // twice sends it to the agent
  const { tabs, list } = last;
  const turn = (all, now, by) => all[(all.indexOf(now) + by + all.length) % all.length];
  const ids = list.map((n) => n.session_id);
  if (/^[1-9]$/.test(e.key) && tabs[e.key - 1]) select(tabs[e.key - 1]);
  else if (e.key === "n" || e.key === "p") select(turn(tabs, tab, e.key === "n" ? 1 : -1));
  else if (e.key === "o") choose(turn(ids, pane, 1));
  else if (e.key.startsWith("Arrow")) beside(e.key.slice(5));
  else if (e.key === "z") enlarge(pane);
  return true;
}
function waiting(yes) { prefix = yes; root.classList.toggle("prefix", yes); }
// When no terminal has the keys, for example right after an answer.
addEventListener("keydown", (e) => { if (on() && !root.hidden && !e.target.closest?.(".term, input, textarea") && (prefix || (e.ctrlKey && e.key === "b")) && keys(e)) e.preventDefault(); });

function beside(way) {
  const from = panes.get(pane)?.el.getBoundingClientRect();
  if (!from) return;
  const [dx, dy] = { Left: [-1, 0], Right: [1, 0], Up: [0, -1], Down: [0, 1] }[way];
  const mid = (r) => [r.left + r.width / 2, r.top + r.height / 2], [x, y] = mid(from);
  const far = [...panes].filter(([id]) => id !== pane).map(([id, p]) => { const [a, b] = mid(p.el.getBoundingClientRect()); return { id, along: (a - x) * dx + (b - y) * dy, off: Math.abs((a - x) * dy) + Math.abs((b - y) * dx) }; }).filter((p) => p.along > 8);
  const next = far.sort((a, b) => a.along + a.off * 3 - b.along - b.off * 3)[0];
  if (next) choose(next.id);
}
function choose(id) {
  if (!id) return;
  if (big && big !== id) big = id;
  if (pane !== id) context.active(id);
  pane = id;
  paint();
  panes.get(id)?.live?.focus();
}
function enlarge(id) { big = big === id ? "" : id; pane = id || pane; paint(); panes.get(pane)?.live?.focus(); }
async function select(key) {
  if (!key || key === tab) return;
  [tab, big, pane] = [key, "", ""];
  await context.redraw();
  if (pane) { context.active(pane); api(`/sessions/${encodeURIComponent(pane)}/open`, {}).catch(() => {}); panes.get(pane)?.live?.focus(); } // counts as switching projects
}
/** Shows a session that was chosen somewhere else, such as in the sidebar. */
export function goTo(n) { [tab, pane, big] = [keysOf(n).project, n.session_id, big && n.session_id]; setTimeout(() => panes.get(pane)?.live?.focus(), 50); }

function paint() {
  for (const [id, p] of panes) {
    p.el.classList.toggle("active", id === pane);
    p.el.hidden = !!big && big !== id;
    p.grow.setAttribute("aria-pressed", String(big === id));
  }
  const n = big ? 1 : last.list.length;
  const across = Math.max(1, Math.min(n, Math.round(Math.sqrt(n * Math.max(0.5, grid.clientWidth / Math.max(1, grid.clientHeight) / 1.6))), Math.floor(grid.clientWidth / 340) || 1));
  grid.style.setProperty("--across", across);
  // The last row fills the width too.
  const shown = last.list.filter((m) => !big || m.session_id === big), rest = shown.length % across;
  shown.forEach((m, i) => { panes.get(m.session_id).el.style.gridColumn = rest && i === shown.length - 1 ? `span ${across - rest + 1}` : ""; });
}

class Pane {
  constructor(id) {
    this.id = id;
    this.head = h("span", { className: "pane-head" });
    this.grow = h("button", { className: "icon-btn", title: "Fill the tab, or go back (Ctrl+B z)", "aria-label": "Fill the tab", onclick: () => enlarge(id) }, icon("fit"));
    this.more = h("a", { className: "icon-btn", href: sessionUrl(id, "timeline"), title: "Timeline, changes and the rest, in the panel", "aria-label": "Details" }, icon("clock"));
    this.ask = h("div", { className: "pane-ask", hidden: true });
    this.body = h("div", { className: "pane-body" });
    this.el = h("section", { className: "pane" }, h("header", {}, this.head, this.more, this.grow), this.ask, this.body);
    const mine = () => { if (pane !== id) { pane = id; paint(); context.active(id); } };
    this.el.addEventListener("focusin", mine);
    this.el.addEventListener("pointerdown", mine);
  }

  update(n, box) {
    const st = statusOf(n.status, n.level);
    this.el.setAttribute("aria-label", label(n));
    this.el.dataset.tone = st.tone;
    this.head.replaceChildren(h("span", { className: "tile small " + st.tone, title: st.hint }, icon(st.icon)), h("strong", { title: n.goal }, label(n, 70)), h("span", { className: "dim" }, [n.group && name("group:" + n.group), st.label, where(this.id)].filter(Boolean).join(" · ")), agentMark(n));
    const item = box.items.find((i) => i.event.session_id === this.id && (i.kind === "approval" || i.kind === "question"));
    if (!(item && this.asked === item.event.id && answering(this.ask))) this.request(item, n, box);
    if (n.terminal && !this.live) { this.live = new Live(this.id, { keys, toast: context.toast }); this.body.replaceChildren(this.live.el); }
    else if (!n.terminal) { this.live?.dispose(); this.live = null; this.words(); }
  }

  request(item, n, box) {
    this.asked = item?.event.id;
    this.ask.hidden = !item;
    if (!item) return this.ask.replaceChildren();
    const again = () => this.request(item, n, box);
    const st = statusOf(item.kind, item.level), e = item.event;
    this.ask.className = "pane-ask " + st.tone;
    this.ask.replaceChildren(...[h("div", { className: "small" }, h("strong", {}, st.label), asker(item), ": ", asks(item)),
      item.kind === "approval" && [what(e), h("div", { className: "small dim", title: e.cwd }, "in " + e.cwd.split("/").pop(), item.intent && ` · “${brief(item.intent.text, 160)}”`)],
      e.risk.rules.length > 0 && h("div", { className: "small dim" }, e.risk.rules.map((r) => r.why).join(" · ")),
      controls(item, { answerable: box.answerable, terminal: n.terminal, redraw: again, toast: context.toast, done: () => { context.redraw(); this.live?.focus(); } })].flat(Infinity).filter(Boolean));
  }

  /** Without a terminal: the latest exchange. */
  async words() {
    const c = await api(`/sessions/${encodeURIComponent(this.id)}/card`).catch(() => null);
    if (!c || this.live || this.gone) return;
    this.body.replaceChildren(exchange(c, this.id));
  }

  dispose() { this.gone = true; this.live?.dispose(); this.el.remove(); }
}

/** What was said last, and why there is no terminal. */
export function exchange(c, id) {
  const ask = c.latest_ask?.text || c.goal?.text;
  return h("div", { className: "exchange" }, ask && [h("h4", {}, "You"), h("div", {}, words(ask))], c.last_message && [h("h4", {}, "Agent"), h("div", {}, words(c.last_message))],
    h("p", { className: "dim small" }, c.status === "ended" ? "This session has ended." : elsewhere(id) ? `Its terminal is${elsewhere(id)}.` : "No live terminal. Start the agent in herdr or tmux to type to it here."));
}

const urgency = (i) => (i.level === "critical" ? -1 : ["approval", "question", "failure", "finished"].indexOf(i.kind));

/** Draws the mode, or takes it off the screen. */
export function draw(nodes, areas, box, hidden) {
  root.hidden = !on() || hidden;
  if (root.hidden) { for (const p of panes.values()) p.dispose(); panes.clear(); waiting(false); return; }
  const tabs = areas.filter((a) => nodes.some((n) => inside(a, n)));
  if (!tabs.includes(tab)) [tab, big, pane] = [tabs[0] || "", "", ""];
  const order = (n) => n.group ?? Infinity;
  const list = nodes.filter((n) => inside(tab, n)).sort((a, b) => order(a) - order(b)); // stable, so the rest stays oldest first
  last = { tabs, list };
  const ids = list.map((n) => n.session_id);
  if (!ids.includes(pane)) pane = ids[0] || "";
  if (!ids.includes(big)) big = "";
  const worst = (key) => { const all = nodes.filter((n) => inside(key, n)); const need = box.items.filter((i) => all.some((n) => n.session_id === i.event.session_id)).sort((a, b) => urgency(a) - urgency(b))[0]; return statusOf(need?.kind || (all.some((n) => n.status === "working") ? "working" : "quiet"), need?.level); };
  const waits = (key) => new Set(box.items.filter((i) => nodes.some((n) => n.session_id === i.event.session_id && inside(key, n))).map((i) => i.event.session_id)).size;
  const hadFocus = bar.contains(document.activeElement);
  bar.replaceChildren(...tabs.map((key, i) => { const st = worst(key), n = waits(key); return h("button", { "aria-current": key === tab ? "true" : null, title: `${st.label}${n ? `, ${n} waiting for you` : ""} (Ctrl+B ${i + 1})`, onclick: () => select(key) }, h("span", { className: "tile small " + st.tone }, icon(st.icon)), name(key), n > 0 && h("b", {}, n)); }),
    h("span", { className: "keys", title: "Ctrl+B, then:\n1-9, n, p: change tab\narrows, o: change pane\nz: enlarge or shrink the pane\nCtrl+B again: send it to the agent" }, h("kbd", {}, "Ctrl+B"), "for keys"));
  if (hadFocus) bar.querySelector("[aria-current]")?.focus();
  for (const [id, p] of panes) if (!ids.includes(id)) { p.dispose(); panes.delete(id); }
  for (const n of list) { if (!panes.has(n.session_id)) panes.set(n.session_id, new Pane(n.session_id)); panes.get(n.session_id).update(n, box); }
  // Moving an element takes its focus away, so only when the order has changed.
  const want = ids.map((id) => panes.get(id).el);
  if (want.some((el, i) => grid.children[i] !== el)) grid.replaceChildren(...want);
  paint();
  if (!list.length) grid.replaceChildren(h("p", { className: "dim" }, "No sessions to show."));
}
new ResizeObserver(() => !root.hidden && paint()).observe(grid);

/** The Lorenz attractor as a path in a 24 by 24 box. */
export const attractor = (() => {
  let [x, y, z] = [0.1, 0, 20];
  const points = [];
  for (let i = 0; i < 2600; i++) {
    const [dx, dy, dz] = [10 * (y - x), x * (28 - z) - y, x * y - (8 / 3) * z];
    [x, y, z] = [x + dx * 0.006, y + dy * 0.006, z + dz * 0.006];
    if (i > 500 && i % 4 === 0) points.push(`${(12 + x * 0.52).toFixed(1)} ${(24 - z * 0.47).toFixed(1)}`);
  }
  return "M" + points.join("L");
})();
