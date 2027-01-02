# The database

Everything Switchboard keeps is in one SQLite file, `~/.switchboard/switchboard.db`, readable only by you. This describes version 16. The schema itself is in `src/store.rs`.

There are two kinds of data: **what the agents did**, which is only ever added, and **what you decided** (names, groups, reviews, settings), which can change.

```mermaid
erDiagram
    raw ||--o{ events : "is the source of"
    sessions |o--o{ events : "arranges"
    events ||--o{ blob_refs : "needs"
    blobs ||--o{ blob_refs : "is needed by"
    projects |o--o{ session_groups : "contains"
    session_groups |o--o{ sessions : "contains"
    projects |o--o{ sessions : "contains"
    projects ||--o{ folders : "owns"
    trash |o--o{ sessions : "holds"
    sessions |o--o| archive : "is saved as"
```

Times are Unix milliseconds. Yes/no values are 1 or 0. A session's id is the one its agent gave it, with a prefix if it is on [another machine](#several-machines).

## What the agents did

| Table | One row is | Worth knowing |
|---|---|---|
| `raw` | One message from an agent's hook, as JSON | Known secret formats are removed first. This is most of the file's size |
| `events` | One thing that happened, such as a prompt, a command or a finished turn | The canvas, queue and timeline come from here. A trigger blocks changes to a row |
| `texts` | One message the agent wrote | Arrives in pieces, which are joined as they come in |
| `stated` | The reason the agent gave for one tool call | Copied from the agent's own transcript |
| `rechecked` | The new risk of a waiting request, after you changed the rules | Kept apart because events never change |
| `blobs` | One version of a file that an agent changed | Stored once per content, under its SHA-256. Known secret formats are removed first |
| `blob_refs` | One event that needs a version | Deleted after 30 days. A version that nothing needs is deleted too |

A `code_changed` or `artifact_saved` event lists the files that one call changed, each with the hash of its contents before and after. The list stays when the versions are gone.

The main columns of `events`:

| Column | Meaning |
|---|---|
| `kind` | What happened: `prompt`, `tool_start`, `approval_requested`, `turn_end`… |
| `actor`, `category` | Who did it (`user`, `agent`, `subagent`, `system`) and what sort of action it was (`read`, `edit`, `execute`…) |
| `summary`, `detail` | One line to show, and the rest as JSON, such as the command or file |
| `risk_level`, `risk_rules` | How risky it is, and which rules said so |
| `session_id`, `agent_id`, `turn_id`, `tool_call_id` | Where it belongs. `agent_id` is empty for the main agent |
| `cwd`, `project` | The folder it ran in, and that folder's repository |
| `raw_ref` | The `raw` row it came from |
| `host_id`, `origin` | The machine it happened on, and its id there if it was copied from another one |
| `ref_id` | The earlier event it answers. A request that nothing refers to is still waiting. A Codex call can have both a `tool_end` and a `tool_error`: the error was found later, and is the one that counts |

## What you decided

| Table | One row is | Worth knowing |
|---|---|---|
| `sessions` | One session's place and your changes to it: project or group, name, color, note, whether it is pinned, hidden or in the Trash | `hidden_at` is when it was hidden, and `shown_until` is how long it stays on the canvas: the largest possible number if it is pinned. Without a project or group it is unsorted, and `x` and `y` are its place on the canvas. `folder` is the repository it was started in. `pane` is its tmux or herdr pane, as JSON, and `pane_there` the same on another machine. `parent` is the session of the agent that started it. `reviewed` is when you last answered or prompted it from the page. `context_used` and `context_window` are in tokens. `last_looked` is no longer used |
| `projects` | A project: name, description, color, place on the canvas | `kept` marks one that stays while it is empty. `path` is no longer used |
| `folders` | A folder, and the project that new sessions in it join | One project per folder. A folder without a row has none |
| `session_groups` | A group inside a project | |
| `cleared` | An event you reviewed or dismissed | Your last review of a session is the newest row here for one of its `turn_end` events, or its `reviewed` if that is later. With [several machines](#several-machines), a review is added on both, a dismissed request only where you dismissed it |
| `opens` | A time you opened a session, and when you next acted in it | Used by "Is it helping?" |
| `archive` | A saved conversation or note | A separate copy, so it survives erasing the session. `body` is a JSON list of messages |
| `trash` | One deletion | `key` says what was deleted, such as `group:2`. `auto` marks sessions moved for being inactive |
| `settings` | One setting | Includes your rulesets, as JSON under `rules`. `last_event` is the highest event id when something was last erased, so that no id is used twice |

## Several machines

| Table | One row is | Worth knowing |
|---|---|---|
| `machines` | A machine you added, now or earlier (`connect` is 0 after you disconnect or remove it, and `paused` is 1 if the panel offers to connect it again) | `copied` is how far its `feed` was copied, `seen` is when it was last heard from. A machine whose database was deleted or put back from a backup gets a new row, so that nothing is skipped |
| `feed` | One row that another machine copies from here | `seq` only ever grows. Triggers add a row for each new event, text, stated reason, context size, pane, changed risk, review, `choices` or `spawns`, and replace it when that changes |
| `choices` | Your latest decision to delete or restore a session (`what` is `trash`), or to save it or take it out (`archive`) | The later `ts` wins between two machines. The automatic cleanup adds none |
| `spawns` | An agent that another one started with `herdr agent start` | `label` and `target` are the machine's name in herdr and its SSH name, both empty for the same machine. `child` is the session that was found for it |

What is copied from machine 1 gets the prefix `m1.`: its sessions and tool calls (`m1.4f3c…`), its folders (`m1./home/me/shop`) and `origin` (`m1.4711`). `origin` is unique, so an event cannot be copied twice. Each batch is saved in one transaction with `copied`, so after a lost connection the next one goes on from there.

Raw payloads stay on their machine: `raw_ref` of a copied event leads to one empty row per machine. Versions of text files are copied when you first look at them. `machines.hidden`, and `settings.hide_here` for this machine, keep sessions off the map. `settings.feed` is a random id that tells one database from another.

## How data leaves

After 30 days in the Trash, a session's rows are deleted from every table except `archive`. What another machine copied stays there until it is deleted there too. SQLite overwrites deleted data with zeros (`secure_delete`), and its write-ahead log (`switchboard.db-wal`) is emptied every hour, so no old copy stays there. Backups and disk snapshots are outside Switchboard's control.

## Looking inside

Open it read-only, so that nothing can be changed by accident:

    sqlite3 -readonly ~/.switchboard/switchboard.db "SELECT kind, COUNT(*) FROM events GROUP BY kind"

## Changing the schema

Add a migration at the end of `MIGRATIONS` in `src/store.rs`, and never edit one that has shipped. Each raises the version by one and runs when the daemon starts. An older `sb` refuses to open a newer database. Update this page too.
