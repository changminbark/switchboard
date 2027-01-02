//! Deleted sessions, alone or as a whole project or group, and those that were inactive for two weeks. They keep their place for 30 days, then their data is erased.
use crate::choices::{self, What};
use crate::layout::{self, Key};
use crate::store::Store;
use crate::views;
use anyhow::{Result, bail};
use rusqlite::OptionalExtension;
use serde::Serialize;

const DAY: i64 = 86_400_000;
pub const KEEP: i64 = 30 * DAY;
/// How long a session can be inactive before it goes to the trash by itself.
pub const INACTIVE: i64 = 14 * DAY;

/// One deletion.
#[derive(Debug, Serialize)]
pub struct Entry {
    pub id: i64,
    /// What was deleted: "project:1", "group:2" or "session:abc".
    pub key: String,
    pub deleted: i64,
    /// It went here by itself, for being inactive.
    pub auto: bool,
    /// When its data is erased.
    pub until: i64,
    pub sessions: Vec<Item>,
}

#[derive(Debug, Serialize)]
pub struct Item {
    pub session_id: String,
    pub name: Option<String>,
    pub goal: String,
    pub cwd: Option<String>,
}

/// Moves a session, or everything in a project or group, to the trash. Returns the new entry.
pub fn put(store: &Store, key: &str, now: i64) -> Result<i64> {
    store.atomic(|| {
        let Some(what) = Key::parse(key) else { bail!("not a project, group or session") };
        let sessions = layout::members(store, &what)?;
        let kept = match what {
            Key::Project(p) => store.exec("UPDATE projects SET kept = 0 WHERE id = ? AND kept", &[&p])? > 0,
            _ => false,
        };
        if sessions.is_empty() && !kept {
            bail!("there is nothing in it, or it is already in the Trash");
        }
        store.exec("INSERT INTO trash (key, ts, kept) VALUES (?, ?, ?)", &[&key, &now, &kept])?;
        let id = store.db.last_insert_rowid();
        for s in &sessions {
            store.set_session(s, "trash_id", id)?;
            choices::choose(store, s, What::Trash, true, now)?;
        }
        layout::settle_focus(store)?;
        Ok(id)
    })
}

/// Deletes a session here because I deleted it on another machine. Its 30 days began there. One that went to the trash by
/// itself becomes one that I deleted.
pub fn follow(store: &Store, session: &str, ts: i64) -> Result<()> {
    wake(store, session, ts)?;
    if !layout::Layout::load(store)?.trashed(session) {
        store.exec("INSERT INTO trash (key, ts) VALUES ('session:' || ?, ?)", &[&session, &ts])?;
        store.set_session(session, "trash_id", store.db.last_insert_rowid())?;
        layout::settle_focus(store)?;
    }
    Ok(())
}

/// Moves each session that has been inactive for two weeks, unless it is pinned, to the trash, as an entry of its own. Returns how many.
pub fn put_inactive(store: &Store, now: i64) -> Result<usize> {
    store.atomic(|| {
        let mut q = store.db.prepare_cached(
            "SELECT e.session_id FROM events e LEFT JOIN sessions s ON s.session_id = e.session_id WHERE s.trash_id IS NULL AND COALESCE(s.shown_until, 0) < ?2
             GROUP BY e.session_id HAVING MAX(MAX(e.ts), COALESCE(s.touched, 0)) <= ?1",
        )?;
        let due: Vec<String> = q.query_map([now - INACTIVE, layout::PINNED], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        for s in &due {
            store.exec("INSERT INTO trash (key, ts, auto) VALUES ('session:' || ?, ?, 1)", &[s, &now])?;
            store.set_session(s, "trash_id", store.db.last_insert_rowid())?;
        }
        if !due.is_empty() {
            layout::settle_focus(store)?;
        }
        Ok(due.len())
    })
}

/// Brings back a session that went to the trash by itself, because it is active again.
pub fn wake(store: &Store, session: &str, now: i64) -> Result<()> {
    let mut q = store.db.prepare_cached("SELECT 1 FROM sessions s JOIN trash t ON t.id = s.trash_id WHERE s.session_id = ? AND t.auto")?;
    if q.exists([session])? {
        take_out(store, session, now)?;
    }
    Ok(())
}

fn sessions_of(store: &Store, entry: i64) -> Result<Vec<String>> {
    let mut q = store.db.prepare_cached(
        "SELECT session_id FROM sessions s WHERE trash_id = ? ORDER BY (SELECT MAX(ts) FROM events e WHERE e.session_id = s.session_id) DESC",
    )?;
    Ok(q.query_map([entry], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?)
}

/// Newest first.
pub fn list(store: &Store) -> Result<Vec<Entry>> {
    let mut q = store.db.prepare_cached("SELECT id, key, ts, auto FROM trash ORDER BY ts DESC, id DESC")?;
    let rows: Vec<(i64, String, i64, bool)> = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect::<rusqlite::Result<_>>()?;
    rows.into_iter()
        .map(|(id, key, deleted, auto)| {
            let item = |session_id: String| -> Result<Item> {
                let goal = views::goal(store, &session_id)?.map(|g| g.summary).unwrap_or_default();
                Ok(Item { name: views::user_state(store, &session_id)?.name, goal, cwd: views::start_dir(store, &session_id)?, session_id })
            };
            let sessions = sessions_of(store, id)?.into_iter().map(item).collect::<Result<_>>()?;
            Ok(Entry { id, key, deleted, auto, until: deleted + KEEP, sessions })
        })
        .collect()
}

/// Puts everything back where it was. What was recent when it was deleted counts as recent again, and so does
/// the latest session, so there is always something to see on the map.
pub fn restore(store: &Store, id: i64, now: i64) -> Result<bool> {
    store.atomic(|| {
        let deleted: Option<i64> = store.db.query_row("SELECT ts FROM trash WHERE id = ?", [id], |r| r.get(0)).optional()?;
        let Some(deleted) = deleted else { return Ok(false) };
        store.exec("UPDATE projects SET kept = 1 WHERE 'project:' || id = (SELECT key FROM trash WHERE id = ? AND kept)", &[&id])?;
        for (i, s) in sessions_of(store, id)?.iter().enumerate() {
            let seen: Option<i64> = store.db.query_row("SELECT MAX(ts) FROM events WHERE session_id = ?", [s], |r| r.get(0))?;
            let recent = seen.is_some_and(|t| t > deleted - DAY) && !views::ended(store, s)?;
            take_out(store, s, now)?;
            choices::choose(store, s, What::Trash, false, now)?;
            if recent || i == 0 {
                show_until(store, s, now + DAY)?;
            }
        }
        store.exec("DELETE FROM trash WHERE id = ?", &[&id])?;
        Ok(true)
    })
}

/// Takes one session out, leaving anything deleted with it. True if it was there.
pub fn take_out(store: &Store, session: &str, now: i64) -> Result<bool> {
    let was = store.exec("UPDATE sessions SET trash_id = NULL, touched = ?2 WHERE session_id = ?1 AND trash_id IS NOT NULL", &[&session, &now])? > 0;
    if was {
        store.exec("DELETE FROM trash WHERE NOT kept AND id NOT IN (SELECT trash_id FROM sessions WHERE trash_id IS NOT NULL)", &[])?;
    }
    Ok(was)
}

/// Takes one session out because I restored it, and shows it for a day. False if it was not there.
pub fn restore_one(store: &Store, session: &str, now: i64) -> Result<bool> {
    store.atomic(|| {
        let was = take_out(store, session, now)?;
        if was {
            show_until(store, session, now + DAY)?;
            choices::choose(store, session, What::Trash, false, now)?;
        }
        Ok(was)
    })
}

/// When I deleted it, unless it went there by itself.
pub fn deleted_at(store: &Store, session: &str) -> Result<Option<i64>> {
    let mut q = store.db.prepare_cached("SELECT t.ts FROM sessions s JOIN trash t ON t.id = s.trash_id WHERE s.session_id = ? AND NOT t.auto")?;
    Ok(q.query_row([session], |r| r.get(0)).optional()?)
}

/// Keeps a session on the map until then, however old it is.
pub fn show_until(store: &Store, session: &str, until: i64) -> Result<()> {
    store.exec("UPDATE sessions SET hidden_at = NULL, shown_until = MAX(COALESCE(shown_until, 0), ?2) WHERE session_id = ?1", &[&session, &until])?;
    Ok(())
}

/// Erases what has been in the trash for 30 days, and Archive copies taken out that long ago. Returns how many entries went.
pub fn purge(store: &Store, now: i64) -> Result<usize> {
    let before = now - KEEP;
    store.exec("UPDATE archive SET title = '', body = '[]', removed = NULL WHERE removed <= ?", &[&before])?;
    let mut q = store.db.prepare_cached("SELECT id, key FROM trash WHERE ts <= ?")?;
    let due: Vec<(i64, String)> = q.query_map([before], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
    // One that fails must not keep the others from being erased.
    let failed = due.iter().filter_map(|(id, key)| store.atomic(|| erase(store, *id, key)).err()).last();
    crate::changes::purge(store, now)?;
    store.empty_log()?;
    failed.map_or(Ok(due.len()), Err)
}

fn erase(store: &Store, id: i64, key: &str) -> Result<()> {
    const THESE: &str = "(SELECT session_id FROM sessions WHERE trash_id = ?)";
    let events = format!("(SELECT id FROM events WHERE session_id IN {THESE})");
    // No later event may get the id of one that is erased here.
    store.exec(
        "INSERT INTO settings SELECT 'last_event', MAX(id) FROM events HAVING MAX(id) IS NOT NULL
         ON CONFLICT(key) DO UPDATE SET value = MAX(CAST(value AS INTEGER), CAST(excluded.value AS INTEGER))",
        &[],
    )?;
    for sql in [
        format!("DELETE FROM stated WHERE tool_call_id IN (SELECT tool_call_id FROM events WHERE session_id IN {THESE})"),
        format!("DELETE FROM cleared WHERE event_id IN {events}"),
        format!("DELETE FROM rechecked WHERE event_id IN {events}"),
        format!("DELETE FROM texts WHERE session_id IN {THESE}"),
        format!("DELETE FROM opens WHERE session_id IN {THESE}"),
        format!("DELETE FROM events WHERE session_id IN {THESE}"),
        // Some payloads, such as streamed text, have no event.
        format!("DELETE FROM raw WHERE json_extract(body, '$.session_id') IN {THESE} AND NOT EXISTS (SELECT 1 FROM events e WHERE e.raw_ref = raw.id)"),
        format!("DELETE FROM choices WHERE session_id IN {THESE}"),
        format!("DELETE FROM spawns WHERE parent IN {THESE}"),
        "DELETE FROM feed WHERE ?1 AND kind IN ('event', 'risk', 'review') AND row NOT IN (SELECT id FROM events)".into(),
        "DELETE FROM feed WHERE ?1 AND kind = 'choice' AND row NOT IN (SELECT id FROM choices)".into(),
        "DELETE FROM feed WHERE ?1 AND kind = 'spawn' AND row NOT IN (SELECT id FROM spawns)".into(),
        "DELETE FROM sessions WHERE trash_id = ?".into(),
        "DELETE FROM trash WHERE id = ?".into(),
    ] {
        store.exec(&sql, &[&id])?;
    }
    layout::tidy(store, None)?;
    // A deleted project loses its name, description and folders too, unless something new has started in it.
    if let Some(Key::Project(p)) = Key::parse(key) {
        const UNUSED: &str = "NOT EXISTS (SELECT 1 FROM session_groups WHERE project = ?1) AND NOT EXISTS (SELECT 1 FROM sessions WHERE project = ?1)";
        store.exec(&format!("DELETE FROM folders WHERE project = ?1 AND {UNUSED}"), &[&p])?;
        store.exec(&format!("DELETE FROM projects WHERE id = ?1 AND {UNUSED}"), &[&p])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::{Show, names, rename, shift};
    use crate::views::tests::waiting;
    use serde_json::json;

    /// Sessions a and b in folder /one (project 1), c in /two (project 2).
    fn three() -> Store {
        let mut s = Store::memory();
        for (i, (id, dir)) in [("a", "/one"), ("b", "/one"), ("c", "/two")].iter().enumerate() {
            waiting(&mut s, id, dir, "make", 1000 * (i as i64 + 1));
        }
        s
    }
    fn map(s: &Store, now: i64) -> Vec<String> {
        views::overview(s, now, false, None).unwrap().into_iter().map(|n| n.session_id).collect()
    }
    fn count(s: &Store, table: &str) -> i64 {
        s.db.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0)).unwrap()
    }

    #[test]
    fn deleting_hides_and_restoring_puts_back() {
        let s = three();
        shift(&s, &Key::parse("session:b").unwrap(), "session:a").unwrap();
        s.set("focus", "group:1").unwrap();
        let one = put(&s, "session:b", 5000).unwrap();
        assert_eq!(map(&s, 5000), ["a", "c"]);
        assert_eq!(s.setting("focus").unwrap().as_deref(), Some("group:1"), "one session is still in it");
        let all = put(&s, "project:1", 6000).unwrap();
        assert_eq!(map(&s, 6000), ["c"]);
        assert_eq!(s.setting("focus").unwrap().as_deref(), Some(""), "nothing is left to focus on");
        assert_eq!(views::inbox(&s, 6000).unwrap().items.len(), 1);
        let l = list(&s).unwrap();
        assert_eq!((l[0].key.as_str(), l[0].sessions.len(), l[1].key.as_str()), ("project:1", 1, "session:b"), "b was deleted on its own");
        assert!(put(&s, "project:1", 7000).is_err() && put(&s, "session:gone", 7000).is_err());

        assert!(restore(&s, all, 8000).unwrap() && !restore(&s, all, 8000).unwrap());
        assert_eq!(map(&s, 8000), ["a", "c"]);
        restore(&s, one, 8000).unwrap();
        let b = layout::Layout::load(&s).unwrap().place("b");
        assert_eq!((b.project, b.group, count(&s, "trash")), (Some(1), Some(1), 0), "back in its group");
    }

    #[test]
    fn restoring_shows_what_was_there_and_always_something() {
        let s = three();
        for x in ["a", "b", "c"] {
            // Answered, so only their age decides whether they are drawn.
            for e in s.open_requests(Some(x)).unwrap() {
                s.exec("INSERT INTO cleared VALUES (?, 1)", &[&e.id]).unwrap();
            }
        }
        let late = 5 * DAY;
        assert!(map(&s, late).is_empty(), "too old to be drawn");
        let id = put(&s, "project:1", late).unwrap();
        restore(&s, id, late).unwrap();
        assert_eq!(map(&s, late), ["b"], "the latest one shows, the other stays among the older ones");
        assert!(map(&s, late + DAY + 1).is_empty(), "for a day, like anything recent");
    }

    #[test]
    fn a_session_can_be_pinned_or_hidden() {
        let mut s = three();
        let on_map = |s: &Store, now| (map(s, now).contains(&"a".to_owned()), views::card(s, "a", now).unwrap().unwrap().show);
        assert_eq!(on_map(&s, 5000), (true, Show::Default));
        layout::show(&s, "a", Show::Hide, 5000).unwrap();
        assert_eq!(on_map(&s, 5000), (false, Show::Hide), "though it is recent and waiting");
        assert_eq!(views::overview(&s, 5000, true, None).unwrap().len(), 3);
        assert_eq!(views::inbox(&s, 5000).unwrap().items.len(), 3, "what it waits for stays in the queue");
        // Looking at it draws it until the user looks at something else, and changes nothing.
        let looking = |id| views::overview(&s, 5000, false, Some(id)).unwrap().into_iter().map(|n| (n.session_id, n.visiting)).collect::<Vec<_>>();
        assert_eq!(looking("a"), [("a".into(), true), ("b".into(), false), ("c".into(), false)]);
        assert_eq!((looking("b").len(), on_map(&s, 5000)), (2, (false, Show::Hide)));
        waiting(&mut s, "a", "/one", "make", 6000);
        assert_eq!(on_map(&s, 6000), (true, Show::Default), "something new happened");
        // Restoring it shows it, even if it was hidden before.
        layout::show(&s, "a", Show::Hide, 7000).unwrap();
        let id = put(&s, "session:a", 7000).unwrap();
        assert_eq!(views::overview(&s, 7000, false, Some("a")).unwrap().len(), 2, "what is in the trash is not drawn");
        assert!(!layout::show(&s, "a", Show::Pin, 7000).unwrap() && !layout::show(&s, "gone", Show::Pin, 7000).unwrap());
        restore(&s, id, 8000).unwrap();
        assert!(on_map(&s, 8000).0);

        // Answered and old, so only the pin keeps it.
        s.exec("INSERT INTO cleared SELECT id, 1 FROM events", &[]).unwrap();
        let late = 40 * DAY;
        layout::show(&s, "a", Show::Pin, 9000).unwrap();
        assert_eq!((put_inactive(&s, late).unwrap(), on_map(&s, late)), (2, (true, Show::Pin)));
        // Without it, the two weeks start then, not when it was last active.
        layout::show(&s, "a", Show::Default, late).unwrap();
        assert_eq!((on_map(&s, late), put_inactive(&s, late + INACTIVE - 1).unwrap(), put_inactive(&s, late + INACTIVE).unwrap()), ((false, Show::Default), 0, 1));
    }

    #[test]
    fn a_new_prompt_brings_it_back_and_critical_requests_always_show() {
        let mut s = three();
        put(&s, "project:1", 5000).unwrap();
        waiting(&mut s, "a", "/one", "make", 9000);
        assert_eq!(map(&s, 9100), ["a", "c"]);
        assert_eq!(list(&s).unwrap()[0].sessions.len(), 1, "the other one stays");

        waiting(&mut s, "d", "/three", "rm -rf ../other", 10_000);
        put(&s, "session:d", 10_100).unwrap();
        assert_eq!(map(&s, 10_200), ["a", "c"]);
        assert_eq!(views::inbox(&s, 10_200).unwrap().items[0].event["session_id"], "d");
    }

    #[test]
    fn two_weeks_without_activity_move_a_session_here_until_it_is_active_again() {
        let mut s = three(); // the last events of a, b and c are at 1003, 2003 and 3003
        s.set("focus", "session:a").unwrap();
        assert_eq!(put_inactive(&s, 1002 + INACTIVE).unwrap(), 0);
        assert_eq!((put_inactive(&s, 2003 + INACTIVE).unwrap(), put_inactive(&s, 2003 + INACTIVE).unwrap()), (2, 0));
        assert_eq!((map(&s, 2003 + INACTIVE), s.setting("focus").unwrap().as_deref()), (vec!["c".to_owned()], Some("")));
        let l = list(&s).unwrap();
        assert!(l.len() == 2 && l.iter().all(|e| e.auto && e.sessions.len() == 1), "each can be restored on its own");

        // Restoring one starts its two weeks again.
        let id = l.iter().find(|e| e.key == "session:a").unwrap().id;
        let back = 3 * DAY + INACTIVE;
        restore(&s, id, back).unwrap();
        assert_eq!(put_inactive(&s, back + INACTIVE - 1).unwrap(), 1, "only c");
        assert_eq!(put_inactive(&s, back + INACTIVE).unwrap(), 1);

        // Anything but closing it brings it back, unlike a session the user deleted.
        let hook = |s: &mut Store, id: &str, event: &str| {
            let mut ingest = crate::ingest::Ingest::new(crate::risk::Rules::parse(crate::risk::DEFAULT_RULES).unwrap(), "/home/user".into());
            ingest.payload(s, "claude-code", 20 * DAY, json!({"hook_event_name": event, "session_id": id, "cwd": "/one", "last_assistant_message": "Done"})).unwrap();
        };
        let trashed = |s: &Store| layout::Layout::load(s).unwrap().trashed("b");
        hook(&mut s, "b", "SessionEnd");
        assert!(trashed(&s));
        hook(&mut s, "b", "Stop");
        assert!(!trashed(&s));
        put(&s, "session:b", 20 * DAY).unwrap();
        hook(&mut s, "b", "Stop");
        assert!(trashed(&s));
    }

    #[test]
    fn erased_data_is_not_left_in_the_files() {
        let dir = std::env::temp_dir().join(format!("sb-erase-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut s = Store::open(&dir.join("t.db"), "x".into()).unwrap();
        // One short and one long enough to need pages of its own.
        waiting(&mut s, "a", "/one", "echo zebra-crossing", 1000);
        waiting(&mut s, "b", "/one", &format!("echo {}", "zebra-crossing ".repeat(2000)), 1000);
        waiting(&mut s, "c", "/one", "echo giraffe", 1000);
        let found = |word: &str| {
            let files = std::fs::read_dir(&dir).unwrap().map(|f| std::fs::read(f.unwrap().path()).unwrap());
            files.map(|bytes| bytes.windows(word.len()).filter(|w| *w == word.as_bytes()).count()).sum::<usize>()
        };
        assert!(found("zebra-crossing") > 2000);
        put(&s, "session:a", 2000).unwrap();
        put(&s, "session:b", 2000).unwrap();
        purge(&s, 2000 + KEEP).unwrap();
        let left = (found("zebra-crossing"), found("giraffe") > 0);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(left, (0, true));
    }

    #[test]
    fn an_empty_project_can_be_deleted_and_restored() {
        let s = three();
        let key = layout::make_project(&s, "Research").unwrap();
        let kept = |s: &Store| names(s).unwrap()["projects"].as_array().unwrap().iter().find(|p| p["key"] == key.as_str()).map(|p| p["kept"] == json!(true));
        let id = put(&s, &key, 5000).unwrap();
        assert!(put(&s, &key, 5000).is_err());
        shift(&s, &Key::parse("session:a").unwrap(), "new").unwrap(); // tidies up, which must leave the trash alone
        assert_eq!(kept(&s), Some(false));
        restore(&s, id, 6000).unwrap();
        assert_eq!((kept(&s), count(&s, "trash")), (Some(true), 0));

        // With a session in it that comes back on its own, the project itself is still in the trash.
        shift(&s, &Key::parse("session:b").unwrap(), &key).unwrap();
        let id = put(&s, &key, 7000).unwrap();
        take_out(&s, "b", 7000).unwrap();
        assert_eq!((list(&s).unwrap()[0].sessions.len(), kept(&s)), (0, Some(false)));
        shift(&s, &Key::parse("session:b").unwrap(), "project:2").unwrap();
        purge(&s, 7000 + KEEP).unwrap();
        assert_eq!((kept(&s), restore(&s, id, 8000).unwrap()), (None, false));
    }

    #[test]
    fn erased_after_thirty_days_and_nothing_else() {
        let mut s = three();
        rename(&s, &Key::Project(1), "Shop").unwrap();
        shift(&s, &Key::parse("session:b").unwrap(), "session:a").unwrap();
        put(&s, "project:1", 5000).unwrap();
        assert_eq!(purge(&s, 5000 + KEEP - 1).unwrap(), 0);
        let (events, raw) = (count(&s, "events"), count(&s, "raw"));
        assert_eq!(purge(&s, 5000 + KEEP).unwrap(), 1);
        assert_eq!((count(&s, "events"), count(&s, "raw")), (events / 3, raw / 3));
        assert_eq!((s.session("a").unwrap().len(), s.session("c").unwrap().len() as i64), (0, events / 3));
        assert_eq!((count(&s, "session_groups"), count(&s, "trash")), (0, 0));
        assert_eq!(names(&s).unwrap()["projects"].as_array().unwrap().len(), 1);
        waiting(&mut s, "e", "/one", "make", 9000);
        assert!(names(&s).unwrap()["projects"].as_array().unwrap().iter().all(|p| p["renamed"] == json!(false)), "the folder starts afresh");

        put(&s, "project:2", 9000).unwrap();
        waiting(&mut s, "f", "/two", "make", 9500);
        rename(&s, &Key::Project(2), "Kept").unwrap();
        purge(&s, 9000 + KEEP).unwrap();
        assert_eq!(names(&s).unwrap()["projects"][0]["name"], "Kept", "a session started there since then");
    }
}
