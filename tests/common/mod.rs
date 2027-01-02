//! Helpers that run the real binary against temporary home directories.
#![allow(dead_code)] // each test file uses only some of them
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};
use tungstenite::{Message, WebSocket};

pub const SB: &str = env!("CARGO_BIN_EXE_sb");

pub fn sb(home: &Path, args: &[&str]) -> Command {
    let mut c = Command::new(SB);
    c.args(args).env("HOME", home).env("SB_HOME", home.join("sb")).env_remove("CLAUDE_CONFIG_DIR").env_remove("CODEX_HOME");
    c
}

pub fn hook(home: &Path, payload: &str) -> (Output, Duration) {
    let t = Instant::now();
    let mut c = sb(home, &["hook", "claude-code"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    c.stdin.take().unwrap().write_all(payload.as_bytes()).unwrap();
    (c.wait_with_output().unwrap(), t.elapsed())
}

pub fn silent(o: &Output) {
    assert!(o.status.success() && o.stdout.is_empty() && o.stderr.is_empty(), "{o:?}");
}

pub struct Daemon {
    child: Child,
    pub port: u16,
    pub token: String,
}

impl Daemon {
    pub fn start(home: &Path) -> Self {
        Daemon::start_with(home, &[])
    }

    pub fn start_with(home: &Path, env: &[(&str, &Path)]) -> Self {
        let mut child = sb(home, &["daemon", "--port", "0"]).envs(env.iter().copied()).stdout(Stdio::piped()).spawn().unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
        assert!(!line.contains("token="), "the token must not end up in the log: {line}");
        let url = String::from_utf8(sb(home, &["open", "--print"]).output().unwrap().stdout).unwrap();
        let (addr, token) = url.trim().rsplit_once("/#token=").expect(&url);
        Daemon { child, port: addr.rsplit(':').next().unwrap().parse().unwrap(), token: token.into() }
    }

    pub fn request(&self, method: &str, path: &str, headers: &[(&str, &str)]) -> (u16, String) {
        self.request_with(method, path, headers, "")
    }

    /// An authorized call with a JSON body.
    pub fn send(&self, method: &str, path: &str, body: Value) -> (u16, Value) {
        let auth = format!("Bearer {}", self.token);
        let (status, text) = self.request_with(method, path, &[("Authorization", &auth), ("Content-Type", "application/json")], &body.to_string());
        (status, serde_json::from_str(&text).unwrap_or_default())
    }

    pub fn request_with(&self, method: &str, path: &str, headers: &[(&str, &str)], body: &str) -> (u16, String) {
        let mut s = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let host = format!("127.0.0.1:{}", self.port);
        let mut req = format!("{method} {path} HTTP/1.1\r\nConnection: close\r\nContent-Length: {}\r\n", body.len());
        if !headers.iter().any(|h| h.0 == "Host") {
            req += &format!("Host: {host}\r\n");
        }
        for (k, v) in headers {
            req += &format!("{k}: {v}\r\n");
        }
        s.write_all((req + "\r\n" + body).as_bytes()).unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).unwrap();
        let (head, body) = out.split_once("\r\n\r\n").unwrap();
        (head.split(' ').nth(1).unwrap().parse().unwrap(), body.to_owned())
    }

    pub fn get(&self, path: &str) -> Value {
        let (status, body) = self.request("GET", path, &[("Authorization", &format!("Bearer {}", self.token))]);
        assert_eq!(status, 200, "{body}");
        serde_json::from_str(&body).unwrap()
    }

    /// Events are handled just after the shim exits, so give them a moment.
    pub fn until(&self, path: &str, ok: impl Fn(&Value) -> bool) -> Value {
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            let v = self.get(path);
            if ok(&v) {
                return v;
            }
            assert!(Instant::now() < end, "{path}: {v:#}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    pub fn kill(mut self) {
        self.child.kill().unwrap(); // SIGKILL
        self.child.wait().unwrap();
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub fn payload(session: &str, event: &str, extra: Value) -> String {
    let mut v = json!({"session_id": session, "hook_event_name": event, "cwd": "/", "prompt_id": "p1"});
    v.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    v.to_string()
}

/// A hook that may hold until the request is answered.
pub struct Held(Child);

impl Held {
    pub fn start(home: &Path, payload: &str) -> Held {
        Held::start_in(home, payload, &[])
    }

    pub fn start_in(home: &Path, payload: &str, env: &[(&str, &str)]) -> Held {
        let mut c = sb(home, &["hook", "claude-code"]);
        for k in ["TMUX", "TMUX_PANE", "HERDR_PANE_ID", "HERDR_SOCKET_PATH"] {
            c.env_remove(k);
        }
        let mut c = c.envs(env.iter().copied()).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        c.stdin.take().unwrap().write_all(payload.as_bytes()).unwrap();
        Held(c)
    }

    pub fn waits(&mut self) -> bool {
        std::thread::sleep(Duration::from_millis(150));
        self.0.try_wait().unwrap().is_none()
    }

    /// Stops it, as the harness does when I answer no in the terminal.
    pub fn stop(mut self) {
        self.0.kill().unwrap();
        self.0.wait().unwrap();
    }

    /// What it returned to the agent. Fails if it does not end soon.
    pub fn output(mut self) -> String {
        let end = Instant::now() + Duration::from_secs(5);
        while self.0.try_wait().unwrap().is_none() {
            if Instant::now() > end {
                self.0.kill().unwrap();
                panic!("the hook still waits");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let (mut out, mut err) = (String::new(), String::new());
        self.0.stdout.take().unwrap().read_to_string(&mut out).unwrap();
        self.0.stderr.take().unwrap().read_to_string(&mut err).unwrap();
        assert!(self.0.wait().unwrap().success() && err.is_empty(), "{err}");
        out
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A tmux server of the test's own.
pub struct Tmux(pub String);

impl Tmux {
    pub fn run(&self, args: &[&str]) -> String {
        let out = Command::new("tmux").args(["-u", "-f", "/dev/null", "-S", &self.0]).args(args).env_remove("TMUX").output().unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }
}

impl Drop for Tmux {
    fn drop(&mut self) {
        self.run(&["kill-server"]); // only the one on this test's own socket
    }
}

pub type Page = WebSocket<TcpStream>;

/// Opens a session's terminal as the page does.
pub fn terminal(d: &Daemon, session: &str, token: &str) -> Option<Page> {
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
pub fn read(ws: &mut Page, ok: impl Fn(&str) -> bool) -> String {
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
