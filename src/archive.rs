//! Saved conversations and notes. Each is a readable copy that outlives the harness's own transcript.
use crate::adapter::{self, Message};
use crate::layout::{self, Layout};
use crate::store::Store;
use crate::choices::{self, What};
use crate::{redact, views};
use anyhow::Result;
use rusqlite::{OptionalExtension, Row, params};
use serde::Serialize;
use serde_json::{Value, json};

const MAX_TITLE: usize = 120;

#[derive(Debug, Serialize)]
pub struct Entry {
    pub id: i64,
    /// None for something the user added by hand.
    pub session_id: Option<String>,
    /// The project's number, if the session is still known.
    pub project: Option<i64>,
    pub title: String,
    pub saved: i64,
    pub updated: i64,
    /// Messages from the user and the agent.
    pub messages: i64,
}

const COLUMNS: &str = "id, session_id, project, title, saved, updated,
    (SELECT COUNT(*) FROM json_each(body) WHERE json_extract(value, '$.role') IN ('user', 'agent'))";

fn entry(r: &Row, layout: &Layout) -> rusqlite::Result<Entry> {
    let session_id: Option<String> = r.get(1)?;
    let project = session_id.as_ref().and_then(|s| layout.place(s).project);
    Ok(Entry { id: r.get(0)?, session_id, project, title: r.get(3)?, saved: r.get(4)?, updated: r.get(5)?, messages: r.get(6)? })
}

/// The first line, or as much of it as fits: whole sentences if possible, otherwise whole words.
fn title(text: &str) -> String {
    let text = redact::text(text.trim());
    let line = text.lines().next().unwrap_or_default().trim();
    if line.is_empty() {
        return "Untitled".into();
    }
    let Some((end, _)) = line.char_indices().nth(MAX_TITLE) else { return line.to_owned() };
    let start = &line[..end];
    match (start.rfind(". "), start.rfind(' ')) {
        (Some(i), _) => start[..=i].to_owned(),
        (None, i) => format!("{}…", &start[..i.unwrap_or(end)]),
    }
}

/// Where a conversation comes from.
#[derive(Debug, Default)]
pub struct Source<'a> {
    pub session: &'a str,
    pub project: Option<&'a str>,
    pub harness: Option<&'a str>,
    /// The folder it was started in.
    pub cwd: Option<String>,
    /// The harness's own copy.
    pub transcript: Option<&'a str>,
}

/// Saves a conversation, or updates the copy saved earlier. A title the user changed is kept.
/// An automatic save skips a conversation the user deleted; saving it by hand brings it back.
pub fn save(store: &Store, from: &Source, messages: &[Message], auto: bool, now: i64) -> Result<Option<i64>> {
    let clean: Vec<Message> = messages.iter().map(|m| Message { text: redact::text(&m.text), ..m.clone() }).collect();
    let first = clean.iter().find(|m| m.role == "user").map(|m| title(&m.text)).unwrap_or_else(|| title(""));
    let first = views::user_state(store, from.session)?.name.unwrap_or(first);
    store.exec(
        "INSERT INTO archive (session_id, project, title, body, saved, updated, harness, cwd, transcript) VALUES (?1, ?2, ?3, ?4, ?5, ?5, ?7, ?8, ?9)
         ON CONFLICT(session_id) DO UPDATE SET
           title = CASE WHEN deleted AND removed IS NULL THEN ?3 ELSE title END,
           saved = CASE WHEN deleted AND removed IS NULL THEN ?5 ELSE saved END,
           project = ?2, body = ?4, updated = ?5, deleted = 0, removed = NULL, harness = ?7, cwd = ?8, transcript = ?9
         WHERE NOT (deleted AND ?6)",
        &[&from.session, &from.project, &first, &serde_json::to_string(&clean)?, &now, &auto, &from.harness, &from.cwd, &from.transcript],
    )?;
    of_session(store, from.session)
}

/// Messages on their way from another machine, and back.
pub fn to_send(messages: &[Message]) -> Value {
    json!(messages)
}
pub fn received(sent: &Value) -> Vec<Message> {
    const ROLES: [&str; 5] = ["user", "agent", "tool", "summary", "note"];
    let text = |v: &Value| v.as_str().map(str::to_owned);
    let one = |m: &Value| Some(Message { role: ROLES.into_iter().find(|r| m["role"] == **r)?, text: text(&m["text"])?, at: text(&m["at"]) });
    sent.as_array().into_iter().flatten().filter_map(one).collect()
}

pub fn of_session(store: &Store, session: &str) -> Result<Option<i64>> {
    Ok(store.db.prepare_cached("SELECT id FROM archive WHERE session_id = ? AND NOT deleted")?.query_row([session], |r| r.get(0)).optional()?)
}

pub fn add_note(store: &Store, name: &str, text: &str, now: i64) -> Result<i64> {
    let body = vec![Message { role: "note", text: redact::text(text.trim()), at: None }];
    let name = title(if name.trim().is_empty() { text } else { name });
    store.exec("INSERT INTO archive (title, body, saved, updated) VALUES (?1, ?2, ?3, ?3)", &[&name, &serde_json::to_string(&body)?, &now])?;
    Ok(store.db.last_insert_rowid())
}

/// Newest first, optionally only those containing `q`.
pub fn list(store: &Store, q: &str) -> Result<Vec<Entry>> {
    // Bodies are JSON, so the text is looked up the way JSON writes it.
    let quoted = serde_json::to_string(&q.trim().to_lowercase())?;
    let sql = format!(
        "SELECT {COLUMNS} FROM archive WHERE NOT deleted AND (instr(lower(title), ?1) OR instr(lower(body), ?2)) ORDER BY updated DESC, id DESC"
    );
    let layout = Layout::load(store)?;
    let mut s = store.db.prepare_cached(&sql)?;
    let rows = s.query_map(params![q.trim().to_lowercase(), &quoted[1..quoted.len() - 1]], |r| entry(r, &layout))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub fn get(store: &Store, id: i64) -> Result<Option<Value>> {
    let sql = format!("SELECT {COLUMNS}, body, harness, cwd, transcript FROM archive WHERE id = ? AND NOT deleted");
    let layout = Layout::load(store)?;
    type Text = Option<String>;
    let row = store.db.query_row(&sql, [id], |r| Ok((entry(r, &layout)?, r.get::<_, String>(7)?, r.get::<_, Text>(8)?, r.get::<_, Text>(9)?, r.get::<_, Text>(10)?))).optional()?;
    let Some((e, body, harness, cwd, transcript)) = row else { return Ok(None) };
    let mut v = serde_json::to_value(&e)?;
    v["body"] = serde_json::from_str(&body)?;
    if let Some(s) = &e.session_id {
        v["cwd"] = json!(cwd);
        // The harness deletes old sessions, and then there is nothing left to resume.
        let left = transcript.is_some_and(|t| std::path::Path::new(&t).is_file());
        v["resume"] = json!(left.then(|| resume(harness.as_deref()?, s, cwd.as_deref()?)).flatten());
    }
    Ok(Some(v))
}

/// The shell command that continues a session.
fn resume(harness: &str, session: &str, cwd: &str) -> Option<String> {
    let plain = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    let all = adapter::all();
    let h = all.iter().find(|h| h.id() == harness).filter(|_| session.chars().all(plain))?;
    Some(format!("cd '{}' && {}", cwd.replace('\'', r"'\''"), h.resume(session)))
}

/// Whether the session itself was deleted: "trash" while it can be restored, then "erased".
pub fn deleted(store: &Store, session: &str) -> Result<Option<&'static str>> {
    Ok(if !layout::known(store, session)? {
        Some("erased")
    } else {
        Layout::load(store)?.trashed(session).then_some("trash")
    })
}

pub fn rename(store: &Store, id: i64, name: &str) -> Result<bool> {
    Ok(store.exec("UPDATE archive SET title = ? WHERE id = ? AND NOT deleted", &[&title(name), &id])? > 0)
}

/// Takes a session out because I asked for it (`take_off`). False if it was not there.
pub fn remove(store: &Store, session: &str, now: i64) -> Result<bool> {
    store.atomic(|| {
        let was = take_off(store, session, now)?;
        if was {
            choices::choose(store, session, What::Archive, false, now)?;
        }
        Ok(was)
    })
}

/// Takes a session out, keeping its contents for 30 days in case that was a mistake. False if it was not there.
pub fn take_off(store: &Store, session: &str, now: i64) -> Result<bool> {
    Ok(store.exec("UPDATE archive SET deleted = 1, removed = ? WHERE session_id = ? AND NOT deleted", &[&now, &session])? > 0)
}

/// Puts back what `remove` took out, for when the harness no longer has the conversation.
pub fn put_back(store: &Store, session: &str) -> Result<Option<i64>> {
    store.exec("UPDATE archive SET deleted = 0, removed = NULL WHERE session_id = ? AND removed IS NOT NULL", &[&session])?;
    of_session(store, session)
}

/// Removes the contents for good. The empty row stays, so automatic saving does not bring the conversation back.
pub fn delete(store: &Store, id: i64, now: i64) -> Result<bool> {
    store.atomic(|| {
        let session: Option<String> = store.db.query_row("SELECT session_id FROM archive WHERE id = ? AND NOT deleted", [id], |r| r.get(0)).optional()?.flatten();
        if let Some(s) = session {
            choices::choose(store, &s, What::Archive, false, now)?;
        }
        Ok(store.exec("UPDATE archive SET title = '', body = '[]', deleted = 1 WHERE id = ? AND NOT deleted", &[&id])? > 0)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::trash;

    fn save(s: &Store, session: &str, project: Option<&str>, m: &[Message], auto: bool, now: i64) -> Result<Option<i64>> {
        super::save(s, &Source { session, project, harness: Some("claude-code"), cwd: project.map(str::to_owned), transcript: None }, m, auto, now)
    }
    fn said(role: &'static str, text: &str) -> Message {
        Message { role, text: text.into(), at: None }
    }

    #[test]
    fn saves_updates_and_finds() {
        let s = Store::memory();
        let secret = format!("{}{}", "ghp_", "abcdefghijklmnopqrstuvwxyz0123456789");
        let id = save(&s, "a", Some("/p"), &[said("user", "Fix the \"login\" page"), said("tool", "Read a.rs"), said("agent", &secret)], false, 1).unwrap().unwrap();
        assert!(!get(&s, id).unwrap().unwrap().to_string().contains(&secret), "secrets are removed");
        assert!(rename(&s, id, "Login work").unwrap());
        assert_eq!(save(&s, "a", Some("/p"), &[said("user", "Fix the \"login\" page"), said("agent", "Done")], true, 2).unwrap(), Some(id), "one entry per conversation");
        let e = &list(&s, "the \"LOGIN\"").unwrap()[0];
        assert_eq!((e.title.as_str(), e.messages, e.saved, e.updated), ("Login work", 2, 1, 2));
        add_note(&s, "", "Deploy steps\n1. build", 3).unwrap();
        assert_eq!(list(&s, "").unwrap().iter().map(|e| e.title.as_str()).collect::<Vec<_>>(), ["Deploy steps", "Login work"]);
        assert!(list(&s, "100%").unwrap().is_empty());
    }

    #[test]
    fn titles_end_cleanly() {
        assert_eq!(title(" One line\nmore"), "One line");
        assert_eq!(title(&format!("Fix the login. Then {}", "words ".repeat(40))), "Fix the login.");
        assert!(title(&"é words ".repeat(40)).ends_with("words…"));
        assert_eq!(title(&"é".repeat(200)).chars().count(), MAX_TITLE + 1);
    }

    #[test]
    fn taken_out_can_come_back() {
        let s = Store::memory();
        let m = [said("user", "Fix it")];
        let id = save(&s, "a", None, &m, false, 1).unwrap().unwrap();
        rename(&s, id, "Mine").unwrap();
        assert!(remove(&s, "a", 2).unwrap() && !remove(&s, "a", 2).unwrap());
        assert_eq!((list(&s, "").unwrap().len(), save(&s, "a", None, &m, true, 3).unwrap()), (0, None), "saving everything does not undo it");
        assert_eq!(put_back(&s, "a").unwrap(), Some(id), "without the harness's copy");
        remove(&s, "a", 4).unwrap();
        save(&s, "a", None, &m, false, 5).unwrap();
        assert_eq!(list(&s, "").unwrap()[0].title, "Mine");
        remove(&s, "a", 6).unwrap();
        trash::purge(&s, 6 + trash::KEEP).unwrap();
        assert_eq!(put_back(&s, "a").unwrap(), None);
        assert_eq!(s.db.query_row("SELECT title || body FROM archive", [], |r| r.get::<_, String>(0)).unwrap(), "[]", "gone after 30 days");
    }

    #[test]
    fn the_copy_outlives_the_session() {
        let mut s = Store::memory();
        views::tests::waiting(&mut s, "a", "/one", "make", 1000);
        save(&s, "a", Some("/one"), &[said("user", "Fix tax")], false, 2000).unwrap().unwrap();
        assert_eq!(deleted(&s, "a").unwrap(), None);
        trash::put(&s, "session:a", 3000).unwrap();
        assert_eq!(deleted(&s, "a").unwrap(), Some("trash"));
        trash::purge(&s, 3000 + trash::KEEP).unwrap();
        assert_eq!(deleted(&s, "a").unwrap(), Some("erased"));
        assert!(s.session("a").unwrap().is_empty() && list(&s, "").unwrap().len() == 1);
    }

    #[test]
    fn resuming_quotes_the_folder() {
        assert_eq!(resume("claude-code", "ab-1", "/it's here").unwrap(), r"cd '/it'\''s here' && claude --resume ab-1");
        assert_eq!((resume("claude-code", "a; rm", "/"), resume("other", "a", "/")), (None, None));
    }

    #[test]
    fn deleted_stays_deleted_until_saved_by_hand() {
        let s = Store::memory();
        let m = [said("user", "private words")];
        let id = save(&s, "a", None, &m, true, 1).unwrap().unwrap();
        assert!(delete(&s, id, 2).unwrap() && !delete(&s, id, 2).unwrap());
        assert_eq!(save(&s, "a", None, &m, true, 2).unwrap(), None);
        assert!(list(&s, "").unwrap().is_empty() && get(&s, id).unwrap().is_none());
        let left: String = s.db.query_row("SELECT title || body FROM archive", [], |r| r.get(0)).unwrap();
        assert_eq!(left, "[]", "the contents are gone");
        assert!(save(&s, "a", None, &m, false, 3).unwrap().is_some());
    }
}
