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

    // Removing it leaves what was copied, and adding it again goes on from there.
    let before = story(&hub, "m1.same");
    assert!(w.machine(&["remove", "box"]).contains("Removed box") && w.machine(&["remove", "box"]).contains("no machine called box"));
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
    let inbox = hub.until("/api/v1/inbox", |v| item(v, "m1.s").is_some_and(|i| i["kind"] == "approval"));
    let id = item(&inbox, "m1.s").unwrap()["event"]["id"].as_i64().unwrap();
    let allow = || hub.send("POST", &format!("/api/v1/events/{id}/answer"), json!({"allow": true, "confirmed": true})).0;
    assert_eq!((&inbox["answerable"], allow()), (&json!([]), 409), "answers over the link come later");

    w.drop_link();
    let down = hub.until("/api/v1/inbox", |v| !up(v));
    assert!(item(&down, "m1.s").is_some() && allow() == 409, "its last state is still there, but cannot be answered");
    assert!(held.waits(), "the agent's own prompt is still open");
    let end = Instant::now() + Duration::from_secs(5); // the next try finds out why
    while !w.machine(&["list"]).contains("Operation timed out. Last heard from less than a minute ago") {
        assert!(Instant::now() < end, "{}", w.machine(&["list"]));
        std::thread::sleep(Duration::from_millis(50));
    }

    // I answer in the terminal meanwhile. The hub learns of it once the link is back, and approves nothing itself.
    w.back();
    hub.until("/api/v1/inbox", up);
    assert!(held.waits() && allow() == 409);
    let stays = there.get("/api/v1/inbox");
    assert!(item(&stays, "s").is_some_and(|i| i["kind"] == "approval") && !story(&there, "s").join("").contains("Allowed"));
    w.drop_link();
    hub.until("/api/v1/inbox", |v| !up(v));
    say(&w.at("box"), "s", "PostToolUseFailure", json!({"tool_name": "Bash", "tool_input": {"command": "make a"}, "tool_use_id": "c1", "error": "no"}));
    assert_eq!(held.output(), "", "the waiting hook ended without an answer");
    w.back();
    hub.until("/api/v1/inbox", |v| up(v) && item(v, "m1.s").is_none());

    // A hub that says anything else than what it may say is cut off, and nothing happens.
    let mut held = ask(&w.at("box"), "s", "c2", "make b");
    let request = there.until("/api/v1/inbox", |v| v["answerable"] != json!([]))["answerable"][0].clone();
    use std::io::{Read, Write};
    let mut link = std::os::unix::net::UnixStream::connect(w.at("box/sb/sb.sock")).unwrap();
    link.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    link.write_all(b"{\"v\":1,\"type\":\"link\"}\0").unwrap();
    let mut hello = [0; 9];
    link.read_exact(&mut hello).unwrap();
    assert_eq!(&hello, br#"{"hello":"#);
    link.write_all(format!("{}\n", json!({"answer": {"id": request, "allow": true}})).as_bytes()).unwrap();
    link.read_to_end(&mut vec![]).unwrap(); // until the daemon ends it
    assert!(held.waits());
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
