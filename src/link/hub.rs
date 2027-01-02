//! The hub's side of a link: keeps one SSH connection per machine, and says what is wrong if there is none.
use super::copy::{self, Machine};
use super::{Ask, BEAT, Down, FromTerminal, Hello, NO_DAEMON, PROTOCOL, SILENCE, ToTerminal, Up, WINDOW, line, lines, prefix};
use crate::adapter::Answer;
use crate::daemon::{App, Conversation, now, rulesets};
use crate::event::SCHEMA_VERSION;
use crate::requests::Refused;
use crate::store::Store;
use crate::terminal::{self, program};
use crate::{archive, views};
use anyhow::{Context, Result, bail};
use axum::extract::ws::{Message, WebSocket};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::convert::Infallible;
use std::process::{ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, oneshot};
use tokio::task::AbortHandle;
use tokio::time::{Instant, timeout};

/// A plain command over SSH gets a short PATH, without the places where `sb` is usually installed.
const THERE: &str = r#"exec sh -c 'PATH="$PATH:$HOME/.cargo/bin:$HOME/.local/bin"; command -v sb >/dev/null || exit 127; exec sb link'"#;
const SSH: [&str; 14] = [
    "-T",
    // Never ask for a password: there is nobody to answer.
    "-o", "BatchMode=yes", "-o", "ConnectTimeout=10", "-o", "ServerAliveInterval=10", "-o", "ServerAliveCountMax=3",
    // My settings for this machine can hold things that are meant for when I log in myself.
    "-o", "ClearAllForwardings=yes", "-o", "RemoteCommand=none", "--",
];
/// Between two tries. Twice as long after each that failed.
const RETRY: (Duration, Duration) = (Duration::from_millis(500), Duration::from_secs(30));
/// For what will not go away by itself. Failed logins in a row can also get me locked out.
const RETRY_SLOW: Duration = Duration::from_secs(300);
/// How long `sb machine add` waits to say how it went.
const FIRST_TRY: Duration = Duration::from_secs(25);
const ANSWER: Duration = Duration::from_secs(20);

/// How a link is.
#[derive(Debug, Clone, Copy, PartialEq)]
enum State {
    Connecting,
    Connected,
    Offline,
    /// SSH wants something from me, such as a password or a yes to a new host key.
    Login,
    /// `sb` is not installed there.
    Missing,
    /// The daemon is not running there.
    Stopped,
    /// One of the two is too old for the other.
    Outdated,
    Refused,
}

/// Why a link ended.
#[derive(Debug)]
struct Lost(State, String);

impl<E: Into<anyhow::Error>> From<E> for Lost {
    fn from(e: E) -> Self {
        Lost(State::Offline, format!("{:#}", e.into()))
    }
}

pub enum Unanswered {
    /// The machine cannot be reached.
    Away,
    /// It can, but does not have it.
    No(String),
}

type Reply = oneshot::Sender<Result<Value, String>>;

/// What the task that holds the connection does for others.
enum Job {
    /// And when it was asked.
    Ask(Ask, Instant, Reply),
    /// Opens a terminal. What it shows goes to the page through this.
    Open { id: u64, session: String, cols: u16, rows: u16, page: mpsc::Sender<FromTerminal> },
    Terminal(u64, ToTerminal),
}

struct Link {
    state: State,
    why: String,
    /// Once it has answered.
    machine: Option<i64>,
    /// How far its clock is ahead, in milliseconds.
    ahead: i64,
    jobs: Option<mpsc::Sender<Job>>,
    /// The requests there that I can answer, with the ids they have there.
    answerable: Vec<i64>,
    /// Tells it that I decided something that counts there too.
    decided: Arc<tokio::sync::Notify>,
    task: AbortHandle,
}

/// By the name that SSH knows the machine by.
#[derive(Default)]
pub struct Links(Mutex<HashMap<String, Link>>);

impl Links {
    fn all(&self) -> MutexGuard<'_, HashMap<String, Link>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn set(&self, ssh: &str, change: impl FnOnce(&mut Link)) {
        if let Some(l) = self.all().get_mut(ssh) {
            change(l);
        }
    }

    fn jobs(&self, machine: i64) -> Option<mpsc::Sender<Job>> {
        self.all().values().find(|l| l.machine == Some(machine)).and_then(|l| l.jobs.clone())
    }

    pub fn up(&self, machine: i64) -> bool {
        self.all().values().any(|l| l.machine == Some(machine) && l.state == State::Connected)
    }

    /// Passes on my rules, which apply on every machine, and what I reviewed, deleted, restored or archived.
    pub fn decided(&self) {
        for l in self.all().values() {
            l.decided.notify_one();
        }
    }

    /// Gets something that stays on a machine until I look at it.
    pub async fn ask(&self, machine: i64, what: Ask) -> Result<Value, Unanswered> {
        let Some(jobs) = self.jobs(machine) else { return Err(Unanswered::Away) };
        let (send, answer) = oneshot::channel();
        let asked = timeout(ANSWER, async {
            jobs.send(Job::Ask(what, Instant::now(), send)).await.ok()?;
            answer.await.ok()
        });
        match asked.await {
            Ok(Some(Ok(value))) => Ok(value),
            Ok(Some(Err(why))) => Err(Unanswered::No(why)),
            _ => Err(Unanswered::Away),
        }
    }

    /// Requests on other machines that I can answer, by their ids here.
    pub fn answerable(&self, store: &Store) -> Result<Vec<i64>> {
        let all: Vec<(i64, Vec<i64>)> = self.all().values().filter(|l| l.state == State::Connected).filter_map(|l| Some((l.machine?, l.answerable.clone()))).collect();
        let mut out = vec![];
        for (machine, ids) in all {
            out.extend(copy::locals(store, machine, &ids)?);
        }
        Ok(out)
    }

    /// Gives my answer to the machine where the request waits. Sent once: if the link drops, I answer again or not at all.
    pub async fn answer(&self, app: &App, machine: i64, event: i64, answer: Answer) -> Result<Result<(), Refused>> {
        let name = named(&app.store(), machine)?;
        if !self.up(machine) {
            return Ok(Err(Refused::Away(format!("{name} is not connected, so this cannot be answered from here. The agent's own prompt is still open there."))));
        }
        match self.ask(machine, Ask::Answer { event, at: 0, answer }).await {
            Ok(said) => Ok(serde_json::from_value(said)?),
            Err(Unanswered::No(why)) => Ok(Err(Refused::Away(format!("{name} could not use your answer: {why}.")))),
            Err(Unanswered::Away) => Ok(Err(Refused::Away(format!("The connection to {name} was lost before it confirmed your answer. If the answer arrived, it shows here once {name} is back.")))),
        }
    }
}

/// Connects the page to a terminal on another machine, which does all the checks.
pub async fn terminal(app: Arc<App>, machine: i64, session: String, cols: u16, rows: u16, mut page: WebSocket) {
    use terminal::Page;
    if let Err(why) = relay(&app, machine, session, cols, rows, &mut page).await {
        let name = named(&app.store(), machine).unwrap_or_default();
        let _ = Page::send(&mut page, Message::text(json!({"closed": format!("{name} {why}")}).to_string())).await;
    }
    page.close().await;
}

/// Ends with a reason, unless the machine has told the page itself or the page is gone.
async fn relay(app: &App, machine: i64, session: String, cols: u16, rows: u16, page: &mut WebSocket) -> Result<(), &'static str> {
    use terminal::Page;
    const LOST: &str = "is no longer connected.";
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let jobs = app.links.jobs(machine).ok_or("is not connected.")?;
    let (send, mut shown) = mpsc::channel(WINDOW + 1); // the last one only says that it is over
    jobs.send(Job::Open { id, session, cols, rows, page: send }).await.map_err(|_| LOST)?;
    let tell = async |what| jobs.send(Job::Terminal(id, what)).await.map_err(|_| LOST);
    loop {
        tokio::select! {
            what = shown.recv() => {
                let message = match what.ok_or(LOST)? {
                    FromTerminal::Screen(screen) => Message::binary(STANDARD.decode(screen).unwrap_or_default()),
                    FromTerminal::Text(text) => Message::text(text),
                    FromTerminal::Closed => return Ok(()),
                };
                if Page::send(page, message).await.is_err() {
                    return tell(ToTerminal::Close).await;
                }
                tell(ToTerminal::Seen).await?;
            }
            message = page.next() => match message {
                None | Some(Message::Close(_)) => return tell(ToTerminal::Close).await,
                Some(Message::Binary(keys)) => tell(ToTerminal::Keys(STANDARD.encode(keys))).await?,
                Some(Message::Text(text)) => tell(ToTerminal::Text(text.to_string())).await?,
                Some(_) => {}
            },
        }
    }
}

/// Connects every machine I chose.
pub fn start(app: &Arc<App>) -> Result<()> {
    let all = copy::machines(&app.store())?;
    for m in all.into_iter().filter(|m| m.connect) {
        connect(app, m.ssh);
    }
    Ok(())
}

fn connect(app: &Arc<App>, ssh: String) {
    let decided = Arc::new(tokio::sync::Notify::new());
    let mut all = app.links.all(); // until it is in there, its task cannot say anything
    let task = tokio::spawn(keep(app.clone(), ssh.clone(), decided.clone())).abort_handle();
    let link = Link { state: State::Connecting, why: String::new(), machine: None, ahead: 0, jobs: None, answerable: vec![], decided, task };
    if let Some(old) = all.insert(ssh, link) {
        old.task.abort(); // which ends its ssh too
    }
}

/// Connects again and again until I remove the machine.
async fn keep(app: Arc<App>, ssh: String, decided: Arc<tokio::sync::Notify>) {
    let mut wait = RETRY.0;
    loop {
        let (began, mut moved) = (Instant::now(), false);
        let Err(Lost(state, why)) = run(&app, &ssh, &decided, &mut moved).await;
        let mut lost = None;
        app.links.set(&ssh, |l| {
            lost = l.machine.filter(|_| l.state == State::Connected);
            (l.state, l.why, l.jobs, l.answerable) = (state, why, None, vec![]);
        });
        if let Some(machine) = lost {
            if let Err(e) = app.store().exec("UPDATE machines SET seen = ?2 WHERE id = ?1", &[&machine, &now()]) {
                eprintln!("sb: link to {ssh}: {e:#}");
            }
            let _ = app.updates.send(json!({"type": "change", "session_id": null}));
        }
        // One that always breaks at the same point must not be tried all the time.
        wait = match state {
            State::Offline if moved || began.elapsed() > RETRY.1 => RETRY.0,
            State::Offline => (wait * 2).min(RETRY.1),
            _ => RETRY_SLOW,
        };
        tokio::time::sleep(wait).await;
    }
}

/// One connection, from start to end. It only ever ends with a reason. `moved` says whether anything was copied.
async fn run(app: &Arc<App>, ssh: &str, decided: &tokio::sync::Notify, moved: &mut bool) -> Result<Infallible, Lost> {
    // Another program can be used instead of ssh, as with GIT_SSH.
    let with = std::env::var_os("SB_SSH").map_or_else(|| program("ssh"), Into::into);
    let mut child = Command::new(with).args(SSH).args([ssh, THERE]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true).spawn().context("ssh did not start")?;
    let (Some(mut to), Some(from), Some(mut err)) = (child.stdin.take(), child.stdout.take(), child.stderr.take()) else { return Err(anyhow::anyhow!("no pipes").into()) };
    let errors = Arc::new(Mutex::new(String::new()));
    let said = errors.clone();
    tokio::spawn(async move {
        let mut buf = [0; 1024];
        while let Ok(n @ 1..) = err.read(&mut buf).await {
            let mut all = said.lock().unwrap_or_else(|e| e.into_inner());
            if all.len() < 8192 {
                all.push_str(&String::from_utf8_lossy(&buf[..n]));
            }
        }
    });
    let mut from = lines(from);
    let first = format!("{{\"v\":{SCHEMA_VERSION},\"type\":\"link\"}}\0");
    let _ = to.write_all(first.as_bytes()).await; // if this fails, its exit says why
    let Ok(hello) = timeout(SILENCE, greeting(&mut from)).await else {
        let said = errors.lock().unwrap_or_else(|e| e.into_inner()).clone();
        // Tailscale, for example, can want me to confirm the login in a browser.
        let login = said.contains("authenticate");
        return Err(Lost(if login { State::Login } else { State::Offline }, if login { brief(&said) } else { "it did not answer".into() }));
    };
    let Some(hello) = hello else { return Err(ended(&mut child, &errors).await) };
    if hello.protocol != PROTOCOL {
        let which = if hello.protocol < PROTOCOL { "there" } else { "here" };
        // Two builds of one version can differ too, and then the numbers would only confuse.
        let versions = if hello.sb == env!("CARGO_PKG_VERSION") { String::new() } else { format!(" ({} there, {} here)", hello.sb, env!("CARGO_PKG_VERSION")) };
        return Err(Lost(State::Outdated, format!("sb is too old {which}{versions}")));
    }
    if [&hello.host, &hello.feed].iter().any(|id| id.len() < 32 || id.len() > 64 || !id.bytes().all(|b| b.is_ascii_hexdigit())) {
        return Err(Lost(State::Outdated, "it did not say which machine it is".into()));
    }
    let machine = match copy::identify(&app.store(), ssh, &hello.host, &hello.feed, hello.last)? {
        Ok(m) => m,
        Err(why) => return Err(Lost(State::Refused, why)),
    };
    to.write_all(&decisions(app, machine.id)?).await?;
    to.write_all(&line(&Down::From(machine.copied))).await?;
    let (jobs, mut asked) = mpsc::channel::<Job>(64);
    app.links.set(ssh, |l| (l.state, l.why, l.machine, l.ahead, l.jobs) = (State::Connected, String::new(), Some(machine.id), hello.now - now(), Some(jobs)));
    tokio::spawn(save_there(app.clone(), machine.id));
    let _ = app.updates.send(json!({"type": "change", "session_id": null}));

    let mut waiting: HashMap<u64, Reply> = HashMap::new();
    let mut pages: HashMap<u64, mpsc::Sender<FromTerminal>> = HashMap::new();
    let mut next = 0;
    let mut heard = Instant::now();
    // What time it last was there, and when I heard that.
    let mut clock = (hello.now, heard);
    let mut beat = tokio::time::interval(BEAT);
    loop {
        tokio::select! {
            message = from.recv() => {
                let Some(message) = message else { return Err(ended(&mut child, &errors).await) };
                heard = Instant::now();
                match serde_json::from_slice(&message).map_err(|_| Lost(State::Outdated, "it sent something unknown".into()))? {
                    Up::Rows { rows, upto } => {
                        let (app, machine) = (app.clone(), machine.clone());
                        let id = machine.id;
                        let saved = tokio::task::spawn_blocking({ let app = app.clone(); move || take(&app, &machine, rows, upto) }).await??;
                        if saved {
                            tokio::spawn(save_there(app, id));
                        }
                        *moved = true;
                    }
                    Up::Reply { id, value, error } => {
                        if let Some(answer) = waiting.remove(&id) {
                            let _ = answer.send(value.ok_or_else(|| error.unwrap_or_else(|| "its machine has no answer".into())));
                        }
                    }
                    Up::Answerable(ids) => {
                        app.links.set(ssh, |l| l.answerable = ids);
                        let _ = app.updates.send(json!({"type": "change", "session_id": null}));
                    }
                    Up::Terminal { id, what } => {
                        let over = matches!(what, FromTerminal::Closed);
                        // The machine stops in time, so a full one can only mean that it does not keep to the rules.
                        let gone = pages.get(&id).is_some_and(|p| p.try_send(what).is_err());
                        if over || gone {
                            pages.remove(&id);
                        }
                        if gone {
                            to.write_all(&line(&Down::Terminal { id, what: ToTerminal::Close })).await?;
                        }
                    }
                    Up::Beat(now) => clock = (now, heard),
                    Up::Hello(_) => {}
                }
            }
            Some(job) = asked.recv() => {
                let message = match job {
                    Job::Ask(mut what, asked, answer) => {
                        if let Ask::Answer { at, .. } = &mut what {
                            *at = clock.0 + clock.1.elapsed().as_millis() as i64 - asked.elapsed().as_millis() as i64;
                        }
                        next += 1;
                        waiting.retain(|_, a| !a.is_closed()); // nobody waits for those any more
                        waiting.insert(next, answer);
                        Down::Ask { id: next, what }
                    }
                    Job::Open { id, session, cols, rows, page } => {
                        pages.insert(id, page);
                        Down::Terminal { id, what: ToTerminal::Open { session, cols, rows } }
                    }
                    Job::Terminal(id, what) => {
                        if matches!(what, ToTerminal::Close) {
                            pages.remove(&id);
                        }
                        Down::Terminal { id, what }
                    }
                };
                to.write_all(&line(&message)).await?;
            }
            _ = decided.notified() => to.write_all(&decisions(app, machine.id)?).await?,
            _ = beat.tick() => {
                if heard.elapsed() > SILENCE {
                    return Err(Lost(State::Offline, "it went silent".into()));
                }
                to.write_all(&line(&Down::Beat)).await?;
            }
        }
    }
}

/// What I decided here that counts on a machine too. All of it each time, so nothing is lost while the link is down.
fn decisions(app: &App, machine: i64) -> Result<Vec<u8>> {
    let store = app.store();
    let mut out = line(&Down::Rules(serde_json::to_value(rulesets(&store)?)?));
    out.extend(line(&Down::Reviewed(copy::reviewed(&store, machine)?)));
    out.extend(line(&Down::Choices(copy::choices(&store, machine)?)));
    Ok(out)
}

/// Saves the conversations that I saved to the Archive there. They come over the link, so this is tried again with the
/// next connection if it fails.
async fn save_there(app: Arc<App>, machine: i64) {
    let due = |app: &App| copy::to_save(&app.store(), machine).unwrap_or_default();
    for there in due(&app) {
        let Ok(sent) = app.links.ask(machine, Ask::Conversation(there.clone())).await else { continue };
        let messages = archive::received(&sent);
        if messages.is_empty() || !due(&app).contains(&there) {
            continue; // nothing to save, or I took it out meanwhile
        }
        let a = app.clone();
        let saved = tokio::task::spawn_blocking(move || a.save(&(prefix(machine) + &there), Conversation { transcript: None, messages }, false));
        if let Ok(Err(e)) = saved.await {
            eprintln!("sb: could not save a conversation from another machine: {e:#}");
        }
        let _ = app.updates.send(json!({"type": "change", "session_id": null}));
    }
}

/// Copies what a machine sent, and tells open pages. True if I saved something to the Archive there.
fn take(app: &App, machine: &Machine, rows: Vec<Value>, upto: i64) -> Result<bool> {
    let store = app.store();
    let new = copy::rows(&store, machine, rows, upto, now())?;
    app.announce_open(&store, &new.critical)?;
    let _ = app.updates.send(json!({"type": "change", "session_id": null}));
    Ok(new.saved)
}

/// The first message. What a login prints before it is skipped.
async fn greeting(from: &mut mpsc::Receiver<Vec<u8>>) -> Option<Hello> {
    for _ in 0..200 {
        if let Ok(Up::Hello(hello)) = serde_json::from_slice(&from.recv().await?) {
            return Some(hello);
        }
    }
    None
}

/// What the end of ssh says about the reason.
async fn ended(child: &mut Child, errors: &Mutex<String>) -> Lost {
    let status = timeout(Duration::from_secs(5), child.wait()).await.ok().and_then(Result::ok);
    tokio::time::sleep(Duration::from_millis(50)).await; // its last words arrive separately
    reason(status.as_ref().and_then(ExitStatus::code), &errors.lock().unwrap_or_else(|e| e.into_inner()))
}

/// ssh passes on how `sb link` ended, and ends with 255 if it failed itself.
fn reason(code: Option<i32>, said: &str) -> Lost {
    let login = ["Permission denied", "Host key verification failed", "REMOTE HOST IDENTIFICATION", "Too many authentication failures"];
    match code {
        Some(127) => Lost(State::Missing, "sb is not installed there".into()),
        Some(NO_DAEMON) => Lost(State::Stopped, "the daemon is not running there".into()),
        Some(2) if said.contains("unrecognized subcommand") => Lost(State::Outdated, "sb is too old there".into()),
        Some(0) => Lost(State::Offline, "its daemon ended the link".into()),
        _ if login.iter().any(|l| said.contains(l)) => Lost(State::Login, brief(said)),
        _ => Lost(State::Offline, Some(brief(said)).filter(|s| !s.is_empty()).unwrap_or_else(|| "the connection was lost".into())),
    }
}

/// The last line, which holds the reason. It comes from the other side, so nothing in it may reach the terminal as more than text.
fn brief(said: &str) -> String {
    let last = said.lines().map(str::trim).rfind(|l| !l.is_empty()).unwrap_or_default().trim_end_matches('.');
    last.chars().filter(|c| !c.is_control()).take(200).collect()
}

// ---------- what the page and the commands show ----------

/// The name of this machine, without its domain.
static HERE: LazyLock<String> = LazyLock::new(|| {
    let out = std::process::Command::new("uname").arg("-n").output().map(|o| o.stdout).unwrap_or_default();
    Some(String::from_utf8_lossy(&out).trim().split('.').next().unwrap_or_default().to_owned()).filter(|n| !n.is_empty()).unwrap_or_else(|| "this machine".into())
});

pub fn here() -> &'static str {
    &HERE
}

/// A machine's name without the user in front.
fn name(ssh: &str) -> &str {
    ssh.rsplit_once('@').map_or(ssh, |x| x.1)
}

/// Every machine that I connected, this one first, and those whose sessions are still kept here. `key` is what the ids of
/// its sessions start with, if it ever answered. `listed` says whether the panel shows it.
pub fn shown(app: &App, store: &Store) -> Result<Vec<Value>> {
    let links = app.links.all();
    let mut out = vec![json!({"key": "", "ssh": "", "name": *HERE, "up": true, "state": "connected", "listed": true, "hidden": copy::here_hidden(store)?})];
    for m in copy::machines(store)? {
        // '/' comes right after '.'.
        let (from, to) = (prefix(m.id), format!("m{}/", m.id));
        let kept = || store.db.query_row("SELECT EXISTS (SELECT 1 FROM events WHERE session_id >= ? AND session_id < ?)", [&from, &to], |r| r.get::<_, bool>(0));
        if !m.connect && !m.paused && !kept()? {
            continue;
        }
        let link = links.get(&m.ssh).filter(|_| m.connect);
        let (state, (about, fix)) = link.map_or(("disconnected", (String::new(), None)), |l| (l.state.as_str(), about(&m, l, now())));
        let up = link.is_some_and(|l| l.state == State::Connected && l.machine == Some(m.id));
        out.push(json!({"key": m.host_id.is_some().then_some(from), "ssh": m.ssh, "name": name(&m.ssh), "up": up, "state": state, "about": about, "why": link.map(|l| &l.why), "fix": fix,
            "listed": m.connect || m.paused, "removed": !m.connect, "hidden": m.hidden, "seen": m.seen}));
    }
    Ok(out)
}

/// What the panel of machines shows: the machines, and the sessions that run on each.
pub fn panel(app: &App) -> Result<Value> {
    let store = app.store();
    let mut sessions = vec![];
    for n in views::everywhere(&store, now())? {
        let pane = store.pane(&n.session_id)?.or(store.pane_there(&n.session_id)?);
        let mux = pane.as_deref().and_then(terminal::parse).map(|p| p.kind());
        let mut v = serde_json::to_value(n)?;
        v["mux"] = json!(mux);
        sessions.push(v);
    }
    Ok(json!({"machines": shown(app, &store)?, "sessions": sessions}))
}

/// The name of a machine that an id starts with.
pub fn named(store: &Store, machine: i64) -> Result<String> {
    Ok(copy::machines(store)?.iter().find(|m| m.id == machine).map_or("its machine", |m| name(&m.ssh)).to_owned())
}

/// What I can do with a machine. Its SSH name says which one, and no name stands for this one.
#[derive(Deserialize)]
#[serde(tag = "do", content = "name", rename_all = "snake_case")]
enum Order {
    Add(String),
    /// Disconnect it, but keep it in the panel.
    Pause(String),
    Remove(String),
    Hide(String),
    Show(String),
    List,
}

/// Answers `sb machine`.
pub async fn command(app: Arc<App>, order: Value, mut conn: UnixStream) {
    let said = match obey(&app, order).await {
        Ok(text) => json!({"text": text}),
        Err(e) => json!({"error": format!("{e:#}")}),
    };
    let _ = conn.write_all(said.to_string().as_bytes()).await;
}

/// It becomes an argument of ssh.
fn valid(ssh: &str) -> bool {
    !ssh.is_empty() && ssh.len() <= 255 && !ssh.starts_with('-') && ssh.chars().all(|c| c.is_ascii_alphanumeric() || "._-@:%[]".contains(c))
}

async fn obey(app: &Arc<App>, order: Value) -> Result<String> {
    match serde_json::from_value(order).context("unknown command")? {
        Order::Add(ssh) => {
            add(app, &ssh)?;
            let end = Instant::now() + FIRST_TRY;
            while Instant::now() < end && app.links.all().get(&ssh).is_some_and(|l| l.state == State::Connecting) {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            list(app)
        }
        Order::Remove(ssh) => {
            disconnect(app, &ssh, true)?;
            Ok(format!("Disconnected {ssh}. Its sessions have left the map, but are kept: if you add it again, it goes on from there. Its agents keep running, with the risk rules it last got from here.\n"))
        }
        Order::List => list(app),
        _ => bail!("unknown command"),
    }
}

/// Does what I chose in the panel. It does not wait for a connection.
pub fn change(app: &Arc<App>, order: Value) -> Result<()> {
    let hide = |ssh: &str, on: bool| {
        let store = app.store();
        if ssh.is_empty() {
            return store.set("hide_here", if on { "1" } else { "0" });
        }
        store.exec("UPDATE machines SET hidden = ?2 WHERE ssh = ?1 AND (connect OR paused)", &[&ssh, &on])?;
        Ok(())
    };
    match serde_json::from_value(order).context("unknown command")? {
        Order::Add(ssh) => add(app, &ssh)?,
        Order::Pause(ssh) => disconnect(app, &ssh, true)?,
        Order::Remove(ssh) => disconnect(app, &ssh, false)?,
        Order::Hide(ssh) => hide(&ssh, true)?,
        Order::Show(ssh) => hide(&ssh, false)?,
        Order::List => {}
    }
    let _ = app.updates.send(json!({"type": "change", "session_id": null}));
    Ok(())
}

fn add(app: &Arc<App>, ssh: &str) -> Result<()> {
    if !valid(ssh) {
        bail!("{ssh:?} is not a name for ssh. Use one from ~/.ssh/config, or user@address");
    }
    {
        let store = app.store();
        let all = copy::machines(&store)?;
        // If it has had several databases, the latest one.
        match all.iter().rev().filter(|m| m.ssh == ssh).max_by_key(|m| (m.connect, m.paused, m.id)) {
            Some(m) => store.exec("UPDATE machines SET connect = 1, paused = 0 WHERE id = ?", &[&m.id])?,
            None => store.exec("INSERT INTO machines (ssh) VALUES (?)", &[&ssh])?,
        };
    }
    connect(app, ssh.to_owned()); // also if it is connected already, to try again at once
    Ok(())
}

/// With `keep`, it can be connected again from the panel, if it ever answered. Without, it also leaves that list.
fn disconnect(app: &App, ssh: &str, keep: bool) -> Result<()> {
    let was = app.links.all().remove(ssh);
    if let Some(l) = &was {
        l.task.abort();
    }
    {
        let store = app.store();
        if was.is_some_and(|l| l.state == State::Connected) {
            store.exec("UPDATE machines SET seen = ?2 WHERE ssh = ?1 AND connect", &[&ssh, &now()])?;
        }
        if store.exec("UPDATE machines SET connect = 0, paused = ?2 WHERE ssh = ?1 AND (connect OR paused AND NOT ?2)", &[&ssh, &keep])? == 0 {
            bail!("no machine called {ssh} is connected. `sb machine list` shows them");
        }
        store.exec("DELETE FROM machines WHERE ssh = ? AND host_id IS NULL", &[&ssh])?;
    }
    let _ = app.updates.send(json!({"type": "change", "session_id": null}));
    Ok(())
}

fn list(app: &App) -> Result<String> {
    let store = app.store();
    let all: Vec<Machine> = copy::machines(&store)?.into_iter().filter(|m| m.connect || m.paused).collect();
    if all.is_empty() {
        return Ok("No other machines. Add one by the name you use for ssh: sb machine add <name>\n".into());
    }
    let links = app.links.all();
    let wide = all.iter().map(|m| m.ssh.len()).max().unwrap_or(0);
    let mut out = String::new();
    for m in &all {
        let ssh = &m.ssh;
        let text = match links.get(ssh).filter(|_| m.connect) {
            None => format!("disconnected. Connect it with `sb machine add {ssh}`"),
            Some(l) => match about(m, l, now()) {
                (text, Some(fix)) if l.state == State::Refused => format!("{text}. {fix} with `sb machine remove {ssh}`"),
                (text, Some(fix)) => format!("{text}. {fix}, then run `sb machine add {ssh}`"),
                (text, None) => text,
            },
        };
        out += &format!("{ssh:wide$}  {text}\n");
    }
    Ok(out)
}

impl State {
    fn as_str(self) -> &'static str {
        match self {
            State::Connecting => "connecting",
            State::Connected => "connected",
            State::Offline => "offline",
            State::Login => "login",
            State::Missing => "missing",
            State::Stopped => "stopped",
            State::Outdated => "outdated",
            State::Refused => "refused",
        }
    }
}

/// How a link is, and what I have to do about it, after which it must be told to try again.
fn about(m: &Machine, l: &Link, now: i64) -> (String, Option<String>) {
    let ssh = &m.ssh;
    let last = match m.seen.map(|t| (now - t) / 60_000) {
        Some(0) => " Last heard from less than a minute ago.".into(),
        Some(n @ 1..120) => format!(" Last heard from {n} min ago."),
        Some(n) => format!(" Last heard from {} h ago.", n / 60),
        None => String::new(),
    };
    let why = &l.why;
    match l.state {
        State::Connected if l.ahead.abs() > 5000 => (format!("connected. Its clock is {} s {} this one's, so what is new since your last review can be wrong", l.ahead.abs() / 1000, if l.ahead > 0 { "ahead of" } else { "behind" }), None),
        State::Connected => ("connected".into(), None),
        State::Connecting => ("connecting".into(), None),
        State::Offline => (format!("offline: {why}.{last} It is tried again by itself"), None),
        State::Login => (format!("ssh needs you: {why}"), Some(format!("Run `ssh {ssh}` once"))),
        State::Missing => (format!("{why}, or not in ~/.cargo/bin, ~/.local/bin or PATH"), Some("Install it there".into())),
        State::Stopped => (why.clone(), Some("Start it there with `make start` or `sb daemon`".into())),
        State::Outdated => (why.clone(), Some("Update it and restart its daemon".into())),
        State::Refused => (format!("not connected: {why}"), Some("Take it off".into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_cannot_become_an_option() {
        for ok in ["gpu-box", "me@192.0.2.7", "host.example.com", "me@[fe80::1%en0]"] {
            assert!(valid(ok), "{ok}");
        }
        for bad in ["", "-oProxyCommand=x", "a b", "a;b", "$(x)", "a\nb", "a/b"] {
            assert!(!valid(bad), "{bad}");
        }
    }

    #[test]
    fn problems_are_told_apart() {
        let of = |code, said| reason(code, said).0;
        assert_eq!(of(Some(127), ""), State::Missing);
        assert_eq!(of(Some(NO_DAEMON), "the daemon is not running"), State::Stopped);
        assert_eq!(of(Some(2), "error: unrecognized subcommand 'link'"), State::Outdated);
        assert_eq!(of(Some(255), "me@box: Permission denied (publickey,password)."), State::Login);
        assert_eq!(of(Some(255), "Host key verification failed."), State::Login);
        assert_eq!(of(Some(255), "ssh: connect to host box port 22: Operation timed out"), State::Offline);
        assert_eq!(of(None, ""), State::Offline);
        assert_eq!(reason(Some(255), "** WARNING\r\nssh: \x1b[31mno route\x1b[0m\r\n\r\n").1, "ssh: [31mno route[0m");
    }
}
