//! The machine's side of a link: says what happened here, and hands over what the hub asks for.
use super::{Ask, BEAT, Down, Hello, PROTOCOL, Row, SILENCE, Up, line, lines, split};
use crate::daemon::{App, now, rulesets};
use crate::risk::Rulesets;
use crate::store::Store;
use crate::{archive, changes};
use anyhow::{Context, Result, bail};
use base64::{Engine, engine::general_purpose::STANDARD};
use rusqlite::OptionalExtension;
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::io::{AsyncWriteExt, AsyncWrite};
use tokio::net::UnixStream;
use tokio::sync::mpsc;
use tokio::time::Instant;

/// One message holds at most about this much, so that answers to what the hub asks are not held up for long.
const BATCH: usize = 1 << 20;
const MAX_ROWS: i64 = 500;

/// Serves one hub until either side ends.
pub async fn serve(app: Arc<App>, conn: UnixStream) {
    if let Err(e) = run(&app, conn).await {
        eprintln!("sb: link: {e:#}");
    }
}

async fn send(to: &mut (impl AsyncWrite + Unpin), what: &Up) -> Result<()> {
    // A hub that stopped reading would otherwise hold this forever.
    Ok(tokio::time::timeout(SILENCE, to.write_all(&line(what))).await??)
}

async fn run(app: &Arc<App>, conn: UnixStream) -> Result<()> {
    let (from, mut to) = conn.into_split();
    let mut said = lines(from);
    let mut updates = app.updates.subscribe(); // before the feed is read, so that nothing falls in between
    let hello = hello(&app.store())?;
    send(&mut to, &Up::Hello(hello)).await?;
    let (answer, mut answers) = mpsc::channel(16);
    let mut at: Option<i64> = None;
    let mut heard = Instant::now();
    let mut beat = tokio::time::interval(BEAT);
    loop {
        let mut more = false;
        if let Some(from) = at {
            let a = app.clone();
            let (rows, upto) = tokio::task::spawn_blocking(move || rows(&a.store(), from)).await??;
            if upto > from {
                send(&mut to, &Up::Rows { rows, upto }).await?;
                (at, more) = (Some(upto), true);
            }
        }
        tokio::select! {
            biased;
            message = said.recv() => {
                let Some(message) = message else { return Ok(()) };
                heard = Instant::now();
                match serde_json::from_slice(&message).context("the hub sent something unknown")? {
                    Down::From(n) => at = Some(n),
                    Down::Rules(sets) => {
                        let a = app.clone();
                        tokio::task::spawn_blocking(move || take_rules(&a, &sets)).await??;
                    }
                    Down::Ask { id, what } => {
                        let (a, answer) = (app.clone(), answer.clone());
                        tokio::task::spawn_blocking(move || {
                            let found = find(&a, what);
                            let error = found.as_ref().err().map(|e| format!("{e:#}"));
                            let _ = answer.blocking_send(Up::Reply { id, value: found.ok(), error });
                        });
                    }
                    Down::Beat => {}
                }
            }
            Some(reply) = answers.recv() => send(&mut to, &reply).await?,
            _ = beat.tick() => {
                if heard.elapsed() > SILENCE {
                    bail!("the hub went silent");
                }
                send(&mut to, &Up::Beat).await?;
            }
            // Missed updates do not matter, since the feed is read again each time.
            _ = updates.recv(), if !more => {}
            _ = std::future::ready(()), if more => {}
        }
    }
}

fn hello(store: &Store) -> Result<Hello> {
    let last: Option<i64> = store.db.query_row("SELECT seq FROM sqlite_sequence WHERE name = 'feed'", [], |r| r.get(0)).optional()?;
    Ok(Hello { protocol: PROTOCOL, sb: env!("CARGO_PKG_VERSION").into(), host: store.host_id.clone(), feed: store.setting("feed")?.unwrap_or_default(), last: last.unwrap_or(0), now: now() })
}

/// What was added or changed after a number in the feed, and how far this goes. What this machine copied itself from
/// another is left out: a hub sees only the machines it is connected to.
fn rows(store: &Store, from: i64) -> Result<(Vec<Value>, i64)> {
    let mut q = store.db.prepare_cached("SELECT seq, kind, row FROM feed WHERE seq > ? ORDER BY seq LIMIT ?")?;
    let list: Vec<(i64, String, i64)> = q.query_map(rusqlite::params![from, MAX_ROWS], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<rusqlite::Result<_>>()?;
    let (mut out, mut size, mut upto) = (vec![], 0, from);
    for (seq, kind, id) in list {
        // Nothing is found if it was erased in the meantime.
        if let Some(row) = row(store, &kind, id)? {
            let row = serde_json::to_value(row)?;
            size += row.to_string().len();
            out.push(row);
        }
        upto = seq;
        if size > BATCH {
            break;
        }
    }
    Ok((out, upto))
}

fn row(store: &Store, kind: &str, id: i64) -> Result<Option<Row>> {
    let here = |id: &String| split(id).0.is_none();
    Ok(match kind {
        "event" => own(store, id)?.map(|e| Row::Event(Box::new(e))),
        "risk" => own(store, id)?.map(|e| Row::Risk { event: id, risk: e.risk }),
        "text" => store.db.prepare_cached("SELECT session_id, message_id, agent_id, turn_id, ts, body FROM texts WHERE rowid = ?")?
            .query_row([id], |r| Ok((r.get::<_, String>(0)?, Row::Text { session: r.get(0)?, message: r.get(1)?, agent: r.get(2)?, turn: r.get(3)?, ts: r.get(4)?, body: r.get(5)? })))
            .optional()?.filter(|(s, _)| here(s)).map(|x| x.1),
        "stated" => store.db.prepare_cached("SELECT tool_call_id, body FROM stated WHERE rowid = ?")?
            .query_row([id], |r| Ok((r.get::<_, String>(0)?, Row::Stated { call: r.get(0)?, body: r.get(1)? })))
            .optional()?.filter(|(s, _)| here(s)).map(|x| x.1),
        "session" => store.db.prepare_cached("SELECT session_id, context_used, context_window FROM sessions WHERE rowid = ?")?
            .query_row([id], |r| Ok((r.get::<_, String>(0)?, Row::Session { session: r.get(0)?, used: r.get(1)?, window: r.get(2)? })))
            .optional()?.filter(|(s, _)| here(s)).map(|x| x.1),
        _ => None,
    })
}

fn own(store: &Store, id: i64) -> Result<Option<crate::event::Event>> {
    Ok(store.event(id)?.filter(|e| e.origin.is_none()))
}

fn take_rules(app: &App, sets: &Value) -> Result<()> {
    let sets = Rulesets::read(Some(&sets.to_string())).context("the rules from the hub")?;
    let now = rulesets(&app.store())?;
    if now != sets {
        app.change_rules(|s| {
            *s = sets;
            Ok(())
        })?;
    }
    Ok(())
}

fn find(app: &App, what: Ask) -> Result<Value> {
    const GONE: &str = "it is no longer kept there";
    Ok(match what {
        Ask::Raw(id) => {
            let store = app.store();
            let e = own(&store, id)?.context(GONE)?;
            serde_json::from_str(&store.raw(e.raw_ref)?.context(GONE)?)?
        }
        Ask::Blob(hash) => json!(STANDARD.encode(changes::blob(&app.store(), &hash)?.context(GONE)?)),
        Ask::Files(session) => {
            let roots = changes::roots(&app.store(), &session)?;
            changes::listings(roots)
        }
        Ask::Conversation(session) => {
            let messages = app.conversation(&session)?.map(|c| c.messages).unwrap_or_default();
            archive::to_send(&messages)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::tests::waiting;

    #[test]
    fn the_feed_never_gives_out_a_number_twice() {
        let mut s = Store::memory();
        waiting(&mut s, "a", "/one", "make", 1000);
        let (all, upto) = rows(&s, 0).unwrap();
        assert_eq!((all.len(), hello(&s).unwrap().last), (4, upto), "one per event");
        assert_eq!(rows(&s, upto).unwrap(), (vec![], upto));
        // The newest events are erased, and SQLite gives their ids to the next ones.
        let id = crate::trash::put(&s, "session:a", 0).unwrap();
        crate::trash::purge(&s, crate::trash::KEEP).unwrap();
        assert!(s.events("1", &[]).unwrap().is_empty() && id > 0);
        assert_eq!(hello(&s).unwrap().last, upto);
        waiting(&mut s, "b", "/one", "make", 2000);
        assert_eq!(s.session("b").unwrap()[0].id, 1, "the same id as before");
        assert_eq!(rows(&s, upto).unwrap().0.len(), 4, "but they are still seen as new");
    }

    #[test]
    fn what_changes_later_is_sent_again() {
        let mut s = Store::memory();
        waiting(&mut s, "a", "/one", "make", 1000);
        let mut at = rows(&s, 0).unwrap().1;
        let mut new = |s: &Store| {
            let (all, upto) = rows(s, at).unwrap();
            at = upto;
            all
        };
        for (sql, kind, field, now) in [
            ("INSERT INTO texts VALUES ('a', 'm', NULL, 'p', 1, 'Hel', 1)", "text", "body", "Hel"),
            ("UPDATE texts SET body = body || 'lo'", "text", "body", "Hello"),
            ("INSERT INTO stated VALUES ('call-a', 'why')", "stated", "body", "why"),
        ] {
            s.exec(sql, &[]).unwrap();
            let got = new(&s);
            assert_eq!((got.len(), &got[0][kind][field]), (1, &json!(now)), "{sql}");
        }
        s.set_session("a", "context_used", 5).unwrap();
        s.set_session("a", "note", "mine").unwrap();
        assert_eq!(new(&s), [json!({"session": {"session": "a", "used": 5, "window": null}})], "what I added stays here");
    }
}
