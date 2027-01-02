//! What a session changed: each call's changes as events, and the versions of the files behind them.
use crate::event::{Actor, Category, Draft, Event, Kind, Risk};
use crate::link::split;
use crate::redact;
use crate::rust_flags::{self, Flag};
use crate::snapshot::{self, Change, Content, Place};
use crate::store::{Extra, Store};
use anyhow::{Context, Result, bail};
use base64::{Engine, engine::general_purpose::STANDARD};
use rusqlite::{OptionalExtension, params};
use sem_core::git::types::{FileChange, FileStatus};
use sem_core::model::change::ChangeType;
use sem_core::parser::{differ::compute_semantic_diff, plugins::create_default_registry};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex};

/// How long the versions of files are kept. The list of what changed stays with its event.
const KEEP: i64 = 30 * 86_400_000;
/// Lines of one diff. The rest is counted.
const MAX_LINES: usize = 400;
const CONTEXT: usize = 3;
/// Files of a project to list around the changed ones. Past that, only the changed ones are shown.
const MAX_LISTED: usize = 20_000;

/// One file that one call changed, as stored with its event.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct File {
    path: String,
    /// Relative to its worktree.
    name: String,
    /// Hashes of the two versions. None if there was no file, or if it was not kept.
    before: Option<String>,
    after: Option<String>,
    /// added | modified | deleted
    status: String,
    #[serde(default)]
    binary: bool,
    withheld: Option<String>,
    unsure: Option<String>,
    #[serde(default)]
    entities: Vec<Entity>,
    #[serde(default)]
    flags: Vec<Flag>,
}

/// A function, type or other named part of a file.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Entity {
    kind: String,
    name: String,
    /// The type, trait or module it is in.
    parent: Option<String>,
    /// added | modified | deleted | renamed | moved
    change: String,
    old_name: Option<String>,
    /// In the new version, or in the old one if it was deleted.
    line: usize,
    /// Only its layout or comments changed.
    #[serde(default)]
    cosmetic: bool,
}

/// The difference between two versions of a file.
#[derive(Debug, Clone, Default)]
struct Diff {
    entities: Vec<Part>,
    flags: Vec<Flag>,
    whole: Value,
    /// The new version is not valid, so functions cannot be told apart.
    broken: bool,
}

#[derive(Debug, Clone)]
struct Part {
    entity: Entity,
    /// Its two versions, each with the line it starts at.
    text: [(String, usize); 2],
    diff: Value,
}

impl Part {
    fn new(entity: Entity, text: [(String, usize); 2]) -> Self {
        let [a, b] = &text;
        Part { diff: lines(&a.0, &b.0, a.1, b.1), entity, text }
    }
}

impl File {
    /// The worktree it is in. None if it is outside the one the agent worked in.
    fn root(&self) -> Option<&str> {
        self.path.strip_suffix(&self.name)?.strip_suffix('/').filter(|r| !r.is_empty())
    }
}

// ---------- recording ----------

/// Adds what a call changed to the event log, and keeps both versions of each file.
pub fn record(store: &Store, start: i64, ts: i64, raw: i64, changes: Vec<Change>, more: usize) -> Result<bool> {
    // The session may have been erased in the meantime.
    let Some(start) = store.event(start)?.filter(|_| !changes.is_empty()) else { return Ok(false) };
    let (saved, code): (Vec<Change>, Vec<Change>) = changes.into_iter().partition(|c| c.place == Place::Scratch);
    store.atomic(|| {
        for (kind, changes, more) in [(Kind::CodeChanged, code, more), (Kind::ArtifactSaved, saved, 0)] {
            if changes.is_empty() {
                continue;
            }
            let mut hashes = HashSet::new();
            let mut files = vec![];
            for c in changes {
                files.push(file(store, c, &mut hashes)?);
            }
            let paths: Vec<&str> = files.iter().map(|f| f.path.as_str()).collect();
            let summary = match files.as_slice() {
                [one] => one.name.clone(),
                [one, rest @ ..] => format!("{} and {} more", one.name, rest.len() + more),
                [] => String::new(),
            };
            let draft = Draft {
                kind,
                actor: if start.agent_id.is_some() { Actor::Subagent } else { Actor::Agent },
                category: if start.category == Category::Memory { Category::Memory } else { Category::Edit },
                summary,
                session_id: start.session_id.clone(),
                agent_id: start.agent_id.clone(),
                turn_id: start.turn_id.clone(),
                tool_call_id: start.tool_call_id.clone(),
                cwd: start.cwd.clone(),
                detail: json!({"paths": paths, "files": files, "more": more}),
                action: None,
            };
            let extra = Extra {
                ts,
                harness: start.harness.clone(),
                raw_ref: raw,
                ref_id: None,
                parent_agent_id: start.parent_agent_id.clone(),
                project: start.project.clone(),
                risk: Risk::quiet(),
            };
            let id = store.add_event(&draft, &extra)?;
            for h in hashes {
                store.exec("INSERT INTO blob_refs VALUES (?1, ?2)", &[&id, &h])?;
            }
        }
        Ok(true)
    })
}

fn file(store: &Store, c: Change, hashes: &mut HashSet<String>) -> Result<File> {
    let mut text = [None, None];
    let mut hash = [None, None];
    let (mut binary, mut withheld) = (false, None);
    for (i, version) in [&c.before, &c.after].into_iter().enumerate() {
        match version.as_deref() {
            Some(Content::Bytes(b)) => {
                let body = match readable(b) {
                    Some(t) => redact::text(t).into_bytes(),
                    None => b.clone(),
                };
                binary |= readable(b).is_none();
                let h = keep(store, &body)?;
                hashes.insert(h.clone());
                hash[i] = Some(h);
                text[i] = String::from_utf8(body).ok();
            }
            Some(Content::Withheld(why, _)) => withheld = Some((*why).to_owned()),
            None => {}
        }
    }
    let status = match (&c.before, &c.after) {
        (None, _) => "added",
        (_, None) => "deleted",
        _ => "modified",
    };
    let [before, after] = hash;
    let diff = if binary || withheld.is_some() { Arc::default() } else { compare(&c.name, before.as_deref().zip(text[0].as_deref()), after.as_deref().zip(text[1].as_deref())) };
    Ok(File {
        path: c.path.to_string_lossy().into_owned(),
        name: c.name,
        before,
        after,
        status: status.into(),
        binary,
        withheld,
        unsure: c.unsure.map(str::to_owned),
        entities: diff.entities.iter().map(|p| p.entity.clone()).collect(),
        flags: diff.flags.clone(),
    })
}

fn readable(b: &[u8]) -> Option<&str> {
    std::str::from_utf8(b).ok().filter(|t| !t.contains('\0'))
}

fn hash_of(body: &[u8]) -> String {
    Sha256::digest(body).iter().map(|b| format!("{b:02x}")).collect()
}

fn keep(store: &Store, body: &[u8]) -> Result<String> {
    let hash = hash_of(body);
    store.db.prepare_cached("INSERT OR IGNORE INTO blobs VALUES (?1, ?2)")?.execute(params![hash, body])?;
    Ok(hash)
}

pub fn blob(store: &Store, hash: &str) -> Result<Option<Vec<u8>>> {
    Ok(store.db.prepare_cached("SELECT body FROM blobs WHERE hash = ?")?.query_row([hash], |r| r.get(0)).optional()?)
}

/// A version as another machine sent it. The same hash can also stand for a file of this machine, so its contents must
/// fit it.
pub fn checked(hash: &str, sent: &Value) -> Result<Vec<u8>> {
    let body = STANDARD.decode(sent.as_str().context("no contents")?)?;
    if hash_of(&body) != hash {
        bail!("the contents that arrived are not that version");
    }
    Ok(body)
}

/// Keeps such a version as long as the changes that need it.
pub fn fetched(store: &Store, session: &str, hash: &str, sent: &Value) -> Result<()> {
    let body = checked(hash, sent)?;
    store.atomic(|| {
        keep(store, &body)?;
        for e in store.events("session_id = ?1 AND kind = 'code_changed'", &[&session])? {
            if files_of(&e).iter().any(|f| [&f.before, &f.after].into_iter().flatten().any(|h| h == hash)) {
                store.exec("INSERT OR IGNORE INTO blob_refs VALUES (?1, ?2)", &[&e.id, &hash])?;
            }
        }
        Ok(())
    })
}

/// The versions that a comparison needs and that are not here.
pub fn missing(store: &Store, session: &str, since: i64, call: Option<i64>) -> Result<BTreeSet<String>> {
    let mut out = BTreeSet::new();
    for n in load(store, session, since, call)?.files.iter().filter(|n| n.text.is_none()) {
        if n.by.iter().any(|(_, f)| f.binary || f.withheld.is_some()) {
            continue;
        }
        for h in [&n.before, &n.last.after].into_iter().flatten() {
            if blob(store, h)?.is_none() {
                out.insert(h.clone());
            }
        }
    }
    Ok(out)
}

/// Forgets versions that are 30 days old, and those that no event needs any more.
pub fn purge(store: &Store, now: i64) -> Result<()> {
    store.exec("DELETE FROM blob_refs WHERE event_id NOT IN (SELECT id FROM events WHERE ts > ?)", &[&(now - KEEP)])?;
    store.exec("DELETE FROM blobs WHERE hash NOT IN (SELECT hash FROM blob_refs)", &[])?;
    Ok(())
}

// ---------- comparing ----------

/// Compares two versions, each given with its hash. Results are remembered, because the page asks again after every event.
fn compare(name: &str, before: Option<(&str, &str)>, after: Option<(&str, &str)>) -> Arc<Diff> {
    type Key = (String, Option<String>, Option<String>);
    static DONE: LazyLock<Mutex<HashMap<Key, Arc<Diff>>>> = LazyLock::new(Mutex::default);
    let key = (name.to_owned(), before.map(|b| b.0.to_owned()), after.map(|a| a.0.to_owned()));
    if let Some(d) = DONE.lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
        return d.clone();
    }
    let d = Arc::new(diff(name, before.map(|b| b.1), after.map(|a| a.1)));
    let mut done = DONE.lock().unwrap_or_else(|e| e.into_inner());
    if done.len() >= 300 {
        done.clear();
    }
    done.insert(key, d.clone());
    d
}

fn diff(name: &str, before: Option<&str>, after: Option<&str>) -> Diff {
    let mut out = Diff { whole: lines(before.unwrap_or_default(), after.unwrap_or_default(), 1, 1), ..Default::default() };
    if name.rsplit('/').next() == Some("Cargo.toml") {
        out.flags = rust_flags::dependencies(before, after);
    }
    if !name.ends_with(".rs") {
        return out;
    }
    // Code is often invalid for a moment between two edits. It would look as if everything in it was deleted.
    // The parser also rejects some valid new syntax, so what it did not understand before says nothing.
    let bad = |t: Option<&str>| t.is_some_and(rust_flags::broken);
    if bad(before) != bad(after) {
        return Diff { broken: true, ..out };
    }
    let status = match (before, after) {
        (None, _) => FileStatus::Added,
        (_, None) => FileStatus::Deleted,
        _ => FileStatus::Modified,
    };
    let own = |t: Option<&str>| t.map(str::to_owned);
    let change = FileChange { file_path: name.into(), status, old_file_path: None, before_content: own(before), after_content: own(after) };
    let found = compute_semantic_diff(&[change], &create_default_registry(), None, None).changes;
    let inside: HashSet<&String> = found.iter().filter_map(|c| c.parent_name.as_ref()).collect();
    let named = found.iter().any(|c| c.entity_type != "orphan");
    for c in &found {
        let loose = c.entity_type == "orphan";
        let cosmetic = c.structural_change == Some(false) && c.change_type == ChangeType::Modified;
        // A whole new `impl` or module is shown by what is in it.
        let holder = matches!(c.entity_type.as_str(), "impl" | "module") && inside.contains(&c.entity_name);
        if c.change_type == ChangeType::Reordered || holder || (loose && cosmetic && named) {
            continue;
        }
        let gone = c.change_type == ChangeType::Deleted;
        let text = |t: &Option<String>| t.clone().unwrap_or_default();
        let old_line = c.old_start_line.unwrap_or(c.start_line);
        let entity = Entity {
            kind: if loose { "other".into() } else { c.entity_type.clone() },
            name: if loose { "Outside functions".into() } else { c.entity_name.clone() },
            parent: c.parent_name.clone(),
            change: c.change_type.to_string(),
            old_name: c.old_entity_name.clone(),
            line: if gone { old_line } else { c.start_line },
            cosmetic,
        };
        out.entities.push(Part::new(entity, [(text(&c.before_content), old_line), (text(&c.after_content), c.start_line)]));
    }
    let renamed: Vec<(String, String)> = found.iter().filter_map(|c| Some((c.old_entity_name.clone()?, c.entity_name.clone()))).collect();
    out.flags.extend(rust_flags::flags(name, before, after, &renamed));
    out
}

/// A line diff with a little context: `[sign, line number, text]` per line, and null where lines were left out.
fn lines(before: &str, after: &str, old_start: usize, new_start: usize) -> Value {
    let d = similar::TextDiff::configure().timeout(std::time::Duration::from_secs(1)).diff_lines(before, after);
    let mut out = vec![];
    let (mut added, mut removed, mut cut) = (0, 0, 0);
    for (i, group) in d.grouped_ops(CONTEXT).iter().enumerate() {
        if i > 0 && out.len() < MAX_LINES {
            out.push(Value::Null);
        }
        for c in group.iter().flat_map(|op| d.iter_changes(op)) {
            let sign = match c.tag() {
                similar::ChangeTag::Equal => " ",
                similar::ChangeTag::Insert => "+",
                similar::ChangeTag::Delete => "-",
            };
            added += usize::from(sign == "+");
            removed += usize::from(sign == "-");
            if out.len() >= MAX_LINES {
                cut += 1;
                continue;
            }
            let n = c.new_index().map(|n| n + new_start).or(c.old_index().map(|n| n + old_start));
            out.push(json!([sign, n, c.value().trim_end_matches(['\n', '\r']).chars().take(400).collect::<String>()]));
        }
    }
    json!({"lines": out, "added": added, "removed": removed, "cut": cut})
}

// ---------- the view ----------

/// A file over several calls, from before the first to after the last.
struct Net {
    last: File,
    status: &'static str,
    before: Option<String>,
    /// The two versions, if they are text that is still kept.
    text: Option<(Option<String>, Option<String>)>,
    /// (index in `calls`, what it did to this file)
    by: Vec<(usize, File)>,
    /// Someone else changed it in between.
    gap: bool,
}

pub struct Found {
    calls: Vec<Value>,
    files: Vec<Net>,
    saved: Vec<Value>,
    more: u64,
}

fn files_of(e: &Event) -> Vec<File> {
    serde_json::from_value(e.detail["files"].clone()).unwrap_or_default()
}

/// Reads what the view needs. `since` and `call` (an event of the change) narrow it down.
pub fn load(store: &Store, session: &str, since: i64, call: Option<i64>) -> Result<Found> {
    let events = store.events("session_id = ?1 AND kind IN ('code_changed', 'artifact_saved') AND ts > ?2", &[&session, &since])?;
    let mut out = Found { calls: vec![], files: vec![], saved: vec![], more: 0 };
    for e in events.iter().filter(|e| call.is_none_or(|c| e.id == c)) {
        let start = store.events("session_id = ?1 AND tool_call_id = ?2 AND kind = 'tool_start'", &[&session, &e.tool_call_id])?.pop();
        let prompt = store.events("session_id = ?1 AND turn_id = ?2 AND kind = 'prompt'", &[&session, &e.turn_id])?.into_iter().next();
        let at = out.calls.len();
        out.calls.push(json!({
            "change": e.id, "event": start.map(|s| crate::views::light(&s, false)),
            "prompt": prompt.map(|p| json!({"id": p.id, "text": p.detail_str("text").unwrap_or(&p.summary)})),
        }));
        out.more += e.detail["more"].as_u64().unwrap_or(0);
        for f in files_of(e) {
            if e.kind == Kind::ArtifactSaved {
                let here = f.after.as_ref().map(|h| store.db.query_row("SELECT LENGTH(body) FROM blobs WHERE hash = ?", [h], |r| r.get::<_, i64>(0)).optional()).transpose()?.flatten();
                out.saved.retain(|s: &Value| s["path"] != f.path.as_str()); // only the latest version
                if f.status != "deleted" {
                    out.saved.push(json!({"path": f.path, "hash": f.after, "size": here, "withheld": f.withheld, "binary": f.binary, "call": at, "ts": e.ts, "away": here.is_none() && split(session).0.is_some()}));
                }
                continue;
            }
            match out.files.iter_mut().find(|n| n.last.path == f.path) {
                Some(n) => {
                    n.gap |= n.last.after != f.before;
                    n.by.push((at, f.clone()));
                    n.last = f;
                }
                None => out.files.push(Net { before: f.before.clone(), status: "", text: None, by: vec![(at, f.clone())], gap: false, last: f }),
            }
        }
    }
    for n in &mut out.files {
        n.status = match (n.by[0].1.status.as_str(), n.last.status.as_str()) {
            ("added", "deleted") => "gone",
            ("added", _) => "added",
            (_, "deleted") => "deleted",
            _ => "modified",
        };
        let plain = |f: &File| !f.binary && f.withheld.is_none();
        if !n.by.iter().all(|(_, f)| plain(f)) {
            continue;
        }
        let version = |h: &Option<String>| -> Result<Option<Option<String>>> {
            let Some(h) = h else { return Ok(Some(None)) };
            Ok(blob(store, h)?.and_then(|b| String::from_utf8(b).ok()).map(Some))
        };
        n.text = version(&n.before)?.zip(version(&n.last.after)?);
    }
    // What was made and removed again leaves nothing to look at, and neither does what was changed back.
    out.files.retain(|n| n.status != "gone" && (n.before != n.last.after || n.last.withheld.is_some()));
    Ok(out)
}

/// Compares the versions. This can take a moment, so it is done without holding the store.
pub fn show(found: Found) -> Value {
    let files: Vec<Value> = found.files.iter().map(net).collect();
    json!({"files": files, "calls": found.calls, "saved": found.saved, "more": found.more})
}

/// The worktrees a session changed files in.
pub fn roots(store: &Store, session: &str) -> Result<BTreeSet<String>> {
    let events = store.events("session_id = ?1 AND kind = 'code_changed'", &[&session])?;
    Ok(events.iter().flat_map(files_of).filter_map(|f| f.root().map(str::to_owned)).collect())
}

/// The files that are in them now, by name. Reads the disk, so it is done without holding the store.
pub fn listings(roots: BTreeSet<String>) -> Value {
    roots.into_iter().map(|root| {
        let files = snapshot::listing(Path::new(&root));
        let count = files.as_ref().map(BTreeSet::len);
        json!({"root": root, "count": count, "files": files.filter(|f| f.len() <= MAX_LISTED)})
    }).collect()
}

fn net(n: &Net) -> Value {
    let f = &n.last;
    let version = |h: &Option<String>, t: &Option<String>| h.clone().zip(t.clone());
    let d = match &n.text {
        Some((a, b)) => {
            let (a, b) = (version(&n.before, a), version(&f.after, b));
            compare(&f.name, a.as_ref().map(|x| (x.0.as_str(), x.1.as_str())), b.as_ref().map(|x| (x.0.as_str(), x.1.as_str())))
        }
            // The versions are gone, but what each call did is still known.
        None => {
            let mut all: Vec<Part> = vec![];
            for e in n.by.iter().flat_map(|(_, f)| &f.entities) {
                all.retain(|p| (&p.entity.name, &p.entity.parent) != (&e.name, &e.parent));
                all.push(Part { entity: e.clone(), text: Default::default(), diff: Value::Null });
            }
            Arc::new(Diff { entities: all, flags: n.by.iter().flat_map(|(_, f)| f.flags.clone()).collect(), ..Default::default() })
        }
    };
    let parts = join_renamed(n, d.entities.clone());
    // A flag belongs to the function it names. One in the old version can only belong to what is gone.
    let holder = |flag: &Flag| {
        let holds = |e: &Entity| e.kind != "other" && e.name == flag.name && (e.change == "deleted") == flag.gone;
        let inside = |p: &Part| p.entity.line <= flag.line && flag.line < p.entity.line + p.text[usize::from(!flag.gone)].0.lines().count().max(1);
        // The same name can be there twice, such as two types with a `new`.
        parts.iter().position(|p| holds(&p.entity) && inside(p)).or_else(|| parts.iter().position(|p| holds(&p.entity)))
    };
    let all: Vec<Flag> = d.flags.iter().filter_map(|f| {
        // Renamed in one call and rewritten in another, so it was not removed after all.
        match parts.iter().find(|p| f.gone && p.entity.old_name.as_ref() == Some(&f.name)) {
            Some(p) if f.flag == "public_removed" => Some(Flag { flag: "signature".into(), name: p.entity.name.clone(), line: p.entity.line, gone: false }),
            Some(_) => None,
            None => Some(f.clone()),
        }
    }).collect();
    let flags: Vec<(Option<usize>, &Flag)> = all.iter().map(|f| (holder(f), f)).collect();
    let entities: Vec<Value> = parts.iter().enumerate().map(|(i, p)| {
        let mut v = json!(p.entity);
        v["diff"] = p.diff.clone();
        v["flags"] = flags.iter().filter(|(at, _)| *at == Some(i)).map(|(_, f)| json!(f)).collect();
        v["by"] = json!(authors(n, &p.entity));
        v
    }).collect();
    json!({
        "path": f.path, "name": f.name, "root": f.root(), "status": n.status, "binary": f.binary, "withheld": f.withheld,
        "before": n.before, "after": f.after, "broken": d.broken, "gap": n.gap,
        "expired": n.text.is_none() && !f.binary && f.withheld.is_none(),
        "unsure": n.by.iter().find_map(|(_, f)| f.unsure.clone()),
        "unsure_calls": n.by.iter().filter(|(_, f)| f.unsure.is_some()).map(|(c, _)| c).collect::<Vec<_>>(),
        "entities": entities, "diff": d.whole,
        "flags": flags.iter().filter(|(at, _)| at.is_none()).map(|(_, f)| f).collect::<Vec<_>>(),
        "all_flags": all, "by": n.by.iter().map(|(c, _)| c).collect::<Vec<_>>(),
    })
}

/// A function renamed in one call and rewritten in another looks like one deleted and one added. The calls know better.
fn join_renamed(n: &Net, mut parts: Vec<Part>) -> Vec<Part> {
    let mut i = 0;
    while i < parts.len() {
        if parts[i].entity.change == "added" {
            let names = names(n, &parts[i].entity);
            let old = parts.iter().position(|p| p.entity.change == "deleted" && p.entity.kind == parts[i].entity.kind && names[1..].contains(&p.entity.name));
            if let Some(o) = old {
                let entity = Entity { change: "renamed".into(), old_name: Some(parts[o].entity.name.clone()), ..parts[i].entity.clone() };
                parts[i] = Part::new(entity, [parts[o].text[0].clone(), parts[i].text[1].clone()]);
                parts.remove(o);
                i -= usize::from(o < i);
            }
        }
        i += 1;
    }
    parts
}

/// The names that a part of a file has had, newest first.
fn names(n: &Net, e: &Entity) -> Vec<String> {
    let mut out = vec![e.name.clone()];
    for (_, f) in n.by.iter().rev() {
        let was = f.entities.iter().find(|x| out.last() == Some(&x.name)).and_then(|x| x.old_name.clone());
        out.extend(was);
    }
    out
}

/// The calls that changed a part of a file, newest first.
fn authors(n: &Net, e: &Entity) -> Vec<usize> {
    let names = names(n, e);
    let out: Vec<usize> = n.by.iter().rev().filter(|(_, f)| {
        f.entities.iter().any(|x| names.contains(&x.name) && (x.parent == e.parent || x.old_name.is_some()))
    }).map(|(c, _)| *c).collect();
    // A call that left the file invalid could not be split into functions.
    if out.is_empty() { n.by.iter().rev().map(|(c, _)| *c).collect() } else { out }
}

/// What one call changed, in few words, for the timeline.
pub fn outline(e: &Event) -> Value {
    let files: Vec<Value> = files_of(e).iter().map(|f| {
        let parts = f.entities.iter().filter(|x| !x.cosmetic).map(part);
        json!({"path": f.path, "name": f.name, "status": f.status, "parts": parts.collect::<Vec<_>>(), "flags": f.flags, "unsure": f.unsure})
    }).collect();
    json!({"id": e.id, "kind": e.kind, "files": files, "more": e.detail["more"]})
}

fn part(e: &Entity) -> Value {
    json!({"kind": e.kind, "name": e.name, "parent": e.parent, "change": e.change})
}

/// The result of all calls, in few words, for the card.
pub fn brief(found: Found) -> Value {
    let files: Vec<Value> = found.files.iter().map(|n| {
        let v = net(n);
        let parts: Vec<Value> = v["entities"].as_array().into_iter().flatten().filter(|e| e["kind"] != "other" && e["cosmetic"] != true).map(|e| json!({"name": e["name"], "parent": e["parent"], "change": e["change"]})).collect();
        json!({"path": v["path"], "name": v["name"], "status": v["status"], "parts": parts, "flags": v["all_flags"]})
    }).collect();
    json!({"files": files, "saved": found.saved.len(), "more": found.more})
}

/// Whether a search finds something in what a call changed: a file, or a function.
pub fn mentions(e: &Event, text: &str) -> bool {
    let has = |s: &str| s.to_lowercase().contains(text);
    files_of(e).iter().any(|f| has(&f.path) || f.entities.iter().any(|x| has(&x.name)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::snapshot::tests::Repo;

    const A: &str = "pub fn get(x: u8) -> u8 {\n    x\n}\n\nfn helper() {\n    let a = 1;\n    let b = a + 2;\n    println!(\"{b}\");\n}\n";

    struct World {
        store: Store,
        repo: Repo,
        ts: i64,
    }

    impl World {
        fn new() -> Self {
            let repo = Repo::new();
            repo.write("src/a.rs", A);
            repo.git("add -A");
            repo.git("commit -qm a");
            World { store: Store::memory(), repo, ts: 1000 }
        }
        fn event(&mut self, kind: Kind, turn: &str, call: Option<&str>, detail: Value) -> i64 {
            self.ts += 1;
            let d = Draft { kind, actor: Actor::User, category: Category::Edit, summary: "sum".into(), session_id: "s".into(), agent_id: None, turn_id: Some(turn.into()),
                tool_call_id: call.map(Into::into), cwd: None, detail, action: None };
            let raw = self.store.add_raw(self.ts, "h", "{}").unwrap();
            let x = Extra { ts: self.ts, harness: "h".into(), raw_ref: raw, ref_id: None, parent_agent_id: None, project: None, risk: Risk::quiet() };
            self.store.add_event(&d, &x).unwrap()
        }
        /// One edit, asked for in its own turn.
        fn edit(&mut self, id: &str, file: &str, text: Option<&str>) {
            self.event(Kind::Prompt, id, None, json!({"text": format!("do {id}")}));
            let start = self.event(Kind::ToolStart, id, Some(id), json!({"path": file}));
            self.repo.start(id, &[file], false);
            match text {
                Some(t) => self.repo.write(file, t),
                None => std::fs::remove_file(self.repo.root.join(file)).unwrap(),
            }
            let (_, changes, more) = self.repo.finish(id);
            self.ts += 1;
            record(&self.store, start, self.ts, 1, changes, more).unwrap();
        }
        fn view(&self, since: i64, call: Option<i64>) -> Value {
            show(load(&self.store, "s", since, call).unwrap())
        }
    }

    /// Each changed part with the prompts behind it.
    fn parts(v: &Value) -> Vec<String> {
        let prompts = |by: &Value| by.as_array().unwrap().iter().map(|c| v["calls"][c.as_u64().unwrap() as usize]["prompt"]["text"].as_str().unwrap().to_owned()).collect::<Vec<_>>().join(", ");
        v["files"].as_array().unwrap().iter().flat_map(|f| f["entities"].as_array().unwrap()).map(|e| format!("{} {} < {}", e["change"].as_str().unwrap(), e["name"].as_str().unwrap(), prompts(&e["by"]))).collect()
    }

    #[test]
    fn a_function_leads_to_every_call_and_prompt_behind_it() {
        let mut w = World::new();
        w.edit("one", "src/a.rs", Some(&A.replace("x\n", "x + 1\n")));
        let middle = w.ts;
        w.edit("two", "src/a.rs", Some(&A.replace("x\n", "x + 2\n").replace("helper", "assist")));
        w.edit("three", "src/a.rs", Some(&A.replace("x\n", "x + 2\n").replace("helper", "assist").replace("a + 2", "a + 3")));
        let v = w.view(0, None);
        assert_eq!(parts(&v), ["modified get < do two, do one", "renamed assist < do three, do two"]);
        let get = &v["files"][0]["entities"][0];
        assert_eq!(get["diff"]["lines"], json!([[" ", 1, "pub fn get(x: u8) -> u8 {"], ["-", 2, "    x"], ["+", 2, "    x + 2"], [" ", 3, "}"]]));
        // Since a moment, the comparison starts from the version of that moment.
        let v = w.view(middle, None);
        assert_eq!(parts(&v), ["modified get < do two", "renamed assist < do three, do two"]);
        assert_eq!(v["files"][0]["entities"][0]["diff"]["lines"][1], json!(["-", 2, "    x + 1"]));
        // And from one call to what it changed.
        let id = v["calls"][1]["change"].as_i64().unwrap();
        assert_eq!(parts(&w.view(0, Some(id))), ["modified assist < do three"]);
    }

    #[test]
    fn renaming_and_rewriting_a_public_function_does_not_remove_it() {
        let mut w = World::new();
        let renamed = A.replace("get", "fetch").replace("    x\n", "    let y = x;\n    let z = y;\n    println!(\"{z}\");\n    z\n");
        w.edit("one", "src/a.rs", Some(&renamed.replace("fetch", "get")));
        w.edit("two", "src/a.rs", Some(&renamed));
        let v = w.view(0, None);
        assert_eq!(parts(&v), ["renamed fetch < do two, do one"]);
        assert_eq!(v["files"][0]["all_flags"], json!([{"flag": "signature", "name": "fetch", "line": 1}]));
    }

    #[test]
    fn code_that_is_invalid_for_a_moment_is_not_a_deletion() {
        let mut w = World::new();
        w.edit("one", "src/a.rs", Some(&A.replace("x\n}", "x + 1\n")));
        let v = w.view(0, None);
        assert_eq!((&v["files"][0]["broken"], parts(&v).len()), (&json!(true), 0));
        assert!(v["files"][0]["diff"]["added"].as_i64() > Some(0));
        w.edit("two", "src/a.rs", Some(&A.replace("x\n", "x + 1\n")));
        assert_eq!(parts(&w.view(0, None)), ["modified get < do two, do one"]);
    }

    #[test]
    fn flags_belong_to_their_function() {
        let mut w = World::new();
        w.edit("one", "src/a.rs", Some(&A.replace("x: u8", "x: u16").replace("let a = 1", "let a = f().unwrap()")));
        w.edit("two", "Cargo.toml", Some("[dependencies]\nrand = \"0.9\"\n"));
        let v = w.view(0, None);
        let flags = |v: &Value| v["flags"].as_array().unwrap().iter().map(|f| f["flag"].as_str().unwrap().to_owned()).collect::<Vec<_>>();
        let parts = v["files"][0]["entities"].as_array().unwrap();
        assert_eq!((flags(&parts[0]), flags(&parts[1])), (vec!["signature".into()], vec!["unwrap".into()]));
        assert_eq!(flags(&v["files"][1]), ["dependency"]);
    }

    #[test]
    fn what_was_undone_is_not_shown_and_others_changes_are_marked() {
        let mut w = World::new();
        w.edit("one", "b.txt", Some("x\n"));
        w.edit("two", "b.txt", Some("one\n"));
        w.edit("three", "tmp.txt", Some("x\n"));
        w.edit("four", "tmp.txt", None);
        assert_eq!(w.view(0, None)["files"], json!([]));
        w.edit("five", "a.txt", Some("x\n"));
        w.repo.write("a.txt", "mine\n");
        w.edit("six", "a.txt", Some("y\n"));
        assert_eq!(w.view(0, None)["files"][0]["gap"], true);
    }

    #[test]
    fn versions_are_redacted_shared_and_forgotten() {
        let mut w = World::new();
        w.edit("one", "k.txt", Some("password = hunter2hunter2\n"));
        w.edit("two", "copy.txt", Some("password = hunter2hunter2\n"));
        let count = |w: &World| w.store.db.query_row("SELECT COUNT(*) FROM blobs", [], |r| r.get::<_, i64>(0)).unwrap();
        assert_eq!(count(&w), 1);
        let v = w.view(0, None);
        let body = blob(&w.store, v["files"][0]["after"].as_str().unwrap()).unwrap().unwrap();
        assert_eq!(body, b"password = [redacted:secret]\n");
        w.edit("three", "src/a.rs", Some(&A.replace("x\n", "x + 1\n")));
        purge(&w.store, w.ts + KEEP - 1).unwrap();
        assert_eq!(count(&w), 2);
        purge(&w.store, w.ts + KEEP + 1).unwrap();
        assert_eq!(count(&w), 0);
        // What changed is still known.
        let v = w.view(0, None);
        assert_eq!((parts(&v), &v["files"][2]["expired"]), (vec!["modified get < do three".into()], &json!(true)));
    }
}
