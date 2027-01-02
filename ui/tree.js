// The Changes tab as the project's folders: where the changes are, with what did not change shown faintly around them.
import { api, count, fold, h, icon, open } from "./base.js";

const FEW = 8; // unchanged folders side by side before they fold into one line
const byName = (a, b) => a.name.localeCompare(b.name);
const base = (path) => path.split("/").pop();

let last = {}; // the latest listing, as the panel is redrawn often
async function listing(id, files) {
  const key = id + files.map((f) => f.status + f.path).join("\n");
  if (last.key !== key || Date.now() - last.ts > 30_000) last = { key, ts: Date.now(), roots: await api(`/sessions/${encodeURIComponent(id)}/files`).catch(() => []) }; // without it, only what changed is shown
  return last.roots;
}

const folder = (name, path) => ({ name, path, dirs: new Map(), files: [], total: 0, changed: 0, diff: { added: 0, removed: 0 } });
function put(top, name, file) {
  const steps = name.split("/").filter(Boolean);
  let at = top;
  const seen = [top];
  for (const s of steps.slice(0, -1)) {
    if (!at.dirs.has(s)) at.dirs.set(s, folder(s, `${at.path}/${s}`));
    seen.push((at = at.dirs.get(s)));
  }
  at.files.push({ name: steps.at(-1), file });
  for (const f of seen) {
    f.total++;
    if (!file) continue;
    f.changed++;
    f.diff.added += file.diff?.added || 0;
    f.diff.removed += file.diff?.removed || 0;
  }
}
/** Folders that hold only one folder share its line. */
function joined(f) {
  let name = f.name;
  while (!f.files.length && f.dirs.size === 1) { f = [...f.dirs.values()][0]; name += "/" + f.name; }
  return { ...f, name };
}

/** `draw` offers what the list of files also uses: sign, size, flagged, and card for a file's changes. */
export async function tree(id, files, at, draw) {
  const roots = await listing(id, files);
  const lines = (d) => (d ? d.added + d.removed : 0);
  const most = Math.max(1, ...files.map((f) => lines(f.diff)));
  const key = (path) => `d${id}${path}`;
  const leads = (path) => at && (at === path || at.startsWith(path + "::"));
  // By square root, or one large change would leave only dots for the others. The exact numbers stand beside it.
  const bar = (d) => h("span", { className: "delta", "aria-hidden": "true" }, d && ["added", "removed"].map((k) => d[k] > 0 && h("i", { className: k, style: { width: `${(d[k] / lines(d)) * Math.sqrt(lines(d) / most) * 100}%` } })));
  const quiet = (ico, name, note) => h("span", { className: "leaf quiet" }, icon(ico), h("span", { className: "grow" }, name), note && h("span", { className: "small" }, note));

  function leaf({ name, file }) {
    if (!file) return h("li", {}, quiet("note", name));
    if (leads(file.path) && !open.has("-" + key(file.path))) open.add(key(file.path));
    return h("li", { className: at === file.path ? "here" : "" }, fold(key(file.path),
      h("span", { className: "leaf " + file.status, title: file.name }, draw.sign(file.status), h("code", { className: "grow" }, name), draw.flagged(file), draw.size(file.diff), bar(file.diff)),
      () => draw.card(file)));
  }
  function branch(d) {
    const f = joined(d);
    const row = f.changed ? h("span", { className: "leaf" }, h("span", { className: "tile small" }, icon("folder")), h("strong", { className: "grow" }, f.name), h("span", { className: "dim small" }, `${f.changed} changed`), draw.size(f.diff), bar())
      : quiet("folder", f.name, count(f.total, "file"));
    return h("li", {}, fold(key(f.path), row, () => level(f), f.changed > 0));
  }
  function level(f) {
    const dirs = [...f.dirs.values()].sort(byName);
    const leaves = f.files.sort(byName);
    const still = dirs.filter((d) => !d.changed);
    const same = leaves.filter((l) => !l.file);
    const rest = (k, ico, list, label, row) => h("li", {}, fold(key(f.path + k), quiet(ico, label), () => h("ul", { className: "twigs" }, list.map(row))));
    const foldDirs = f.changed > 0 && still.length > FEW;
    const foldFiles = f.changed > 0 && same.length > 1;
    return h("ul", { className: "twigs" },
      dirs.filter((d) => d.changed || !foldDirs).map(branch), foldDirs && rest("//", "folder", still, `${still.length} unchanged folders`, branch),
      leaves.filter((l) => l.file || !foldFiles).map(leaf), foldFiles && rest("///", "note", same, `${same.length} unchanged files`, leaf));
  }

  return [...Map.groupBy(files, (f) => f.root)].map(([root, changed]) => {
    const known = roots.find((r) => r.root === root);
    const top = folder(root ? base(root) : "Outside the project", root || "");
    for (const f of changed) put(top, f.name, f);
    const names = new Set(changed.map((f) => f.name));
    for (const n of known?.files || []) if (!names.has(n)) put(top, n, null);
    return h("section", { className: "tree" }, h("h3", { title: root }, h("span", { className: "tile small" }, icon("folder")), h("span", { className: "grow" }, top.name), known?.files && h("span", { className: "dim small" }, `${changed.length} of ${count(top.total, "file")} changed`)),
      level(top), known?.count && !known.files && h("p", { className: "dim small" }, `This project has ${known.count.toLocaleString()} files, so only the changed ones are shown.`));
  });
}
