# Switchboard

Tells you which of your coding agents needs you, and gets you back up to speed when you switch to it.

It records what Claude Code and Codex report through their hooks and shows it in a local web page. There you can answer Claude Code's requests with a click, and type to any agent that runs in [tmux](https://github.com/tmux/tmux) or [herdr](https://herdr.dev).

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/map-dark.png">
  <img src="docs/images/map.png" alt="The map: four projects and an unsorted session, with a card per session, and the most urgent request in a bar above them">
</picture>

## Quickstart

You need macOS or Linux, [Claude Code](https://code.claude.com) or the [Codex CLI](https://github.com/openai/codex), and [Rust](https://rustup.rs) 1.89 or newer.

    make install    # builds sb, shows the exact change to your agents' settings, then asks
    make start      # runs the daemon in the background
    sb open         # opens the page in your browser

Start a new session and it appears on the map. Sessions that were already open do not. To also get its terminal on the page, start it inside tmux or herdr. Switchboard never starts one itself.

**Codex asks first:** the next time you start it, it says that hooks need review. Choose to trust them, or they do not run. If you install Codex later, run `sb install` again.

| Command | What it does |
|---|---|
| `sb open` | Opens the page. For a browser that is not your default, `sb open --print` shows the address. Do not share it: it contains the token that protects your data, and lets whoever has it type to your agents |
| `make status` | Says whether the daemon is running |
| `make stop` | Stops the daemon |
| `make install restart` | Updates after you pull a new version. It shows any change to your agents' hooks and asks first |
| `make uninstall` | Restores your agents' settings and removes `sb`. Your data stays in `~/.switchboard` |

The daemon does not start by itself after a reboot yet, so run `make start` again.

<details><summary>Without make</summary>

    cargo install --path . --locked
    sb install
    sb daemon       # stays in the foreground; Ctrl-C stops it

`sb uninstall` restores your settings.
</details>

**Your settings are backed up.** `sb install` saves a copy in `~/.switchboard` (`claude-settings.before-install.json` and `codex-hooks.before-install.json`), and `sb uninstall` puts it back. If you edited the settings in between, uninstall removes only Switchboard's hooks and keeps the copy.

## What you see

- **Map:** a frame per project, optional groups inside it, a card per session, and its subagents wired underneath. Colour, icon and label show who is working and who is stuck. A small logo shows which agent it is, or its name if there is no logo for it.
- **Next up:** the one thing to deal with now, above the map. Critical approvals come first, then the current project (the last one you opened), then the rest by waiting time.
- **Queue:** the box at the top left of the map counts everything waiting for you. Press it to see it all in a panel beside the map, in place of **Next up**.
- **Session panel:** click a card to see what it needs and what changed since you last reviewed it, meaning since you last pressed **Mark reviewed**. Just looking does not count. Answering or prompting the agent from here does.
  - **Now:** buttons that answer what it asks, and below them the agent's own terminal. See [Answering](#answering).
  - **Pin, Default, Hide,** at the top: whether it stays on the canvas. *Default* shows it until it is closed or inactive for a day. *Pin* keeps it there, marked with a pin, and out of the Trash. *Hide* takes it off until something new happens in it. **Show all**, beside the zoom buttons, lists everything.
  - **Timeline:** every prompt, stated reason and action, down to the raw payload. Show it as a list, or as a line along time where subagents branch off and orange marks time spent waiting for you. The list marks where the context was compacted, and one button expands or collapses all of it.
  - **Changes:** the functions and types that changed, and for each, the line-by-line difference, the calls that changed it and what you had asked for. Click a call to see it in the timeline, and go back the same way. Show them as a list of files, or as the project's folders with a bar for the size of each change. Files the agent saved outside the project, such as plots, can be previewed or downloaded. Rust changes worth a second look are flagged: a public signature, new `unsafe` or `unwrap`, a removed test, a new dependency. Other languages show lines only.
  - **State:** what the agent is probably working from, including compaction summaries and instructions they may have dropped.
- **Chaos mode:** click the Switchboard logo to replace the map with every terminal at once, in a tab per project. Click it again to go back.
- **Project and group panels:** click a name to rename it, describe it (the description shows on hover), or see every folder its sessions were started in.
- **Colors:** press the drop in a project's, group's or session's panel and pick a color to tint it on the map and in the sidebar. The drop shows the current color. Red, orange and yellow are not offered, because they mark what needs you.
- **Sidebar:** the same projects, groups and sessions as a list. The arrows fold each level.
- **Archive:** saved sessions and your own notes, searchable. Copy one as Markdown to give another agent the context, open its session (or restore it to the canvas if you deleted it), or copy the command that resumes it if the agent still has the session. A session that is hidden or closed shows on the canvas while it is open.
- **Trash:** what you deleted, and sessions without activity for 14 days, unless they are pinned. Restore them within 30 days; after that, everything recorded about them is erased. To keep a conversation, save it to the Archive.
- **Is it helping?** How often you switch projects, and how long you take to act.
- **Rules:** what gets flagged as critical or high. Change a rule's level, turn it off, or add your own for a command (`docker system prune`) or files (`*.sql`, `migrations/`). Try a command to see what it would trigger, without running it. Keep several rulesets, for example a strict one and a bare one, and switch between them. Built-in rules can be deleted from a ruleset and reloaded later.
- **Settings:** light or dark theme, whether messages are formatted (Markdown) or shown as written, notifications, breaks, whether focus fades or hides everything else, whether to ask before deleting, and saving every session automatically (off by default).

Hover over anything unfamiliar for an explanation.

| A session: what it needs, and what changed | Its timeline, with subagents branching off |
|---|---|
| ![The queue on the left. On the right, the panel of a session: a question with its options as buttons, and the agent's terminal below](docs/images/session.png) | ![A session's timeline drawn as a line](docs/images/timeline.png) |

![The Changes tab as the project's folders: a file is open at a function whose public signature changed, with its difference, and the calls and the prompt behind it](docs/images/changes.png)

![Chaos mode: a tab per project, and a terminal per session. One of them has a question, with its options as buttons](docs/images/chaos.png)

## Answering

| Claude Code wants | You can |
|---|---|
| to do something | **Allow** it this one time, or **Deny** it and say why. Critical actions ask you twice |
| answers to questions | pick options, or write your own |
| a plan approved | read it, then approve it or say what to change |
| an MCP server's form filled in | answer in the terminal |

The prompt in the terminal keeps working too, and the first answer wins. If anything goes wrong, such as the daemon stopping, that prompt simply stays open. Nothing is ever allowed by default. Codex requests can only be answered in the terminal, because Codex hides its own prompt while it waits for a hook.

**Typing pauses while a request is open,** so that a key meant for your prompt does not approve something. Use the buttons, or press **Answer here** to type in the terminal until that request is answered. Keys are also held for up to 150 ms when a tool call starts, in case it asks. Two gaps remain: Claude Code does not report when a sandboxed command asks for network access, so typing is not paused for that question. And if another `PreToolUse` hook of yours is slow, a key pressed just before the request can still answer it.

**Terminal size:** in tmux, the window takes the size of its place on the page, unless it is open somewhere else or has several panes. Then the text is scaled down instead. In herdr, the pane always takes the size on the page.

**Chaos mode keys:** press `Ctrl+B`, then `1`-`9`, `n` or `p` to change tab, the arrows or `o` to change pane, and `z` to enlarge one. Every other key goes to the terminal that has focus. Press `Ctrl+B` twice to send it to the agent.

## Arranging

A new session joins the project that its folder belongs to. If no project has that folder, the session goes to **Unsorted**, below your projects in the sidebar. Drag it into a project, and later sessions from that folder go there too. For example, once a session from `~/code/shop` is in "Shop", every new session you start in `~/code/shop` joins "Shop". A project can have several folders, but a folder has only one project. To get a new project for each new folder instead, turn on **Make projects for new folders** in Settings.

Press `+` beside **Projects** in the sidebar to make an empty project, which stays until you delete it. To group sessions, press **New group** in a project's panel (or `+` beside it in the sidebar) and tick the sessions. Or drag. In the sidebar you can drag at any time; on the map, press **Edit** first or hold `Option` (`Alt`).

| Drag | Onto | Result |
|---|---|---|
| a session | another session | the two become a group |
| a session | a group | it joins the group |
| a session or group | a project | it moves there |
| a session | Unsorted, or empty space on the map | it leaves its project |
| a group | empty space on the map | a new project |
| a project or unsorted session | anywhere on the map | it stays there, lined up with its neighbours |

**Tidy up**, beside the zoom buttons, puts projects and unsorted sessions back into neat rows. Every move can be undone. Click a project, group or session to rename it or to focus on it. Focus holds everything else back, except critical approvals. You can focus on several at once.

**Deleting:** hover over a project, group or session on the map and press the trash button, or use the one in its panel. It leaves the map but keeps running: deleting does not touch the agent's own session. It comes back by itself if you prompt it again, and critical approvals always show. The Trash and the Archive are separate, so a saved copy survives deleting.

Keys: `Enter` open, `n` next item, `q` queue, `m` machines, `d` dismiss or mark reviewed, `t` timeline, `Esc` back, `0` fit the map, `e` edit the map, `s` collapse the sidebar to its icons. Click empty space on the map to close the open panels. Drag or scroll to move, and hold `Cmd` or `Ctrl` while scrolling to zoom.

**Interruptions:** notifications for critical approvals start off. Turn them on in Settings; they need a Switchboard tab open. Everything else waits for a break: when you finish an item, or every 25 minutes.

**Mute all**, near the bottom of the sidebar, holds every session back, as if you focused on nothing. Only critical approvals still appear in the queue, and they notify you only if you turned that on in Settings. Press it again to unmute and return to what you were focused on. Focusing on something also unmutes.

## Several machines

See the agents of your other machines on this page too. Each machine needs its own Switchboard: install and start it there as in the [Quickstart](#quickstart). Then, here, use the name you give to `ssh`:

    sb machine add gpu-box       # connects, and says what to do if it cannot
    sb machine list              # how each connection is
    sb machine remove gpu-box    # disconnects. What was copied stays here, and your rules there

Or use the button at the top right of the map. Its panel shows each machine's connection and running agents, and **Quick connect** lists the machines you connected before.

![The map with agents of two machines, and a line from an agent to the one it started on the other machine. On the right, the panel of machines](docs/images/machines.png)

Its sessions join the map and the queue, and every card then shows its machine. You answer them and use their terminals as if they ran here. It goes through your own SSH settings and keys, so `ssh gpu-box` must work without asking for a password. Nothing listens on a port.

- **Only this page shows all machines.** The others show just their own sessions, and cannot see or control anything here.
- **If the connection drops,** its cards say "last known" and cannot be answered, and its agents carry on. It reconnects by itself and catches up on everything it missed. An answer that was on its way is not sent again, so look at the request once more.
- **Disconnect** takes its sessions off the map until you connect it again. **Hide** does too, but it stays connected, and its critical approvals still reach your queue.
- **On both machines,** whichever page you use: marking as reviewed, deleting, restoring, and adding to or removing from the Archive. The latest action wins. **Only on the page where you do it:** dismissing a request, pinning, hiding, names, and places on the map.
- **An agent that starts another** with `herdr agent start`, here or with `--machine`, is joined to it by a line. Started any other way, it has no line.
- **Risk rules:** your changes on this page's Rules apply on every connected machine, and replace the ones made on its own page.
- **The same repository on two machines** counts as two folders. Drag the first session from the new one into your project, and later ones follow.
- **Files and raw payloads** stay on that machine until you open them, so you need the connection to see them the first time. Sessions there are saved to the Archive only when you press the button.
- **After an update,** run `make install restart` on each machine.

## Good to know

- **If the daemon is stopped,** your agents carry on as normal, but what happens meanwhile is not recorded.
- **Risk flags are advice.** They see the command, not what a script does when it runs. Changing one on the Rules page applies at once, to running sessions and to requests waiting for you; what already happened keeps its level. For conditions the page does not offer, copy `rules/default.toml` to `~/.switchboard/rules.toml` and restart the daemon. Your changes from the page go on top of either file.
- **Answers in the terminal are inferred.** No hook reports them, so a command you approved there shows as waiting until it finishes. Use "Dismiss" if a request is no longer on screen.
- **Changes by shell commands** are found with `git`, so they need a git repository, and ignored files are left out. If you edit a file while a command runs, your edit counts as the command's. `SPEC.md` lists what is missed.
- **Changed files are kept for 30 days,** before and after each call, up to 5 MB each. Files that can hold credentials, such as `.env`, are listed without their contents.
- **The Archive** saves words and a list of actions, not tool output. It reads the agent's own transcript, so save a session before the agent deletes it. Removing an entry does not delete the session. Taking a session out with the button in its panel can be undone for 30 days, but **Remove from Archive** on the Archive page is final.
- **Your data** stays in `~/.switchboard`, readable only by you. Known secret formats are removed before saving, which cannot catch every secret. What you delete, and unpinned sessions without activity for 14 days, go to the Trash. After 30 days there, all that was recorded about them is erased and overwritten.
- **Codex support is new** and tested less than Claude Code: see `docs/codex.md`. A failed Codex command can take 5 seconds to show as failed, and Codex does not share its compaction summaries or say which instruction files it loaded.
- Works on macOS and Linux. On Linux it was tried with Claude Code on Ubuntu 24.04, but not with Codex. The desktop and IDE versions of Codex are untested.

## Development

Debug builds read the UI from `ui/` on each request, so you can edit it and reload.

    make test       # linter and all tests
    cargo test --release --test e2e overhead -- --ignored --nocapture    # hook overhead, limit 20 ms at p95

`src/terminal/` holds one module per multiplexer. The terminal on the page is [xterm.js](https://xtermjs.org) 6.0.0 (MIT license), kept in `ui/vendor/` and drawn with WebGL.

`src/link/` connects machines. `src/adapter/` holds one module per agent, tested by replaying the recordings in `tests/fixtures/`. `docs/claude-code.md` and `docs/codex.md` list what the hooks of Claude Code and Codex do and do not guarantee, and `docs/database.md` describes the database. `SPEC.md` has the design and the progress so far.

`make test` also runs on macOS and Linux for each pull request and each push to `main`.

## License

[MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), as you choose. Contributions are licensed the same way.
