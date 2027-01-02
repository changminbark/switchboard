// The side panel: one session as a card first, with the timeline and the agent's state behind tabs.
import { DID, agentMark, ago, api, brief, clock, colorOf, count, describe, description, duration, focusButton, fold, foldAll, folders, h, headline, icon, inside, keysOf, kept, kindOf, known, label, lastSeen, machineMark, machineOf, name, noTerminal, open, placeUrl, renameButton, renameIn, renamed, sessionTip, sessionUrl, since, size, statusOf, where } from "./base.js";
import { changedBy, changes as diffs, flagChips, partName, partUrl } from "./changes.js";
import { drawLine } from "./line.js";
import { formatting, words } from "./markdown.js";
import { answering, asker, asks as headed, controls, what } from "./requests.js";
import { Live } from "./terminal.js";

const panel = document.getElementById("panel");
const enc = encodeURIComponent;
const raws = new Map(); // full events already fetched

let context = {}; // what app.js offers, such as refresh and clear
export const setup = (c) => { context = c; };

// ---------- small parts ----------

const LEVELS = ["quiet", "normal", "high", "critical"];
function meter(risk) {
  const n = LEVELS.indexOf(risk.level);
  const label = ["Read-only", "Ordinary", "High risk", "Critical risk"][n];
  return h("div", { className: "meter " + risk.level, title: "Set by fixed rules that read the command, not what a script does once it runs. Advice, not a guarantee." }, h("div", { className: "bars", role: "img", "aria-label": label }, LEVELS.map((_, i) => h("i", { className: i <= n ? "on" : "" }))), h("strong", {}, label),
    !risk.rules.length && h("span", { className: "dim" }, "no rule matched"));
}
const rules = (risk) => risk.rules.map((r) => h("p", { className: "small" }, r.why, h("span", { className: "dim" }, " · matched "), h("code", {}, r.matched), h("span", { className: "dim" }, " · "), h("a", { href: `#/rules?rule=${enc(r.rule)}`, title: "See this rule, change its level or turn it off" }, `rule ${r.rule}`)));

/** The agent's words, cut short until the user asks for all of them. */
function said(key, text, caption) {
  const all = open.has(key);
  const toggle = () => { all ? open.delete(key) : open.add(key); context.refresh(); };
  return h("figure", { className: "say" }, h("blockquote", { className: all ? "" : "clamp" }, words(text)), h("figcaption", {}, h("button", { className: "expand", "aria-expanded": String(all), onclick: toggle }, all ? "Show less" : "Show all"), caption));
}
/** Drops "Show all" where everything already fits. */
function trim() {
  for (const f of panel.querySelectorAll(".say")) {
    const q = f.querySelector(".clamp");
    if (!q || q.scrollHeight > q.clientHeight + 1) continue;
    f.querySelector(".expand").remove();
    q.classList.remove("clamp");
  }
}
function stated(intent, id) {
  if (!intent) return h("p", { className: "dim small" }, "No stated intent");
  const from = { transcript: "stated by the agent", live: "stated by the agent, matched by time", description: "stated in the call's description" }[intent.source];
  return said("say" + id, intent.text, h("span", { title: "What the agent said it was doing, in its own words. Switchboard never guesses at reasons." }, from));
}

const options = (qs) => (qs || []).map((q) => [qs.length > 1 && h("p", {}, q.question), h("div", { className: "options" }, (q.options || []).map((o) => h("div", { title: o.description || "" }, h("strong", {}, o.label), o.description && h("span", { className: "dim" }, brief(o.description, 90)))))]);

let dock = null; // the open session's terminal, under everything else. It stays in place while the rest is redrawn
function docked(id) {
  if (dock && dock.session !== id) { dock.dispose(); dock = null; }
  if (id && !dock) { dock = new Live(id, { toast: (t) => context.toast(t) }); panel.append(dock.el); }
}
/** Replaces everything in the panel except the terminal. */
function redrawn(...parts) {
  for (const el of [...panel.children]) if (el !== dock?.el) el.remove();
  panel.prepend(...parts);
}

/** The one thing this session needs. */
function need(item, more, id, c) {
  const st = statusOf(item.kind, item.level);
  const e = item.event;
  const asks = item.kind === "approval" || item.kind === "question";
  const rest = [h("button", { onclick: () => context.clear(item), title: asks ? "Takes this out of your queue without answering it. Use it if the request is no longer on screen in the terminal" : "Takes this out of your queue. From then on, only what happens afterwards counts as new" }, asks ? "Dismiss" : "Mark reviewed", h("kbd", {}, "d")),
    more > 0 && h("span", { className: "dim small" }, `and ${more} more after this`)];
  return h("section", { className: "need " + st.tone },
    h("div", { className: "need-head" }, h("span", { className: "tile " + st.tone }, icon(st.icon)), h("div", {}, h("div", { className: "small dim" }, `${st.label} · ${ago(item.since)}`, asker(item)), h("h2", {}, item.kind === "finished" ? "Finished. Is it what you wanted?" : headed(item)))),
    item.kind === "approval" && [what(e), h("p", { className: "small dim" }, "in ", h("code", {}, e.cwd)), meter(e.risk), stated(item.intent, e.id),
      e.risk.rules.length > 0 && fold(`rules${e.id}`, "Why it is flagged", () => rules(e.risk))],
    item.kind === "question" && !c.answerable.includes(e.id) && options(e.detail.questions),
    asks && controls(item, { answerable: c.answerable, terminal: c.terminal, redraw: context.refresh, done: context.redraw, toast: context.toast, extra: rest }),
    (item.kind === "finished" || item.kind === "failure") && e.detail.message && said("say" + e.id, e.detail.message, h("a", { href: sessionUrl(id, "timeline", { focus: e.id }) }, "Read it in the timeline")),
    !asks && h("div", { className: "row-actions" }, rest));
}

/** What the agent did, as one bar split by kind of action. */
function did(counts) {
  const parts = DID.map((d) => ({ ...d, n: d.cats.reduce((s, c) => s + (counts[c] || 0), 0) })).filter((d) => d.n);
  if (!parts.length) return null;
  return h("div", { className: "did" },
    h("div", { className: "bar", role: "img", "aria-label": parts.map((p) => `${p.label} ${p.n}`).join(", ") }, parts.map((p) => h("i", { className: "c-" + p.key, style: { "flex-grow": p.n }, title: `${p.label}: ${p.n}` }))),
    h("div", { className: "legend" }, parts.map((p) => h("span", {}, h("i", { className: "c-" + p.key }), p.label, " ", h("strong", {}, p.n)))));
}

/** A number that opens into the list behind it. */
function tile(id, key, ico, label, lines, preset, tone) {
  const n = lines.shown.length + lines.more;
  const isOpen = open.has(id + key) && n > 0;
  return { has: n > 0, list: isOpen && h("ul", { className: "lines" }, lines.shown.map((l) => h("li", {}, h("a", { href: l.url || sessionUrl(id, "timeline", { focus: l.events.at(-1) }), title: [l.text, ...(l.parts || []).map(partName)].join("\n") }, l.text), l.parts?.length > 0 && h("span", { className: "dim" }, " · ", l.parts.map(partName).join(", ")), l.events.length > 1 && h("span", { className: "dim" }, ` ×${l.events.length}`))),
      lines.more > 0 && h("li", {}, h("a", { href: preset ? sessionUrl(id, "timeline", preset) : sessionUrl(id, "changes") }, preset ? `${lines.more} earlier` : `${lines.more} more`))),
    el: h("button", { className: "stat" + (n && tone ? " " + tone : ""), disabled: !n, "aria-expanded": String(isOpen), onclick: () => { for (const k of ["files", "fails", "compacted"]) if (k !== key) open.delete(id + k); isOpen ? open.delete(id + key) : open.add(id + key); context.refresh(); } },
      icon(ico), h("strong", {}, n), h("span", {}, label)) };
}

// ---------- the card ----------

/** What happened since the user last marked the session reviewed, or one clear statement that nothing did. */
function changes(id, c, tiles) {
  const seen = c.last_reviewed;
  const flagged = c.changed.files.flatMap((f) => f.flags);
  if (!c.actions && !c.acted && !tiles.some((t) => t.has)) {
    return h("section", { className: "since none" }, h("span", { className: "tile small done" }, icon("check")),
      h("div", {}, h("strong", {}, seen ? "Nothing new since you last reviewed" : "Nothing has happened yet"), seen && h("div", { className: "dim small" }, `You marked this reviewed ${since(seen)}`)));
  }
  return h("section", { className: "since" },
    h("div", { className: "since-head" }, icon("eye"), h("strong", {}, seen ? "Since you last reviewed" : "So far"), h("span", { className: "when", title: seen ? "When you last pressed Mark reviewed" : "This starts over each time you press Mark reviewed" }, seen ? since(seen) : "not reviewed yet")),
    h("div", { className: "stats" }, tiles.map((t) => t.el)), tiles.find((t) => t.list)?.list, flagged.length > 0 && h("a", { className: "flagged", href: sessionUrl(id, "changes"), title: "See what changed there" }, flagChips(flagged, true)), c.changed.saved > 0 && h("p", { className: "small" }, h("a", { href: sessionUrl(id, "changes"), title: "Notes, pictures and other files it wrote outside the project" }, count(c.changed.saved, "saved file"))), did(c.counts),
    c.fixed > 0 && h("p", { className: "dim small" }, `${count(c.fixed, "failure")} later passed and ${c.fixed === 1 ? "is" : "are"} not counted.`));
}

async function now(id, query, c) {
  // Compared versions say more than the names of edited files, but there are none for what happened before an update.
  const net = c.changed.files;
  const lines = { shown: net.slice(0, 5).map((f) => ({ url: partUrl(id, f), text: f.name, events: [], parts: f.parts })), more: Math.max(0, net.length - 5) + c.changed.more };
  const compared = net.length > 0 || c.changed.saved > 0;
  const files = compared ? tile(id, "files", "pencil", lines.shown.length + lines.more === 1 ? "file changed" : "files changed", lines, null)
    : tile(id, "files", "pencil", c.files.shown.length + c.files.more === 1 ? "file edited" : "files edited", c.files, { preset: "changes" });
  const fails = tile(id, "fails", "alert", c.failures.shown.length + c.failures.more === 1 ? "failure" : "failures", c.failures, {}, "bad");
  const compacted = tile(id, "compacted", "layers", c.compactions.shown.length + c.compactions.more === 1 ? "compaction" : "compactions", c.compactions, {});
  const st = statusOf(c.status);
  return [
    c.needs.length ? need(c.needs[0], c.needs.length - 1, id, c) : h("section", { className: "need calm" }, h("div", { className: "need-head" }, h("span", { className: "tile " + st.tone }, icon(st.icon)), h("div", {}, h("div", { className: "small dim" }, st.label), h("h2", {}, "Nothing needed from you")))),
    changes(id, c, [files, fails, compacted]),
    !c.terminal && !c.trashed && h("section", { className: "last" }, c.last_message && c.needs[0]?.kind !== "finished" && [h("h3", {}, "What it said last"), said("last" + id, c.last_message, null)],
      h("p", { className: "dim small" }, icon("terminal"), c.status === "ended" ? "This session has ended, so there is no terminal." : noTerminal(id))),
    h("label", { className: "sticky", title: "Only you see this. It is here when you come back to the session" }, icon("note"), h("input", { id: "note", value: c.note || "", maxLength: 500, placeholder: "Leave yourself a note for next time", "aria-label": "Note to self", onchange: (e) => api(`/sessions/${enc(id)}/note`, { text: e.target.value }) })),
    c.incomplete && h("p", { className: "dim small" }, "Switchboard was not running when this session started, so the beginning is missing."),
  ];
}

// ---------- timeline ----------

const CATEGORIES = ["user", "read", "edit", "execute", "network", "vcs", "delegate", "memory", "other"];

function details(id, v, changed = []) {
  const { event: e, intent, related } = v;
  const d = e.detail;
  const end = related.findLast((r) => r.ref_id === e.id && r.kind.startsWith("tool_"));
  const out = end?.detail || d;
  const show = (title, text, cls = "") => text && [h("h4", {}, title), h("pre", { className: cls }, text)];
  const message = (title, text) => text && (formatting() ? [h("h4", {}, title), h("div", { className: "words" }, words(text))] : show(title, text));
  return h("div", { className: "detail" },
    e.tool_call_id && e.kind !== "question_asked" && [stated(intent, e.id), meter(e.risk), rules(e.risk)],
    show("Command", d.command), !d.command && show(d.paths ? "Files" : "File", d.paths?.join("\n") || d.path), message(e.kind === "context_compacted" ? "Summary" : "Text", d.text || d.message || d.summary || d.plan_text), show("Input", d.input), options(d.questions),
    changedBy(id, changed),
    d.old != null && !changed.length && [show("Before", d.old, "del"), show("After", d.new, "add")],
    show("Error", out.error), show("Output", out.output),
    d.inferred && h("p", { className: "dim small" }, "You answered in the terminal. Switchboard worked this out from what happened next."),
    h("p", { className: "small dim" }, new Date(e.ts).toLocaleString(), end?.detail.duration_ms != null && ` · took ${duration(end.detail.duration_ms)}`, e.cwd && [" · in ", h("code", {}, e.cwd)]),
    fold("raw" + e.id, "Raw payload", () => payload(e.id)));
}
const payloads = new Map();
function payload(id) {
  const el = h("pre", {}, payloads.get(id) || "Loading…");
  const say = (text) => { el.textContent = text; };
  if (!payloads.has(id)) api(`/events/${id}/raw`).then((raw) => { payloads.set(id, JSON.stringify(raw, null, 2)); say(payloads.get(id)); }, (e) => say(e.message));
  return el;
}

function step(id, r, focus) {
  if (r.type === "reads") {
    return h("li", { className: "step group" }, h("span", { className: "mark" }, icon("eye")), fold("g" + r.rows[0].event.id, h("span", {}, r.label[0].toUpperCase() + r.label.slice(1)), () => h("ol", { className: "steps" }, r.rows.map((x) => step(id, x, focus)))));
  }
  const e = r.event;
  const k = describe(e);
  const outcome = r.end?.kind === "tool_error" ? r.end.detail.outcome : e.kind === "turn_end" && e.detail.outcome === "failed" ? "failed" : null;
  const key = "e" + e.id;
  const here = focus === e.id || (r.end && focus === r.end.id);
  if (here && !open.has("-" + key)) open.add(key);
  const isOpen = open.has(key);
  const toggle = () => { isOpen ? (open.delete(key), open.add("-" + key)) : (open.add(key), open.delete("-" + key)); context.refresh(); };
  // It has not happened if there is no result yet, or if it was denied.
  const verb = e.kind === "tool_start" && (!r.end || outcome === "denied" || outcome === "refused") ? { Ran: "Run", Edited: "Edit", Wrote: "Write", Deleted: "Delete" }[k.verb] || k.verb : k.verb;
  const code = (r.changed || []).filter((c) => c.kind === "code_changed");
  const flags = code.flatMap((c) => c.files.flatMap((f) => f.flags));
  const touched = code.reduce((n, c) => n + c.files.length + (c.more || 0), 0);
  const compacted = e.kind === "context_compacted";
  const risky = (e.kind === "tool_start" || e.kind === "approval_requested") && (e.risk.level === "high" || e.risk.level === "critical");
  return h("li", { className: `step${k.mine ? " mine" : ""}${outcome ? " bad" : ""}${here ? " here" : ""}${compacted ? " compacted" : ""}`, "data-ts": e.ts },
    h("span", { className: "mark" }, icon(k.icon)),
    h("button", { className: "line", title: compacted && COMPACTED, "aria-expanded": String(isOpen), onclick: toggle }, h("span", { className: "verb" }, e.agent_id && !e.kind.startsWith("subagent") && h("span", { className: "dim" }, "Subagent · "), verb), " ", k.text && h(k.code ? "code" : "span", { className: "obj" }, k.text)),
    h("span", { className: "tail" }, flags.length > 0 && (flags.length === 1 ? flagChips(flags) : h("span", { className: "chip ask", title: "Open it to see what deserves a second look" }, icon("alert"), count(flags.length, "flag"))), touched > 0 && e.detail.command != null && h("span", { className: "dim small", title: "Files this command changed" }, count(touched, "file")), risky && h("span", { className: "chip " + (e.risk.level === "critical" ? "critical" : "bad") }, icon("shield"), e.risk.level === "critical" ? "Critical" : "High"), outcome && h("span", { className: "chip bad" }, icon("x"), outcome), h("time", {}, clock(e.ts))),
    isOpen && (raws.has(e.id) ? details(id, raws.get(e.id), r.changed) : h("p", { className: "dim small" }, "Loading…")));
}

const COMPACTED = "From here on, the agent works from a summary of everything above, not from the conversation itself";

let arrived = null; // the event in the address that was already unfolded
let layout = localStorage.getItem("timeline") === "line" ? "line" : "list";
function setLayout(v) {
  localStorage.setItem("timeline", (layout = v));
  context.refresh();
}
const picked = new Map(); // session -> the event chosen on the line

function line(id, t, waiting, focus) {
  const turns = t.turns.map((u) => ({ ...u, rows: u.rows.filter((r) => !waiting(r)) })).filter((u) => u.rows.length);
  const rows = turns.flatMap((u) => u.rows);
  const key = (r) => (r.type === "reads" ? r.rows[0].event.id : r.event.id);
  const has = (r, e) => (r.type === "reads" ? r.rows.some((x) => has(x, e)) : r.event.id === e || r.end?.id === e);
  if (focus && !picked.has(id)) picked.set(id, key(rows.find((r) => has(r, focus)) || rows.at(-1)));
  const row = rows.find((r) => key(r) === picked.get(id));
  const pick = (r) => {
    picked.set(id, key(r));
    for (const k of r.type === "reads" ? ["g" + key(r)] : ["e" + key(r)]) { open.add(k); open.delete("-" + k); }
    context.refresh();
  };
  return [drawLine(turns, { key, picked: row && key(row), pick, lastReviewed: t.last_reviewed }),
    row ? h("ol", { className: "steps picked" }, step(id, row, focus)) : h("p", { className: "dim hint-line" }, "Pick a point on the line to see what happened there. The arrow keys move along it.")];
}

async function timeline(id, query) {
  const params = new URLSearchParams(query);
  const focus = Number(params.get("focus")) || null;
  params.delete("focus");
  for (const [k, v] of [...params]) if (!v) params.delete(k);
  const t = await api(`/sessions/${enc(id)}/timeline?${params}`);
  const flat = t.turns.flatMap((u) => u.rows.flatMap((r) => (r.type === "reads" ? r.rows : [r])));
  // Unfold what leads to the event in the address, but only once, so that it can be folded again.
  const arriving = focus && (arrived !== focus || shown !== id + "timeline");
  const reveal = (key) => { open.add(key); open.delete("-" + key); };
  arrived = focus;
  if (arriving) { const r = flat.find((r) => r.event.id === focus || r.end?.id === focus); if (r) reveal("e" + r.event.id); }
  // Results can arrive after a row was opened, so refetch any that had none.
  await Promise.all(flat.filter((r) => open.has("e" + r.event.id) && (!raws.has(r.event.id) || (r.end && !raws.get(r.event.id).related.length))).map(async (r) => raws.set(r.event.id, await api(`/events/${r.event.id}`))));

  const set = (k, v) => { const q = new URLSearchParams(params); v ? q.set(k, v) : q.delete(k); location.replace(sessionUrl(id, "timeline", q)); };
  const presets = [["", "All", "Everything that happened"], ["mine", "My part", "Your prompts, answers and approvals"], ["changes", "Changes", "Edits to files"], ["risky", "Risky", "Actions marked high or critical risk"]];
  const pick = (k, label, opts) => h("select", { id: "f-" + k, "aria-label": label, onchange: (e) => set(k, e.target.value) }, h("option", { value: "" }, label), opts.map(([v, text]) => h("option", { value: v, selected: params.get(k) === String(v) }, text)));
  const extra = ["category", "actor", "risk", "agent", "since", "q"].filter((k) => params.has(k)).length;
  // A call still waiting for approval would show twice, so keep only the request.
  const asked = new Set(flat.filter((r) => r.event.kind === "approval_requested").map((r) => r.event.tool_call_id));
  const waiting = (r) => r.type === "action" && !r.end && asked.has(r.event.tool_call_id) && r.event.id !== focus;
  const filtered = extra > 0 || params.has("preset");

  let divided = !t.last_reviewed;
  const last = t.turns.length - 1;
  const keys = []; // what "Expand all" opens: the prompts, and the reads grouped under them
  const turns = t.turns.map((u, i) => {
    const rows = u.rows;
    const key = `t${id}${u.turn_id || i}`;
    const has = (r) => (r.type === "reads" ? r.rows.some(has) : r.event.id === focus || r.end?.id === focus);
    const first = rows[0].type === "reads" ? rows[0].rows[0].event : rows[0].event;
    const prompt = first.kind === "prompt" ? first : null;
    const fresh = t.last_reviewed && rows.some((r) => (r.type === "reads" ? r.rows[0].event.ts : r.event.ts) > t.last_reviewed);
    const groups = rows.filter((r) => r.type === "reads").map((r) => ["g" + r.rows[0].event.id, r]);
    keys.push(key, ...groups.map(([k]) => k));
    if (arriving && rows.some(has)) for (const k of [key, ...groups.filter(([, r]) => has(r)).map(([k]) => k)]) reveal(k);
    const squeezed = rows.filter((r) => r.event?.kind === "context_compacted");
    const body = () => h("ol", { className: "steps" }, rows.filter((r) => !waiting(r)).filter((r) => filtered || r.event !== prompt || (prompt?.detail.text || "").length > 90 || r.event?.id === focus).flatMap((r) => {
      const ts = r.type === "reads" ? r.rows[0].event.ts : r.event.ts;
      const line = !divided && ts > t.last_reviewed && ((divided = true), h("li", { className: "divider" }, "New since you last reviewed"));
      return [line, step(id, r, focus)].filter(Boolean);
    }));
    const n = rows.reduce((s, r) => s + (r.type === "reads" ? r.rows.length : r.type === "action" ? 1 : 0), 0);
    const failed = rows.filter((r) => r.end?.kind === "tool_error").length;
    return h("div", { className: "turnbox" + (fresh ? " fresh" : "") }, fold(key, h("span", { className: "turn-head" }, h("span", { className: "obj" }, prompt ? brief(prompt.detail.text || prompt.summary, 100) : squeezed.length ? `Context compacted ${describe(squeezed[0].event).text}` : i ? "Continued" : "Session start"),
      h("span", { className: "tail" }, squeezed.length > 0 && h("span", { className: "chip squeezed", title: "The agent's conversation was replaced with a summary during this" }, icon("layers"), squeezed.length > 1 ? `Compacted ${squeezed.length}×` : "Compacted"), failed > 0 && h("span", { className: "chip bad" }, icon("x"), failed), n > 0 && h("span", { className: "dim small" }, count(n, "action")), h("time", {}, clock(u.ts)))), body, i === last || fresh || filtered));
  });
  return [
    h("div", { className: "filters" }, h("div", { className: "seg", role: "group", "aria-label": "Show" }, presets.map(([v, label, hint]) => h("button", { title: hint, "aria-pressed": String((params.get("preset") || "") === v), onclick: () => set("preset", v) }, label))),
      h("div", { className: "seg layout", role: "group", "aria-label": "Layout" }, [["list", "List, grouped by prompt"], ["line", "Line, drawn along time"]].map(([v, hint]) => h("button", { title: hint, "aria-label": hint, "aria-pressed": String(layout === v), onclick: () => setLayout(v) }, icon(v)))),
      foldAll("all", layout === "list" ? keys : [], flat.map((r) => "e" + r.event.id), context.refresh),
      h("button", { className: "icon-btn" + (extra ? " on" : ""), "aria-expanded": String(open.has("filters")), title: "More filters", "aria-label": "More filters", onclick: () => { open.has("filters") ? open.delete("filters") : open.add("filters"); context.refresh(); } }, icon("filter"), extra || null)),
    open.has("filters") && h("div", { className: "filters more" }, pick("category", "Any category", CATEGORIES.map((c) => [c, c])), pick("actor", "Anyone", [["user", "me"], ["agent", "agent"], ["subagent", "subagents"], ["system", "system"]]),
      pick("risk", "Any risk", [["normal", "normal and up"], ["high", "high and up"], ["critical", "critical"]]), t.last_reviewed && pick("since", "Any time", [[t.last_reviewed, "since I last reviewed"]]),
      h("input", { id: "f-q", type: "search", placeholder: "File or command", "aria-label": "File or command", value: params.get("q") || "", onchange: (e) => set("q", e.target.value) })),
    params.has("agent") && h("p", { className: "small" }, "Showing one agent. ", h("a", { href: sessionUrl(id, "timeline") }, "Show everything")),
    turns.length && layout === "line" ? line(id, t, waiting, focus) : turns.length ? turns : h("p", { className: "dim" }, "Nothing matches these filters."),
  ];
}

// ---------- reconstructed state ----------

async function state(id) {
  const s = await api(`/sessions/${enc(id)}/state`);
  const link = (e, text) => h("a", { href: sessionUrl(id, "timeline", { focus: e }) }, text);
  const { used, window: size } = s.context;
  const part = used && size ? used / size : null;
  const short = (n) => (n >= 1e6 ? `${n / 1e6}M` : n >= 1000 ? `${Math.round(n / 1000)}k` : n);
  const actions = Object.values(s.since.actions).reduce((a, b) => a + b, 0);
  const plan = s.plan?.items || [];
  const done = plan.filter((t) => t.status === "completed").length;
  const long = (text) => (formatting() ? h("div", { className: "words" }, words(text || "")) : h("pre", {}, text));
  const layer = (key, ico, title, sub, body, warn) => h("div", { className: "layer" + (warn ? " warn" : "") }, h("span", { className: "tile calm" }, icon(ico)), fold(key + id, h("span", {}, h("strong", {}, title), h("span", { className: "dim small" }, sub)), body));
  return [
    h("section", { className: "gauge" },
      h("div", { className: "ring", role: "img", "aria-label": part == null ? "Context use not known yet" : `${Math.round(part * 100)}% of context used`, title: "How full the agent's memory is. When it fills up, the harness replaces what was said with a summary", style: { "--p": `${Math.min(100, (part || 0) * 100)}%` } }, h("strong", {}, part == null ? "?" : part < 0.01 ? "<1%" : `${Math.round(part * 100)}%`)),
      h("div", {}, h("h2", {}, "Reconstructed state"), h("p", { className: "dim small" }, used ? `About ${short(used)}${size ? ` of ${short(size)}` : ""} tokens used` : "Context use is known after a finished turn"),
        h("p", { className: "dim small" }, "What the agent is probably working from. Not its exact context: the system prompt, tool definitions and some messages are not visible here."))),
    h("div", { className: "layers" },
      s.base.kind === "summary"
        ? layer("sum", "layers", "Compaction summary", `${s.base.trigger}, ${ago(s.base.ts)}`, () => !s.base.text ? h("p", { className: "dim" }, "This agent does not share its summary.") : [long(s.base.text), h("p", { className: "dim small" }, "The latest messages were also kept word for word, and the summary was written without seeing them. ", link(s.base.event_id, "See it in the timeline")),
            s.summary_changes && fold("diff" + id, "What changed from the previous summary", () => s.summary_changes.map((c) => h("pre", { className: c.sign === "+" ? "add" : "del" }, c.text || " ")))])
        : layer("sum", "user", "Your first prompt", "nothing has been compacted yet", () => h("div", { className: "quote" }, words(s.base.text || "Not recorded"))),
      s.possibly_dropped.length > 0 && layer("drop", "alert", `${count(s.possibly_dropped.length, "instruction")} possibly dropped`, "from the summary", () => [h("ul", {}, s.possibly_dropped.map((d) => h("li", {}, link(d.event_id, d.text)))), h("p", { className: "dim small" }, "Found by comparing words, so check before relying on it.")], true),
      layer("ins", "book", s.instructions.length ? count(s.instructions.length, "instruction file") : "Instruction files", s.instructions.length ? "loaded" : "none recorded", () => s.instructions.length ? h("ul", { className: "lines" }, s.instructions.map((f) => h("li", { title: f.path }, link(f.event_id, f.path), f.before_compaction && h("span", { className: "dim small" }, " before the compaction")))) : h("p", { className: "dim" }, "None recorded. Not every agent reports them.")),
      layer("since", "clock", s.base.kind === "summary" ? "Since the compaction" : "Since then", `${count(s.since.prompts.length, "prompt")}, ${count(actions, "action")}, ${count(s.since.files.length, "file")} edited`, () => [did(s.since.actions), h("ul", { className: "lines" }, s.since.prompts.map((p) => h("li", {}, link(p.event_id, p.text))), s.since.files.map((f) => h("li", {}, h("code", {}, f))))]),
      s.plan && layer("plan", "check", "Plan", plan.length ? `${done} of ${plan.length} done` : "", () => plan.length ? h("ul", { className: "tasks" }, plan.map((t) => h("li", { className: t.status }, icon(t.status === "completed" ? "check" : t.status === "in_progress" ? "spark" : "dot"), t.content || t.activeForm))) : long(s.plan.text))),
  ];
}

// ---------- frame ----------

let shown = ""; // which session and tab is on screen
let latest = 0;
let asking = null; // the request on screen
let due = false; // the user did something that is not drawn yet
let wide = null; // the user's choice, or null to follow the view: the line needs the room
/** Whether a session stays on the map. Exactly one of the three is on. */
const keeping = (id, now) => h("div", { className: "seg small", role: "group", "aria-label": "On the canvas" }, [
  ["pin", "Pin", "Always on the canvas, even when it is closed or inactive. It does not move to the Trash by itself"],
  ["default", "Default", "On the canvas until it is closed or inactive for a day. After 14 days without activity it moves to the Trash"],
  ["hide", "Hide", "Off the canvas, unless something new happens in it. After 14 days without activity it moves to the Trash"],
].map(([v, text, hint]) => h("button", { title: hint, "aria-pressed": String(v === now), onclick: () => v !== now && context.keep(id, v) }, text)));
/** The agent that started this one, if an agent did. */
function startedBy(id) {
  const all = context.nodes(), from = all.find((n) => n.session_id === id)?.parent, by = all.find((n) => n.session_id === from);
  return by && h("a", { className: "started small", href: sessionUrl(from), title: `Started by: ${label(by)}` }, icon("agents"), h("span", {}, label(by, 40)));
}
/** Said where the machine of a session cannot be heard, as everything below is then how it was. */
const lost = (m) => !m.up && h("div", { className: "notice" }, icon("away"), h("span", {}, m.removed ? `You disconnected ${m.name}, so nothing new arrives from it.` : `${m.name} is not connected, so this may be out of date. Its agents are not affected.${lastSeen(m)} The panel of machines says why.`));
const isWide = (view) => wide ?? (view === "timeline" && layout === "line");
const hasTerminal = (view, c) => !(view in { timeline: 1, state: 1, changes: 1 }) && c.terminal && !c.trashed;

/** Where something is, from the outside in. */
const crumbs = (keys, here) => h("div", { className: "path" }, keys.filter(Boolean).map((k) => [h("a", { href: placeUrl(k), title: `Open this ${kindOf(k)}: ${name(k)}` }, name(k)), h("span", { className: "slash", "aria-hidden": "true" }, "›")]), h("span", {}, here));
const close = () => h("a", { className: "icon-btn", href: "#/", title: "Close (Esc)", "aria-label": "Close" }, icon("x"));
function heading(key, text, custom, fallback, tip) {
  const el = h("h1", {}, h("span", { title: tip }, text), " ", renameButton(key, () => renameIn(el, key, custom, fallback, context.redraw)));
  return el;
}

const deleteButton = (key) => h("button", { className: "icon-btn", title: `Delete this ${kindOf(key)}. It can be restored from the Trash for 30 days`, "aria-label": `Delete this ${kindOf(key)}`, onclick: () => context.remove(key) }, icon("trash"));

const COLORS = ["blue", "teal", "green", "purple", "pink", "gray"];
const titled = (color) => color[0].toUpperCase() + color.slice(1);
// Outside the panel, which is redrawn while the user chooses. The browser closes it on Esc and on a click elsewhere.
const palette = h("div", { id: "palette", popover: "auto", role: "group", "aria-label": "Color" });
const PALETTE_WIDTH = 252; // as in style.css
document.body.append(palette);
addEventListener("hashchange", () => palette.hidePopover());

/** A drop in the current color. It opens the colors in a popup. */
const paintButton = (key, color) => h("button", { className: "icon-btn", "data-tint": color, popoverTargetElement: palette, title: `Color this ${kindOf(key)}${color ? `. It is ${color} now` : ""}`, "aria-label": `Color this ${kindOf(key)}`, onclick: (e) => fill(e.currentTarget, key, color || "") }, icon("drop"));
/** Red, orange and yellow are missing on purpose: they mean that something needs the user. */
function fill(button, key, color) {
  const at = button.getBoundingClientRect();
  palette.style.left = Math.max(8, Math.min(innerWidth - PALETTE_WIDTH - 8, at.left + at.width / 2 - PALETTE_WIDTH / 2)) + "px";
  palette.style.top = at.bottom + 6 + "px";
  const pick = (c) => async () => {
    palette.hidePopover();
    await api("/colors", { key, color: c }).catch((e) => context.toast(e.message));
    context.redraw();
  };
  palette.replaceChildren(...["", ...COLORS].map((c) => h("button", { "data-tint": c || null, "aria-pressed": String(c === color), title: c ? titled(c) : "No color", "aria-label": c ? titled(c) : "No color", onclick: pick(c) }, c === color ? icon("check") : !c && icon("x"))));
}

/** Saved on Enter or when the user clicks away. Shown when hovering over the name. */
const describing = (key) => h("textarea", { id: "about", rows: 1, maxLength: 300, placeholder: "Add a description", "aria-label": `Description of this ${kindOf(key)}`, value: description(key),
  onchange: async (e) => { await api("/descriptions", { key, text: e.target.value }).catch((err) => context.toast(err.message)); context.redraw(); },
  onkeydown: (e) => { if (e.key === "Enter" && !e.shiftKey) { e.preventDefault(); e.target.blur(); } } });

let picking = null; // a new group being put together: { project, chosen, name }
export const pick = (project) => { picking = { project, chosen: new Set(), name: "" }; };

function picker(list) {
  const p = picking;
  const make = h("button", { className: "primary", type: "submit" });
  const update = () => { make.disabled = !p.chosen.size; make.textContent = p.chosen.size ? `Group ${count(p.chosen.size, "session")}` : "Choose sessions"; };
  const submit = async (e) => {
    e.preventDefault();
    if (await context.gather(p.project, list.map((n) => n.session_id).filter((s) => p.chosen.has(s)), p.name)) picking = null;
  };
  const option = (n) => h("label", { className: "option" },
    h("input", { type: "checkbox", checked: p.chosen.has(n.session_id), onchange: (e) => { e.target.checked ? p.chosen.add(n.session_id) : p.chosen.delete(n.session_id); update(); } }),
    h("span", { className: "grow" }, h("span", {}, label(n)), h("small", { className: "dim" }, n.group ? `Now in ${name(keysOf(n).group)}` : statusOf(n.status, n.level).label)));
  update();
  return h("form", { className: "members picker", onsubmit: submit }, h("h2", {}, "New group"),
    h("input", { id: "group-name", maxLength: 60, placeholder: "Name (optional)", "aria-label": "Name of the new group", value: p.name, oninput: (e) => { p.name = e.target.value; } }),
    list.map(option),
    h("div", { className: "row-actions" }, make, h("button", { type: "button", onclick: () => { picking = null; context.redraw(); } }, "Cancel")));
}

/** A project or group: what is in it, and what can be done with it. */
function renderPlace(key, refresh) {
  const same = shown === key;
  if (picking?.project !== key) picking = null;
  if (refresh && same && panel.contains(document.activeElement) && document.activeElement.matches("input, textarea")) return;
  const list = context.nodes().filter((n) => inside(key, n));
  const group = kindOf(key) === "group";
  const project = group && list.length ? keysOf(list[0]).project : null;
  const row = (n) => { const st = statusOf(n.status, n.level); return h("a", { href: sessionUrl(n.session_id), title: sessionTip(n, label(n)) }, h("span", { className: "tile small " + st.tone, title: st.hint }, icon(st.icon)), h("span", { className: "grow" }, h("span", {}, label(n)), h("small", { className: "dim" }, [st.label, where(n.session_id), ago(n.since)].filter(Boolean).join(" · "))), agentMark(n)); };
  const section = (title, note, ...inside) => h("section", { className: "members" }, h("h2", {}, title, h("span", { className: "dim small" }, note)), inside);
  // A dashed box, as on the map.
  const cluster = (g, rows) => h("div", { className: "members cluster", "data-tint": colorOf(g) }, h("h3", {}, h("a", { href: placeUrl(g), title: description(g) }, name(g)), h("span", { className: "dim small" }, count(rows.length, "session"))), rows.map(row));
  const groups = group ? [] : [...Map.groupBy(list.filter((n) => n.group), (n) => keysOf(n).group)];
  const loose = group ? list : list.filter((n) => !n.group);
  const top = same ? panel.querySelector(".scroll")?.scrollTop : 0;
  const active = same && panel.contains(document.activeElement) ? [...panel.querySelectorAll("a, button")].indexOf(document.activeElement) : -1;
  panel.classList.remove("wide", "live");
  panel.hidden = false;
  docked(null);
  redrawn(
    h("header", { className: "plain" },
      h("div", { className: "crumbs" }, crumbs([project], group ? "Group" : "Project"), list.length > 0 && focusButton(key, context.focus(), context.toggleFocus), known(key) && paintButton(key, colorOf(key)), (size(key) > 0 || kept(key)) && deleteButton(key), close()),
      known(key) ? heading(key, name(key), renamed(key) ? name(key) : "", name(key)) : h("h1", {}, `This ${kindOf(key)} is gone`),
      known(key) && describing(key)),
    h("div", { className: "scroll" }, picking && list.length ? picker(list) : [
      !group && list.length > 0 && section("Groups", groups.length ? "" : "none yet", groups.map(([g, rows]) => cluster(g, rows)),
        h("div", { className: "row-actions" }, h("button", { className: "with-icon", title: "Choose sessions to keep together. You can also drag one onto another on the map while holding Alt (Option on a Mac)", onclick: () => { pick(key); context.redraw(); } }, icon("plus"), "New group"))),
      loose.length > 0 && section("Sessions", groups.length ? "not in a group" : "", loose.map(row)),
      !list.length && known(key) && h("p", { className: "dim" }, !size(key) ? "Nothing in it yet. Drag a session here, on the map or in the sidebar." : "No recent sessions here. The others appear with “Show all” on the map."),
      group && list.length > 0 && h("div", { className: "row-actions" }, h("button", { title: "Removes the group. Its sessions stay in the project", onclick: () => { location.hash = placeUrl(project); context.move(key, "apart"); } }, "Ungroup")),
      folders(key).length > 0 && section("Folders", group ? "where its sessions were started" : "new sessions started here join this project",
        h("ul", { className: "folders" }, folders(key).map((f) => h("li", {}, icon("folder"), h("code", {}, f.path), h("span", { className: "dim small" }, [f.machine && where(f.machine), count(f.sessions, "session"), !group && f.joins && "project:" + f.joins !== key && `new ones join ${name("project:" + f.joins)}`].filter(Boolean).join(" · ")))))),
    ]));
  if (picking && !picking.shown) panel.querySelector("#group-name")?.focus();
  if (picking) picking.shown = true;
  panel.querySelector(".scroll").scrollTop = top;
  if (active >= 0) panel.querySelectorAll("a, button")[active]?.focus({ preventScroll: true });
  shown = key;
}

export async function render({ session: id, place, view, query }, refresh) {
  const mine = ++latest;
  if (refresh !== "live") due = true;
  if (place) return renderPlace(place, refresh);
  picking = null;
  if (!id) {
    panel.hidden = true; // what it showed stays while it closes
    docked(null);
    shown = "";
    return null;
  }
  const c = await api(`/sessions/${enc(id)}/card`);
  if (shown !== id + view) picked.delete(id);
  const body = await { "": now, timeline, state, changes: (...a) => diffs(context, ...a) }[view in { timeline: 1, state: 1, changes: 1 } ? view : ""](id, query, c);
  if (mine !== latest || route_changed(id)) return null;
  const asked = c.needs[0]?.event.id ?? null;
  // Do not disturb typing, unless what it was about is gone.
  if (refresh && panel.contains(document.activeElement) && document.activeElement.matches("input") && !answering(panel)) return c;
  if (refresh && answering(panel) && asked === asking) return c;
  asking = asked;
  if (!due && !getSelection().isCollapsed && panel.contains(getSelection().anchorNode)) return c; // or copying
  due = false;
  const st = statusOf(c.status, c.needs[0]?.level);
  const tab = (v, label, ico, hint) => h("a", { title: hint, href: sessionUrl(id, v), "aria-current": v === view ? "page" : null }, icon(ico), label);
  const goal = c.goal?.text || "";
  const key = "session:" + id;
  const long = (goal && c.name) || brief(goal) !== goal.trim() || c.latest_ask;
  const start = brief(goal, 110) || "No prompt recorded";
  const scroller = panel.querySelector(".scroll");
  const same = shown === id + view;
  const keep = same ? scroller?.scrollTop : null;
  const track = same && panel.querySelector(".track");
  const left = track ? (track.scrollLeft + track.clientWidth >= track.scrollWidth - 4 ? Infinity : track.scrollLeft) : Infinity;
  panel.classList.toggle("wide", isWide(view));
  panel.classList.toggle("live", hasTerminal(view, c));
  const focused = panel.contains(document.activeElement) ? [...panel.querySelectorAll("a, button, summary")].indexOf(document.activeElement) : -1;
  panel.hidden = false;
  docked(hasTerminal(view, c) ? id : null);
  redrawn(
    h("header", {},
      h("div", { className: "crumbs" }, crumbs([c.project && "project:" + c.project, c.group && "group:" + c.group], "Session"),
        focusButton(key, context.focus(), context.toggleFocus), paintButton(key, c.color),
        h("button", { className: "icon-btn" + (c.archived ? " on" : ""), "aria-pressed": String(!!c.archived), title: c.archived ? "Saved in the Archive. Click to take it out" : "Save this session to the Archive", "aria-label": "Save to the Archive", onclick: () => context.archive(id, !c.archived) }, icon("archive")),
        !c.trashed && deleteButton(key),
        h("button", { className: "icon-btn", title: "Wider or narrower", "aria-label": "Wider or narrower", onclick: () => { wide = !isWide(view); panel.classList.toggle("wide", wide); } }, icon("wide")),
        close()),
      h("div", { className: "badges" }, h("span", { className: "chip " + st.tone, title: st.hint }, icon(st.icon), st.label), agentMark(c, true), machineMark(id), startedBy(id), !c.trashed && keeping(id, c.show)),
      heading(key, c.name || start, c.name || "", start, c.cwd && `Started in ${c.cwd}`),
      long && fold("goal" + id, h("span", { className: "small" }, "Your words"), () => [["Latest ask", c.latest_ask?.text], ["Initial prompt", goal]].map(([title, text]) => text && [h("h4", {}, title), h("div", { className: "quote" }, words(text))])),
      h("nav", { className: "tabs", "aria-label": "Session views" }, tab("", "Now", "bell", "What it needs from you and what changed"), tab("timeline", "Timeline", "clock", "Everything that happened, step by step"), tab("changes", "Changes", "pencil", "What it changed, by file and function, and why"), tab("state", "State", "layers", "What the agent is probably working from: summaries, instruction files and its plan"))),
    h("div", { className: "scroll" }, c.trashed && h("div", { className: "notice" }, icon("trash"), h("span", {}, "This session is in the Trash."), h("button", { onclick: () => context.restore(id) }, "Restore")), lost(machineOf(id)), body));
  trim();
  const s = panel.querySelector(".scroll");
  const drawn = s.querySelector(".track");
  if (drawn) drawn.scrollLeft = left === Infinity ? drawn.scrollWidth : left;
  if (drawn && !same) drawn.querySelector(".picked")?.scrollIntoView({ inline: "center", block: "nearest" });
  if (keep != null) s.scrollTop = keep;
  const target = !refresh && (s.querySelector(".here") || s.querySelector(".divider"));
  if (target) target.scrollIntoView({ block: "start" });
  if (focused >= 0) panel.querySelectorAll("a, button, summary")[focused]?.focus({ preventScroll: true });
  shown = id + view;
  return c;
}
const route_changed = (id) => !location.hash.startsWith(sessionUrl(id));
