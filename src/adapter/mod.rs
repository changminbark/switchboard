//! One module per harness. An adapter turns raw hook payloads into normalized items and knows
//! nothing about storage, risk or the UI, so it can be tested by replaying recorded payloads.
pub mod claude;
pub mod codex;

use crate::event::{Category, Draft, ToolAction};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

const MAX_TEXT: usize = 16_000;

/// What a harness supports. The UI hides what is missing.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct Capabilities {
    /// A hook can wait for my answer while the terminal's own prompt stays usable.
    pub approve: bool,
    pub inject_context: bool,
    pub subagents: bool,
    pub compaction_summary: bool,
}

#[derive(Debug, Clone)]
pub enum Item {
    Event(Draft),
    /// Like `Event`, but dropped if the tool call already has an end.
    /// Harnesses report denied calls only in an end-of-batch message.
    CloseCall(Draft),
    /// Assistant text shown to the user, possibly in pieces.
    Text { session_id: String, agent_id: Option<String>, turn_id: Option<String>, message_id: String, delta: String },
    /// The transcript may now hold facts that the hooks leave out.
    ReadTranscript(Source),
    /// The same, but it has to be watched, because no hook says when.
    FollowTranscript(Source),
}

/// A transcript, and whose it is. Subagents can have their own.
#[derive(Debug, Clone, PartialEq)]
pub struct Source {
    pub session_id: String,
    pub agent_id: Option<String>,
    pub path: String,
}

/// Facts that only the transcript records.
#[derive(Debug, Default, PartialEq)]
pub struct Transcript {
    /// (tool call id, assistant text just before it)
    pub stated: Vec<(String, String)>,
    pub context_used: Option<i64>,
    pub context_window: Option<i64>,
    pub late: Vec<Late>,
}

/// Something that happened without a hook, or whose hook left out how it went.
#[derive(Debug, Clone, PartialEq)]
pub struct Late {
    pub what: LateFact,
    /// Milliseconds since the Unix epoch.
    pub ts: i64,
    /// The transcript's own record of it.
    pub row: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub enum LateFact {
    /// How a tool call ended. `spawned` is the id of the subagent it started.
    Call { id: String, how: How, output: String, spawned: Option<String> },
    /// The model failed, so the turn stopped.
    TurnFailed { turn_id: String, message: String },
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum How {
    Done,
    Failed,
    /// I said no.
    Denied,
    /// The harness refused without asking me.
    Refused,
}

/// One message of a conversation, for the archive.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Message {
    /// user | agent | tool | summary | note
    pub role: &'static str,
    pub text: String,
    /// ISO 8601, as the harness wrote it.
    pub at: Option<String>,
}

/// My answer to a request.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Answer {
    pub allow: bool,
    /// Why not, or what to change.
    pub message: Option<String>,
    /// By question.
    #[serde(default)]
    pub answers: Map<String, Value>,
    /// Critical requests need this to be allowed.
    #[serde(default)]
    pub confirmed: bool,
}

pub trait Harness: Send + Sync {
    fn id(&self) -> &'static str;
    /// What people call it.
    fn name(&self) -> &'static str;
    fn capabilities(&self) -> Capabilities;
    fn normalize(&self, payload: &Value) -> Vec<Item>;
    /// The session that this payload says is about to show a prompt.
    fn asks<'a>(&self, payload: &'a Value) -> Option<&'a str>;
    /// What the waiting hook of a request returns to pass my answer on. Or why it does not fit the request.
    fn answer(&self, _payload: &Value, _answer: &Answer) -> Result<Value, String> {
        Err("this agent can only be answered in its terminal".into())
    }
    /// `text` may start or end partway through the conversation. `main` is false for a subagent's transcript.
    fn read_transcript(&self, text: &str, main: bool) -> Transcript;
    /// Where the harness keeps the conversation this payload belongs to.
    fn transcript_path<'a>(&self, payload: &'a Value) -> Option<&'a str>;
    /// The whole conversation, without tool output or hidden reasoning.
    fn conversation(&self, text: &str) -> Vec<Message>;
    /// The command that continues a session, run in the folder it was started in.
    fn resume(&self, session: &str) -> String;
}

pub fn all() -> Vec<Box<dyn Harness>> {
    vec![Box::new(claude::Claude), Box::new(codex::Codex)]
}

/// A tool call in harness-neutral terms.
struct Tool {
    category: Category,
    summary: String,
    detail: Value,
    action: ToolAction,
}

fn is_memory(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or_default();
    matches!(name, "CLAUDE.md" | "CLAUDE.local.md" | "AGENTS.md" | "MEMORY.md") || (path.contains("/.claude/") && path.contains("/memory/"))
}

fn str_of(v: &Value, key: &str) -> Option<String> {
    v[key].as_str().filter(|s| !s.is_empty()).map(str::to_owned)
}

fn first_line(s: &str) -> String {
    let line = s.lines().find(|l| !l.trim().is_empty()).unwrap_or_default().trim();
    let more = line.chars().count() > 200 || s.trim().lines().count() > 1;
    line.chars().take(200).collect::<String>() + if more { " …" } else { "" }
}

fn cap(s: &str) -> String {
    match s.char_indices().nth(MAX_TEXT) {
        None => s.to_owned(),
        Some((i, _)) => format!("{}\n… cut by Switchboard; the raw payload has the rest", &s[..i]),
    }
}

/// FNV-1a: stable across versions, so stored hashes stay comparable.
fn fnv(s: &str) -> String {
    let h = s.bytes().fold(0xcbf29ce484222325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3));
    format!("{h:016x}")
}
