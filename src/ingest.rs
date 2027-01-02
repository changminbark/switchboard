//! Raw payload -> redact -> store -> normalize -> link and score -> event log.
use crate::adapter::{self, Harness, How, Item, Late, LateFact, Source};
use crate::event::{Actor, Category, Draft, Event, Kind, Level, Risk, ToolAction};
use crate::risk::{self, Action, Place, Rules};
use crate::snapshot::{Call, Look};
use crate::store::{Extra, Store};
use crate::redact;
use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub struct Ingest {
    adapters: Vec<Box<dyn Harness>>,
    pub rules: Rules,
    home: PathBuf,
    /// cwd -> (worktree root, project)
    places: HashMap<String, (PathBuf, PathBuf)>,
}

/// The files that a tool call names, before it starts or after it ended.
pub fn named_files(harness: &str, payload: &Value, home: &Path) -> Vec<PathBuf> {
    let all = adapter::all();
    let items = all.iter().find(|a| a.id() == harness).map(|a| a.normalize(payload)).unwrap_or_default();
    items.into_iter().find_map(|i| match i {
        Item::Event(Draft { kind: Kind::ToolStart | Kind::ToolEnd | Kind::ToolError, action: Some(a), cwd, .. }) => Some(files_of(&a, cwd.as_deref(), home)),
        _ => None,
    }).unwrap_or_default()
}

fn files_of(a: &ToolAction, cwd: Option<&str>, home: &Path) -> Vec<PathBuf> {
    let cwd = Path::new(cwd.unwrap_or("/"));
    match &a.command {
        Some(c) => risk::writes(c, cwd, home),
        None => a.writes.iter().chain(&a.deletes).filter(|p| !p.is_empty()).map(|p| cwd.join(p)).collect(),
    }
}

/// What the daemon should do after an ingest.
#[derive(Default, Debug)]
pub struct Outcome {
    pub session_id: Option<String>,
    /// New approval requests at critical risk.
    pub critical: Vec<i64>,
    /// Transcripts worth reading soon.
    pub transcripts: Vec<Source>,
    /// One worth watching from now on.
    pub follow: Option<Source>,
    /// The user did something in this session: a prompt, an answer or an interrupt.
    pub user_acted: bool,
    /// The user sent a prompt.
    pub prompted: bool,
    /// The request that this payload is about, if its hook may wait for an answer.
    pub asked: Option<i64>,
    /// Requests that this payload closed.
    pub resolved: Vec<i64>,
    /// Files to look at, before or after a call that may change them.
    pub looks: Vec<Look>,
    /// It started an agent on a machine that only herdr knows by that name.
    pub ask_herdr: bool,
}

impl Ingest {
    pub fn new(rules: Rules, home: PathBuf) -> Self {
        Ingest { adapters: adapter::all(), rules, home, places: HashMap::new() }
    }

    fn adapter(&self, harness: &str) -> Result<&dyn Harness> {
        self.adapters.iter().find(|a| a.id() == harness).map(|a| a.as_ref()).with_context(|| format!("unknown harness {harness}"))
    }

    pub fn payload(&mut self, store: &mut Store, harness: &str, ts: i64, mut payload: Value) -> Result<Outcome> {
        redact::json(&mut payload);
        let items = self.adapter(harness)?.normalize(&payload);
        // Codex also reports the end of sessions that never had a prompt or a start.
        let only_end = items.iter().find_map(|i| match i {
            Item::Event(d) if d.kind == Kind::SessionEnd => Some(&d.session_id),
            _ => None,
        });
        if let Some(s) = only_end
            && store.events("id = (SELECT id FROM events WHERE session_id = ? LIMIT 1)", &[s])?.is_empty()
        {
            return Ok(Outcome::default());
        }
        let tx = store.db.unchecked_transaction()?;
        let raw = store.add_raw(ts, harness, &payload.to_string())?;
        let mut out = Outcome { session_id: payload["session_id"].as_str().map(str::to_owned), ..Default::default() };
        for item in items {
            match item {
                Item::Event(d) => self.event(store, harness, ts, raw, d, &mut out)?,
                Item::CloseCall(d) => {
                    let call = d.tool_call_id.clone();
                    let state = store.events("tool_call_id = ?1 AND kind IN ('tool_start', 'tool_end', 'tool_error')", &[&call])?;
                    if matches!(state.as_slice(), [only] if only.kind == Kind::ToolStart) {
                        self.event(store, harness, ts, raw, d, &mut out)?;
                    }
                }
                Item::Text { session_id, agent_id, turn_id, message_id, delta } => {
                    store.exec(
                        "INSERT INTO texts VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                         ON CONFLICT(session_id, message_id) DO UPDATE SET body = body || ?6",
                        &[&session_id, &message_id, &agent_id, &turn_id, &ts, &delta, &raw],
                    )?;
                }
                Item::ReadTranscript(source) => out.transcripts.push(source),
                Item::FollowTranscript(source) => out.follow = Some(source),
            }
        }
        if payload["hook_event_name"] == "PermissionRequest" && payload["tool_name"] == "AskUserQuestion" {
            out.asked = self.question(store, &payload)?;
        }
        tx.commit()?;
        Ok(out)
    }

    /// The one open question that this payload is about. None if that is not certain, so that an answer can never reach
    /// another question.
    fn question(&self, store: &Store, p: &Value) -> Result<Option<i64>> {
        let mut same = store.open_requests(p["session_id"].as_str())?;
        same.retain(|r| r.kind == Kind::QuestionAsked && r.agent_id.as_deref() == p["agent_id"].as_str() && r.detail["questions"] == p["tool_input"]["questions"]);
        Ok(if let [one] = same.as_slice() { Some(one.id) } else { None })
    }

    /// Records my answer to a request, given in Switchboard.
    pub fn answered(&self, store: &Store, r: &Event, allow: bool, message: Option<&str>, ts: i64) -> Result<()> {
        let message = message.map(redact::text);
        let detail = json!({"decision": if allow { "allowed" } else { "denied" }, "via": "switchboard", "message": message});
        self.decide(store, ts, r.raw_ref, r, if allow { "allowed" } else { "denied" }, detail)
    }

    /// Records what a transcript, or a part of it, adds to the hooks. Reading the same part again changes nothing.
    pub fn transcript(&mut self, store: &Store, harness: &str, from: &Source, text: &str) -> Result<Outcome> {
        let mut out = Outcome::default();
        let t = self.adapter(harness)?.read_transcript(text, from.agent_id.is_none());
        let tx = store.db.unchecked_transaction()?;
        for (call, said) in t.stated {
            store.exec("INSERT INTO stated VALUES (?1, ?2) ON CONFLICT(tool_call_id) DO UPDATE SET body = ?2", &[&call, &redact::text(&said)])?;
        }
        if let Some(n) = t.context_used {
            store.set_session(&from.session_id, "context_used", n)?;
        }
        if let Some(n) = t.context_window {
            store.set_session(&from.session_id, "context_window", n)?;
        }
        for late in t.late {
            self.late(store, harness, from, late, &mut out)?;
        }
        tx.commit()?;
        Ok(out)
    }

    /// Adds what no hook reported. If a hook already said that a call ended, only a failure is news, and it is
    /// added as a second end, because events never change.
    fn late(&mut self, store: &Store, harness: &str, from: &Source, late: Late, out: &mut Outcome) -> Result<()> {
        let session = &from.session_id;
        let (draft, ts) = match late.what {
            LateFact::Call { id, how, output, spawned } => {
                let same = store.events("session_id = ?1 AND tool_call_id = ?2 AND kind IN ('tool_start', 'tool_end', 'tool_error')", &[session, &id])?;
                let of = |k| same.iter().find(|e| e.kind == k);
                let (Some(start), None) = (of(Kind::ToolStart), of(Kind::ToolError)) else { return Ok(()) };
                let end = of(Kind::ToolEnd);
                if end.is_some() && how != How::Failed {
                    return Ok(());
                }
                let mut detail = start.detail.clone();
                let output = redact::text(&output);
                match how {
                    How::Done => detail["output"] = json!(output),
                    _ => detail["error"] = json!(output),
                }
                match how {
                    How::Done => {}
                    How::Failed => detail["outcome"] = json!("failed"),
                    How::Denied => detail["outcome"] = json!("denied"),
                    How::Refused => detail["outcome"] = json!("refused"),
                }
                if let Some(agent) = spawned {
                    detail["spawned_agent_id"] = json!(agent);
                }
                let kind = if how == How::Done { Kind::ToolEnd } else { Kind::ToolError };
                let d = Draft { kind, detail, ..again(start) };
                (d, end.map_or(late.ts.max(start.ts), |e| e.ts))
            }
            LateFact::TurnFailed { turn_id, message } => {
                // A subagent's turn is its whole run.
                let (began, over) = if from.agent_id.is_none() { ("prompt", "turn_end") } else { ("subagent_start", "subagent_stop") };
                let turn = store.events(
                    "session_id = ?1 AND agent_id IS ?2 AND turn_id = ?3 AND kind IN ('prompt', 'subagent_start', 'turn_end', 'subagent_stop', 'interrupted')",
                    &[session, &from.agent_id, &turn_id],
                )?;
                let Some(start) = turn.iter().find(|e| e.kind.as_str() == began) else { return Ok(()) };
                if turn.iter().any(|e| e.kind.as_str() == over || e.kind == Kind::Interrupted) {
                    return Ok(());
                }
                let message = redact::text(&message);
                let kind = if from.agent_id.is_none() { Kind::TurnEnd } else { Kind::SubagentStop };
                let detail = json!({"message": message, "outcome": "failed", "agent_type": start.detail["agent_type"]});
                let d = Draft { kind, actor: Actor::System, category: Category::Other, summary: message, detail, ..again(start) };
                (d, late.ts.max(start.ts))
            }
        };
        let mut row = json!({"session_id": session, "transcript_path": from.path, "row": late.row});
        redact::json(&mut row);
        let raw = store.add_raw(ts, harness, &row.to_string())?;
        self.event(store, harness, ts, raw, draft, out)
    }

    fn judge(&self, category: Category, a: &ToolAction, cwd: Option<&str>, root: &Path) -> (Category, Risk) {
        let cwd = risk::resolve(Path::new(cwd.unwrap_or("/")));
        let scratch = a.scratch.as_deref().map(|s| risk::resolve(Path::new(s)));
        let action = Action {
            command: a.command.as_deref(),
            reads: a.reads.iter().map(String::as_str).collect(),
            writes: a.writes.iter().map(String::as_str).collect(),
            deletes: a.deletes.iter().map(String::as_str).collect(),
            change: a.change.as_ref().map(|(o, n)| (o.as_str(), n.as_str())),
        };
        self.rules.score(category, &action, &Place { cwd: &cwd, root, scratch: scratch.as_deref(), home: &self.home })
    }

    /// Scores what is still waiting for the user again, after the rules changed. Anything already decided keeps the
    /// level it had at the time. Returns the requests that have become critical.
    pub fn recheck(&mut self, store: &Store) -> Result<Vec<i64>> {
        let mut critical = vec![];
        // Another machine scores its own requests, since only it can see the files.
        for request in store.open_requests(None)?.into_iter().filter(|r| r.kind == Kind::ApprovalRequested && r.origin.is_none()) {
            let mut same = store.events("tool_call_id = ? AND kind = 'tool_start'", &[&request.tool_call_id])?;
            same.push(request);
            for e in same {
                let Some(raw) = store.raw(e.raw_ref)? else { continue };
                let items = self.adapter(&e.harness)?.normalize(&serde_json::from_str(&raw)?);
                let draft = items.into_iter().find_map(|i| match i {
                    Item::Event(d) if d.kind == e.kind => Some(d),
                    _ => None,
                });
                let Some(Draft { action: Some(a), cwd, category, .. }) = draft else { continue };
                let root = match cwd.as_deref() {
                    Some(c) => self.place(c).0,
                    None => self.home.clone(),
                };
                let (_, risk) = self.judge(category, &a, cwd.as_deref(), &root);
                if risk == e.risk {
                    continue;
                }
                store.exec("INSERT INTO rechecked VALUES (?1, ?2) ON CONFLICT(event_id) DO UPDATE SET risk = ?2", &[&e.id, &serde_json::to_string(&risk)?])?;
                if e.kind == Kind::ApprovalRequested && risk.level == Level::Critical && e.risk.level != Level::Critical {
                    critical.push(e.id);
                }
            }
        }
        Ok(critical)
    }

    fn event(&mut self, store: &Store, harness: &str, ts: i64, raw: i64, mut d: Draft, out: &mut Outcome) -> Result<()> {
        let session = d.session_id.clone();
        let (root, project) = match &d.cwd {
            Some(c) => self.place(c),
            None => (self.home.clone(), self.home.clone()),
        };
        let mut risk = Risk::quiet();
        let action = d.action.take();
        if let Some(a) = &action
            && matches!(d.kind, Kind::ToolStart | Kind::ApprovalRequested)
        {
            (d.category, risk) = self.judge(d.category, a, d.cwd.as_deref(), &root);
        }

        let mut ref_id = None;
        match d.kind {
            Kind::ApprovalRequested => {
                // PermissionRequest has no call id. Accept a match only if there is exactly one.
                let hash = d.detail_str("input_hash");
                let open: Vec<Event> = store.events(
                    "session_id = ?1 AND agent_id IS ?2 AND kind = 'tool_start' AND json_extract(detail, '$.input_hash') = ?3
                     AND NOT EXISTS (SELECT 1 FROM events r WHERE r.ref_id = e.id)
                     AND NOT EXISTS (SELECT 1 FROM events r WHERE r.kind = 'approval_requested' AND r.tool_call_id = e.tool_call_id)",
                    &[&session, &d.agent_id, &hash],
                )?;
                match open.as_slice() {
                    [call] => d.tool_call_id = call.tool_call_id.clone(),
                    many => d.detail["unmatched"] = json!(many.len()),
                }
            }
            Kind::ToolEnd | Kind::ToolError => {
                // The transcript can be read just before the hook arrives.
                let ended = "session_id = ?1 AND tool_call_id = ?2 AND kind IN ('tool_end', 'tool_error')";
                if d.kind == Kind::ToolEnd && !store.events(ended, &[&session, &d.tool_call_id])?.is_empty() {
                    return Ok(());
                }
                if let Some(start) = store.events("tool_call_id = ?1 AND kind = 'tool_start'", &[&d.tool_call_id])?.pop() {
                    (ref_id, d.category, risk) = (Some(start.id), start.category, start.risk);
                }
                let decision = match d.detail_str("outcome").as_deref() {
                    Some("denied") => "denied",
                    Some("refused") => "closed",
                    _ => "allowed",
                };
                // I said no here, but the terminal had already said yes.
                if decision == "allowed" {
                    let late = "kind = 'approval_resolved' AND session_id = ?1 AND tool_call_id = ?2 AND json_extract(detail, '$.via') = 'switchboard'";
                    if let Some(no) = store.events(late, &[&session, &d.tool_call_id])?.pop().filter(|e| e.detail["decision"] == "denied")
                        && let Some(r) = no.ref_id.map(|id| store.event(id)).transpose()?.flatten()
                    {
                        self.resolve(store, ts, raw, &r, "allowed", out)?;
                    }
                }
                let hash = d.detail_str("input_hash");
                for r in store.open_requests(Some(&session))? {
                    let same_call = r.tool_call_id.is_some() && r.tool_call_id == d.tool_call_id;
                    let same_input = r.tool_call_id.is_none() && r.agent_id == d.agent_id && r.detail_str("input_hash") == hash.as_deref();
                    if r.kind == Kind::ApprovalRequested && (same_call || same_input) {
                        self.resolve(store, ts, raw, &r, decision, out)?;
                    }
                }
            }
            Kind::QuestionAnswered => {
                let asked = store.events("tool_call_id = ?1 AND kind = 'question_asked'", &[&d.tool_call_id])?.pop();
                ref_id = asked.map(|e| e.id);
                out.resolved.extend(ref_id);
            }
            // The agent has moved on, so nothing it asked before can still be waiting.
            Kind::Prompt | Kind::TurnEnd | Kind::Interrupted | Kind::SubagentStop | Kind::SessionEnd => {
                let denied = d.detail_str("reason").as_deref() == Some("permission_denied");
                // Stopping the agent at a request for approval turns it down.
                let stopped = d.kind == Kind::Interrupted && d.actor == Actor::User;
                let whole_session = matches!(d.kind, Kind::Interrupted | Kind::SessionEnd);
                for r in store.open_requests(Some(&session))? {
                    if !whole_session && r.agent_id != d.agent_id {
                        continue;
                    }
                    // A question the agent did not stop for waits until my next prompt, which is the answer.
                    if r.detail["stays_open"] == true && d.kind == Kind::TurnEnd {
                        continue;
                    }
                    let decision = if r.detail["stays_open"] == true && d.kind == Kind::Prompt {
                        "answered"
                    } else if denied || (stopped && r.kind == Kind::ApprovalRequested) {
                        "denied"
                    } else {
                        "closed"
                    };
                    if decision == "answered" {
                        let detail = json!({"answers": {r.summary.clone(): d.detail["text"].clone()}});
                        let answer = Draft { kind: Kind::QuestionAnswered, actor: Actor::User, summary: d.summary.clone(), detail, ..again(&r) };
                        store.add_event(&answer, &Extra { ts, harness: harness.to_owned(), raw_ref: raw, ref_id: Some(r.id), parent_agent_id: None, project: r.project.clone(), risk: Risk::quiet() })?;
                        out.resolved.push(r.id);
                    } else {
                        self.resolve(store, ts, raw, &r, decision, out)?;
                    }
                }
            }
            _ => {}
        }
        out.user_acted |= d.actor == Actor::User;
        out.prompted |= d.actor == Actor::User && d.kind == Kind::Prompt;

        let parent = match &d.agent_id {
            Some(a) => self.parent_agent(store, &session, a)?,
            None => None,
        };
        let critical = d.kind == Kind::ApprovalRequested && risk.level == Level::Critical;
        let x = Extra {
            ts,
            harness: harness.to_owned(),
            raw_ref: raw,
            ref_id,
            parent_agent_id: parent,
            project: Some(project.to_string_lossy().into_owned()),
            risk,
        };
        let id = store.add_event(&d, &x)?;
        if d.kind == Kind::ToolEnd && d.detail_str("command").is_some_and(|c| c.to_lowercase().contains("herdr"))
            && let Some(end) = store.event(id)?
        {
            out.ask_herdr |= crate::spawns::record(store, &end, &self.home)?;
            crate::spawns::join(store, ts)?;
        }
        out.looks.extend(self.look(&d, action, id, ts, raw, root));
        // Working in a deleted session again brings it back.
        if d.kind == Kind::Prompt && d.actor == Actor::User {
            crate::trash::take_out(store, &session, ts)?;
        } else if d.kind != Kind::SessionEnd {
            crate::trash::wake(store, &session, ts)?;
        }
        // Without exactly one matching call, only the terminal can answer.
        if d.kind == Kind::ApprovalRequested && d.tool_call_id.is_some() {
            out.asked = Some(id);
        }
        if critical {
            out.critical.push(id);
        }
        Ok(())
    }

    /// The look at the files that an event calls for: before a call that may change them, or after it.
    fn look(&self, d: &Draft, action: Option<ToolAction>, event: i64, ts: i64, raw: i64, root: PathBuf) -> Option<Look> {
        let session = d.session_id.clone();
        Some(match (d.kind, &d.tool_call_id, action) {
            (Kind::SessionStart | Kind::Prompt, ..) if d.cwd.is_some() => Look::Turn { root, ts },
            (Kind::ToolStart, Some(id), Some(a)) => {
                let files = files_of(&a, d.cwd.as_deref(), &self.home);
                let command = a.command.is_some() && d.category != Category::Read;
                if !command && files.is_empty() {
                    return None;
                }
                let scratch = a.scratch.map(|s| risk::resolve(Path::new(&s)));
                Look::Start(Call { id: id.clone(), session, agent: d.agent_id.clone(), ts, event, root, files, command, scratch })
            }
            (Kind::ToolEnd | Kind::ToolError, Some(id), _) => match d.detail_str("outcome").as_deref() {
                Some("denied" | "refused") => Look::Drop { session, call: id.clone() },
                _ => Look::End { session, call: id.clone(), ts, raw },
            },
            (Kind::Interrupted | Kind::SessionEnd, ..) => Look::Stopped { session, agent: None, ts, raw },
            (Kind::TurnEnd | Kind::SubagentStop, ..) => Look::Stopped { session, agent: Some(d.agent_id.clone()), ts, raw },
            _ => return None,
        })
    }

    fn resolve(&self, store: &Store, ts: i64, raw: i64, r: &Event, decision: &str, out: &mut Outcome) -> Result<()> {
        // No hook reports the answer itself, so it is read from what happened next.
        self.decide(store, ts, raw, r, decision, json!({"decision": decision, "inferred": true}))?;
        out.resolved.push(r.id);
        out.user_acted |= decision != "closed";
        Ok(())
    }

    fn decide(&self, store: &Store, ts: i64, raw: i64, r: &Event, decision: &str, detail: Value) -> Result<()> {
        let question = r.kind == Kind::QuestionAsked;
        let summary = match decision {
            "allowed" => format!("Allowed: {}", r.summary),
            "denied" => format!("Denied: {}", r.summary),
            _ => format!("Closed without an answer: {}", r.summary),
        };
        let d = Draft {
            kind: if question { Kind::QuestionAnswered } else { Kind::ApprovalResolved },
            actor: if decision == "closed" { Actor::System } else { Actor::User },
            category: Category::User,
            summary,
            session_id: r.session_id.clone(),
            agent_id: r.agent_id.clone(),
            turn_id: r.turn_id.clone(),
            tool_call_id: r.tool_call_id.clone(),
            cwd: r.cwd.clone(),
            detail,
            action: None,
        };
        let x = Extra {
            ts,
            harness: r.harness.clone(),
            raw_ref: raw,
            ref_id: Some(r.id),
            parent_agent_id: r.parent_agent_id.clone(),
            project: r.project.clone(),
            risk: r.risk.clone(),
        };
        store.add_event(&d, &x)?;
        Ok(())
    }

    /// The subagent that spawned this one. None means the main agent, or not known yet.
    fn parent_agent(&self, store: &Store, session: &str, agent: &str) -> Result<Option<String>> {
        let spawn = store.events(
            "session_id = ?1 AND kind = 'tool_end' AND category = 'delegate' AND json_extract(detail, '$.spawned_agent_id') = ?2",
            &[&session, &agent],
        )?;
        Ok(spawn.into_iter().next().and_then(|e| e.agent_id))
    }

    fn place(&mut self, cwd: &str) -> (PathBuf, PathBuf) {
        if let Some(p) = self.places.get(cwd) {
            return p.clone();
        }
        let root = risk::worktree_root(Path::new(cwd));
        let project = main_repo(&root).unwrap_or_else(|| root.clone());
        self.places.insert(cwd.to_owned(), (root.clone(), project.clone()));
        (root, project)
    }
}

/// For a linked git worktree, the repository it belongs to, so all its worktrees count as one project.
fn main_repo(root: &Path) -> Option<PathBuf> {
    let link = std::fs::read_to_string(root.join(".git")).ok()?;
    let gitdir = PathBuf::from(link.strip_prefix("gitdir:")?.trim());
    let common = gitdir.ancestors().find(|p| p.file_name().is_some_and(|n| n == ".git"))?;
    common.parent().map(Path::to_owned)
}

/// A draft about the same thing as an earlier event.
fn again(e: &Event) -> Draft {
    Draft {
        kind: e.kind,
        actor: e.actor,
        category: e.category,
        summary: e.summary.clone(),
        session_id: e.session_id.clone(),
        agent_id: e.agent_id.clone(),
        turn_id: e.turn_id.clone(),
        tool_call_id: e.tool_call_id.clone(),
        cwd: e.cwd.clone(),
        detail: e.detail.clone(),
        action: None,
    }
}

impl Draft {
    fn detail_str(&self, key: &str) -> Option<String> {
        self.detail.get(key).and_then(Value::as_str).map(str::to_owned)
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn replay_into(store: &mut Store, name: &str, start: i64) -> Vec<Outcome> {
        let path = format!("{}/tests/fixtures/claude-code/2.1.358/{name}.jsonl", env!("CARGO_MANIFEST_DIR"));
        let mut ingest = Ingest::new(Rules::parse(risk::DEFAULT_RULES).unwrap(), "/home/user".into());
        let text = std::fs::read_to_string(path).unwrap();
        text.lines()
            .map(|l| {
                let v: Value = serde_json::from_str(l).unwrap();
                ingest.payload(store, "claude-code", start + v["ms"].as_i64().unwrap(), v["payload"].clone()).unwrap()
            })
            .collect()
    }

    pub fn replay(name: &str) -> (Store, Vec<Event>, Vec<Outcome>) {
        let mut store = Store::memory();
        let out = replay_into(&mut store, name, 1_000_000);
        let events = store.events("1", &[]).unwrap();
        (store, events, out)
    }

    /// Replays a Codex recording: the hooks, then what the transcripts hold.
    pub fn codex(name: &str) -> (Store, Vec<Event>) {
        let path = format!("{}/tests/fixtures/codex/0.180.0/{name}.jsonl", env!("CARGO_MANIFEST_DIR"));
        let mut store = Store::memory();
        let mut ingest = Ingest::new(Rules::parse(risk::DEFAULT_RULES).unwrap(), "/home/user".into());
        let rows: Vec<Value> = std::fs::read_to_string(path).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        let start = 1_798_840_000_000;
        for v in rows.iter().filter(|v| v["payload"].is_object()) {
            ingest.payload(&mut store, "codex", start + v["ms"].as_i64().unwrap(), v["payload"].clone()).unwrap();
        }
        let session = rows[0]["payload"]["session_id"].as_str().unwrap();
        let mut texts: Vec<(Option<&str>, String)> = vec![];
        for v in rows.iter().filter(|v| v["row"].is_object()) {
            let agent = v["agent"].as_str();
            if texts.last().is_none_or(|t| t.0 != agent) {
                texts.push((agent, String::new()));
            }
            texts.last_mut().unwrap().1 += &format!("{}\n", v["row"]);
        }
        for _ in 0..2 {
            // Twice, because the same part can be read again.
            for (agent, text) in &texts {
                let from = Source { session_id: session.to_owned(), agent_id: agent.map(str::to_owned), path: "/t.jsonl".into() };
                ingest.transcript(&store, "codex", &from, text).unwrap();
            }
        }
        let events = store.events("1", &[]).unwrap();
        (store, events)
    }

    fn of(events: &[Event], kind: Kind) -> Vec<&Event> {
        events.iter().filter(|e| e.kind == kind).collect()
    }

    fn decisions(events: &[Event]) -> Vec<&str> {
        of(events, Kind::ApprovalResolved).iter().map(|e| e.detail_str("decision").unwrap()).collect()
    }

    #[test]
    fn every_fixture_replays() {
        let dir = format!("{}/tests/fixtures/claude-code/2.1.358", env!("CARGO_MANIFEST_DIR"));
        for f in std::fs::read_dir(dir).unwrap() {
            let name = f.unwrap().path().file_stem().unwrap().to_string_lossy().into_owned();
            if name != "mcp_server_received" {
                let (_, events, _) = replay(&name);
                assert!(!of(&events, Kind::Prompt).is_empty(), "{name}");
            }
        }
    }

    #[test]
    fn approvals_are_linked_and_resolved() {
        for (name, want) in [
            ("approval_hook_allows", vec!["allowed"]),
            ("approval_terminal_yes", vec!["allowed"]),
            ("approval_hook_denies", vec!["denied"]),
            ("approval_terminal_no", vec!["denied"]),
            ("approval_identical_calls", vec!["allowed"; 3]),
            ("approval_two_subagents", vec!["allowed"; 2]),
        ] {
            let (store, events, _) = replay(name);
            assert_eq!(decisions(&events), want, "{name}");
            assert!(of(&events, Kind::ApprovalRequested).iter().all(|e| e.tool_call_id.is_some()), "{name}: every request has a call id");
            assert!(store.open_requests(None).unwrap().is_empty(), "{name}");
        }
    }

    #[test]
    fn two_subagents_with_one_command_get_their_own_calls() {
        let (_, events, _) = replay("approval_two_subagents");
        let req = of(&events, Kind::ApprovalRequested);
        assert_eq!(req.len(), 2);
        for r in req {
            let start = events.iter().find(|e| e.kind == Kind::ToolStart && e.tool_call_id == r.tool_call_id).unwrap();
            assert_eq!(start.agent_id, r.agent_id);
        }
    }

    #[test]
    fn unanswered_approval_stays_open() {
        for name in ["approval_hook_timeout", "approval_hook_crash"] {
            let (store, events, _) = replay(name);
            // The recording ends with the prompt still on screen, or with the session closing.
            let ended = !of(&events, Kind::SessionEnd).is_empty();
            assert_eq!(store.open_requests(None).unwrap().len(), if ended { 0 } else { 1 }, "{name}");
            assert!(!decisions(&events).contains(&"allowed"), "{name}");
        }
    }

    #[test]
    fn questions_and_compaction() {
        let (_, events, _) = replay("question_asked");
        let (q, a) = (of(&events, Kind::QuestionAsked), of(&events, Kind::QuestionAnswered));
        assert_eq!((q.len(), a.len()), (1, 1));
        assert_eq!((a[0].ref_id, a[0].summary.as_str(), a[0].actor), (Some(q[0].id), "Red", Actor::User));
        assert!(of(&events, Kind::ApprovalRequested).is_empty(), "a question is not an approval");

        for name in ["compact_manual", "compact_auto"] {
            let (_, events, _) = replay(name);
            let c = of(&events, Kind::ContextCompacted);
            assert_eq!(c.len(), 1);
            assert!(c[0].detail_str("summary").unwrap().starts_with("1. Primary Request"));
            assert!(!c[0].detail_str("summary").unwrap().contains("</summary>"));
        }
    }

    #[test]
    fn events_cannot_be_changed() {
        let (store, _, _) = replay("question_asked");
        assert!(store.exec("UPDATE events SET summary = 'x'", &[]).is_err());
    }

    #[test]
    fn transcript_links_text_to_calls() {
        let line = |id: &str, block: Value| json!({"type": "assistant", "message": {"id": id, "content": [block], "usage": {"input_tokens": 5, "output_tokens": 2}}}).to_string();
        let t = [
            line("m1", json!({"type": "text", "text": "Because A."})),
            line("m1", json!({"type": "tool_use", "id": "t1"})),
            line("m2", json!({"type": "tool_use", "id": "t2"})),
        ]
        .join("\n");
        let got = adapter::claude::Claude.read_transcript(&t, true);
        assert_eq!(got.stated, [("t1".to_owned(), "Because A.".to_owned())]);
        assert_eq!(got.context_used, Some(7));
    }

    #[test]
    fn secrets_never_reach_the_database() {
        let mut store = Store::memory();
        let mut ingest = Ingest::new(Rules::parse(risk::DEFAULT_RULES).unwrap(), "/home/user".into());
        let secret = format!("{}{}", "sk-ant-", "api03-SECRETSECRETSECRET");
        let p = json!({"session_id": "s", "hook_event_name": "PreToolUse", "tool_name": "Bash", "tool_use_id": "t", "cwd": "/",
                       "tool_input": {"command": format!("API_KEY={secret} ./run")}});
        ingest.payload(&mut store, "claude-code", 1, p).unwrap();
        let all: String = store.db.query_row("SELECT (SELECT group_concat(body) FROM raw) || (SELECT group_concat(detail || summary) FROM events)", [], |r| r.get(0)).unwrap();
        assert!(!all.contains("SECRETSECRET"), "{all}");
    }

    // ---------- Codex ----------

    #[test]
    fn codex_failures_come_from_the_transcript() {
        let (store, events) = codex("commands");
        let failed: Vec<(&str, &str)> = of(&events, Kind::ToolError).iter().map(|e| (e.summary.as_str(), e.detail["error"].as_str().unwrap().lines().next().unwrap())).collect();
        assert_eq!(failed, [("exit 3", "Exit code 3"), ("no_such_command", "Exit code 127")]);
        assert_eq!(of(&events, Kind::ToolEnd).len(), 3, "what the hooks said stays");
        let card = crate::views::card(&store, &events[0].session_id, events.last().unwrap().ts).unwrap().unwrap();
        assert_eq!((card.actions, card.failures.shown.len(), card.fixed), (3, 2, 0), "each call counts once");
        let start = of(&events, Kind::ToolStart)[0];
        assert_eq!(crate::views::intent(&store, start).unwrap().unwrap().text, "I will look first.");
    }

    #[test]
    fn a_model_error_ends_the_turn_though_no_hook_fires() {
        let (store, events) = codex("model_error");
        let end = of(&events, Kind::TurnEnd);
        assert_eq!(end.len(), 1);
        assert_eq!((end[0].detail["outcome"].as_str(), end[0].summary.as_str()), (Some("failed"), "Quota exceeded. Check your plan and billing details."));
        assert_eq!(crate::views::inbox(&store, end[0].ts).unwrap().items[0].kind, "failure");
    }

    #[test]
    fn codex_approvals_resolve() {
        let (store, events) = codex("approvals");
        assert_eq!(decisions(&events), ["allowed", "denied"]);
        assert!(of(&events, Kind::ApprovalRequested).iter().all(|e| e.tool_call_id.is_some()));
        assert_eq!(of(&events, Kind::ToolError)[0].detail["outcome"], "denied");
        assert!(store.open_requests(None).unwrap().is_empty());

        assert_eq!(decisions(&codex("mcp").1), ["allowed"]);
        let (_, events) = codex("approval_rejected");
        assert_eq!((decisions(&events), &of(&events, Kind::ToolError)[0].detail["outcome"]), (vec!["closed"], &json!("refused")), "nobody asked me");
        let (store, events) = codex("approval_left_open");
        assert_eq!((decisions(&events).len(), store.open_requests(None).unwrap().len()), (0, 1));
    }

    #[test]
    fn a_patch_can_touch_several_files() {
        let (store, events) = codex("patches");
        let ends: Vec<&Event> = of(&events, Kind::ToolEnd).into_iter().filter(|e| e.detail["tool"] == "apply_patch").collect();
        assert_eq!(ends[0].paths(), ["/work/project/a.txt", "/work/project/b.txt"]);
        assert_eq!((ends[1].detail["old"].as_str(), ends[1].detail["new"].as_str()), (Some("hello\n"), Some("bye\n")));
        let card = crate::views::card(&store, &events[0].session_id, events.last().unwrap().ts).unwrap().unwrap();
        assert_eq!(card.files.shown.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(), ["b.txt", "a.txt"], "and not the patch that did not apply");

        let mut ingest = Ingest::new(Rules::parse(risk::DEFAULT_RULES).unwrap(), "/home/user".into());
        let mut store = Store::memory();
        let patch = "*** Begin Patch\n*** Delete File: tests/a_test.rs\n*** Update File: src/x.rs\n*** Move to: src/y.rs\n@@\n fn a() {}\n+unsafe fn b() {}\n*** End Patch";
        let p = json!({"session_id": "s", "turn_id": "t", "hook_event_name": "PreToolUse", "tool_name": "apply_patch", "tool_use_id": "c", "cwd": "/w", "tool_input": {"command": patch}});
        ingest.payload(&mut store, "codex", 1, p).unwrap();
        let e = store.event(1).unwrap().unwrap();
        let rules: Vec<&str> = e.risk.rules.iter().map(|r| r.rule.as_str()).collect();
        assert!(rules.contains(&"deleted-tests") && rules.contains(&"new-unsafe"), "{rules:?}");
        assert_eq!((e.category, e.paths()), (Category::Edit, vec!["/w/tests/a_test.rs", "/w/src/y.rs"]));
    }

    #[test]
    fn codex_subagents_nest() {
        let (store, events) = codex("subagents");
        let nodes = crate::views::overview(&store, events.last().unwrap().ts, true, None).unwrap();
        let (outer, inner) = (&nodes[0].agents[0], &nodes[0].agents[1]);
        assert_eq!((outer.label.as_str(), &outer.parent, outer.status), ("outer", &None, "done"));
        assert_eq!((inner.label.as_str(), &inner.parent), ("inner", &Some(outer.agent_id.clone())));
        let asked = of(&events, Kind::ApprovalRequested);
        assert_eq!(asked[0].agent_id.as_ref(), Some(&inner.agent_id));
        assert_eq!(decisions(&events), ["allowed"]);

        // Older tools: the id is in the answer, and the instructions look like a prompt.
        let mut ingest = Ingest::new(Rules::parse(risk::DEFAULT_RULES).unwrap(), "/home/user".into());
        let mut store = Store::memory();
        let base = json!({"session_id": "s", "turn_id": "t", "cwd": "/w"});
        for (ts, extra) in [
            json!({"hook_event_name": "UserPromptSubmit", "prompt": "Go"}),
            json!({"hook_event_name": "PreToolUse", "tool_name": "spawn_agent", "tool_use_id": "c", "tool_input": {"message": "Look"}}),
            json!({"hook_event_name": "PostToolUse", "tool_name": "spawn_agent", "tool_use_id": "c", "tool_input": {"message": "Look"}, "tool_response": "{\"agent_id\":\"a1\"}"}),
            json!({"hook_event_name": "SubagentStart", "agent_id": "a1", "agent_type": "default"}),
            json!({"hook_event_name": "UserPromptSubmit", "agent_id": "a1", "prompt": "Look"}),
        ].into_iter().enumerate() {
            let mut p = base.clone();
            p.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            ingest.payload(&mut store, "codex", ts as i64 + 1, p).unwrap();
        }
        assert_eq!(store.events("kind = 'prompt'", &[]).unwrap().len(), 1);
        assert_eq!(crate::views::overview(&store, 10, true, None).unwrap()[0].agents[0].label, "Look");
    }

    #[test]
    fn codex_questions() {
        let (_, events) = codex("question");
        let (q, a) = (of(&events, Kind::QuestionAsked), of(&events, Kind::QuestionAnswered));
        assert_eq!((q[0].summary.as_str(), a[0].summary.as_str(), a[0].ref_id), ("Which colour?", "Red", Some(q[0].id)));
        assert_eq!(a[0].detail["answers"], json!({"Which colour?": "Red"}));

        // The agent did not wait for this one, so it is still open after the turn, until my next prompt.
        let (mut store, events) = codex("question_async");
        assert_eq!(of(&events, Kind::QuestionAsked)[0].detail["questions"][0]["options"][0]["label"], "Red");
        store.exec("DELETE FROM settings", &[]).unwrap();
        let mut ingest = Ingest::new(Rules::parse(risk::DEFAULT_RULES).unwrap(), "/home/user".into());
        let base = json!({"session_id": "s", "turn_id": "t", "cwd": "/w"});
        let q = json!({"questions": [{"title": "Which colour?", "options": ["Red"]}]});
        let mut send = |store: &mut Store, ts: i64, extra: Value| {
            let mut p = base.clone();
            p.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            ingest.payload(store, "codex", ts, p).unwrap();
        };
        send(&mut store, 1, json!({"hook_event_name": "UserPromptSubmit", "prompt": "Ask"}));
        send(&mut store, 2, json!({"hook_event_name": "PreToolUse", "tool_name": "request_user_input_async", "tool_use_id": "q", "tool_input": q}));
        send(&mut store, 3, json!({"hook_event_name": "Stop", "last_assistant_message": "Carrying on"}));
        assert_eq!(store.open_requests(Some("s")).unwrap().len(), 1);
        send(&mut store, 4, json!({"hook_event_name": "UserPromptSubmit", "prompt": "Red"}));
        let answer = store.events("session_id = 's' AND kind = 'question_answered'", &[]).unwrap().remove(0);
        assert_eq!((answer.summary.as_str(), answer.detail["decision"].is_null()), ("Red", true));
    }

    #[test]
    fn codex_compaction_has_no_summary_to_show() {
        for name in ["compact_manual", "compact_auto"] {
            let (store, events) = codex(name);
            assert_eq!(of(&events, Kind::ContextCompacted).len(), 1, "{name}");
            let v = crate::views::state(&store, &events[0].session_id).unwrap().unwrap();
            assert_eq!((&v["base"]["text"], v["possibly_dropped"].as_array().unwrap().len()), (&json!(""), 0), "{name}");
            assert_eq!(v["context"]["window"], 258_400, "{name}");
        }
    }

    #[test]
    fn a_background_command_ends_after_the_turn() {
        let (_, events) = codex("background");
        let (turn, end) = (of(&events, Kind::TurnEnd)[0], of(&events, Kind::ToolError));
        assert!(end.len() == 1 && end[0].detail["error"].as_str().unwrap().starts_with("Exit code 4"));
        assert!(end[0].id > turn.id);
    }

    #[test]
    fn every_codex_fixture_replays() {
        for f in std::fs::read_dir(format!("{}/tests/fixtures/codex/0.180.0", env!("CARGO_MANIFEST_DIR"))).unwrap() {
            let name = f.unwrap().path().file_stem().unwrap().to_string_lossy().into_owned();
            let (_, events) = codex(&name);
            assert!(!of(&events, Kind::Prompt).is_empty(), "{name}");
            let starts = of(&events, Kind::SessionStart);
            assert!(!starts.is_empty(), "{name}");
        }
    }

    #[test]
    fn a_call_ends_once_if_the_transcript_is_read_before_the_hook() {
        let mut store = Store::memory();
        let mut ingest = Ingest::new(Rules::parse(risk::DEFAULT_RULES).unwrap(), "/home/user".into());
        let call = |event: &str| json!({"session_id": "s", "turn_id": "t", "cwd": "/w", "hook_event_name": event, "tool_name": "Bash", "tool_use_id": "x", "tool_input": {"command": "false"}, "tool_response": ""});
        ingest.payload(&mut store, "codex", 1, call("PreToolUse")).unwrap();
        let from = Source { session_id: "s".into(), agent_id: None, path: "/t.jsonl".into() };
        let row = json!({"payload": {"type": "item_completed", "completed_at_ms": 2, "item": {"type": "CommandExecution", "id": "x", "status": "failed", "exit_code": 1}}});
        ingest.transcript(&store, "codex", &from, &row.to_string()).unwrap();
        ingest.payload(&mut store, "codex", 3, call("PostToolUse")).unwrap();
        let kinds: Vec<Kind> = store.events("1", &[]).unwrap().iter().map(|e| e.kind).collect();
        assert_eq!(kinds, [Kind::ToolStart, Kind::ToolError]);
    }

    #[test]
    fn a_second_failure_does_not_fix_the_first() {
        let mut store = Store::memory();
        let mut ingest = Ingest::new(Rules::parse(risk::DEFAULT_RULES).unwrap(), "/home/user".into());
        let from = Source { session_id: "s".into(), agent_id: None, path: "/t.jsonl".into() };
        for (i, code) in [1, 1, 0].into_iter().enumerate() {
            let (id, ts) = (format!("x{i}"), 10 * i as i64 + 1);
            for (at, event) in [(ts, "PreToolUse"), (ts + 1, "PostToolUse")] {
                let call = json!({"session_id": "s", "turn_id": "t", "cwd": "/w", "hook_event_name": event, "tool_name": "Bash", "tool_use_id": id, "tool_input": {"command": "make"}, "tool_response": ""});
                ingest.payload(&mut store, "codex", at, call).unwrap();
            }
            let item = json!({"type": "CommandExecution", "id": id, "status": if code == 0 { "completed" } else { "failed" }, "exit_code": code});
            let row = json!({"payload": {"type": "item_completed", "completed_at_ms": ts + 1, "item": item}});
            ingest.transcript(&store, "codex", &from, &row.to_string()).unwrap();
            let card = crate::views::card(&store, "s", 99).unwrap().unwrap();
            assert_eq!((card.failures.shown.len(), card.fixed), [(1, 0), (2, 0), (0, 2)][i]);
        }
    }

    #[test]
    fn a_session_that_never_began_is_ignored() {
        let mut store = Store::memory();
        let mut ingest = Ingest::new(Rules::parse(risk::DEFAULT_RULES).unwrap(), "/home/user".into());
        ingest.payload(&mut store, "codex", 1, json!({"session_id": "s", "hook_event_name": "SessionEnd", "reason": "other", "cwd": "/w"})).unwrap();
        assert!(store.events("1", &[]).unwrap().is_empty());
    }

    /// Both agents name the files of an edit before and after it, and a command names its output.
    #[test]
    fn calls_name_their_files() {
        let home = Path::new("/home/me");
        let of = |harness: &str, hook: &str, p: Value| {
            let mut all = json!({"session_id": "s", "hook_event_name": hook, "cwd": "/w", "tool_use_id": "1"});
            all.as_object_mut().unwrap().extend(p.as_object().unwrap().clone());
            named_files(harness, &all, home).iter().map(|p| p.to_string_lossy().into_owned()).collect::<Vec<_>>()
        };
        let patch = "*** Begin Patch\n*** Update File: a.rs\n@@\n-x\n+y\n*** Update File: old.rs\n*** Move to: new.rs\n@@\n-x\n+y\n*** Delete File: gone.rs\n*** End Patch\n";
        for hook in ["PreToolUse", "PostToolUse"] {
            let mut found = of("codex", hook, json!({"tool_name": "apply_patch", "tool_input": {"command": patch}}));
            found.sort();
            assert_eq!(found, ["/w/a.rs", "/w/gone.rs", "/w/new.rs", "/w/old.rs"]);
            assert_eq!(of("claude-code", hook, json!({"tool_name": "Edit", "tool_input": {"file_path": "/w/a.rs", "old_string": "x", "new_string": "y"}})), ["/w/a.rs"]);
            assert_eq!(of("claude-code", hook, json!({"tool_name": "Bash", "tool_input": {"command": "cd d && ./make > out.txt 2>/dev/null"}})), ["/w/d/out.txt"]);
        }
        assert!(of("claude-code", "PreToolUse", json!({"tool_name": "Read", "tool_input": {"file_path": "/w/a.rs"}})).is_empty());
    }
}
