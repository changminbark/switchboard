//! Live terminals of sessions that run in a multiplexer. The multiplexer keeps owning them: one helper process per
//! visible terminal passes on what it shows, and takes keys.
mod herdr;
mod tmux;

use crate::daemon::{App, now};
use anyhow::{Context, Result, bail};
use axum::extract::ws::{Message, WebSocket};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

/// Where a hook ran, from the variables that the multiplexer sets.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Pane {
    /// Ids start again with each server, so the server's process id belongs to them.
    Tmux { socket: String, server: String, id: String },
    Herdr { socket: String, id: String },
}

impl Pane {
    pub fn here() -> Option<Pane> {
        let get = |k| std::env::var(k).ok().filter(|v| !v.is_empty());
        // herdr clears tmux's variables in its panes. So if they are set, tmux is the innermost of the two.
        if let (Some(tmux), Some(id)) = (get("TMUX"), get("TMUX_PANE")) {
            let mut parts = tmux.rsplitn(3, ',');
            let (_, server, socket) = (parts.next()?, parts.next()?, parts.next()?);
            return Some(Pane::Tmux { socket: socket.into(), server: server.into(), id });
        }
        Some(Pane::Herdr { socket: get("HERDR_SOCKET_PATH")?, id: get("HERDR_PANE_ID")? })
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Pane::Tmux { .. } => "tmux",
            Pane::Herdr { .. } => "herdr",
        }
    }

    /// The values become arguments and commands, and anything of mine can write to the daemon's socket.
    pub fn valid(&self) -> bool {
        let (socket, id) = match self {
            Pane::Tmux { socket, id, server } if server.bytes().all(|b| b.is_ascii_digit()) => (socket, id.strip_prefix('%').unwrap_or("?")),
            Pane::Herdr { socket, id } => (socket, id.as_str()),
            _ => return false,
        };
        socket.starts_with('/') && !socket.contains(char::is_control) && !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b':')
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Size {
    pub cols: u16,
    pub rows: u16,
}

/// What a multiplexer's helper says.
#[derive(Debug, PartialEq)]
pub enum Out {
    /// Bytes for the terminal on the page.
    Screen(Vec<u8>),
    Size(Size),
    /// Something to ask the helper.
    Ask(Vec<u8>),
    Closed(&'static str),
}

/// Translates between one pane and the page. It does no input or output itself.
pub trait TerminalControl: Send {
    /// The helper process to start.
    fn command(&self, size: Size) -> std::process::Command;
    /// What to tell it first.
    fn start(&mut self, size: Size) -> Vec<u8>;
    /// Takes one line of its output, without the line end.
    fn output(&mut self, line: &[u8]) -> Vec<Out>;
    fn input(&self, keys: &[u8]) -> Vec<u8>;
    fn resize(&mut self, size: Size) -> Vec<u8>;
    /// Scrolls back (below zero) or forward. Empty if the page does it by itself.
    fn scroll(&self, lines: i32) -> Vec<u8>;
}

/// Finds a program even if the daemon was started with a short PATH.
pub fn program(name: &str) -> PathBuf {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mine = crate::paths::home().map(|h| h.join(".local/bin")); // where herdr installs itself
    let usual = ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"].map(PathBuf::from).into_iter().chain(mine);
    std::env::split_paths(&path).chain(usual).map(|d| d.join(name)).find(|p| p.is_file()).unwrap_or_else(|| name.into())
}

fn open(pane: &Pane) -> Result<Box<dyn TerminalControl>> {
    Ok(match pane {
        Pane::Tmux { socket, server, id } => Box::new(tmux::Tmux::find(socket, server, id)?),
        Pane::Herdr { socket, id } => Box::new(herdr::Herdr::new(socket, id)),
    })
}

/// What the page may ask for. Keys come as binary messages instead.
#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Ask {
    Resize(u16, u16),
    Scroll(i32),
    /// Let me type while this request is open.
    Unlock(i64),
}

fn size(cols: u16, rows: u16) -> Size {
    Size { cols: cols.clamp(20, 500), rows: rows.clamp(5, 300) }
}

/// Lone Enters that follow each other faster than this are dropped. A held key repeats about this fast at most.
const ENTER_GAP: Duration = Duration::from_millis(25);

/// The page, either connected to this daemon or to the hub that passes everything on.
pub trait Page: Send {
    fn send(&mut self, message: Message) -> impl Future<Output = Result<()>> + Send;
    /// None once it is gone. Nothing is lost if this is dropped while it waits.
    fn next(&mut self) -> impl Future<Output = Option<Message>> + Send;
    fn close(&mut self) -> impl Future<Output = ()> + Send;
}

impl Page for WebSocket {
    async fn send(&mut self, message: Message) -> Result<()> {
        Ok(WebSocket::send(self, message).await?)
    }
    async fn next(&mut self) -> Option<Message> {
        self.recv().await?.ok()
    }
    async fn close(&mut self) {
        let _ = WebSocket::send(self, Message::Close(None)).await;
    }
}

/// Connects the page to a session's terminal until either side ends.
pub async fn serve(app: Arc<App>, session: String, cols: u16, rows: u16, mut page: impl Page) {
    let why = match run(&app, &session, size(cols, rows), &mut page).await {
        Ok(why) => why.to_owned(),
        Err(e) => format!("{e:#}"),
    };
    let _ = page.send(Message::text(json!({"closed": why}).to_string())).await;
    page.close().await;
}

async fn run(app: &Arc<App>, session: &str, size: Size, page: &mut impl Page) -> Result<&'static str> {
    let pane = app.pane(session)?.context("This session is not running in herdr or tmux.")?;
    let mut control = tokio::task::spawn_blocking(move || open(&pane)).await??;
    // Dropping it disconnects. The agent and its terminal go on.
    let mut child = Command::from(control.command(size)).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true).spawn().context("The multiplexer did not start")?;
    let (Some(mut to), Some(from)) = (child.stdin.take(), child.stdout.take()) else { bail!("no pipes") };
    let mut from = BufReader::with_capacity(1 << 16, from);
    page.send(Message::text(json!({"history": control.scroll(-1).is_empty()}).to_string())).await?;
    to.write_all(&control.start(size)).await?;
    let mut updates = app.updates.subscribe();
    let (mut unlocked, mut shown, mut entered) = (HashSet::new(), None, None::<Instant>);
    let mut line = vec![];
    // Keys from just after a tool call began. They are dropped if it asks for permission.
    let mut held: Vec<Vec<u8>> = vec![];
    loop {
        let lock = app.requests.locked(session, &unlocked);
        let may_ask = app.requests.may_ask(session);
        if lock.is_some() {
            held.clear();
        } else if may_ask.is_none() {
            for keys in held.drain(..) {
                if keys.contains(&b'\r') {
                    app.typed(session, now());
                }
                to.write_all(&control.input(&keys)).await?;
            }
        }
        if shown.as_ref() != Some(&lock) {
            page.send(Message::text(json!({"locked": lock}).to_string())).await?;
            shown = Some(lock);
        }
        tokio::select! {
            // `line` keeps what was read if another branch wins.
            read = from.read_until(b'\n', &mut line) => {
                if read? == 0 {
                    return Ok("The terminal was closed.");
                }
                let mut screen = vec![];
                loop {
                    for out in control.output(line.strip_suffix(b"\n").unwrap_or(&line)) {
                        match out {
                            Out::Screen(bytes) => screen.extend(bytes),
                            Out::Ask(bytes) => to.write_all(&bytes).await?,
                            Out::Size(s) => {
                                if !screen.is_empty() {
                                    page.send(Message::binary(std::mem::take(&mut screen))).await?;
                                }
                                page.send(Message::text(json!({"size": [s.cols, s.rows]}).to_string())).await?;
                            }
                            Out::Closed(why) => return Ok(why),
                        }
                    }
                    line.clear();
                    // Whole lines that have already arrived go out together.
                    if screen.len() > 1 << 18 || !from.buffer().contains(&b'\n') {
                        break;
                    }
                    from.read_until(b'\n', &mut line).await?;
                }
                if !screen.is_empty() {
                    page.send(Message::binary(screen)).await?;
                }
            }
            message = page.next() => match message {
                None | Some(Message::Close(_)) => return Ok("Disconnected."),
                Some(Message::Binary(keys)) => {
                    // Checked here and not only on the page, because a key could accept what was just asked.
                    if app.requests.locked(session, &unlocked).is_some() {
                        continue;
                    }
                    // Claude Code works through a queue of keys. Enters in it from before the lock could accept the prompt.
                    if keys[..] == *b"\r" && entered.replace(Instant::now()).is_some_and(|t| t.elapsed() < ENTER_GAP) {
                        continue;
                    }
                    // The loop sends them on, at once if no tool call just began.
                    held.push(keys.to_vec());
                }
                Some(Message::Text(text)) => match serde_json::from_str(&text) {
                    Ok(Ask::Resize(cols, rows)) => to.write_all(&control.resize(self::size(cols, rows))).await?,
                    Ok(Ask::Scroll(lines)) => to.write_all(&control.scroll(lines.clamp(-200, 200))).await?,
                    Ok(Ask::Unlock(id)) => {
                        unlocked.insert(id);
                    }
                    Err(_) => {}
                },
                Some(_) => {}
            },
            // The lock may have changed. Missed updates do not matter, since it is read again each time.
            _ = updates.recv() => {}
            _ = tokio::time::sleep_until(may_ask.unwrap_or_else(Instant::now).into()), if !held.is_empty() => {}
        }
    }
}

pub fn parse(pane: &str) -> Option<Pane> {
    serde_json::from_str(pane).ok().filter(Pane::valid)
}

pub fn from_message(pane: Option<Value>) -> Option<Pane> {
    serde_json::from_value(pane?).ok().filter(Pane::valid)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panes_cannot_smuggle_commands() {
        let tmux = |socket: &str, server: &str, id: &str| Pane::Tmux { socket: socket.into(), server: server.into(), id: id.into() }.valid();
        assert!(tmux("/tmp/tmux-501/default", "42", "%3"));
        assert!(!tmux("/tmp/x\nkill-server", "42", "%3") && !tmux("relative", "42", "%3"));
        assert!(!tmux("/t", "42", "3") && !tmux("/t", "42", "%") && !tmux("/t", "42", "%3 ; kill-server") && !tmux("/t", "x", "%3"));
        assert!(Pane::Herdr { socket: "/h".into(), id: "w1:p2".into() }.valid());
        assert!(!Pane::Herdr { socket: "/h".into(), id: "--help".into() }.valid());
    }
}
