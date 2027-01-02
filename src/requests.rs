//! Requests that wait for me: the hooks that hold for an answer, and the lock on typing while a request is open.
use crate::adapter::{self, Answer};
use crate::daemon::App;
use crate::event::{Event, Kind, Level};
use crate::link;
use crate::store::Store;
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::sync::oneshot;

/// A hook that waits for my answer.
struct Waiting {
    session: String,
    harness: String,
    /// As the harness sent it, because the answer repeats parts of it. Never stored.
    payload: Value,
    send: oneshot::Sender<(String, oneshot::Sender<bool>)>,
}

#[derive(Default)]
struct Asking {
    /// Requests that have arrived but are not recorded yet.
    early: usize,
    open: HashSet<i64>,
}

#[derive(Default)]
pub struct Requests {
    waiting: Mutex<HashMap<i64, Waiting>>,
    /// By session.
    asking: Mutex<HashMap<String, Asking>>,
    /// When each session last began a tool call.
    calls: Mutex<HashMap<String, Instant>>,
}

/// A tool call that needs permission asks for it within about 25 ms of its first hook.
const MAY_ASK: Duration = Duration::from_millis(150);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Requests whose prompt is, or may be, on the session's screen.
fn on_screen(store: &Store, session: Option<&str>) -> Result<Vec<Event>> {
    let mut open = store.open_requests(session)?;
    let mut q = store.db.prepare_cached("SELECT 1 FROM cleared WHERE event_id = ?")?;
    let mut kept = vec![];
    for r in open.drain(..) {
        if r.detail["stays_open"] != true && !q.exists([r.id])? {
            kept.push(r);
        }
    }
    Ok(kept)
}

impl Requests {
    pub fn load(&self, store: &Store) -> Result<()> {
        let mut asking = lock(&self.asking);
        for r in on_screen(store, None)? {
            asking.entry(r.session_id).or_default().open.insert(r.id);
        }
        Ok(())
    }

    /// Locks a session's terminal at once. The prompt appears a moment after its hook starts.
    pub fn arrived(&self, session: &str) {
        lock(&self.asking).entry(session.to_owned()).or_default().early += 1;
    }

    /// The agent waits for this hook before it asks, so a key that is held from here on cannot accept the prompt.
    pub fn called(&self, session: &str) {
        let mut calls = lock(&self.calls);
        calls.retain(|_, at| at.elapsed() < MAY_ASK);
        calls.insert(session.to_owned(), Instant::now());
    }

    /// Until when a request may follow a tool call that just began.
    pub fn may_ask(&self, session: &str) -> Option<Instant> {
        lock(&self.calls).get(session).map(|at| *at + MAY_ASK).filter(|end| *end > Instant::now())
    }

    /// Takes over what is now recorded. `early` is true for a message that `arrived` was called for.
    pub fn recorded(&self, store: &Store, session: &str, early: bool) -> Result<()> {
        let open = on_screen(store, Some(session))?.into_iter().map(|r| r.id).collect();
        let mut asking = lock(&self.asking);
        let a = asking.entry(session.to_owned()).or_default();
        a.open = open;
        a.early -= usize::from(early && a.early > 0);
        if a.early == 0 && a.open.is_empty() {
            asking.remove(session);
        }
        Ok(())
    }

    /// The requests that keep a terminal locked, apart from those it was unlocked for. None if it is not locked.
    pub fn locked(&self, session: &str, unlocked: &HashSet<i64>) -> Option<Vec<i64>> {
        let asking = lock(&self.asking);
        let a = asking.get(session)?;
        let mut open: Vec<i64> = a.open.difference(unlocked).copied().collect();
        open.sort_unstable();
        (a.early > 0 || !open.is_empty()).then_some(open)
    }

    pub fn answerable(&self) -> Vec<i64> {
        lock(&self.waiting).keys().copied().collect()
    }

    /// Lets go of hooks whose request is over. They end without an answer.
    pub fn release(&self, ids: &[i64]) {
        let mut waiting = lock(&self.waiting);
        for id in ids {
            waiting.remove(id);
        }
    }
}

/// Keeps a hook waiting until I answer it, or until it is stopped.
pub fn hold(app: &Arc<App>, id: i64, session: String, harness: String, payload: Value, conn: UnixStream) {
    let (send, answer) = oneshot::channel::<(String, oneshot::Sender<bool>)>();
    lock(&app.requests.waiting).insert(id, Waiting { session: session.clone(), harness, payload, send });
    let app = app.clone();
    tokio::spawn(async move {
        let (mut from, mut to) = conn.into_split();
        let mut nothing = [0; 1];
        tokio::select! {
            answer = answer => if let Ok((text, done)) = answer {
                let ok = to.write_all(text.as_bytes()).await.is_ok();
                let _ = done.send(ok);
            },
            _ = from.read(&mut nothing) => {
                lock(&app.requests.waiting).remove(&id);
                let _ = app.updates.send(json!({"type": "change", "session_id": session}));
            }
        }
    });
}

/// Why an answer was not passed on.
#[derive(Debug, Serialize, Deserialize)]
pub enum Refused {
    /// It was answered elsewhere, or its hook is gone.
    Over,
    /// Critical, and not confirmed.
    Confirm,
    Wrong(String),
    /// The machine where it waits could not be reached in time.
    Away(String),
}

/// Passes my answer to the hook that waits for it, and records it once it has arrived. On another machine, the daemon
/// there does this.
pub async fn answer(app: &Arc<App>, id: i64, answer: Answer, now: i64) -> Result<Result<(), Refused>> {
    let Some(event) = app.store().event(id)? else { return Ok(Err(Refused::Over)) };
    if answer.allow && event.risk.level == Level::Critical && !answer.confirmed {
        return Ok(Err(Refused::Confirm));
    }
    if let Some((Some(machine), there)) = event.origin.as_deref().map(link::split) {
        return app.links.answer(app, machine, there.parse()?, answer).await;
    }
    let (session, delivered) = {
        let mut waiting = lock(&app.requests.waiting);
        let Some(w) = waiting.get(&id) else { return Ok(Err(Refused::Over)) };
        let all = adapter::all();
        let Some(harness) = all.iter().find(|h| h.id() == w.harness) else { bail!("unknown harness") };
        let text = match harness.answer(&w.payload, &answer) {
            Ok(v) => v.to_string() + "\n",
            Err(why) => return Ok(Err(Refused::Wrong(why))),
        };
        // Taken out first, so that a second answer finds nothing.
        let Some(w) = waiting.remove(&id) else { return Ok(Err(Refused::Over)) };
        let (done, delivered) = oneshot::channel();
        if w.send.send((text, done)).is_err() {
            return Ok(Err(Refused::Over));
        }
        (w.session, delivered)
    };
    if !delivered.await.unwrap_or(false) {
        return Ok(Err(Refused::Over));
    }
    {
        let (ingest, store) = (app.ingest(), app.store());
        // The answers to a question follow from the harness, in its own words.
        if event.kind == Kind::ApprovalRequested || !answer.allow {
            ingest.answered(&store, &event, answer.allow, answer.message.as_deref(), now)?;
        }
        store.set_session(&session, "reviewed", now)?;
        crate::attention::acted(&store, &session, now)?;
        app.requests.recorded(&store, &session, false)?;
    }
    let _ = app.updates.send(json!({"type": "change", "session_id": session}));
    Ok(Ok(()))
}
