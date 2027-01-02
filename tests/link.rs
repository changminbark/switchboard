//! Two machines: a hub and a box, both with a real daemon. Only ssh is replaced, by a script that runs the command here
//! and can lose the connection. Whatever happens to it, no event may be lost and nothing may be allowed.
mod common;
use common::*;
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tempfile::TempDir;

/// Reads how to behave from files next to it: `say` and `exit` to fail, `cut` to drop a connection after that
/// many bytes, and the next after half as many more, so that what has piled up fits through in the end.
const SSH: &str = r#"#!/bin/sh
root=$(dirname "$0")
while [ "$1" != "--" ]; do shift; done
[ "$2" = box ] || { echo "ssh: Could not resolve hostname $2" >&2; exit 255; }
if [ -f "$root/exit" ]; then cat "$root/say" >&2; exit "$(cat "$root/exit")"; fi
export HOME="$root/box" SB_HOME="$root/box/sb" PATH="$root/bin:$PATH"
echo "Welcome to box"
echo $$ > "$root/ssh.pid"
if [ -f "$root/cut" ]; then
  n=$(cat "$root/cut"); echo $((n * 3 / 2)) > "$root/cut"
  sh -c "$3" | { dd bs=1 count="$n" 2>/dev/null; echo >> "$root/cuts"; kill -9 $$; }
fi
exec sh -c "$3"
"#;

struct World {
    dir: TempDir,
}

impl World {
    fn new() -> World {
        let dir = TempDir::new().unwrap();
        for d in ["hub", "box", "bin"] {
            fs::create_dir(dir.path().join(d)).unwrap();
        }
        std::os::unix::fs::symlink(SB, dir.path().join("bin/sb")).unwrap();
        let w = World { dir };
        fs::write(w.at("ssh"), SSH).unwrap();
        fs::set_permissions(w.at("ssh"), fs::Permissions::from_mode(0o755)).unwrap();
        w
    }
    fn at(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }
    fn hub(&self) -> Daemon {
        Daemon::start_with(&self.at("hub"), &[("SB_SSH", &self.at("ssh"))])
    }
    fn there(&self) -> Daemon {
        Daemon::start(&self.at("box"))
    }
    /// The network stops passing anything on, without either side noticing.
    fn freeze(&self) {
        let pid = fs::read_to_string(self.at("ssh.pid")).unwrap();
        assert!(std::process::Command::new("kill").args(["-STOP", pid.trim()]).status().unwrap().success());
    }
    fn machine(&self, args: &[&str]) -> String {
        let o = sb(&self.at("hub"), &[&["machine"], args].concat()).output().unwrap();
        String::from_utf8(o.stdout).unwrap() + &String::from_utf8(o.stderr).unwrap()
    }
    /// Loses the connection, and keeps it from coming back until `back`.
    fn drop_link(&self) {
        fs::write(self.at("say"), "ssh: connect to host box port 22: Operation timed out\n").unwrap();
        fs::write(self.at("exit"), "255").unwrap();
        let pid = fs::read_to_string(self.at("ssh.pid")).unwrap();
        assert!(std::process::Command::new("kill").args(["-9", pid.trim()]).status().unwrap().success());
    }
    fn back(&self) {
        fs::remove_file(self.at("exit")).unwrap();
    }
}

fn up(v: &Value) -> bool {
    v["machines"].as_array().unwrap().iter().any(|m| m["name"] == "box" && m["up"] == true)
}
fn say(home: &Path, session: &str, event: &str, extra: Value) {
    silent(&hook(home, &payload(session, event, extra)).0);
}
fn bash(id: &str, command: &str) -> Value {
    json!({"tool_name": "Bash", "tool_input": {"command": command}, "tool_use_id": id})
}
/// Starts a call that asks for approval, and returns its waiting hook.
fn ask(home: &Path, session: &str, id: &str, command: &str) -> Held {
    say(home, session, "PreToolUse", bash(id, command));
    Held::start(home, &payload(session, "PermissionRequest", json!({"tool_name": "Bash", "tool_input": {"command": command}})))
}
fn answer(d: &Daemon, id: &Value, with: Value) -> (u16, Value) {
    d.send("POST", &format!("/api/v1/events/{id}/answer"), with)
}
/// Waits for a request of this session that can be answered from here, and returns its id.
fn answerable(d: &Daemon, session: &str) -> Value {
    let id = |v: &Value| item(v, session).map(|i| i["event"]["id"].clone());
    let inbox = d.until("/api/v1/inbox", |v| id(v).is_some_and(|id| v["answerable"].as_array().unwrap().contains(&id)));
    id(&inbox).unwrap()
}
fn item(inbox: &Value, session: &str) -> Option<Value> {
    inbox["items"].as_array().unwrap().iter().find(|i| i["event"]["session_id"] == session).cloned()
}
/// What happened in a session, without the numbers that differ between machines.
fn story(d: &Daemon, session: &str) -> Vec<String> {
    let t = d.get(&format!("/api/v1/sessions/{session}/timeline"));
    let rows = t["turns"].as_array().unwrap().iter().flat_map(|t| t["rows"].as_array().unwrap().clone());
    let one = |e: &Value| if e.is_null() { String::new() } else { format!("{} {} {} {}", e["ts"], e["kind"], e["summary"], e["risk"]["level"]) };
    rows.flat_map(|r| if r["type"] == "reads" { r["rows"].as_array().unwrap().clone() } else { vec![r] }).map(|r| format!("{} > {} | {}", one(&r["event"]), one(&r["end"]), r["intent"]["text"])).collect()
}

#[test]
fn sessions_of_both_machines_are_on_one_map_and_in_one_queue() {
    let w = World::new();
    let (hub, there) = (w.hub(), w.there());
    // The same session id and folder on both, which are still two sessions in two folders.
    for home in ["hub", "box"] {
        say(&w.at(home), "same", "UserPromptSubmit", json!({"prompt": format!("on {home}"), "cwd": "/shop"}));
    }
    say(&w.at("box"), "same", "MessageDisplay", json!({"message_id": "m", "index": 0, "final": false, "delta": "I will "}));
    there.until("/api/v1/sessions", |v| v[0]["goal"] == "on box"); // history from before the link
    let said = w.machine(&["add", "box"]);
    assert!(said.contains("box  connected"), "{said}");
    hub.until("/api/v1/overview", |v| v.as_array().unwrap().len() == 2);
    say(&w.at("box"), "same", "MessageDisplay", json!({"message_id": "m", "index": 1, "final": true, "delta": "clean up"}));
    let held = ask(&w.at("box"), "same", "c1", "git push --force");

    let inbox = hub.until("/api/v1/inbox", |v| item(v, "m1.same").is_some_and(|i| i["intent"]["text"] == "I will clean up"));
    let i = item(&inbox, "m1.same").unwrap();
    assert_eq!((&i["level"], &i["goal"]), (&json!("critical"), &json!("on box")));
    assert!(inbox["machines"][0]["up"] == true && inbox["machines"][1]["key"] == "m1.", "{}", inbox["machines"]);
    assert_eq!(story(&hub, "m1.same"), story(&there, "same"));

    // My projects are kept here, and a folder there is another folder than the one here.
    let key = hub.send("POST", "/api/v1/projects", json!({"name": "Shop"})).1["key"].clone();
    assert_eq!(hub.send("POST", "/api/v1/moves", json!({"key": "session:m1.same", "to": key})).0, 200);
    for home in ["hub", "box"] {
        say(&w.at(home), "later", "UserPromptSubmit", json!({"prompt": "more", "cwd": "/shop"}));
    }
    let map = hub.until("/api/v1/overview", |v| v.as_array().unwrap().len() == 4);
    let in_shop: Vec<&str> = map.as_array().unwrap().iter().filter(|n| !n["project"].is_null()).map(|n| n["session_id"].as_str().unwrap()).collect();
    assert_eq!(in_shop, ["m1.same", "m1.later"]);
    let folders = hub.get("/api/v1/inbox")["names"]["projects"][0]["folders"].clone();
    assert_eq!(folders, json!([{"path": "/shop", "machine": "m1.", "sessions": 2, "joins": 1}]));

    // The raw payload is fetched when I look at it.
    assert_eq!(hub.get(&format!("/api/v1/events/{}/raw", i["event"]["id"]))["hook_event_name"], "PermissionRequest");
    drop(held);

    // Disconnecting it takes its sessions off the map and keeps what was copied. Adding it again goes on from there.
    let before = story(&hub, "m1.same");
    assert!(w.machine(&["remove", "box"]).contains("Disconnected box") && w.machine(&["remove", "box"]).contains("no machine called box"));
    let box_ = hub.get("/api/v1/inbox")["machines"][1].clone();
    assert_eq!((&box_["ssh"], &box_["state"], &box_["listed"]), (&json!("box"), &json!("disconnected"), &json!(true)), "the panel offers to connect it again");
    hub.until("/api/v1/overview", |v| v.as_array().unwrap().len() == 2);
    say(&w.at("box"), "same", "Stop", json!({"last_assistant_message": "done"}));
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(story(&hub, "m1.same"), before);
    w.machine(&["add", "box"]);
    hub.until("/api/v1/inbox", |v| item(v, "m1.same").is_some_and(|i| i["kind"] == "finished"));
    assert_eq!(story(&hub, "m1.same"), story(&there, "same"));
}

#[test]
fn a_connection_that_keeps_dropping_loses_no_event() {
    let w = World::new();
    let (mut hub, there) = (w.hub(), w.there());
    say(&w.at("box"), "s", "UserPromptSubmit", json!({"prompt": "go"}));
    // Connections mostly end in the middle of a message.
    fs::write(w.at("cut"), "2345").unwrap();
    w.machine(&["add", "box"]);
    for n in 0..40 {
        let id = format!("c{n}");
        say(&w.at("box"), "s", "PreToolUse", bash(&id, &format!("make step{n}")));
        say(&w.at("box"), "s", "PostToolUse", bash(&id, &format!("make step{n}")));
        std::thread::sleep(Duration::from_millis(60));
        if n == 25 {
            hub.kill(); // and the hub itself goes away for a moment
            hub = w.hub();
        }
    }
    say(&w.at("box"), "s", "Stop", json!({"last_assistant_message": "done"}));
    there.until("/api/v1/inbox", |v| item(v, "s").is_some_and(|i| i["kind"] == "finished"));
    let all = story(&there, "s");
    assert_eq!(all.len(), 42);
    let end = Instant::now() + Duration::from_secs(40);
    while hub.request("GET", "/api/v1/sessions/m1.s/card", &[("Authorization", &format!("Bearer {}", hub.token))]).0 != 200 || story(&hub, "m1.s") != all {
        assert!(Instant::now() < end, "{:#?}", story(&hub, "m1.s"));
        std::thread::sleep(Duration::from_millis(100));
    }
    let cuts = fs::read_to_string(w.at("cuts")).unwrap().lines().count();
    assert!(cuts >= 4, "only {cuts} connections were cut");
}

#[test]
fn a_dropped_connection_approves_nothing() {
    let w = World::new();
    let (hub, there) = (w.hub(), w.there());
    w.machine(&["add", "box"]);
    say(&w.at("box"), "s", "UserPromptSubmit", json!({"prompt": "go"}));
    let mut held = ask(&w.at("box"), "s", "c1", "make a");
    let id = answerable(&hub, "m1.s");
    let yes = json!({"allow": true, "confirmed": true});

    w.drop_link();
    let down = hub.until("/api/v1/inbox", |v| !up(v));
    assert!(item(&down, "m1.s").is_some() && down["answerable"] == json!([]), "its last state is still there, but cannot be answered");
    let (status, said) = answer(&hub, &id, yes.clone());
    assert!(status == 409 && said["error"].as_str().unwrap().starts_with("box is not connected"), "{said}");
    assert!(held.waits(), "the agent's own prompt is still open");
    let end = Instant::now() + Duration::from_secs(5); // the next try finds out why
    while !w.machine(&["list"]).contains("Operation timed out. Last heard from less than a minute ago") {
        assert!(Instant::now() < end, "{}", w.machine(&["list"]));
        std::thread::sleep(Duration::from_millis(50));
    }

    // My answer gets lost on the way. It is not sent again once the link is back.
    w.back();
    answerable(&hub, "m1.s");
    w.freeze();
    std::thread::scope(|all| {
        let sent = all.spawn(|| answer(&hub, &id, yes.clone()));
        std::thread::sleep(Duration::from_millis(300));
        w.drop_link();
        let (status, said) = sent.join().unwrap();
        assert!(status == 409 && said["error"].as_str().unwrap().contains("was lost before it confirmed"), "{said}");
    });
    w.back();
    answerable(&hub, "m1.s");
    assert!(held.waits());
    assert!(!story(&there, "s").join("").contains("Allowed"));

    // I answer in the terminal while the link is down.
    w.drop_link();
    hub.until("/api/v1/inbox", |v| !up(v));
    say(&w.at("box"), "s", "PostToolUseFailure", json!({"tool_name": "Bash", "tool_input": {"command": "make a"}, "tool_use_id": "c1", "error": "no"}));
    assert_eq!(held.output(), "", "the waiting hook ended without an answer");
    w.back();
    hub.until("/api/v1/inbox", |v| up(v) && item(v, "m1.s").is_none());
    assert_eq!(answer(&hub, &id, yes).0, 409);
}

/// Talks to the box as a hub does, to say what a real one never would.
fn raw_link(w: &World) -> std::os::unix::net::UnixStream {
    use std::io::{Read, Write};
    let mut link = std::os::unix::net::UnixStream::connect(w.at("box/sb/sb.sock")).unwrap();
    link.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    link.write_all(b"{\"v\":1,\"type\":\"link\"}\0").unwrap();
    let mut hello = [0; 9];
    link.read_exact(&mut hello).unwrap();
    assert_eq!(&hello, br#"{"hello":"#);
    link
}

#[test]
fn an_answer_that_is_late_or_cut_off_approves_nothing() {
    use std::io::{BufRead, BufReader, Write};
    let w = World::new();
    let there = w.there();
    let mut held = ask(&w.at("box"), "s", "c1", "make a");
    let id = answerable(&there, "s");
    let now = || std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
    let text = |at: i64| json!({"ask": {"id": 7, "what": {"answer": {"event": id, "at": at, "answer": {"allow": true}}}}}).to_string();

    let mut link = raw_link(&w);
    link.write_all(&text(now()).as_bytes()[..60]).unwrap();
    drop(link);
    assert!(held.waits(), "the connection ended in the middle of it");
    let mut link = raw_link(&w);
    link.write_all(text(now()).as_bytes()).unwrap(); // all but the line end
    drop(link);
    assert!(held.waits());

    let mut link = raw_link(&w);
    link.write_all(format!("{{\"from\":0}}\n{}\n", text(now() - 11_000)).as_bytes()).unwrap();
    let mut lines = BufReader::new(link.try_clone().unwrap()).lines().map(Result::unwrap);
    let reply = |mut l: &mut dyn Iterator<Item = String>| Iterator::find(&mut l, |l| l.starts_with(r#"{"reply":"#)).unwrap();
    let said = reply(&mut lines);
    assert!(said.contains("took too long"), "{said}");
    assert!(held.waits());

    // And something that it does not know ends the link.
    let mut other = raw_link(&w);
    other.write_all(format!("{}\n", json!({"allow_all": true})).as_bytes()).unwrap();
    std::io::Read::read_to_end(&mut other, &mut vec![]).unwrap();
    assert!(held.waits());

    link.write_all((text(now()) + "\n").as_bytes()).unwrap();
    let said = reply(&mut lines);
    assert!(said.contains(r#""Ok":null"#) && held.output().contains("allow"), "{said}");
}

#[test]
fn i_answer_requests_of_another_machine() {
    let w = World::new();
    let (hub, there) = (w.hub(), w.there());
    w.machine(&["add", "box"]);
    say(&w.at("box"), "s", "UserPromptSubmit", json!({"prompt": "go"}));
    let held = ask(&w.at("box"), "s", "c1", "make a");
    let id = answerable(&hub, "m1.s");
    assert_eq!(answer(&hub, &id, json!({"allow": true})).0, 200);
    let inbox = hub.get("/api/v1/inbox");
    assert!(item(&inbox, "m1.s").is_none() && inbox["answerable"] == json!([]), "the page knows at once: {inbox}");
    assert!(held.output().contains(r#""behavior":"allow""#));
    assert_eq!(answer(&hub, &id, json!({"allow": true})).0, 409, "only once");

    let mut held = ask(&w.at("box"), "s", "c2", "git push --force");
    let id = answerable(&hub, "m1.s");
    assert_eq!(answer(&hub, &id, json!({"allow": true})).0, 428, "critical");
    assert!(held.waits());
    assert_eq!(answer(&hub, &id, json!({"allow": false, "message": "not today"})).0, 200);
    assert!(held.output().contains("not today"));
    assert_eq!(story(&hub, "m1.s"), story(&there, "s"));
}

#[test]
fn i_type_to_an_agent_on_another_machine() {
    if std::process::Command::new("tmux").arg("-V").output().is_err() {
        eprintln!("skipped: tmux is not installed");
        return;
    }
    let w = World::new();
    let (hub, there) = (w.hub(), w.there());
    w.machine(&["add", "box"]);
    let tmux = Tmux(w.at("t.sock").to_str().unwrap().to_owned());
    tmux.run(&["new-session", "-d", "-x", "100", "-y", "30", "PS1='$ ' sh"]);
    let about = tmux.run(&["display-message", "-p", "#{socket_path},#{pid},0 #{pane_id}"]);
    let (server, pane) = about.split_once(' ').unwrap();
    let report = |event: &str, extra: Value| Held::start_in(&w.at("box"), &payload("s", event, extra), &[("TMUX", server), ("TMUX_PANE", pane)]);
    report("UserPromptSubmit", json!({"prompt": "hi"})).output();
    hub.until("/api/v1/sessions", |v| v[0]["session_id"] == "m1.s");
    hub.until("/api/v1/sessions/m1.s/card", |v| v["terminal"] == true);

    let text = tungstenite::Message::text::<String>;
    let keys = |k: &str| tungstenite::Message::binary(k.as_bytes().to_vec());
    let mut ws = terminal(&hub, "m1.s", &hub.token).unwrap();
    let all = read(&mut ws, |t| t.contains('$') && t.contains(r#"{"size":[70,20]}"#));
    assert!(all.contains(r#"{"locked":null}"#), "{all}");
    ws.send(keys("echo on$((40+2))e é\r")).unwrap();
    read(&mut ws, |t| t.contains("on42e é"));
    // More than may be on its way at once, so it has to go on as the page reads.
    ws.send(keys("for i in $(seq 1 3000); do echo line$i; done; echo al$((40+2))l\r")).unwrap();
    read(&mut ws, |t| t.contains("al42l"));

    // A prompt opens: keys go nowhere until I unlock it there.
    report("PreToolUse", bash("c1", "make a")).output();
    let held = report("PermissionRequest", json!({"tool_name": "Bash", "tool_input": {"command": "make a"}}));
    answerable(&hub, "m1.s");
    ws.send(keys("echo lo$((40+2))st\r")).unwrap();
    let all = read(&mut ws, |t| t.contains(r#"{"locked":["#));
    let id: i64 = all.rsplit_once(r#"{"locked":["#).unwrap().1.split(']').next().unwrap().parse().unwrap();
    std::thread::sleep(Duration::from_millis(300));
    assert!(!tmux.run(&["capture-pane", "-p"]).contains("lo42st"));
    ws.send(text(json!({"unlock": id}).to_string())).unwrap();
    read(&mut ws, |t| t.contains(r#"{"locked":null}"#));
    ws.send(keys("echo un$((40+2))locked\r")).unwrap();
    read(&mut ws, |t| t.contains("un42locked"));
    report("PostToolUse", bash("c1", "make a")).output();
    assert_eq!(held.output(), "");

    // The link drops: the page is told, the shell goes on, and I can open it again.
    w.drop_link();
    let all = read(&mut ws, |t| t.contains(r#"{"closed":"#));
    assert!(all.contains("box is no longer connected."), "{all}");
    hub.until("/api/v1/sessions/m1.s/card", |v| v["terminal"] == false);
    let mut ws = terminal(&hub, "m1.s", &hub.token).unwrap();
    assert!(read(&mut ws, |t| t.contains(r#"{"closed":"#)).contains("box is not connected."));
    w.back();
    hub.until("/api/v1/sessions/m1.s/card", |v| v["terminal"] == true);
    let mut ws = terminal(&hub, "m1.s", &hub.token).unwrap();
    read(&mut ws, |t| t.contains("un42locked"));
    tmux.run(&["kill-pane", "-t", pane]);
    read(&mut ws, |t| t.contains(r#"{"closed":"The"#));
    assert!(there.get("/api/v1/sessions")[0]["session_id"] == "s");
}

#[test]
fn deleting_and_archiving_count_on_both_sides() {
    let w = World::new();
    let (hub, there) = (w.hub(), w.there());
    w.machine(&["add", "box"]);
    let file = w.at("t.jsonl");
    fs::write(&file, json!({"type": "user", "uuid": "1", "message": {"role": "user", "content": "private plan"}}).to_string() + "\n").unwrap();
    for s in ["a", "b", "c"] {
        say(&w.at("box"), s, "UserPromptSubmit", json!({"prompt": format!("goal {s}"), "transcript_path": file}));
    }
    hub.until("/api/v1/sessions", |v| v.as_array().unwrap().len() == 3);
    let delete = |d: &Daemon, s: &str| assert_eq!(d.send("POST", "/api/v1/trash", json!({"key": format!("session:{s}")})).0, 200);
    let post = |d: &Daemon, path: &str| assert_eq!(d.send("POST", path, json!({})).0, 200, "{path}");
    let gone = |d: &Daemon, s: &str| d.until("/api/v1/trash", |v| v.as_array().unwrap().iter().any(|e| e["key"] == format!("session:{s}")));
    let back = |d: &Daemon, s: &str| d.until("/api/v1/sessions", |v| v.as_array().unwrap().iter().any(|e| e["session_id"] == s));

    delete(&hub, "m1.a");
    gone(&there, "a");
    post(&there, "/api/v1/sessions/a/restore");
    back(&hub, "m1.a");
    delete(&there, "b");
    gone(&hub, "m1.b");

    // Apart from each other, and then the latest wins.
    w.drop_link();
    hub.until("/api/v1/inbox", |v| !up(v));
    delete(&hub, "m1.a");
    delete(&hub, "m1.c");
    std::thread::sleep(Duration::from_millis(5));
    post(&hub, "/api/v1/sessions/m1.b/restore");
    delete(&there, "a");
    post(&there, "/api/v1/sessions/a/restore");
    w.back();
    gone(&there, "c");
    back(&there, "b");
    back(&hub, "m1.a");
    back(&there, "a");

    // Saved there: the conversation comes here too. Taken out here, it goes there.
    let saved = |d: &Daemon, n: usize| d.until("/api/v1/archive", |v| v.as_array().unwrap().len() == n);
    assert_eq!(there.send("POST", "/api/v1/archive", json!({"session_id": "a"})).0, 200);
    let all = saved(&hub, 1);
    assert_eq!((&all[0]["session_id"], &all[0]["title"]), (&json!("m1.a"), &json!("private plan")));
    post(&hub, "/api/v1/sessions/m1.a/unarchive");
    saved(&there, 0);
    w.drop_link();
    hub.until("/api/v1/inbox", |v| !up(v));
    assert_eq!(there.send("POST", "/api/v1/archive", json!({"session_id": "b"})).0, 200);
    w.back();
    assert_eq!(saved(&hub, 1)[0]["session_id"], "m1.b");
    hub.until("/api/v1/inbox", up);
    assert_eq!(hub.send("POST", "/api/v1/archive", json!({"session_id": "m1.a"})).0, 200);
    saved(&there, 2);
}

#[test]
fn a_machine_leaves_the_map_when_i_disconnect_or_hide_it() {
    let w = World::new();
    let (hub, there) = (w.hub(), w.there());
    say(&w.at("hub"), "here", "UserPromptSubmit", json!({"prompt": "go"}));
    say(&w.at("box"), "s", "UserPromptSubmit", json!({"prompt": "go"}));
    say(&w.at("box"), "t", "UserPromptSubmit", json!({"prompt": "go"}));
    let (_a, _b) = (ask(&w.at("box"), "s", "c1", "make a"), ask(&w.at("box"), "t", "c2", "git push --force"));
    let order = |what: &str, name: &str| assert_eq!(hub.send("POST", "/api/v1/machines", json!({"do": what, "name": name})).0, 200);
    order("add", "box"); // without waiting for it
    let map = |n: usize| hub.until("/api/v1/overview", |v| v.as_array().unwrap().len() == n);
    map(3);
    let queue = |want: &[&str]| {
        hub.until("/api/v1/inbox", |v| {
            let mut all: Vec<&str> = v["items"].as_array().unwrap().iter().map(|i| i["event"]["session_id"].as_str().unwrap()).collect();
            all.sort_unstable();
            all == want
        })
    };
    queue(&["m1.s", "m1.t"]);

    order("hide", "box");
    map(1);
    let inbox = queue(&["m1.t"]); // the critical one
    assert!(inbox["working"] == 1 && inbox["machines"][1]["hidden"] == true, "{inbox}");
    let panel = hub.get("/api/v1/machines");
    assert_eq!(panel["sessions"].as_array().unwrap().iter().map(|s| (s["session_id"].clone(), s["status"].clone())).collect::<Vec<_>>(), [(json!("here"), json!("working")), (json!("m1.s"), json!("approval")), (json!("m1.t"), json!("approval"))]);
    assert_eq!(hub.get("/api/v1/overview?open=m1.s").as_array().unwrap().len(), 2, "opened from the panel, it is there while I look");
    order("hide", "");
    map(0);
    order("show", "");
    order("show", "box");
    map(3);

    order("pause", "box");
    map(1);
    let inbox = queue(&[]);
    assert_eq!((&inbox["machines"][1]["state"], &inbox["machines"][1]["listed"]), (&json!("disconnected"), &json!(true)));
    assert!(w.machine(&["list"]).contains("box  disconnected"));
    say(&w.at("box"), "u", "UserPromptSubmit", json!({"prompt": "meanwhile"}));
    there.until("/api/v1/sessions", |v| v.as_array().unwrap().iter().any(|s| s["session_id"] == "u"));
    order("add", "box");
    map(4); // and nothing was missed
    order("pause", "box");
    order("remove", "box");
    map(1);
    assert!(w.machine(&["list"]).contains("No other machines") && hub.get("/api/v1/inbox")["machines"][1]["listed"] == false);
    order("add", "typo"); // never answered, so there is nothing to offer once I give up on it
    order("pause", "typo");
    assert!(w.machine(&["list"]).contains("No other machines"));
    order("add", "box"); // what was copied is still known
    map(4);
    assert_eq!(hub.send("POST", "/api/v1/machines", json!({"do": "add", "name": "-oX"})).0, 400);
}

#[test]
fn an_agent_started_on_the_other_machine_is_joined_to_the_first() {
    let w = World::new();
    fs::write(w.at("bin/herdr"), "#!/bin/sh\n[ \"$*\" = 'machine list --json' ] && echo '[{\"id\":\"x1\",\"label\":\"gpu\",\"target\":\"me@box\"}]'\n").unwrap();
    fs::set_permissions(w.at("bin/herdr"), fs::Permissions::from_mode(0o755)).unwrap();
    let path = std::env::join_paths([w.at("bin")].into_iter().chain(std::env::split_paths(&std::env::var_os("PATH").unwrap()))).unwrap();
    let hub = Daemon::start_with(&w.at("hub"), &[("SB_SSH", &w.at("ssh")), ("PATH", Path::new(&path))]);
    let _there = w.there();
    w.machine(&["add", "box"]);
    let report = |home: &str, session: &str, pane: &str, event: &str, extra: Value| {
        Held::start_in(&w.at(home), &payload(session, event, extra), &[("HERDR_SOCKET_PATH", "/run/herdr.sock"), ("HERDR_PANE_ID", pane)]).output();
    };
    report("hub", "first", "w1:p1", "UserPromptSubmit", json!({"prompt": "lead", "cwd": "/shop"}));
    let key = hub.send("POST", "/api/v1/projects", json!({"name": "Shop"})).1["key"].clone();
    hub.until("/api/v1/sessions", |v| v[0]["session_id"] == "first");
    assert_eq!(hub.send("POST", "/api/v1/moves", json!({"key": "session:first", "to": key})).0, 200);
    // The same pane is in use here too, by an agent that has nothing to do with it.
    report("hub", "other", "w1:p7", "UserPromptSubmit", json!({"prompt": "other", "cwd": "/else"}));

    let call = bash("c1", r#"herdr --machine gpu agent start helper --kind claude --pane "$PANE""#);
    report("hub", "first", "w1:p1", "PreToolUse", call.clone());
    report("box", "second", "w1:p7", "SessionStart", json!({"source": "startup", "cwd": "/work"}));
    let mut end = call;
    end["tool_response"] = json!({"stdout": r#"{"id":"cli:agent:start","result":{"agent":{"agent":"claude","pane_id":"w1:p7"},"type":"agent_started"}}"#});
    report("hub", "first", "w1:p1", "PostToolUse", end);
    let map = hub.until("/api/v1/overview", |v| v.as_array().unwrap().iter().any(|n| n["parent"] == "first"));
    let of = |id: &str| map.as_array().unwrap().iter().find(|n| n["session_id"] == id).unwrap().clone();
    assert_eq!((&of("m1.second")["parent"], &of("other")["parent"]), (&json!("first"), &Value::Null));
    assert!(of("m1.second")["project"] == of("first")["project"] && of("other")["project"].is_null());
}

#[test]
fn what_i_review_here_is_reviewed_there() {
    let w = World::new();
    let (hub, there) = (w.hub(), w.there());
    w.machine(&["add", "box"]);
    let finish = |session: &str| {
        say(&w.at("box"), session, "UserPromptSubmit", json!({"prompt": "go"}));
        say(&w.at("box"), session, "Stop", json!({"last_assistant_message": "done"}));
    };
    let clear = |session: &str, kind: &str| {
        let inbox = hub.until("/api/v1/inbox", |v| item(v, session).is_some_and(|i| i["kind"] == kind));
        let id = item(&inbox, session).unwrap()["event"]["id"].as_i64().unwrap();
        assert_eq!(hub.send("POST", &format!("/api/v1/events/{id}/clear"), json!({})).0, 200);
    };
    finish("a");
    finish("b");
    clear("m1.a", "finished");
    let inbox = there.until("/api/v1/inbox", |v| item(v, "a").is_none());
    assert!(item(&inbox, "b").is_some(), "only the one I reviewed");
    assert!(there.get("/api/v1/sessions/a/card")["last_reviewed"].is_i64());

    // While the link is down, it is kept for later.
    w.drop_link();
    hub.until("/api/v1/inbox", |v| !up(v));
    clear("m1.b", "finished");
    assert!(item(&there.get("/api/v1/inbox"), "b").is_some());
    w.back();
    there.until("/api/v1/inbox", |v| item(v, "b").is_none());

    // Dismissing a request here must not touch it there: that would unlock the terminal while the prompt is open.
    hub.until("/api/v1/inbox", up);
    let mut held = ask(&w.at("box"), "a", "c1", "make a");
    clear("m1.a", "approval");
    finish("b"); // reviewed after it, so once this has arrived, the dismissal would have too
    clear("m1.b", "finished");
    let inbox = there.until("/api/v1/inbox", |v| item(v, "b").is_none());
    assert!(item(&inbox, "a").is_some_and(|i| i["kind"] == "approval") && held.waits());
}

#[test]
fn what_i_review_there_is_reviewed_here() {
    let w = World::new();
    let (hub, there) = (w.hub(), w.there());
    let finish = |session: &str| {
        say(&w.at("box"), session, "UserPromptSubmit", json!({"prompt": "go"}));
        say(&w.at("box"), session, "Stop", json!({"last_assistant_message": "done"}));
    };
    let clear = |session: &str, kind: &str| {
        let inbox = there.until("/api/v1/inbox", |v| item(v, session).is_some_and(|i| i["kind"] == kind));
        let id = item(&inbox, session).unwrap()["event"]["id"].as_i64().unwrap();
        assert_eq!(there.send("POST", &format!("/api/v1/events/{id}/clear"), json!({})).0, 200);
    };
    for s in ["a", "b", "c"] {
        finish(s);
    }
    clear("a", "finished"); // before they were ever connected
    w.machine(&["add", "box"]);
    let inbox = hub.until("/api/v1/inbox", |v| item(v, "m1.c").is_some() && item(v, "m1.a").is_none());
    assert!(item(&inbox, "m1.b").is_some(), "only the one I reviewed");
    let at = |d: &Daemon, s: &str| d.get(&format!("/api/v1/sessions/{s}/card"))["last_reviewed"].clone();
    assert!(at(&there, "a").is_i64() && at(&hub, "m1.a") == at(&there, "a"));

    clear("b", "finished");
    hub.until("/api/v1/inbox", |v| item(v, "m1.b").is_none());
    w.drop_link();
    hub.until("/api/v1/inbox", |v| !up(v));
    clear("c", "finished");
    assert!(item(&hub.get("/api/v1/inbox"), "m1.c").is_some());
    w.back();
    hub.until("/api/v1/inbox", |v| up(v) && item(v, "m1.c").is_none());

    // A request I dismissed there still waits, so it stays in the queue here.
    let mut held = ask(&w.at("box"), "a", "c1", "make a");
    hub.until("/api/v1/inbox", |v| item(v, "m1.a").is_some());
    clear("a", "approval");
    finish("b");
    clear("b", "finished"); // arrives after the dismissal would have
    hub.until("/api/v1/sessions/m1.b/card", |c| c["last_reviewed"] == at(&there, "b"));
    assert!(item(&hub.get("/api/v1/inbox"), "m1.a").is_some_and(|i| i["kind"] == "approval") && held.waits());

    // Answering from its page counts as reviewing, as it does here.
    let id = there.get("/api/v1/inbox")["answerable"][0].as_i64().unwrap();
    assert_eq!(there.send("POST", &format!("/api/v1/events/{id}/answer"), json!({"allow": true})).0, 200);
    assert!(held.output().contains("allow"));
    hub.until("/api/v1/sessions/m1.a/card", |c| c["last_reviewed"] == at(&there, "a"));
}

#[test]
fn the_hubs_rules_apply_on_the_machine() {
    let w = World::new();
    let (hub, there) = (w.hub(), w.there());
    let own = |command: &str| json!({"id": "", "why": "", "command": command, "level": "critical"});
    assert_eq!(there.send("POST", "/api/v1/rules", own("make there")).0, 200);
    assert_eq!(hub.send("POST", "/api/v1/rules", own("make before")).0, 200);
    w.machine(&["add", "box"]);
    let fires = |d: &Daemon, c: &str| d.send("POST", "/api/v1/rules/try", json!({"command": c})).1["level"] == "critical";
    let until = |c: &str| {
        let end = Instant::now() + Duration::from_secs(5);
        while !fires(&there, c) {
            assert!(Instant::now() < end, "{c}");
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    until("make before");
    assert!(!fires(&there, "make there"), "they replace the ones made there");

    // A request that waits there is scored again, and the hub hears of it.
    let _held = ask(&w.at("box"), "s", "c1", "make now");
    hub.until("/api/v1/inbox", |v| item(v, "m1.s").is_some_and(|i| i["level"] == "normal"));
    assert_eq!(hub.send("POST", "/api/v1/rules", own("make now")).0, 200);
    until("make now");
    hub.until("/api/v1/inbox", |v| item(v, "m1.s").is_some_and(|i| i["level"] == "critical"));
}

#[test]
fn problems_say_what_to_do() {
    let w = World::new();
    let hub = w.hub();
    assert!(w.machine(&["list"]).contains("No other machines"));
    assert!(w.machine(&["add", "-oProxyCommand=x"]).contains("unexpected argument") && w.machine(&["add", "--", "-oProxyCommand=x"]).contains("not a name for ssh"));
    assert!(w.machine(&["add", "nowhere"]).contains("offline: ssh: Could not resolve hostname nowhere"));
    w.machine(&["remove", "nowhere"]);
    assert!(w.machine(&["add", "box"]).contains("the daemon is not running there. Start it there"));
    let _there = w.there();
    assert!(w.machine(&["add", "box"]).contains("box  connected"), "adding it again tries at once");

    for (code, text, want) in [("127", "", "sb is not installed there"), ("255", "me@box: Permission denied (publickey).\n", "Run `ssh box` once"), ("2", "error: unrecognized subcommand 'link'\n", "sb is too old there")] {
        fs::write(w.at("say"), text).unwrap();
        fs::write(w.at("exit"), code).unwrap();
        let said = w.machine(&["add", "box"]);
        assert!(said.contains(want), "{said}");
    }
    w.back();
    // Connecting a machine to itself would show everything twice.
    fs::copy(w.at("hub/sb/host_id"), w.at("box/sb/host_id")).unwrap();
    drop(_there);
    let _there = w.there();
    assert!(w.machine(&["add", "box"]).contains("the same machine as this one"));
    assert_eq!(hub.get("/api/v1/inbox")["items"], json!([]));
}

#[test]
fn files_are_fetched_when_i_look() {
    let w = World::new();
    let (hub, there) = (w.hub(), w.there());
    w.machine(&["add", "box"]);
    let repo = w.at("repo").canonicalize().unwrap_or_else(|_| {
        fs::create_dir(w.at("repo")).unwrap();
        w.at("repo").canonicalize().unwrap()
    });
    let git = |args: &[&str]| assert!(std::process::Command::new("git").arg("-C").arg(&repo).args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"]).args(args).status().unwrap().success());
    let file = repo.join("a.rs");
    fs::write(&file, "pub fn size() -> u32 {\n    1\n}\n").unwrap();
    git(&["init", "-q"]);
    git(&["add", "-A"]);
    git(&["commit", "-qm", "start"]);
    let input = json!({"tool_name": "Edit", "tool_use_id": "e1", "tool_input": {"file_path": file, "old_string": "1", "new_string": "2"}, "cwd": repo, "tool_response": {}});
    say(&w.at("box"), "s", "UserPromptSubmit", json!({"prompt": "two", "cwd": repo}));
    say(&w.at("box"), "s", "PreToolUse", input.clone());
    std::thread::sleep(Duration::from_millis(12));
    fs::write(&file, "pub fn size() -> u32 {\n    2\n}\n").unwrap();
    say(&w.at("box"), "s", "PostToolUse", input);
    let own = there.until("/api/v1/sessions/s/changes", |v| v["files"] != json!([]));
    hub.until("/api/v1/sessions/m1.s/card", |c| c["changed"]["files"][0]["parts"][0]["name"] == "size"); // known without the file

    // With the link down, what changed is known but not line by line.
    w.drop_link();
    hub.until("/api/v1/inbox", |v| !up(v));
    let v = hub.get("/api/v1/sessions/m1.s/changes");
    assert_eq!((&v["away"], &v["files"][0]["expired"], &v["files"][0]["entities"][0]["name"]), (&json!("box"), &json!(true), &json!("size")));
    w.back();
    hub.until("/api/v1/inbox", up);
    let v = hub.get("/api/v1/sessions/m1.s/changes");
    assert_eq!((&v["away"], &v["files"][0]["diff"]), (&Value::Null, &own["files"][0]["diff"]));
    assert_eq!(hub.get("/api/v1/sessions/m1.s/files")[0]["files"], json!(["a.rs"]));
    // And from then on it is here.
    drop(there);
    hub.until("/api/v1/inbox", |v| !up(v));
    assert_eq!(hub.get("/api/v1/sessions/m1.s/changes")["files"][0]["expired"], false);
}
