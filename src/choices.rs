//! What I last did with a session that counts on every machine: deleting or restoring it, and saving it to the Archive or
//! removing it from there. Each is kept with its time, so that after a lost link the latest one wins on both sides.
use crate::store::Store;
use crate::{archive, layout, trash};
use anyhow::Result;
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};

const DAY: i64 = 86_400_000;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum What {
    Trash,
    Archive,
}

impl What {
    fn as_str(self) -> &'static str {
        match self {
            What::Trash => "trash",
            What::Archive => "archive",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Choice {
    pub session: String,
    pub what: What,
    /// It is in there. False if I took it out.
    pub yes: bool,
    pub ts: i64,
}

fn last(store: &Store, session: &str, what: What) -> Result<Option<(i64, bool)>> {
    let mut q = store.db.prepare_cached("SELECT ts, yes FROM choices WHERE session_id = ? AND what = ?")?;
    Ok(q.query_row([session, what.as_str()], |r| Ok((r.get(0)?, r.get(1)?))).optional()?)
}

fn write(store: &Store, session: &str, what: What, yes: bool, ts: i64) -> Result<()> {
    store.exec(
        "INSERT INTO choices (session_id, what, yes, ts) VALUES (?1, ?2, ?3, ?4) ON CONFLICT(session_id, what) DO UPDATE SET yes = ?3, ts = ?4",
        &[&session, &what.as_str(), &yes, &ts],
    )?;
    Ok(())
}

/// Notes what I just did. It always counts as later than what it replaces, which can come from a clock that is ahead.
pub fn choose(store: &Store, session: &str, what: What, yes: bool, now: i64) -> Result<()> {
    let ts = last(store, session, what)?.map_or(now, |(ts, _)| now.max(ts.saturating_add(1)));
    write(store, session, what, yes, ts)
}

/// Takes over what I did on another machine, if that was later than what I did here. True if it was. Saving to the
/// Archive is left to the caller, since the conversation may have to be fetched first.
pub fn take(store: &Store, c: &Choice, now: i64) -> Result<bool> {
    let ts = c.ts.min(now + DAY); // a wrong time must not win for ever
    // At the very same moment, keeping the session or the copy wins, so that both sides end up alike.
    let rank = |ts: i64, yes: bool| (ts, yes == (c.what == What::Archive));
    if !layout::known(store, &c.session)? || last(store, &c.session, c.what)?.is_some_and(|(t, yes)| rank(t, yes) >= rank(ts, c.yes)) {
        return Ok(false);
    }
    write(store, &c.session, c.what, c.yes, ts)?;
    match (c.what, c.yes) {
        (What::Trash, true) => {
            // A prompt after that brought it back.
            let prompted: Option<i64> = store.db.query_row("SELECT MAX(ts) FROM events WHERE session_id = ? AND kind = 'prompt' AND actor = 'user'", [&c.session], |r| r.get(0))?;
            if prompted.is_none_or(|t| t <= ts) {
                trash::follow(store, &c.session, ts.min(now))?;
            }
        }
        (What::Trash, false) => {
            if trash::take_out(store, &c.session, now)? {
                trash::show_until(store, &c.session, now + DAY)?;
            }
        }
        (What::Archive, false) => {
            archive::take_off(store, &c.session, now)?;
        }
        (What::Archive, true) => {}
    }
    Ok(true)
}

/// What I did with the sessions whose ids are between these two.
pub fn between(store: &Store, from: &str, to: &str) -> Result<Vec<Choice>> {
    let mut q = store.db.prepare_cached("SELECT session_id, what, yes, ts FROM choices WHERE session_id >= ? AND session_id < ? ORDER BY id")?;
    Ok(q.query_map([from, to], row)?.collect::<rusqlite::Result<_>>()?)
}

pub fn get(store: &Store, id: i64) -> Result<Option<Choice>> {
    Ok(store.db.prepare_cached("SELECT session_id, what, yes, ts FROM choices WHERE id = ?")?.query_row([id], row).optional()?)
}

fn row(r: &rusqlite::Row) -> rusqlite::Result<Choice> {
    let what = if r.get::<_, String>(1)? == "trash" { What::Trash } else { What::Archive };
    Ok(Choice { session: r.get(0)?, what, yes: r.get(2)?, ts: r.get(3)? })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::Layout;
    use crate::views::tests::waiting;

    fn told(from: &Store, to: &Store, now: i64) -> bool {
        between(from, "", "~").unwrap().iter().map(|c| take(to, c, now).unwrap()).fold(false, |a, b| a | b)
    }
    fn gone(s: &Store) -> bool {
        Layout::load(s).unwrap().trashed("a")
    }

    #[test]
    fn the_latest_wins_on_both_sides() {
        let (mut a, mut b) = (Store::memory(), Store::memory());
        for s in [&mut a, &mut b] {
            waiting(s, "a", "/one", "make", 1000);
        }
        let id = trash::put(&a, "session:a", 5000).unwrap();
        assert!(told(&a, &b, 5100) && gone(&b));
        assert!(!told(&a, &b, 5200) && !told(&b, &a, 5200), "saying it again changes nothing");
        // Apart from each other: restored on one, deleted again on the other, and the other way round.
        assert!(trash::restore_one(&b, "a", 6000).unwrap());
        trash::restore(&a, id, 6500).unwrap();
        trash::put(&a, "session:a", 7000).unwrap();
        assert!(!told(&b, &a, 8000) && told(&a, &b, 8000));
        assert!(gone(&a) && gone(&b));
        assert!(trash::restore_one(&a, "a", 9000).unwrap() && told(&a, &b, 9100));
        assert!(!gone(&a) && !gone(&b));
    }

    #[test]
    fn a_clock_that_is_ahead_does_not_win_for_ever() {
        let (mut a, mut b) = (Store::memory(), Store::memory());
        for s in [&mut a, &mut b] {
            waiting(s, "a", "/one", "make", 1000);
        }
        trash::put(&a, "session:a", 60_000).unwrap(); // a minute ahead of b
        told(&a, &b, 5000);
        assert!(gone(&b) && trash::restore_one(&b, "a", 6000).unwrap());
        assert!(told(&b, &a, 66_000) && !gone(&a), "I did this after seeing the other");
    }

    #[test]
    fn a_prompt_after_it_was_deleted_keeps_it() {
        let mut s = Store::memory();
        waiting(&mut s, "a", "/one", "make", 1000);
        let c = |ts| Choice { session: "a".into(), what: What::Trash, yes: true, ts };
        assert!(take(&s, &c(500), 5000).unwrap() && !gone(&s));
        assert!(take(&s, &c(2000), 5000).unwrap() && gone(&s));
        assert!(!take(&s, &Choice { session: "x".into(), ..c(3000) }, 5000).unwrap(), "unknown here");
    }

    #[test]
    fn deleted_by_itself_and_then_by_me() {
        let mut s = Store::memory();
        waiting(&mut s, "a", "/one", "make", 1000);
        trash::put_inactive(&s, 1000 + trash::INACTIVE + 1000).unwrap();
        assert!(gone(&s) && between(&s, "", "~").unwrap().is_empty(), "tidying up is not passed on");
        let now = trash::INACTIVE + 9000;
        take(&s, &Choice { session: "a".into(), what: What::Trash, yes: true, ts: now }, now).unwrap();
        let all = trash::list(&s).unwrap();
        assert_eq!((all.len(), all[0].auto, all[0].deleted), (1, false, now));
    }
}
