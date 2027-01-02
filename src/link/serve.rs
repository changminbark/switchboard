//! The machine's side of a link: says what happened here, and hands over what the hub asks for.
use super::{Ask, BEAT, Down, FromTerminal, Hello, LATE, PROTOCOL, Review, Row, SILENCE, ToTerminal, Up, WINDOW, line, lines, split};
use crate::adapter::Answer;
use crate::choices::{self, Choice, What};
use crate::event::Kind;
use crate::daemon::{App, now, rulesets};
use crate::risk::Rulesets;
use crate::store::Store;
use crate::requests::{self, Refused};
use crate::terminal::{self, Page};
use crate::{archive, changes, spawns};
use anyhow::{Context, Result, bail};
use axum::extract::ws::Message;
use base64::{Engine, engine::general_purpose::STANDARD};
use rusqlite::OptionalExtension;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::io::{AsyncWriteExt, AsyncWrite};
use tokio::net::UnixStream;
use tokio::sync::{Semaphore, mpsc};
use tokio::task::AbortHandle;
use tokio::time::Instant;

/// One message holds at most about this much, so that answers to what the hub asks are not held up for long.
const BATCH: usize = 1 << 20;
const MAX_ROWS: i64 = 500;
/// Keys that wait for a terminal. More than this can only mean that it is stuck.
const KEYS: usize = 1024;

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
    // What an answer changed has to arrive before the word that it worked.
    let (done, mut answered) = mpsc::channel(16);
    let mut after: Vec<Up> = vec![];
    let mut answerable = None;
    let mut terminals: HashMap<u64, Terminal> = HashMap::new(); // dropping one closes it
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
            if !more {
                for reply in after.drain(..) {
                    send(&mut to, &reply).await?;
                }
                let mut now = app.requests.answerable();
                now.sort_unstable();
                if answerable.as_ref() != Some(&now) {
                    send(&mut to, &Up::Answerable(now.clone())).await?;
                    answerable = Some(now);
                }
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
                    Down::Reviewed(all) => {
                        let a = app.clone();
                        let new = tokio::task::spawn_blocking(move || take_reviews(&a.store(), all, now())).await??;
                        for session in new {
                            let _ = app.updates.send(json!({"type": "change", "session_id": session}));
                        }
                    }
                    Down::Choices(all) => {
                        let a = app.clone();
                        tokio::task::spawn_blocking(move || take_choices(&a, all)).await??;
                    }
                    Down::Ask { id, what: Ask::Answer { event, at, answer } } => {
                        let (a, done) = (app.clone(), done.clone());
                        // Also finished if the link drops now: it has arrived in time.
                        tokio::spawn(async move {
                            let said = take_answer(&a, event, at, answer).await;
                            let error = said.as_ref().err().map(|e| format!("{e:#}"));
                            let _ = done.send(Up::Reply { id, value: said.ok(), error }).await;
                        });
                    }
                    Down::Terminal { id, what: ToTerminal::Open { session, cols, rows } } => {
                        let (send, keys) = mpsc::channel(KEYS);
                        let room = Arc::new(Semaphore::new(WINDOW));
                        let page = Remote { id, to: answer.clone(), keys, room: room.clone() };
                        // Only its own sessions have a pane here.
                        let task = tokio::spawn(terminal::serve(app.clone(), session, cols, rows, page)).abort_handle();
                        terminals.insert(id, Terminal { keys: send, room, task });
                    }
                    Down::Terminal { id, what: ToTerminal::Close } => {
                        terminals.remove(&id);
                    }
                    Down::Terminal { id, what } => {
                        let stuck = terminals.get(&id).is_some_and(|t| t.take(what).is_err());
                        if stuck {
                            terminals.remove(&id);
                            send(&mut to, &Up::Terminal { id, what: FromTerminal::Closed }).await?;
                        }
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
            Some(reply) = answered.recv() => after.push(reply),
            Some(reply) = answers.recv() => send(&mut to, &reply).await?,
            _ = beat.tick() => {
                if heard.elapsed() > SILENCE {
                    bail!("the hub went silent");
                }
                send(&mut to, &Up::Beat(now())).await?;
            }
            // Missed updates do not matter, since the feed is read again each time.
            _ = updates.recv(), if !more => {}
            _ = std::future::ready(()), if more => {}
        }
    }
}

/// A terminal that is open on the hub's page.
struct Terminal {
    keys: mpsc::Sender<Message>,
    room: Arc<Semaphore>,
    task: AbortHandle,
}

impl Terminal {
    fn take(&self, what: ToTerminal) -> Result<()> {
        let message = match what {
            ToTerminal::Keys(keys) => Message::binary(STANDARD.decode(keys)?),
            ToTerminal::Text(text) => Message::text(text),
            ToTerminal::Seen => {
                self.room.add_permits(1);
                return Ok(());
            }
            ToTerminal::Open { .. } | ToTerminal::Close => return Ok(()),
        };
        match self.keys.try_send(message) {
            Err(mpsc::error::TrySendError::Full(_)) => bail!("it is stuck"),
            _ => Ok(()), // or it has just ended, and has said so
        }
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        self.task.abort(); // which ends the multiplexer's helper too, but not the agent
    }
}

/// The hub's page, as a terminal here sees it.
struct Remote {
    id: u64,
    to: mpsc::Sender<Up>,
    keys: mpsc::Receiver<Message>,
    /// How many more messages may be on their way.
    room: Arc<Semaphore>,
}

impl Page for Remote {
    async fn send(&mut self, message: Message) -> Result<()> {
        let what = match message {
            Message::Binary(screen) => FromTerminal::Screen(STANDARD.encode(screen)),
            Message::Text(text) => FromTerminal::Text(text.to_string()),
            _ => return Ok(()),
        };
        self.room.acquire().await?.forget(); // given back once the page has it
        Ok(self.to.send(Up::Terminal { id: self.id, what }).await?)
    }
    async fn next(&mut self) -> Option<Message> {
        self.keys.recv().await
    }
    async fn close(&mut self) {
        let _ = self.to.send(Up::Terminal { id: self.id, what: FromTerminal::Closed }).await;
    }
}

/// Uses my answer as if I had given it on this machine's own page, or says why not.
async fn take_answer(app: &Arc<App>, event: i64, at: i64, answer: Answer) -> Result<Value> {
    let said = if now() - at > LATE {
        Err(Refused::Away("Your answer took too long to arrive, so it was not used.".into()))
    } else if own(&app.store(), event)?.is_none() {
        Err(Refused::Over)
    } else {
        requests::answer(app, event, answer, now()).await?
    };
    Ok(serde_json::to_value(said)?)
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
        // A dismissed request still waits, so it stays in the hub's queue.
        "review" => match own(store, id)?.filter(|e| e.kind == Kind::TurnEnd) {
            Some(_) => store.db.prepare_cached("SELECT ts FROM cleared WHERE event_id = ?")?.query_row([id], |r| Ok(Row::Reviewed { event: id, ts: r.get(0)? })).optional()?,
            None => None,
        },
        "text" => store.db.prepare_cached("SELECT session_id, message_id, agent_id, turn_id, ts, body FROM texts WHERE rowid = ?")?
            .query_row([id], |r| Ok((r.get::<_, String>(0)?, Row::Text { session: r.get(0)?, message: r.get(1)?, agent: r.get(2)?, turn: r.get(3)?, ts: r.get(4)?, body: r.get(5)? })))
            .optional()?.filter(|(s, _)| here(s)).map(|x| x.1),
        "stated" => store.db.prepare_cached("SELECT tool_call_id, body FROM stated WHERE rowid = ?")?
            .query_row([id], |r| Ok((r.get::<_, String>(0)?, Row::Stated { call: r.get(0)?, body: r.get(1)? })))
            .optional()?.filter(|(s, _)| here(s)).map(|x| x.1),
        "session" => store.db.prepare_cached("SELECT session_id, context_used, context_window, reviewed, pane FROM sessions WHERE rowid = ?")?
            .query_row([id], |r| Ok((r.get::<_, String>(0)?, Row::Session { session: r.get(0)?, used: r.get(1)?, window: r.get(2)?, reviewed: r.get(3)?, pane: r.get::<_, Option<String>>(4)?.and_then(|p| serde_json::from_str(&p).ok()) })))
            .optional()?.filter(|(s, _)| here(s)).map(|x| x.1),
        "choice" => choices::get(store, id)?.filter(|c| here(&c.session)).map(Row::Choice),
        "spawn" => spawns::get(store, id)?.filter(|s| here(&s.parent)).map(Row::Spawn),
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

/// Marks what I reviewed on the hub as reviewed here, and returns the sessions where that is new. Only finished work:
/// a request stays open until it is answered or dismissed here, whatever the hub says.
fn take_reviews(store: &Store, all: Vec<Review>, now: i64) -> Result<Vec<String>> {
    let mut new = vec![];
    store.atomic(|| {
        for r in all {
            let Some(e) = own(store, r.event)?.filter(|e| e.session_id == r.session && e.kind == Kind::TurnEnd) else { continue };
            // The hub's clock can differ. I cannot have reviewed it before it happened, or later than now.
            let ts = r.ts.min(now).max(e.ts);
            if store.exec("INSERT OR IGNORE INTO cleared VALUES (?, ?)", &[&e.id, &ts])? > 0 {
                new.push(r.session);
            }
        }
        Ok(())
    })?;
    Ok(new)
}

/// Does what I last did on the hub with sessions of this machine.
fn take_choices(app: &App, all: Vec<Choice>) -> Result<()> {
    let mut save = vec![];
    for c in all.into_iter().filter(|c| split(&c.session).0.is_none()) {
        let new = {
            let store = app.store();
            store.atomic(|| choices::take(&store, &c, now()))?
        };
        if new {
            let _ = app.updates.send(json!({"type": "change", "session_id": c.session}));
            if c.what == What::Archive && c.yes {
                save.push(c.session);
            }
        }
    }
    for session in save {
        // Without a transcript there is nothing to save, which must not end the link.
        if let Err(e) = app.archive(&session, false) {
            eprintln!("sb: could not save {session}: {e:#}");
        }
        let _ = app.updates.send(json!({"type": "change", "session_id": session}));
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
        Ask::Answer { .. } => bail!("answers are taken elsewhere"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::link::copy;
    use crate::views::tests::waiting;

    #[test]
    fn the_feed_never_gives_out_a_number_twice() {
        let mut s = Store::memory();
        waiting(&mut s, "a", "/one", "make", 1000);
        let (all, upto) = rows(&s, 0).unwrap();
        assert_eq!((all.len(), hello(&s).unwrap().last), (4, upto), "one per event");
        assert_eq!(rows(&s, upto).unwrap(), (vec![], upto));
        // The newest events are erased.
        let id = crate::trash::put(&s, "session:a", 0).unwrap();
        crate::trash::purge(&s, crate::trash::KEEP).unwrap();
        assert!(s.events("1", &[]).unwrap().is_empty() && id > 0);
        assert_eq!(hello(&s).unwrap().last, upto + 1, "only that I deleted it came after");
        waiting(&mut s, "b", "/one", "make", 2000);
        assert_eq!(s.session("b").unwrap()[0].id, 5, "no id is used again either");
        assert_eq!(rows(&s, upto).unwrap().0.len(), 4);
    }

    #[test]
    fn an_event_after_an_erased_one_is_not_taken_for_it() {
        let (mut s, hub) = (Store::memory(), Store::memory());
        hub.exec("INSERT INTO machines (ssh) VALUES ('box')", &[]).unwrap();
        let m = copy::identify(&hub, "box", "host-b", "feed-1", 100).unwrap().unwrap();
        waiting(&mut s, "a", "/one", "make", 1000);
        let (some, upto) = rows(&s, 0).unwrap();
        copy::rows(&hub, &m, some, upto, 9000).unwrap();
        crate::trash::put(&s, "session:a", 0).unwrap();
        crate::trash::purge(&s, crate::trash::KEEP).unwrap();
        waiting(&mut s, "b", "/one", "make", 2000);
        let (some, upto) = rows(&s, upto).unwrap();
        copy::rows(&hub, &m, some, upto, 9000).unwrap();
        assert_eq!(hub.session("m1.b").unwrap().len(), 4);
    }

    #[test]
    fn only_finished_work_is_marked_reviewed() {
        let mut s = Store::memory();
        waiting(&mut s, "a", "/one", "make", 1000);
        let request = s.open_requests(None).unwrap()[0].id;
        s.exec("INSERT INTO events (host_id, harness, session_id, ts, kind, actor, category, summary, risk_level, risk_rules, detail, raw_ref)
                SELECT host_id, harness, 'b', 5000, 'turn_end', actor, category, 'done', 'quiet', '[]', '{}', raw_ref FROM events WHERE id = ?", &[&request]).unwrap();
        let end = s.session("b").unwrap()[0].id;
        let review = |session: &str, event, ts| vec![Review { session: session.into(), event, ts }];
        assert!(take_reviews(&s, review("a", request, 6000), 7000).unwrap().is_empty(), "a request is not work to review");
        assert!(take_reviews(&s, review("a", end, 6000), 7000).unwrap().is_empty(), "it belongs to another session");
        assert!(take_reviews(&s, review("b", 999, 6000), 7000).unwrap().is_empty(), "erased here");
        assert_eq!(s.db.query_row("SELECT COUNT(*) FROM cleared", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
        assert_eq!(take_reviews(&s, review("b", end, 9000), 7000).unwrap(), ["b"]);
        assert_eq!(s.db.query_row("SELECT ts FROM cleared", [], |r| r.get::<_, i64>(0)).unwrap(), 7000, "not in the future");
        assert!(take_reviews(&s, review("b", end, 9000), 8000).unwrap().is_empty(), "the second time changes nothing");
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
        assert_eq!(new(&s), [json!({"session": {"session": "a", "used": 5, "window": null, "reviewed": null, "pane": null}})], "what I added stays here");
    }
}
