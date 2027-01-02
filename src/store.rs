//! SQLite storage. `raw` and `events` are append-only; the other tables hold the user's own state
//! and facts copied from transcripts.
use crate::event::{Actor, Category, Draft, Event, Kind, Level, Risk};
use anyhow::{Result, bail};
use rusqlite::{Connection, OptionalExtension, Row, ToSql, params};
use std::path::Path;

/// Each entry upgrades the database by one version. Never edit one that has shipped; add another.
const MIGRATIONS: [&str; 17] = [V1, V2, V3, V4, V5, V6, V7, V8, V9, V10, V11, V12, V13, V14, V15, V16, V17];

const V1: &str = "
CREATE TABLE raw (
  id INTEGER PRIMARY KEY, ts INTEGER NOT NULL, harness TEXT NOT NULL, body TEXT NOT NULL
);
CREATE TABLE events (
  id INTEGER PRIMARY KEY, host_id TEXT NOT NULL, harness TEXT NOT NULL, session_id TEXT NOT NULL,
  agent_id TEXT, parent_agent_id TEXT, turn_id TEXT, tool_call_id TEXT,
  ts INTEGER NOT NULL, kind TEXT NOT NULL, actor TEXT NOT NULL, category TEXT NOT NULL, summary TEXT NOT NULL,
  risk_level TEXT NOT NULL, risk_rules TEXT NOT NULL, detail TEXT NOT NULL,
  cwd TEXT, project TEXT, raw_ref INTEGER NOT NULL REFERENCES raw(id), ref_id INTEGER REFERENCES events(id)
);
CREATE INDEX events_session ON events(session_id, ts, id);
CREATE INDEX events_kind ON events(kind, ts);
CREATE INDEX events_call ON events(tool_call_id) WHERE tool_call_id IS NOT NULL;
CREATE INDEX events_ref ON events(ref_id) WHERE ref_id IS NOT NULL;
CREATE TRIGGER events_no_update BEFORE UPDATE ON events BEGIN SELECT RAISE(ABORT, 'events are append-only'); END;
CREATE TABLE texts (
  session_id TEXT NOT NULL, message_id TEXT NOT NULL, agent_id TEXT, turn_id TEXT,
  ts INTEGER NOT NULL, body TEXT NOT NULL, raw_ref INTEGER NOT NULL, PRIMARY KEY (session_id, message_id)
);
CREATE TABLE stated (tool_call_id TEXT PRIMARY KEY, body TEXT NOT NULL);
CREATE TABLE sessions (
  session_id TEXT PRIMARY KEY, last_looked INTEGER, note TEXT, context_used INTEGER
);
CREATE TABLE cleared (event_id INTEGER PRIMARY KEY, ts INTEGER NOT NULL);
CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE opens (id INTEGER PRIMARY KEY, session_id TEXT NOT NULL, project TEXT, ts INTEGER NOT NULL, acted_ts INTEGER);
";

const V2: &str = "
CREATE TABLE projects (id INTEGER PRIMARY KEY, path TEXT NOT NULL UNIQUE, name TEXT);
INSERT INTO projects (path) SELECT project FROM events WHERE project IS NOT NULL GROUP BY project ORDER BY MIN(id);
CREATE TABLE archive (
  id INTEGER PRIMARY KEY, session_id TEXT UNIQUE, project TEXT, title TEXT NOT NULL, body TEXT NOT NULL,
  saved INTEGER NOT NULL, updated INTEGER NOT NULL, deleted INTEGER NOT NULL DEFAULT 0
);
";

/// Projects no longer need a folder, and sessions can be named and grouped.
const V3: &str = "
CREATE TABLE projects3 (id INTEGER PRIMARY KEY, path TEXT UNIQUE, name TEXT);
INSERT INTO projects3 SELECT id, path, name FROM projects;
DROP TABLE projects;
ALTER TABLE projects3 RENAME TO projects;
CREATE TABLE session_groups (id INTEGER PRIMARY KEY, project INTEGER NOT NULL REFERENCES projects(id), name TEXT);
ALTER TABLE sessions ADD COLUMN name TEXT;
ALTER TABLE sessions ADD COLUMN project INTEGER REFERENCES projects(id);
ALTER TABLE sessions ADD COLUMN group_id INTEGER REFERENCES session_groups(id);
UPDATE settings SET value = COALESCE((SELECT 'project:' || id FROM projects WHERE path = value), '') WHERE key = 'focus';
DELETE FROM settings WHERE key = 'current_project';
";

/// Where the user put a project on the map. Empty means it is arranged automatically.
const V4: &str = "ALTER TABLE projects ADD COLUMN x REAL; ALTER TABLE projects ADD COLUMN y REAL;";

/// Descriptions, the trash, and what the archive needs to put a session back or say how to resume it.
/// `shown_until` keeps a session on the map however old it is. `removed` is when an archive entry was taken out
/// but can still come back. The index makes erasing raw payloads fast, since each one is checked against `events`.
const V5: &str = "
ALTER TABLE projects ADD COLUMN description TEXT;
ALTER TABLE session_groups ADD COLUMN description TEXT;
CREATE TABLE trash (id INTEGER PRIMARY KEY, key TEXT NOT NULL, ts INTEGER NOT NULL);
ALTER TABLE sessions ADD COLUMN trash_id INTEGER REFERENCES trash(id);
ALTER TABLE sessions ADD COLUMN shown_until INTEGER;
ALTER TABLE archive ADD COLUMN harness TEXT;
ALTER TABLE archive ADD COLUMN cwd TEXT;
ALTER TABLE archive ADD COLUMN transcript TEXT;
ALTER TABLE archive ADD COLUMN removed INTEGER;
CREATE INDEX events_raw ON events(raw_ref);
UPDATE archive SET
  harness = (SELECT harness FROM events e WHERE e.session_id = archive.session_id LIMIT 1),
  cwd = (SELECT cwd FROM events e WHERE e.session_id = archive.session_id AND cwd IS NOT NULL ORDER BY ts, id LIMIT 1),
  transcript = (SELECT json_extract(r.body, '$.transcript_path') FROM events e JOIN raw r ON r.id = e.raw_ref
                WHERE e.session_id = archive.session_id ORDER BY e.ts DESC, e.id DESC LIMIT 1);
";

/// `kept` marks a project the user made, which stays even when it is empty. In the trash, it says to mark it again.
/// `rechecked` holds the risk of a waiting request after the rules changed, since events themselves never change.
const V6: &str = "
ALTER TABLE projects ADD COLUMN kept INTEGER NOT NULL DEFAULT 0;
ALTER TABLE trash ADD COLUMN kept INTEGER NOT NULL DEFAULT 0;
CREATE TABLE rechecked (event_id INTEGER PRIMARY KEY, risk TEXT NOT NULL);
";

/// One of `layout::COLORS`, or NULL.
const V7: &str = "
ALTER TABLE projects ADD COLUMN color TEXT;
ALTER TABLE session_groups ADD COLUMN color TEXT;
ALTER TABLE sessions ADD COLUMN color TEXT;
";

/// When the user took a session off the map. It stays off until something new happens in it.
const V8: &str = "ALTER TABLE sessions ADD COLUMN hidden_at INTEGER;";

/// `auto` marks what went to the trash by itself. `touched` is when the user last restored or unhid a session,
/// which counts as activity.
const V9: &str = "
ALTER TABLE trash ADD COLUMN auto INTEGER NOT NULL DEFAULT 0;
ALTER TABLE sessions ADD COLUMN touched INTEGER;
";

/// Folders belong to one project each, and a project can have several. `sessions.folder` is where a session was
/// started, and its place no longer changes by itself after that. Without a project or group it is unsorted.
/// Everything stays where it was. A folder goes to its old project or, if none of its sessions are left there, to
/// the project that has the newest one. `projects.path` is no longer used.
const V10: &str = "
ALTER TABLE sessions ADD COLUMN folder TEXT;
CREATE TABLE folders (path TEXT PRIMARY KEY, project INTEGER NOT NULL REFERENCES projects(id));
INSERT INTO sessions (session_id, folder)
  SELECT session_id, folder FROM (SELECT session_id, project AS folder, MIN(ts) FROM events WHERE project IS NOT NULL GROUP BY session_id) WHERE true
  ON CONFLICT(session_id) DO UPDATE SET folder = excluded.folder;
UPDATE sessions SET project = (SELECT p.id FROM events e JOIN projects p ON p.path = e.project WHERE e.session_id = sessions.session_id ORDER BY e.ts DESC, e.id DESC LIMIT 1)
  WHERE project IS NULL AND group_id IS NULL;
INSERT INTO folders SELECT path, id FROM projects WHERE path IS NOT NULL;
WITH placed AS (
  SELECT s.folder, COALESCE(g.project, s.project) AS project, (SELECT MIN(ts) FROM events e WHERE e.session_id = s.session_id) AS ts
  FROM sessions s LEFT JOIN session_groups g ON g.id = s.group_id WHERE COALESCE(g.project, s.project) IS NOT NULL
)
UPDATE folders SET project = (SELECT project FROM placed WHERE folder = path ORDER BY ts DESC LIMIT 1)
  WHERE EXISTS (SELECT 1 FROM placed WHERE folder = path) AND NOT EXISTS (SELECT 1 FROM placed WHERE folder = path AND placed.project = folders.project);
UPDATE projects SET path = NULL;
";

/// Where the user put a session on the map. Only used while it is unsorted.
const V11: &str = "
ALTER TABLE sessions ADD COLUMN x REAL;
ALTER TABLE sessions ADD COLUMN y REAL;
";

const V12: &str = "
ALTER TABLE sessions ADD COLUMN context_window INTEGER;
";

/// Versions of the files that agents changed, by the hash of their contents, and the events that need them.
const V13: &str = "
CREATE TABLE blobs (hash TEXT PRIMARY KEY, body BLOB NOT NULL);
CREATE TABLE blob_refs (event_id INTEGER NOT NULL, hash TEXT NOT NULL, PRIMARY KEY (event_id, hash)) WITHOUT ROWID;
CREATE INDEX blob_refs_hash ON blob_refs(hash);
";

/// The multiplexer pane a session last reported from, and when I last answered it from Switchboard.
const V14: &str = "
ALTER TABLE sessions ADD COLUMN pane TEXT;
ALTER TABLE sessions ADD COLUMN reviewed INTEGER;
";

/// Several machines. `feed` lists every row that a hub copies from here, in the order in which it was added or last
/// changed, so that one number says how far a hub has come. It is filled by triggers, because a row without its entry
/// would never reach the hub. AUTOINCREMENT never gives out a number twice, even after the newest rows were erased.
/// `settings.feed` tells this database from any other, for example after it was deleted and made again.
/// `machines` are those that this one copies from: `copied` is how far, and `raw` stands in for their raw payloads,
/// which stay there. `events.origin` is the id an event had on its own machine.
const V15: &str = "
CREATE TABLE feed (seq INTEGER PRIMARY KEY AUTOINCREMENT, kind TEXT NOT NULL, row INTEGER NOT NULL, UNIQUE (kind, row));
INSERT INTO feed (kind, row) SELECT 'event', id FROM events ORDER BY id;
INSERT INTO feed (kind, row) SELECT 'text', rowid FROM texts ORDER BY rowid;
INSERT INTO feed (kind, row) SELECT 'stated', rowid FROM stated ORDER BY rowid;
INSERT INTO feed (kind, row) SELECT 'session', rowid FROM sessions WHERE context_used IS NOT NULL OR context_window IS NOT NULL;
INSERT INTO feed (kind, row) SELECT 'risk', event_id FROM rechecked;
CREATE TRIGGER feed_event AFTER INSERT ON events BEGIN
  DELETE FROM feed WHERE kind = 'event' AND row = NEW.id; INSERT INTO feed (kind, row) VALUES ('event', NEW.id); END;
CREATE TRIGGER feed_text AFTER INSERT ON texts BEGIN
  DELETE FROM feed WHERE kind = 'text' AND row = NEW.rowid; INSERT INTO feed (kind, row) VALUES ('text', NEW.rowid); END;
CREATE TRIGGER feed_text_more AFTER UPDATE ON texts BEGIN
  DELETE FROM feed WHERE kind = 'text' AND row = NEW.rowid; INSERT INTO feed (kind, row) VALUES ('text', NEW.rowid); END;
CREATE TRIGGER feed_stated AFTER INSERT ON stated BEGIN
  DELETE FROM feed WHERE kind = 'stated' AND row = NEW.rowid; INSERT INTO feed (kind, row) VALUES ('stated', NEW.rowid); END;
CREATE TRIGGER feed_stated_again AFTER UPDATE ON stated WHEN NEW.body IS NOT OLD.body BEGIN
  DELETE FROM feed WHERE kind = 'stated' AND row = NEW.rowid; INSERT INTO feed (kind, row) VALUES ('stated', NEW.rowid); END;
CREATE TRIGGER feed_session AFTER INSERT ON sessions WHEN NEW.context_used IS NOT NULL OR NEW.context_window IS NOT NULL BEGIN
  DELETE FROM feed WHERE kind = 'session' AND row = NEW.rowid; INSERT INTO feed (kind, row) VALUES ('session', NEW.rowid); END;
CREATE TRIGGER feed_session_more AFTER UPDATE ON sessions WHEN NEW.context_used IS NOT OLD.context_used OR NEW.context_window IS NOT OLD.context_window BEGIN
  DELETE FROM feed WHERE kind = 'session' AND row = NEW.rowid; INSERT INTO feed (kind, row) VALUES ('session', NEW.rowid); END;
CREATE TRIGGER feed_risk AFTER INSERT ON rechecked BEGIN
  DELETE FROM feed WHERE kind = 'risk' AND row = NEW.event_id; INSERT INTO feed (kind, row) VALUES ('risk', NEW.event_id); END;
CREATE TRIGGER feed_risk_again AFTER UPDATE ON rechecked BEGIN
  DELETE FROM feed WHERE kind = 'risk' AND row = NEW.event_id; INSERT INTO feed (kind, row) VALUES ('risk', NEW.event_id); END;
INSERT INTO settings VALUES ('feed', lower(hex(randomblob(16))));
CREATE TABLE machines (
  id INTEGER PRIMARY KEY, ssh TEXT NOT NULL, host_id TEXT, feed TEXT, copied INTEGER NOT NULL DEFAULT 0,
  connect INTEGER NOT NULL DEFAULT 1, seen INTEGER, raw INTEGER REFERENCES raw(id)
);
ALTER TABLE events ADD COLUMN origin TEXT;
CREATE UNIQUE INDEX events_origin ON events(origin) WHERE origin IS NOT NULL;
";

/// What I reviewed here reaches the hub too: work I marked reviewed, and answers and prompts from the page.
const V16: &str = "
INSERT INTO feed (kind, row) SELECT 'review', event_id FROM cleared ORDER BY event_id;
INSERT OR REPLACE INTO feed (kind, row) SELECT 'session', rowid FROM sessions WHERE reviewed IS NOT NULL;
CREATE TRIGGER feed_review AFTER INSERT ON cleared BEGIN
  DELETE FROM feed WHERE kind = 'review' AND row = NEW.event_id; INSERT INTO feed (kind, row) VALUES ('review', NEW.event_id); END;
CREATE TRIGGER feed_session_new AFTER INSERT ON sessions WHEN NEW.reviewed IS NOT NULL BEGIN
  DELETE FROM feed WHERE kind = 'session' AND row = NEW.rowid; INSERT INTO feed (kind, row) VALUES ('session', NEW.rowid); END;
CREATE TRIGGER feed_session_reviewed AFTER UPDATE ON sessions WHEN NEW.reviewed IS NOT OLD.reviewed BEGIN
  DELETE FROM feed WHERE kind = 'session' AND row = NEW.rowid; INSERT INTO feed (kind, row) VALUES ('session', NEW.rowid); END;
";

/// Deleting, restoring and archiving count on every machine (`choices`). `machines.hidden` keeps its sessions off the map,
/// and `paused` marks one that I disconnected but that stays in the panel. `sessions.pane_there` is the pane on another
/// machine, kept apart from `pane` so that it can never be taken for one here. `spawns` are agents that an agent started
/// through herdr, and `sessions.parent` is the session that started this one.
const V17: &str = "
ALTER TABLE machines ADD COLUMN hidden INTEGER NOT NULL DEFAULT 0;
ALTER TABLE machines ADD COLUMN paused INTEGER NOT NULL DEFAULT 0;
ALTER TABLE sessions ADD COLUMN pane_there TEXT;
ALTER TABLE sessions ADD COLUMN parent TEXT;
CREATE TABLE choices (
  id INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT NOT NULL, what TEXT NOT NULL, yes INTEGER NOT NULL, ts INTEGER NOT NULL,
  UNIQUE (session_id, what)
);
CREATE TABLE spawns (
  id INTEGER PRIMARY KEY AUTOINCREMENT, parent TEXT NOT NULL, label TEXT NOT NULL, target TEXT NOT NULL, session TEXT NOT NULL,
  pane TEXT NOT NULL, harness TEXT NOT NULL, ts INTEGER NOT NULL, child TEXT, UNIQUE (parent, ts, label, pane)
);
INSERT INTO choices (session_id, what, yes, ts) SELECT s.session_id, 'trash', 1, t.ts FROM sessions s JOIN trash t ON t.id = s.trash_id WHERE NOT t.auto;
INSERT INTO feed (kind, row) SELECT 'choice', id FROM choices ORDER BY id;
INSERT OR REPLACE INTO feed (kind, row) SELECT 'session', rowid FROM sessions WHERE pane IS NOT NULL;
CREATE TRIGGER feed_choice AFTER INSERT ON choices BEGIN
  DELETE FROM feed WHERE kind = 'choice' AND row = NEW.id; INSERT INTO feed (kind, row) VALUES ('choice', NEW.id); END;
CREATE TRIGGER feed_choice_again AFTER UPDATE ON choices BEGIN
  DELETE FROM feed WHERE kind = 'choice' AND row = NEW.id; INSERT INTO feed (kind, row) VALUES ('choice', NEW.id); END;
CREATE TRIGGER feed_spawn AFTER INSERT ON spawns BEGIN
  DELETE FROM feed WHERE kind = 'spawn' AND row = NEW.id; INSERT INTO feed (kind, row) VALUES ('spawn', NEW.id); END;
CREATE TRIGGER feed_spawn_target AFTER UPDATE ON spawns WHEN NEW.target IS NOT OLD.target BEGIN
  DELETE FROM feed WHERE kind = 'spawn' AND row = NEW.id; INSERT INTO feed (kind, row) VALUES ('spawn', NEW.id); END;
CREATE TRIGGER feed_session_pane_new AFTER INSERT ON sessions WHEN NEW.pane IS NOT NULL BEGIN
  DELETE FROM feed WHERE kind = 'session' AND row = NEW.rowid; INSERT INTO feed (kind, row) VALUES ('session', NEW.rowid); END;
CREATE TRIGGER feed_session_pane AFTER UPDATE ON sessions WHEN NEW.pane IS NOT OLD.pane BEGIN
  DELETE FROM feed WHERE kind = 'session' AND row = NEW.rowid; INSERT INTO feed (kind, row) VALUES ('session', NEW.rowid); END;
";

pub struct Store {
    pub db: Connection,
    pub host_id: String,
}

/// Everything about an event that is not in the draft.
pub struct Extra {
    pub ts: i64,
    pub harness: String,
    pub raw_ref: i64,
    pub ref_id: Option<i64>,
    pub parent_agent_id: Option<String>,
    pub project: Option<String>,
    pub risk: Risk,
}

impl Store {
    pub fn open(path: &Path, host_id: String) -> Result<Self> {
        Self::init(Connection::open(path)?, host_id)
    }

    #[cfg(test)]
    pub fn memory() -> Self {
        let s = Self::init(Connection::open_in_memory().unwrap(), "test-host".into()).unwrap();
        s.set("auto_projects", "1").unwrap(); // most tests are about projects, so each folder gets one
        s
    }

    fn init(db: Connection, host_id: String) -> Result<Self> {
        db.pragma_update(None, "journal_mode", "WAL")?;
        db.pragma_update(None, "synchronous", "NORMAL")?;
        db.pragma_update(None, "secure_delete", "ON")?; // overwrite what is deleted, instead of only marking its space as free
        db.set_prepared_statement_cache_capacity(64);
        let version = db.query_row("PRAGMA user_version", [], |r| r.get::<_, u32>(0))? as usize;
        if version > MIGRATIONS.len() {
            bail!("database version {version} is newer than this sb supports ({})", MIGRATIONS.len());
        }
        for (i, sql) in MIGRATIONS.iter().enumerate().skip(version) {
            db.execute_batch(&format!("BEGIN; {sql} PRAGMA user_version = {}; COMMIT;", i + 1))?;
        }
        Ok(Store { db, host_id })
    }

    /// Moves the write-ahead log into the database and empties it, since it can still hold what was deleted.
    pub fn empty_log(&self) -> Result<()> {
        Ok(self.db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?)
    }

    pub fn add_raw(&self, ts: i64, harness: &str, body: &str) -> Result<i64> {
        self.db.prepare_cached("INSERT INTO raw (ts, harness, body) VALUES (?, ?, ?)")?.execute(params![ts, harness, body])?;
        Ok(self.db.last_insert_rowid())
    }

    pub fn raw(&self, id: i64) -> Result<Option<String>> {
        Ok(self.db.query_row("SELECT body FROM raw WHERE id = ?", [id], |r| r.get(0)).optional()?)
    }

    /// Its id is never one that was used before, as the hub knows the event by it. Without this, SQLite would give the
    /// ids of the newest events out again once those are erased (`last_event`).
    pub fn add_event(&self, d: &Draft, x: &Extra) -> Result<i64> {
        self.db
            .prepare_cached(
                "INSERT INTO events (id, host_id, harness, session_id, agent_id, parent_agent_id, turn_id, tool_call_id, ts, kind, actor,
                 category, summary, risk_level, risk_rules, detail, cwd, project, raw_ref, ref_id)
                 VALUES (1 + MAX(IFNULL((SELECT MAX(id) FROM events), 0), IFNULL((SELECT CAST(value AS INTEGER) FROM settings WHERE key = 'last_event'), 0)),
                 ?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
            )?
            .execute(params![
                self.host_id, x.harness, d.session_id, d.agent_id, x.parent_agent_id, d.turn_id, d.tool_call_id, x.ts,
                d.kind.as_str(), d.actor.as_str(), d.category.as_str(), d.summary, x.risk.level.as_str(),
                serde_json::to_string(&x.risk.rules)?, d.detail.to_string(), d.cwd, x.project, x.raw_ref, x.ref_id,
            ])?;
        let id = self.db.last_insert_rowid();
        if let Some(p) = &x.project {
            crate::layout::launch(self, &d.session_id, p)?;
        }
        Ok(id)
    }

    /// Events matching a SQL condition, oldest first. `cond` is always a literal from this crate.
    pub fn events(&self, cond: &str, args: &[&dyn ToSql]) -> Result<Vec<Event>> {
        let mut q = self.db.prepare_cached(&format!("SELECT *, (SELECT risk FROM rechecked c WHERE c.event_id = e.id) AS rechecked FROM events e WHERE {cond} ORDER BY ts, id"))?;
        let rows = q.query_map(args, event_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn event(&self, id: i64) -> Result<Option<Event>> {
        Ok(self.events("id = ?", &[&id])?.pop())
    }

    pub fn session(&self, id: &str) -> Result<Vec<Event>> {
        self.events("session_id = ?", &[&id])
    }

    /// Requests and questions that nothing has answered yet.
    pub fn open_requests(&self, session: Option<&str>) -> Result<Vec<Event>> {
        const OPEN: &str = "kind IN ('approval_requested', 'question_asked') AND NOT EXISTS (SELECT 1 FROM events r WHERE r.ref_id = e.id)";
        match session {
            Some(s) => self.events(&format!("session_id = ? AND {OPEN}"), &[&s]),
            None => self.events(OPEN, &[]),
        }
    }

    pub fn pane(&self, session: &str) -> Result<Option<String>> {
        Ok(self.db.prepare_cached("SELECT pane FROM sessions WHERE session_id = ?")?.query_row([session], |r| r.get(0)).optional()?.flatten())
    }

    /// The pane of a session on another machine.
    pub fn pane_there(&self, session: &str) -> Result<Option<String>> {
        Ok(self.db.prepare_cached("SELECT pane_there FROM sessions WHERE session_id = ?")?.query_row([session], |r| r.get(0)).optional()?.flatten())
    }

    /// Gives a pane to a session, and takes it from the one that had it. True if that is new.
    pub fn set_pane(&self, session: &str, pane: &str) -> Result<bool> {
        let new = self.pane(session)?.as_deref() != Some(pane);
        if new {
            self.exec("UPDATE sessions SET pane = NULL WHERE pane = ?", &[&pane])?;
            self.set_session(session, "pane", pane)?;
        }
        Ok(new)
    }

    pub fn setting(&self, key: &str) -> Result<Option<String>> {
        Ok(self.db.prepare_cached("SELECT value FROM settings WHERE key = ?")?.query_row([key], |r| r.get(0)).optional()?)
    }

    pub fn set(&self, key: &str, value: &str) -> Result<()> {
        self.db
            .prepare_cached("INSERT INTO settings VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = ?2")?
            .execute([key, value])?;
        Ok(())
    }

    /// Sets one column of the user's state for a session. `column` is always a literal from this crate.
    pub fn set_session(&self, session: &str, column: &str, value: impl ToSql) -> Result<()> {
        let sql = format!("INSERT INTO sessions (session_id, {column}) VALUES (?1, ?2) ON CONFLICT(session_id) DO UPDATE SET {column} = ?2");
        self.db.prepare_cached(&sql)?.execute(params![session, value])?;
        Ok(())
    }

    /// Runs `work` so that either all of its changes are kept or none are.
    pub fn atomic<T>(&self, work: impl FnOnce() -> Result<T>) -> Result<T> {
        let tx = self.db.unchecked_transaction()?; // rolls back when dropped
        let done = work()?;
        tx.commit()?;
        Ok(done)
    }

    pub fn exec(&self, sql: &str, args: &[&dyn ToSql]) -> Result<usize> {
        Ok(self.db.prepare_cached(sql)?.execute(args)?)
    }
}

fn event_row(r: &Row) -> rusqlite::Result<Event> {
    let text = |c: &str| r.get::<_, String>(c);
    let rechecked: Option<Risk> = r.get::<_, Option<String>>("rechecked")?.and_then(|s| serde_json::from_str(&s).ok());
    Ok(Event {
        id: r.get("id")?,
        host_id: text("host_id")?,
        harness: text("harness")?,
        session_id: text("session_id")?,
        agent_id: r.get("agent_id")?,
        parent_agent_id: r.get("parent_agent_id")?,
        turn_id: r.get("turn_id")?,
        tool_call_id: r.get("tool_call_id")?,
        ts: r.get("ts")?,
        kind: Kind::parse(&text("kind")?).unwrap_or(Kind::ToolStart),
        actor: Actor::parse(&text("actor")?).unwrap_or(Actor::System),
        category: Category::parse(&text("category")?).unwrap_or(Category::Other),
        summary: text("summary")?,
        risk: match rechecked {
            Some(risk) => risk,
            None => Risk {
                level: Level::parse(&text("risk_level")?).unwrap_or(Level::High),
                rules: serde_json::from_str(&text("risk_rules")?).unwrap_or_default(),
            },
        },
        detail: serde_json::from_str(&text("detail")?).unwrap_or_default(),
        cwd: r.get("cwd")?,
        project: r.get("project")?,
        raw_ref: r.get("raw_ref")?,
        ref_id: r.get("ref_id")?,
        origin: r.get("origin")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upgrades_keep_events_and_number_projects_in_order() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(&format!("{V1} PRAGMA user_version = 1;")).unwrap();
        for p in ["/z", "/a", "/z"] {
            db.execute_batch(&format!(
                "INSERT INTO raw (ts, harness, body) VALUES (1, 'h', '{{}}');
                 INSERT INTO events (host_id, harness, session_id, ts, kind, actor, category, summary, risk_level, risk_rules, detail, project, raw_ref)
                 VALUES ('x', 'h', 's', 1, 'prompt', 'user', 'user', '', 'quiet', '[]', '{{}}', '{p}', 1);"
            ))
            .unwrap();
        }
        db.execute_batch("INSERT INTO settings VALUES ('focus', '/a')").unwrap();
        let s = Store::init(db, "x".into()).unwrap();
        assert_eq!(s.setting("focus").unwrap().as_deref(), Some("project:2"));
        let paths: Vec<String> = s.db.prepare("SELECT path FROM folders ORDER BY project").unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
        assert_eq!(paths, ["/z", "/a"]);
        assert_eq!(s.session("s").unwrap().len(), 3);
        let too_new = Connection::open_in_memory().unwrap();
        too_new.execute_batch("PRAGMA user_version = 99").unwrap();
        assert!(Store::init(too_new, "x".into()).is_err());
    }

    #[test]
    fn upgrades_keep_every_session_where_it_was() {
        let db = Connection::open_in_memory().unwrap();
        for m in &MIGRATIONS[..9] {
            db.execute_batch(m).unwrap();
        }
        db.execute_batch("PRAGMA user_version = 9; INSERT INTO projects (path) VALUES ('/one'), ('/two'), (NULL); INSERT INTO session_groups (project) VALUES (3);").unwrap();
        // a stays in /one; b, c and d were all moved out of /two, d last; e has moved on from /one to /two by itself.
        for (ts, (session, folder)) in [("a", "/one"), ("b", "/two"), ("c", "/two"), ("d", "/two"), ("e", "/one"), ("e", "/two")].iter().enumerate() {
            db.execute_batch(&format!(
                "INSERT INTO raw (ts, harness, body) VALUES (1, 'h', '{{}}');
                 INSERT INTO events (host_id, harness, session_id, ts, kind, actor, category, summary, risk_level, risk_rules, detail, project, raw_ref)
                 VALUES ('x', 'h', '{session}', {ts}, 'prompt', 'user', 'user', '', 'quiet', '[]', '{{}}', '{folder}', 1);"
            ))
            .unwrap();
        }
        db.execute_batch("INSERT INTO sessions (session_id, project, group_id, name) VALUES ('b', 1, NULL, 'Mine'), ('c', NULL, 1, NULL), ('d', 1, NULL, NULL)").unwrap();
        let s = Store::init(db, "x".into()).unwrap();
        let layout = crate::layout::Layout::load(&s).unwrap();
        assert_eq!(["a", "b", "c", "d", "e"].map(|x| (layout.place(x).project, layout.place(x).group)), [(Some(1), None), (Some(1), None), (Some(3), Some(1)), (Some(1), None), (Some(2), None)]);
        let owner = |path: &str| s.db.query_row("SELECT project FROM folders WHERE path = ?", [path], |r| r.get::<_, i64>(0)).unwrap();
        assert_eq!((owner("/one"), owner("/two")), (1, 1), "nothing that started in /two is left in its project, so the newest one decides");
        let name: String = s.db.query_row("SELECT name FROM sessions WHERE session_id = 'b'", [], |r| r.get(0)).unwrap();
        assert_eq!(name, "Mine");
    }

    #[test]
    fn reviews_from_before_the_upgrade_reach_the_hub() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db");
        let db = Connection::open(&path).unwrap();
        db.execute_batch(&MIGRATIONS[..15].concat()).unwrap();
        db.execute_batch("PRAGMA user_version = 15;
            INSERT INTO sessions (session_id, context_used, reviewed) VALUES ('a', 5, NULL), ('b', 5, 7), ('c', NULL, 7);
            INSERT INTO cleared VALUES (4, 9);").unwrap();
        let last = |db: &Connection| db.query_row("SELECT MAX(seq) FROM feed", [], |r| r.get::<_, i64>(0)).unwrap();
        let before = last(&db);
        drop(db);
        let s = Store::open(&path, "h".into()).unwrap();
        let mut q = s.db.prepare("SELECT kind || row FROM feed WHERE seq > ? ORDER BY seq").unwrap();
        let new: Vec<String> = q.query_map([before], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
        assert_eq!(new, ["review4", "session2", "session3"], "after everything the hub already has");
    }
}
