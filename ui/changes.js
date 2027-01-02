// The Changes tab: what a session changed, by file and function, and the calls and prompts behind each.
import { api, auth, brief, clock, count, describe, elsewhere, fold, foldAll, h, icon, open, sessionUrl } from "./base.js";
import { tree } from "./tree.js";

const enc = encodeURIComponent;

/** What deserves a second look. Found by fixed rules in the code itself. */
const FLAGS = {
  signature: ["Public signature changed", "Code elsewhere that calls it may have to change too"],
  public_removed: ["Public function removed", "Code elsewhere may still call it"],
  unsafe: ["unsafe added", "The compiler no longer checks this part for memory errors"],
  unwrap: ["unwrap or expect added", "The program stops here if the value is missing. Tests are not counted"],
  test_removed: ["Test removed", "It is no longer in this file. It may have been moved to another"],
  test_ignored: ["Test ignored", "It no longer runs with the others"],
  dependency: ["New dependency", "The project now runs code from this package"],
};
/** Flags as chips, one per kind. With `named`, each says what it is about. */
export const flagChips = (flags, named) => Object.keys(FLAGS).flatMap((k) => {
  const all = (flags || []).filter((f) => f.flag === k);
  if (!all.length) return [];
  const [label, why] = FLAGS[k];
  const names = [...new Set(all.map((f) => f.name).filter(Boolean))];
  return [h("span", { className: "chip ask", title: [names.length && names.join(", "), why].filter(Boolean).join("\n\n") }, icon("alert"), label, named && names.length > 0 && h("span", { className: "what" }, names[0], names.length > 1 && ` +${names.length - 1}`))];
});

const SIGNS = { added: ["plus", "Added", "done"], deleted: ["minus", "Deleted", "bad"], renamed: ["pencil", "Renamed", "busy"], moved: ["move", "Moved", "busy"], modified: ["pencil", "Changed", "busy"] };
const KINDS = { function: "fn", struct: "struct", enum: "enum", trait: "trait", impl: "impl", module: "mod", constant: "const", static: "static", type_alias: "type", macro_definition: "macro" };
/** "Type::name", as in Rust. */
export const partName = (p) => (p.parent && p.kind !== "other" ? `${p.parent}::${p.name}` : p.name);
const sign = (change) => { const [ico, label, tone] = SIGNS[change] || SIGNS.modified; return h("span", { className: "mini " + tone, title: label }, icon(ico)); };

/** `away` is the machine that has the versions, if it cannot be reached. */
function diff(d, away) {
  if (!d) return h("p", { className: "dim small" }, away ? `The two versions are on ${away}, which is not connected.` : "The two versions are no longer kept. They are deleted after 30 days.");
  if (!d.lines.length) return h("p", { className: "dim small" }, "No visible difference. Secrets are hidden before anything is compared.");
  return [h("div", { className: "diff", tabIndex: 0, role: "region", "aria-label": "Line by line" }, d.lines.map((l) => (l ? h("div", { className: { "+": "add", "-": "del" }[l[0]] || "" }, h("i", {}, l[1]), h("b", {}, l[0]), h("code", {}, l[2])) : h("div", { className: "skip" }, "⋯")))),
    d.cut > 0 && h("p", { className: "dim small" }, `${count(d.cut, "more line")} not shown.`)];
}
const size = (d) => d && h("span", { className: "plusminus" }, d.added > 0 && h("span", { className: "plus" }, `+${d.added}`), d.removed > 0 && h("span", { className: "minus" }, `−${d.removed}`));

/** The calls that made a change, each leading to its place in the timeline. */
function behind(id, v, file, calls) {
  return h("div", { className: "behind" }, h("h4", {}, "Changed by"), h("ol", {}, calls.map((i) => {
    const c = v.calls[i];
    if (!c?.event) return null;
    const k = describe(c.event);
    return h("li", {}, h("a", { href: sessionUrl(id, "timeline", { focus: c.event.id }), title: "See it in the timeline" }, icon(k.icon), h("span", { className: "grow" }, k.verb, " ", h(k.code ? "code" : "span", {}, brief(k.text, 70))), h("time", {}, clock(c.event.ts))),
      c.prompt && h("div", { className: "asked" }, "You asked: ", h("a", { href: sessionUrl(id, "timeline", { focus: c.prompt.id }), title: c.prompt.text }, brief(c.prompt.text, 110))),
      file.unsure_calls.includes(i) && h("div", { className: "dim small" }, `Not certain: ${file.unsure}.`));
  })));
}

async function bytes(id, hash) {
  const r = await fetch(`/api/v1/blobs/${enc(hash)}?session=${enc(id)}`, { headers: auth });
  if (!r.ok) throw new Error(r.status === 404 ? "This version is no longer kept." : (await r.json()).error);
  return r.arrayBuffer();
}
const base = (path) => path.split("/").pop();
const IMAGES = { png: "image/png", jpg: "image/jpeg", jpeg: "image/jpeg", gif: "image/gif", webp: "image/webp" };
const pictures = new Map(); // hash -> data URL

function download(context, id, path, hash) {
  return h("button", { className: "icon-btn", title: "Download this version", "aria-label": `Download ${base(path)}`, onclick: async () => {
    try {
      const url = URL.createObjectURL(new Blob([await bytes(id, hash)], { type: "application/octet-stream" }));
      h("a", { href: url, download: base(path) }).click();
      setTimeout(() => URL.revokeObjectURL(url), 10_000);
    } catch (e) { context.toast(e.message); }
  } }, icon("download"));
}
/** Only formats that cannot hold scripts. */
function picture(context, id, path, hash) {
  const type = IMAGES[path.split(".").pop().toLowerCase()];
  if (!type || !hash) return null;
  return fold("pic" + hash, "Show the picture", () => {
    if (pictures.has(hash)) return h("img", { className: "picture", src: pictures.get(hash), alt: base(path) });
    bytes(id, hash).then((b) => new Promise((done) => { const r = new FileReader(); r.onload = () => done(r.result); r.readAsDataURL(new Blob([b], { type })); }))
      .then((url) => { pictures.set(hash, url); context.refresh(); }, (e) => context.toast(e.message));
    return h("p", { className: "dim small" }, "Loading…");
  });
}

/** `at` in the address is "path" or "path::Type::name": what to open and scroll to. */
const address = (file, part) => file.path + (part ? "::" + partName(part) : "");
export const partUrl = (id, file, part, query) => sessionUrl(id, "changes", { ...query, at: address(file, part) });

function part(id, v, file, p, at) {
  const key = `c${id}${address(file, p)}`;
  const here = at === address(file, p);
  if (here && !open.has("-" + key)) open.add(key);
  const was = p.change === "renamed" && p.old_name ? ` from ${p.old_name}` : "";
  return h("li", { className: here ? "here" : "" }, fold(key, h("span", { className: "part" }, sign(p.change), KINDS[p.kind] && h("span", { className: "dim kind" }, KINDS[p.kind]), h("code", {}, partName(p)), (was || p.cosmetic) && h("span", { className: "dim small" }, was || "layout or comments only"), h("span", { className: "tail" }, flagChips(p.flags), size(p.diff))),
    () => [diff(p.diff, v.away), behind(id, v, file, p.by)]));
}

let arrived = null; // the place in the address that was already unfolded
let layout = localStorage.getItem("changes") === "tree" ? "tree" : "list";

/** A file's changes. Without its name `inTree`, where it opens below it. */
function card(context, id, v, f, at, inTree) {
  const key = `f${id}${f.path}`;
  const parts = f.entities.map((p) => `c${id}${address(f, p)}`);
  const rust = f.entities.length > 0;
  const here = at === f.path;
  const lines = () => [diff(f.expired ? null : f.diff, v.away), !rust && behind(id, v, f, [...f.by].reverse())];
  if (here && !rust && !open.has("-" + key)) open.add(key);
  const note = (text) => h("p", { className: "dim small note" }, text);
  const kept = f.binary || f.withheld;
  return h("section", { className: "changed-file" + (here && !inTree ? " here" : "") },
    h("header", {}, inTree ? h("span", { className: "dim small" }, f.name) : [sign(f.status), h("h3", { title: f.path }, h("code", {}, f.name))], h("span", { className: "tail" }, flagChips(f.flags, true), !inTree && !kept && !f.expired && size(f.diff), f.binary && f.after && download(context, id, f.path, f.after), parts.length > 1 && foldAll("all in this file", parts, [key], context.refresh))),
    f.unsure && note(`Possibly not all from this session: ${f.unsure}.`),
    f.gap && note("Something else also changed this file in between, such as you or another session. That is included here."),
    f.withheld && note(`Its contents were not saved, because ${f.withheld}.`),
    f.broken && note("The code is not complete at the moment, so its functions cannot be compared yet."),
    rust && h("ul", { className: "parts" }, f.entities.map((p) => part(id, v, f, p, at))),
    f.binary && picture(context, id, f.path, f.after),
    kept ? behind(id, v, f, [...f.by].reverse()) : fold(key, rust ? "The whole file, line by line" : "Line by line", lines));
}

const bytesText = (n) => (n == null ? "" : n < 1024 ? `${n} B` : n < 1 << 20 ? `${Math.round(n / 1024)} KB` : `${(n / (1 << 20)).toFixed(1)} MB`);

export async function changes(context, id, query, c) {
  const params = new URLSearchParams(query);
  const call = params.get("call");
  const at = params.get("at");
  // Everything is the default when nothing was reviewed yet, or when a link leads to one thing in particular.
  const all = !c.last_reviewed || params.has("all") || !!at;
  const v = await api(`/sessions/${enc(id)}/changes?${new URLSearchParams(call ? { call } : { since: all ? 0 : c.last_reviewed })}`);
  // A link leads to its place even if that was folded before, but only once, so that it can be folded again.
  if (at && at !== arrived) for (const k of [...open]) if (k.startsWith("-") && k.slice(2).startsWith(id) && at.startsWith(k.slice(2 + id.length))) open.delete(k);
  arrived = at;
  const parts = v.files.reduce((n, f) => n + f.entities.filter((e) => e.kind !== "other").length, 0);
  const flagged = v.files.flatMap((f) => f.all_flags.map((flag) => ({ f, flag, part: f.entities.find((e) => e.flags.some((x) => x.flag === flag.flag && x.name === flag.name)) })));
  const scope = (label, on, q, hint) => h("button", { title: hint, "aria-pressed": String(on), onclick: () => location.replace(sessionUrl(id, "changes", q)) }, label);
  const only = call && v.calls[0]?.event;
  const arrange = (to) => { localStorage.setItem("changes", (layout = to)); context.refresh(); };
  const views = v.files.length > 0 && h("div", { className: "seg layout", role: "group", "aria-label": "Layout" }, [["list", "List of files"], ["tree", "The project's folders, and where the changes are"]].map(([to, hint]) => h("button", { title: hint, "aria-label": hint, "aria-pressed": String(layout === to), onclick: () => arrange(to) }, icon(to))));
  const draw = { sign, size, card: (f) => card(context, id, v, f, at, true),
    flagged: (f) => f.all_flags.length > 0 && h("span", { className: "mini ask", title: [...new Set(f.all_flags.map((x) => FLAGS[x.flag]?.[0]))].filter(Boolean).join(", ") }, icon("alert")) };
  return [
    only ? h("div", { className: "notice" }, icon("pencil"), h("span", {}, "Showing what one call changed: ", h("a", { href: sessionUrl(id, "timeline", { focus: only.id }) }, describe(only).verb, " ", brief(describe(only).text, 60))), h("button", { onclick: () => { location.hash = sessionUrl(id, "changes", { all: 1 }); } }, "Show all"))
      : null,
    (views || (c.last_reviewed && !only)) && h("div", { className: "filters" }, c.last_reviewed && !only && h("div", { className: "seg", role: "group", "aria-label": "Show" }, scope("Since you last reviewed", !all, {}, "Compared with the files as they were when you last pressed Mark reviewed"), scope("Whole session", all, { all: 1 }, "Compared with the files as they were before the session first changed them")), views),
    !call && flagged.length > 0 && h("section", { className: "second-look" }, h("h2", {}, "Worth a second look"), h("ul", {}, flagged.slice(0, 12).map(({ f, flag, part }) => h("li", {}, h("a", { href: partUrl(id, f, part, call ? { call } : {}) }, flagChips([flag]), flag.name && h("code", {}, flag.name), h("span", { className: "dim small" }, base(f.name)))))), flagged.length > 12 && h("p", { className: "dim small" }, `and ${flagged.length - 12} more below`)),
    !call && v.files.length > 0 && h("p", { className: "dim small", title: "Only the result counts. What was changed and then changed back is left out" }, [count(v.files.length, "file"), parts > 0 && (parts === 1 ? "1 function or type" : `${parts} functions and types`)].filter(Boolean).join(", ")),
    layout === "tree" && v.files.length > 0 ? await tree(id, v.files, at, draw) : v.files.map((f) => card(context, id, v, f, at)),
    v.more > 0 && h("p", { className: "dim small" }, `${count(v.more, "more file")} changed by a call that changed very many.`),
    v.saved.length > 0 && h("section", { className: "saved" }, h("h2", {}, "Saved files", h("span", { className: "dim small" }, "written outside the project, and kept here for 30 days")), h("ul", {}, v.saved.map((s) => {
      const e = v.calls[s.call]?.event;
      return h("li", {}, h("div", {}, icon("note"), h("span", { className: "grow", title: s.path }, base(s.path)), h("span", { className: "dim small" }, s.withheld ? "not saved" : s.away ? elsewhere(id).trim() : s.size == null ? "no longer kept" : bytesText(s.size)), e && h("a", { className: "icon-btn", href: sessionUrl(id, "timeline", { focus: e.id }), title: "See the call that made it", "aria-label": "See the call that made it" }, icon("clock")), (s.size != null || s.away) && download(context, id, s.path, s.hash)),
        s.withheld && h("p", { className: "dim small" }, `Not saved, because ${s.withheld}.`), (s.size != null || s.away) && picture(context, id, s.path, s.hash));
    }))),
    !v.files.length && !v.saved.length && h("p", { className: "dim" }, !all ? "No changed files since you last reviewed." : "No changed files. Files changed before Switchboard could compare versions are listed in the timeline."),
  ];
}

/** What one call changed, for its entry in the timeline. */
export function changedBy(id, changed) {
  return changed.map((c) => (c.kind === "artifact_saved" ? [h("h4", {}, "Saved"), h("ul", { className: "touched" }, c.files.map((f) => h("li", {}, sign(f.status), h("a", { href: sessionUrl(id, "changes", { call: c.id }) }, base(f.path)))))]
    : [h("h4", {}, "Changed"), h("ul", { className: "touched" }, c.files.flatMap((f) => {
      const named = f.parts.filter((p) => p.kind !== "other");
      const item = (change, url, text, flags) => h("li", {}, sign(change), h("a", { href: url, title: "Compare the versions" }, h("code", {}, text)), flagChips(flags));
      const loose = f.flags.filter((x) => !named.some((p) => p.name === x.name));
      return [item(f.status, partUrl(id, f, null, { call: c.id }), f.name, loose), ...named.slice(0, 20).map((p) => h("li", { className: "within" }, sign(p.change), h("a", { href: partUrl(id, f, p, { call: c.id }), title: "Compare the versions" }, h("code", {}, partName(p))), flagChips(f.flags.filter((x) => x.name === p.name))))];
    })), c.files.some((f) => f.unsure) && h("p", { className: "dim small" }, `Not certain: ${c.files.find((f) => f.unsure).unsure}.`), h("p", { className: "small" }, h("a", { href: sessionUrl(id, "changes", { call: c.id }) }, "Compare the versions"))]));
}
