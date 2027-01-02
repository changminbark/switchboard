//! Everything the UI shows, computed from the event log on read.
use crate::{archive, changes};
use crate::event::{Actor, Category, Event, Kind, Level};
use crate::layout::{Key, Layout, PINNED, Place, Show};
use crate::link::copy::{Off, here_hidden};
use crate::store::Store;
use anyhow::Result;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

const DAY: i64 = 86_400_000;
/// The inbox looks this far back.
const INBOX_DAYS: i64 = 14;
/// A session with no events for this long no longer counts as working.
const QUIET_AFTER: i64 = 2 * 3_600_000;
/// In the terminal, text can reach us after the tool call it introduces (docs/claude-code.md, question 5).
const TEXT_LAG: i64 = 2_000;
const CARD_LINES: usize = 5;

// ---------- stated intent ----------

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Intent {
    pub text: String,
    /// "transcript" is an exact link, "live" is matched by time, "description" is the call's own field.
    pub source: &'static str,
}

/// What the agent said before each call in a session.
struct Said {
    exact: HashMap<String, String>,
    live: Vec<(i64, Option<String>, String)>,
    ends: Vec<(i64, Option<String>)>,
}

impl Said {
    fn load(store: &Store, session: &str) -> Result<Self> {
        let mut q = store.db.prepare_cached(
            "SELECT s.tool_call_id, s.body FROM stated s JOIN events e ON e.tool_call_id = s.tool_call_id WHERE e.session_id = ? AND e.kind = 'tool_start'",
        )?;
        let exact = q.query_map([session], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
        let mut q = store.db.prepare_cached("SELECT ts, agent_id, body FROM texts WHERE session_id = ? ORDER BY ts")?;
        let live = q.query_map([session], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<rusqlite::Result<_>>()?;
        let mut q = store.db.prepare_cached("SELECT ts, agent_id FROM events WHERE session_id = ? AND kind IN ('tool_end', 'tool_error', 'prompt') ORDER BY ts")?;
        let ends = q.query_map([session], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
        Ok(Said { exact, live, ends })
    }

    fn before(&self, e: &Event) -> Option<Intent> {
        if let Some(t) = e.tool_call_id.as_ref().and_then(|c| self.exact.get(c)) {
            return Some(Intent { text: t.clone(), source: "transcript" });
        }
        let prev = self.ends.iter().rev().find(|(ts, a)| *ts < e.ts && *a == e.agent_id).map_or(0, |x| x.0);
        let live = self.live.iter().find(|(ts, a, t)| *a == e.agent_id && *ts > prev && *ts <= e.ts + TEXT_LAG && !t.trim().is_empty());
        live.map(|x| Intent { text: x.2.trim().to_owned(), source: "live" })
            .or_else(|| e.detail_str("description").map(|d| Intent { text: d.to_owned(), source: "description" }))
    }
}

pub fn intent(store: &Store, e: &Event) -> Result<Option<Intent>> {
    Ok(Said::load(store, &e.session_id)?.before(e))
}

// ---------- inbox ----------

#[derive(Debug, Clone, Serialize)]
pub struct InboxItem {
    pub event: Value,
    /// approval | question | failure | finished
    pub kind: &'static str,
    pub level: Level,
    pub goal: String,
    /// The user's name for the session.
    pub name: Option<String>,
    #[serde(flatten)]
    pub place: Place,
    pub intent: Option<Intent>,
    pub since: i64,
}

#[derive(Debug, Serialize)]
pub struct Inbox {
    pub items: Vec<InboxItem>,
    /// Hidden by the focus.
    pub held: usize,
    pub working: usize,
    /// Finished work waiting for review, in all projects.
    pub to_review: usize,
    pub review_limit: usize,
    /// The projects, groups and sessions being focused on. Empty if there is no focus.
    pub focus: Vec<String>,
    /// Everything is held back, whatever the focus is. Kept apart from it, so that the focus returns afterwards.
    pub muted: bool,
}

pub fn inbox(store: &Store, now: i64) -> Result<Inbox> {
    build_inbox(store, now, crate::layout::focus(store)?, crate::attention::muted(store)?, Scope::Map)
}

/// Which sessions count. Of the others, only the critical approvals do.
#[derive(Clone, Copy, PartialEq)]
enum Scope {
    /// Not the deleted ones, or those of hidden machines. Nothing at all of a disconnected machine.
    Map,
    /// Those of hidden machines too.
    Machines,
    /// All, for when I look at one of them.
    All,
}

fn build_inbox(store: &Store, now: i64, focus: Vec<String>, muted: bool, scope: Scope) -> Result<Inbox> {
    let mut q = store.db.prepare_cached("SELECT session_id, MAX(ts) FROM events WHERE ts > ? GROUP BY session_id")?;
    let sessions: Vec<(String, i64)> = q.query_map([now - INBOX_DAYS * DAY], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
    let mut q = store.db.prepare_cached("SELECT event_id FROM cleared")?;
    let cleared: HashSet<i64> = q.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;

    let layout = Layout::load(store)?;
    let off = Off::load(store)?;

    let mut open: HashMap<String, Vec<(&'static str, Event)>> = HashMap::new();
    for r in store.open_requests(None)? {
        let kind = if r.kind == Kind::QuestionAsked { "question" } else { "approval" };
        open.entry(r.session_id.clone()).or_default().push((kind, r));
    }
    let mut items = vec![];
    let mut working = 0;
    for (session, last_seen) in sessions {
        if scope != Scope::All && off.gone(&session) {
            continue;
        }
        let hidden = match scope {
            Scope::Map => layout.trashed(&session) || off.hidden(&session),
            Scope::Machines => layout.trashed(&session),
            Scope::All => false,
        };
        let mut found = open.remove(&session).unwrap_or_default();
        let state = store.db.query_row(
            "SELECT id FROM events WHERE session_id = ? AND agent_id IS NULL AND kind IN ('prompt', 'turn_end', 'interrupted') ORDER BY ts DESC, id DESC LIMIT 1",
            [&session],
            |r| r.get::<_, i64>(0),
        );
        if let Some(e) = state.optional()?.map(|id| store.event(id)).transpose()?.flatten() {
            match e.kind {
                Kind::TurnEnd if e.detail_str("outcome") == Some("failed") => found.push(("failure", e)),
                Kind::TurnEnd => found.push(("finished", e)),
                Kind::Prompt if found.is_empty() && now - last_seen < QUIET_AFTER && !ended(store, &session)? && !layout.trashed(&session) && !off.hidden(&session) => working += 1,
                _ => {}
            }
        }
        found.retain(|(kind, e)| !cleared.contains(&e.id) && (!hidden || (*kind == "approval" && e.risk.level == Level::Critical)));
        if found.is_empty() {
            continue;
        }
        let goal = goal(store, &session)?.map(|g| g.summary).unwrap_or_default();
        let (name, place) = (user_state(store, &session)?.name, layout.place(&session));
        for (kind, e) in found {
            let intent = if kind == "approval" { intent(store, &e)? } else { None };
            items.push(InboxItem { kind, level: e.risk.level, goal: goal.clone(), name: name.clone(), place, intent, since: e.ts, event: light(&e, true) });
        }
    }

    let current = match store.setting("current_session")? {
        Some(s) => layout.place(&s).project,
        None => None,
    };
    let is_critical = |i: &InboxItem| i.kind == "approval" && i.level == Level::Critical;
    let to_review = items.iter().filter(|i| i.kind == "finished").count();
    let before = items.len();
    let keys: Vec<Key> = focus.iter().filter_map(|f| Key::parse(f)).collect();
    if muted || !keys.is_empty() {
        items.retain(|i| is_critical(i) || !muted && keys.iter().any(|k| k.holds(i.event["session_id"].as_str().unwrap_or_default(), i.place)));
    }
    let held = before - items.len();
    items.sort_by_key(|i| (!is_critical(i), current.is_none() || i.place.project != current, i.since));
    let review_limit = store.setting("review_limit")?.and_then(|s| s.parse().ok()).unwrap_or(3);
    Ok(Inbox { items, held, working, to_review, review_limit, focus, muted })
}

pub fn ended(store: &Store, session: &str) -> Result<bool> {
    let last: Option<String> = store
        .db
        .query_row("SELECT kind FROM events WHERE session_id = ? AND kind IN ('session_start', 'session_end') ORDER BY ts DESC, id DESC LIMIT 1", [session], |r| r.get(0))
        .optional()?;
    Ok(last.as_deref() == Some("session_end"))
}

/// The folder a session was started in.
pub fn start_dir(store: &Store, session: &str) -> Result<Option<String>> {
    let mut q = store.db.prepare_cached("SELECT cwd FROM events WHERE session_id = ? AND cwd IS NOT NULL ORDER BY ts, id LIMIT 1")?;
    Ok(q.query_row([session], |r| r.get(0)).optional()?)
}

/// The user's first prompt in the session.
pub fn goal(store: &Store, session: &str) -> Result<Option<Event>> {
    Ok(store.events("id = (SELECT id FROM events WHERE session_id = ? AND kind = 'prompt' AND actor = 'user' ORDER BY ts, id LIMIT 1)", &[&session])?.pop())
}

/// An event without its large fields. `inbox` keeps what is needed to decide: the agent's closing message, and
/// everything that a request would do.
pub fn light(e: &Event, inbox: bool) -> Value {
    let mut v = serde_json::to_value(e).unwrap_or_default();
    if let Some(d) = v["detail"].as_object_mut() {
        if !inbox || e.kind != Kind::ApprovalRequested {
            for k in ["output", "old", "new", "summary", "input", "plan_text", "text"] {
                d.shift_remove(k);
            }
        }
        if !inbox {
            d.shift_remove("message");
        }
    }
    v
}

// ---------- sessions ----------

#[derive(Debug, Serialize)]
pub struct SessionRow {
    pub session_id: String,
    pub harness: String,
    /// The path of its repository.
    pub folder: Option<String>,
    /// The folder it was started in.
    pub cwd: Option<String>,
    /// The user wants it on the map until then, however old it is.
    #[serde(skip)]
    pub shown_until: i64,
    #[serde(flatten)]
    pub place: Place,
    pub name: Option<String>,
    pub color: Option<String>,
    #[serde(skip)]
    pub at: Option<(f64, f64)>,
    pub goal: String,
    pub last_seen: i64,
    pub ended: bool,
}

/// The latest sessions, any the user put on the map, and `open` whatever its age. Not those in the trash, or on a machine
/// that is off the map.
pub fn sessions(store: &Store, open: Option<&str>) -> Result<Vec<SessionRow>> {
    sessions_in(store, open, Scope::Map)
}

fn sessions_in(store: &Store, open: Option<&str>, scope: Scope) -> Result<Vec<SessionRow>> {
    let mut q = store.db.prepare_cached(
        "SELECT session_id, harness, MAX(ts), (SELECT project FROM events p WHERE p.session_id = e.session_id ORDER BY ts DESC, id DESC LIMIT 1),
         (SELECT COALESCE(shown_until, 0) FROM sessions s WHERE s.session_id = e.session_id) AS shown
         FROM events e WHERE session_id NOT IN (SELECT session_id FROM sessions WHERE trash_id IS NOT NULL)
         GROUP BY session_id HAVING session_id IS ?1 OR NOT (
           EXISTS (SELECT 1 FROM machines m WHERE (NOT m.connect OR m.hidden AND NOT ?2) AND e.session_id >= 'm' || m.id || '.' AND e.session_id < 'm' || m.id || '/')
           OR (?3 AND e.session_id NOT GLOB 'm[0-9]*.*'))
         ORDER BY session_id IS ?1 DESC, COALESCE(shown, 0) DESC, MAX(ts) DESC LIMIT 200",
    )?;
    type Found = (String, String, i64, Option<String>, Option<i64>);
    let rows: Vec<Found> =
        q.query_map(params![open, scope == Scope::Machines, scope == Scope::Map && here_hidden(store)?], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?.collect::<rusqlite::Result<_>>()?;
    let layout = Layout::load(store)?;
    rows.into_iter()
        .map(|(session_id, harness, last_seen, folder, shown)| {
            let goal = goal(store, &session_id)?.map(|g| g.summary).unwrap_or_default();
            let ended = ended(store, &session_id)?;
            let (place, Mine { name, color, at, .. }) = (layout.place(&session_id), user_state(store, &session_id)?);
            let cwd = start_dir(store, &session_id)?;
            Ok(SessionRow { cwd, shown_until: shown.unwrap_or(0), goal, ended, session_id, harness, folder, place, name, color, at, last_seen })
        })
        .collect()
}

// ---------- canvas ----------

/// A session as the canvas draws it.
#[derive(Debug, Serialize)]
pub struct Node {
    pub session_id: String,
    pub folder: Option<String>,
    pub cwd: Option<String>,
    #[serde(flatten)]
    pub place: Place,
    pub name: Option<String>,
    pub color: Option<String>,
    /// Where the user put it on the map. Only used while it is unsorted.
    pub at: Option<(f64, f64)>,
    pub harness: String,
    pub goal: String,
    /// approval | question | failure | finished | working | interrupted | quiet | ended
    pub status: &'static str,
    /// The user keeps it on the map.
    pub pinned: bool,
    /// It is only on the map while the user looks at it.
    pub visiting: bool,
    pub level: Option<Level>,
    /// When it got into this state.
    pub since: i64,
    pub started: i64,
    pub agents: Vec<AgentNode>,
    /// The session of the agent that started it.
    pub parent: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct AgentNode {
    pub agent_id: String,
    /// The subagent that started it, if it was not the main agent.
    pub parent: Option<String>,
    pub label: String,
    /// waiting | working | done
    pub status: &'static str,
}

/// Whether the user took it off the map and nothing has happened since that they would want to see.
fn hidden(store: &Store, session: &str) -> Result<bool> {
    let mut q = store.db.prepare_cached(
        "SELECT NOT EXISTS (SELECT 1 FROM events e WHERE e.session_id = s.session_id AND e.ts > s.hidden_at
           AND (kind IN ('approval_requested', 'question_asked') OR (agent_id IS NULL AND kind IN ('prompt', 'turn_end'))))
         FROM sessions s WHERE session_id = ? AND hidden_at IS NOT NULL",
    )?;
    Ok(q.query_row([session], |r| r.get(0)).optional()?.unwrap_or(false))
}

fn shown(store: &Store, session: &str) -> Result<Show> {
    let pinned = store.db.prepare_cached("SELECT 1 FROM sessions WHERE session_id = ? AND shown_until = ?")?.exists(params![session, PINNED])?;
    Ok(if pinned { Show::Pin } else if hidden(store, session)? { Show::Hide } else { Show::Default })
}

/// Sessions worth drawing: those that need the user, were active in the last day or were put there, except the
/// ones the user hid. `all` adds the rest, and `open` is the one the user is looking at, which is always drawn.
pub fn overview(store: &Store, now: i64, all: bool, open: Option<&str>) -> Result<Vec<Node>> {
    draw(store, now, all, open, Scope::Map)
}

/// The sessions that run now, those of hidden machines included.
pub fn everywhere(store: &Store, now: i64) -> Result<Vec<Node>> {
    let mut all = draw(store, now, true, None, Scope::Machines)?;
    let needs = ["approval", "question", "failure", "finished"];
    all.retain(|n| needs.contains(&n.status) || n.status != "ended" && now - n.since < DAY);
    Ok(all)
}

fn draw(store: &Store, now: i64, all: bool, open: Option<&str>, scope: Scope) -> Result<Vec<Node>> {
    let mut needs: HashMap<String, InboxItem> = HashMap::new();
    for i in build_inbox(store, now, vec![], false, scope)?.items {
        // Items are sorted with critical ones first, so the first one per session is the one to show.
        needs.entry(i.event["session_id"].as_str().unwrap_or_default().to_owned()).or_insert(i);
    }
    let mut out = vec![];
    let off = Off::load(store)?;
    for s in sessions_in(store, open, scope)? {
        let need = needs.remove(&s.session_id);
        let old = need.is_none() && s.shown_until <= now && (s.ended || now - s.last_seen > DAY);
        let away = scope == Scope::Map && (off.gone(&s.session_id) || off.hidden(&s.session_id));
        let visiting = away || !all && (old || hidden(store, &s.session_id)?);
        if visiting && open != Some(&s.session_id) {
            continue;
        }
        let started = store.db.query_row("SELECT MIN(ts) FROM events WHERE session_id = ?", [&s.session_id], |r| r.get(0))?;
        let (status, level, since) = match &need {
            Some(n) => (n.kind, (n.kind == "approval").then_some(n.level), n.since),
            None => (phase(store, &s.session_id, s.last_seen, now)?, None, s.last_seen),
        };
        let agents = agents(store, &s.session_id)?;
        let parent = store.db.query_row("SELECT parent FROM sessions WHERE session_id = ?", [&s.session_id], |r| r.get(0)).optional()?.flatten();
        out.push(Node { visiting, pinned: s.shown_until == PINNED, status, level, since, started, agents, parent, session_id: s.session_id, folder: s.folder, cwd: s.cwd, place: s.place, name: s.name, color: s.color, at: s.at, harness: s.harness, goal: s.goal });
    }
    // Oldest first and never by urgency, so a card keeps its place while its state changes.
    out.sort_by(|a, b| (a.started, &a.session_id).cmp(&(b.started, &b.session_id)));
    Ok(out)
}

/// Finished actions by category. One that is waiting or was denied has not happened.
fn carried_out<'a>(events: impl Iterator<Item = &'a Event>) -> HashMap<&'static str, usize> {
    let mut counts = HashMap::new();
    let mut seen = HashSet::new();
    // A call has two ends if it turned out later that it had failed.
    for e in events.filter(|e| matches!(e.kind, Kind::ToolEnd | Kind::ToolError) && !matches!(e.detail_str("outcome"), Some("denied" | "refused")) && seen.insert(e.ref_id.unwrap_or(-e.id))) {
        *counts.entry(e.category.as_str()).or_default() += 1;
    }
    counts
}

/// What a session that needs nothing is doing.
fn phase(store: &Store, session: &str, last_seen: i64, now: i64) -> Result<&'static str> {
    if ended(store, session)? {
        return Ok("ended");
    }
    let last: Option<String> = store
        .db
        .query_row(
            "SELECT kind FROM events WHERE session_id = ? AND agent_id IS NULL AND kind IN ('prompt', 'turn_end', 'interrupted') ORDER BY ts DESC, id DESC LIMIT 1",
            [session],
            |r| r.get(0),
        )
        .optional()?;
    Ok(match last.as_deref() {
        Some("prompt") if now - last_seen < QUIET_AFTER => "working",
        Some("interrupted") => "interrupted",
        _ => "quiet",
    })
}

/// Subagents started since the last prompt, plus any still running.
fn agents(store: &Store, session: &str) -> Result<Vec<AgentNode>> {
    let starts = store.events("session_id = ? AND kind = 'subagent_start'", &[&session])?;
    if starts.is_empty() {
        return Ok(vec![]);
    }
    let latest_prompt: i64 = store.db.query_row("SELECT COALESCE(MAX(ts), 0) FROM events WHERE session_id = ? AND kind = 'prompt' AND actor = 'user'", [session], |r| r.get(0))?;
    let over = ended(store, session)?;
    let stops = store.events("session_id = ? AND kind = 'subagent_stop'", &[&session])?;
    let spawns = store.events("session_id = ? AND kind = 'tool_end' AND category = 'delegate'", &[&session])?;
    let open = store.open_requests(Some(session))?;
    let mut out: Vec<AgentNode> = vec![];
    for s in starts {
        let Some(id) = s.agent_id.clone() else { continue };
        // A resumed subagent starts more than once.
        if out.iter().any(|a| a.agent_id == id) {
            continue;
        }
        let done = over || stops.iter().any(|e| e.agent_id == s.agent_id && e.ts >= s.ts);
        if done && s.ts < latest_prompt {
            continue;
        }
        let spawn = spawns.iter().find(|e| e.detail_str("spawned_agent_id") == Some(&id));
        out.push(AgentNode {
            parent: spawn.and_then(|e| e.agent_id.clone()),
            label: spawn.and_then(|e| e.detail_str("description")).or(s.detail_str("agent_type")).unwrap_or("subagent").to_owned(),
            status: if open.iter().any(|r| r.agent_id == s.agent_id) { "waiting" } else if done { "done" } else { "working" },
            agent_id: id,
        });
    }
    Ok(out)
}

// ---------- re-entry card ----------

/// One line on the card. `events` are the timeline entries behind it.
#[derive(Debug, Serialize)]
pub struct Line {
    pub text: String,
    pub events: Vec<i64>,
}

#[derive(Debug, Default, Serialize)]
pub struct Lines {
    pub shown: Vec<Line>,
    pub more: usize,
}

impl Lines {
    /// Keeps the most recent lines, so the card always fits.
    fn latest(mut all: Vec<Line>) -> Self {
        let more = all.len().saturating_sub(CARD_LINES);
        Lines { shown: all.split_off(more), more }
    }
}

#[derive(Debug, Serialize)]
pub struct Card {
    pub session_id: String,
    #[serde(flatten)]
    pub place: Place,
    pub name: Option<String>,
    pub color: Option<String>,
    pub harness: String,
    pub goal: Option<Line>,
    pub latest_ask: Option<Line>,
    pub note: Option<String>,
    /// Whether the user wants it on the map.
    pub show: Show,
    pub last_reviewed: Option<i64>,
    pub files: Lines,
    pub failures: Lines,
    /// Failures whose exact command later succeeded.
    pub fixed: usize,
    pub compactions: Lines,
    /// Whether I prompted or answered it since. Its reply may be only words, which the numbers do not show.
    pub acted: bool,
    pub actions: usize,
    /// Actions by category.
    pub counts: HashMap<&'static str, usize>,
    pub needs: Vec<InboxItem>,
    pub status: &'static str,
    /// What the main agent said at the end of its latest turn.
    pub last_message: Option<String>,
    /// The recording starts partway through the session.
    pub incomplete: bool,
    /// Its entry in the archive, if saved.
    pub archived: Option<i64>,
    /// The folder it was started in.
    pub cwd: Option<String>,
    pub trashed: bool,
}

pub fn card(store: &Store, session: &str, now: i64) -> Result<Option<Card>> {
    let events = store.session(session)?;
    let Some(last) = events.last() else { return Ok(None) };
    let Mine { note, name, color, .. } = user_state(store, session)?;
    let last_reviewed = last_reviewed(store, session)?;
    let new: Vec<&Event> = events.iter().filter(|e| e.ts > last_reviewed.unwrap_or(0)).collect();
    let line = |e: &Event, text: &str| Line { text: text.to_owned(), events: vec![e.id] };

    let mut files: Vec<Line> = vec![];
    for e in new.iter().filter(|e| e.kind == Kind::ToolEnd && matches!(e.category, Category::Edit | Category::Memory)) {
        for path in e.paths() {
            let path = relative(path, e.cwd.as_deref());
            // Moves a file edited again to the end, so the latest edits are the ones shown.
            let mut l = files.iter().position(|l| l.text == path).map_or(Line { text: path, events: vec![] }, |i| files.remove(i));
            l.events.push(e.id);
            files.push(l);
        }
    }

    let hash = |e: &Event| e.detail_str("input_hash").map(str::to_owned);
    // Calls with an error. Any other end they have was recorded before the error was known.
    let corrected: HashSet<Option<i64>> = events.iter().filter(|e| e.kind == Kind::ToolError).map(|e| e.ref_id).collect();
    let failed: Vec<&&Event> = new.iter().filter(|e| e.kind == Kind::ToolError && e.detail_str("outcome") == Some("failed")).collect();
    let (fixed, broken): (Vec<&&Event>, Vec<&&Event>) =
        failed.into_iter().partition(|f| events.iter().any(|e| e.kind == Kind::ToolEnd && e.ts > f.ts && hash(e) == hash(f) && !corrected.contains(&e.ref_id)));
    let mut failures: Vec<Line> = broken.iter().map(|e| line(e, &e.summary)).collect();
    failures.extend(new.iter().filter(|e| e.kind == Kind::TurnEnd && e.detail_str("outcome") == Some("failed")).map(|e| line(e, &e.summary)));

    let prompts: Vec<&Event> = events.iter().filter(|e| e.kind == Kind::Prompt && e.actor == Actor::User).collect();
    let compactions = new
        .iter()
        .filter(|e| e.kind == Kind::ContextCompacted)
        .map(|e| line(e, if e.detail_str("trigger") == Some("manual") { "Compacted by you" } else { "Compacted automatically" }))
        .collect();

    // A card shows its needs whatever the focus is.
    let needs: Vec<InboxItem> = build_inbox(store, now, vec![], false, Scope::All)?.items.into_iter().filter(|i| i.event["session_id"] == session).collect();
    let status = match needs.first() {
        Some(n) => n.kind,
        None => phase(store, session, last.ts, now)?,
    };
    let counts = carried_out(new.iter().copied());
    let layout = Layout::load(store)?;
    let text = |e: &Event| Line { text: e.detail_str("text").unwrap_or(&e.summary).to_owned(), events: vec![e.id] };
    Ok(Some(Card {
        session_id: session.to_owned(),
        place: layout.place(session),
        trashed: layout.trashed(session),
        cwd: start_dir(store, session)?,
        name,
        color,
        harness: last.harness.clone(),
        goal: prompts.first().map(|e| text(e)),
        latest_ask: prompts.last().filter(|_| prompts.len() > 1).map(|e| text(e)),
        note,
        show: shown(store, session)?,
        last_reviewed,
        files: Lines::latest(files),
        failures: Lines::latest(failures),
        fixed: fixed.len(),
        compactions: Lines::latest(compactions),
        acted: new.iter().any(|e| e.actor == Actor::User),
        actions: counts.values().sum(),
        counts,
        needs,
        status,
        last_message: events.iter().rev().find(|e| e.kind == Kind::TurnEnd).and_then(|e| e.detail_str("message")).map(str::to_owned),
        incomplete: incomplete(&events),
        archived: archive::of_session(store, session)?,
    }))
}

fn incomplete(events: &[Event]) -> bool {
    events.first().is_some_and(|e| !matches!(e.kind, Kind::SessionStart | Kind::InstructionsLoaded))
}

/// What the user has added to a session.
#[derive(Default)]
pub struct Mine {
    pub note: Option<String>,
    pub name: Option<String>,
    pub color: Option<String>,
    pub at: Option<(f64, f64)>,
}

pub fn user_state(store: &Store, session: &str) -> Result<Mine> {
    let mut q = store.db.prepare_cached("SELECT note, name, color, x, y FROM sessions WHERE session_id = ?")?;
    Ok(q.query_row([session], |r| Ok(Mine { note: r.get(0)?, name: r.get(1)?, color: r.get(2)?, at: r.get::<_, Option<f64>>(3)?.zip(r.get(4)?) })).optional()?.unwrap_or_default())
}

/// When the user last marked this session's work as reviewed.
fn last_reviewed(store: &Store, session: &str) -> Result<Option<i64>> {
    let mut q = store.db.prepare_cached("SELECT MAX(c.ts) FROM cleared c JOIN events e ON e.id = c.event_id WHERE e.session_id = ? AND e.kind = 'turn_end'")?;
    let marked: Option<i64> = q.query_row([session], |r| r.get(0))?;
    // Answering it counts too.
    let mut q = store.db.prepare_cached("SELECT reviewed FROM sessions WHERE session_id = ?")?;
    let replied: Option<i64> = q.query_row([session], |r| r.get(0)).optional()?.flatten();
    Ok(marked.max(replied))
}

fn relative(path: &str, cwd: Option<&str>) -> String {
    cwd.and_then(|c| path.strip_prefix(c)).map_or(path, |p| p.trim_start_matches('/')).to_owned()
}

// ---------- timeline ----------

#[derive(Debug, Default, Deserialize)]
pub struct Filter {
    pub category: Option<Category>,
    pub actor: Option<Actor>,
    /// Minimum level.
    pub risk: Option<Level>,
    pub agent: Option<String>,
    /// Text in a path, command or summary.
    pub q: Option<String>,
    pub since: Option<i64>,
    pub until: Option<i64>,
    /// mine | changes | risky
    pub preset: Option<String>,
}

impl Filter {
    /// `changed` is what a call changed, which a command's own text may not show.
    fn keeps(&self, e: &Event, changed: Option<&Vec<&Event>>) -> bool {
        let q = self.q.as_ref().filter(|q| !q.is_empty()).map(|q| q.to_lowercase());
        let has = |s: Option<&str>| s.is_some_and(|s| q.as_ref().is_some_and(|q| s.to_lowercase().contains(q)));
        self.category.is_none_or(|c| e.category == c)
            && self.actor.is_none_or(|a| e.actor == a)
            && self.risk.is_none_or(|r| e.risk.level >= r)
            && self.agent.as_ref().is_none_or(|a| e.agent_id.as_deref().unwrap_or("main") == a)
            && (q.is_none() || has(Some(&e.summary)) || e.paths().into_iter().any(|p| has(Some(p))) || has(e.detail_str("command")) || has(e.detail_str("text"))
                || changed.is_some_and(|c| c.iter().any(|c| q.as_ref().is_some_and(|q| changes::mentions(c, q)))))
            && self.since.is_none_or(|t| e.ts >= t)
            && self.until.is_none_or(|t| e.ts <= t)
            && match self.preset.as_deref() {
                Some("mine") => e.actor == Actor::User,
                Some("changes") => changed.is_some() || matches!(e.category, Category::Edit | Category::Memory) && e.kind != Kind::InstructionsLoaded,
                Some("risky") => e.risk.level >= Level::High,
                _ => true,
            }
    }
}

#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Entry {
    /// A tool call: its start merged with its end.
    Action { event: Value, end: Option<Value>, intent: Option<Intent>, changed: Vec<Value> },
    /// A run of quiet reads by one agent.
    Reads { label: String, rows: Vec<Entry> },
    Event { event: Value },
}

#[derive(Debug, Serialize)]
pub struct Turn {
    pub turn_id: Option<String>,
    pub ts: i64,
    pub rows: Vec<Entry>,
}

#[derive(Debug, Serialize)]
pub struct Timeline {
    pub last_reviewed: Option<i64>,
    pub incomplete: bool,
    pub turns: Vec<Turn>,
}

pub fn timeline(store: &Store, session: &str, f: &Filter) -> Result<Timeline> {
    let events = store.session(session)?;
    let said = Said::load(store, session)?;
    let ends: HashMap<i64, &Event> =
        events.iter().filter(|e| matches!(e.kind, Kind::ToolEnd | Kind::ToolError)).filter_map(|e| Some((e.ref_id?, e))).collect();
    let is_change = |e: &&Event| matches!(e.kind, Kind::CodeChanged | Kind::ArtifactSaved);
    let mut changed: HashMap<&str, Vec<&Event>> = HashMap::new();
    for e in events.iter().filter(is_change) {
        changed.entry(e.tool_call_id.as_deref().unwrap_or_default()).or_default().push(e);
    }
    let of = |e: &Event| e.tool_call_id.as_deref().filter(|_| e.kind == Kind::ToolStart).and_then(|c| changed.get(c));
    let mut turns: Vec<Turn> = vec![];
    for e in events.iter().filter(|e| !is_change(e) && f.keeps(e, of(e))) {
        let row = match e.kind {
            Kind::ToolEnd | Kind::ToolError if e.ref_id.is_some() => continue, // merged into its start
            Kind::ToolStart => Entry::Action { event: light(e, false), end: ends.get(&e.id).map(|e| light(e, false)), intent: said.before(e), changed: of(e).into_iter().flatten().map(|e| changes::outline(e)).collect() },
            _ => Entry::Event { event: light(e, false) },
        };
        // System events such as a late SessionEnd stay in the turn they happened in.
        if turns.last().is_none_or(|t| e.turn_id.is_some() && t.turn_id != e.turn_id) {
            turns.push(Turn { turn_id: e.turn_id.clone(), ts: e.ts, rows: vec![] });
        }
        turns.last_mut().expect("just pushed").rows.push(row);
    }
    for t in &mut turns {
        t.rows = collapse(std::mem::take(&mut t.rows));
    }
    Ok(Timeline { last_reviewed: last_reviewed(store, session)?, incomplete: incomplete(&events), turns })
}

/// Folds two or more consecutive quiet reads by the same agent into one row.
fn collapse(rows: Vec<Entry>) -> Vec<Entry> {
    let reader = |r: &Entry| match r {
        Entry::Action { event, end, .. } if event["category"] == "read" && event["risk"]["level"] == "quiet" => {
            let failed = end.as_ref().is_some_and(|e| e["kind"] == "tool_error");
            (!failed).then(|| event["agent_id"].clone())
        }
        _ => None,
    };
    let mut out: Vec<Entry> = vec![];
    let mut run: Vec<Entry> = vec![];
    let flush = |run: &mut Vec<Entry>, out: &mut Vec<Entry>| {
        if run.len() < 2 {
            return out.append(run);
        }
        let files = run.iter().filter(|r| matches!(r, Entry::Action { event, .. } if event["detail"]["tool"] == "Read")).count();
        let (other, s) = (run.len() - files, |n: usize| if n == 1 { "" } else { "s" });
        let label = match (files, other) {
            (0, n) => format!("{n} searches and read-only commands"),
            (n, 0) => format!("read {n} files"),
            (n, m) => format!("read {n} file{}, {m} other read-only call{}", s(n), s(m)),
        };
        out.push(Entry::Reads { label, rows: std::mem::take(run) });
    };
    for r in rows {
        let who = reader(&r);
        if who.is_none() || run.last().is_some_and(|l| reader(l) != who) {
            flush(&mut run, &mut out);
        }
        if who.is_some() { run.push(r) } else { out.push(r) }
    }
    flush(&mut run, &mut out);
    out
}

// ---------- one event ----------

pub fn event(store: &Store, id: i64) -> Result<Option<Value>> {
    let Some(e) = store.event(id)? else { return Ok(None) };
    let related = store.events("ref_id = ?1 OR id = ?2 OR (tool_call_id IS NOT NULL AND tool_call_id = ?3)", &[&e.id, &e.ref_id, &e.tool_call_id])?;
    let prompt = store
        .events("session_id = ?1 AND turn_id = ?2 AND kind = 'prompt'", &[&e.session_id, &e.turn_id])?
        .into_iter()
        .next()
        .map(|p| json!({"id": p.id, "text": p.detail_str("text")}));
    Ok(Some(json!({
        "event": e, "intent": intent(store, &e)?, "prompt": prompt,
        "related": related.iter().filter(|r| r.id != e.id).collect::<Vec<_>>(),
    })))
}

// ---------- reconstructed state ----------

pub fn state(store: &Store, session: &str) -> Result<Option<Value>> {
    let events = store.session(session)?;
    if events.is_empty() {
        return Ok(None);
    }
    let compactions: Vec<&Event> = events.iter().filter(|e| e.kind == Kind::ContextCompacted).collect();
    let since = compactions.last().map_or(0, |c| c.ts);
    let summary = |e: &Event| e.detail_str("summary").unwrap_or_default().to_owned();
    let prompts: Vec<&Event> = events.iter().filter(|e| e.kind == Kind::Prompt && e.actor == Actor::User).collect();

    let base = match compactions.last() {
        Some(c) => json!({"kind": "summary", "event_id": c.id, "ts": c.ts, "trigger": c.detail["trigger"], "text": summary(c)}),
        None => json!({"kind": "first_prompt", "event_id": prompts.first().map(|p| p.id), "text": prompts.first().and_then(|p| p.detail_str("text"))}),
    };
    // Not every harness shares the summary, and then there is nothing to compare.
    let known = compactions.iter().rev().take(2).filter(|c| !summary(c).is_empty()).count();
    let changed = compactions.len().checked_sub(2).filter(|_| known == 2).map(|i| {
        let (a, b) = (summary(compactions[i]), summary(compactions[i + 1]));
        similar::TextDiff::from_lines(&a, &b)
            .iter_all_changes()
            .filter(|c| c.tag() != similar::ChangeTag::Equal)
            .map(|c| json!({"sign": c.tag().to_string(), "text": c.value().trim_end()}))
            .collect::<Vec<_>>()
    });
    let dropped: Vec<Value> = compactions.last().filter(|c| !summary(c).is_empty()).map_or(vec![], |c| {
        let s = summary(c);
        prompts
            .iter()
            .filter(|p| p.ts < c.ts)
            .flat_map(|p| constraints(p.detail_str("text").unwrap_or_default()).into_iter().map(|t| (p.id, t)))
            .filter(|(_, t)| !mentions(&s, t))
            .map(|(id, t)| json!({"event_id": id, "text": t}))
            .collect()
    });

    // The latest load of each file; one loaded before the compaction may no longer be in context.
    let mut files: Vec<Value> = vec![];
    for e in events.iter().filter(|e| e.kind == Kind::InstructionsLoaded) {
        files.retain(|f| f["path"] != e.detail["path"]);
        files.push(json!({"path": e.detail["path"], "reason": e.detail["reason"], "scope": e.detail["scope"], "event_id": e.id,
                          "before_compaction": e.ts < since && e.detail["reason"] != "compact"}));
    }

    let after: Vec<&Event> = events.iter().filter(|e| e.ts > since).collect();
    let mut edited: Vec<String> = after.iter().filter(|e| e.kind == Kind::ToolEnd && e.category == Category::Edit).flat_map(|e| e.paths()).map(str::to_owned).collect();
    edited.sort();
    edited.dedup();
    let counts = carried_out(after.iter().copied());
    let (used, window): (Option<i64>, Option<i64>) =
        store.db.query_row("SELECT context_used, context_window FROM sessions WHERE session_id = ?", [session], |r| Ok((r.get(0)?, r.get(1)?))).optional()?.unwrap_or_default();
    let window = window.or_else(|| events.iter().rev().find_map(|e| e.detail["context_window"].as_i64()));

    Ok(Some(json!({
        "project": events.last().and_then(|e| e.project.as_deref()),
        "base": base,
        "compactions": compactions.iter().map(|c| json!({"event_id": c.id, "ts": c.ts})).collect::<Vec<_>>(),
        "summary_changes": changed,
        "possibly_dropped": dropped,
        "instructions": files,
        "since": {
            "prompts": after.iter().filter(|e| e.kind == Kind::Prompt && e.actor == Actor::User)
                .map(|e| json!({"event_id": e.id, "text": e.summary})).collect::<Vec<_>>(),
            "actions": counts, "files": edited,
        },
        "plan": plan(&events),
        "context": {"used": used, "window": window},
    })))
}

/// The current task list, from whichever planning tool the agent used last.
fn plan(events: &[Event]) -> Option<Value> {
    let mut tasks: Vec<Value> = vec![];
    let mut out = None;
    for e in events.iter().filter(|e| e.kind == Kind::ToolEnd) {
        // By what the event holds and not by the tool's name, which differs between harnesses.
        let d = &e.detail;
        match () {
            _ if d["plan"].is_array() => out = Some(json!({"event_id": e.id, "items": d["plan"]})),
            _ if d["plan_text"].is_string() => out = Some(json!({"event_id": e.id, "text": d["plan_text"]})),
            _ if d["task"]["subject"].is_string() && d["task"]["taskId"].is_null() => {
                tasks.push(json!({"id": d["task_id"], "content": d["task"]["subject"], "status": "pending"}));
            }
            _ if d["task"]["taskId"].is_string() => {
                for t in tasks.iter_mut().filter(|t| t["id"] == e.detail["task"]["taskId"]) {
                    for (from, to) in [("status", "status"), ("subject", "content")] {
                        if e.detail["task"][from].is_string() {
                            t[to] = e.detail["task"][from].clone();
                        }
                    }
                }
            }
            _ => continue,
        }
        if !tasks.is_empty() {
            out = Some(json!({"event_id": e.id, "items": tasks}));
        }
    }
    out
}

/// Sentences in a prompt that read like a rule the agent should keep following.
fn constraints(prompt: &str) -> Vec<String> {
    const MARKERS: &[&str] = &["never", "don't", "do not", "must", "always", "only", "without", "avoid", "make sure", "should not", "shouldn't", "constraint"];
    prompt
        .split_inclusive(['.', '\n', ';', '!'])
        .map(|s| s.trim().trim_end_matches(['.', ';', '!']).to_owned())
        .filter(|s| s.len() > 8 && s.len() < 400)
        .filter(|s| {
            let padded = format!(" {} ", s.to_lowercase().replace([',', ':'], " "));
            MARKERS.iter().any(|m| padded.contains(&format!(" {m} ")))
        })
        .collect()
}

/// True if at least half of a constraint's significant words appear in the summary. A text heuristic only.
fn mentions(summary: &str, constraint: &str) -> bool {
    const COMMON: &[&str] = &["never", "don't", "must", "always", "only", "without", "avoid", "make", "sure", "should", "constraint", "that", "this", "with", "from", "when", "have", "them", "then", "please", "your", "into"];
    let words = |s: &str| -> HashSet<String> {
        s.to_lowercase().split(|c: char| !c.is_alphanumeric() && c != '\'' && c != '_').filter(|w| w.len() > 3 && !COMMON.contains(w)).map(|w| w.chars().take(6).collect()).collect()
    };
    let (have, want) = (words(summary), words(constraint));
    want.is_empty() || want.iter().filter(|w| have.contains(*w)).count() * 2 >= want.len()
}

// ---------- success tests ----------

/// `today` is when the user's current day began. Only the browser knows the time zone.
pub fn stats(store: &Store, now: i64, today: i64) -> Result<Value> {
    let days_ago = |ts: i64| if ts >= today { 0 } else { (today - ts + DAY - 1) / DAY };
    let prompts = store.events("kind = 'prompt' AND actor = 'user' AND ts > ?", &[&(now - 28 * DAY)])?;
    let mut days: Vec<(i64, usize, usize)> = vec![]; // (days ago, prompts, switches)
    let layout = Layout::load(store)?;
    let mut prev: Option<Result<i64, &Option<String>>> = None;
    for p in &prompts {
        let ago = days_ago(p.ts);
        if days.last().is_none_or(|d| d.0 != ago) {
            days.push((ago, 0, 0));
        }
        let d = days.last_mut().expect("just pushed");
        d.1 += 1;
        // Counted by the user's own projects, so two folders in one project are not a switch. Unsorted sessions go by folder.
        let project = layout.place(&p.session_id).project.ok_or(&p.project);
        d.2 += usize::from(prev.is_some_and(|q| q != project));
        prev = Some(project);
    }
    let first: Option<i64> = store.db.query_row("SELECT MIN(ts) FROM events", [], |r| r.get(0))?;
    let mut q = store.db.prepare_cached("SELECT acted_ts - ts FROM opens WHERE acted_ts IS NOT NULL AND ts > ? ORDER BY 1")?;
    let acted: Vec<i64> = q.query_map(params![now - 28 * DAY], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    Ok(json!({
        "days": days.iter().map(|d| json!({"days_ago": d.0, "prompts": d.1, "project_switches": d.2})).collect::<Vec<_>>(),
        // Earlier days are unknown, not zero.
        "recording_for_days": first.map(days_ago),
        "open_to_act": {"count": acted.len(), "median_ms": acted.get(acted.len() / 2)},
    }))
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::ingest::tests::{replay, replay_into};

    fn session(store: &Store) -> String {
        sessions(store, None).unwrap()[0].session_id.clone()
    }

    #[test]
    fn inbox_shows_one_item_per_need() {
        for (name, kind) in [("approval_hook_allows", "finished"), ("approval_hook_denies", "finished"), ("compact_manual", "finished")] {
            let (store, ..) = replay(name);
            let i = inbox(&store, 1_100_000).unwrap();
            assert_eq!(i.items.iter().map(|i| i.kind).collect::<Vec<_>>(), [kind], "{name}");
            assert_eq!(i.to_review, 1);
        }
        // Denied in the terminal with Esc: the user was there, so nothing is needed.
        assert!(inbox(&replay("approval_terminal_no").0, 1_100_000).unwrap().items.is_empty());
    }

    /// Adds a session whose approval is still open.
    pub fn waiting(store: &mut Store, session: &str, dir: &str, command: &str, ts: i64) {
        let mut ingest = crate::ingest::Ingest::new(crate::risk::Rules::parse(crate::risk::DEFAULT_RULES).unwrap(), "/home/user".into());
        let base = json!({"session_id": session, "cwd": dir, "prompt_id": "p"});
        let tool = json!({"tool_name": "Bash", "tool_input": {"command": command}});
        for (i, extra) in [
            json!({"hook_event_name": "SessionStart"}),
            json!({"hook_event_name": "UserPromptSubmit", "prompt": format!("goal of {session}")}),
            json!({"hook_event_name": "PreToolUse", "tool_use_id": format!("call-{session}")}),
            json!({"hook_event_name": "PermissionRequest"}),
        ]
        .into_iter()
        .enumerate()
        {
            let mut p = base.clone();
            for src in [&tool, &extra] {
                p.as_object_mut().unwrap().extend(src.as_object().unwrap().clone());
            }
            ingest.payload(store, "claude-code", ts + i as i64, p).unwrap();
        }
    }

    #[test]
    fn inbox_order_is_critical_then_current_project_then_wait() {
        let mut s = Store::memory();
        waiting(&mut s, "old-other", "/b", "make", 1000);
        waiting(&mut s, "new-other", "/b", "make", 2000);
        waiting(&mut s, "current", "/a", "make", 3000);
        waiting(&mut s, "critical", "/c", "rm -rf /", 4000);
        s.set("current_session", "current").unwrap();
        let order = |s: &Store| inbox(s, 5000).unwrap().items.iter().map(|i| i.event["session_id"].as_str().unwrap().to_owned()).collect::<Vec<_>>();
        assert_eq!(order(&s), ["critical", "current", "old-other", "new-other"]);

        s.set("focus", "project:2").unwrap();
        assert_eq!(order(&s), ["critical", "current"], "focus holds everything but critical items");
        assert_eq!(inbox(&s, 5000).unwrap().held, 2);
        assert_eq!(card(&s, "old-other", 5000).unwrap().unwrap().needs.len(), 1, "a card ignores focus");
        assert_eq!(s.setting("focus").unwrap().as_deref(), Some("project:2"));
        s.set("focus", "session:new-other").unwrap();
        assert_eq!(order(&s), ["critical", "new-other"]);
        s.set("focus", "project:2\nsession:new-other").unwrap();
        assert_eq!(order(&s), ["critical", "current", "new-other"], "several can be in focus");
        assert_eq!(inbox(&s, 5000).unwrap().held, 1);
        crate::layout::shift(&s, &Key::Session("old-other".into()), "session:new-other").unwrap();
        s.set("focus", "group:1").unwrap();
        assert_eq!(order(&s), ["critical", "old-other", "new-other"]);

        s.set("muted", "1").unwrap();
        assert_eq!(order(&s), ["critical"], "muting holds the focus too");
        assert_eq!(inbox(&s, 5000).unwrap().held, 3);
        assert_eq!(overview(&s, 5000, false, None).unwrap().len(), 4, "the map still shows them");
        s.set("muted", "0").unwrap();
        assert_eq!(order(&s), ["critical", "old-other", "new-other"], "the focus is back");
    }

    #[test]
    fn card_answers_the_three_questions() {
        let (store, ..) = replay("question_asked");
        let id = session(&store);
        let c = card(&store, &id, 1_100_000).unwrap().unwrap();
        assert!(c.goal.unwrap().text.contains("red or blue"));
        assert!(c.acted && c.compactions.shown.is_empty());
        assert!(!c.incomplete);
        // Dismissing a question is not a review.
        let clear = |kind: &str| store.exec("INSERT INTO cleared SELECT id, 9000000 FROM events WHERE kind = ?", &[&kind]).unwrap();
        assert!(clear("question_asked") > 0);
        assert_eq!(card(&store, &id, 9_100_000).unwrap().unwrap().last_reviewed, None);
        // After reviewing, nothing is new.
        assert!(clear("turn_end") > 0);
        let c = card(&store, &id, 9_100_000).unwrap().unwrap();
        assert_eq!(c.last_reviewed, Some(9_000_000));
        assert_eq!(timeline(&store, &id, &Filter::default()).unwrap().last_reviewed, Some(9_000_000));
        assert!(!c.acted && c.actions == 0);
        assert!(c.goal.is_some(), "the goal stays");
    }

    #[test]
    fn card_counts_compactions_since_the_review() {
        for (name, text) in [("compact_manual", "Compacted by you"), ("compact_auto", "Compacted automatically")] {
            let (store, events, _) = replay(name);
            let id = session(&store);
            let compacted = events.iter().find(|e| e.kind == Kind::ContextCompacted).unwrap();
            let c = card(&store, &id, compacted.ts + 1).unwrap().unwrap();
            assert_eq!(c.compactions.shown.iter().map(|l| (l.text.as_str(), l.events[0])).collect::<Vec<_>>(), [(text, compacted.id)], "{name}");
            store.set_session(&id, "reviewed", compacted.ts).unwrap();
            assert!(card(&store, &id, compacted.ts + 1).unwrap().unwrap().compactions.shown.is_empty(), "{name}");
        }
    }

    #[test]
    fn intent_is_matched_live_and_then_exactly() {
        for name in ["text_before_call_tui", "text_before_call_headless"] {
            let (store, events, _) = replay(name);
            let call = events.iter().find(|e| e.kind == Kind::ToolStart).unwrap();
            let live = intent(&store, call).unwrap().unwrap();
            assert_eq!(live.source, "live", "{name}");
            assert!(live.text.contains("to test hooks"), "{name}: {}", live.text);
            store.exec("INSERT INTO stated VALUES (?1, 'exact')", &[&call.tool_call_id]).unwrap();
            assert_eq!(intent(&store, call).unwrap().unwrap(), Intent { text: "exact".into(), source: "transcript" });
        }
    }

    #[test]
    fn timeline_merges_calls_and_keeps_my_interactions() {
        let (store, ..) = replay("approval_identical_calls");
        let id = session(&store);
        let t = timeline(&store, &id, &Filter::default()).unwrap();
        let rows: Vec<&Entry> = t.turns.iter().flat_map(|t| &t.rows).collect();
        assert_eq!(rows.iter().filter(|r| matches!(r, Entry::Action { end: Some(_), .. })).count(), 3);
        assert!(!rows.iter().any(|r| matches!(r, Entry::Event { event } if event["kind"] == "tool_end")));
        let mine = timeline(&store, &id, &Filter { preset: Some("mine".into()), ..Default::default() }).unwrap();
        let kinds: Vec<String> = mine.turns.iter().flat_map(|t| &t.rows).map(|r| serde_json::to_value(r).unwrap()["event"]["kind"].as_str().unwrap().to_owned()).collect();
        assert_eq!(kinds, ["prompt", "approval_resolved", "approval_resolved", "approval_resolved"]);
    }

    #[test]
    fn reads_collapse_but_risky_reads_do_not() {
        let action = |cat: &str, level: &str| Entry::Action { event: json!({"category": cat, "risk": {"level": level}, "detail": {"tool": "Read"}}), end: None, intent: None, changed: vec![] };
        let out = collapse(vec![action("read", "quiet"), action("read", "quiet"), action("read", "critical"), action("edit", "normal"), action("read", "quiet")]);
        assert_eq!(out.len(), 4);
        assert!(matches!(&out[0], Entry::Reads { label, .. } if label == "read 2 files"));
    }

    #[test]
    fn state_uses_the_summary_and_flags_losses() {
        let (store, ..) = replay("compact_manual");
        let s = state(&store, &session(&store)).unwrap().unwrap();
        assert_eq!(s["base"]["kind"], "summary");
        assert_eq!(s["possibly_dropped"], json!([]), "this summary kept 'never delete files'");
        assert!(!mentions("Built a parser and ran the tests.", "never touch the billing database"));
        assert_eq!(constraints("Fix the login bug. Never touch the billing code. Thanks").len(), 1);
        let (store, ..) = replay("question_asked");
        assert_eq!(state(&store, &session(&store)).unwrap().unwrap()["base"]["kind"], "first_prompt");
    }

    #[test]
    fn stats_use_calendar_days() {
        let mut s = Store::memory();
        let midnight = 10 * DAY;
        for (session, cwd, ts) in [("a", "/a", midnight - DAY - 100), ("b", "/b", midnight - 100), ("a", "/a", midnight)] {
            waiting(&mut s, session, cwd, "ls", ts);
        }
        let v = stats(&s, midnight + 1000, midnight).unwrap();
        crate::layout::shift(&s, &Key::Session("b".into()), "project:1").unwrap();
        let merged = stats(&s, midnight + 1000, midnight).unwrap();
        assert!(merged["days"].as_array().unwrap().iter().all(|d| d["project_switches"] == 0), "one project, so no switches");
        assert_eq!(v["recording_for_days"], 2);
        assert_eq!(v["days"], json!([{"days_ago": 2, "prompts": 1, "project_switches": 0}, {"days_ago": 1, "prompts": 1, "project_switches": 1}, {"days_ago": 0, "prompts": 1, "project_switches": 1}]));
    }

    #[test]
    fn canvas_shows_state_and_keeps_places() {
        let mut s = Store::memory();
        waiting(&mut s, "first", "/a", "make", 1000);
        waiting(&mut s, "second", "/b", "rm -rf /", 2000);
        let nodes = overview(&s, 5000, false, None).unwrap();
        assert_eq!(nodes.iter().map(|n| (n.session_id.as_str(), n.status, n.level)).collect::<Vec<_>>(),
                   [("first", "approval", Some(Level::Normal)), ("second", "approval", Some(Level::Critical))], "ordered by start, not by urgency");
        assert_eq!(card(&s, "first", 5000).unwrap().unwrap().actions, 0, "a command waiting for approval has not run");

        let (s, ..) = replay("subagents_foreground");
        let n = overview(&s, 1_100_000, false, None).unwrap();
        let mut labels: Vec<_> = n[0].agents.iter().map(|a| (a.label.as_str(), a.status)).collect();
        labels.sort();
        assert_eq!(labels, [("Create one.txt", "done"), ("Create two.txt", "done")]);
        assert!(overview(&s, 1_100_000 + 2 * DAY, false, None).unwrap().iter().all(|n| n.status == "finished"), "old sessions stay only if they need you");
    }

    #[test]
    fn three_concurrent_sessions_stay_separate() {
        let mut store = Store::memory();
        for (i, n) in ["approval_two_subagents", "question_asked", "subagents_foreground"].iter().enumerate() {
            replay_into(&mut store, n, 1_000_000 + i as i64 * 700);
        }
        assert_eq!(sessions(&store, None).unwrap().len(), 3);
        for s in sessions(&store, None).unwrap() {
            assert!(store.session(&s.session_id).unwrap().iter().all(|e| e.session_id == s.session_id));
            assert!(card(&store, &s.session_id, 1_100_000).unwrap().unwrap().goal.is_some());
        }
    }
}
