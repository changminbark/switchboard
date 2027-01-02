//! Agents that an agent started through herdr, also on another machine. `herdr agent start` names the pane, and the new
//! session reports the same pane from its hooks. Only if the machine, the pane, the agent and the time all fit, and for
//! just one session, are the two joined.
use crate::event::Event;
use crate::link::{self, copy, hub, prefix};
use crate::store::Store;
use crate::terminal::{self, Pane};
use crate::{layout, shell, views};
use anyhow::Result;
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;

/// An agent that reports later than this is not matched any more.
const WAIT: i64 = 86_400_000;
/// How far the clocks of two machines may differ. `sb machine list` warns from here on.
const SKEW: i64 = 5000;
/// herdr does not know a machine by this name, or did not say.
const UNKNOWN: &str = "?";

/// One `herdr agent start` that worked. Empty text means that it was not given.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Spawn {
    pub parent: String,
    /// What `--machine` said.
    pub label: String,
    /// Where herdr goes for that, as an SSH name. Empty until herdr was asked.
    pub target: String,
    /// What `--session` said: another herdr server on the same machine.
    pub session: String,
    pub pane: String,
    pub harness: String,
    /// When the call began.
    pub ts: i64,
}

fn harness(kind: &str) -> Option<&'static str> {
    Some(match kind {
        "claude" => "claude-code",
        "codex" => "codex",
        _ => return None,
    })
}

/// What a command line started, and where. herdr prints the pane, so it is known also if it came from a variable.
fn started(command: &str, output: &str, cwd: &Path, home: &Path) -> Vec<(String, String, String, &'static str)> {
    let mut asked = vec![];
    for cmd in shell::parse(command, cwd, home).unwrap_or_default() {
        if cmd.program != "herdr" && !cmd.program.contains("HERDR_BIN_PATH") {
            continue;
        }
        let args: Vec<_> = cmd.args.iter().take_while(|a| a.text != "--").collect();
        // A value that is not known is as good as a name that herdr does not know.
        let value = |flag: &str| {
            let of = |i: usize| args[i].text.strip_prefix(flag)?.strip_prefix('=').map(|v| (v, args[i].known)).or_else(|| (args[i].text == flag).then(|| args.get(i + 1).map(|a| (a.text.as_str(), a.known)))?);
            (0..args.len()).find_map(of)
        };
        let words: Vec<&str> = args.iter().map(|a| a.text.as_str()).collect();
        if !words.windows(2).any(|w| w == ["agent", "start"]) {
            continue;
        }
        let named = |flag| value(flag).map_or(String::new(), |(v, known)| if known { v.to_owned() } else { UNKNOWN.into() });
        asked.push((named("--machine"), named("--session"), value("--pane").filter(|p| p.1).map(|p| p.0.to_owned()), value("--kind").and_then(|k| harness(k.0))));
    }
    let Some((label, session, ..)) = asked.first().cloned() else { return vec![] };
    let said: Vec<(String, &'static str)> = output
        .lines()
        .filter_map(|l| serde_json::Deserializer::from_str(&l[l.find('{')?..]).into_iter::<Value>().next()?.ok())
        .filter(|v| v["result"]["type"] == "agent_started")
        .filter_map(|v| Some((v["result"]["agent"]["pane_id"].as_str()?.to_owned(), harness(v["result"]["agent"]["agent"].as_str()?)?)))
        .collect();
    // With several machines in one command, its output does not say which is which.
    if !said.is_empty() && asked.iter().all(|a| a.0 == label && a.1 == session) {
        return said.into_iter().map(|(pane, kind)| (label.clone(), session.clone(), pane, kind)).collect();
    }
    asked.into_iter().filter_map(|(label, session, pane, kind)| Some((label, session, pane?, kind?))).collect()
}

/// Notes the agents that a finished call started. True if herdr has to be asked where they are.
pub fn record(store: &Store, end: &Event, home: &Path) -> Result<bool> {
    let Some(command) = end.detail_str("command").filter(|c| c.contains("agent") && c.contains("start")) else { return Ok(false) };
    let cwd = end.cwd.as_deref().map_or(home, Path::new);
    let began = end.ref_id.map(|id| store.event(id)).transpose()?.flatten().map_or(end.ts, |e| e.ts);
    let mut ask = false;
    for (label, session, pane, harness) in started(command, end.detail_str("output").unwrap_or_default(), cwd, home) {
        ask |= !label.is_empty();
        add(store, &Spawn { parent: end.session_id.clone(), label, target: String::new(), session, pane, harness: harness.into(), ts: began })?;
    }
    Ok(ask)
}

pub fn add(store: &Store, s: &Spawn) -> Result<()> {
    store.exec(
        "INSERT INTO spawns (parent, label, target, session, pane, harness, ts) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) ON CONFLICT(parent, ts, label, pane) DO UPDATE SET target = ?3",
        &[&s.parent, &s.label, &s.target, &s.session, &s.pane, &s.harness, &s.ts],
    )?;
    Ok(())
}

fn row(r: &rusqlite::Row) -> rusqlite::Result<(i64, Spawn)> {
    Ok((r.get(0)?, Spawn { parent: r.get(1)?, label: r.get(2)?, target: r.get(3)?, session: r.get(4)?, pane: r.get(5)?, harness: r.get(6)?, ts: r.get(7)? }))
}
const COLUMNS: &str = "id, parent, label, target, session, pane, harness, ts";

pub fn get(store: &Store, id: i64) -> Result<Option<Spawn>> {
    Ok(store.db.prepare_cached(&format!("SELECT {COLUMNS} FROM spawns WHERE id = ?"))?.query_row([id], row).optional()?.map(|x| x.1))
}

/// Asks herdr here where the machines are that agents here named. Runs a program, so nothing may be locked.
pub fn targets(program: &Path, labels: &[String]) -> Vec<(String, String)> {
    let out = std::process::Command::new(program).args(["machine", "list", "--json"]).stdin(std::process::Stdio::null()).output().map(|o| o.stdout).unwrap_or_default();
    let all: Value = serde_json::from_slice(&out).unwrap_or_default();
    let target = |label: &String| all.as_array()?.iter().find(|m| m["label"] == **label || m["id"] == **label)?["target"].as_str().map(str::to_owned);
    labels.iter().map(|l| (l.clone(), target(l).unwrap_or_else(|| UNKNOWN.into()))).collect()
}

/// The names that `targets` still has to look up.
pub fn unasked(store: &Store) -> Result<Vec<String>> {
    let mut q = store.db.prepare_cached("SELECT DISTINCT label FROM spawns WHERE label != '' AND target = '' AND parent NOT GLOB 'm[0-9]*.*'")?;
    Ok(q.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?)
}

pub fn found(store: &Store, targets: &[(String, String)]) -> Result<()> {
    for (label, target) in targets {
        store.exec("UPDATE spawns SET target = ?2 WHERE label = ?1 AND target = '' AND parent NOT GLOB 'm[0-9]*.*'", &[label, target])?;
    }
    Ok(())
}

/// A machine's name without the user, and without the domain if it is not an address.
fn plain(name: &str) -> String {
    let host = name.rsplit_once('@').map_or(name, |x| x.1).to_lowercase();
    let end = if host.contains(|c: char| c.is_ascii_alphabetic()) && !host.contains(':') { host.find('.') } else { None };
    host[..end.unwrap_or(host.len())].to_owned()
}

/// The machine that `--machine` meant, where None is this one. Nothing if no connected machine has that name.
fn machine(store: &Store, s: &Spawn) -> Result<Option<Option<i64>>> {
    let mut all = vec![(None, plain(hub::here()))];
    all.extend(copy::machines(store)?.into_iter().filter(|m| m.connect).map(|m| (Some(m.id), plain(&m.ssh))));
    for name in [&s.target, &s.label] {
        let mut same = all.iter().filter(|(_, n)| *n == plain(name));
        if let (Some(m), None) = (same.next(), same.next()) {
            return Ok(Some(m.0));
        }
    }
    Ok(None)
}

/// Joins started agents to the sessions that have reported since. True if it found any.
pub fn join(store: &Store, now: i64) -> Result<bool> {
    let mut q = store.db.prepare_cached(&format!("SELECT {COLUMNS} FROM spawns WHERE child IS NULL AND ts > ? AND (label = '' OR target != '')"))?;
    let open: Vec<(i64, Spawn)> = q.query_map([now - WAIT], row)?.collect::<rusqlite::Result<_>>()?;
    let mut any = false;
    for (id, s) in open {
        let Some(child) = child(store, &s)? else { continue };
        store.exec("UPDATE spawns SET child = ?2 WHERE id = ?1", &[&id, &child])?;
        store.set_session(&child, "parent", &s.parent)?;
        layout::adopt(store, &child, &s.parent)?;
        any = true;
    }
    Ok(any)
}

fn child(store: &Store, s: &Spawn) -> Result<Option<String>> {
    let from = link::split(&s.parent).0;
    let on = if s.label.is_empty() { from } else { match machine(store, s)? { Some(m) => m, None => return Ok(None) } };
    let parent = store.pane(&s.parent)?.or(store.pane_there(&s.parent)?).as_deref().and_then(terminal::parse);
    // Another server on the same machine has the same pane ids.
    let server = |socket: &str| match (&parent, s.label.is_empty(), s.session.as_str()) {
        (_, false, _) => true,
        (Some(Pane::Herdr { socket: own, .. }), _, "") => own == socket,
        (_, _, "") => true,
        (_, _, name) => socket.ends_with(&format!("/sessions/{name}/herdr.sock")),
    };
    let mut q = store.db.prepare_cached("SELECT session_id, COALESCE(pane, pane_there) FROM sessions WHERE COALESCE(pane, pane_there) IS NOT NULL AND parent IS NULL AND session_id != ?")?;
    let all: Vec<(String, String)> = q.query_map([&s.parent], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
    let mut fits = vec![];
    for (session, pane) in all {
        let here = on.map(prefix).is_none_or(|p| session.starts_with(&p)) && link::split(&session).0 == on;
        let Some(Pane::Herdr { socket, id }) = terminal::parse(&pane).filter(|_| here) else { continue };
        if id != s.pane || !server(&socket) || views::ended(store, &session)? {
            continue;
        }
        let first: Option<(i64, String)> = store.db.query_row("SELECT ts, harness FROM events WHERE session_id = ? ORDER BY ts, id LIMIT 1", [&session], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
        let since = if on == from { s.ts } else { s.ts - SKEW };
        if first.is_some_and(|(ts, harness)| ts >= since && harness == s.harness) {
            fits.push(session);
        }
    }
    Ok(if fits.len() == 1 { fits.pop() } else { None })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::tests::waiting;

    const SAID: &str = r#"{"id":"cli:agent:start","result":{"agent":{"agent":"claude","pane_id":"w1:p3"},"type":"agent_started"}}"#;

    fn of(command: &str, output: &str) -> Vec<(String, String, String, &'static str)> {
        started(command, output, Path::new("/"), Path::new("/h"))
    }

    #[test]
    fn a_command_says_what_it_started() {
        let at = |label: &str, session: &str, pane: &str, kind: &'static str| (label.to_owned(), session.to_owned(), pane.to_owned(), kind);
        assert_eq!(of("herdr agent start rev --kind codex --pane w1:p2 -- --model x", ""), [at("", "", "w1:p2", "codex")]);
        assert_eq!(of("herdr --machine gpu agent start rev --kind claude --pane=w1:p2", ""), [at("gpu", "", "w1:p2", "claude-code")]);
        assert_eq!(of(r#"P=$(x); herdr --session t agent start rev --kind claude --pane "$P" | tee log"#, SAID), [at("", "t", "w1:p3", "claude-code")]);
        assert_eq!(of(r#""$HERDR_BIN_PATH" agent start rev --kind claude --pane "$P""#, SAID), [at("", "", "w1:p3", "claude-code")]);
        // Not certain, or not a start at all.
        for (command, output) in [(r#"herdr agent start r --kind claude --pane "$P""#, ""), ("./start.sh", SAID), ("herdr agent list", SAID), ("herdr agent start r --kind amp --pane w1:p2", ""), ("ssh gpu claude", ""), ("echo herdr agent start r --kind claude --pane w1:p1", "")] {
            assert_eq!(of(command, output), [], "{command}");
        }
    }

    /// Sessions `name`, each with a request at 1000 and a pane.
    fn with(s: &mut Store, name: &str, ts: i64, column: &str, socket: &str, pane: &str) {
        waiting(s, name, "/one", "make", ts);
        s.set_session(name, column, format!(r#"{{"kind":"herdr","socket":"{socket}","id":"{pane}"}}"#)).unwrap();
    }
    fn spawn(label: &str, target: &str) -> Spawn {
        Spawn { parent: "a".into(), label: label.into(), target: target.into(), session: String::new(), pane: "w1:p3".into(), harness: "claude-code".into(), ts: 2000 }
    }
    fn parent(s: &Store, session: &str) -> Option<String> {
        s.db.query_row("SELECT parent FROM sessions WHERE session_id = ?", [session], |r| r.get(0)).unwrap()
    }

    #[test]
    fn only_a_certain_match_is_joined() {
        let mut s = Store::memory();
        with(&mut s, "a", 1000, "pane", "/h", "w1:p1");
        with(&mut s, "old", 1500, "pane", "/h", "w1:p3");
        with(&mut s, "server", 2500, "pane", "/other", "w1:p3");
        with(&mut s, "pane", 2500, "pane", "/h", "w1:p4");
        add(&s, &spawn("", "")).unwrap();
        assert!(!join(&s, 3000).unwrap());
        with(&mut s, "b", 2500, "pane", "/h", "w1:p3");
        with(&mut s, "c", 2600, "pane", "/h", "w1:p3");
        assert!(!join(&s, 3000).unwrap(), "two that fit");
        s.exec("UPDATE sessions SET pane = NULL WHERE session_id = 'c'", &[]).unwrap();
        assert!(join(&s, 3000).unwrap() && !join(&s, 3000).unwrap());
        assert_eq!((parent(&s, "b").as_deref(), parent(&s, "old"), parent(&s, "server")), (Some("a"), None, None));
    }

    #[test]
    fn across_machines_the_name_has_to_fit() {
        let mut s = Store::memory();
        s.exec("INSERT INTO machines (ssh, host_id) VALUES ('me@gpu-box.lan', 'x'), ('other', 'y')", &[]).unwrap();
        with(&mut s, "a", 1000, "pane", "/h", "w1:p1");
        with(&mut s, "b", 2500, "pane", "/h", "w1:p3");
        with(&mut s, "m2.b", 2500, "pane_there", "/h", "w1:p3");
        add(&s, &spawn("gpu", "")).unwrap();
        assert!(!join(&s, 3000).unwrap(), "herdr was not asked yet");
        assert_eq!(unasked(&s).unwrap(), ["gpu"]);
        found(&s, &[("gpu".into(), UNKNOWN.into())]).unwrap();
        with(&mut s, "m1.b", 2500, "pane_there", "/h", "w1:p3");
        assert!(!join(&s, 3000).unwrap(), "nothing here is called gpu");
        s.exec("UPDATE spawns SET target = 'gpu-box'", &[]).unwrap();
        assert!(join(&s, 3000).unwrap());
        assert_eq!((parent(&s, "m1.b").as_deref(), parent(&s, "m2.b"), parent(&s, "b")), (Some("a"), None, None));
    }

    #[test]
    fn it_joins_the_project_if_its_folder_has_none() {
        let mut s = Store::memory();
        with(&mut s, "a", 1000, "pane", "/h", "w1:p1"); // in the project of /one
        s.set("auto_projects", "0").unwrap();
        waiting(&mut s, "b", "/two", "make", 2500);
        waiting(&mut s, "c", "/two", "make", 2550);
        for child in ["b", "c"] {
            layout::adopt(&s, child, "a").unwrap();
        }
        let place = |s: &Store, x: &str| layout::Layout::load(s).unwrap().place(x).project;
        assert!(place(&s, "b") == place(&s, "a") && place(&s, "b").is_some());
        let other = layout::make_project(&s, "Other").unwrap();
        layout::shift(&s, &layout::Key::Session("c".into()), &other).unwrap(); // which now has the folder
        waiting(&mut s, "d", "/two", "make", 2600);
        layout::adopt(&s, "d", "a").unwrap();
        assert_eq!(place(&s, "d"), place(&s, "c"));
    }

    #[test]
    fn names_are_compared_without_user_and_domain() {
        assert_eq!((plain("me@Gpu-Box.local"), plain("me@192.0.2.7"), plain("gpu-box")), ("gpu-box".into(), "192.0.2.7".into(), "gpu-box".into()));
    }
}
