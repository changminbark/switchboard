// What an agent asks for, and the controls that answer it. The answer goes to the agent's waiting hook, never to its terminal.
import { api, brief, elsewhere, h, headline, icon, machineOf } from "./base.js";
import { words } from "./markdown.js";

const drafts = new Map(); // by request: what the user has chosen or written so far, kept across redraws
const draft = (id) => { if (!drafts.has(id)) drafts.set(id, { first: performance.now(), chosen: {}, own: {}, why: "", no: false, sure: false }); return drafts.get(id); };

/** Whether the user is in the middle of an answer, which a redraw would disturb. */
export const answering = (root) => !!document.activeElement?.closest?.(".answer") && root.contains(document.activeElement) && document.activeElement.matches("textarea, input");

const isPlan = (e) => e.detail.plan_text !== undefined;

/** What it would do, in full. A plan is shown with its controls. */
export function what(e) {
  const d = e.detail;
  if (isPlan(e)) return null;
  return [!d.input && h("pre", {}, d.command || d.path || e.summary),
    d.old && h("pre", { className: "del", title: "Before" }, d.old), d.new && h("pre", { className: "add", title: "After" }, d.new),
    d.input && h("pre", { title: "What it is called with" }, d.input)];
}

/** The controls for one request. `redraw` is called when what they show changes, `done` after an answer. */
export function controls(item, { answerable, redraw, done, toast, terminal, extra }) {
  const e = item.event;
  if (!answerable.includes(e.id)) {
    return h("div", { className: "answer row-actions" }, h("span", { className: "hint" }, icon("terminal"), terminal ? "Answer it in the terminal below" : machineOf(e.session_id).up ? "Answer it in the agent's terminal" + elsewhere(e.session_id) : `${machineOf(e.session_id).name} is not connected. Answer it there`), extra);
  }
  const d = draft(e.id);
  // A request can appear under the pointer just as the user clicks on the one before it.
  const press = (f) => () => { if (performance.now() - d.first > 600) f(); };
  const send = async (answer) => {
    if (d.sending) return;
    d.sending = true;
    try {
      await api(`/events/${e.id}/answer`, answer);
      drafts.delete(e.id);
    } catch (err) { toast(err.message); }
    d.sending = false;
    document.activeElement?.blur?.();
    done();
  };
  const change = (f) => press(() => { f(); redraw(); });
  const question = item.kind === "question", plan = isPlan(e);

  if (d.no) {
    const text = h("textarea", { rows: 2, maxLength: 4000, value: d.why, placeholder: plan ? "What should change?" : "What should it do instead? (optional)", "aria-label": "Your reply to the agent", oninput: (ev) => { d.why = ev.target.value; },
      onkeydown: (ev) => { if (ev.key === "Enter" && !ev.shiftKey) { ev.preventDefault(); send({ allow: false, message: d.why }); } if (ev.key === "Escape") { d.no = false; text.blur(); redraw(); } } });
    const focus = () => text.isConnected && document.activeElement !== text && text.focus();
    queueMicrotask(focus); // in a tile it is on the page at once
    setTimeout(focus); // in the panel a little later
    return h("div", { className: "answer" }, text, h("div", { className: "row-actions" }, h("button", { className: "danger", onclick: () => send({ allow: false, message: d.why }) }, plan ? "Send back" : question ? "Do not answer" : "Deny"), h("button", { onclick: () => { d.no = false; redraw(); } }, "Back")));
  }
  if (question) {
    const qs = e.detail.questions || [];
    const given = (q) => { const own = (d.own[q.question] || "").trim(); const picked = d.chosen[q.question] || []; return q.multiSelect ? [...picked, ...(own ? [own] : [])] : own || picked[0] || ""; };
    const go = h("button", { className: "primary" }, qs.length > 1 ? "Send answers" : "Send answer");
    const update = () => { go.disabled = !qs.every((q) => given(q).length); };
    go.onclick = press(() => send({ allow: true, answers: Object.fromEntries(qs.map((q) => [q.question, given(q)])) }));
    update();
    const choose = (q, label) => { const now = d.chosen[q.question] || []; d.chosen[q.question] = q.multiSelect ? (now.includes(label) ? now.filter((l) => l !== label) : [...now, label]) : [label]; if (!q.multiSelect) d.own[q.question] = ""; };
    return h("div", { className: "answer" },
      qs.map((q) => h("fieldset", {}, qs.length > 1 && h("legend", {}, q.question),
        h("div", { className: "options" }, (q.options || []).map((o) => { const on = (d.chosen[q.question] || []).includes(o.label) && (q.multiSelect || !d.own[q.question]); return h("button", { type: "button", className: on ? "on" : "", role: q.multiSelect ? "checkbox" : "radio", "aria-checked": String(on), title: o.description || "", onclick: change(() => choose(q, o.label)) }, h("strong", {}, o.label), o.description && h("span", { className: "dim" }, brief(o.description, 90))); })),
        h("input", { maxLength: 2000, value: d.own[q.question] || "", placeholder: q.multiSelect ? "Something else, in your own words" : "Or answer in your own words", "aria-label": `Your own answer to: ${q.question}`, oninput: (ev) => { d.own[q.question] = ev.target.value; update(); }, onkeydown: (ev) => { if (ev.key === "Enter" && !go.disabled) go.onclick(); } }))),
      h("div", { className: "row-actions" }, go, h("button", { title: "Tells the agent that you will not answer, and why", onclick: change(() => { d.no = true; }) }, "Not now…"), extra));
  }
  const critical = item.level === "critical";
  const yes = plan ? "Approve plan" : "Allow";
  return h("div", { className: "answer" },
    plan && e.detail.plan_text && h("div", { className: "plan" }, words(e.detail.plan_text)),
    d.sure && h("p", { className: "small" }, h("strong", {}, "This may be impossible to undo. "), "Allow it this one time?"),
    h("div", { className: "row-actions" },
      critical && !d.sure ? h("button", { className: "danger", onclick: change(() => { d.sure = true; d.first = performance.now(); }) }, "Allow…")
        : h("button", { className: critical ? "danger" : "primary", title: plan ? "The agent starts, and asks before each edit unless your settings allow it" : "Only this one action, this one time", onclick: press(() => send({ allow: true, confirmed: d.sure })) }, d.sure ? "Yes, allow it" : yes),
      h("button", { title: plan ? "Tell the agent what to change" : "Turn it down, with a reason if you like", onclick: change(() => { d.no = true; d.sure = false; }) }, plan ? "Change…" : "Deny…"),
      d.sure && h("button", { onclick: change(() => { d.sure = false; }) }, "Cancel"), !d.sure && extra));
}

/** What it asks, in one line. Several questions each have their own title below. */
export const asks = (item) => { const n = item.event.detail.questions?.length; return item.kind === "question" && n > 1 ? `${n} questions for you` : headline(item); };

/** Who asked, if it was not the main agent. */
export const asker = (item) => item.event.agent_id && h("span", { className: "dim" }, " · from a subagent");
