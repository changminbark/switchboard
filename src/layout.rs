//! How sessions are arranged and named: each is in a project, optionally in a group inside it, or unsorted.
//! A new session joins the project that its folder belongs to. A folder belongs to one project at most.
use crate::link::{prefix, split};
use crate::store::Store;
use anyhow::{Result, bail};
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Debug, Default, Clone, Copy, PartialEq, Serialize)]
pub struct Place {
    pub project: Option<i64>,
    pub group: Option<i64>,
}

/// Anything that can be named, focused or moved. Written as "project:1", "group:2" or "session:abc".
#[derive(Debug, Clone, PartialEq)]
pub enum Key {
    Project(i64),
    Group(i64),
    Session(String),
}

impl Key {
    pub fn parse(s: &str) -> Option<Key> {
        let (kind, id) = s.split_once(':')?;
        match kind {
            "project" => id.parse().ok().map(Key::Project),
            "group" => id.parse().ok().map(Key::Group),
            "session" => Some(Key::Session(id.to_owned())),
            _ => None,
        }
    }

    pub fn holds(&self, session: &str, place: Place) -> bool {
        match self {
            Key::Project(p) => place.project == Some(*p),
            Key::Group(g) => place.group == Some(*g),
            Key::Session(s) => s == session,
        }
    }
}

pub struct Layout {
    groups: HashMap<i64, i64>,
    /// Each session's own project or group.
    own: HashMap<String, Place>,
    trashed: HashSet<String>,
}

impl Layout {
    pub fn load(store: &Store) -> Result<Self> {
        let mut q = store.db.prepare_cached("SELECT id, project FROM session_groups")?;
        let groups = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
        let mut q = store.db.prepare_cached("SELECT session_id, project, group_id FROM sessions WHERE project IS NOT NULL OR group_id IS NOT NULL")?;
        let own = q.query_map([], |r| Ok((r.get(0)?, Place { project: r.get(1)?, group: r.get(2)? })))?.collect::<rusqlite::Result<_>>()?;
        let mut q = store.db.prepare_cached("SELECT session_id FROM sessions WHERE trash_id IS NOT NULL")?;
        let trashed = q.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        Ok(Layout { groups, own, trashed })
    }

    /// Without a project, a session is unsorted.
    pub fn place(&self, session: &str) -> Place {
        let own = self.own.get(session).copied().unwrap_or_default();
        Place { project: own.group.map_or(own.project, |g| self.groups.get(&g).copied()), group: own.group }
    }

    pub fn trashed(&self, session: &str) -> bool {
        self.trashed.contains(session)
    }
}

/// Every session with events, the deleted ones included.
pub fn all_sessions(store: &Store) -> Result<Vec<String>> {
    let mut q = store.db.prepare_cached("SELECT DISTINCT session_id FROM events")?;
    Ok(q.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?)
}

/// The sessions in a project or group, or the session itself. Not those in the trash.
pub fn members(store: &Store, key: &Key) -> Result<Vec<String>> {
    let layout = Layout::load(store)?;
    let mut out = vec![];
    for s in all_sessions(store)? {
        if !layout.trashed(&s) && key.holds(&s, layout.place(&s)) {
            out.push(s);
        }
    }
    Ok(out)
}

/// How many sessions something has. For each folder they were started in: how many, and the project that new ones
/// started there join.
type Inside = (usize, BTreeMap<String, (usize, Option<i64>)>);

fn started_in(store: &Store) -> Result<HashMap<String, Inside>> {
    let layout = Layout::load(store)?;
    let mut owner = store.db.prepare_cached("SELECT f.project FROM sessions s JOIN folders f ON f.path = s.folder WHERE s.session_id = ?")?;
    let mut out: HashMap<String, Inside> = HashMap::new();
    for s in all_sessions(store)?.iter().filter(|s| !layout.trashed(s)) {
        let (at, dir) = (layout.place(s), crate::views::start_dir(store, s)?);
        let joins: Option<i64> = owner.query_row([s], |r| r.get(0)).optional()?;
        for key in [at.project.map(|p| format!("project:{p}")), at.group.map(|g| format!("group:{g}"))].into_iter().flatten() {
            let (n, dirs) = out.entry(key).or_default();
            *n += 1;
            if let Some(d) = &dir {
                let machine = split(s).0.map(prefix).unwrap_or_default();
                dirs.entry(machine + d).or_insert((0, joins)).0 += 1;
            }
        }
    }
    Ok(out)
}

/// Gives a session its place when its first event arrives: the project that its folder belongs to. For a folder
/// without one, it stays unsorted, or gets a new project if the user wants that.
pub fn launch(store: &Store, session: &str, folder: &str) -> Result<()> {
    let mut q = store.db.prepare_cached("SELECT folder IS NOT NULL FROM sessions WHERE session_id = ?")?;
    if q.query_row([session], |r| r.get(0)).optional()? == Some(true) {
        return Ok(());
    }
    store.set_session(session, "folder", folder)?;
    let mut project = owner(store, folder)?;
    if project.is_none() && store.setting("auto_projects")?.as_deref() == Some("1") {
        store.exec("INSERT INTO projects (path) VALUES (NULL)", &[])?;
        project = Some(store.db.last_insert_rowid());
        give(store, folder, project)?;
    }
    store.set_session(session, "project", project)
}

/// Puts a session that an agent started into that agent's project, if its own folder has none.
pub fn adopt(store: &Store, session: &str, parent: &str) -> Result<()> {
    let layout = Layout::load(store)?;
    let folder: Option<String> = store.db.prepare_cached("SELECT folder FROM sessions WHERE session_id = ?")?.query_row([session], |r| r.get(0)).optional()?.flatten();
    let owned = folder.map(|f| owner(store, &f)).transpose()?.flatten().is_some();
    match layout.place(parent).project {
        Some(p) if !owned && layout.place(session) == Place::default() => store.set_session(session, "project", p),
        _ => Ok(()),
    }
}

fn owner(store: &Store, folder: &str) -> Result<Option<i64>> {
    Ok(store.db.prepare_cached("SELECT project FROM folders WHERE path = ?")?.query_row([folder], |r| r.get(0)).optional()?)
}

fn give(store: &Store, folder: &str, project: Option<i64>) -> Result<()> {
    match project {
        Some(p) => store.exec("INSERT INTO folders VALUES (?1, ?2) ON CONFLICT(path) DO UPDATE SET project = ?2", &[&folder, &p])?,
        None => store.exec("DELETE FROM folders WHERE path = ?", &[&folder])?,
    };
    Ok(())
}

/// After these sessions have moved, their folders follow. A folder stays with its project while any session started
/// there is still in it. Otherwise it goes to the project with the newest one, or to none if all are unsorted.
/// Returns the owners from before.
fn follow(store: &Store, sessions: &[String]) -> Result<Vec<(String, Option<i64>)>> {
    let mut before: Vec<(String, Option<i64>)> = vec![];
    let mut folder = store.db.prepare_cached("SELECT folder FROM sessions WHERE session_id = ?")?;
    let mut inside = store.db.prepare_cached(
        "SELECT COALESCE(g.project, s.project) AS p FROM sessions s LEFT JOIN session_groups g ON g.id = s.group_id
         WHERE s.folder = ? AND p IS NOT NULL ORDER BY (SELECT MIN(ts) FROM events e WHERE e.session_id = s.session_id) DESC",
    )?;
    for s in sessions {
        let Some(path) = folder.query_row([s], |r| r.get::<_, Option<String>>(0)).optional()?.flatten() else { continue };
        if before.iter().any(|(p, _)| *p == path) {
            continue;
        }
        let old = owner(store, &path)?;
        let now: Vec<i64> = inside.query_map([&path], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        if old.is_none_or(|p| !now.contains(&p)) {
            give(store, &path, now.first().copied())?;
        }
        before.push((path, old));
    }
    Ok(before)
}

/// Projects and groups with the user's names for them, or a number.
pub fn names(store: &Store) -> Result<Value> {
    let mut q = store.db.prepare_cached("SELECT id, COALESCE(name, 'Project ' || id), name IS NOT NULL, x, y, description, kept, color FROM projects ORDER BY id")?;
    let inside = started_in(store)?;
    let more = |key: String, description: Option<String>| {
        let (sessions, dirs) = inside.get(&key).cloned().unwrap_or_default();
        let folders: Vec<Value> = dirs.into_iter().map(|(path, (n, joins))| {
            let (machine, path) = split(&path);
            json!({"path": path, "machine": machine.map(prefix).unwrap_or_default(), "sessions": n, "joins": joins})
        }).collect();
        json!({"key": key, "description": description, "sessions": sessions, "folders": folders})
    };
    let with = |mut v: Value, rest: Value| {
        v.as_object_mut().expect("an object").extend(rest.as_object().cloned().unwrap_or_default());
        v
    };
    let projects = q.query_map([], |r| {
        let at = r.get::<_, Option<f64>>(3)?.zip(r.get::<_, Option<f64>>(4)?);
        let key = format!("project:{}", r.get::<_, i64>(0)?);
        Ok(with(json!({"at": at, "color": r.get::<_, Option<String>>(7)?, "kept": r.get::<_, bool>(6)?, "name": r.get::<_, String>(1)?, "renamed": r.get::<_, bool>(2)?}), more(key, r.get(5)?)))
    })?;
    let mut q = store.db.prepare_cached("SELECT id, project, COALESCE(name, 'Group ' || id), name IS NOT NULL, description, color FROM session_groups ORDER BY id")?;
    let groups = q.query_map([], |r| {
        let key = format!("group:{}", r.get::<_, i64>(0)?);
        Ok(with(json!({"project": r.get::<_, i64>(1)?, "color": r.get::<_, Option<String>>(5)?, "name": r.get::<_, String>(2)?, "renamed": r.get::<_, bool>(3)?}), more(key, r.get(4)?)))
    })?;
    Ok(json!({"projects": projects.collect::<rusqlite::Result<Vec<_>>>()?, "groups": groups.collect::<rusqlite::Result<Vec<_>>>()?}))
}

/// An empty name goes back to the default. False if there is no such thing.
pub fn rename(store: &Store, key: &Key, name: &str) -> Result<bool> {
    let name: String = crate::redact::text(name.trim()).chars().take(60).collect();
    let name = Some(name).filter(|n| !n.is_empty());
    let changed = match key {
        Key::Project(id) => store.exec("UPDATE projects SET name = ? WHERE id = ?", &[&name, id])?,
        Key::Group(id) => store.exec("UPDATE session_groups SET name = ? WHERE id = ?", &[&name, id])?,
        Key::Session(s) if known(store, s)? => {
            store.set_session(s, "name", name)?;
            1
        }
        Key::Session(_) => 0,
    };
    Ok(changed > 0)
}

/// A project's or group's description. Empty removes it. False if there is no such thing.
pub fn describe(store: &Store, key: &Key, text: &str) -> Result<bool> {
    let text: String = crate::redact::text(text.trim()).chars().take(300).collect();
    let text = Some(text).filter(|t| !t.is_empty());
    Ok(match key {
        Key::Project(id) => store.exec("UPDATE projects SET description = ? WHERE id = ?", &[&text, id])?,
        Key::Group(id) => store.exec("UPDATE session_groups SET description = ? WHERE id = ?", &[&text, id])?,
        Key::Session(_) => 0,
    } > 0)
}

/// The tints to choose from. Red, orange and yellow are left out, because they mean that something needs the user.
const COLORS: [&str; 6] = ["blue", "teal", "green", "purple", "pink", "gray"];

/// Tints a project, group or session. Empty removes the tint. False if there is no such thing or colour.
pub fn color(store: &Store, key: &Key, color: &str) -> Result<bool> {
    let color = Some(color).filter(|c| !c.is_empty());
    if color.is_some_and(|c| !COLORS.contains(&c)) {
        return Ok(false);
    }
    Ok(match key {
        Key::Project(id) => store.exec("UPDATE projects SET color = ? WHERE id = ?", &[&color, id])?,
        Key::Group(id) => store.exec("UPDATE session_groups SET color = ? WHERE id = ?", &[&color, id])?,
        Key::Session(s) if known(store, s)? => {
            store.set_session(s, "color", color)?;
            1
        }
        Key::Session(_) => 0,
    } > 0)
}

/// `shown_until` of a pinned session.
pub const PINNED: i64 = i64::MAX;

/// Whether the user wants a session on the map.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Show {
    /// Always. It is never moved to the trash for being inactive either.
    Pin,
    /// While it is recent or needs the user.
    Default,
    /// Not until something new happens in it.
    Hide,
}

/// False if there is no such session, or it was deleted.
pub fn show(store: &Store, session: &str, how: Show, now: i64) -> Result<bool> {
    if !known(store, session)? || Layout::load(store)?.trashed(session) {
        return Ok(false);
    }
    store.atomic(|| {
        // It may have been pinned for longer than the two weeks, which would otherwise be over at once.
        store.exec("UPDATE sessions SET touched = ? WHERE session_id = ? AND shown_until = ?", &[&now, &session, &PINNED])?;
        store.set_session(session, "shown_until", (how == Show::Pin).then_some(PINNED))?;
        store.set_session(session, "hidden_at", (how == Show::Hide).then_some(now))
    })?;
    Ok(true)
}

pub fn known(store: &Store, session: &str) -> Result<bool> {
    Ok(store.db.prepare_cached("SELECT 1 FROM events WHERE session_id = ? LIMIT 1")?.exists([session])?)
}

/// What a move replaced, so it can be put back.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Undo {
    /// (session, its own project, its group)
    sessions: Vec<(String, Option<i64>, Option<i64>)>,
    /// (group, project)
    groups: Vec<(i64, i64)>,
    /// (folder, the project it belonged to)
    #[serde(default)]
    folders: Vec<(String, Option<i64>)>,
}

#[derive(Debug, Serialize)]
pub struct Moved {
    /// The project or group that things are now in, or "unsorted".
    pub into: String,
    pub undo: Undo,
}

/// Moves a session or a group. `to` is a key, "new" for a new project, "unsorted" for none, or "apart" to break up a group.
/// Dropping a session on another makes a group of the two, or joins the group it is in.
pub fn shift(store: &Store, key: &Key, to: &str) -> Result<Moved> {
    store.atomic(|| {
        let layout = Layout::load(store)?;
        let project = |id: &i64| -> Result<i64> {
            if !store.db.prepare_cached("SELECT 1 FROM projects WHERE id = ?")?.exists([id])? {
                bail!("that project no longer exists");
            }
            Ok(*id)
        };
        let mut undo = Undo::default();
        let mut put = |session: &str, to: Place| -> Result<()> {
            let old = layout.own.get(session).copied().unwrap_or_default();
            undo.sessions.push((session.to_owned(), old.project, old.group));
            set(store, session, to)
        };
        let into = match (key, to, Key::parse(to)) {
            (Key::Session(s), _, _) if !known(store, s)? => bail!("that session no longer exists"),
            (Key::Session(s), _, Some(Key::Session(other))) if *s != other && known(store, &other)? => {
                let there = layout.place(&other);
                let group = match there.group {
                    Some(g) => g,
                    None => {
                        let project = match there.project {
                            Some(p) => p,
                            None => new_project(store)?,
                        };
                        let g = new_group(store, project)?;
                        put(&other, Place { project: None, group: Some(g) })?;
                        g
                    }
                };
                put(s, Place { project: None, group: Some(group) })?;
                format!("group:{group}")
            }
            (Key::Session(s), _, Some(Key::Group(g))) if layout.groups.contains_key(&g) => {
                put(s, Place { project: None, group: Some(g) })?;
                format!("group:{g}")
            }
            (Key::Session(s), _, Some(Key::Project(p))) => {
                put(s, Place { project: Some(project(&p)?), group: None })?;
                format!("project:{p}")
            }
            (Key::Session(s), "new", _) => {
                let p = new_project(store)?;
                put(s, Place { project: Some(p), group: None })?;
                format!("project:{p}")
            }
            (Key::Session(s), "unsorted", _) => {
                put(s, Place::default())?;
                "unsorted".into()
            }
            (Key::Group(g), "apart", _) if layout.groups.contains_key(g) => {
                let p = layout.groups[g];
                for (s, _) in layout.own.iter().filter(|(_, at)| at.group == Some(*g)) {
                    put(s, Place { project: Some(p), group: None })?;
                }
                format!("project:{p}")
            }
            (Key::Group(g), _, target) if layout.groups.contains_key(g) => {
                let p = match target {
                    Some(Key::Project(p)) => project(&p)?,
                    None if to == "new" => new_project(store)?,
                    _ => bail!("a group can only be moved into a project"),
                };
                undo.groups.push((*g, layout.groups[g]));
                store.exec("UPDATE session_groups SET project = ? WHERE id = ?", &[&p, g])?;
                format!("project:{p}")
            }
            _ => bail!("that cannot be moved there"),
        };
        let mut all: Vec<String> = undo.sessions.iter().map(|s| s.0.clone()).collect();
        for (g, _) in &undo.groups {
            all.extend(layout.own.iter().filter(|(_, at)| at.group == Some(*g)).map(|(s, _)| s.clone()));
        }
        undo.folders = follow(store, &all)?;
        keep_named(store, &layout, &undo)?;
        settle_focus(store)?;
        Ok(Moved { into, undo })
    })
}

/// A project the user named stays when its last session leaves, until they delete it. `before` is the layout from before the move.
fn keep_named(store: &Store, before: &Layout, moved: &Undo) -> Result<()> {
    let left = moved.sessions.iter().filter_map(|(s, ..)| before.place(s).project).chain(moved.groups.iter().map(|g| g.1));
    for p in left.collect::<HashSet<_>>() {
        if members(store, &Key::Project(p))?.is_empty() {
            store.exec("UPDATE projects SET kept = 1 WHERE id = ? AND name IS NOT NULL", &[&p])?;
        }
    }
    Ok(())
}

/// Makes a group of these sessions, wherever they were before.
pub fn gather(store: &Store, project: &Key, sessions: &[String], name: &str) -> Result<Moved> {
    store.atomic(|| {
        let Key::Project(p) = project else { bail!("a group has to be in a project") };
        if !store.db.prepare_cached("SELECT 1 FROM projects WHERE id = ?")?.exists([p])? {
            bail!("that project no longer exists");
        }
        if sessions.is_empty() {
            bail!("no sessions were chosen");
        }
        let layout = Layout::load(store)?;
        let group = new_group(store, *p)?;
        let mut undo = Undo::default();
        for s in sessions {
            if !known(store, s)? {
                bail!("one of the sessions no longer exists");
            }
            let old = layout.own.get(s).copied().unwrap_or_default();
            undo.sessions.push((s.clone(), old.project, old.group));
            set(store, s, Place { project: None, group: Some(group) })?;
        }
        rename(store, &Key::Group(group), name)?;
        undo.folders = follow(store, sessions)?;
        keep_named(store, &layout, &undo)?;
        settle_focus(store)?;
        Ok(Moved { into: format!("group:{group}"), undo })
    })
}

/// (key, x, y)
pub type Position = (String, f64, f64);

/// Puts projects and unsorted sessions somewhere on the map. `clear` first sends all of them back to the automatic arrangement.
/// Returns every position from before, so it can be undone.
pub fn position(store: &Store, clear: bool, at: &[Position]) -> Result<Vec<Position>> {
    store.atomic(|| {
        let mut q = store.db.prepare_cached(
            "SELECT 'project:' || id AS key, x, y FROM projects WHERE x IS NOT NULL AND y IS NOT NULL
             UNION ALL SELECT 'session:' || session_id, x, y FROM sessions WHERE x IS NOT NULL AND y IS NOT NULL ORDER BY key",
        )?;
        let before = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<rusqlite::Result<_>>()?;
        if clear {
            store.exec("UPDATE projects SET x = NULL, y = NULL", &[])?;
            store.exec("UPDATE sessions SET x = NULL, y = NULL", &[])?;
        }
        for (key, x, y) in at {
            match Key::parse(key) {
                Some(Key::Project(id)) => store.exec("UPDATE projects SET x = ?, y = ? WHERE id = ?", &[x, y, &id])?,
                Some(Key::Session(s)) => store.exec("UPDATE sessions SET x = ?, y = ? WHERE session_id = ?", &[x, y, &s])?,
                _ => bail!("only projects and sessions have a place on the map"),
            };
        }
        Ok(before)
    })
}

pub fn restore(store: &Store, undo: &Undo) -> Result<()> {
    store.atomic(|| {
        for (session, project, group) in &undo.sessions {
            set(store, session, Place { project: *project, group: *group })?;
        }
        for (group, project) in &undo.groups {
            store.exec("UPDATE session_groups SET project = ? WHERE id = ?", &[project, group])?;
        }
        for (folder, project) in &undo.folders {
            give(store, folder, *project)?;
        }
        settle_focus(store)
    })
}

fn set(store: &Store, session: &str, to: Place) -> Result<()> {
    store.set_session(session, "project", to.project)?;
    store.set_session(session, "group_id", to.group)
}

fn new_group(store: &Store, project: i64) -> Result<i64> {
    tidy(store, Some(project))?;
    store.exec("INSERT INTO session_groups (project) VALUES (?)", &[&project])?;
    Ok(store.db.last_insert_rowid())
}

fn new_project(store: &Store) -> Result<i64> {
    tidy(store, None)?;
    store.exec("INSERT INTO projects (path) VALUES (NULL)", &[])?;
    Ok(store.db.last_insert_rowid())
}

/// Makes a project that stays even while it is empty. Returns its key.
pub fn make_project(store: &Store, name: &str) -> Result<String> {
    store.atomic(|| {
        let id = new_project(store)?;
        store.exec("UPDATE projects SET kept = 1 WHERE id = ?", &[&id])?;
        rename(store, &Key::Project(id), name)?;
        Ok(format!("project:{id}"))
    })
}

/// Forgets empty groups and empty projects that no folder belongs to, unless the user made them or they are in the trash. This waits until something new is made,
/// so that undoing a move can still bring them back. `keep` is a project about to be used.
pub fn tidy(store: &Store, keep: Option<i64>) -> Result<()> {
    store.exec("DELETE FROM session_groups WHERE id NOT IN (SELECT group_id FROM sessions WHERE group_id IS NOT NULL)", &[])?;
    store.exec(
        "DELETE FROM projects WHERE NOT kept AND id IS NOT ? AND id NOT IN (SELECT project FROM folders)
         AND 'project:' || id NOT IN (SELECT key FROM trash) AND id NOT IN (SELECT project FROM session_groups)
         AND id NOT IN (SELECT project FROM sessions WHERE project IS NOT NULL)",
        &[&keep],
    )?;
    Ok(())
}

/// Everything being focused on, as keys. Stored one per line.
pub fn focus(store: &Store) -> Result<Vec<String>> {
    Ok(store.setting("focus")?.unwrap_or_default().lines().map(str::to_owned).collect())
}

/// Focusing on something that has become empty would hide everything, so that leaves the focus.
pub fn settle_focus(store: &Store) -> Result<()> {
    let before = focus(store)?;
    let mut left = vec![];
    for f in &before {
        if let Some(key) = Key::parse(f) && !members(store, &key)?.is_empty() {
            left.push(f.as_str());
        }
    }
    if left.len() < before.len() {
        store.set("focus", &left.join("\n"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::tests::waiting;

    /// Sessions a and b in folder /one (project 1), c in /two (project 2).
    fn three() -> Store {
        let mut s = Store::memory();
        for (i, (id, dir)) in [("a", "/one"), ("b", "/one"), ("c", "/two")].iter().enumerate() {
            waiting(&mut s, id, dir, "make", 1000 * (i as i64 + 1));
        }
        s
    }
    fn at(s: &Store, id: &str) -> (Option<i64>, Option<i64>) {
        let p = Layout::load(s).unwrap().place(id);
        (p.project, p.group)
    }
    fn go(s: &Store, key: &str, to: &str) -> Moved {
        shift(s, &Key::parse(key).unwrap(), to).unwrap()
    }

    #[test]
    fn sessions_group_and_groups_move_between_projects() {
        let s = three();
        assert_eq!((at(&s, "a"), at(&s, "c")), ((Some(1), None), (Some(2), None)), "the folder decides where it starts");
        assert_eq!(go(&s, "session:c", "session:a").into, "group:1");
        assert_eq!((at(&s, "a"), at(&s, "c")), ((Some(1), Some(1)), (Some(1), Some(1))), "both are in the target's project");
        go(&s, "session:b", "session:c");
        assert_eq!(at(&s, "b"), (Some(1), Some(1)), "joins the group that is already there");

        go(&s, "group:1", "project:2");
        assert_eq!(["a", "b", "c"].map(|x| at(&s, x)), [(Some(2), Some(1)); 3], "members follow their group");
        go(&s, "group:1", "apart");
        assert_eq!(["a", "b", "c"].map(|x| at(&s, x)), [(Some(2), None); 3], "and stay in its project when it is broken up");
        assert_eq!(go(&s, "session:a", "new").into, "project:3");
        go(&s, "session:a", "project:2");
        assert_eq!(at(&s, "a"), (Some(2), None));
    }

    #[test]
    fn every_move_can_be_undone() {
        let s = three();
        let before = |s: &Store| ["a", "b", "c"].map(|x| at(s, x));
        go(&s, "session:b", "session:a");
        let start = before(&s);
        for (key, to) in [("session:c", "session:a"), ("session:a", "project:2"), ("group:1", "new"), ("group:1", "project:2"), ("group:1", "apart"), ("session:c", "new"), ("session:a", "unsorted")] {
            let m = go(&s, key, to);
            assert_ne!(before(&s), start, "{key} to {to} did something");
            restore(&s, &m.undo).unwrap();
            assert_eq!(before(&s), start, "{key} to {to}");
        }
    }

    #[test]
    fn new_sessions_join_the_project_of_their_folder_or_stay_unsorted() {
        let mut s = three();
        s.set("auto_projects", "0").unwrap();
        waiting(&mut s, "d", "/new", "make", 5000);
        waiting(&mut s, "e", "/one", "make", 6000);
        assert_eq!((at(&s, "d"), at(&s, "e")), ((None, None), (Some(1), None)), "only the new folder is unsorted");
        s.set("auto_projects", "1").unwrap();
        waiting(&mut s, "d", "/new", "make", 7000);
        assert_eq!(at(&s, "d"), (None, None), "the setting does not move a session that is already there");

        // Its folder goes along, so one project can have several.
        let m = go(&s, "session:d", "project:1");
        waiting(&mut s, "f", "/new", "make", 8000);
        waiting(&mut s, "g", "/one", "make", 9000);
        assert_eq!((at(&s, "f"), at(&s, "g")), ((Some(1), None), (Some(1), None)));
        restore(&s, &m.undo).unwrap();
        assert_eq!(owner(&s, "/new").unwrap(), None, "undo gives the folder back too");

        assert_eq!(go(&s, "session:a", "unsorted").into, "unsorted");
        assert_eq!((at(&s, "a"), owner(&s, "/one").unwrap()), ((None, None), Some(1)), "others from its folder are still in the project");
        go(&s, "session:c", "unsorted");
        s.set("auto_projects", "0").unwrap();
        waiting(&mut s, "h", "/two", "make", 10_000);
        assert_eq!(at(&s, "h"), (None, None), "nothing from its folder is left in the project");
        go(&s, "session:c", "session:h");
        assert!(at(&s, "c").0.is_some() && at(&s, "c") == at(&s, "h"), "two unsorted ones make a group in a new project");
        assert!(shift(&s, &Key::parse("group:1").unwrap(), "unsorted").is_err());
    }

    #[test]
    fn a_named_project_stays_when_its_last_session_leaves() {
        let s = three();
        rename(&s, &Key::Project(2), "Infra").unwrap();
        go(&s, "session:c", "unsorted");
        go(&s, "session:a", "unsorted");
        go(&s, "session:b", "unsorted");
        tidy(&s, None).unwrap();
        let left = names(&s).unwrap()["projects"].clone();
        assert_eq!((left.as_array().unwrap().len(), &left[0]["name"], &left[0]["kept"]), (1, &json!("Infra"), &json!(true)), "the unnamed one is gone");
    }

    #[test]
    fn groups_can_be_made_from_a_list() {
        let s = three();
        go(&s, "session:b", "session:a");
        let before = ["a", "b", "c"].map(|x| at(&s, x));
        let list = |ids: &[&str]| ids.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let m = gather(&s, &Key::Project(2), &list(&["a", "c"]), " Checkout ").unwrap();
        assert_eq!(m.into, "group:2");
        assert_eq!(["a", "b", "c"].map(|x| at(&s, x)), [(Some(2), Some(2)), (Some(1), Some(1)), (Some(2), Some(2))]);
        assert_eq!(names(&s).unwrap()["groups"][1]["name"], "Checkout");
        restore(&s, &m.undo).unwrap();
        assert_eq!(["a", "b", "c"].map(|x| at(&s, x)), before);

        for (project, ids) in [(Key::Project(9), &["a"][..]), (Key::Group(1), &["a"]), (Key::Project(1), &[]), (Key::Project(1), &["c", "gone"])] {
            assert!(gather(&s, &project, &list(ids), "").is_err());
        }
        assert_eq!(["a", "b", "c"].map(|x| at(&s, x)), before, "a failed attempt changes nothing");
    }

    #[test]
    fn projects_and_sessions_can_be_placed_and_tidied() {
        let s = three();
        let at = |list: &[(&str, f64, f64)]| list.iter().map(|(k, x, y)| (k.to_string(), *x, *y)).collect::<Vec<Position>>();
        assert_eq!(names(&s).unwrap()["projects"][0]["at"], json!(null));
        assert!(position(&s, false, &at(&[("project:1", 10.0, 20.5), ("session:a", -30.0, 0.0), ("project:9", 1.0, 1.0), ("session:gone", 1.0, 1.0)])).unwrap().is_empty());
        assert_eq!(names(&s).unwrap()["projects"][0]["at"], json!([10.0, 20.5]));
        assert_eq!(crate::views::user_state(&s, "a").unwrap().at, Some((-30.0, 0.0)));
        assert!(position(&s, false, &at(&[("project:1", 5.0, 5.0), ("group:1", 0.0, 0.0)])).is_err());
        assert_eq!(position(&s, false, &at(&[("project:1", 0.0, 0.0)])).unwrap(), at(&[("project:1", 10.0, 20.5), ("session:a", -30.0, 0.0)]));
        let before = position(&s, true, &[]).unwrap();
        assert_eq!((&names(&s).unwrap()["projects"][0]["at"], crate::views::user_state(&s, "a").unwrap().at), (&json!(null), None));
        position(&s, true, &before).unwrap();
        assert_eq!(position(&s, true, &[]).unwrap(), before, "tidying can be undone");
    }

    #[test]
    fn impossible_moves_change_nothing() {
        let s = three();
        go(&s, "session:b", "session:a");
        for (key, to) in [("session:a", "session:a"), ("session:a", "session:gone"), ("session:gone", "new"), ("session:a", "group:9"), ("session:a", "project:9"),
                          ("group:9", "new"), ("group:1", "session:c"), ("group:1", "group:1"), ("project:1", "project:2"), ("session:a", "nonsense")] {
            assert!(shift(&s, &Key::parse(key).unwrap(), to).is_err(), "{key} to {to}");
        }
        assert_eq!(at(&s, "a"), (Some(1), Some(1)));
        assert_eq!(names(&s).unwrap()["projects"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn empty_ones_are_forgotten_and_never_stay_focused() {
        let s = three();
        go(&s, "session:b", "session:a");
        s.set("focus", "group:1\nsession:c").unwrap();
        go(&s, "session:b", "project:1");
        assert_eq!(focus(&s).unwrap(), ["group:1", "session:c"], "one session is still in the group");
        go(&s, "session:a", "new");
        assert_eq!(focus(&s).unwrap(), ["session:c"], "only the empty one leaves the focus");
        go(&s, "session:a", "session:c");
        tidy(&s, None).unwrap();
        let n = names(&s).unwrap();
        assert_eq!(n["groups"].as_array().unwrap().len(), 1);
        assert_eq!(n["projects"].as_array().unwrap().len(), 2, "the empty project is gone");
    }

    #[test]
    fn a_made_project_stays_while_empty() {
        let s = three();
        assert_eq!(make_project(&s, " Research ").unwrap(), "project:3");
        go(&s, "session:a", "project:3");
        go(&s, "session:a", "new");
        tidy(&s, None).unwrap();
        let p = names(&s).unwrap()["projects"][2].clone();
        assert_eq!((&p["name"], &p["kept"], &p["sessions"]), (&json!("Research"), &json!(true), &json!(0)));
        assert_eq!(names(&s).unwrap()["projects"][0]["kept"], false);
    }

    #[test]
    fn colors() {
        let s = three();
        let go = |k: &str, c: &str| color(&s, &Key::parse(k).unwrap(), c).unwrap();
        assert!(go("project:1", "teal") && go("session:a", "pink"));
        let session = |s: &Store| crate::views::user_state(s, "a").unwrap().color;
        assert_eq!((&names(&s).unwrap()["projects"][0]["color"], session(&s).as_deref()), (&json!("teal"), Some("pink")));
        assert!(!go("project:1", "red") && !go("project:9", "teal") && !go("group:9", "teal") && !go("session:x", "teal"));
        assert!(go("project:1", "") && go("session:a", ""));
        assert_eq!((&names(&s).unwrap()["projects"][0]["color"], session(&s)), (&json!(null), None));
    }

    #[test]
    fn folders_come_from_the_sessions_inside() {
        let s = three();
        let get = |s: &Store| names(s).unwrap()["projects"][0].clone();
        assert_eq!((&get(&s)["sessions"], &get(&s)["folders"]), (&json!(2), &json!([{"path": "/one", "machine": "", "sessions": 2, "joins": 1}])));
        go(&s, "session:c", "project:1");
        assert_eq!(get(&s)["folders"], json!([{"path": "/one", "machine": "", "sessions": 2, "joins": 1}, {"path": "/two", "machine": "", "sessions": 1, "joins": 1}]));
        assert_eq!(names(&s).unwrap()["projects"][1]["folders"], json!([]));

        assert!(describe(&s, &Key::Project(1), " Checkout and taxes ").unwrap());
        assert_eq!(get(&s)["description"], "Checkout and taxes");
        describe(&s, &Key::Project(1), " ").unwrap();
        assert_eq!(get(&s)["description"], json!(null));
        assert!(!describe(&s, &Key::Project(9), "x").unwrap() && !describe(&s, &Key::Session("a".into()), "x").unwrap());
    }

    #[test]
    fn names_fall_back_to_a_default() {
        let s = three();
        go(&s, "session:b", "session:a");
        let name = |s: &Store, key: &str, n: &str| rename(s, &Key::parse(key).unwrap(), n).unwrap();
        assert!(name(&s, "project:2", " Shop ") && name(&s, "group:1", "Checkout") && name(&s, "session:a", "Fix tax"));
        assert!(!name(&s, "project:9", "x") && !name(&s, "group:9", "x") && !name(&s, "session:gone", "x"));
        let n = names(&s).unwrap();
        assert_eq!((&n["projects"][0]["name"], &n["projects"][1]["name"], &n["groups"][0]["name"]), (&json!("Project 1"), &json!("Shop"), &json!("Checkout")));
        name(&s, "project:2", "");
        assert_eq!(names(&s).unwrap()["projects"][1]["name"], "Project 2");
    }
}
