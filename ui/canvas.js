// The map: a frame per project, groups inside it, a card per session, and its subagents wired underneath.
// Unsorted sessions are cards without a frame around them.
// Everything has a fixed place, so a card can change state without moving.
import { UNSORTED, agentMark, agentName, ago, colorOf, description, folder, go, h, icon, inFocus, keysOf, kindOf, label, machineMark, machineOf, name, placeUrl, position, sessionTip, sessionUrl, size, statusOf, where } from "./base.js";
import * as dnd from "./drag.js";

const W = 264, H = 124, GAP = 20, PAD = 20, HEAD = 48, SUB_H = 38, SUB_GAP = 8, SUB_IN = 34, FRAME_GAP = 36, GROUP_PAD = 14, GROUP_HEAD = 42, MAX_SUBS = 5, SNAP = 18, EMPTY_H = 64;

const root = document.getElementById("canvas");
const world = h("div", { className: "world" });
root.append(world);
let view = { x: 0, y: 0, k: 1 };
let bounds = { x: 0, y: 0, w: 0, h: 0 };
let frames = new Map(); // project or group -> rectangle
let places = new Map(); // session -> rectangle
let loners = new Set(); // the sessions in no project, which have a place of their own
let pieces = []; // every element, with the keys it moves along with
let touched = false; // the user has moved the map, so leave it where it is

function apply(smooth) {
  world.classList.toggle("smooth", !!smooth);
  world.style.transform = `translate(${view.x}px, ${view.y}px) scale(${view.k})`;
  root.style.setProperty("--k", view.k);
  root.style.backgroundPosition = `${view.x}px ${view.y}px`;
  root.style.backgroundSize = `${24 * view.k}px ${24 * view.k}px`;
}

/** An elbow from the card's left edge to each subagent. */
function wires({ lines, height }, x, y) {
  const ns = "http://www.w3.org/2000/svg";
  const svg = document.createElementNS(ns, "svg");
  for (const [k, v] of Object.entries({ class: "wires", width: W, height })) svg.setAttribute(k, v);
  Object.assign(svg.style, { left: x + "px", top: y + "px" });
  const path = document.createElementNS(ns, "path");
  path.setAttribute("d", lines.map(([from, toX, toY]) => `M18 ${from} V${toY - 8} q0 8 8 8 H${toX}`).join(" "));
  svg.append(path);
  return svg;
}

/** A line from an agent to one that it started. `at` gives the card of a session, also while it is being dragged. */
function link(from, to, at) {
  const ns = "http://www.w3.org/2000/svg";
  const g = document.createElementNS(ns, "g");
  const [path, end] = ["path", "circle"].map((n) => g.appendChild(document.createElementNS(ns, n)));
  end.setAttribute("r", 4);
  const draw = () => {
    const [a, b] = [at(from), at(to)];
    // From side to side if there is room between them, otherwise from top or bottom.
    const across = b.x >= a.x + W || a.x >= b.x + W;
    const [fx, fy, tx, ty] = across ? (b.x > a.x ? [a.x + W, a.y + H / 2, b.x, b.y + H / 2] : [a.x, a.y + H / 2, b.x + W, b.y + H / 2])
      : b.y > a.y ? [a.x + W / 2, a.y + H, b.x + W / 2, b.y] : [a.x + W / 2, a.y, b.x + W / 2, b.y + H];
    const bend = Math.max(24, (across ? Math.abs(tx - fx) : Math.abs(ty - fy)) / 2);
    const [cx, cy] = across ? [Math.sign(tx - fx) * bend, 0] : [0, Math.sign(ty - fy) * bend];
    path.setAttribute("d", `M${fx} ${fy} C${fx + cx} ${fy + cy} ${tx - cx} ${ty - cy} ${tx} ${ty}`);
    end.setAttribute("cx", tx - Math.sign(cx) * 4); // whole, just outside the card
    end.setAttribute("cy", ty - Math.sign(cy) * 4);
  };
  draw();
  return { g, draw };
}
let links = [];
/** The card of a session, moved along with what is being dragged. */
const cardAt = (key) => { const p = places.get(key), d = grip?.live && p.within.includes(grip.key) ? grip.by : [0, 0]; return { x: p.x + d[0], y: p.y + d[1] }; };

/** Subagents in parent-first order with their depth. */
function tree(agents) {
  const out = [];
  const known = new Set(agents.map((a) => a.agent_id));
  const add = (parent, depth) => agents.filter((a) => (known.has(a.parent) ? a.parent : null) === parent).forEach((a) => { out.push({ ...a, depth }); if (depth < 3) add(a.agent_id, depth + 1); });
  add(null, 0);
  return out;
}

function measure(s) {
  const all = tree(s.agents);
  const subs = all.slice(0, MAX_SUBS);
  const rows = subs.length + (all.length > subs.length ? 1 : 0);
  const at = (i) => H + 12 + i * (SUB_H + SUB_GAP);
  const lines = subs.map((a, i) => [H, SUB_IN + a.depth * 14, at(i) + SUB_H / 2]);
  return { s, subs, hidden: all.length - subs.length, at, lines, height: H + (rows ? 12 + rows * (SUB_H + SUB_GAP) - SUB_GAP : 0) };
}

/** Cards in columns: each new one goes under the shortest. */
function columns(list, pad, head) {
  const cols = Math.min(3, Math.ceil(Math.sqrt(list.length)));
  const heights = Array(cols).fill(head);
  const cards = list.map((m) => {
    const c = heights.indexOf(Math.min(...heights));
    const y = heights[c];
    heights[c] += m.height + GAP;
    return { m, x: pad + c * (W + GAP), y };
  });
  return { cards, w: pad * 2 + cols * W + (cols - 1) * GAP, h: Math.max(...heights) - GAP + pad };
}

/** Boxes in rows no wider than `limit`. */
function shelves(boxes, limit, gap) {
  let [x, y, row, w] = [0, 0, 0, 0];
  const spots = boxes.map((b) => {
    if (x && x + b.w > limit) [x, y, row] = [0, y + row + gap, 0];
    const spot = { x, y };
    x += b.w + gap;
    row = Math.max(row, b.h);
    w = Math.max(w, x - gap);
    return spot;
  });
  return { spots, w, h: y + row };
}

/** The row width that scores best. */
function bestShelves(boxes, gap, score) {
  let best = null;
  let limit = 0;
  for (const b of boxes) {
    limit += b.w + gap;
    const value = score(shelves(boxes, limit, gap));
    if (!best || value > best.value * 1.01) best = { value, limit };
  }
  return best?.limit || 0;
}

/** One project: its groups first, then the sessions in no group. */
function block({ key, groups, loose }) {
  const parts = [...groups].sort(([a], [b]) => a.localeCompare(b, "en", { numeric: true })).map(([k, list]) => ({ key: k, ...columns(list, GROUP_PAD, GROUP_HEAD) }));
  if (loose.length) parts.push(columns(loose, 0, 0));
  if (!parts.length) return { key, parts, w: PAD * 2 + W, h: HEAD + EMPTY_H + PAD };
  const { spots, w, h } = shelves(parts, bestShelves(parts, GAP, (s) => 1 / Math.max(s.w, s.h * 1.5)), GAP);
  return { key, parts: parts.map((p, i) => ({ ...p, x: PAD + spots[i].x, y: HEAD + spots[i].y })), w: PAD * 2 + w, h: HEAD + h + PAD };
}
let arranged = { members: "", limit: 0, row: 0 };

const near = (a, b) => a.x < b.x + b.w + 12 && b.x < a.x + a.w + 12 && a.y < b.y + b.h + 12 && b.y < a.y + a.h + 12;

/** Moves boxes down until none overlap. Earlier ones keep their place. */
function settle(boxes) {
  const out = [];
  for (const b of boxes) {
    const s = { ...b };
    for (let hit; (hit = out.find((o) => near(s, o))); ) s.y = hit.y + hit.h + FRAME_GAP;
    out.push(s);
  }
  return out;
}
const readingOrder = (a, b) => a.y - b.y || a.x - b.x;

/** The nearest place to `me` where it covers none of the others. */
function nearestFree(me, others) {
  let best = null;
  for (const x of [me.x, ...others.flatMap((o) => [o.x - me.w - GAP, o.x + o.w + GAP])]) {
    for (const y of [me.y, ...others.flatMap((o) => [o.y - me.h - GAP, o.y + o.h + GAP])]) {
      const far = Math.hypot(x - me.x, y - me.y);
      if ((!best || far < best.far) && !others.some((o) => near({ ...me, x, y }, o))) best = { x, y, far };
    }
  }
  return { ...me, x: best.x, y: best.y };
}

/** Projects and unsorted sessions where the user put them. The rest go below those: projects first, then sessions in neat rows. */
function arrange(blocks, cards, { limit, row }) {
  const spots = new Map();
  const fixed = [...blocks, ...cards].filter((b) => b.at).map(({ key, at: [x, y], w, h }) => ({ key, x, y, w, h }));
  // One that has grown since then pushes down the ones it would cover.
  for (const b of settle(fixed.sort(readingOrder))) spots.set(b.key, b);
  const below = (boxes, wide, gap) => {
    const rest = boxes.filter((b) => !b.at);
    const over = around([...spots.values()]);
    const top = spots.size ? over.y + over.h + FRAME_GAP : 0;
    shelves(rest, Math.max(wide, over.w), gap).spots.forEach(({ x, y }, i) => spots.set(rest[i].key, { x: over.x + x, y: top + y, w: rest[i].w, h: rest[i].h }));
  };
  below(blocks, limit, FRAME_GAP);
  below(cards, row, GAP);
  return spots;
}
function around(boxes) {
  if (!boxes.length) return { x: 0, y: 0, w: 0, h: 0 };
  const [x, y] = [Math.min(...boxes.map((b) => b.x)), Math.min(...boxes.map((b) => b.y))];
  return { x, y, w: Math.max(...boxes.map((b) => b.x + b.w)) - x, h: Math.max(...boxes.map((b) => b.y + b.h)) - y };
}

/** `shown` lists the projects in order, because an empty one has no sessions to tell of it, and Unsorted if it has any. */
export function draw(nodes, shown, { focus, muted, selected }) {
  const projects = new Map(shown.map((key) => [key, { key, groups: new Map(), loose: [] }]));
  for (const n of nodes) {
    const { project, group } = keysOf(n);
    const p = projects.get(project);
    (group ? p.groups.get(group) || p.groups.set(group, []).get(group) : p.loose).push(measure(n));
  }
  const cards = (projects.get(UNSORTED)?.loose || []).map((m) => ({ key: keysOf(m.s).session, m, at: m.s.at, w: W, h: m.height }));
  projects.delete(UNSORTED);
  [frames, places, pieces, loners] = [new Map(), new Map(), [], new Set(cards.map((c) => c.key))];
  const blocks = [...projects.values()].map((p) => ({ ...block(p), at: position(p.key) }));
  // The arrangement changes only when sessions come, go or are moved, never because one changed state.
  const members = innerWidth + "x" + innerHeight + shown.join() + nodes.map((n) => Object.values(keysOf(n))).join();
  if (members !== arranged.members) {
    const v = room();
    const fits = (s) => Math.min(1, v.w / s.w, v.h / s.h);
    arranged = { members, limit: bestShelves(blocks, FRAME_GAP, fits), row: bestShelves(cards, GAP, fits) };
  }
  const spots = arrange(blocks, cards, arranged);
  bounds = around([...spots.values()]);

  // `keys` is what the piece belongs to, so that dragging one thing takes its parts along.
  const add = (el, ...keys) => pieces.push({ el, keys });
  const held = (n) => muted || !inFocus(focus, n);
  const put = (m, x, y, ...around) => {
    const key = keysOf(m.s).session;
    const dim = held(m.s);
    places.set(key, { x, y, w: W, h: m.height, within: [key, ...around] });
    if (m.lines.length) add(wires(m, x, y), key, ...around);
    add(card(m.s, x, y, dim && m.s.level !== "critical", selected === key), key, ...around);
    add(bin(key, label(m.s), { left: x + W - 38 + "px", top: y + 8 + "px" }), key, ...around);
    m.subs.forEach((a, i) => add(sub(m.s, a, x + SUB_IN + a.depth * 14, y + m.at(i), dim), key, ...around));
    if (m.hidden) add(h("div", { className: "sub more", "data-key": key, style: { left: x + SUB_IN + "px", top: y + m.at(m.subs.length) + "px", width: W - SUB_IN + "px" } }, `${m.hidden} more subagents`), key, ...around);
  };
  for (const b of blocks) {
    const { x, y } = spots.get(b.key);
    const cards = b.parts.flatMap((p) => p.cards.map((c) => c.m.s));
    add(frame(b.key, x, y, b, (muted || (focus.length > 0 && !focus.includes(b.key))) && cards.every(held), selected), b.key);
    if (!b.parts.length) add(h("div", { className: "vacant", "data-key": b.key, style: { left: x + PAD + "px", top: y + HEAD + "px", width: W + "px", height: EMPTY_H + "px" } }, size(b.key) ? "Only older sessions" : "Drag sessions here"), b.key);
    for (const p of b.parts) {
      const [px, py] = [x + p.x, y + p.y];
      if (p.key) {
        add(frame(p.key, px, py, p, p.cards.every((c) => held(c.m.s)), selected), p.key, b.key);
      }
      for (const c of p.cards) put(c.m, px + c.x, py + c.y, p.key, b.key);
    }
  }
  for (const c of cards) put(c.m, spots.get(c.key).x, spots.get(c.key).y);
  const active = document.activeElement?.dataset?.node; // keep keyboard focus across redraws
  // Over the frames and under the cards.
  const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
  svg.setAttribute("class", "links");
  links = nodes.filter((n) => n.parent && places.has("session:" + n.parent)).map((n) => {
    const l = link("session:" + n.parent, "session:" + n.session_id, cardAt);
    if (held(n) && nodes.some((p) => p.session_id === n.parent && held(p))) l.g.setAttribute("class", "dim");
    svg.append(l.g);
    return l;
  });
  const under = (p) => p.el.matches(".frame, .vacant");
  world.replaceChildren(...pieces.filter(under).map((p) => p.el), svg, ...pieces.filter((p) => !under(p)).map((p) => p.el));
  if (active) world.querySelector(`[data-node="${CSS.escape(active)}"]`)?.focus({ preventScroll: true });
  if ((!touched && !selected) || !drawn) fit(drawn);
  drawn = true;
}
let drawn = false;

function frame(key, x, y, { w, h: height }, dim, selected) {
  const kind = kindOf(key);
  const url = placeUrl(key);
  frames.set(key, { x, y, w, h: height });
  return h("div", { className: `frame ${kind}${dim ? " dim" : ""}${selected === key ? " selected" : ""}`, "data-key": key, "data-tint": colorOf(key), onclick: () => go(url), style: { left: x + "px", top: y + "px", width: w + "px", height: height + "px" } },
    h("a", { className: "frame-name", href: url, "data-node": key, title: description(key) || `Click to rename this ${kind}, describe it or focus on it` }, name(key), folder(key) && h("span", { className: "folder" }, folder(key))),
    bin(key, name(key)));
}
/** Appears while the pointer is on the thing it deletes. */
function bin(key, text, style = {}) {
  return h("button", { className: "icon-btn bin", "data-key": key, "data-node": "bin-" + key, title: `Delete this ${kindOf(key)}`, "aria-label": `Delete ${text}`, style, onclick: (e) => { e.stopPropagation(); context.remove(key); } }, icon("trash"));
}

function card(s, x, y, dim, selected) {
  const st = statusOf(s.status, s.level);
  return h("a", { className: `node ${st.tone}${dim ? " dim" : ""}${selected ? " selected" : ""}${s.visiting ? " visiting" : ""}${machineOf(s.session_id).up ? "" : " away"}`, href: sessionUrl(s.session_id), "data-node": s.session_id, "data-key": "session:" + s.session_id, "data-tint": s.color, title: sessionTip(s, label(s)),
    "aria-label": [`${st.label}: ${label(s)}`, name(keysOf(s).project), agentName(s), where(s.session_id), s.parent && places.has("session:" + s.parent) && "started by another agent"].filter(Boolean).join(", "), style: { left: x + "px", top: y + "px", width: W + "px", height: H + "px" } },
    h("div", { className: "node-title" }, label(s)), machineMark(s.session_id),
    h("div", { className: "node-foot" }, h("span", { className: "chip " + st.tone, title: st.hint }, icon(st.icon), st.label), h("span", { className: "dim foot-end" }, s.visiting && h("span", { className: "pin", title: "Hidden, closed or inactive: it is only here while it is open. Pin it in its panel to keep it here" }, icon("hide")), s.pinned && h("span", { className: "pin", title: "Pinned: it stays on the canvas, whatever its age. Change that in its panel" }, icon("pin")), agentMark(s), ago(s.since))));
}

function sub(s, a, x, y, dim) {
  const [i, text] = { waiting: ["shield", "needs you"], working: ["spark", "working"], done: ["check", "done"] }[a.status];
  return h("a", { className: `sub ${a.status}${dim ? " dim" : ""}`, href: sessionUrl(s.session_id, "timeline", { agent: a.agent_id }), title: `${a.label} (${text})`, "aria-label": `Subagent ${a.label}, ${text}`,
    "data-node": s.session_id + a.agent_id, "data-key": "session:" + s.session_id, style: { left: x + "px", top: y + "px", width: W - (x - places.get("session:" + s.session_id).x) + "px" } }, icon(i), h("span", {}, a.label));
}

// ---------- moving around ----------

// On narrow windows the panel lies over the map instead of beside it.
const room = () => {
  const pad = innerWidth > 900 ? 40 : 16;
  return { left: pad, top: 136, w: widthAtRest() - 2 * pad, h: root.clientHeight - 136 - 68 };
};
/** The map's width once the panels beside it have finished moving, so that the map can move along with them. */
function widthAtRest() {
  const moving = document.getAnimations().filter((a) => a instanceof CSSTransition && a.effect.target.matches("#panel, #queue, #machines, #side"));
  const times = moving.map((a) => a.currentTime);
  for (const a of moving) a.currentTime = a.effect.getComputedTiming().endTime - 0.01;
  const width = root.clientWidth;
  moving.forEach((a, i) => { a.currentTime = times[i] ?? 0; });
  return width;
}

function show(r, smooth, max = 1) {
  const v = room();
  const k = Math.max(0.35, Math.min(max, v.w / r.w, v.h / r.h));
  view = { k, x: v.left + Math.max(0, (v.w - r.w * k) / 2) - r.x * k, y: v.top + Math.max(0, (v.h - r.h * k) / 2) - r.y * k };
  apply(smooth);
}
export function fit(smooth = true) {
  if (bounds.w) show(bounds, smooth);
  touched = false;
}
export function toFrame(key) {
  if (!frames.has(key)) return;
  touched = true;
  show(frames.get(key), true);
}
/** Moves the map only if the card or frame is hidden, for example behind the panel. */
export function reveal(key) {
  const p = places.get(key) || frames.get(key);
  if (!p) return;
  const v = room();
  const [l, t] = [p.x * view.k + view.x, p.y * view.k + view.y];
  const [r, b] = [l + p.w * view.k, t + (places.has(key) ? H : p.h) * view.k];
  const [right, bottom] = [v.left + v.w + 20, root.clientHeight - 20];
  // If it does not fit, its top left corner matters most.
  const dx = l < 20 ? 20 - l : r > right ? Math.max(right - r, 20 - l) : 0;
  const dy = t < v.top ? v.top - t : b > bottom ? Math.max(bottom - b, v.top - t) : 0;
  if (!dx && !dy) return;
  view.x += dx;
  view.y += dy;
  apply(true);
}
export function zoomBy(f, cx = root.clientWidth / 2, cy = root.clientHeight / 2, smooth = true) {
  const k = Math.max(0.35, Math.min(1.6, view.k * f));
  view = { k, x: cx - ((cx - view.x) * k) / view.k, y: cy - ((cy - view.y) * k) / view.k };
  touched = true;
  apply(smooth);
}

root.addEventListener("wheel", (e) => {
  e.preventDefault();
  if (e.ctrlKey || e.metaKey) {
    const b = root.getBoundingClientRect();
    return zoomBy(Math.exp(-e.deltaY / 200), e.clientX - b.left, e.clientY - b.top, false);
  }
  view.x -= e.deltaX;
  view.y -= e.deltaY;
  touched = true;
  apply();
}, { passive: false });

let drag = null; // moving the map
let moved = false;
root.addEventListener("pointerdown", (e) => {
  if (e.button) return;
  moved = false;
  const key = e.target.closest("[data-key]")?.dataset.key;
  if ((editing || e.altKey) && key) grip = { key, sx: e.clientX, sy: e.clientY, from: toWorld(e), live: false, target: null };
  else drag = { x: e.clientX - view.x, y: e.clientY - view.y, sx: e.clientX, sy: e.clientY };
});
addEventListener("pointermove", (e) => {
  const d = drag || grip;
  if (!d || (!moved && Math.hypot(e.clientX - d.sx, e.clientY - d.sy) < 5)) return;
  moved = true;
  if (grip) return carry(e);
  touched = true;
  root.classList.add("dragging");
  view.x = e.clientX - drag.x;
  view.y = e.clientY - drag.y;
  apply();
});
const stop = () => { drag = null; root.classList.remove("dragging"); };
addEventListener("pointerup", () => { stop(); release(true); setTimeout(() => { moved = false; }); });
addEventListener("pointercancel", () => { stop(); release(false); });
root.addEventListener("click", (e) => {
  if (moved) { e.preventDefault(); e.stopPropagation(); } // the end of a drag is not a click
  else if (e.altKey) { // browsers download a link that is clicked with Alt held
    const href = e.target.closest("a")?.getAttribute("href");
    e.preventDefault();
    if (href) go(href);
  } else if (!e.target.closest("[data-key]")) context.close();
}, true);
root.addEventListener("dragstart", (e) => e.preventDefault());

// ---------- arranging: drag a session or group onto something, or a project or unsorted session anywhere ----------

let context = {}; // { move, place, remove, close }
export const setup = (c) => { context = c; };
let editing = false;
let grip = null; // what is being dragged

const toWorld = (e) => { const b = root.getBoundingClientRect(); return { x: (e.clientX - b.left - view.x) / view.k, y: (e.clientY - b.top - view.y) / view.k }; };
export const isEditing = () => editing;
export function edit(on) { editing = on; arranging(on); document.body.classList.toggle("editing", on); }
const arranging = (on) => document.body.classList.toggle("arranging", on);
const isCard = (key) => kindOf(key) === "session";
/** Everything with a place of its own: projects and unsorted sessions. */
const movables = () => [...[...frames].filter(([k]) => kindOf(k) === "project"), ...[...places].filter(([k]) => loners.has(k))].map(([key, f]) => ({ key, ...f }));

/** Where everything goes when `key` is put at a spot. A project stays there and the others make room; a session takes the
 * nearest free place. All are included, so that nothing else shifts later. */
export function placed(key, at) {
  const others = movables().filter((o) => o.key !== key).sort(readingOrder);
  const me = { w: W, h: H, ...(frames.get(key) || places.get(key)), key, ...at };
  return (isCard(key) ? [nearestFree(me, others), ...others] : settle([me, ...others])).map((b) => [b.key, b.x, b.y]);
}

/** Lines something up with its neighbours: the same edges, or the usual gap beside them. */
function snap(me, x, y) {
  const others = movables().filter((o) => o.key !== me.key).map((o) => ({ ...o, gap: isCard(o.key) && isCard(me.key) ? GAP : FRAME_GAP }));
  const nearest = (v, edges) => edges.reduce((best, x) => (Math.abs(x - v) < Math.abs(best - v) ? x : best), Infinity);
  const pull = (v, edges) => { const to = nearest(v, edges); return Math.abs(to - v) * view.k < SNAP ? to : v; };
  return [pull(x, others.flatMap((o) => [o.x, o.x + o.w - me.w, o.x + o.w + o.gap, o.x - me.w - o.gap])),
    pull(y, others.flatMap((o) => [o.y, o.y + o.h - me.h, o.y + o.h + o.gap, o.y - me.h - o.gap]))];
}

function carry(e) {
  const at = toWorld(e);
  const mine = pieces.filter((p) => p.keys.includes(grip.key));
  if (!grip.live) { grip.live = true; root.classList.add("carrying"); for (const p of mine) p.el.classList.add("lifted"); }
  let [dx, dy] = [at.x - grip.from.x, at.y - grip.from.y];
  const start = frames.get(grip.key) || places.get(grip.key);
  const project = kindOf(grip.key) === "project";
  if (!project) {
    grip.target = dnd.aim(grip.key, e);
    dnd.show(grip.target?.to === "here" ? null : grip.target, e);
  }
  if (project || (isCard(grip.key) && grip.target?.free)) {
    const [x, y] = snap({ key: grip.key, ...start }, start.x + dx, start.y + dy);
    [dx, dy] = [x - start.x, y - start.y];
  }
  grip.at = { x: start.x + dx, y: start.y + dy };
  grip.by = [dx, dy];
  for (const p of mine) p.el.style.transform = `translate(${dx}px, ${dy}px)`;
  for (const l of links) l.draw();
}

async function release(drop) {
  const g = grip;
  grip = null;
  if (!g?.live) return;
  dnd.hide();
  root.classList.remove("carrying");
  let done = false; // the redraw put everything in its new place
  if (drop && kindOf(g.key) === "project") {
    touched = true;
    done = await context.place(placed(g.key, g.at), `Moved ${name(g.key)}. `);
  } else if (drop && g.target) {
    if (g.target.free) touched = true;
    done = await context.move(g.key, g.target.to, g.target.free ? g.at : null);
  }
  if (done) return;
  for (const p of pieces) { p.el.classList.remove("lifted"); p.el.style.transform = ""; }
  for (const l of links) l.draw();
}
/** Where a card goes on the map when it is dropped from outside, with the pointer in its middle. */
export const spotAt = (e) => { const p = toWorld(e); return { x: p.x - W / 2, y: p.y - H / 2 }; };
/** Where the frame of a new project goes, so that what was dropped at this spot stays there. */
export const frameAt = ({ x, y }) => ({ x: x - PAD, y: y - HEAD });

// Holding Alt (Option on a Mac) arranges without turning edit mode on.
addEventListener("keydown", (e) => {
  if (e.key === "Alt" && root.clientWidth) { e.preventDefault(); arranging(true); }
  else if (e.key === "Escape" && grip) { e.stopImmediatePropagation(); release(false); }
}, true);
addEventListener("keyup", (e) => { if (e.key === "Alt") arranging(editing); });
addEventListener("blur", () => { arranging(editing); release(false); });
// Only the window changing size refits the map. Opening the panel leaves it where it was.
addEventListener("resize", () => { if (!touched && document.getElementById("panel").hidden) fit(false); });
