//! `sb daemon`: takes events from the socket, stores them, and serves the UI.
use crate::event::SCHEMA_VERSION;
use crate::adapter::Source;
use crate::ingest::Ingest;
use crate::paths::{self, Paths};
use crate::risk::{Rules, Rulesets};
use crate::snapshot::{Call, Look, Named, Reads, Tracker};
use crate::store::Store;
use crate::requests::{self, Requests};
use crate::terminal::{self, Pane};
use crate::{adapter, api, archive, attention, changes, link, spawns, trash, views};
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::{Value, json};
use std::io::{Read, Seek, SeekFrom};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use axum::serve::ListenerExt;
use tokio::io::AsyncReadExt;
use tokio::net::{TcpListener, UnixListener, UnixStream};
use tokio::sync::broadcast;

const MAX_MESSAGE: u64 = 64 << 20;
/// Only the end of a long transcript is needed: older calls were linked at earlier turns.
const TRANSCRIPT_TAIL: u64 = 8 << 20;
/// A watched transcript that has not grown for this long is left alone until its session's next hook.
const FOLLOW_FOR: i64 = 3_600_000;
/// The shim gives up after 250 ms, so a message that takes longer than this will never be complete.
const READ_TIMEOUT: Duration = Duration::from_secs(2);

#[cfg(target_os = "macos")]
type ModeT = u16;
#[cfg(not(target_os = "macos"))]
type ModeT = u32;

pub struct App {
    store: Mutex<Store>,
    ingest: Mutex<Ingest>,
    /// Transcripts being watched, by path.
    following: Mutex<HashMap<String, Follow>>,
    /// To the thread that looks for changed files.
    looks: mpsc::Sender<Job>,
    pub updates: broadcast::Sender<Value>,
    pub requests: Requests,
    /// To my other machines.
    pub links: link::hub::Links,
    /// When I last pressed Enter in a terminal on the page, by session.
    typed: Mutex<HashMap<String, i64>>,
    pub token: String,
    pub port: u16,
    /// Where the user's own rule file would be.
    pub rules_file: PathBuf,
    pub home: PathBuf,
}

/// What was said in a session, and the harness's file that says so, if it is on this machine.
pub struct Conversation {
    pub transcript: Option<String>,
    pub messages: Vec<adapter::Message>,
}

/// How much of a transcript has been read.
struct Follow {
    harness: String,
    from: Source,
    read_to: u64,
    grew: i64,
}

/// Work for the thread that looks for changed files. One thread does all of it in order, because what a call changed
/// depends on what came before.
enum Job {
    Start(Call, Named),
    End { session: String, call: String, after: Named, ts: i64, raw: i64 },
    Other(Look),
}

/// A message on the socket. Out-of-tree event sources use the same format. Those that are not about a hook leave out
/// most of it.
#[derive(Deserialize)]
struct Message {
    v: u32,
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    harness: String,
    #[serde(default)]
    ts: i64,
    /// Where the hook ran, if that was in a multiplexer.
    pane: Option<Value>,
    #[serde(default)]
    payload: Value,
}

/// A message, and the files that its tool call names. The connection is kept if the hook may wait for an answer.
struct Received {
    message: Message,
    named: Named,
    /// The session, if it is about to show a prompt.
    asks: Option<String>,
    conn: Option<UnixStream>,
}

/// Reads a message, and the files that its tool call names. The agent waits until the connection closes, so these are
/// the files just before or just after the call.
async fn receive(mut conn: UnixStream, app: &Arc<App>, reads: &Reads) -> Result<Option<Received>> {
    let (home, requests) = (&app.home, &app.requests);
    let mut buf = vec![];
    // One that never finishes must not hold up the others.
    tokio::time::timeout(READ_TIMEOUT, async {
        let mut limited = (&mut conn).take(MAX_MESSAGE);
        // A zero byte or the end of the connection ends a message.
        while limited.read_buf(&mut buf).await? > 0 && buf.last() != Some(&0) {}
        std::io::Result::Ok(())
    })
    .await??;
    if buf.last() == Some(&0) {
        buf.pop();
    }
    if buf.is_empty() {
        return Ok(None); // someone only asked whether the daemon is running
    }
    let m: Message = serde_json::from_slice(&buf).context("bad message")?;
    match (m.v, m.kind.as_str()) {
        (SCHEMA_VERSION, "hook") => {}
        (SCHEMA_VERSION, "link") => {
            tokio::spawn(link::serve::serve(app.clone(), conn));
            return Ok(None);
        }
        (SCHEMA_VERSION, "machine") => {
            tokio::spawn(link::hub::command(app.clone(), m.payload, conn));
            return Ok(None);
        }
        (v, kind) => bail!("unsupported message: version {v}, type {kind}"),
    }
    let all = adapter::all();
    let harness = all.iter().find(|h| h.id() == m.harness);
    let asks = harness.and_then(|h| h.asks(&m.payload)).map(str::to_owned);
    if let Some(session) = &asks {
        requests.arrived(session);
    }
    if let (true, Some(session)) = (m.payload["hook_event_name"] == "PreToolUse", m.payload["session_id"].as_str()) {
        requests.called(session);
    }
    let waits = m.payload["hook_event_name"] == "PermissionRequest" && harness.is_some_and(|h| h.capabilities().approve);
    let named = reads.named(&crate::ingest::named_files(&m.harness, &m.payload, home), m.ts);
    Ok(Some(Received { message: m, named, asks, conn: waits.then_some(conn) }))
}

pub fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

impl App {
    pub fn store(&self) -> MutexGuard<'_, Store> {
        // A panic while holding the lock cannot leave a transaction half done: SQLite rolls it back.
        self.store.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn ingest(&self) -> MutexGuard<'_, Ingest> {
        self.ingest.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Changes the rules for every agent's next action, and for what is waiting now. Nothing is saved if it fails.
    /// Returns what they were, for undoing it.
    pub fn change_rules(&self, change: impl FnOnce(&mut Rulesets) -> Result<()>) -> Result<Rulesets> {
        let mut ingest = self.ingest(); // always locked before the store
        let store = self.store();
        let before = rulesets(&store)?;
        let mut sets = before.clone();
        change(&mut sets)?;
        let old = std::mem::replace(&mut ingest.rules, Rules::load(&self.rules_file, sets.changes(), &self.home)?);
        let done = store.atomic(|| {
            store.set("rules", &serde_json::to_string(&sets)?)?;
            ingest.recheck(&store)
        });
        match done {
            Ok(critical) => {
                self.announce_open(&store, &critical)?;
                self.links.decided();
                let _ = self.updates.send(json!({"type": "change", "session_id": null}));
                Ok(before)
            }
            Err(e) => {
                ingest.rules = old;
                Err(e)
            }
        }
    }

    /// Tells open pages about new critical requests.
    fn announce(&self, store: &Store, critical: impl IntoIterator<Item = i64>) -> Result<()> {
        for id in critical {
            if let Some(e) = store.event(id)? {
                let _ = self.updates.send(json!({"type": "critical", "event_id": id, "session_id": e.session_id, "summary": e.summary, "why": e.risk.rules.first().map(|r| &r.why)}));
            }
        }
        Ok(())
    }

    /// The same, for those that still wait for me.
    pub fn announce_open(&self, store: &Store, critical: &[i64]) -> Result<()> {
        if critical.is_empty() {
            return Ok(());
        }
        let shown = views::inbox(store, now())?.items;
        self.announce(store, critical.iter().copied().filter(|id| shown.iter().any(|i| i.event["id"] == *id)))
    }

    /// Whether I can open a session's terminal from here.
    pub fn has_terminal(&self, session: &str) -> Result<bool> {
        let Some(machine) = link::split(session).0 else { return Ok(self.pane(session)?.is_some()) };
        let store = self.store();
        Ok(self.links.up(machine) && store.pane_there(session)?.is_some() && !views::ended(&store, session)?)
    }

    /// The pane of a session on this machine that still runs. Each pane belongs to the session that last reported from it.
    pub fn pane(&self, session: &str) -> Result<Option<Pane>> {
        let store = self.store();
        if views::ended(&store, session)? {
            return Ok(None);
        }
        Ok(store.pane(session)?.as_deref().and_then(terminal::parse))
    }

    pub fn typed(&self, session: &str, ts: i64) {
        self.typed.lock().unwrap_or_else(|e| e.into_inner()).insert(session.to_owned(), ts);
    }

    fn message(self: &Arc<Self>, received: Received) -> Result<()> {
        let Received { message: m, named, asks, conn } = received;
        let mut ingest = self.ingest();
        let mut store = self.store();
        let waits = conn.map(|c| (c, m.payload.clone()));
        let out = ingest.payload(&mut store, &m.harness, m.ts, m.payload);
        // Also after an error, or the terminal would stay locked.
        if let Some(session) = asks.as_ref().or(out.as_ref().ok().and_then(|o| o.session_id.as_ref())) {
            self.requests.recorded(&store, session, asks.is_some())?;
        }
        let out = out?;
        self.requests.release(&out.resolved);
        if let Some(session) = &out.session_id {
            if let Some(pane) = terminal::from_message(m.pane)
                && store.set_pane(session, &serde_json::to_string(&pane)?)?
            {
                spawns::join(&store, m.ts)?;
            }
            // I sent this prompt from the page.
            let typed = if out.prompted { self.typed.lock().unwrap_or_else(|e| e.into_inner()).remove(session) } else { None };
            if let Some(ts) = typed {
                store.set_session(session, "reviewed", ts)?;
            }
            if let (Some(id), Some((conn, payload))) = (out.asked, waits) {
                requests::hold(self, id, session.clone(), m.harness.clone(), payload, conn);
            }
        }
        self.look(out.looks, named);
        if let (Some(session), true) = (&out.session_id, out.user_acted) {
            attention::acted(&store, session, m.ts)?;
        }
        self.announce(&store, out.critical)?;
        let _ = self.updates.send(json!({"type": "change", "session_id": out.session_id}));
        if let Some(from) = out.follow {
            let mut all = self.following.lock().unwrap_or_else(|e| e.into_inner());
            all.entry(from.path.clone()).or_insert_with(|| Follow { harness: m.harness.clone(), from, read_to: 0, grew: now() });
        }
        if out.ask_herdr {
            let app = self.clone();
            tokio::task::spawn_blocking(move || {
                if let Err(e) = app.ask_herdr() {
                    eprintln!("sb: could not find out where an agent was started: {e:#}");
                }
            });
        }
        for from in out.transcripts {
            let (app, harness) = (self.clone(), m.harness.clone());
            tokio::spawn(async move {
                // The harness writes the transcript slightly after the hook runs.
                tokio::time::sleep(Duration::from_millis(800)).await;
                let _ = tokio::task::spawn_blocking(move || {
                    if let Err(e) = app.transcript(&harness, &from) {
                        eprintln!("sb: transcript {}: {e:#}", from.path);
                    }
                })
                .await;
            });
        }
        Ok(())
    }

    /// Finds out which machines agents meant by names that only herdr knows, and joins what they started there.
    fn ask_herdr(&self) -> Result<()> {
        let labels = spawns::unasked(&self.store())?;
        let targets = spawns::targets(&terminal::program("herdr"), &labels);
        let store = self.store();
        spawns::found(&store, &targets)?;
        spawns::join(&store, now())?;
        let _ = self.updates.send(json!({"type": "change", "session_id": null})); // a hub needs it too
        Ok(())
    }

    /// Passes looks on to their thread. `named` holds the files of the call they are about.
    fn look(&self, looks: Vec<Look>, mut named: Named) {
        for look in looks {
            let _ = self.looks.send(match look {
                Look::Start(call) => Job::Start(call, std::mem::take(&mut named)),
                Look::End { session, call, ts, raw } => Job::End { after: std::mem::take(&mut named), session, call, ts, raw },
                other => Job::Other(other),
            });
        }
    }

    /// Does one job, and records what it finds.
    fn changed(&self, tracker: &mut Tracker, job: Job) -> Result<()> {
        let (session, calls, ts, raw, reported) = match job {
            Job::Start(call, named) => {
                tracker.start(call, named);
                return Ok(());
            }
            Job::End { session, call, after, ts, raw } => (session, vec![(call, after)], ts, raw, true),
            Job::Other(Look::Stopped { session, agent, ts, raw }) => {
                let calls = tracker.open(&session, &agent).into_iter().map(|c| (c, Named::default())).collect();
                (session, calls, ts, raw, false)
            }
            Job::Other(Look::Drop { session, call }) => {
                tracker.cancel(&session, &call);
                return Ok(());
            }
            Job::Other(Look::Turn { root, ts }) => {
                tracker.turn(&root, ts);
                return Ok(());
            }
            Job::Other(_) => return Ok(()),
        };
        for (call, after) in calls {
            let Some((start, found, more)) = tracker.end(&session, &call, after, ts, reported) else { continue };
            if changes::record(&self.store(), start, ts, raw, found, more)? {
                let _ = self.updates.send(json!({"type": "change", "session_id": session}));
            }
        }
        Ok(())
    }

    fn transcript(&self, harness: &str, from: &Source) -> Result<()> {
        self.read_transcript(harness, from, 0)?;
        if from.agent_id.is_none() && self.store().setting("archive_all")?.as_deref() == Some("1") {
            self.archive(&from.session_id, true)?;
        }
        let _ = self.updates.send(json!({"type": "change", "session_id": from.session_id}));
        Ok(())
    }

    /// Reads a transcript from a position, and returns where its last whole line ended.
    fn read_transcript(&self, harness: &str, from: &Source, start: u64) -> Result<u64> {
        if !from.path.ends_with(".jsonl") {
            bail!("not a transcript");
        }
        let mut f = std::fs::File::open(&from.path)?;
        let start = start.max(f.metadata()?.len().saturating_sub(TRANSCRIPT_TAIL));
        f.seek(SeekFrom::Start(start))?;
        let mut buf = vec![];
        f.read_to_end(&mut buf)?;
        let whole = buf.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
        let mut ingest = self.ingest();
        let out = ingest.transcript(&self.store(), harness, from, &String::from_utf8_lossy(&buf))?;
        self.look(out.looks, Named::default());
        Ok(start + whole as u64)
    }

    /// Reads what was added to the watched transcripts.
    fn follow(&self) {
        let due: Vec<(String, Source, u64)> = {
            let mut all = self.following.lock().unwrap_or_else(|e| e.into_inner());
            all.retain(|_, f| now() - f.grew < FOLLOW_FOR);
            all.values().map(|f| (f.harness.clone(), f.from.clone(), f.read_to)).collect()
        };
        for (harness, from, read_to) in due {
            if std::fs::metadata(&from.path).map_or(0, |m| m.len()) <= read_to {
                continue;
            }
            match self.read_transcript(&harness, &from, read_to) {
                Ok(end) => {
                    if end == read_to {
                        continue; // only part of a line so far
                    }
                    if let Some(f) = self.following.lock().unwrap_or_else(|e| e.into_inner()).get_mut(&from.path) {
                        (f.read_to, f.grew) = (end, now());
                    }
                    let _ = self.updates.send(json!({"type": "change", "session_id": from.session_id}));
                }
                Err(e) => eprintln!("sb: transcript {}: {e:#}", from.path),
            }
        }
    }

    /// What was said in a session, from the harness's own transcript. None if there is no such session.
    pub fn conversation(&self, session: &str) -> Result<Option<Conversation>> {
        let last = self.store().events("id = (SELECT MAX(id) FROM events WHERE session_id = ? AND agent_id IS NULL)", &[&session])?.pop();
        let Some(last) = last else { return Ok(None) };
        let Some(raw) = self.store().raw(last.raw_ref)? else { return Ok(None) };
        let all = crate::adapter::all();
        let harness = all.iter().find(|h| h.id() == last.harness).context("unknown harness")?;
        let raw: Value = serde_json::from_str(&raw)?;
        let path = harness.transcript_path(&raw);
        // Read without holding the store, since a long conversation is a large file.
        let text = path.and_then(|p| std::fs::read(p).ok()).unwrap_or_default();
        let messages = harness.conversation(&String::from_utf8_lossy(&text));
        Ok(Some(Conversation { transcript: path.map(str::to_owned), messages }))
    }

    /// Saves a conversation to the archive. None if there is no transcript to save.
    pub fn archive(&self, session: &str, auto: bool) -> Result<Option<i64>> {
        let Some(said) = self.conversation(session)? else { return Ok(None) };
        self.save(session, said, auto)
    }

    pub fn save(&self, session: &str, said: Conversation, auto: bool) -> Result<Option<i64>> {
        let store = self.store();
        if said.messages.is_empty() {
            return if auto { Ok(None) } else { archive::put_back(&store, session) };
        }
        let last = store.events("id = (SELECT MAX(id) FROM events WHERE session_id = ? AND agent_id IS NULL)", &[&session])?.pop();
        let Some(last) = last else { return Ok(None) };
        let cwd = views::start_dir(&store, session)?;
        let from = archive::Source { session, project: last.project.as_deref(), harness: Some(&last.harness), cwd, transcript: said.transcript.as_deref() };
        archive::save(&store, &from, &said.messages, auto, now())
    }

    /// Announces a break when one starts and something is waiting for it.
    fn tick(&self) -> Result<()> {
        let (store, now) = (self.store(), now());
        let a = attention::load(&store, now)?;
        if !a.on_break {
            return Ok(());
        }
        let waiting = views::inbox(&store, now)?.items.iter().filter(|i| i.kind != "finished").count();
        if attention::announce_break(&store, waiting, now)? {
            let _ = self.updates.send(json!({"type": "break", "waiting": waiting}));
        }
        Ok(())
    }
}

pub fn rulesets(store: &Store) -> Result<Rulesets> {
    Rulesets::read(store.setting("rules")?.as_deref())
}

pub fn run(paths: &Paths, port: u16) -> Result<()> {
    paths.create()?;
    // Everything the daemon creates, including SQLite's side files, is private to the user.
    unsafe extern "C" {
        fn umask(mask: ModeT) -> ModeT;
    }
    unsafe { umask(0o077) };
    let home = paths::home().context("HOME is not set")?;
    tokio::runtime::Builder::new_multi_thread().enable_all().build()?.block_on(serve(paths, port, home))
}

async fn serve(paths: &Paths, port: u16, home: PathBuf) -> Result<()> {
    let sock = paths.socket();
    if UnixStream::connect(&sock).await.is_ok() {
        bail!("already running. Open the page with: sb open");
    }
    let web = TcpListener::bind(("127.0.0.1", port)).await.with_context(|| format!("port {port}"))?;
    let port = web.local_addr()?.port();
    let store = Store::open(&paths.db(), paths.secret("host_id")?)?;
    let rules = Rules::load(&paths.rules(), rulesets(&store)?.changes(), &home)?;
    let requests = Requests::default();
    requests.load(&store)?;
    let (looks, jobs) = mpsc::channel();
    let app = Arc::new(App {
        store: Mutex::new(store),
        ingest: Mutex::new(Ingest::new(rules, home.clone())),
        following: Mutex::default(),
        looks,
        updates: broadcast::channel(256).0,
        requests,
        links: link::hub::Links::default(),
        typed: Mutex::default(),
        token: paths.secret("token")?,
        port,
        rules_file: paths.rules(),
        home,
    });
    let _ = std::fs::remove_file(&sock); // left behind by a crash
    let events = UnixListener::bind(&sock)?;
    paths::write_private(&paths.port(), port.to_string().as_bytes())?;
    paths::write_private(&paths.pid(), std::process::id().to_string().as_bytes())?;
    println!("Switchboard is running. Open the page with: sb open"); // without the token, since this is logged

    let mut tracker = Tracker::default();
    let seen = tracker.reads.clone();
    let looker = app.clone();
    std::thread::spawn(move || {
        for job in jobs {
            if let Err(e) = looker.changed(&mut tracker, job) {
                eprintln!("sb: could not record what a call changed: {e:#}");
            }
        }
    });
    let ticker = app.clone();
    tokio::spawn(async move {
        let mut every = tokio::time::interval(Duration::from_secs(5));
        loop {
            every.tick().await;
            let app = ticker.clone();
            let _ = tokio::task::spawn_blocking(move || app.follow()).await;
            if let Err(e) = ticker.tick() {
                eprintln!("sb: {e:#}");
            }
        }
    });
    let cleaner = app.clone();
    tokio::spawn(async move {
        let mut every = tokio::time::interval(Duration::from_secs(3600));
        loop {
            every.tick().await;
            let app = cleaner.clone();
            let done = tokio::task::spawn_blocking(move || {
                let moved = trash::put_inactive(&app.store(), now())?;
                if moved > 0 {
                    let _ = app.updates.send(json!({"type": "change", "session_id": null}));
                }
                trash::purge(&app.store(), now())
            });
            if let Ok(Err(e)) = done.await {
                eprintln!("sb: could not tidy the trash: {e:#}");
            }
        }
    });
    let (send, mut messages) = tokio::sync::mpsc::channel(64);
    let receiver = app.clone();
    tokio::spawn(async move {
        loop {
            match events.accept().await {
                Ok((conn, _)) => {
                    let (app, seen) = (receiver.clone(), seen.clone());
                    let reading = tokio::spawn(async move { receive(conn, &app, &seen).await });
                    if send.send(reading).await.is_err() {
                        return;
                    }
                }
                Err(e) => {
                    eprintln!("sb: socket: {e}");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }
        }
    });
    let receiver = app.clone();
    tokio::spawn(async move {
        // Each is read as soon as it arrives, because its agent waits for that, and a request locks typing. They are
        // then handled in order. Otherwise a call could end before it started.
        while let Some(reading) = messages.recv().await {
            let Ok(message) = reading.await else { continue };
            let app = receiver.clone();
            let done = tokio::task::spawn_blocking(move || match message? {
                Some(received) => app.message(received),
                None => Ok(()),
            });
            if let Ok(Err(e)) = done.await {
                eprintln!("sb: dropped an event: {e:#}");
            }
        }
    });

    link::hub::start(&app)?;

    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    // Open UI streams never end on their own, so stop without waiting for them.
    tokio::select! {
        // Keys and their echo are tiny packets, which must not wait for more.
        r = axum::serve(web.tap_io(|s| drop(s.set_nodelay(true))), api::router(app)) => r?,
        _ = tokio::signal::ctrl_c() => {}
        _ = term.recv() => {}
    }
    let _ = std::fs::remove_file(&sock);
    let _ = std::fs::remove_file(paths.pid());
    Ok(())
}
