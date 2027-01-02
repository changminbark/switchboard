//! The link between two of my machines. The hub, where I open the page, starts `ssh <machine> sb link`. That only passes
//! bytes between SSH and the daemon there, so nothing listens on a port and SSH decides who may connect.
//!
//! Both sides send one JSON object per line. The machine says who it is, the hub answers how far it has copied, and from
//! then on the machine sends what is new (`serve`). The hub copies that into its own database (`copy`), together with how
//! far it came, so a link that drops at any point goes on from there. Large things, such as file versions, stay on the
//! machine until I look at them.
pub mod copy;
pub mod hub;
pub mod serve;

use crate::adapter::Answer;
use crate::choices::Choice;
use crate::event::{Event, Risk};
use crate::paths::Paths;
use crate::spawns::Spawn;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, BufReader};
use tokio::sync::mpsc;

/// Raised when an older `sb` on the other side could not follow any more.
const PROTOCOL: u32 = 4;
/// Each side says something at least this often, so that the other notices when the network is gone.
const BEAT: Duration = Duration::from_secs(10);
const SILENCE: Duration = Duration::from_secs(30);
/// An answer that took longer than this to arrive is not used. By then I was told that it failed, or soon will be.
const LATE: i64 = 10_000;
/// How many messages of one terminal may be on their way at once. So one that nobody reads does not fill the link.
const WINDOW: usize = 32;
/// Longer than any message: the largest holds one version of a file.
const MAX_LINE: u64 = 64 << 20;
/// What `sb link` exits with if the daemon is not running.
const NO_DAEMON: i32 = 3;

/// What a machine sends.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Up {
    Hello(Hello),
    /// New rows, and the number in the feed that the hub has reached with them.
    Rows { rows: Vec<Value>, upto: i64 },
    Reply { id: u64, value: Option<Value>, error: Option<String> },
    /// Every request that I can answer from the hub right now.
    Answerable(Vec<i64>),
    Terminal { id: u64, what: FromTerminal },
    /// What time it is there.
    Beat(i64),
}

#[derive(Debug, Serialize, Deserialize)]
struct Hello {
    protocol: u32,
    sb: String,
    host: String,
    /// Which database this is. Its numbers mean nothing in another one.
    feed: String,
    /// The newest number in it.
    last: i64,
    now: i64,
}

/// What the hub sends. Only `Ask::Answer` can approve something, and it goes through the same checks as on the machine's
/// own page. Nothing is ever sent twice or kept for later, except for what does no harm twice.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Down {
    /// Send everything after this number in the feed.
    From(i64),
    /// My changes to the risk rules.
    Rules(Value),
    /// The last finished work that I marked reviewed in each session. Sent again each time, as it does no harm twice.
    Reviewed(Vec<Review>),
    /// What I last did with each session in the Trash and the Archive. Sent again each time too.
    Choices(Vec<Choice>),
    Ask { id: u64, what: Ask },
    Terminal { id: u64, what: ToTerminal },
    Beat,
}

/// Ids are the machine's own. The session must fit the event, or nothing is marked.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Review {
    session: String,
    event: i64,
    ts: i64,
}

/// Something that stays on the machine until I look at it. Ids are the machine's own.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ask {
    /// The raw payload behind an event.
    Raw(i64),
    /// A version of a file, in base64.
    Blob(String),
    /// What is in the folders that a session changed something in.
    Files(String),
    /// For the Archive.
    Conversation(String),
    /// My answer to a request. `at` is the machine's own time when I gave it.
    Answer { event: i64, at: i64, answer: Answer },
}

/// For one terminal on the page. The hub chooses its number.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ToTerminal {
    Open { session: String, cols: u16, rows: u16 },
    /// In base64.
    Keys(String),
    /// What else the page says, as it is.
    Text(String),
    /// One message has reached the page, so another may be sent.
    Seen,
    Close,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum FromTerminal {
    /// In base64.
    Screen(String),
    Text(String),
    Closed,
}

/// One row to copy. Ids are the machine's own.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Row {
    Event(Box<Event>),
    Text { session: String, message: String, agent: Option<String>, turn: Option<String>, ts: i64, body: String },
    Stated { call: String, body: String },
    /// `reviewed` is when I last answered or prompted it from the machine's own page. `pane` is where it runs.
    Session { session: String, used: Option<i64>, window: Option<i64>, reviewed: Option<i64>, pane: Option<Value> },
    /// The risk of a waiting request, after the rules changed.
    Risk { event: i64, risk: Risk },
    /// Finished work that I marked reviewed on the machine's own page.
    Reviewed { event: i64, ts: i64 },
    /// What I did with a session on the machine's own page.
    Choice(Choice),
    /// An agent that one of its agents started.
    Spawn(Spawn),
}

/// What the ids and folders of a machine start with on the hub. So a machine cannot touch a session that is not its own,
/// and the same path on two machines is two folders.
pub fn prefix(machine: i64) -> String {
    format!("m{machine}.")
}

/// The machine that an id or folder is from, and what it is called there. None for this machine.
pub fn split(id: &str) -> (Option<i64>, &str) {
    let found = id.strip_prefix('m').and_then(|s| s.split_once('.')).filter(|(n, _)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
    match found.and_then(|(n, rest)| Some((n.parse().ok()?, rest))) {
        Some((machine, rest)) => (Some(machine), rest),
        None => (None, id),
    }
}

/// Reads whole lines until the other side is gone. One that was cut off is not passed on.
fn lines(from: impl AsyncRead + Unpin + Send + 'static) -> mpsc::Receiver<Vec<u8>> {
    let (send, lines) = mpsc::channel(4);
    tokio::spawn(async move {
        let mut from = BufReader::with_capacity(1 << 16, from);
        loop {
            let mut line = vec![];
            let read = (&mut from).take(MAX_LINE).read_until(b'\n', &mut line).await;
            if read.is_err() || line.pop() != Some(b'\n') || send.send(line).await.is_err() {
                return;
            }
        }
    });
    lines
}

fn line(v: &impl Serialize) -> Vec<u8> {
    let mut out = serde_json::to_vec(v).unwrap_or_default();
    out.push(b'\n');
    out
}

/// `sb link`, which the hub starts over SSH.
pub fn run(paths: &Paths) -> Result<()> {
    let Ok(daemon) = UnixStream::connect(paths.socket()) else {
        eprintln!("the daemon is not running");
        std::process::exit(NO_DAEMON);
    };
    let to = daemon.try_clone()?;
    // Whichever side ends first ends the link.
    std::thread::spawn(move || {
        let _ = pass(std::io::stdin().lock(), to);
        std::process::exit(0);
    });
    let _ = pass(daemon, std::io::stdout().lock());
    std::process::exit(0);
}

fn pass(mut from: impl Read, mut to: impl Write) -> std::io::Result<()> {
    let mut buf = vec![0; 1 << 16];
    loop {
        let n = from.read(&mut buf)?;
        if n == 0 {
            return Ok(());
        }
        to.write_all(&buf[..n])?;
        to.flush()?; // standard output waits for a line end otherwise
    }
}

/// `sb machine`, which asks the daemon and prints what it says.
pub fn command(paths: &Paths, what: &str, name: Option<&str>) -> Result<()> {
    let Ok(mut daemon) = UnixStream::connect(paths.socket()) else { anyhow::bail!("the daemon is not running; start it with `sb daemon`") };
    let mut msg = json!({"v": crate::event::SCHEMA_VERSION, "type": "machine", "payload": {"do": what, "name": name}}).to_string().into_bytes();
    msg.push(0);
    daemon.write_all(&msg)?;
    let mut said = String::new();
    daemon.read_to_string(&mut said)?;
    let said: Value = serde_json::from_str(&said).map_err(|_| anyhow::anyhow!("the daemon is from another version of sb; restart it"))?;
    if let Some(e) = said["error"].as_str() {
        anyhow::bail!("{e}");
    }
    print!("{}", said["text"].as_str().unwrap_or_default());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_say_which_machine_they_are_from() {
        assert_eq!(split(&(prefix(12) + "4f3c-1")), (Some(12), "4f3c-1"));
        assert_eq!(split(&(prefix(2) + "/home/me/v1.2")), (Some(2), "/home/me/v1.2"));
        for own in ["4f3c-1", "/m2.x", "m.x", "mx2.y", "m2", "toolu_01"] {
            assert_eq!(split(own), (None, own));
        }
    }

    #[tokio::test]
    async fn a_line_that_was_cut_off_is_dropped() {
        let mut got = lines(&b"one\n\ntwo"[..]);
        assert_eq!((got.recv().await.unwrap(), got.recv().await.unwrap(), got.recv().await), (b"one".to_vec(), vec![], None));
    }
}
