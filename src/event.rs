//! The normalized, append-only event model. Every view is derived from it.
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Version of the event schema and of the messages on the daemon's socket.
pub const SCHEMA_VERSION: u32 = 1;

macro_rules! str_enum {
    ($(#[$m:meta])* $name:ident { $($variant:ident = $text:literal),+ $(,)? }) => {
        $(#[$m])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
        pub enum $name { $(#[serde(rename = $text)] $variant),+ }
        impl $name {
            pub fn as_str(self) -> &'static str { match self { $(Self::$variant => $text),+ } }
            pub fn parse(s: &str) -> Option<Self> { match s { $($text => Some(Self::$variant),)+ _ => None } }
        }
    };
}

str_enum!(Kind {
    SessionStart = "session_start",
    Prompt = "prompt",
    ToolStart = "tool_start",
    ToolEnd = "tool_end",
    ToolError = "tool_error",
    ApprovalRequested = "approval_requested",
    ApprovalResolved = "approval_resolved",
    QuestionAsked = "question_asked",
    QuestionAnswered = "question_answered",
    Interrupted = "interrupted",
    HandoffCreated = "handoff_created",
    HandoffDelivered = "handoff_delivered",
    SubagentStart = "subagent_start",
    SubagentStop = "subagent_stop",
    ContextCompacted = "context_compacted",
    CheckResult = "check_result",
    InstructionsLoaded = "instructions_loaded",
    MemoryChanged = "memory_changed",
    ArtifactSaved = "artifact_saved",
    CodeChanged = "code_changed",
    TurnEnd = "turn_end",
    SessionEnd = "session_end",
});

str_enum!(Actor { User = "user", Agent = "agent", Subagent = "subagent", System = "system" });

str_enum!(Category {
    User = "user",
    Read = "read",
    Edit = "edit",
    Execute = "execute",
    Network = "network",
    Vcs = "vcs",
    Delegate = "delegate",
    Memory = "memory",
    Other = "other",
});

str_enum!(
    #[derive(PartialOrd, Ord)]
    Level { Quiet = "quiet", Normal = "normal", High = "high", Critical = "critical" }
);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Fired {
    pub rule: String,
    pub level: Level,
    pub why: String,
    /// The part of the command or path that matched.
    pub matched: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Risk {
    pub level: Level,
    /// Empty means "no rule matched". It never means "safe".
    pub rules: Vec<Fired>,
}

impl Risk {
    pub fn quiet() -> Self {
        Risk { level: Level::Quiet, rules: vec![] }
    }
}

/// An event before the daemon gives it an id, host, project and risk.
#[derive(Debug, Clone)]
pub struct Draft {
    pub kind: Kind,
    pub actor: Actor,
    pub category: Category,
    pub summary: String,
    pub session_id: String,
    pub agent_id: Option<String>,
    pub turn_id: Option<String>,
    pub tool_call_id: Option<String>,
    pub cwd: Option<String>,
    /// Harness-neutral extras the views need, such as `command`, `path` or `question`.
    pub detail: Value,
    /// What the risk rules look at, and the files to compare. Not stored.
    pub action: Option<ToolAction>,
}

#[derive(Debug, Clone, Default)]
pub struct ToolAction {
    pub command: Option<String>,
    pub reads: Vec<String>,
    pub writes: Vec<String>,
    /// Files it removes, which are not repeated in `writes`.
    pub deletes: Vec<String>,
    /// Text before and after an edit.
    pub change: Option<(String, String)>,
    /// Harness scratch directory, treated like the worktree.
    pub scratch: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Event {
    pub id: i64,
    pub host_id: String,
    pub harness: String,
    pub session_id: String,
    pub agent_id: Option<String>,
    pub parent_agent_id: Option<String>,
    pub turn_id: Option<String>,
    pub tool_call_id: Option<String>,
    /// Milliseconds since the Unix epoch, taken when the hook ran.
    pub ts: i64,
    pub kind: Kind,
    pub actor: Actor,
    pub category: Category,
    pub summary: String,
    pub risk: Risk,
    pub detail: Value,
    pub cwd: Option<String>,
    pub project: Option<String>,
    pub raw_ref: i64,
    /// The event this one completes: a tool's start, a request, or a question.
    pub ref_id: Option<i64>,
    /// Its id on the machine it was copied from, with that machine's prefix (`link::prefix`). None if it happened here.
    #[serde(skip)]
    pub origin: Option<String>,
}

impl Event {
    pub fn detail_str(&self, key: &str) -> Option<&str> {
        self.detail.get(key).and_then(Value::as_str)
    }

    /// The files it is about. Some tools change several at once.
    pub fn paths(&self) -> Vec<&str> {
        match self.detail["paths"].as_array() {
            Some(all) => all.iter().filter_map(Value::as_str).collect(),
            None => self.detail_str("path").into_iter().collect(),
        }
    }
}
