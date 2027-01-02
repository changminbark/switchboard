// The panel of machines on the right of the map: how each is connected, what runs on it, and what to do about a problem.
import { agentMark, api, clock, count, h, icon, keysOf, label, name, sessionTip, sessionUrl, since, statusOf } from "./base.js";

const box = document.getElementById("machines-box");
const panel = document.getElementById("machines");

let context = {}; // { toggle, toast, redraw }
export const setup = (c) => { context = c; };

const STATES = {
  connected: { label: "Connected", tone: "done", icon: "check" },
  connecting: { label: "Connecting…", tone: "busy", icon: "refresh" },
  offline: { label: "Offline", tone: "bad", icon: "away" },
  login: { label: "Needs an SSH login", tone: "ask", icon: "alert" },
  missing: { label: "sb is not installed there", tone: "ask", icon: "alert" },
  stopped: { label: "Its daemon is not running", tone: "ask", icon: "alert" },
  outdated: { label: "Another version of sb", tone: "ask", icon: "alert" },
  refused: { label: "Not connected", tone: "ask", icon: "alert" },
  disconnected: { label: "Disconnected by you", tone: "calm", icon: "power" },
};
const problem = (m) => m.listed && ["bad", "ask"].includes(STATES[m.state].tone);
const when = (ts) => (Date.now() - ts < 86_400_000 ? clock(ts) : new Date(ts).toLocaleDateString());

const unfolded = new Set(JSON.parse(localStorage.getItem("machines-open") || "[]"));
const opened = (ssh) => { unfolded.delete(ssh) || unfolded.add(ssh); localStorage.setItem("machines-open", JSON.stringify([...unfolded])); context.redraw(); };

/** Disconnected since the panel was opened. They stay where they were, so that nothing moves under the cursor. */
const stay = new Set();

async function order(what, ssh) {
  if (what === "pause") stay.add(ssh);
  try { await api("/machines", { do: what, name: ssh }); } catch (e) { context.toast(e.message); return false; }
  context.redraw();
  return true;
}

/** Stays the same element, so that a redraw does not disturb what is being typed. */
const input = h("input", { placeholder: "SSH name, such as gpu-box", "aria-label": "SSH name of a machine to add", maxLength: 255, spellcheck: false, onkeydown: (e) => { if (e.key === "Escape") input.blur(); } });
const form = h("form", { title: "The name or address that you use with ssh. Switchboard has to run there too", onsubmit: async (e) => { e.preventDefault(); const ssh = input.value.trim(); if (ssh && (await order("add", ssh))) input.value = ""; } }, input, h("button", {}, "Add"));
const list = h("ol", {});
const quick = h("section", { className: "quick", "aria-label": "Quick connect" });
panel.append(h("header", {}, h("h2", {}, "Machines")), list, quick, form);

/** A machine that was connected before. */
const again = (m) => h("li", {},
  h("button", { title: `Connect ${m.ssh} again`, onclick: (e) => e.detail < 2 && order("add", m.ssh) }, // a double click would also hit the next one
    icon("machine"), h("strong", {}, m.name), h("small", { className: "dim" }, m.seen ? since(m.seen) : "")),
  h("button", { className: "icon-btn", title: "Take it out of this list. What was copied from it is kept, in case you add it again", "aria-label": `Remove ${m.name}`, onclick: (e) => e.detail < 2 && order("remove", m.ssh) }, icon("x")));

/** Where its agents run, such as "2 in herdr, 1 in tmux". */
function runs(sessions) {
  if (!sessions.length) return "No agents running";
  const by = Map.groupBy(sessions, (s) => s.mux);
  return [...["herdr", "tmux"].filter((m) => by.has(m)).map((m) => `${count(by.get(m).length, "agent")} in ${m}`), by.has(null) && `${count(by.get(null).length, "agent")} outside herdr and tmux`].filter(Boolean).join(", ");
}

function session(n) {
  const st = statusOf(n.status, n.level);
  return h("li", {}, h("a", { href: sessionUrl(n.session_id), title: sessionTip(n, label(n)) },
    h("span", { className: "tile small " + st.tone, title: st.hint }, icon(st.icon)),
    h("span", { className: "grow" }, h("strong", {}, label(n)), h("small", { className: "dim" }, `${st.label} · ${name(keysOf(n).project)}`)), agentMark(n)));
}

function machine(m, sessions) {
  const st = STATES[m.state];
  const open = unfolded.has(m.ssh) && sessions.length > 0;
  const off = m.state === "disconnected";
  const button = (ico, text, hint, what) => h("button", { className: "icon-btn", title: hint, "aria-label": `${text} ${m.name}`, onclick: () => order(what, m.ssh) }, icon(ico));
  const state = !m.ssh ? "This machine" : m.state === "offline" && m.seen ? `Offline since ${when(m.seen)}` : st.label;
  return h("li", { className: m.hidden || off ? "faded" : "" },
    h("div", { className: "machine-head" },
      h("button", { className: "unfold", disabled: !sessions.length, "aria-expanded": String(open), "aria-label": `${open ? "Close" : "Open"} ${m.name}`, title: open ? "Hide what runs there" : "Show what runs there", onclick: () => opened(m.ssh) }, icon("chevron")),
      h("span", { className: "tile small " + st.tone, title: m.about || state }, icon(st.tone === "done" ? "machine" : st.icon)),
      h("div", { className: "grow" }, h("strong", { title: m.ssh && m.ssh !== m.name ? m.ssh : "" }, m.name), h("small", { className: "dim" }, state), !off && h("small", { className: "dim" }, m.hidden ? "Hidden from the map. " : "", m.up ? runs(sessions) : sessions.length ? `${count(sessions.length, "agent")} when last heard from` : "")),
      !off && button(m.hidden ? "hide" : "eye", m.hidden ? "Show" : "Hide", m.hidden ? "Show it on the map again" : "Hide from map: its sessions leave the map, the queue and Chaos mode. Its critical approvals still reach the queue", m.hidden ? "show" : "hide"),
      m.ssh && !off && (m.key ? button("power", "Disconnect", "Disconnect. Its sessions leave the map, and come back when you connect it again. Its agents keep running", "pause") : button("x", "Remove", "Stop trying, and take it out of this list", "remove")),
      off && button("power", "Connect", "Connect it again", "add")), // where Disconnect was
    m.fix && h("div", { className: "fix small" }, h("p", {}, code(`${m.about}. ${m.fix}.`)), m.state !== "refused" && h("button", { onclick: () => order("add", m.ssh) }, "Try again")),
    m.state === "offline" && m.why && h("p", { className: "fix small dim" }, `It is tried again by itself. Last time: ${m.why}.`),
    m.state === "connected" && m.ssh && m.about !== "connected" && h("p", { className: "fix small dim" }, m.about + "."),
    open && h("ul", {}, sessions.map(session)));
}

/** Text with `code` in it. It comes from another machine, so it only ever becomes text. */
const code = (text) => text.split("`").map((t, i) => (i % 2 ? h("code", {}, t) : t));

/** `shown` is whether the map is, and `fleet` what the daemon says about the machines while the panel is open. */
export function draw(shown, isOpen, machines, fleet) {
  panel.hidden = !shown || !isOpen;
  box.hidden = !shown;
  const off = (m) => m.state === "disconnected";
  const mine = machines.filter((m) => m.listed && !off(m));
  const up = mine.filter((m) => m.up).length;
  const bad = mine.filter(problem);
  const says = bad.length ? `. ${bad[0].name}: ${STATES[bad[0].state].label.toLowerCase()}` : "";
  const had = box.contains(document.activeElement);
  const button = h("button", { className: "corner-btn", title: `${isOpen ? "Close" : mine.length > 1 ? `Machines: ${up} of ${mine.length} connected${says}` : "Machines: add another one to see its agents here"} (m)`, "aria-label": `Machines, ${up} of ${mine.length} connected${says}`, "aria-expanded": String(isOpen), onclick: () => context.toggle() },
    icon("machine"), mine.length > 1 && h("b", { className: bad.length ? "ask" : "" }, bad.length ? "!" : up));
  box.replaceChildren(button);
  if (had) button.focus({ preventScroll: true });
  if (panel.hidden) stay.clear();
  if (panel.hidden || !fleet) return;
  const controls = () => [...panel.querySelectorAll("ol a, ol button, .quick button")];
  const focused = controls().indexOf(document.activeElement);
  const scroll = list.scrollTop;
  const listed = fleet.machines.filter((m) => m.listed && (!off(m) || stay.has(m.ssh)));
  const before = fleet.machines.filter((m) => m.listed && off(m) && !stay.has(m.ssh)).sort((a, b) => b.seen - a.seen);
  const on = (m) => fleet.sessions.filter((s) => (m.key ? s.session_id.startsWith(m.key) : m.ssh === "" && !fleet.machines.some((o) => o.key && s.session_id.startsWith(o.key))));
  list.replaceChildren(...listed.map((m) => machine(m, on(m))));
  list.scrollTop = scroll;
  quick.hidden = !before.length;
  quick.replaceChildren(h("h3", {}, "Quick connect"), h("ul", {}, before.map(again)));
  if (focused >= 0) controls()[focused]?.focus({ preventScroll: true });
}
