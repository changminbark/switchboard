# Claude Code hooks: findings

What Switchboard can rely on, tested against **Claude Code 2.1.358** on macOS (2026-12-29 for M0, 2027-01-01 for M4) and Linux (2027-01-01, [below](#linux)).

**Verdict: remote approval is viable.** No timeout, crash or disagreement we tested resulted in an allow, so Switchboard can answer requests.

Payloads: `tests/fixtures/claude-code/2.1.358/`, one file per scenario, each line `{"ms": <since first event>, "payload": <hook stdin>}`. Paths and usernames are replaced.

## Answers

### 1. Can I still answer in the terminal while a `PermissionRequest` hook waits? Who wins?

Yes. The prompt appears within 0.2 s and stays usable. The first answer wins.

| First answer | Result | What happens to the waiting hook |
|---|---|---|
| Hook: allow or deny | Applied, terminal prompt closes | - |
| Terminal: yes | Command runs | **Keeps running.** Its later "deny" is ignored |
| Terminal: no, or Esc | Command does not run | Killed, and an `Interrupt` event fires |

After a terminal "yes" nothing tells the hook it is too late. The daemon must mark the approval stale when it sees `PostToolUse` or `PostToolUseFailure` for that call, or `PostToolBatch`, `Interrupt`, `Stop` or `SessionEnd`. A command still running after a terminal "yes" looks the same as an unanswered prompt until it ends.

### 2. What happens on hook timeout?

The hook is killed and the terminal prompt stays open. Nothing runs. A hook that exits 1, or exits 0 with no output, behaves the same way. The default timeout is 600 s (docs).

Never set `onFailure: "block"` on Switchboard's hooks: it turns a daemon failure into a denial (docs).

### 3. Does `PreToolUse` returning `ask` still prompt in auto and bypass modes?

Yes, in all five modes tested: manual, `acceptEdits`, `auto`, `dontAsk`, `bypassPermissions`. The prompt shows our reason text. Without the hook, auto and bypass ran the same command unprompted. One run per mode.

The docs list exceptions in auto mode: the classifier can deny some calls before a prompt appears.

### 4. Which fields link a tool call to its subagent and turn?

| Link | Field |
|---|---|
| Turn | `prompt_id`, on every event after the first prompt. Subagent events carry the parent's `prompt_id` |
| Subagent | `agent_id` and `agent_type`, present only inside a subagent |
| Tool call | `tool_use_id` on `PreToolUse` and `PostToolUse` |
| Subagent -> the `Agent` call that started it | Not on `SubagentStart`. Use `tool_response.agentId` on the `Agent` call's `PostToolUse` |

A background `Agent` call returns that `agentId` at launch. A foreground one returns it only when the subagent finishes, so show the parent link as pending until then.

**`PermissionRequest` has no `tool_use_id`**, but the spec ties each decision to one call. Match it to the latest unfinished `PreToolUse` with the same `session_id`, `agent_id`, `tool_name` and `tool_input`. This was unambiguous in both hard cases:
- identical commands in one response: calls that need approval ran one at a time
- identical commands from two concurrent subagents: `agent_id` differs

If there is not exactly one match, do not offer remote approval. Send the user to the terminal.

### 5. Is assistant text before a tool call available from hooks?

Yes, from `MessageDisplay` (`delta`). It is not in the transcript yet when `PreToolUse` fires (6 of 6 runs).

- **Order varies.** Headless: text came first. Interactive: anywhere from just before `PreToolUse` to 1.8 s after it. An approval card must be able to fill in the intent late.
- **No direct link.** It carries `prompt_id` but no `tool_use_id`. The transcript later gives the exact link: text and call share one `message.id`. Show the live match first, then correct it from the transcript.
- **It blocks rendering.** The terminal waits for this hook before showing text (docs), so the shim must return at once.

### 6. Does the agent use context added by hooks?

Yes. The added notes said output files must end in `_v7.txt`; the prompt only said to create a report file.

| | `SessionStart` | `UserPromptSubmit` | No context |
|---|---|---|---|
| Haiku 5.5 | 5/5 | 5/5 | 0/2 |
| Opus 5.6 | 4/4 | 4/4 | 0/1 |

This was one short, relevant fact in a new session. It does not show that long handoffs are followed in full. Added context over 10,000 characters is moved to a file with a 2,000-character preview (docs).

### 7. How can `sb mcp` tell which session is calling?

Use `_meta["claudecode/toolUseId"]` on each `tools/call`. It equals the `tool_use_id` in that call's `PreToolUse`, which carries the current `session_id`.

Do not rely on `CLAUDE_CODE_SESSION_ID`. It is set when the server starts and is wrong after `/clear`, which starts a new session but keeps the same server process.

The `_meta` key is not in the docs we read, so it could change. If it is missing, refuse to serve handoffs rather than guess.

### 8. Does `PostCompact` fire for manual and automatic compaction? Does the summary match?

Yes to both; `trigger` is `manual` or `auto`. The text inside `compact_summary` is identical to the transcript's, apart from wrappers: the hook has `<summary>` tags, the transcript adds an introduction and a closing note.

That closing note says recent messages are kept verbatim after the summary, and the summary was written without seeing them. The "Reconstructed state" view should say so.

## Answering from Switchboard (M4)

The `PermissionRequest` hook waits, and prints `hookSpecificOutput.decision`:

| Request | What to return | Result |
|---|---|---|
| Bash, edits, MCP tools | `allow`, or `deny` with `message` | The agent reads the message where the tool's output would be, so it must say that it comes from the user. Without that, Haiku took it for broken output |
| `AskUserQuestion` | `allow` with `updatedInput`: the input plus `answers`, from question to answer | Own words work. Several choices are joined with `, `. `deny` with a message works too |
| `ExitPlanMode` | `allow` with `updatedInput`: the input unchanged | The mode becomes `default`, so edits still ask. `deny` with a message sends the plan back |
| A form from an MCP server (`Elicitation`) | Nothing, at once | The terminal hides the form while the hook waits, so forms are answered there |

**Typing while a prompt opens.** The prompt is on screen 149 to 222 ms after its hook starts (8 runs), but it takes keys much sooner: an Enter from just before the hook accepted it within about 10 ms. So locking when `PermissionRequest` arrives is too late. `PreToolUse` comes 8 to 24 ms earlier (153 requests), and Claude Code waits for it. Switchboard therefore holds keys for 150 ms from `PreToolUse`, and drops them if a request follows. With Enter pressed again and again:

| Enter every | Locked at the request | Keys also held from `PreToolUse` |
|---|---|---|
| 33 ms, as fast as a held key repeats | 5 of 14 prompts accepted | 0 of 26 |
| 27 ms | not tried | 0 of 24 |

An earlier run of the first case had 0 of 23, so this depends on timing. An Enter less than 25 ms after another is dropped as well: at 10 ms, before both changes, 3 of 10 were accepted.

What remains: a request that comes more than 150 ms after `PreToolUse`, for example because another of your `PreToolUse` hooks is slow, is only locked when it arrives.

Claude Code also holds its prompt back while there is unsent text in its input box.

**A gap:** the docs say that no `PermissionRequest` fires when a sandboxed command asks for network access. Typing is not paused for that prompt.

**The pane:** hooks inherit `TMUX`, `TMUX_PANE`, `HERDR_PANE_ID` and `HERDR_SOCKET_PATH`, which is how a session's terminal is found.

## Linux

Tried on Ubuntu 24.04 (kernel 6.17, ext4) with Claude Code 2.1.358, Haiku 5.5, tmux 3.4 and herdr 0.9.5. Approving, denying, answering a question, the typing lock, typing and the terminal on the page work as on macOS, in both tmux and herdr.

**File times.** To find what a shell command changed, Switchboard compares file times with the moment its `PreToolUse` hook arrived. Linux can stamp a file slightly before the real time, so a change made at once could look older than the call. Measured over 192 calls of real agents:

| | Time |
|---|---|
| File time behind the clock | at most 1.9 ms |
| First change after the hook, by a shell command | at least 9.2 ms |
| First change after the hook, by `Edit` or `Write` | at least 3.7 ms. These do not depend on file times |

Every change was recorded. Only a kernel with a 100 Hz clock, where file times can be 10 ms behind, could come close.

## Also useful

- **Questions:** `AskUserQuestion` fires `PreToolUse` and `PermissionRequest` with the full question and options; `PostToolUse` has the answer. Classify it as a question, not an approval.
- **Denied calls** have no `PostToolUse`. The denial text is in `PostToolBatch`.
- **`Notification`** (`permission_prompt`) fires about 6 s after the prompt. Use `PermissionRequest` instead.
- **Extra `SubagentStop` events** with an empty `agent_type` come from Claude Code's internal agents (docs). Ignore them.
- **Context used:** `context_window` held only the window size in our captures, not the amount used.

## Not tested

- Any other Claude Code version, and Linux distributions other than Ubuntu.
- The network prompt described above. It is from the docs.
- Forms were tried with one simple form only.

## Re-running

The probe scripts are in `tools/hook-probe/`. Use them to check a new Claude Code version and record fresh payloads. They are rough: they start real sessions, which use your account, and one test bypasses permissions behind a command allowlist. That test also accepts the bypass warning, which makes Claude Code save
`skipDangerousModePermissionPrompt: true` in `~/.claude/settings.json`. Remove that line afterwards.

    python3 -m venv /tmp/probe && /tmp/probe/bin/pip install pyte
    export PROBE_ROOT=$(mktemp -d)
    cd tools/hook-probe
    /tmp/probe/bin/python approvals.py q1_hook_allows      # case names are listed in each script
    /tmp/probe/bin/python context.py compact:manual SessionStart:haiku:1
    /tmp/probe/bin/python answers.py                   # answers, and when the prompt appears
