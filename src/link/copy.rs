//! Copies what happened on another machine into this database. Everything in it is the machine's word, so its ids get the
//! machine's prefix, and it can only ever add to its own sessions.
use super::{Review, Row, prefix, split};
use crate::choices::{self, Choice, What};
use crate::event::{Actor, Event, Kind, Level};
use crate::store::Store;
use crate::{attention, layout, redact, spawns, terminal, trash};
use anyhow::{Context, Result};
use rusqlite::{OptionalExtension, params};
use serde_json::Value;
use std::collections::HashSet;

/// A machine that this one copies from, or did.
#[derive(Debug, Clone, PartialEq)]
pub struct Machine {
    pub id: i64,
    /// How SSH knows it.
    pub ssh: String,
    pub host_id: Option<String>,
    pub feed: Option<String>,
    /// How far its feed was copied.
    pub copied: i64,
    /// I want it connected.
    pub connect: bool,
    /// When it was last heard from.
    pub seen: Option<i64>,
    /// I do not want its sessions on the map.
    pub hidden: bool,
    /// I disconnected it, but may want it back.
    pub paused: bool,
}

pub fn machines(store: &Store) -> Result<Vec<Machine>> {
    let mut q = store.db.prepare_cached("SELECT id, ssh, host_id, feed, copied, connect, seen, hidden, paused FROM machines ORDER BY id")?;
    let row = |r: &rusqlite::Row| Ok(Machine { id: r.get(0)?, ssh: r.get(1)?, host_id: r.get(2)?, feed: r.get(3)?, copied: r.get(4)?, connect: r.get(5)?, seen: r.get(6)?, hidden: r.get(7)?, paused: r.get(8)? });
    Ok(q.query_map([], row)?.collect::<rusqlite::Result<_>>()?)
}

/// Whose sessions are off the map. None stands for this machine.
pub struct Off {
    /// Disconnected or removed, so nothing of them is shown.
    gone: HashSet<Option<i64>>,
    /// Hidden. Their critical approvals still reach the queue.
    hidden: HashSet<Option<i64>>,
}

impl Off {
    pub fn load(store: &Store) -> Result<Off> {
        let all = machines(store)?;
        let hidden = all.iter().filter(|m| m.hidden).map(|m| Some(m.id)).chain(here_hidden(store)?.then_some(None));
        Ok(Off { gone: all.iter().filter(|m| !m.connect).map(|m| Some(m.id)).collect(), hidden: hidden.collect() })
    }
    pub fn gone(&self, session: &str) -> bool {
        self.gone.contains(&split(session).0)
    }
    pub fn hidden(&self, session: &str) -> bool {
        self.hidden.contains(&split(session).0)
    }
}

/// Whether I took this machine's own sessions off the map.
pub fn here_hidden(store: &Store) -> Result<bool> {
    Ok(store.setting("hide_here")?.as_deref() == Some("1"))
}

/// Finds out which machine answered, and returns it with how far it was copied. `ssh` is the name I gave it. It may have
/// been known under another name, or have a new database, which makes it a new machine: numbers from the old one mean
/// nothing there, and nothing may be skipped. `last` is the newest number it has.
pub fn identify(store: &Store, ssh: &str, host: &str, feed: &str, last: i64) -> Result<std::result::Result<Machine, String>> {
    if host == store.host_id {
        return Ok(Err("this is the same machine as this one".into()));
    }
    store.atomic(|| {
        let all = machines(store)?;
        let named = all.iter().rev().find(|m| m.connect && m.ssh == ssh).context("it was removed")?;
        let same = |m: &&Machine| m.host_id.as_deref() == Some(host) && m.feed.as_deref() == Some(feed);
        if let Some(other) = all.iter().find(|m| same(m) && m.connect && m.ssh != ssh) {
            return Ok(Err(format!("this is the same machine as {}", other.ssh)));
        }
        // With fewer entries than were copied, its database is an older one that was put back.
        let known = all.iter().rev().find(|m| same(m) && m.copied <= last);
        let id = match known {
            Some(m) => m.id,
            None if named.host_id.is_none() => named.id,
            None => {
                store.exec("INSERT INTO machines (ssh) VALUES (?)", &[&ssh])?;
                store.db.last_insert_rowid()
            }
        };
        if id != named.id {
            // A name that was never connected leaves nothing behind.
            store.exec("DELETE FROM machines WHERE id = ? AND host_id IS NULL", &[&named.id])?;
            store.exec("UPDATE machines SET connect = 0 WHERE id = ?", &[&named.id])?;
            store.exec("UPDATE machines SET hidden = ?2 WHERE id = ?1", &[&id, &named.hidden])?;
        }
        store.exec("UPDATE machines SET ssh = ?2, host_id = ?3, feed = ?4, connect = 1, paused = 0 WHERE id = ?1", &[&id, &ssh, &host, &feed])?;
        // Stands in for the raw payloads, which stay there. Every event must have one.
        if store.db.query_row("SELECT raw IS NULL FROM machines WHERE id = ?", [id], |r| r.get(0))? {
            let raw = store.add_raw(0, "", "null")?;
            store.exec("UPDATE machines SET raw = ?2 WHERE id = ?1", &[&id, &raw])?;
        }
        machines(store)?.into_iter().find(|m| m.id == id).map(Ok).context("just written")
    })
}

/// What the caller has to do about copied rows.
#[derive(Debug, Default, PartialEq)]
pub struct Copied {
    /// New critical requests.
    pub critical: Vec<i64>,
    /// I saved a session to the Archive there.
    pub saved: bool,
}

/// Copies rows, and how far they go, in one step. So after a crash or a lost connection, each is copied exactly once.
pub fn rows(store: &Store, machine: &Machine, rows: Vec<Value>, upto: i64, now: i64) -> Result<Copied> {
    store.atomic(|| {
        let raw: i64 = store.db.query_row("SELECT raw FROM machines WHERE id = ?", [machine.id], |r| r.get(0))?;
        let to = Copy { store, machine, prefix: prefix(machine.id), raw, now };
        let (mut out, mut join) = (Copied::default(), false);
        for row in rows {
            let row = serde_json::from_value(row).context("it sent something unknown")?;
            join |= matches!(row, Row::Session { .. } | Row::Spawn(_));
            out.saved |= matches!(row, Row::Choice(Choice { what: What::Archive, yes: true, .. }));
            out.critical.extend(to.row(row)?);
        }
        if join {
            spawns::join(store, now)?;
        }
        store.exec("UPDATE machines SET copied = MAX(copied, ?2), seen = ?3 WHERE id = ?1", &[&machine.id, &upto, &now])?;
        Ok(out)
    })
}

/// What I did with its sessions, with the ids they have there.
pub(super) fn choices(store: &Store, machine: i64) -> Result<Vec<Choice>> {
    let all = choices::between(store, &prefix(machine), &format!("m{machine}/"))?;
    Ok(all.into_iter().map(|c| Choice { session: split(&c.session).1.into(), ..c }).collect())
}

/// Its sessions that I saved to the Archive there, and that are not in the one here yet.
pub(super) fn to_save(store: &Store, machine: i64) -> Result<Vec<String>> {
    let mut out = vec![];
    for c in choices(store, machine)?.into_iter().filter(|c| c.what == What::Archive && c.yes) {
        if crate::archive::of_session(store, &format!("{}{}", prefix(machine), c.session))?.is_none() {
            out.push(c.session);
        }
    }
    Ok(out)
}

/// The requests here that were copied from these.
pub(super) fn locals(store: &Store, machine: i64, ids: &[i64]) -> Result<Vec<i64>> {
    ids.iter().filter_map(|id| local(store, &format!("{}{id}", prefix(machine))).transpose()).collect()
}

/// The event here that was copied from one there.
fn local(store: &Store, origin: &str) -> Result<Option<i64>> {
    Ok(store.db.prepare_cached("SELECT id FROM events WHERE origin = ?")?.query_row([origin], |r| r.get(0)).optional()?)
}

/// The last finished work of each of its sessions that I marked reviewed. Not the requests I dismissed: there, that would
/// also unlock the agent's terminal while the prompt may still be open, and a key could then approve it.
pub(super) fn reviewed(store: &Store, machine: i64) -> Result<Vec<Review>> {
    let mut q = store.db.prepare_cached(
        "SELECT e.session_id, e.origin, c.ts, MAX(e.id) FROM cleared c JOIN events e ON e.id = c.event_id
         WHERE e.origin >= ? AND e.origin < ? AND e.kind = 'turn_end' GROUP BY e.session_id",
    )?;
    let found = q.query_map([prefix(machine), format!("m{machine}/")], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get(2)?)))?;
    found.map(|r| r.map_err(Into::into).and_then(|(session, event, ts)| Ok(Review { session: split(&session).1.into(), event: split(&event).1.parse()?, ts }))).collect()
}

struct Copy<'a> {
    store: &'a Store,
    machine: &'a Machine,
    prefix: String,
    raw: i64,
    now: i64,
}

impl Copy<'_> {
    fn own(&self, id: &str) -> String {
        format!("{}{id}", self.prefix)
    }

    /// Returns the event if it is a request that is now critical.
    fn row(&self, row: Row) -> Result<Option<i64>> {
        let store = self.store;
        match row {
            Row::Event(e) => return self.event(*e),
            Row::Text { session, message, agent, turn, ts, body } => {
                store.exec(
                    "INSERT INTO texts VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) ON CONFLICT(session_id, message_id) DO UPDATE SET body = ?6",
                    &[&self.own(&session), &message, &agent, &turn, &ts.min(self.now), &redact::text(&body), &self.raw],
                )?;
            }
            Row::Stated { call, body } => {
                store.exec("INSERT INTO stated VALUES (?1, ?2) ON CONFLICT(tool_call_id) DO UPDATE SET body = ?2", &[&self.own(&call), &redact::text(&body)])?;
            }
            Row::Session { session, used, window, reviewed, pane } => {
                let pane = terminal::from_message(pane).map(|p| serde_json::to_string(&p)).transpose()?;
                store.set_session(&self.own(&session), "pane_there", pane)?;
                store.set_session(&self.own(&session), "context_used", used)?;
                store.set_session(&self.own(&session), "context_window", window)?;
                if let Some(ts) = reviewed {
                    store.set_session(&self.own(&session), "reviewed", ts.min(self.now))?;
                }
            }
            Row::Reviewed { event, ts } => {
                let e = local(store, &self.own(&event.to_string()))?.map(|id| store.event(id)).transpose()?.flatten();
                if let Some(e) = e.filter(|e| e.kind == Kind::TurnEnd) {
                    store.exec("INSERT OR IGNORE INTO cleared VALUES (?, ?)", &[&e.id, &ts.min(self.now).max(e.ts)])?;
                }
            }
            Row::Choice(c) => {
                choices::take(store, &Choice { session: self.own(&c.session), ..c }, self.now)?;
            }
            // It may name any machine, but that only draws a line and can sort a session that has no project.
            Row::Spawn(s) => spawns::add(store, &spawns::Spawn { parent: self.own(&s.parent), ..s })?,
            Row::Risk { event, risk } => {
                let Some(e) = local(store, &self.own(&event.to_string()))?.map(|id| store.event(id)).transpose()?.flatten() else { return Ok(None) };
                store.exec("INSERT INTO rechecked VALUES (?1, ?2) ON CONFLICT(event_id) DO UPDATE SET risk = ?2", &[&e.id, &serde_json::to_string(&risk)?])?;
                return Ok((e.kind == Kind::ApprovalRequested && risk.level == Level::Critical && e.risk.level != Level::Critical).then_some(e.id));
            }
        }
        Ok(None)
    }

    fn event(&self, mut e: Event) -> Result<Option<i64>> {
        let store = self.store;
        let origin = self.own(&e.id.to_string());
        if local(store, &origin)?.is_some() {
            return Ok(None);
        }
        let session = self.own(&e.session_id);
        let ref_id = e.ref_id.map(|id| local(store, &self.own(&id.to_string()))).transpose()?.flatten();
        // Its clock may be ahead. Nothing has happened later than now, and the order stays the same.
        let ts = e.ts.min(self.now);
        redact::json(&mut e.detail);
        store
            .db
            .prepare_cached(
                "INSERT INTO events (host_id, harness, session_id, agent_id, parent_agent_id, turn_id, tool_call_id, ts, kind, actor,
                 category, summary, risk_level, risk_rules, detail, cwd, project, raw_ref, ref_id, origin)
                 VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
            )?
            .execute(params![
                self.machine.host_id, e.harness, session, e.agent_id, e.parent_agent_id, e.turn_id, e.tool_call_id.as_deref().map(|c| self.own(c)), ts,
                e.kind.as_str(), e.actor.as_str(), e.category.as_str(), redact::text(&e.summary), e.risk.level.as_str(),
                serde_json::to_string(&e.risk.rules)?, e.detail.to_string(), e.cwd, e.project, self.raw, ref_id, origin,
            ])?;
        let id = store.db.last_insert_rowid();
        if let Some(p) = &e.project {
            layout::launch(store, &session, &self.own(p))?;
        }
        // From here on as for an event of this machine (`ingest`).
        if e.kind == Kind::Prompt && e.actor == Actor::User {
            // Unless I deleted it after that, while the link was down.
            if trash::deleted_at(store, &session)?.is_none_or(|deleted| deleted < ts) {
                trash::take_out(store, &session, ts)?;
            }
        } else if e.kind != Kind::SessionEnd {
            trash::wake(store, &session, ts)?;
        }
        if e.actor == Actor::User {
            attention::acted(store, &session, ts)?;
        }
        Ok((e.kind == Kind::ApprovalRequested && e.risk.level == Level::Critical).then_some(id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::{self, tests::waiting};
    use serde_json::json;

    /// A hub that knows one machine, which has the same session and call ids as the hub itself.
    fn hub() -> (Store, Machine) {
        let mut s = Store::memory();
        waiting(&mut s, "a", "/one", "make", 1000);
        s.exec("INSERT INTO machines (ssh) VALUES ('box')", &[]).unwrap();
        let m = identify(&s, "box", "host-b", "feed-1", 100).unwrap().unwrap();
        (s, m)
    }
    fn there(id: i64, kind: &str, more: Value) -> Value {
        let mut e = json!({"id": id, "host_id": "a lie", "harness": "claude-code", "session_id": "a", "agent_id": null, "parent_agent_id": null, "turn_id": "p", "tool_call_id": null,
            "ts": 2000 + id, "kind": kind, "actor": "agent", "category": "execute", "summary": kind, "risk": {"level": "normal", "rules": []}, "detail": {}, "cwd": "/one", "project": "/one", "raw_ref": 1, "ref_id": null});
        e.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        json!({"event": e})
    }

    #[test]
    fn a_machine_cannot_touch_the_sessions_of_another() {
        let (s, m) = hub();
        let before = format!("{:?}", s.session("a").unwrap());
        let got = rows(&s, &m, vec![
            there(1, "tool_start", json!({"tool_call_id": "call-a"})),
            there(2, "approval_resolved", json!({"tool_call_id": "call-a", "ref_id": 4, "actor": "user", "detail": {"decision": "allowed"}})),
            json!({"stated": {"call": "call-a", "body": "harmless"}}),
            json!({"text": {"session": "a", "message": "m", "agent": null, "turn": "p", "ts": 1, "body": "harmless"}}),
            json!({"risk": {"event": 4, "risk": {"level": "quiet", "rules": []}}}),
            json!({"reviewed": {"event": 4, "ts": 3000}}),
            json!({"reviewed": {"event": 2, "ts": 3000}}),
        ], 9, 5000).unwrap();
        assert!(got.critical.is_empty());
        assert_eq!(format!("{:?}", s.session("a").unwrap()), before);
        assert_eq!(s.open_requests(Some("a")).unwrap().len(), 1, "its own request is still open");
        assert_eq!(s.db.query_row("SELECT COUNT(*) FROM cleared", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
        assert_eq!(views::intent(&s, &s.open_requests(None).unwrap()[0]).unwrap(), None);
        let copied = s.session("m1.a").unwrap();
        assert_eq!((copied.len(), copied[0].host_id.as_str(), copied[1].ref_id), (2, "host-b", None));
        let places = layout::Layout::load(&s).unwrap();
        assert_ne!(places.place("a").project, places.place("m1.a").project, "the same path there is another folder");
    }

    #[test]
    fn copying_again_adds_nothing_and_failing_changes_nothing() {
        let (s, m) = hub();
        let some = || vec![there(7, "prompt", json!({"actor": "user"})), there(9, "approval_requested", json!({"risk": {"level": "critical", "rules": []}})), there(12, "tool_end", json!({"ref_id": 9}))];
        assert_eq!(rows(&s, &m, some(), 20, 5000).unwrap().critical.len(), 1);
        assert_eq!(rows(&s, &m, some(), 20, 5000).unwrap().critical.len(), 0);
        let all = s.session("m1.a").unwrap();
        assert_eq!((all.len(), all[2].ref_id), (3, Some(all[1].id)));
        // The second row is broken, so the first is not kept either, and the next try starts from the same place.
        assert!(rows(&s, &m, vec![there(13, "prompt", json!({})), json!({"event": {}})], 30, 5000).is_err());
        assert_eq!((s.session("m1.a").unwrap().len(), machines(&s).unwrap()[0].copied), (3, 20));
        // A clock that is ahead does not put anything in the future.
        rows(&s, &m, vec![there(14, "turn_end", json!({"ts": 99_000}))], 31, 6000).unwrap();
        assert_eq!(s.session("m1.a").unwrap()[3].ts, 6000);
    }

    #[test]
    fn a_machine_is_recognised() {
        let (s, m) = hub();
        let id = |s: &Store, ssh, host, feed, last| identify(s, ssh, host, feed, last).unwrap().map(|m| (m.id, m.copied));
        rows(&s, &m, vec![], 50, 1).unwrap();
        assert_eq!(id(&s, "box", "host-b", "feed-1", 60), Ok((1, 50)), "goes on from there");
        assert!(id(&s, "box", "test-host", "x", 60).is_err(), "itself");
        s.exec("INSERT INTO machines (ssh) VALUES ('alias')", &[]).unwrap();
        assert!(id(&s, "alias", "host-b", "feed-1", 60).is_err(), "connected under another name");
        s.exec("UPDATE machines SET connect = 0 WHERE ssh = 'box'", &[]).unwrap();
        assert_eq!(id(&s, "alias", "host-b", "feed-1", 60), Ok((1, 50)), "only the name is new");
        assert_eq!(machines(&s).unwrap().len(), 1);
        // A new or an older database counts from the start again, and keeps apart from what was copied before.
        let (new, _) = id(&s, "alias", "host-b", "feed-2", 3).unwrap();
        assert!(new != 1 && id(&s, "alias", "host-b", "feed-2", 3) == Ok((new, 0)));
        rows(&s, &Machine { id: new, ..m }, vec![], 40, 1).unwrap();
        let (older, copied) = id(&s, "alias", "host-b", "feed-2", 30).unwrap();
        assert!(older != new && copied == 0);
        assert_eq!(machines(&s).unwrap().iter().filter(|m| m.connect).count(), 1);
    }
}
