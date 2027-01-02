import { UNSORTED, agentMark, ago, api, auth, brief, colorOf, count, description, focusButton, folder, go, h, headline, icon, inFocus, inside, keepTip, kept, elsewhere, keysOf, kindOf, label, machineOf, name, placeUrl, position, renameButton, renameIn, renamed, route, sessionTip, sessionUrl, setAgents, setMachines, setNames, size, statusOf, where } from "./base.js";
import * as canvas from "./canvas.js";
import * as chaos from "./chaos.js";
import { dragRows, setSpots } from "./drag.js";
import * as machines from "./machines.js";
import * as pages from "./pages.js";
import * as panel from "./panel.js";

const $ = (id) => document.getElementById(id);
let box = null; // the inbox
let nodes = [];
let projects = []; // the ones to show, in order: those with a session, and those the user made
let areas = []; // the same, and Unsorted if anything is in it
let current = null; // the session being looked at
let queueOpen = localStorage.getItem("queue") === "open"; // the panel on the left
let machinesOpen = localStorage.getItem("machines") === "open"; // the one on the right
let fleet = null; // what it shows
let showAll = false;
let shownOnly = ""; // the focus the map was last cut down to
let zoomTo = null; // what to move the map to after the next draw
let skipped = 0; // how far "next" has moved through the queue

// ---------- data ----------

async function load(open) {
  [box, nodes, fleet] = await Promise.all([api("/inbox"), api("/overview?" + new URLSearchParams({ all: showAll, ...(open && { open }) })), machinesOpen && api("/machines")]);
  setNames(box.names);
  setAgents(box.harnesses);
  setMachines(box.machines);
  // By project number, so a new session never moves the other projects around.
  const order = new Map(box.names.projects.map((p, i) => [p.key, i]));
  const at = (n) => order.get(keysOf(n).project) ?? order.size;
  nodes.sort((a, b) => at(a) - at(b));
  projects = [...order.keys()].filter((p) => kept(p) || nodes.some((n) => inside(p, n)));
  areas = nodes.some((n) => inside(UNSORTED, n)) ? [...projects, UNSORTED] : projects;
  setSpots(nodes, projects);
}

const onMap = (r) => !chaos.on() && (!r.parts.length || !!r.session || !!r.place);

/** `refresh` is true after something the user did here, and "live" when something happened elsewhere. */
async function draw(refresh) {
  const r = route();
  try {
    if (!refresh) await enter(r.session);
    await load(r.session);
    sidebar(r);
    const wild = chaos.on();
    // There, a session is shown in its tile. Only its other views open the panel.
    const inTile = wild && r.session && !r.view && nodes.find((n) => n.session_id === r.session);
    if (inTile && !refresh) chaos.goTo(inTile);
    const side = inTile || (wild && r.place) ? { ...r, session: null, place: null } : r;
    $("canvas").hidden = wild;
    if (!side.session && !side.place) $("panel").hidden = true; // both before drawing, so the map knows its width
    queue(r);
    machines.draw(onMap(r), machinesOpen, box.machines, fleet);
    const only = inFront().length > 0 && box.focus_hides; // the map shows nothing else
    const some = only ? nodes.filter((n) => inFocus(box.focus, n) || n.session_id === r.session) : nodes;
    chaos.draw(inFront().length ? nodes.filter((n) => inFocus(box.focus, n)) : nodes, areas, box, r.parts[0] in pages.PAGES);
    if (!wild) canvas.draw(some, only ? areas.filter((p) => some.some((n) => inside(p, n))) : areas, { focus: box.focus, muted: box.muted, selected: r.session ? "session:" + r.session : r.place });
    zoom(r);
    next(r);
    title();
    if (r.parts[0] in pages.PAGES) await pages.render(r.parts[0], box, refresh);
    else if (areas.length || r.session || r.place) $("page").hidden = true;
    else blank("No agents right now", "Start Claude Code or Codex in any folder and it appears here. If it does not, check that ", h("code", {}, "sb install"), " has been run.");
    await panel.render(side, refresh);
    if (wild) return keepTip();
    const cut = only ? box.focus.join() : "";
    if (cut !== shownOnly) canvas.fit();
    shownOnly = cut;
    if (zoomTo) canvas.toFrame(zoomTo);
    else if (!refresh) reveal(r);
    zoomTo = null;
    keepTip();
  } catch (e) {
    if (e.status === 401) blank("This browser is not signed in", "Run ", h("code", {}, "sb open"), " in a terminal. If that opens another browser, paste the address from ", h("code", {}, "sb open --print"), " here.");
    else if (e.status === 404) go("#/");
    else toast(e.message);
  }
}
const reveal = (r) => canvas.reveal(r.session ? "session:" + r.session : r.place);
let timer;
let pressed = false; // redrawing between press and release would lose the click
for (const [type, v] of [["pointerdown", true], ["pointerup", false], ["pointercancel", false]]) addEventListener(type, () => { pressed = v; }, true);
const soon = () => { clearTimeout(timer); timer = setTimeout(() => (pressed ? soon() : draw("live")), 250); };
const set = async (s) => { await api("/settings", s); draw(true); };
/** What is in focus now. Muting puts the focus aside. */
const inFront = () => (box.muted ? [] : box.focus);
/** Adds something to the focus or takes it out. Whatever it overlaps with gives way: a group replaces its project, and the other way round. */
function toggleFocus(key) {
  const overlaps = (k) => nodes.some((n) => inside(k, n) && inside(key, n));
  const now = inFront(); // focusing while muted starts afresh, and ends that
  set({ muted: false, focus: now.includes(key) ? now.filter((k) => k !== key) : [...now.filter((k) => !overlaps(k)), key] });
}

async function enter(session) {
  if (session === current) return;
  current = session;
  if (session) await api(`/sessions/${encodeURIComponent(session)}/open`, {}).catch(() => {});
}

async function clear(item) {
  await api(`/events/${item.event.id}/clear`, {});
  if (route().session) go("#/");
  else draw(true);
}
/** Saves a session to the Archive, or takes it out again. */
async function archive(session, on) {
  try {
    if (on) {
      const { id } = await api("/archive", { session_id: session });
      toast(["Saved. ", h("a", { href: "#/archive/" + id }, "Open the Archive")]);
    } else {
      await api(`/sessions/${encodeURIComponent(session)}/unarchive`, {});
      toast(["Taken out of the Archive. ", h("button", { className: "undo", onclick: () => archive(session, true) }, "Undo")]);
    }
    draw(true);
  } catch (e) { toast(e.message); }
}

/** Goes somewhere and waits until old messages have been cleared, so that a new one stays. */
const visit = (url) => new Promise((done) => {
  if (location.hash === url) return done();
  addEventListener("hashchange", done, { once: true });
  go(url);
});

function ask(head, text, yes) {
  return new Promise((done) => {
    const d = h("dialog", { onclose: () => { d.remove(); done(d.returnValue === "yes"); } },
      h("h2", {}, head), text.filter(Boolean).map((t) => h("p", {}, t)),
      h("div", { className: "row-actions" }, h("button", { className: "danger", onclick: () => d.close("yes") }, yes), h("button", { onclick: () => d.close("no") }, "Keep it"), h("span", { className: "dim small" }, "You can turn this question off in Settings.")));
    document.body.append(d);
    d.showModal();
  });
}

/** Moves something to the Trash, asking first unless the user turned that off. */
async function remove(key) {
  const kind = kindOf(key);
  const list = nodes.filter((n) => inside(key, n));
  const all = kind === "session" ? 1 : size(key);
  const older = all - list.length;
  const what = kind !== "session" ? name(key) : list.length ? label(list[0], 60) : "this session";
  if (box.confirm_delete && !(await ask(`Delete “${what}”?`, [
    kind === "session" ? "It moves to the Trash, where you can restore it for 30 days." : `It moves to the Trash${!all ? "" : ` with ${all === 1 ? "its session" : `its ${all} sessions`}${older > 0 && list.length ? `, including ${older} older` : ""}`}. You can restore it for 30 days.`,
    list.some((n) => ["working", "approval", "question"].includes(n.status)) && `${all === 1 ? "The agent is" : "An agent here is"} still busy or waiting for you. Deleting does not stop it, and after this only its critical approvals will show up.`,
    all > 0 && "Your agent's own copy of the session and anything in the Archive are not affected."], "Move to Trash"))) return;
  try {
    const { id } = await api("/trash", { key });
    const r = route();
    const open = r.session ? "session:" + r.session : r.place;
    const shown = nodes.filter((n) => open && inside(open, n));
    if (open === key || (shown.length && shown.every((n) => inside(key, n)))) await visit("#/");
    await draw(true);
    undoable("Moved to the Trash. ", [`/trash/${id}/restore`, {}]);
  } catch (e) { toast(e.message); }
}
async function restore(session) {
  try {
    await api(`/sessions/${encodeURIComponent(session)}/restore`, {});
    await draw(true);
    toast("Restored.");
  } catch (e) { toast(e.message); }
}

/** Pins a session to the map, hides it, or leaves that to its age. */
async function keep(session, show) {
  try {
    await api(`/sessions/${encodeURIComponent(session)}/show`, { show });
    await draw(true);
  } catch (e) { toast(e.message); }
}

/** Rearranges sessions, then offers to take it back. Returns where they are now, or null. */
async function rearrange(path, body, { say = (into) => `Moved to ${into}. `, open, at } = {}) {
  try {
    const spots = at && body.to === UNSORTED && canvas.placed(body.key, at); // before it moves, while the map still shows where all else is
    const { into, undo } = await api(path, body);
    const back = [["/moves/undo", undo]];
    if (spots) back.push(["/positions", { clear: true, at: (await api("/positions", { at: spots })).before }]);
    // Once things have been placed by hand, a new project goes where it was dropped.
    if (at && body.to === "new" && anyPlaced()) { const { x, y } = canvas.frameAt(at); await api("/positions", { at: [[into, x, y]] }); }
    if (open) await visit(placeUrl(into));
    await draw(true);
    undoable(say(name(into)), ...back);
    return into;
  } catch (e) { toast(e.message); return null; }
}
/** Says what was done, with a button that makes these requests to take it back. */
function undoable(text, ...requests) {
  const back = async () => {
    toast("");
    try { for (const [path, body] of requests) await api(path, body); } catch (e) { toast(e.message); }
    draw(true);
  };
  toast([text, h("button", { className: "undo", onclick: back }, "Undo")]);
}
/** Moves a session or group. `at` is the spot on the map where it was dropped, if that was empty. */
const move = (key, to, at) => (to === "here" ? place(canvas.placed(key, at), "Moved. ") : rearrange("/moves", { key, to }, to === "apart" ? { say: () => "Group removed. " } : { at }));
const anyPlaced = () => projects.some(position) || nodes.some((n) => n.at && inside(UNSORTED, n));
/** Puts projects and unsorted sessions somewhere on the map, or with `clear` back into the automatic arrangement. */
async function place(at, text, clear = false) {
  try {
    const { before } = await api("/positions", { at, clear });
    await draw(true);
    if (clear) canvas.fit();
    undoable(text, ["/positions", { clear: true, at: before }]);
    return true;
  } catch (e) { toast(e.message); return false; }
}
const gather = (project, sessions, name) => rearrange("/groups", { project, sessions, name }, { say: (into) => `Made ${into}. `, open: true });

// ---------- sidebar ----------

const allowed = () => "Notification" in window && Notification.permission === "granted";

async function setNotify(key, on) {
  if (on && !allowed() && (!("Notification" in window) || (await Notification.requestPermission()) !== "granted")) {
    toast("Your browser is blocking notifications for this page. Allow them in the site settings, then turn this on again.");
    return draw(true);
  }
  set({ [key]: on });
}

/** Switches between the map and Chaos mode. */
async function wilder() {
  localStorage.setItem("mode", chaos.on() ? "" : "chaos");
  await draw();
  if (!chaos.on()) canvas.fit(false);
}

const slim = () => document.documentElement.classList.contains("slim"); // only icons, see theme.js
const NARROW = matchMedia("(max-width: 900px)");
NARROW.addEventListener("change", () => box && draw(true)); // icons say their name on hover

async function collapse(on) {
  on ? localStorage.setItem("sidebar", "slim") : localStorage.removeItem("sidebar");
  window.applySidebar();
  await draw(true);
  reveal(route());
}

const ORDER = ["critical", "ask", "bad", "done", "busy", "calm"];

const folded = new Set(JSON.parse(localStorage.getItem("folded") || "[]")); // what is closed in the sidebar: sections, projects and groups

const PROJECTS = "projects"; // the section, for folding
const worstOf = (list) => list.map((n) => statusOf(n.status, n.level)).sort((x, y) => ORDER.indexOf(x.tone) - ORDER.indexOf(y.tone))[0];
const fold = (key) => { folded.delete(key) || folded.add(key); localStorage.setItem("folded", JSON.stringify([...folded])); sidebar(route()); };

/** One row of the tree: a project, a group or a session. `kids` are the rows under it. */
function treeRow(key, list, r, kids) {
  const kind = kindOf(key);
  const one = kind === "session" ? list[0] : null;
  const text = one ? label(one) : name(key);
  const worst = worstOf(list);
  const mark = worst ? { ...worst, hint: one ? worst.label : `Most urgent here: ${worst.label.toLowerCase()}` } : { tone: "calm", icon: "folder", hint: size(key) ? "Only older sessions" : "Empty. Drag a session here" };
  const away = box.muted ? list.length > 0 : box.focus.length > 0 && !list.some((n) => inFocus(box.focus, n));
  const shut = folded.has(key);
  const url = one ? sessionUrl(one.session_id) : placeUrl(key);
  const here = one ? r.session === one.session_id : r.place === key || (shut && list.some((n) => n.session_id === r.session));
  const visit = () => { zoomTo = one ? null : key; location.hash === url ? draw(true) : go(url); };
  // Without a project to say it, a session shows where it was started.
  const sub = one ? [inside(UNSORTED, one) && (one.cwd || "").split("/").filter(Boolean).pop(), machineOf(one.session_id).key && where(one.session_id)].filter(Boolean).join(" · ") : folder(key);
  const row = h("div", { className: `side-row ${kind}${away ? " dim" : ""}${inFront().includes(key) ? " focused" : ""}`, "data-key": key, "data-tint": one ? one.color : colorOf(key) },
    !one && h("button", { className: "twist", "aria-expanded": String(!shut), title: shut ? "Show what is inside" : "Hide what is inside", "aria-label": `${shut ? "Open" : "Close"} ${text}`, onclick: () => fold(key) }, icon("chevron")),
    h("button", { className: "side-item", onclick: visit, "aria-current": here ? "page" : null },
      h("i", { className: "tile tiny " + mark.tone, title: slim() ? `${text}\n${mark.hint}` : mark.hint }, icon(mark.icon)),
      h("span", { className: "two", title: one ? sessionTip(one, text) : description(key) }, h("span", {}, text), sub && h("small", { className: "dim" }, sub)), one && agentMark(one), !one && h("span", { className: "dim n", title: count(list.length, "session") }, list.length)),
    h("div", { className: "side-tools" },
      kind === "project" && list.length > 0 && h("button", { className: "icon-btn", title: "New group in this project", "aria-label": `New group in ${text}`, onclick: () => { panel.pick(key); visit(); } }, icon("plus")),
      renameButton(key, () => renameIn(row, key, one ? one.name || "" : renamed(key) ? text : "", text, () => draw(true))), list.length > 0 && focusButton(key, inFront(), toggleFocus)));
  // An empty one opens too, so that every project looks alike.
  return [row, !one && !shut && h("div", { className: "kids" }, list.length ? kids : h("p", { className: "dim small" }, size(key) ? "Only older sessions" : "Empty. Drag a session here"))];
}

/** The title of a section of the sidebar. Its arrow comes after the text, unlike a project's, so that it does not look like one. */
function section(key, text, hint, list, end) {
  const shut = folded.has(key);
  const worst = shut && worstOf(list);
  return h("div", { className: "side-title", "data-key": key },
    h("button", { className: "fold-title", "aria-expanded": String(!shut), title: hint, onclick: () => fold(key) }, text, icon("chevron")),
    worst && h("i", { className: "tile tiny " + worst.tone, title: `Most urgent here: ${worst.label.toLowerCase()}` }, icon(worst.icon)), end);
}

/** The sessions without a project. Always there, so that one can be dropped on it. */
function unsorted(list, leaf) {
  return [
    section(UNSORTED, "Unsorted", "Sessions that are not in a project. Drag one onto a project, and new sessions in its folder join that project too", list, h("span", { className: "dim n", title: count(list.length, "session") }, list.length)),
    !folded.has(UNSORTED) && h("div", { className: "unsorted", "data-key": UNSORTED }, list.length ? list.map(leaf) : h("p", { className: "dim small" }, "No recent sessions. Drag one here to take it out of its project"))];
}

/** A box for the name of a project that starts empty. Enter without a name makes "Project N". */
function newProject() {
  if (folded.has(PROJECTS)) fold(PROJECTS);
  const list = $("side").querySelector(".projects");
  let over = false;
  const close = async (save) => {
    if (over) return;
    over = true;
    const text = input.value.trim();
    input.remove();
    try {
      if (save) {
        const { key } = await api("/projects", { name: text });
        zoomTo = key;
        return go(placeUrl(key));
      }
    } catch (e) { toast(e.message); }
    draw(true);
  };
  const input = h("input", { className: "rename", placeholder: "Name of the new project", maxLength: 60, "aria-label": "Name of the new project", onblur: () => close(!!input.value.trim()),
    onkeydown: (e) => { if (e.key === "Enter") close(true); else if (e.key === "Escape") close(false); else return; e.stopPropagation(); } });
  list.prepend(input);
  list.scrollTop = 0;
  input.focus();
}

/** Always visible while something is held back, whatever is focused. */
function focusNote() {
  const all = focusNames();
  const what = all.length === 1 ? all[0] : count(all.length, box.focus.every((k) => kindOf(k) === "project") ? "project" : "item");
  return h("button", { className: "focus-note", title: `${all.length > 1 ? `Focused on ${all.join(", ")}. ` : ""}Everything else is held back, except critical approvals. Click to stop focusing`, "aria-label": `Stop focusing on ${what}`, onclick: () => set({ focus: [] }) }, icon("target"), h("span", {}, all.length === 1 ? "Only " : "Focused on ", what), icon("x"));
}
const focusNames = () => box.focus.map((key) => {
  if (kindOf(key) !== "session") return name(key);
  const one = nodes.find((n) => keysOf(n).session === key);
  return one ? label(one, 40) : "one session";
});

function sidebar(r) {
  if ($("side").contains(document.activeElement) && document.activeElement.matches("input")) return;
  const a = box.attention;
  const leaf = (n) => treeRow(keysOf(n).session, [n], r);
  const scroll = $("side").querySelector(".projects")?.scrollTop;
  const focused = [...$("side").querySelectorAll("a, button")].indexOf(document.activeElement);
  const groups = (list) => [...Map.groupBy(list.filter((n) => n.group), (n) => keysOf(n).group)].sort(([a], [b]) => a.localeCompare(b, "en", { numeric: true }));
  const here = "#/" + (r.session || r.place ? "" : r.parts[0] || "");
  const item = (href, ico, label, hint, badge) => h("a", { className: "side-item", href, title: slim() ? `${label}\n${hint}` : hint, "aria-label": label, "aria-current": href === here ? "page" : null }, icon(ico), h("span", {}, label), badge > 0 && h("b", { title: `${count(badge, "session")} waiting for you` }, badge));
  const left = Math.max(0, a.break_minutes - Math.floor((Date.now() - a.working_since) / 60_000));
  $("side").replaceChildren(...[
    h("div", { className: "brand" }, h("button", { className: "logo" + (chaos.on() ? " chaos" : ""), title: chaos.on() ? "Back to the map" : "Chaos mode: every terminal at once", "aria-label": "Chaos mode", "aria-pressed": String(chaos.on()), onclick: wilder }, icon("agents", "calm-mark"), icon(chaos.attractor, "chaos-mark")), h("span", {}, "Switchboard")),
    h("nav", {}, item("#/", "grid", "Agents", "The map of everything that is running", box.items.length), item("#/archive", "archive", "Archive", "Saved sessions and notes"), item("#/trash", "trash", "Trash", "What you deleted. It can be restored for 30 days"), item("#/stats", "chart", "Is it helping?", "How often you switch projects, and how fast you get back into one")),
    inFront().length > 0 && focusNote(),
    section(PROJECTS, "Projects", "Drag a session or group onto a project to move it there, or a session onto a group to add it", nodes.filter((n) => !inside(UNSORTED, n)),
      h("button", { className: "icon-btn", title: "New project. It can stay empty until you drag sessions into it", "aria-label": "New project", onclick: newProject }, icon("plus"))),
    h("div", { className: "projects" }, !folded.has(PROJECTS) && [projects.map((p) => [p, nodes.filter((n) => inside(p, n))]).map(([p, list]) => treeRow(p, list, r, [groups(list).map(([g, some]) => treeRow(g, some, r, some.map(leaf))), list.filter((n) => !n.group).map(leaf)])), !projects.length && h("p", { className: "dim small" }, "None yet. Press + to make one")],
      ...unsorted(nodes.filter((n) => inside(UNSORTED, n)), leaf).filter(Boolean)),
    h("div", { className: "grow" }),
    h("div", { className: "break", title: a.on_break ? "You finished an item, or the timer ran out. Opening a session starts the next stretch" : "Until then only critical approvals may interrupt. Change the length in Settings" },
      h("div", { className: "ring small", role: "img", "aria-label": a.on_break ? "On a break" : `${left} minutes to the next break`, style: { "--p": `${a.on_break ? 100 : 100 - (left / a.break_minutes) * 100}%` } }, a.on_break ? icon("check") : h("strong", {}, left)),
      h("div", {}, h("strong", {}, a.on_break ? "Good time to switch" : "Heads down"), h("div", { className: "dim small" }, a.on_break ? "Open anything to start again" : `${count(left, "minute")} to a break`))),
    h("button", { className: "side-item mute" + (box.muted ? " on" : ""), "aria-pressed": String(box.muted), onclick: () => set({ muted: !box.muted }), "aria-label": "Mute all",
      title: box.muted ? `Everything is held back, except critical approvals${a.notify_critical ? ", which still notify you" : ""}. Click to unmute${box.focus.length ? " and return to your focus" : ""}` : `Hold every session back and stop notifications. ${a.notify_critical ? "Critical approvals still notify you; change that in Settings" : "Critical approvals wait in the queue without a notification"}` },
      icon("mute"), h("span", {}, box.muted ? "Muted" : "Mute all"), box.muted && box.held > 0 && h("small", { className: "dim" }, `${box.held} held`)),
    item("#/rules", "shield", "Rules", "What counts as risky, and how much"),
    item("#/settings", "gear", "Settings", "Notifications, breaks, focus, saving and deleting sessions"),
    // Last, so that it stays in one place. In a narrow window there is no room for more than icons.
    !NARROW.matches && h("button", { className: "side-item", "aria-expanded": String(!slim()), "aria-label": "Sidebar", title: slim() ? "Expand the sidebar (s)" : "Show only icons, to leave more room for the map (s)", onclick: () => collapse(!slim()) }, icon("sidebar"), h("span", {}, "Collapse")),
  ].flat(Infinity).filter(Boolean));
  if (scroll) $("side").querySelector(".projects").scrollTop = scroll;
  if (focused >= 0) $("side").querySelectorAll("a, button")[focused]?.focus({ preventScroll: true });
}

// ---------- next up ----------

/** What tells this item apart from others like it. */
const about = (it) => (it.kind === "approval" ? it.event.detail.command || it.event.detail.path : it.kind === "failure" ? label(it) : "");

/** The item that the keys act on: the open session's, or the first one that has not been skipped. Nothing if it is not on screen. */
const picked = (r) => (chaos.on() ? undefined : r.session ? box.items.find((i) => i.event.session_id === r.session) : !r.parts.length || (r.place && getComputedStyle($("queue")).display !== "none") ? box.items[skipped % (box.items.length || 1)] : undefined);

/** In a narrow window there is only room for one of the two panels. */
const CROWDED = matchMedia("(max-width: 1100px)");
const uncrowd = () => { if (CROWDED.matches && queueOpen && machinesOpen) openMachines(false); };
CROWDED.addEventListener("change", uncrowd);

async function openMachines(on) {
  machinesOpen = on;
  localStorage.setItem("machines", on ? "open" : "");
  if (on && queueOpen && CROWDED.matches) return openQueue(false);
  await draw(true);
  reveal(route());
}

async function openQueue(on) {
  queueOpen = on;
  localStorage.setItem("queue", on ? "open" : "");
  if (on && machinesOpen && CROWDED.matches) return openMachines(false);
  await draw(true);
  reveal(route());
}

/** Closes the panels on both sides of the map. */
function close() {
  const busy = route().parts.length > 0;
  if (!busy && !queueOpen && !machinesOpen) return;
  queueOpen = machinesOpen = false;
  localStorage.setItem("queue", "");
  localStorage.setItem("machines", "");
  if (busy) go("#/");
  else draw(true);
}

/** The whole queue in a panel beside the map, and the box that opens it. */
function queue(r) {
  const el = $("queue");
  const { items, held } = box;
  const on = onMap(r) && areas.length > 0;
  el.hidden = !on || !queueOpen;
  $("queue-box").hidden = !on;
  // One button in one place, over the map while the queue is closed and over the corner of the panel while it is open.
  const button = h("button", { className: "corner-btn", title: queueOpen ? "Close (q)" : "Open the queue: everything waiting for you, in order (q)", "aria-label": `Queue, ${items.length} waiting for you`, "aria-expanded": String(queueOpen), onclick: () => openQueue(!queueOpen) }, icon("list"), items.length > 0 && h("b", {}, items.length));
  const hadFocus = $("queue-box").contains(document.activeElement);
  $("queue-box").replaceChildren(button);
  if (hadFocus) button.focus({ preventScroll: true });
  if (el.hidden) return; // what it showed stays while it closes
  const now = picked(r);
  const row = (it) => {
    const s = statusOf(it.kind, it.level);
    return h("li", {}, h("a", { href: sessionUrl(it.event.session_id), "aria-current": it === now ? "true" : null },
      h("span", { className: "tile small " + s.tone, title: s.hint }, icon(s.icon)),
      h("span", { className: "grow" }, h("small", { className: "dim" }, `${s.label} · ${ago(it.since)}`), h("strong", {}, it.kind === "failure" ? label(it) : headline(it)), it.kind === "approval" && about(it) && h("code", { className: "about" }, about(it)), h("small", { className: "dim" }, [name(keysOf(it).project), where(it.event.session_id)].filter(Boolean).join(" · ")))));
  };
  const scroll = el.querySelector("ol")?.scrollTop;
  const focused = [...el.querySelectorAll("a, button")].indexOf(document.activeElement);
  el.replaceChildren(...[
    h("header", {}, h("h2", {}, "Queue")),
    box.muted && h("p", { className: "small dim" }, `Muted: only critical approvals show here.${held ? ` ${count(held, "item")} held back.` : ""}`),
    inFront().length > 0 && h("p", { className: "small dim" }, `Only ${focusNames().join(", ")}.${held ? ` ${count(held, "item")} held back.` : ""}`),
    box.to_review > box.review_limit && h("p", { className: "small dim" }, `${box.to_review} sessions are waiting for review. Clearing some first keeps this manageable.`),
    items.length ? h("ol", {}, items.map(row)) : h("div", { className: "none" }, h("span", { className: "tile " + (box.muted ? "calm" : "done") }, icon(box.muted ? "mute" : "check")), h("strong", {}, box.muted ? "No critical approvals" : "Nothing needs you"), box.working > 0 && h("span", { className: "dim small" }, `${count(box.working, "agent")} working`)),
  ].filter(Boolean));
  if (scroll) el.querySelector("ol")?.scrollTo(0, scroll);
  if (focused >= 0) el.querySelectorAll("a, button")[focused]?.focus({ preventScroll: true });
}

/** One item at a time, unless the queue is open and shows them all. */
function next(r) {
  const items = box.items;
  const el = $("next");
  const hide = chaos.on() || r.parts.length || queueOpen || (!items.length && !nodes.length);
  el.hidden = !!hide;
  if (hide) return;
  if (!items.length) {
    el.replaceChildren(h("div", { className: "next calm" }, h("span", { className: "tile " + (box.muted ? "calm" : "done") }, icon(box.muted ? "mute" : "check")), h("div", { className: "grow" }, h("strong", {}, box.muted ? "Everything is muted" : "Nothing needs you"), h("div", { className: "dim small" }, [box.working && `${count(box.working, "agent")} working`, box.held && `${box.held} held ${box.muted ? "back" : "by focus"}`].filter(Boolean).join(" · ") || "All quiet"))));
    return;
  }
  const i = skipped % items.length;
  const top = items[i];
  const st = statusOf(top.kind, top.level);
  const what = top.kind === "approval" ? top.event.detail.command || top.event.detail.path : null;
  el.replaceChildren(
    h("div", { className: "next " + st.tone },
      h("span", { className: "tile " + st.tone, title: st.hint }, icon(st.icon)),
      h("a", { className: "grow", href: sessionUrl(top.event.session_id) }, h("div", { className: "small dim" }, [st.label, name(keysOf(top).project), where(top.event.session_id), ago(top.since)].filter(Boolean).join(" · ")), h("strong", {}, headline(top)), what && h("code", {}, what)),
      h("button", { className: "primary", onclick: () => go(sessionUrl(top.event.session_id)) }, "Open", h("kbd", {}, "↵")),
      items.length > 1 && h("button", { className: "more", title: "Open the queue to see everything else waiting for you (q). Press n to skip to the next one", "aria-label": `${items.length - 1} more waiting. Open the queue`, onclick: () => openQueue(true) }, `+${items.length - 1}`)));
}

/** The tab title changes only for critical items, or for everything during a break. While muted, only if critical items may notify. */
function title() {
  if (box.muted && !box.attention.notify_critical) { document.title = "Switchboard"; return; }
  const waiting = box.items.filter((i) => i.kind !== "finished").length;
  document.title = box.items.some((i) => i.kind === "approval" && i.level === "critical") ? "(!) Critical approval" : box.attention.on_break && waiting ? `(${waiting}) Switchboard` : "Switchboard";
}

function zoom(r) {
  $("zoom").hidden = !onMap(r) || !areas.length;
  const button = (ico, label, onclick) => h("button", { className: "icon-btn", title: label, "aria-label": label, onclick }, icon(ico));
  const editing = canvas.isEditing();
  $("zoom").replaceChildren(...[
    h("div", { className: "edit-hint" }, h("strong", {}, "Drag a session or group"), h("ul", {}, h("li", {}, "onto a session to group them"), h("li", {}, "into a project to move it there"), h("li", {}, "onto empty space: a session leaves its project, a group starts a new one")), h("strong", {}, "Drag a project or unsorted session"), h("ul", {}, h("li", {}, "anywhere; it lines up with its neighbours"))),
    h("button", { className: "text-btn" + (editing ? " on" : ""), title: "Arrange sessions into groups and projects (e).\nOr hold Alt (Option on a Mac) while you drag, without turning this on", "aria-pressed": String(editing), onclick: () => arrange(!editing) }, icon(editing ? "check" : "move"), editing ? "Done" : "Edit"),
    button("plus", "Zoom in", () => canvas.zoomBy(1.25)), button("minus", "Zoom out", () => canvas.zoomBy(0.8)), button("fit", "Fit everything (0)", () => canvas.fit()),
    anyPlaced() && h("button", { className: "text-btn", title: "Put all projects and unsorted sessions back into neat rows. Groups and names stay as they are", onclick: () => place([], "Tidied up. ", true) }, icon("grid"), "Tidy up"),
    h("button", { className: "text-btn", title: showAll ? "Show only sessions that need you or were active in the last day" : "Also show sessions that are closed, hidden or quiet for more than a day", "aria-pressed": String(showAll), onclick: () => { showAll = !showAll; draw(true).then(() => canvas.fit()); } }, showAll ? "Show recent" : "Show all")].filter(Boolean));
}

function arrange(on) {
  canvas.edit(on);
  zoom(route());
}

function blank(head, ...text) {
  $("zoom").hidden = true;
  $("page").hidden = false;
  $("page").dataset.view = "blank";
  $("page").replaceChildren(h("div", { className: "empty" }, h("div", { className: "ghost" }, h("span", { className: "tile calm" }, icon("agents")), h("i", {}), h("i", {})), h("h1", {}, head), h("p", { className: "dim" }, text)));
}

// ---------- messages ----------

let fade;
function toast(text, sticky) {
  const t = $("toast");
  clearTimeout(fade);
  t.hidden = !text;
  t.dataset.sticky = sticky ? "1" : "";
  t.replaceChildren(h("span", {}, text), text && !sticky ? h("button", { className: "icon-btn", "aria-label": "Dismiss", onclick: () => toast("") }, icon("x")) : "");
  if (text && !sticky) fade = setTimeout(() => toast(""), 8000);
}

// A wider panel can cover the open session's card, so bring it back into view.
chaos.setup({ redraw: () => draw(true), toast, active(session) {
  if (route().view) return; // the panel shows something the user opened
  history.replaceState(null, "", sessionUrl(session)); // for the sidebar, and for going back to the map
  soon();
} });
panel.setup({ refresh: () => panel.render(route(), true).then(() => reveal(route())), clear, archive, remove, restore, keep, move, gather, set, toast, nodes: () => nodes, focus: inFront, toggleFocus, redraw: () => draw(true) });
canvas.setup({ move, place, remove, close });
dragRows($("side"), { drop: (key, target, e) => move(key, target.to, target.free ? canvas.spotAt(e) : null), text: (key) => { const n = nodes.find((n) => keysOf(n).session === key); return n ? label(n, 40) : name(key); } });
machines.setup({ toggle: () => openMachines(!machinesOpen), toast, redraw: () => draw(true) });
pages.setup({ refresh: () => pages.render(route().parts[0], box, true), set, setNotify, allowed, toast, visit, restore, redraw: () => draw(true) });

function notify(head, body, tag, hash) {
  if (!allowed()) return;
  const n = new Notification(head, { body, tag });
  n.onclick = () => { focus(); go(hash); n.close(); };
}

function receive(m) {
  if (m.type === "change") soon();
  if (m.type === "critical" && box?.attention.notify_critical) notify("Critical approval needed" + elsewhere(m.session_id), `${m.why || ""}: ${m.summary}`, "event-" + m.event_id, sessionUrl(m.session_id));
  if (m.type === "break") {
    if (box?.attention.notify_breaks && !box.muted) notify("Good time to switch", `${m.waiting} waiting for you`, "break", "#/");
    soon();
  }
}

async function listen() {
  for (let wait = 500, lost = false; ; wait = Math.min(wait * 2, 10_000)) {
    try {
      const r = await fetch("/api/v1/stream", { headers: auth });
      if (r.status === 401) return;
      if (lost) { toast(""); draw("live"); }
      [wait, lost] = [500, false];
      const reader = r.body.pipeThrough(new TextDecoderStream()).getReader();
      for (let buf = ""; ; ) {
        const { value, done } = await reader.read();
        if (done) break;
        const parts = (buf + value).split("\n\n");
        buf = parts.pop();
        for (const p of parts) if (p.startsWith("data:")) receive(JSON.parse(p.slice(5)));
      }
    } catch { /* the daemon stopped; try again */ }
    lost = true;
    toast("Disconnected, so this may be out of date. Your agents are not affected. Restart with: sb daemon", true);
    await new Promise((r) => setTimeout(r, wait));
  }
}

// ---------- keyboard ----------

addEventListener("keydown", (e) => {
  if (e.metaKey || e.ctrlKey || e.altKey || !box || document.querySelector("dialog[open], :popover-open")) return;
  if (e.target.closest(".term")) return; // it belongs to the agent
  if (e.target.matches("input, select, textarea")) { if (e.key === "Escape") e.target.blur(); return; }
  const r = route();
  const mine = picked(r);
  if (e.key === "Escape" && r.parts.length) go("#/");
  else if (e.key === "Escape" && canvas.isEditing()) arrange(false);
  else if (e.key === "Escape" && queueOpen) openQueue(false);
  else if (e.key === "Escape" && machinesOpen) openMachines(false);
  else if (e.key === "m" && onMap(r)) openMachines(!machinesOpen);
  else if (e.key === "q" && onMap(r) && areas.length) openQueue(!queueOpen);
  else if (e.key === "s" && !NARROW.matches) collapse(!slim());
  else if (e.key === "t" && r.session) go(sessionUrl(r.session, r.view === "timeline" ? "" : "timeline"));
  else if (e.key === "Enter" && !r.session && mine && !e.target.matches("a, button, summary")) go(sessionUrl(mine.event.session_id));
  else if (e.key === "n" && !r.session && mine && box.items.length > 1) { skipped++; next(r); queue(r); $("queue").querySelector("[aria-current]")?.scrollIntoView({ block: "nearest" }); }
  else if (e.key === "d" && mine && onMap(r) && !r.view) clear(mine);
  else if (e.key === "0" && onMap(r)) canvas.fit();
  else if (e.key === "e" && onMap(r) && areas.length) arrange(!canvas.isEditing());
  else return;
  e.preventDefault();
});

addEventListener("hashchange", () => {
  if (location.hash.startsWith("#token=")) return location.reload(); // a new address was pasted into this tab
  if (!$("toast").dataset.sticky) toast("");
  draw();
});
setInterval(() => { if (!document.hidden && !route().session) soon(); }, 60_000); // keeps "5 min" and the break ring honest
await draw();
listen();
