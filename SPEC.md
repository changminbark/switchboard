# Switchboard (working name)

Protects my attention while several coding agents work on different things. It decides what deserves an interruption, and gets me back up to speed quickly when I switch.

This document holds the goals, the decisions and their reasons, and what is planned. `README.md` describes how the built product behaves, and `docs/` the database and what each agent's hooks guarantee.

## Problem

Running agents on different tasks makes me the bottleneck. Every switch costs me: I have to rebuild what the task was, what the agent did, and what it needs. Agents also interrupt at random, so I switch more often than the work requires.

**Success tests:**
1. Returning to a session after an hour, I can say within 15 seconds what it is for, what changed, and what it needs from me.
2. I switch between projects less often than before, not just faster.

**Feature test:** every feature must reduce the number of switches or the cost of one. Otherwise it waits.

## Status

Updated 2027-01-02. Tested on macOS with Claude Code 2.1.358 and Codex CLI 0.180.0. On Linux (Ubuntu 24.04) it was tried with real Claude Code sessions, in tmux and herdr, but not with Codex.

| Milestone | Status |
|---|---|
| M0: spike | Done. Remote approval is viable (`docs/claude-code.md`) |
| M1: read-only, Claude Code | Done. Both success tests held in real use |
| M2: read-only, Codex | Built. Tested mostly against a scripted stand-in for the model, and not in daily use (`docs/codex.md`) |
| M3: semantic changes | Done. Not tested with real Codex |
| M4: respond | Done. Tried with real Claude Code sessions in tmux and herdr, not yet in daily use. Codex is answered in its terminal |
| M5: multiple machines | Built. Tried with real Claude Code sessions between a Mac and a Linux machine, in herdr and tmux: answers, terminals, a line, and a dropped connection. Not yet in daily use |
| M6: desktop app | Not started |
| First public release | Not started |

Described below but not built: labels, and filters by function. Not tested: real task lists in the reconstructed state.

## Working on this

- Do not start a milestone or the public release until I ask. After each milestone, stop, so that I can use it for real work first. The public release comes after M6.
- Before each milestone, compare at least two approaches briefly and pick the simplest correct one.
- Ask before adding a service, a queue or a second database.
- Test adapters by replaying recorded payloads (`tests/fixtures/`).
- Keep the UI simple and graphical. A control stays in the same place when it is used.
- Keep docs lean. Update the Status section, and the README with its screenshots, when something changes.

## Not building

- A terminal multiplexer. herdr, tmux or a plain terminal owns the PTY. Switchboard shows their terminals through adapters (M4) and must stay useful with none installed.
- An agent, orchestrator or auto-approver of its own. Much later, an outside agent may orchestrate through Switchboard (see Orchestration).
- A sandbox. Risk flags are advisory.
- Hosted service, accounts or a mobile app.

## Architecture

    harness hook -> `sb hook` shim -> local daemon -> SQLite -> local web UI
                                          |
                                          +-> terminal adapters (M4, optional): herdr, tmux
                                          +-> SSH links (M5): the daemons on my other machines

One Rust binary, `sb`, holds all of it.

- **Shim:** forwards hook JSON over a Unix socket. It must never disturb an agent: if the daemon is down, it exits 0 with no output. It may add at most 20 ms at p95.
- **Daemon:** normalizes events, scores risk and finds what changed.
- **UI:** a plain web client of the daemon's API, so that a desktop shell can wrap it unchanged. Served on loopback only, with a per-install token and Origin checks, because it will be able to approve commands.
- **Untrusted text:** whatever comes from an agent is shown as text, never as HTML.
- **Harness adapters:** one module per harness. Raw payloads are stored next to the normalized event, so adapters can be fixed and replayed. Each adapter declares what it supports, and the UI hides what is missing.
- **Secrets:** known patterns are redacted before anything is written to disk, raw payloads included. Data files are mode 0600.

### Extension points

Three separate interfaces, so a tool can implement any subset:

| Interface | Direction | Purpose | Implementations |
|---|---|---|---|
| `EventSource` | in | produces normalized events | Claude Code, Codex, any multiplexer |
| `TerminalControl` (M4) | both | streams one pane's screen, sends keys to it, resizes it | herdr, tmux, my own multiplexer later |
| Daemon API | out | events, status and risk | web UI, desktop shell, a multiplexer sidebar |

- In-tree adapters are Rust traits. Out-of-tree tools use the same versioned JSON messages over the daemon's Unix socket.
- Key sessions by harness session ID, never by pane ID. Sessions can move between panes or have none.
- Nothing in the core may depend on a terminal adapter. Building both herdr and tmux is the test that `TerminalControl` is general.
- A future multiplexer of mine is a separate program that uses these interfaces and gets no private access. Add no other abstraction for it until it exists.

### Event model

The event log is append-only, and everything in the UI is derived from it. Only erasing a session from the Trash removes events. What I decide, such as names, places and reviews, is stored separately. `src/event.rs` defines the events and `docs/database.md` the tables.

- A later discovery is a new event that refers to the earlier one. For example, Codex's hooks do not say that a command failed, so a `tool_error` follows its `tool_end` once the transcript shows it.
- Every event has a `host_id`, the machine it happened on. Events copied from another machine are added the same way (see M5).

## What is built

### Map and projects

- **The map is home:** a frame per project, optional groups inside it, a card per session, and its subagents underneath. There are only these two levels, projects and groups. A view shows shapes, states and counts first, and text waits one click away.
- **Cards keep their place** when their state changes, and what I place by hand stays there. Every move can be undone.
- **A folder belongs to one project at most, and a project can have several folders.** A folder is the repository a session is started in, or the folder itself outside one. New sessions join their folder's project, or else go to Unsorted, unless a setting gives each new folder a project.
- Switches are counted between my projects, not between folders.
- Red, orange and yellow mean that something needs me, so they are not offered as colors for projects.
- **A session stays on the map** until it is closed or inactive for a day, unless it needs me. I can pin it there, or hide it until something new happens. The one I have open is always drawn.

### Re-entry card

Every session opens on this card, not on the timeline. It must fit without scrolling:

- **Goal:** my original prompt, in my words
- **My note:** an optional one-liner I left when switching away
- **Since you last reviewed:** functions changed, failures, compactions
- **Needs from you:** the one question or decision, with its risk

Depth is always one step away: card -> timeline -> single event -> raw payload. Everything comes from the event log and quotes the agent where relevant. There is no LLM summary.

"Last reviewed" is when I last marked the session reviewed. Replying to it from Switchboard counts too. Opening it, or dismissing a request, does not.

### Interruptions

| When | What |
|---|---|
| Immediately | critical-risk approvals |
| At my next break | other approvals, questions, failures |
| Never notified, waits in the queue | finished work, progress |

- Notifications are off until I turn them on, separately for critical approvals and for breaks.
- A break is when I finish the current item, or a timer (default 25 minutes).
- Focus holds everything else back, and **Mute all** holds everything. Critical approvals always stay in the queue, whether the session is held back, hidden or deleted.
- The queue puts critical items first, then the rest of the current project, then other projects by waiting time.
- Switches between projects, and the time from opening a session to acting, are recorded locally to check the success tests.
- Past a soft limit of sessions waiting for review (default 3), suggest clearing some first. Never block.

### Timeline, labels and filters

- My prompts, approvals, answers and interrupts are never collapsed. Runs of reads and searches are.
- **Intent** is what the agent *said*, never inferred reasoning. Label it "stated" and link to its source. If there is none, say so.
- Categories are assigned by the adapter. **Labels** (not built) are mine: free text, several per event or session.
- Filters combine and live in the URL, so a view can be bookmarked.

### Reconstructed state

What the agent is likely working from: the latest compaction summary, instruction files, what happened since, and its plan. The title says "Reconstructed" because it is not the exact context window. Constraints of mine that are missing from a summary are flagged "possibly dropped", because that is only a text heuristic.

### Risk

Deterministic rules, and no LLM scoring. Every flag shows the rule that fired.

| Level | Examples |
|---|---|
| Critical | recursive delete outside the worktree, force push, `curl \| sh`, reading credential files, production deploy or database commands |
| High | writes outside the worktree, dependency or lockfile changes, CI config, deleted tests, new `unsafe` |
| Normal | edits inside the worktree, builds, tests |
| Quiet | reads, searches |

- Shell that cannot be parsed is High, not Normal.
- The rules see the command, not what a script does once it runs. So the UI must never say "safe", only "no rule matched".
- My changes to the rules are stored apart and applied on top, so the built-in rules can still improve with updates.
- Changed rules apply to the next action and to requests still waiting for me. What already happened keeps its level.

### Changes

- From a changed function I can get to the calls and prompts behind it, and back. The view shows the net result, so what was changed and then changed back is left out.
- Two layouts of the same changes: a list of files, and the project's folders. The folders also show what did not change, faintly, from `git ls-files`. Above 20,000 files, or without git, they show only the changed files.
- `sem-core` finds and compares functions. Do not write an AST differ or draw raw ASTs. Rust has functions and flags; other languages have a line diff.
- **Attribution:** the daemon compares files before and after each call, in the same way for every agent. An edit tool names its files; for a shell command, `git status` says what moved. The shim waits up to 50 ms for this, so that "before" and "after" are exact.
- When it is unclear which call changed a file, say so instead of guessing. Recommend one worktree per agent.
- Versions of changed files, and files saved outside the project, are kept for 30 days, up to 5 MB each. `.gitignore` is respected, and the contents of files that can hold credentials are not kept.

**Not seen:**
- a command that changes a file and commits it in one go (`sed … && git commit`)
- what a background command changes after its call ended, and files changed by MCP tools
- that a change was mine, if I made it while a command was running
- which of two commands within a fraction of a second changed a file: the second gets both changes
- moves between files: a moved function shows as deleted and added, and a moved test as "Test removed"
- shell commands in folders without git, or where `git status` takes over 5 seconds or lists over 5,000 files

### Archive and Trash

- **The Archive** keeps sessions and notes, because harnesses delete old transcripts. It reads the harness's transcript, since the event log misses what was said while the daemon was down. It holds words and one line per action, not tool output or hidden reasoning.
- **The Trash** holds sessions I deleted, and unpinned ones without activity for 14 days. After 30 days their data is erased and overwritten. Deleting never touches the harness's own session or the copy in the Archive.

## M4: respond

In the session panel, the **Now** tab gets the session's own terminal below the re-entry card, so I can talk to the agent without finding its window. There is no separate chat: the terminal is the chat. Requests can also be answered with buttons, through the harness's hooks, which works without a multiplexer too.

**Terminal:**
- It is the agent's real terminal, streamed from herdr or tmux, which keep owning it. Switchboard never starts a terminal or an agent. Closing the panel only disconnects.
- **It must feel instant.** Drawn on the GPU, streamed over one WebSocket per terminal, with no polling. Nothing is connected while it is not on screen.
- **Renderer:** xterm.js with its WebGL addon, kept in the repository (124 KB compressed). With six terminals repainting constantly it held 120 frames a second; ghostty-web reached 56, because it draws on the CPU, and restty is 4 MB and drew nothing under our content policy. Browsers allow about 16 GPU contexts, so they go to the terminals in view; any others are drawn without.
- **Finding the pane:** the shim reports the pane it runs in. A pane belongs to the last session that reported from it and has not ended.
- **Size:** the terminal takes the size of its place on the page. In tmux this happens only if nobody else has that window open and it has one pane. Otherwise it keeps its size and is scaled down.
- **Scrolling back:** herdr keeps the earlier lines and scrolls them itself, so the page keeps none. tmux hands them over when the page connects, and the page scrolls them.
- **No multiplexer, or the session has ended:** the latest exchange is shown instead, and why there is no terminal.
- **Replying counts as reviewing:** a prompt I send from this terminal, or an answer to a request, marks the session reviewed as of the moment I sent it.

**Typing is locked while a request is open,** because a key could accept it. The daemon enforces this, not the page. Locking at the request is too late, because a key from just before it can still accept the prompt. So keys are held for 150 ms when a tool call begins, and dropped if it asks (measured in `docs/claude-code.md`). Not covered: a request that takes longer than that to come, and the network prompt of a sandboxed command, which no hook reports. I can unlock the terminal for that one request, to answer it there.

**Rules for approvals:**
- The harness's permission rules stay in force. Switchboard only relays my decision.
- Show the exact command, working directory, stated intent and matched rules.
- A decision applies to one tool call ID. No bulk approval, no "always allow".
- On timeout, daemon crash or disconnect, fall back to the harness's own prompt. Never default to allow.
- Critical actions need a second confirmation.

**Answers.** An open request appears above the terminal:

| The agent wants | What I can do |
|---|---|
| Approval for an action | Allow, or deny with an optional reason that the agent sees |
| Answers to its questions | Pick one or several options, or write my own answer. Several questions are sent together |
| Approval of a plan | Read the whole plan, then approve it, or send it back with what to change |
| A form from an MCP server, or anything from Codex | Answer in the terminal. The request says so and unlocks it |

- An answer is the return value of the waiting hook, tied to that one request. It is never typed into the terminal.
- The terminal prompt stays usable, and the first answer wins. If I answered there, the controls disappear.
- If several requests are open, for example from subagents, show them one at a time, critical ones first, then the oldest, each with who asked.
- Codex hides its own prompt while a hook waits, and so does Claude Code for forms. Waiting would block the terminal, so these hooks return at once (`docs/claude-code.md`, `docs/codex.md`).

### Chaos mode

Replaces the map with every terminal at once, laid out like a terminal multiplexer. For when I want to work with many agents side by side.

- **Switching:** click the Switchboard logo at the top of the sidebar. It turns into a Lorenz attractor with the logo's colors inverted, and clicking that brings back the map and the normal logo. Hovering over either one shows the other, as a preview of what a click does. It stays in the same place, also when the sidebar is collapsed, and has a tooltip and works from the keyboard.
- **Tabs:** one per project, and one for Unsorted. Each shows its most urgent status and how many sessions wait for me. Only the open tab's terminals are connected.
- **Panes:** in a tab, one pane per session that is on the map, tiled, with a group's sessions next to each other. Each has the name, the status and the session's terminal, or its latest exchange if it has none. One pane can fill the tab and go back.
- **Look:** dense, monospaced and made for the keyboard: keys to change tab and pane, and to enlarge one. All other keys go to the terminal.
- **Same rules:** requests, the lock and replying work exactly as in the session panel. Keys go only to the pane that has focus, never to several.
- **Attention:** the map stays the default, and the mode is remembered until I switch back. Focus and **Mute all** still hold sessions back. Changing tabs counts as switching projects. Seeing a pane does not count as reviewing it, but replying does.

*Done when:* tests cover timeout, double answer, stale approval, daemon crash and typing as a permission prompt opens, and none of them results in an allow. Every kind of request in the table can be answered from the page, or clearly points to the terminal. In Chaos mode, I can reach and answer every session on the map without leaving it.

## M5: multiple machines

See and answer the agents on all my machines from one page, and see when an agent on one machine starts an agent on another.

    laptop: sb daemon (hub) + web UI  --SSH-->  workstation: sb daemon + herdr/tmux
                                      --SSH-->  VPS:         sb daemon + herdr/tmux

**What herdr gives us** (checked with 0.9.5). It connects machines over SSH and keeps a server on each.

| Need | From herdr? |
|---|---|
| Which machines I have, and how to reach them | Yes: `herdr machine list --json` |
| Starting an agent on another machine | Yes: `herdr --machine <name> agent start` |
| Prompts, tool calls, approvals and changes | No. Only hooks report these, so each machine needs `sb` |
| A live terminal from another machine | Only in its own window. `--machine` does not pass terminal streams to other programs |

So herdr says where the machines are, and Switchboard has its own link to each. With only tmux, I add a machine by its SSH name.

**The link:**
- The hub, where I open the page, starts `ssh <machine> sb link` and talks to that machine's daemon through it. Nothing listens on a port, and my SSH config and keys are used as they are. Switchboard never asks for or stores a password.
- I choose which machines to connect. Switchboard never installs itself on one. If `sb` is missing or too old there, or its daemon is not running, it says what to do.
- **Events:** every daemon already keeps its own. The hub asks for those after the last one it has, so nothing is lost while the link is down, and there is no separate queue. It saves each batch together with how far it came, and no event can be saved twice.
- **Terminals, and files for the Changes tab,** are fetched over the link only when I look at them.
- **Answers and keys** go to the daemon where the agent runs. It applies the same checks as today, including the typing lock, so a slow network cannot approve anything.
- **Link down:** its sessions stay, faded, with their last state, and cannot be answered. The agents keep running and use their own prompts.
- **Disconnected or removed by me:** its sessions leave the map and the queue. Their copies are kept, so connecting again continues where it stopped.
- **Trust goes one way:** a machine can only report its own sessions, and receive my answers, my rules and what I do to those sessions. It cannot see or control other machines. So only the hub shows the sessions of all machines.
- **Ids:** on the hub, the sessions, calls and folders of a machine get a prefix, such as `m1.`. So a machine cannot change another's sessions, even if it lies about an id.
- **Risk rules:** the hub's apply everywhere. My changes from its Rules page are sent to each connected machine and replace the ones made on that machine's own page. A `rules.toml` there still applies underneath. Without the link, a machine keeps the last rules it got. Scoring happens there, where the files are.
- **Reviews** count on both sides, wherever I make them, also after the link was down. Dismissing a request is not passed on in either direction. From the hub, that would unlock the agent's terminal while its prompt may still be open.
- **Archive and Trash:** saving a session to the Archive or removing it from there, deleting it and restoring it count on both sides too, also after the link was down. If the two sides differ, my latest action wins. Only what I do is passed on, not the automatic cleanup, which each machine does itself.
- **No machine is the leader.** What an agent did comes only from the machine it runs on. If the hub's state won instead, a session I deleted on its own machine while the link was down would come back.
- **Not passed on:** pinned or hidden sessions, and where things are on the map.
- Projects and names are kept on the hub. A folder is then a machine and a path, so one project can span machines. The same repository on a second machine is another folder: its first session goes to Unsorted, and I drag it into the project once.
- Chosen over two other ways: reading the other machine's database file over SSH (simple, but it polls, and could not carry answers later), and sending its hooks straight to the hub (events are lost while the link is down).

**On the map:**
- Each card shows its machine, once there is more than one.
- **An agent started by another agent** has its own card, joined by a line to the one that started it, also across machines. It joins that agent's project if its own folder has none.
- The line is drawn only when it is certain. The first agent's `herdr agent start` names a machine and a pane, and the new session reports that same pane. If a script hid the command, or the agent was started another way, such as `ssh <machine> claude`, the card appears without a line.

**Machines panel.** A button at the top right of the map, which opens a panel the way the queue's does at the top left, and stays in place. It shows how many machines are connected, and if one has a problem. The panel lists each machine, this one included:
- its name, and whether it is connected, reconnecting, offline (since when), waiting for an SSH login, or missing `sb`
- its multiplexers, such as herdr or tmux, and how many agents run there
- expanded: its running sessions, each with its harness, status and project. Clicking one opens it
- **Hide from map:** takes the machine's sessions off the map, out of the queue and out of Chaos mode until I show it again. It stays in the panel, faded. Its critical approvals still reach the queue
- **Quick connect:** the machines I connected before, the latest first. One click connects one again, and the x takes it off the list

**How answers stay safe over a slow or broken link:**
- An answer is sent once, and never again by itself. If the link breaks before the reply, the page says so, and the request stays open if the answer did not arrive.
- The other machine refuses an answer that arrives more than 10 s after I gave it, judged by its own clock, as its prompt may have changed since.
- At most 32 messages of a terminal are on their way at once, so one that prints a lot cannot hold up answers and events.

**Order.** All five steps are built:
1. Linux with real agents. File times there were up to 1.9 ms behind the clock, and the first change by a shell command came at least 9 ms after its hook, so none was missed (`docs/claude-code.md`)
2. The link, and sessions from all machines on one map and in one queue
3. The Machines panel, disconnecting, and passing on what I archive, delete and restore
4. Answers and terminals over the link
5. Lines between agents

Sessions on another machine are saved to the Archive only by hand, not automatically.

*Done when:* agents on a Mac and a Linux machine appear on one map and in one queue, and I can answer both and type to both. Dropping the network loses no events and approves nothing. An agent that starts another through herdr on the other machine is joined to it by a line.

## M6: desktop app

Tauri shell around the same UI, for tray status and native notifications. Tauri over Electron: the backend is already Rust and the download is smaller. Trade-off: it uses each OS's own webview, so test the UI on each.

- **Menu bar item:** the number of sessions in focus that need me, or of all sessions when there is no focus. Opening it lists them by project, and clicking one opens that session.
- **Sounds for notifications:** off by default. Settings has two separate switches:
  - *Critical approvals:* play at once from any session, whatever is in focus.
  - *Sessions in focus:* play for their approvals, questions and failures, but wait for a break like other notifications. Without a focus, or while muted, this plays nothing.

  Nothing else makes a sound. Several at once make one sound, and the system's mute and Do Not Disturb are respected.

## First public release

- One command, `curl -fsSL <release URL>/install.sh | sh`, with no Rust needed. It picks the prebuilt binary, checks its SHA-256, puts `sb` in `~/.local/bin`, then runs `sb install`. Never needs `sudo`. Updating is the same command again.
- `sb service install` and `sb service uninstall` start the daemon at login and restart it after a crash: launchd on macOS, a systemd user unit on Linux. Like `sb install`, they show the file and ask first. `sb uninstall` also removes the service.
- macOS binaries are signed and notarized. CI builds and publishes them from a git tag.
- macOS and Linux first. Open source (MIT or Apache-2.0, as you choose). No account, no telemetry, everything local.
- Useful within 2 minutes. `sb install` shows the exact change to each agent's settings and asks first, and `sb uninstall` restores them exactly.
- From this release on, version the event schema and the local API. Document the adapter interface and ship recorded payloads, so contributors can add a harness without having it installed.

*Done when:* on a clean machine, one command gives a running daemon that survives a reboot, and uninstalling leaves nothing behind except `~/.switchboard`.

## Later

### Orchestration (far future)

I tell one agent what I want. It manages projects and other agents through Switchboard, and I watch it happen on the map.

- **MCP server and API:** let any harness see what I see and act on it, such as making and arranging projects, starting agents, and giving them work. This is `sb mcp`, on top of the daemon API.
- **Context handoff:** save what one agent learned and give it to another, across harnesses and machines (see below).
- **Chat:** perhaps a button at the bottom right of the map, like those of the queue and the machines, that opens a panel where I talk to the orchestrator.
- **Personal assistants,** such as Muse or Instinct, could connect the same way.

Switchboard stays the place where this is shown and controlled. The agent that does the thinking is always an outside one.

Starting points, to settle when this is planned:
- What an orchestrator does is recorded and shown as its doing, not mine. Today a prompt it sends would look like my own.
- It is off until I allow it, for each agent. Until then agents cannot send each other anything through Switchboard. The rules for approvals still hold, so it cannot approve anything for me.
- Starting an agent can go through herdr, which already does it on any connected machine. Open: how to do it without herdr, and how an assistant in the cloud connects when nothing listens on a public port.

Build nothing for it yet. Until then, keep the daemon API free of anything that only one client or harness could use.

**Context handoff.** A short, editable Markdown note, not a copy of the transcript, which is long, specific to its harness and full of dead ends:

- **From the event log:** the goal and constraints I gave, files and functions changed, key files read, and the repo, branch and commit
- **From the source agent, or me, and marked as such:** decisions, approaches that failed, and open items. The agent submits them through `sb mcp`. A compaction summary or an Archive entry can also seed them

| Target | How it gets there |
|---|---|
| New session | the `SessionStart` hook adds it |
| Running session | a hook adds it to my next prompt, or the agent fetches it through `sb mcp` |
| Idle session | typed into its terminal (herdr, tmux) |
| Anything else | I copy it |

- I can preview and edit a handoff. An agent can fetch only those addressed to it.
- It is untrusted, because its author may have read a malicious page. It is delivered as quoted reference material and never changes permissions.
- Secrets are redacted, and there is a warning if the target is on another commit.
- At most 2,000 tokens, and 10,000 characters for Claude Code, which cuts off hook text there. Anything longer is a file that the agent can read.

### Tests and formal verification

Show evidence beside each changed function.
- One `check_result` event for everything (tests, Clippy, Miri, Kani, Verus): tool, command, status, scope, code version (content hash) and who ran it.
- Mark a result stale as soon as the code it covered changes.
- Keep three things distinct: the agent *claimed* it passed, Switchboard *observed* the run, Switchboard *re-ran* it.
- For proofs, show the property in plain language, its assumptions and any bounds, not just a green tick. A proof is only as good as its specification.
- Flag changes to the test, specification or assumption made in the same session as the code it checks.
- Start with observed test runs, then Kani.

### Others

- A live diagram of the system, drawn by an LLM, before and after a session's changes. It adds to the diff and does not replace it, and is labeled as a model's reading of the code.
- My own multiplexer, Agent Trace export, conflict warnings when two agents touch the same function, stated-versus-actual drift detection, more languages, a reusable handoff library.

## References

- Claude Code hooks: https://code.claude.com/docs/en/hooks
- Codex hooks: https://learn.chatgpt.com/docs/hooks
- herdr socket API: https://herdr.dev/docs/socket-api/
- herdr machines: https://herdr.dev/docs/connecting-machines/
- sem / sem-core: https://github.com/ataraxy-labs/sem
- Agent Trace: https://github.com/cursor/agent-trace
