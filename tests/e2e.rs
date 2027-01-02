//! Runs the real binary against temporary home directories.
mod common;
use common::*;
use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use tempfile::TempDir;

#[test]
fn hook_is_silent_without_a_daemon() {
    let home = TempDir::new().unwrap();
    for body in [payload("s", "Stop", json!({})), "not json".into(), String::new()] {
        silent(&hook(home.path(), &body).0);
    }
}

#[test]
fn hook_survives_a_stuck_daemon() {
    let home = TempDir::new().unwrap();
    fs::create_dir(home.path().join("sb")).unwrap();
    let _never_reads = UnixListener::bind(home.path().join("sb/sb.sock")).unwrap();
    let big = payload("s", "Stop", json!({"x": "y".repeat(4 << 20)}));
    let (out, took) = hook(home.path(), &big);
    silent(&out);
    assert!(took < Duration::from_secs(2), "{took:?}");
}

#[test]
fn killing_the_daemon_loses_nothing_stored_and_disturbs_no_hook() {
    let home = TempDir::new().unwrap();
    let d = Daemon::start(home.path());
    silent(&hook(home.path(), &payload("s", "UserPromptSubmit", json!({"prompt": "first"}))).0);
    d.until("/api/v1/sessions", |v| v[0]["goal"] == "first");
    d.kill();
    silent(&hook(home.path(), &payload("s", "UserPromptSubmit", json!({"prompt": "while down"}))).0);

    let d = Daemon::start(home.path()); // the old socket file is still there
    silent(&hook(home.path(), &payload("s", "Stop", json!({"last_assistant_message": "done"}))).0);
    let inbox = d.until("/api/v1/inbox", |v| !v["items"].as_array().unwrap().is_empty());
    assert_eq!(inbox["items"][0]["kind"], "finished");
    assert_eq!(inbox["items"][0]["goal"], "first");
}

#[test]
fn bad_messages_do_not_stop_the_daemon() {
    let home = TempDir::new().unwrap();
    let d = Daemon::start(home.path());
    for body in ["not json", "{}", "[1,2]", r#"{"session_id": 5, "hook_event_name": []}"#] {
        silent(&hook(home.path(), body).0);
    }
    silent(&hook(home.path(), &payload("ok", "UserPromptSubmit", json!({"prompt": "still here"}))).0);
    d.until("/api/v1/sessions", |v| v[0]["goal"] == "still here");
}

#[test]
fn open_shows_the_page_only_while_the_daemon_runs() {
    let home = TempDir::new().unwrap();
    // Stands in for the program that opens the browser.
    let bin = home.path().join("bin");
    fs::create_dir(&bin).unwrap();
    for name in ["open", "xdg-open"] {
        fs::write(bin.join(name), "#!/bin/sh\necho \"$1\" > \"$HOME/opened\"\n").unwrap();
        fs::set_permissions(bin.join(name), fs::Permissions::from_mode(0o755)).unwrap();
    }
    let open = || sb(home.path(), &["open"]).env("PATH", format!("{}:/usr/bin:/bin", bin.display())).output().unwrap();
    let d = Daemon::start(home.path());
    let (o, url) = (open(), format!("http://127.0.0.1:{}/#token={}", d.port, d.token));
    assert!(o.status.success() && o.stdout.is_empty(), "{o:?}");
    assert_eq!(fs::read_to_string(home.path().join("opened")).unwrap().trim(), url);
    drop(d);
    fs::remove_file(home.path().join("opened")).unwrap();
    assert!(!open().status.success() && !home.path().join("opened").exists());
}

#[test]
fn api_rejects_strangers() {
    let home = TempDir::new().unwrap();
    let d = Daemon::start(home.path());
    let auth = format!("Bearer {}", d.token);
    let evil = "http://evil.example";
    assert_eq!(d.request("GET", "/api/v1/inbox", &[]).0, 401);
    assert_eq!(d.request("GET", "/api/v1/overview", &[]).0, 401);
    assert_eq!(d.request("GET", "/api/v1/archive", &[]).0, 401);
    assert_eq!(d.request("DELETE", "/api/v1/archive/1", &[]).0, 401);
    for f in ["/", "/app.js", "/base.js", "/canvas.js", "/panel.js", "/pages.js", "/line.js", "/markdown.js", "/theme.js", "/style.css"] {
        assert_eq!(d.request("GET", f, &[]).0, 200, "{f}");
    }
    assert_eq!(d.request("GET", "/api/v1/inbox", &[("Authorization", "Bearer wrong")]).0, 401);
    assert_eq!(d.request("GET", "/api/v1/inbox", &[("Authorization", &auth), ("Host", "evil.example")]).0, 403);
    assert_eq!(d.request("POST", "/api/v1/events/1/clear", &[("Authorization", &auth), ("Origin", evil)]).0, 403);
    assert_eq!(d.request("GET", "/", &[("Host", "evil.example")]).0, 403);
    let (status, page) = d.request("GET", "/", &[]);
    assert!(status == 200 && !page.contains(&d.token), "the page must not carry the token");
}

#[test]
fn archives_by_hand_and_automatically() {
    let home = TempDir::new().unwrap();
    let d = Daemon::start(home.path());
    let transcript = home.path().join("t.jsonl");
    let write = |answer: &str| {
        let rows = [
            json!({"type": "user", "message": {"content": "Tidy the loader"}}),
            json!({"type": "assistant", "message": {"id": "m", "content": [{"type": "text", "text": answer}]}}),
        ];
        fs::write(&transcript, rows.map(|r| r.to_string()).join("\n")).unwrap();
    };
    let turn = |s: &str| {
        let path = json!({"transcript_path": transcript, "prompt": "Tidy the loader", "last_assistant_message": "x"});
        silent(&hook(home.path(), &payload(s, "UserPromptSubmit", path.clone())).0);
        silent(&hook(home.path(), &payload(s, "Stop", path)).0);
    };
    write("First answer");
    turn("s");
    d.until("/api/v1/inbox", |v| !v["items"].as_array().unwrap().is_empty());
    std::thread::sleep(Duration::from_millis(1200)); // past the point where an automatic save would run
    assert_eq!(d.get("/api/v1/archive"), json!([]), "off by default");

    let (status, v) = d.send("POST", "/api/v1/archive", json!({"session_id": "s"}));
    assert_eq!(status, 200, "{v}");
    let one = format!("/api/v1/archive/{}", v["id"]);
    assert_eq!(d.get(&one)["body"][1]["text"], "First answer");
    assert_eq!(d.send("POST", "/api/v1/archive", json!({"session_id": "unknown"})).0, 409);
    assert_eq!(d.send("POST", "/api/v1/archive", json!({"title": "Steps", "text": "1. build"})).0, 200);
    assert_eq!(d.send("POST", "/api/v1/archive", json!({"title": "Empty", "text": " "})).0, 400);

    assert_eq!(d.send("POST", "/api/v1/settings", json!({"archive_all": true})).0, 200);
    write("Second answer");
    turn("s");
    d.until(&one, |v| v["body"][1]["text"] == "Second answer");
    assert_eq!(d.get("/api/v1/archive").as_array().unwrap().len(), 2);
    assert_eq!(d.get("/api/v1/archive?q=second%20answer")[0]["title"], "Tidy the loader");

    // Taking it out can be undone, even when the agent has deleted its own copy by then.
    assert_eq!(d.get("/api/v1/sessions/s/card")["archived"], v["id"]);
    assert_eq!(d.get(&one)["resume"], "cd '/' && claude --resume s");
    assert_eq!(d.send("POST", "/api/v1/sessions/s/unarchive", json!({})).0, 200);
    assert_eq!(d.send("POST", "/api/v1/sessions/s/unarchive", json!({})).0, 404);
    assert_eq!(d.get("/api/v1/sessions/s/card")["archived"], json!(null));
    fs::remove_file(&transcript).unwrap();
    assert_eq!(d.send("POST", "/api/v1/archive", json!({"session_id": "s"})), (200, json!({"id": v["id"]})));
    let entry = d.get(&one);
    assert_eq!((&entry["body"][1]["text"], &entry["resume"], &entry["deleted"]), (&json!("Second answer"), &json!(null), &json!(null)));
    for (show, drawn, pinned) in [("hide", 0, json!(null)), ("default", 1, json!(false)), ("pin", 1, json!(true))] {
        assert_eq!(d.send("POST", "/api/v1/sessions/s/show", json!({"show": show})).0, 200);
        let map = d.get("/api/v1/overview");
        assert_eq!((&d.get("/api/v1/sessions/s/card")["show"], map.as_array().unwrap().len(), &map[0]["pinned"]), (&json!(show), drawn, &pinned));
    }

    // Deleting the session leaves the copy, which cannot bring it back by itself.
    let (status, t) = d.send("POST", "/api/v1/trash", json!({"key": "session:s"}));
    assert_eq!((status, d.get("/api/v1/overview"), &d.get("/api/v1/trash")[0]["id"]), (200, json!([]), &t["id"]));
    assert_eq!((&d.get(&one)["deleted"], &d.get("/api/v1/sessions/s/card")["trashed"]), (&json!("trash"), &json!(true)));
    assert_eq!((d.send("POST", "/api/v1/sessions/s/show", json!({"show": "pin"})).0, d.get("/api/v1/overview")), (404, json!([])));
    assert_eq!((d.send("POST", "/api/v1/sessions/s/restore", json!({})).0, &d.get(&one)["deleted"]), (200, &json!(null)));

    assert_eq!(d.send("DELETE", &one, json!({})).0, 200);
    assert_eq!(d.get("/api/v1/archive").as_array().unwrap().len(), 1);
}

#[test]
fn sessions_can_be_named_grouped_and_focused() {
    let home = TempDir::new().unwrap();
    let d = Daemon::start(home.path());
    assert_eq!(d.get("/api/v1/inbox")["auto_projects"], false, "off until chosen");
    assert_eq!(d.send("POST", "/api/v1/settings", json!({"auto_projects": true})).0, 200);
    for s in ["a", "b"] {
        silent(&hook(home.path(), &payload(s, "UserPromptSubmit", json!({"prompt": "x"}))).0);
    }
    let node = |i: usize| d.get("/api/v1/overview")[i].clone();
    d.until("/api/v1/overview", |v| v[1].is_object());
    assert_eq!(d.get("/api/v1/inbox")["names"]["projects"][0]["name"], "Project 1");
    let post = |path: &str, body: Value| d.send("POST", &format!("/api/v1/{path}"), body);

    let (status, moved) = post("moves", json!({"key": "session:a", "to": "session:b"}));
    assert_eq!((status, &moved["into"]), (200, &json!("group:1")));
    assert_eq!((&node(0)["group"], &node(1)["group"]), (&json!(1), &json!(1)));
    for (key, name) in [("project:1", " Shop "), ("group:1", "Checkout"), ("session:a", "Fix tax")] {
        assert_eq!(post("names", json!({"key": key, "name": name})).0, 200);
    }
    let names = d.get("/api/v1/inbox")["names"].clone();
    assert_eq!((&names["projects"][0]["name"], &names["groups"][0]["name"]), (&json!("Shop"), &json!("Checkout")));
    assert!([node(0), node(1)].iter().any(|n| n["name"] == "Fix tax"));
    assert_eq!(post("settings", json!({"focus": ["group:1", "session:b"]})).0, 200);
    assert_eq!(d.get("/api/v1/inbox")["focus"], json!(["group:1", "session:b"]));

    assert_eq!(post("moves/undo", moved["undo"].clone()).0, 200);
    assert_eq!((&node(0)["group"], &d.get("/api/v1/inbox")["focus"]), (&json!(null), &json!(["session:b"])), "an empty group cannot stay focused");
    let (status, made) = post("groups", json!({"project": "project:1", "sessions": ["a"], "name": "Taxes"}));
    assert_eq!((status, &node(0)["group"].is_null()), (200, &node(1)["group"].is_number()));
    assert_eq!(post("moves/undo", made["undo"].clone()).0, 200);
    assert_eq!(post("groups", json!({"project": "project:1", "sessions": []})).0, 409);
    assert_eq!(post("positions", json!({"at": [["project:1", 5, 6.5], ["session:a", 1, 2]]})), (200, json!({"before": []})));
    assert_eq!(d.get("/api/v1/inbox")["names"]["projects"][0]["at"], json!([5.0, 6.5]));
    assert!([node(0), node(1)].iter().any(|n| n["session_id"] == "a" && n["at"] == json!([1.0, 2.0])));
    assert_eq!(post("positions", json!({"clear": true, "at": []})).1["before"], json!([["project:1", 5.0, 6.5], ["session:a", 1.0, 2.0]]));
    assert_eq!(d.get("/api/v1/inbox")["focus_hides"], false, "off until chosen");
    assert_eq!(post("settings", json!({"focus_hides": true})).0, 200);
    assert_eq!(d.get("/api/v1/inbox")["focus_hides"], true);
    assert_eq!(post("names", json!({"key": "project:9", "name": "x"})).0, 404);

    assert_eq!(post("descriptions", json!({"key": "project:1", "text": "Checkout"})).0, 200);
    assert_eq!(post("descriptions", json!({"key": "session:a", "text": "x"})).0, 404);
    let p = d.get("/api/v1/inbox")["names"]["projects"][0].clone();
    assert_eq!((&p["description"], &p["folders"]), (&json!("Checkout"), &json!([{"path": "/", "machine": "", "sessions": 2, "joins": 1}])));
    assert_eq!(node(0)["cwd"], "/");
    assert_eq!(d.get("/api/v1/inbox")["confirm_delete"], true, "on until turned off");
    assert_eq!(post("settings", json!({"confirm_delete": false})).0, 200);
    assert_eq!(d.get("/api/v1/inbox")["confirm_delete"], false);
    let (status, t) = post("trash", json!({"key": "project:1"}));
    assert_eq!((status, d.get("/api/v1/overview")), (200, json!([])));
    assert_eq!((post("trash", json!({"key": "project:1"})).0, post("trash", json!({"key": "nonsense"})).0), (409, 400));
    assert_eq!(post("sessions/a/restore", json!({})).0, 200);
    assert_eq!(d.get("/api/v1/overview").as_array().unwrap().len(), 1);
    assert_eq!(post(&format!("trash/{}/restore", t["id"]), json!({})).0, 200);
    assert_eq!((d.get("/api/v1/overview").as_array().unwrap().len(), post("trash/99/restore", json!({})).0), (2, 404));
    assert_eq!(post("names", json!({"key": "nonsense", "name": "x"})).0, 400);
    assert_eq!(post("settings", json!({"focus": ["project:1", "/a/path"]})).0, 400);
    assert_eq!(post("settings", json!({"focus": ["session:a\nproject:1"]})).0, 400);
    assert_eq!(post("settings", json!({"focus": []})).0, 200);
    assert_eq!(d.get("/api/v1/inbox")["focus"], json!([]));
    assert_eq!(post("moves", json!({"key": "session:a", "to": "group:9"})).0, 409);
    assert_eq!(post("moves", json!({"key": "session:a", "to": "unsorted"})).1["into"], "unsorted");
    assert!([node(0), node(1)].iter().any(|n| n["session_id"] == "a" && n["project"].is_null()));
}

#[test]
fn rules_can_change_while_agents_run() {
    let home = TempDir::new().unwrap();
    let d = Daemon::start(home.path());
    let held = std::cell::RefCell::new(vec![]); // the requests stay open until the end
    let ask = |s: &str, command: &str| {
        let tool = json!({"tool_name": "Bash", "tool_input": {"command": command}, "tool_use_id": format!("c-{s}")});
        silent(&hook(home.path(), &payload(s, "PreToolUse", tool.clone())).0);
        held.borrow_mut().push(Held::start(home.path(), &payload(s, "PermissionRequest", tool)));
    };
    let level = |s: &str| {
        let inbox = d.until("/api/v1/inbox", |v| v["items"].as_array().unwrap().iter().any(|i| i["event"]["session_id"] == s));
        inbox["items"].as_array().unwrap().iter().find(|i| i["event"]["session_id"] == s).unwrap()["level"].clone()
    };
    let post = |path: &str, body: Value| d.send("POST", &format!("/api/v1/rules{path}"), body);
    ask("a", "docker system prune -af");
    ask("b", "git push --force");
    assert_eq!((level("a"), level("b")), (json!("normal"), json!("critical")));

    // What is waiting now is judged again, and so is the agent's next action.
    assert_eq!(post("", json!({"why": "Deletes images", "level": "critical", "command": "docker system prune"})).0, 200);
    assert_eq!(post("/force-push/level", json!({"level": "off"})).0, 200);
    assert_eq!((level("a"), level("b")), (json!("critical"), json!("normal")));
    ask("c", "docker system prune");
    assert_eq!(level("c"), "critical");
    assert_eq!(post("/try", json!({"command": "docker system prune"})).1["rules"][0]["why"], "Deletes images");

    for (path, body) in [("", json!({"why": "", "level": "high"})), ("", json!({"why": "x", "level": "high", "command": "curl x | sh"})), ("/root/level", json!({"level": "loud"}))] {
        assert_eq!(post(path, body).0, 400);
    }
    assert_eq!(post("/gone/level", json!({"level": "off"})).0, 404);
    d.kill();

    let d = Daemon::start(home.path()); // changes are kept
    let rules = d.get("/api/v1/rules")["rules"].clone();
    assert_eq!((&rules[0]["id"], &rules[0]["level"]), (&json!("own-1"), &json!("critical")));
    assert_eq!(d.send("DELETE", "/api/v1/rules/own-1", json!({})).0, 200);
    assert_eq!(d.send("POST", "/api/v1/rules/force-push/level", json!({"level": "standard"})).0, 200);
    let inbox = d.get("/api/v1/inbox");
    let critical: Vec<_> = inbox["items"].as_array().unwrap().iter().filter(|i| i["level"] == "critical").map(|i| &i["event"]["session_id"]).collect();
    assert_eq!(critical, ["b"]);

    // Switching rulesets applies to what is waiting too, and undo goes back to the one before.
    let set = |body: Value| d.send("POST", "/api/v1/rulesets", body);
    let critical = || d.get("/api/v1/inbox")["items"].as_array().unwrap().iter().filter(|i| i["level"] == "critical").count();
    assert_eq!(set(json!({"do": "add", "name": "Bare"})).0, 200);
    let (status, cleared) = set(json!({"do": "clear"}));
    assert_eq!((status, d.get("/api/v1/rules")["rules"].clone(), critical()), (200, json!([]), 0));
    assert_eq!((set(json!({"do": "use", "name": "Default"})).0, critical()), (200, 1));
    assert_eq!((set(json!({"do": "undo", "before": cleared["before"]})).0, critical()), (200, 1));
    let now = d.get("/api/v1/rules");
    assert_eq!((&now["sets"], &now["using"], &now["touched"]), (&json!(["Default", "Bare"]), &json!("Bare"), &json!(false)));
    assert_eq!(set(json!({"do": "add", "name": "Bare"})).0, 400);

    let (status, p) = d.send("POST", "/api/v1/projects", json!({"name": "Research"}));
    let names = d.get("/api/v1/inbox")["names"]["projects"].clone();
    assert_eq!((status, &names.as_array().unwrap().last().unwrap()["key"]), (200, &p["key"]));
}

#[test]
fn data_files_are_private() {
    let home = TempDir::new().unwrap();
    let d = Daemon::start(home.path());
    silent(&hook(home.path(), &payload("s", "UserPromptSubmit", json!({"prompt": "x"}))).0);
    d.until("/api/v1/sessions", |v| v[0].is_object());
    let dir = home.path().join("sb");
    assert_eq!(fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
    for f in fs::read_dir(dir).unwrap() {
        let f = f.unwrap();
        assert_eq!(f.metadata().unwrap().permissions().mode() & 0o077, 0, "{:?}", f.path());
    }
}

#[test]
fn uninstall_restores_the_exact_file() {
    let home = TempDir::new().unwrap();
    let settings = home.path().join(".claude/settings.json");
    fs::create_dir(home.path().join(".claude")).unwrap();
    let run = |args: &[&str]| assert!(sb(home.path(), args).stdout(Stdio::null()).status().unwrap().success());

    // Odd formatting that a JSON round trip would lose.
    let original = "{ \"theme\":\"dark\",\n\n\t\"n\": 1.50 }";
    fs::write(&settings, original).unwrap();
    fs::set_permissions(&settings, fs::Permissions::from_mode(0o640)).unwrap();
    run(&["install", "--yes"]);
    assert!(fs::read_to_string(&settings).unwrap().contains("PermissionRequest"));
    let copy = home.path().join("sb/claude-settings.before-install.json");
    assert_eq!(fs::read_to_string(&copy).unwrap(), original, "a plain copy is kept while installed");
    assert_eq!(fs::metadata(&copy).unwrap().permissions().mode() & 0o777, 0o600);
    run(&["install", "--yes"]); // a second install changes nothing
    run(&["uninstall", "--yes"]);
    assert_eq!(fs::read_to_string(&settings).unwrap(), original);
    assert!(!copy.exists(), "the copy is removed once it has been restored");
    assert_eq!(fs::metadata(&settings).unwrap().permissions().mode() & 0o777, 0o640);

    // No file before means no file after.
    fs::remove_file(&settings).unwrap();
    run(&["install", "--yes"]);
    run(&["uninstall", "--yes"]);
    assert!(!settings.exists());

    // A lost copy must not delete the settings: only our entries go.
    fs::write(&settings, original).unwrap();
    run(&["install", "--yes"]);
    fs::remove_file(&copy).unwrap();
    run(&["uninstall", "--yes"]);
    assert_eq!(serde_json::from_str::<Value>(&fs::read_to_string(&settings).unwrap()).unwrap(), json!({"theme": "dark", "n": 1.5}));
    fs::remove_file(&settings).unwrap();

    // Edited after install: keep the edit, remove only our entries.
    run(&["install", "--yes"]);
    let mut v: Value = serde_json::from_str(&fs::read_to_string(&settings).unwrap()).unwrap();
    v["model"] = json!("opus");
    fs::write(&settings, v.to_string()).unwrap();
    run(&["uninstall", "--yes"]);
    assert_eq!(serde_json::from_str::<Value>(&fs::read_to_string(&settings).unwrap()).unwrap(), json!({"model": "opus"}));
}

#[test]
fn installs_for_every_agent_it_finds() {
    let home = TempDir::new().unwrap();
    let run = |args: &[&str]| sb(home.path(), args).output().unwrap();
    assert!(!run(&["install", "--yes"]).status.success(), "no agent, so nothing to do");
    fs::create_dir(home.path().join(".codex")).unwrap();
    let (claude, codex) = (home.path().join(".claude/settings.json"), home.path().join(".codex/hooks.json"));
    let out = run(&["install", "--yes"]);
    assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains("trust them"));
    assert!(codex.exists() && !claude.exists(), "only the agent that is there");

    // An agent that came later is added, and the first is left alone.
    let before = fs::read_to_string(&codex).unwrap();
    fs::create_dir(home.path().join(".claude")).unwrap();
    fs::write(&claude, "not json").unwrap();
    assert!(!run(&["install", "--yes"]).status.success());
    assert_eq!(fs::read_to_string(&claude).unwrap(), "not json");
    fs::write(&claude, "{}").unwrap();
    assert!(run(&["install", "--yes"]).status.success());
    assert_eq!(fs::read_to_string(&codex).unwrap(), before);

    assert!(run(&["uninstall", "--yes"]).status.success());
    assert!(!codex.exists());
    assert_eq!(fs::read_to_string(&claude).unwrap(), "{}");
}

/// An earlier version gave every hook five seconds and did not know about forms.
#[test]
fn install_brings_old_hooks_up_to_date() {
    let home = TempDir::new().unwrap();
    let settings = home.path().join(".claude/settings.json");
    fs::create_dir(settings.parent().unwrap()).unwrap();
    let mine = "{\n  \"model\": \"opus\"   }\n";
    fs::write(&settings, mine).unwrap();
    let run = |args: &[&str]| sb(home.path(), args).output().unwrap();
    let hooks = || serde_json::from_str::<Value>(&fs::read_to_string(&settings).unwrap()).unwrap();
    assert!(run(&["install", "--yes"]).status.success());
    let new = hooks();
    assert_eq!(new["hooks"]["PermissionRequest"][0]["hooks"][0]["timeout"], 86400);

    let mut old = new.clone();
    old["hooks"]["PermissionRequest"][0]["hooks"][0]["timeout"] = json!(5);
    old["hooks"].as_object_mut().unwrap().remove("Elicitation");
    fs::write(&settings, old.to_string()).unwrap();
    assert!(run(&["install", "--yes"]).status.success());
    assert_eq!(hooks(), new);
    let again = run(&["install", "--yes"]);
    assert!(again.status.success() && hooks() == new, "nothing is added twice");

    assert!(run(&["uninstall", "--yes"]).status.success());
    assert_eq!(hooks(), json!({"model": "opus"}));
}

/// Codex says only in its transcript that a command failed, or that the model did.
#[test]
fn a_codex_transcript_is_followed() {
    let home = TempDir::new().unwrap();
    let d = Daemon::start(home.path());
    let transcript = home.path().join("t.jsonl");
    let send = |event: &str, extra: Value| {
        let mut p = json!({"session_id": "c", "turn_id": "t1", "hook_event_name": event, "cwd": "/", "transcript_path": transcript});
        p.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        let mut c = sb(home.path(), &["hook", "codex"]).stdin(Stdio::piped()).spawn().unwrap();
        c.stdin.take().unwrap().write_all(p.to_string().as_bytes()).unwrap();
        assert!(c.wait().unwrap().success());
    };
    send("UserPromptSubmit", json!({"prompt": "Go"}));
    let call = json!({"tool_name": "Bash", "tool_use_id": "x", "tool_input": {"command": "false"}, "tool_response": ""});
    send("PreToolUse", call.clone());
    send("PostToolUse", call);
    let row = |p: Value| json!({"type": "event_msg", "payload": p}).to_string() + "\n";
    let item = json!({"type": "CommandExecution", "id": "x", "status": "failed", "exit_code": 1});
    let failed = row(json!({"type": "task_complete", "turn_id": "t1", "completed_at": 1, "error": {"message": "Usage limit reached"}}));
    // The last line is only half written at first.
    let (a, b) = failed.split_at(40);
    fs::write(&transcript, row(json!({"type": "item_completed", "item": item, "completed_at_ms": 1})) + a).unwrap();
    let wait = |what: &str, done: &dyn Fn() -> bool| {
        let end = Instant::now() + Duration::from_secs(15);
        while !done() {
            assert!(Instant::now() < end, "{what}");
            std::thread::sleep(Duration::from_millis(100));
        }
    };
    wait("the session", &|| !d.get("/api/v1/overview").as_array().unwrap().is_empty());
    wait("the failed command", &|| d.get("/api/v1/sessions/c/card")["failures"]["shown"].as_array().is_some_and(|f| f.len() == 1));
    assert_eq!(d.get("/api/v1/inbox")["items"].as_array().unwrap().len(), 0);
    fs::OpenOptions::new().append(true).open(&transcript).unwrap().write_all(b.as_bytes()).unwrap();
    wait("the failed model", &|| d.get("/api/v1/inbox")["items"][0]["kind"] == "failure");
}

/// From a changed function to the call and prompt behind it, and back. The edits start as soon as the hook returns,
/// as an agent's would.
#[test]
fn changed_functions_lead_to_their_call_and_prompt() {
    let home = TempDir::new().unwrap();
    let repo = home.path().join("w");
    fs::create_dir_all(repo.join("src")).unwrap();
    let git = |args: &[&str]| assert!(Command::new("git").arg("-C").arg(&repo).args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"]).args(args).status().unwrap().success());
    let code = |n: u32| format!("pub fn size() -> u32 {{\n    {n}\n}}\n\n#[test]\nfn works() {{\n    assert!(size() < 1000);\n}}\n");
    fs::write(repo.join("src/lib.rs"), code(0)).unwrap();
    git(&["init", "-q"]);
    git(&["add", "-A"]);
    git(&["commit", "-qm", "start"]);
    let d = Daemon::start(home.path());
    let send = |event: &str, prompt: &str, extra: Value| {
        let mut extra = extra;
        extra["cwd"] = json!(repo);
        extra["prompt_id"] = json!(prompt);
        silent(&hook(home.path(), &payload("s", event, extra)).0);
    };
    let file = repo.join("src/lib.rs");
    // File times on Linux can be several milliseconds behind the clock. A real agent takes longer than that to begin.
    let begin = || std::thread::sleep(Duration::from_millis(if cfg!(target_os = "linux") { 12 } else { 0 }));
    const ROUNDS: u32 = 20;
    for n in 1..=ROUNDS {
        let id = format!("edit{n}");
        let input = json!({"file_path": file, "old_string": "x", "new_string": n.to_string()});
        send("UserPromptSubmit", &id, json!({"prompt": format!("make it {n}")}));
        send("PreToolUse", &id, json!({"tool_name": "Edit", "tool_use_id": id, "tool_input": input}));
        begin();
        fs::write(&file, code(n)).unwrap();
        send("PostToolUse", &id, json!({"tool_name": "Edit", "tool_use_id": id, "tool_input": input, "tool_response": {}}));
    }
    // A command that nobody could tell from its text, which also makes a file.
    let input = json!({"command": "./tool"});
    send("UserPromptSubmit", "run", json!({"prompt": "run the tool"}));
    send("PreToolUse", "run", json!({"tool_name": "Bash", "tool_use_id": "run", "tool_input": input}));
    begin();
    fs::write(&file, code(ROUNDS).replace("#[test]\nfn works() {\n    assert!(size() < 1000);\n}\n", "")).unwrap();
    fs::write(repo.join("made.txt"), "x").unwrap();
    send("PostToolUse", "run", json!({"tool_name": "Bash", "tool_use_id": "run", "tool_input": input, "tool_response": {}}));

    let v = d.until("/api/v1/sessions/s/changes", |v| v["calls"].as_array().unwrap().len() == ROUNDS as usize + 1);
    let prompt = |i: &Value| v["calls"][i.as_u64().unwrap() as usize]["prompt"]["text"].clone();
    let lib = v["files"].as_array().unwrap().iter().find(|f| f["name"] == "src/lib.rs").unwrap();
    let size = lib["entities"].as_array().unwrap().iter().find(|e| e["name"] == "size").unwrap();
    assert_eq!((size["by"].as_array().unwrap().len(), prompt(&size["by"][0])), (ROUNDS as usize, json!(format!("make it {ROUNDS}"))));
    assert_eq!(lib["gap"], false);
    assert_eq!(lib["unsure"], Value::Null, "an edit was not read in time");
    let test = lib["entities"].as_array().unwrap().iter().find(|e| e["name"] == "works").unwrap();
    assert_eq!((&test["flags"][0]["flag"], prompt(&test["by"][0])), (&json!("test_removed"), json!("run the tool")));
    assert!(v["files"].as_array().unwrap().iter().any(|f| f["name"] == "made.txt" && f["status"] == "added"));

    let root = repo.canonicalize().unwrap();
    assert_eq!(lib["root"], json!(root));
    assert_eq!(d.get("/api/v1/sessions/s/files"), json!([{"root": root, "count": 2, "files": ["made.txt", "src/lib.rs"]}]));

    // And back: the command in the timeline says what it changed, and can be found by the function's name.
    let t = d.get("/api/v1/sessions/s/timeline?q=works&preset=changes");
    let rows: Vec<&Value> = t["turns"].as_array().unwrap().iter().flat_map(|t| t["rows"].as_array().unwrap()).collect();
    assert_eq!(rows.len(), 1, "{t:#}");
    assert_eq!((&rows[0]["event"]["detail"]["command"], &rows[0]["changed"][0]["files"].as_array().unwrap().len()), (&json!("./tool"), &2));
    let one = d.get(&format!("/api/v1/sessions/s/changes?call={}", rows[0]["changed"][0]["id"]));
    assert_eq!(one["files"].as_array().unwrap().len(), 2);
    let card = d.get("/api/v1/sessions/s/card");
    assert_eq!(card["changed"]["files"].as_array().unwrap().len(), 2);

    // Versions are only served to the page, and never as something a browser would show.
    let path = format!("/api/v1/blobs/{}", lib["after"].as_str().unwrap());
    assert_eq!(d.request("GET", &path, &[]).0, 401);
    let (status, body) = d.request("GET", &path, &[("Authorization", &format!("Bearer {}", d.token))]);
    assert!(status == 200 && body.contains("pub fn size"));
}

#[test]
fn install_asks_first() {
    let home = TempDir::new().unwrap();
    fs::create_dir(home.path().join(".claude")).unwrap();
    let out = sb(home.path(), &["install"]).stdin(Stdio::null()).output().unwrap();
    assert!(!out.status.success());
    assert!(!home.path().join(".claude/settings.json").exists());
}

/// Prints the shim's overhead. The 20 ms limit is only meaningful in a release build:
/// `cargo test --release --test e2e overhead -- --ignored --nocapture`
#[test]
#[ignore]
fn overhead() {
    let home = TempDir::new().unwrap();
    let _d = Daemon::start(home.path());
    let body = payload("s", "PostToolUse", json!({"tool_name": "Bash", "tool_input": {"command": "ls"}, "tool_response": {"stdout": "x".repeat(20_000)}}));
    let mut ms: Vec<f64> = (0..400).map(|_| hook(home.path(), &body).1.as_secs_f64() * 1000.0).collect();
    ms.sort_by(f64::total_cmp);
    println!("shim overhead, 400 runs: p50 {:.1} ms, p95 {:.1} ms, max {:.1} ms", ms[200], ms[380], ms[399]);
    assert!(ms[380] < 20.0);
}
