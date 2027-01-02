//! Answering requests and typing into terminals. Whatever goes wrong, nothing may be allowed that I did not allow.
mod common;
use common::*;
use serde_json::{Value, json};
use std::net::TcpStream;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tungstenite::{Message, WebSocket};

fn tool(id: &str, command: &str) -> Value {
    json!({"tool_name": "Bash", "tool_input": {"command": command}, "tool_use_id": id})
}

/// Starts a call that needs approval. Returns the waiting hook and the request's id.
fn request(home: &Path, d: &Daemon, session: &str, id: &str, command: &str) -> (Held, i64) {
    silent(&hook(home, &payload(session, "PreToolUse", tool(id, command))).0);
    let held = Held::start(home, &payload(session, "PermissionRequest", json!({"tool_name": "Bash", "tool_input": {"command": command}})));
    let inbox = d.until("/api/v1/inbox", |v| v["items"].as_array().unwrap().iter().any(|i| i["event"]["tool_call_id"] == id && v["answerable"].as_array().unwrap().contains(&i["event"]["id"])));
    let id = inbox["items"].as_array().unwrap().iter().find(|i| i["event"]["tool_call_id"] == id).unwrap()["event"]["id"].as_i64().unwrap();
    (held, id)
}

fn answer(d: &Daemon, id: i64, body: Value) -> u16 {
    d.send("POST", &format!("/api/v1/events/{id}/answer"), body).0
}

fn events(d: &Daemon, session: &str) -> String {
    d.get(&format!("/api/v1/sessions/{session}/timeline")).to_string()
}

#[test]
fn an_answer_reaches_its_own_call_once() {
    let home = TempDir::new().unwrap();
    let d = Daemon::start(home.path());
    let (mut a, first) = request(home.path(), &d, "s", "c1", "make a");
    let (mut b, second) = request(home.path(), &d, "s", "c2", "make b");
    assert!(a.waits() && b.waits());

    assert_eq!(answer(&d, second, json!({"allow": false, "message": "use cargo"})), 200);
    let said: Value = serde_json::from_str(&b.output()).unwrap();
    assert_eq!(said, json!({"hookSpecificOutput": {"hookEventName": "PermissionRequest", "decision": {"behavior": "deny", "message": "The user denied this and said: use cargo"}}}));
    assert!(a.waits(), "the other request still waits");

    // Two answers at the same moment: one counts.
    let statuses: Vec<u16> = std::thread::scope(|s| {
        let all: Vec<_> = (0..4).map(|_| s.spawn(|| answer(&d, first, json!({"allow": true})))).collect();
        all.into_iter().map(|h| h.join().unwrap()).collect()
    });
    assert_eq!((statuses.iter().filter(|s| **s == 200).count(), statuses.iter().filter(|s| **s == 409).count()), (1, 3), "{statuses:?}");
    assert!(a.output().contains(r#""behavior":"allow""#));
    let log = events(&d, "s");
    assert!(log.contains("Allowed: make a") && log.contains("Denied: make b"), "{log}");
    assert!(d.get("/api/v1/sessions/s/card")["last_reviewed"].is_i64(), "answering counts as reviewing");
}

#[test]
fn nothing_is_allowed_when_something_goes_wrong() {
    let home = TempDir::new().unwrap();
    let d = Daemon::start(home.path());

    // Critical: needs a second confirmation, and a refusal leaves the request open.
    let (mut held, id) = request(home.path(), &d, "critical", "k1", "git push --force");
    assert_eq!(answer(&d, id, json!({"allow": true})), 428);
    assert!(held.waits());
    assert_eq!(answer(&d, id, json!({"allow": true, "confirmed": true})), 200);
    assert!(held.output().contains("allow"));

    // Answered in the terminal: the hook ends without an answer, and a late one is refused.
    let (held, id) = request(home.path(), &d, "terminal", "t1", "make a");
    silent(&hook(home.path(), &payload("terminal", "PostToolUse", tool("t1", "make a"))).0);
    assert_eq!(held.output(), "");
    assert_eq!(answer(&d, id, json!({"allow": true})), 409);

    // The harness stopped the hook, at its timeout or because I said no in the terminal.
    let (held, id) = request(home.path(), &d, "stopped", "s1", "make a");
    held.stop();
    d.until("/api/v1/inbox", |v| !v["answerable"].as_array().unwrap().contains(&json!(id)));
    assert_eq!(answer(&d, id, json!({"allow": true})), 409);

    // Two identical calls at once cannot be told apart, so only the terminal can answer.
    for id in ["u1", "u2"] {
        silent(&hook(home.path(), &payload("twins", "PreToolUse", tool(id, "make a"))).0);
    }
    let ask = payload("twins", "PermissionRequest", json!({"tool_name": "Bash", "tool_input": {"command": "make a"}}));
    assert_eq!(Held::start(home.path(), &ask).output(), "");

    // The daemon dies while a hook waits: it ends without an answer.
    let (held, _) = request(home.path(), &d, "crash", "d1", "make a");
    d.kill();
    assert_eq!(held.output(), "");
    // And a request that was open then cannot be allowed afterwards.
    let d = Daemon::start(home.path());
    let inbox = d.get("/api/v1/inbox");
    assert!(inbox["items"].as_array().unwrap().iter().any(|i| i["event"]["session_id"] == "crash") && inbox["answerable"] == json!([]));
}

#[test]
fn a_no_that_came_too_late_is_recorded_as_such() {
    let home = TempDir::new().unwrap();
    let d = Daemon::start(home.path());
    let (held, id) = request(home.path(), &d, "s", "c1", "make a");
    // I had just said yes in the terminal. The hook does not know, so the answer seems to arrive.
    assert_eq!(answer(&d, id, json!({"allow": false})), 200);
    held.output();
    silent(&hook(home.path(), &payload("s", "PostToolUse", tool("c1", "make a"))).0);
    let end = Instant::now() + Duration::from_secs(5);
    while !events(&d, "s").contains("Allowed: make a") {
        assert!(Instant::now() < end, "{}", events(&d, "s"));
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn questions_and_plans_are_answered_in_full() {
    let home = TempDir::new().unwrap();
    let d = Daemon::start(home.path());
    let ask = json!({"tool_name": "AskUserQuestion", "tool_input": {"questions": [{"question": "Which?", "options": [{"label": "A"}]}]}, "tool_use_id": "q1"});
    silent(&hook(home.path(), &payload("s", "PreToolUse", ask.clone())).0);
    let held = Held::start(home.path(), &payload("s", "PermissionRequest", ask));
    let id = d.until("/api/v1/inbox", |v| v["answerable"] != json!([]))["answerable"][0].as_i64().unwrap();
    assert_eq!(answer(&d, id, json!({"allow": true})), 400, "nothing was chosen");
    assert_eq!(answer(&d, id, json!({"allow": true, "answers": {"Which?": "neither, use C"}})), 200);
    assert!(held.output().contains(r#""answers":{"Which?":"neither, use C"}"#));
}

struct Tmux(String);

impl Tmux {
    fn run(&self, args: &[&str]) -> String {
        let out = Command::new("tmux").args(["-u", "-f", "/dev/null", "-S", &self.0]).args(args).env_remove("TMUX").output().unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }
}

impl Drop for Tmux {
    fn drop(&mut self) {
        self.run(&["kill-server"]); // only the one on this test's own socket
    }
}

type Page = WebSocket<TcpStream>;

fn connect(d: &Daemon, session: &str, token: &str) -> Option<Page> {
    let s = TcpStream::connect(("127.0.0.1", d.port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let host = format!("127.0.0.1:{}", d.port);
    let request = tungstenite::http::Request::get(format!("ws://{host}/api/v1/sessions/{session}/terminal?cols=70&rows=20"))
        .header("Host", &host).header("Connection", "Upgrade").header("Upgrade", "websocket").header("Sec-WebSocket-Version", "13")
        .header("Sec-WebSocket-Key", tungstenite::handshake::client::generate_key())
        .header("Sec-WebSocket-Protocol", format!("switchboard, token.{token}"));
    tungstenite::client(request.body(()).unwrap(), s).ok().map(|(ws, _)| ws)
}

/// Reads until the page was sent something that fits. Returns all text and screen output until then.
fn read(ws: &mut Page, ok: impl Fn(&str) -> bool) -> String {
    let mut all = String::new();
    while !ok(&all) {
        match ws.read() {
            Ok(Message::Text(t)) => all += &t,
            Ok(Message::Binary(b)) => all += &String::from_utf8_lossy(&b),
            Ok(_) => {}
            Err(e) => panic!("{e}: {all:?}"),
        }
    }
    all
}

#[test]
fn a_terminal_is_locked_while_a_request_is_open() {
    if Command::new("tmux").arg("-V").output().is_err() {
        eprintln!("skipped: tmux is not installed");
        return;
    }
    let home = TempDir::new().unwrap();
    let d = Daemon::start(home.path());
    let tmux = Tmux(home.path().join("t.sock").to_str().unwrap().to_owned());
    tmux.run(&["new-session", "-d", "-x", "100", "-y", "30", "PS1='$ ' sh"]);
    let about = tmux.run(&["display-message", "-p", "#{socket_path},#{pid},0 #{pane_id}"]);
    let (server, pane) = about.split_once(' ').unwrap();
    let env = [("TMUX", server), ("TMUX_PANE", pane)];
    let report = |event: &str, extra: Value| Held::start_in(home.path(), &payload("s", event, extra), &env);
    report("UserPromptSubmit", json!({"prompt": "hi"})).output();
    d.until("/api/v1/sessions/s/card", |v| v["terminal"] == true);

    assert!(connect(&d, "s", "wrong").is_none(), "needs the token");
    let mut ws = connect(&d, "s", &d.token).unwrap();
    // Without the space after the prompt, which older versions of tmux leave out.
    let all = read(&mut ws, |t| t.contains('$') && t.contains(r#"{"size":[70,20]}"#));
    assert!(all.contains(r#"{"locked":null}"#), "{all}");
    assert!(all.contains(r#"{"history":true}"#), "tmux sent the earlier lines, so the page scrolls: {all}");
    ws.send(Message::binary(&b"echo on$((40+2))e \xc3\xa9\r"[..])).unwrap();
    read(&mut ws, |t| t.contains("on42e é"));

    // Keys from just after a tool call began arrive a moment later.
    report("PreToolUse", tool("c0", "ls")).output();
    ws.send(Message::binary(&b"echo la$((40+2))te\r"[..])).unwrap();
    read(&mut ws, |t| t.contains("la42te"));
    report("PostToolUse", tool("c0", "ls")).output();

    // A prompt opens: what I type from now on goes nowhere, also if the page did not hear of it yet.
    report("PreToolUse", tool("c1", "make a")).output();
    ws.send(Message::binary(&b"echo ea$((40+2))rly\r"[..])).unwrap();
    let held = report("PermissionRequest", json!({"tool_name": "Bash", "tool_input": {"command": "make a"}}));
    d.until("/api/v1/inbox", |v| v["answerable"] != json!([]));
    ws.send(Message::binary(&b"echo lo$((40+2))st\r"[..])).unwrap();
    let all = read(&mut ws, |t| t.contains(r#"{"locked":["#));
    let id: i64 = all.rsplit_once(r#"{"locked":["#).unwrap().1.split(']').next().unwrap().parse().unwrap();
    std::thread::sleep(Duration::from_millis(300));
    let screen = tmux.run(&["capture-pane", "-p"]);
    assert!(!screen.contains("lo42st") && !screen.contains("ea42rly"), "{screen}");

    // Unlocked for this request only.
    ws.send(Message::text(json!({"unlock": id}).to_string())).unwrap();
    read(&mut ws, |t| t.contains(r#"{"locked":null}"#));
    ws.send(Message::binary(&b"echo un$((40+2))locked\r"[..])).unwrap();
    read(&mut ws, |t| t.contains("un42locked"));
    report("PostToolUse", tool("c1", "make a")).output();
    assert_eq!(held.output(), "");

    // A prompt that I sent from the page counts as reviewing.
    assert!(d.get("/api/v1/sessions/s/card")["last_reviewed"].is_null());
    report("UserPromptSubmit", json!({"prompt": "again"})).output();
    d.until("/api/v1/sessions/s/card", |v| v["last_reviewed"].is_i64());

    // The pane goes away.
    tmux.run(&["kill-pane", "-t", pane]);
    read(&mut ws, |t| t.contains(r#"{"closed":"#));
}
