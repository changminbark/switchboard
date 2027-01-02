//! The daemon's HTTP API and the static UI files. Loopback only.
use crate::daemon::{App, Conversation, now, rulesets};
use crate::event::Level;
use crate::layout::{self, Key};
use crate::risk::{Changes, Own, Rulesets, SetChange};
use crate::requests::{self, Refused};
use crate::store::Store;
use crate::link::hub::{self, Unanswered};
use crate::link::{self, Ask};
use crate::choices::{self, What};
use crate::{adapter, archive, attention, changes, terminal, trash, views};
use axum::extract::ws::WebSocketUpgrade;
use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::sse::{self, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::sync::broadcast::error::RecvError;

/// Built into the binary. Debug builds read from disk, so the UI can be edited without rebuilding.
macro_rules! ui {
    ($name:literal) => {
        if cfg!(debug_assertions) {
            std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/ui/", $name)).unwrap_or_default()
        } else {
            include_str!(concat!("../ui/", $name)).to_owned()
        }
    };
}

const JS: &str = "text/javascript; charset=utf-8";

type Ctx = State<Arc<App>>;

pub struct Fail(StatusCode, String);

impl<E: Into<anyhow::Error>> From<E> for Fail {
    fn from(e: E) -> Self {
        Fail(StatusCode::INTERNAL_SERVER_ERROR, format!("{:#}", e.into()))
    }
}

impl IntoResponse for Fail {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"error": self.1}))).into_response()
    }
}

type Reply = Result<Json<Value>, Fail>;

fn found(v: Option<impl serde::Serialize>) -> Reply {
    v.map_or(Err(Fail(StatusCode::NOT_FOUND, "not found".into())), |v| Ok(Json(serde_json::to_value(v)?)))
}

pub fn router(app: Arc<App>) -> Router {
    let api = Router::new()
        .route("/inbox", get(inbox))
        .route("/machines", get(async |State(a): Ctx| found(Some(hub::panel(&a)?))).post(machine))
        .route("/overview", get(overview))
        .route("/sessions", get(async |State(a): Ctx| found(Some(views::sessions(&a.store(), None)?))))
        .route("/sessions/{id}/card", get(card))
        .route("/sessions/{id}/state", get(async |State(a): Ctx, Path(id): Path<String>| found(views::state(&a.store(), &id)?)))
        .route("/sessions/{id}/timeline", get(timeline))
        .route("/sessions/{id}/changes", get(what_changed))
        .route("/sessions/{id}/files", get(files))
        .route("/blobs/{hash}", get(blob))
        .route("/sessions/{id}/open", post(open))
        .route("/sessions/{id}/note", post(note))
        .route("/events/{id}", get(async |State(a): Ctx, Path(id): Path<i64>| found(views::event(&a.store(), id)?)))
        .route("/events/{id}/raw", get(raw))
        .route("/events/{id}/clear", post(clear))
        .route("/events/{id}/answer", post(answer))
        .route("/sessions/{id}/terminal", get(live))
        .route("/settings", post(settings))
        .route("/stats", get(async |State(a): Ctx, Query(s): Query<Stats>| found(Some(views::stats(&a.store(), now(), s.today)?))))
        .route("/names", post(rename))
        .route("/projects", post(make_project))
        .route("/rules", get(rules_get).post(rule_save))
        .route("/rulesets", post(ruleset))
        .route("/rules/{id}", delete(rule_delete))
        .route("/rules/{id}/level", post(rule_level))
        .route("/rules/try", post(rule_try))
        .route("/descriptions", post(describe))
        .route("/colors", post(color))
        .route("/trash", get(async |State(a): Ctx| found(Some(trash::list(&a.store())?))).post(trash_put))
        .route("/trash/{id}/restore", post(trash_restore))
        .route("/sessions/{id}/show", post(show))
        .route("/sessions/{id}/restore", post(session_restore))
        .route("/sessions/{id}/unarchive", post(unarchive))
        .route("/groups", post(gather))
        .route("/moves", post(shift))
        .route("/positions", post(position))
        .route("/moves/undo", post(restore))
        .route("/archive", get(async |State(a): Ctx, Query(s): Query<Search>| found(Some(archive::list(&a.store(), &s.q)?))).post(archive_add))
        .route("/archive/{id}", get(async |State(a): Ctx, Path(id): Path<i64>| archive_get(&a, id)).post(archive_rename).delete(archive_delete))
        .route("/stream", get(stream))
        .layer(middleware::from_fn_with_state(app.clone(), needs_token));
    Router::new()
        .route("/", get(|| async { file("text/html; charset=utf-8", ui!("index.html")) }))
        .route("/app.js", get(|| async { file(JS, ui!("app.js")) }))
        .route("/base.js", get(|| async { file(JS, ui!("base.js")) }))
        .route("/canvas.js", get(|| async { file(JS, ui!("canvas.js")) }))
        .route("/panel.js", get(|| async { file(JS, ui!("panel.js")) }))
        .route("/pages.js", get(|| async { file(JS, ui!("pages.js")) }))
        .route("/drag.js", get(|| async { file(JS, ui!("drag.js")) }))
        .route("/theme.js", get(|| async { file(JS, ui!("theme.js")) }))
        .route("/markdown.js", get(|| async { file(JS, ui!("markdown.js")) }))
        .route("/tree.js", get(|| async { file(JS, ui!("tree.js")) }))
        .route("/changes.js", get(|| async { file(JS, ui!("changes.js")) }))
        .route("/line.js", get(|| async { file(JS, ui!("line.js")) }))
        .route("/terminal.js", get(|| async { file(JS, ui!("terminal.js")) }))
        .route("/requests.js", get(|| async { file(JS, ui!("requests.js")) }))
        .route("/machines.js", get(|| async { file(JS, ui!("machines.js")) }))
        .route("/chaos.js", get(|| async { file(JS, ui!("chaos.js")) }))
        .route("/vendor/xterm.js", get(|| async { file(JS, ui!("vendor/xterm.js")) }))
        .route("/vendor/xterm-webgl.js", get(|| async { file(JS, ui!("vendor/xterm-webgl.js")) }))
        .route("/vendor/xterm.css", get(|| async { file("text/css; charset=utf-8", ui!("vendor/xterm.css")) }))
        .route("/style.css", get(|| async { file("text/css; charset=utf-8", ui!("style.css")) }))
        .nest("/api/v1", api)
        .layer(middleware::from_fn_with_state(app.clone(), local_only))
        .with_state(app)
}

fn file(kind: &'static str, body: String) -> Response {
    let csp = "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; img-src data:; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";
    let headers = [(header::CONTENT_TYPE, kind), (header::CONTENT_SECURITY_POLICY, csp), (header::CACHE_CONTROL, "no-store")];
    (headers, body).into_response()
}

/// Rejects other sites: a wrong Host means DNS rebinding, a wrong Origin means another page is calling.
async fn local_only(State(app): Ctx, headers: HeaderMap, req: Request, next: Next) -> Response {
    let hosts = [format!("127.0.0.1:{}", app.port), format!("localhost:{}", app.port)];
    let get = |h| headers.get(h).and_then(|v| v.to_str().ok());
    let host_ok = get(header::HOST).is_some_and(|h| hosts.iter().any(|x| x == h));
    let origin_ok = !headers.contains_key(header::ORIGIN) || get(header::ORIGIN).is_some_and(|o| hosts.iter().any(|x| o == format!("http://{x}")));
    if host_ok && origin_ok { next.run(req).await } else { Fail(StatusCode::FORBIDDEN, "wrong host or origin".into()).into_response() }
}

async fn needs_token(State(app): Ctx, headers: HeaderMap, req: Request, next: Next) -> Response {
    let text = |h| headers.get(h).and_then(|v| v.to_str().ok());
    // A page cannot set headers on a WebSocket, except for the protocols it offers.
    let offered = || text(header::SEC_WEBSOCKET_PROTOCOL)?.split(',').find_map(|p| p.trim().strip_prefix("token."));
    let given = text(header::AUTHORIZATION).and_then(|v| v.strip_prefix("Bearer ")).or_else(offered).unwrap_or_default();
    let same = given.len() == app.token.len() && given.bytes().zip(app.token.bytes()).fold(0, |d, (a, b)| d | (a ^ b)) == 0;
    if same { next.run(req).await } else { Fail(StatusCode::UNAUTHORIZED, "missing or wrong token".into()).into_response() }
}

#[derive(Deserialize)]
struct Overview {
    #[serde(default)]
    all: bool,
    /// The session whose panel is open.
    open: Option<String>,
}

async fn overview(State(a): Ctx, Query(o): Query<Overview>) -> Reply {
    let mut nodes = serde_json::to_value(views::overview(&a.store(), now(), o.all, o.open.as_deref())?)?;
    for n in nodes.as_array_mut().into_iter().flatten() {
        n["terminal"] = json!(a.has_terminal(n["session_id"].as_str().unwrap_or_default())?);
    }
    Ok(Json(nodes))
}

async fn inbox(State(a): Ctx) -> Reply {
    let (store, now) = (a.store(), now());
    let mut v = serde_json::to_value(views::inbox(&store, now)?)?;
    v["attention"] = serde_json::to_value(attention::load(&store, now)?)?;
    v["names"] = layout::names(&store)?;
    v["answerable"] = json!(answerable(&a, &store)?);
    v["machines"] = json!(hub::shown(&a, &store)?);
    for flag in ["archive_all", "focus_hides", "auto_projects"] {
        v[flag] = json!(store.setting(flag)?.as_deref() == Some("1"));
    }
    v["confirm_delete"] = json!(store.setting("confirm_delete")?.as_deref() != Some("0")); // on until turned off
    v["harnesses"] = adapter::all().iter().map(|h| (h.id().to_owned(), json!({"name": h.name(), "supports": h.capabilities()}))).collect::<serde_json::Map<_, _>>().into();
    Ok(Json(v))
}

async fn timeline(State(a): Ctx, Path(id): Path<String>, Query(f): Query<views::Filter>) -> Reply {
    found(Some(views::timeline(&a.store(), &id, &f)?))
}

/// Every request that I can answer from here, on any machine.
fn answerable(a: &App, store: &Store) -> anyhow::Result<Vec<i64>> {
    let mut all = a.requests.answerable();
    all.extend(a.links.answerable(store)?);
    Ok(all)
}

/// Adds, disconnects, hides or removes a machine.
async fn machine(State(a): Ctx, Json(order): Json<Value>) -> Reply {
    hub::change(&a, order).map_err(|e| Fail(StatusCode::BAD_REQUEST, format!("Could not do that: {e:#}.")))?;
    Ok(Json(json!({"ok": true})))
}

/// The same as `changed`, for what counts on every machine.
fn decided(a: &App) -> Reply {
    a.links.decided();
    changed(a, None)
}

fn changed(a: &App, session: Option<&str>) -> Reply {
    let _ = a.updates.send(json!({"type": "change", "session_id": session}));
    Ok(Json(json!({"ok": true})))
}

async fn card(State(a): Ctx, Path(id): Path<String>) -> Reply {
    let card = tokio::task::spawn_blocking(move || {
        let store = a.store();
        let Some(card) = views::card(&store, &id, now())? else { return anyhow::Ok(None) };
        let found = changes::load(&store, &id, card.last_reviewed.unwrap_or(0), None)?;
        let answerable = answerable(&a, &store)?;
        drop(store); // comparing versions can take a moment
        let mut v = serde_json::to_value(card)?;
        v["changed"] = changes::brief(found);
        v["answerable"] = json!(answerable);
        v["terminal"] = json!(a.has_terminal(&id)?);
        Ok(Some(v))
    });
    found(card.await??)
}

#[derive(Deserialize)]
struct Changed {
    #[serde(default)]
    since: i64,
    call: Option<i64>,
}

async fn what_changed(State(a): Ctx, Path(id): Path<String>, Query(c): Query<Changed>) -> Reply {
    // The versions of another machine's files are fetched the first time I look.
    let (machine, _) = link::split(&id);
    let mut away = None;
    if let Some(machine) = machine {
        let missing = changes::missing(&a.store(), &id, c.since, c.call)?;
        for some in missing.into_iter().collect::<Vec<_>>().chunks(16) {
            let sent = futures_util::future::join_all(some.iter().map(|hash| a.links.ask(machine, Ask::Blob(hash.clone())))).await;
            for (hash, sent) in some.iter().zip(sent) {
                match sent {
                    Ok(body) => changes::fetched(&a.store(), &id, hash, &body)?,
                    Err(Unanswered::Away) => away = Some(hub::named(&a.store(), machine)?),
                    Err(Unanswered::No(_)) => {} // no longer kept there either
                }
            }
            if away.is_some() {
                break;
            }
        }
    }
    let found = tokio::task::spawn_blocking(move || {
        let found = changes::load(&a.store(), &id, c.since, c.call)?;
        anyhow::Ok(changes::show(found))
    });
    let mut v = found.await??;
    v["away"] = json!(away);
    Ok(Json(v))
}

/// The machine's own answer to what only it can know.
async fn ask(a: &App, machine: i64, what: Ask) -> Result<Value, Fail> {
    a.links.ask(machine, what).await.map_err(|e| {
        let why = match e {
            Unanswered::Away => hub::named(&a.store(), machine).unwrap_or_default() + " is not connected, and this is only there.",
            Unanswered::No(why) => format!("Could not get this: {why}."),
        };
        Fail(StatusCode::CONFLICT, why)
    })
}

/// The raw payload behind an event.
async fn raw(State(a): Ctx, Path(id): Path<i64>) -> Reply {
    let e = a.store().event(id)?.ok_or_else(|| Fail(StatusCode::NOT_FOUND, "not found".into()))?;
    if let Some((Some(machine), Ok(there))) = e.origin.as_deref().map(link::split).map(|(m, id)| (m, id.parse())) {
        return Ok(Json(ask(&a, machine, Ask::Raw(there)).await?));
    }
    found(a.store().raw(e.raw_ref)?.and_then(|r| serde_json::from_str::<Value>(&r).ok()))
}

/// Every file of the worktrees that the session changed something in.
async fn files(State(a): Ctx, Path(id): Path<String>) -> Reply {
    if let (Some(machine), there) = link::split(&id) {
        return Ok(Json(ask(&a, machine, Ask::Files(there.into())).await?));
    }
    let found = tokio::task::spawn_blocking(move || {
        let roots = changes::roots(&a.store(), &id)?;
        anyhow::Ok(changes::listings(roots))
    });
    found.await?.map(Json).map_err(Into::into)
}

#[derive(Deserialize)]
struct Origin {
    /// The session it is from, which can be on another machine.
    session: Option<String>,
}

/// A kept version of a file. It is the agent's, so the browser must never run or show it by itself.
async fn blob(State(a): Ctx, Path(hash): Path<String>, Query(from): Query<Origin>) -> Result<Response, Fail> {
    let mut body = changes::blob(&a.store(), &hash)?;
    if let (None, Some(machine)) = (&body, from.session.as_deref().and_then(|s| link::split(s).0)) {
        body = Some(changes::checked(&hash, &ask(&a, machine, Ask::Blob(hash.clone())).await?)?);
    }
    let Some(body) = body else { return Err(Fail(StatusCode::NOT_FOUND, "no longer kept".into())) };
    let headers = [(header::CONTENT_TYPE, "application/octet-stream"), (header::X_CONTENT_TYPE_OPTIONS, "nosniff"), (header::CONTENT_DISPOSITION, "attachment"), (header::CACHE_CONTROL, "no-store")];
    Ok((headers, body).into_response())
}

async fn open(State(a): Ctx, Path(id): Path<String>) -> Reply {
    {
        let store = a.store();
        let last = store.events("id = (SELECT id FROM events WHERE session_id = ? ORDER BY ts DESC, id DESC LIMIT 1)", &[&id])?.pop();
        let Some(last) = last else { return Err(Fail(StatusCode::NOT_FOUND, "not found".into())) };
        attention::opened(&store, &id, last.project.as_deref(), now())?;
    }
    Ok(Json(json!({"ok": true})))
}

#[derive(Deserialize)]
struct Note {
    text: String,
}

async fn note(State(a): Ctx, Path(id): Path<String>, Json(n): Json<Note>) -> Reply {
    let text: String = crate::redact::text(n.text.trim()).chars().take(500).collect();
    a.store().set_session(&id, "note", Some(text).filter(|t| !t.is_empty()))?;
    changed(&a, Some(&id))
}

/// Takes an item out of the inbox: work reviewed, or a request that is no longer real.
async fn clear(State(a): Ctx, Path(id): Path<i64>) -> Reply {
    let session = {
        let store = a.store();
        let Some(e) = store.event(id)? else { return Err(Fail(StatusCode::NOT_FOUND, "not found".into())) };
        store.exec("INSERT OR IGNORE INTO cleared VALUES (?, ?)", &[&id, &now()])?;
        attention::acted(&store, &e.session_id, now())?;
        a.requests.recorded(&store, &e.session_id, false)?;
        e.session_id
    };
    a.links.decided();
    changed(&a, Some(&session))
}

/// Passes my answer to the hook that waits for it.
async fn answer(State(a): Ctx, Path(id): Path<i64>, Json(given): Json<adapter::Answer>) -> Reply {
    match requests::answer(&a, id, given, now()).await? {
        Ok(()) => Ok(Json(json!({"ok": true}))),
        Err(Refused::Away(why)) => Err(Fail(StatusCode::CONFLICT, why)),
        Err(Refused::Over) => Err(Fail(StatusCode::CONFLICT, "Your answer was not used: this was already answered, or the agent stopped waiting.".into())),
        Err(Refused::Confirm) => Err(Fail(StatusCode::PRECONDITION_REQUIRED, "This is critical. Confirm it to allow it.".into())),
        Err(Refused::Wrong(why)) => Err(Fail(StatusCode::BAD_REQUEST, format!("Could not answer: {why}."))),
    }
}

#[derive(Deserialize)]
struct Screen {
    cols: u16,
    rows: u16,
}

async fn live(State(a): Ctx, Path(id): Path<String>, Query(s): Query<Screen>, ws: WebSocketUpgrade) -> Response {
    let ws = ws.protocols(["switchboard"]);
    match link::split(&id) {
        (Some(machine), there) => {
            let there = there.to_owned();
            ws.on_upgrade(move |page| hub::terminal(a, machine, there, s.cols, s.rows, page))
        }
        _ => ws.on_upgrade(move |page| terminal::serve(a, id, s.cols, s.rows, page)),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    notify_critical: Option<bool>,
    notify_breaks: Option<bool>,
    break_minutes: Option<u16>,
    review_limit: Option<u16>,
    /// Save every conversation to the archive after each turn.
    archive_all: Option<bool>,
    /// Take everything outside the focus off the map, instead of fading it.
    focus_hides: Option<bool>,
    /// Ask before moving something to the trash.
    confirm_delete: Option<bool>,
    /// Make a project for each new folder, instead of leaving its sessions unsorted.
    auto_projects: Option<bool>,
    /// Any of "project:1", "group:2" and "session:abc". Empty for no focus.
    focus: Option<Vec<String>>,
    /// Hold everything back.
    muted: Option<bool>,
}

async fn settings(State(a): Ctx, Json(s): Json<Settings>) -> Reply {
    if s.focus.iter().flatten().any(|f| f.contains(['\n', '\r']) || Key::parse(f).is_none()) {
        return Err(Fail(StatusCode::BAD_REQUEST, "unknown focus".into()));
    }
    let flag = |b: bool| if b { "1".to_owned() } else { "0".to_owned() };
    let values = [
        ("notify_critical", s.notify_critical.map(flag)),
        ("notify_breaks", s.notify_breaks.map(flag)),
        ("archive_all", s.archive_all.map(flag)),
        ("focus_hides", s.focus_hides.map(flag)),
        ("confirm_delete", s.confirm_delete.map(flag)),
        ("auto_projects", s.auto_projects.map(flag)),
        ("break_minutes", s.break_minutes.map(|n| n.clamp(1, 480).to_string())),
        ("review_limit", s.review_limit.map(|n| n.clamp(1, 100).to_string())),
        ("muted", s.muted.map(flag)),
        ("focus", s.focus.map(|f| f.join("\n"))),
    ];
    for (k, v) in values {
        if let Some(v) = v {
            a.store().set(k, &v)?;
        }
    }
    changed(&a, None)
}

#[derive(Deserialize)]
struct Stats {
    today: i64,
}

#[derive(Deserialize)]
struct Search {
    #[serde(default)]
    q: String,
}

#[derive(Deserialize)]
struct Name {
    key: String,
    /// Empty goes back to the default.
    name: String,
}

#[derive(Deserialize)]
struct Move {
    key: String,
    to: String,
}

/// Tells open pages, or says there was nothing to change.
fn changed_if(a: &App, ok: bool) -> Reply {
    if ok { changed(a, None) } else { Err(Fail(StatusCode::NOT_FOUND, "not found".into())) }
}

fn decided_if(a: &App, ok: bool) -> Reply {
    if ok { decided(a) } else { changed_if(a, false) }
}

fn key(s: &str) -> Result<Key, Fail> {
    Key::parse(s).ok_or_else(|| Fail(StatusCode::BAD_REQUEST, format!("not a project, group or session: {s}")))
}

async fn rename(State(a): Ctx, Json(n): Json<Name>) -> Reply {
    let ok = layout::rename(&a.store(), &key(&n.key)?, &n.name)?;
    changed_if(&a, ok)
}

#[derive(Deserialize)]
struct Description {
    key: String,
    /// Empty removes it.
    text: String,
}

async fn describe(State(a): Ctx, Json(d): Json<Description>) -> Reply {
    let ok = layout::describe(&a.store(), &key(&d.key)?, &d.text)?;
    changed_if(&a, ok)
}

#[derive(Deserialize)]
struct Color {
    key: String,
    /// Empty removes it.
    color: String,
}

async fn color(State(a): Ctx, Json(c): Json<Color>) -> Reply {
    let ok = layout::color(&a.store(), &key(&c.key)?, &c.color)?;
    changed_if(&a, ok)
}

#[derive(Deserialize)]
struct Delete {
    key: String,
}

async fn trash_put(State(a): Ctx, Json(d): Json<Delete>) -> Reply {
    key(&d.key)?;
    let id = trash::put(&a.store(), &d.key, now()).map_err(|e| Fail(StatusCode::CONFLICT, format!("Could not delete it: {e}.")))?;
    let _ = decided(&a);
    Ok(Json(json!({"id": id})))
}

async fn trash_restore(State(a): Ctx, Path(id): Path<i64>) -> Reply {
    let ok = trash::restore(&a.store(), id, now())?;
    decided_if(&a, ok)
}

/// Takes one session out of the trash, whatever it was deleted with.
async fn session_restore(State(a): Ctx, Path(id): Path<String>) -> Reply {
    let ok = trash::restore_one(&a.store(), &id, now())?;
    decided_if(&a, ok)
}

async fn unarchive(State(a): Ctx, Path(id): Path<String>) -> Reply {
    let ok = archive::remove(&a.store(), &id, now())?;
    decided_if(&a, ok)
}

#[derive(Deserialize)]
struct Shown {
    show: layout::Show,
}

/// Pins a session to the map, hides it, or leaves that to its age.
async fn show(State(a): Ctx, Path(id): Path<String>, Json(s): Json<Shown>) -> Reply {
    let ok = layout::show(&a.store(), &id, s.show, now())?;
    changed_if(&a, ok)
}

/// Says too whether the session itself was deleted.
fn archive_get(a: &App, id: i64) -> Reply {
    let store = a.store();
    let mut v = archive::get(&store, id)?;
    if let Some(v) = &mut v
        && let Some(s) = v["session_id"].as_str().map(str::to_owned)
    {
        v["deleted"] = json!(archive::deleted(&store, &s)?);
    }
    found(v)
}

#[derive(Deserialize)]
struct NewProject {
    #[serde(default)]
    name: String,
}

async fn make_project(State(a): Ctx, Json(p): Json<NewProject>) -> Reply {
    let key = layout::make_project(&a.store(), &p.name)?;
    let _ = changed(&a, None);
    Ok(Json(json!({"key": key})))
}

async fn rules_get(State(a): Ctx) -> Reply {
    let rules = a.ingest().rules.list();
    let sets = rulesets(&a.store())?;
    Ok(Json(json!({"rules": rules, "file": a.rules_file.exists(), "sets": sets.names(), "using": sets.name(), "touched": sets.changes().touches_file()})))
}

/// Applies a change to the rules, or says what is wrong with it. The reply can be sent back to undo it.
fn change_rules(a: &App, change: impl FnOnce(&mut Rulesets) -> anyhow::Result<()>) -> Reply {
    let before = a.change_rules(change).map_err(|e| Fail(StatusCode::BAD_REQUEST, format!("Could not change the rules: {e:#}.")))?;
    Ok(Json(json!({"before": before})))
}

async fn ruleset(State(a): Ctx, Json(change): Json<SetChange>) -> Reply {
    let file = a.ingest().rules.file_ids();
    change_rules(&a, |sets| sets.apply(change, file))
}

/// Adds a rule of the user's, or replaces the one with its id.
async fn rule_save(State(a): Ctx, Json(mut own): Json<Own>) -> Reply {
    let short = |s: &str, n| s.trim().chars().take(n).collect::<String>();
    own.why = short(&own.why, 120);
    own.command = own.command.map(|c| short(&c, 300)).filter(|c| !c.is_empty());
    own.file = own.file.map(|f| short(&f, 300)).filter(|f| !f.is_empty());
    if own.why.is_empty() {
        own.why = format!("You asked to be told about {}", own.command.as_ref().or(own.file.as_ref()).map_or("this", String::as_str));
    }
    let taken = a.ingest().rules.file_ids();
    let home = a.home.clone();
    change_rules(&a, |sets| {
        let id = sets.free_id(&taken);
        let c = sets.changes_mut();
        let at = c.own.iter().position(|o| o.id == own.id);
        if at.is_none() {
            own.id = id;
        }
        if let Some(command) = &own.command {
            // The same words must set it off, or the rule would silently do nothing.
            let alone = Changes { own: vec![own.clone()], ..Default::default() };
            let fires = crate::risk::Rules::build("[categories]", &alone, &home)?.try_command(command, &home);
            if !fires.rules.iter().any(|f| f.rule == own.id) {
                anyhow::bail!("this would never match; use one plain command, such as docker system prune");
            }
        }
        c.levels.remove(&own.id);
        match at {
            Some(i) => c.own[i] = own,
            None => c.own.push(own),
        }
        Ok(())
    })
}

async fn rule_delete(State(a): Ctx, Path(id): Path<String>) -> Reply {
    change_rules(&a, |sets| {
        sets.changes_mut().delete(&id);
        Ok(())
    })
}

#[derive(Deserialize)]
struct RuleLevel {
    /// "off", a level, or "standard" for the rule's own.
    level: String,
}

async fn rule_level(State(a): Ctx, Path(id): Path<String>, Json(l): Json<RuleLevel>) -> Reply {
    let level = match l.level.as_str() {
        "standard" => None,
        "off" => Some(None),
        l => Some(Some(Level::parse(l).ok_or_else(|| Fail(StatusCode::BAD_REQUEST, "unknown level".into()))?)),
    };
    if !a.ingest().rules.list().iter().any(|r| r["id"] == id.as_str()) {
        return Err(Fail(StatusCode::NOT_FOUND, "not found".into()));
    }
    change_rules(&a, |sets| {
        let levels = &mut sets.changes_mut().levels;
        match level {
            Some(l) => levels.insert(id, l),
            None => levels.remove(&id),
        };
        Ok(())
    })
}

#[derive(Deserialize)]
struct Try {
    command: String,
}

async fn rule_try(State(a): Ctx, Json(t): Json<Try>) -> Reply {
    found(Some(a.ingest().rules.try_command(&t.command, &a.home)))
}

#[derive(Deserialize)]
struct NewGroup {
    /// The key of the project it goes in.
    project: String,
    sessions: Vec<String>,
    #[serde(default)]
    name: String,
}

async fn gather(State(a): Ctx, Json(g): Json<NewGroup>) -> Reply {
    let moved = layout::gather(&a.store(), &key(&g.project)?, &g.sessions, &g.name).map_err(|e| Fail(StatusCode::CONFLICT, format!("Could not make the group: {e}.")))?;
    let _ = changed(&a, None);
    found(Some(moved))
}

async fn shift(State(a): Ctx, Json(m): Json<Move>) -> Reply {
    let moved = layout::shift(&a.store(), &key(&m.key)?, &m.to).map_err(|e| Fail(StatusCode::CONFLICT, format!("Could not move it: {e}.")))?;
    let _ = changed(&a, None);
    found(Some(moved))
}

#[derive(Deserialize)]
struct Positions {
    #[serde(default)]
    clear: bool,
    at: Vec<layout::Position>,
}

async fn position(State(a): Ctx, Json(p): Json<Positions>) -> Reply {
    let before = layout::position(&a.store(), p.clear, &p.at)?;
    let _ = changed(&a, None);
    Ok(Json(json!({"before": before})))
}

async fn restore(State(a): Ctx, Json(u): Json<layout::Undo>) -> Reply {
    layout::restore(&a.store(), &u).map_err(|_| Fail(StatusCode::CONFLICT, "Could not undo: the group or project is gone.".into()))?;
    changed(&a, None)
}

/// Either a conversation, by session, or something the user wrote or pasted.
#[derive(Deserialize)]
#[serde(untagged)]
enum NewEntry {
    Session { session_id: String },
    Note { title: String, text: String },
}

async fn archive_add(State(a): Ctx, Json(n): Json<NewEntry>) -> Reply {
    let id = match n {
        NewEntry::Session { session_id } => {
            let (app, session) = (a.clone(), session_id.clone());
            let sent = match link::split(&session_id) {
                (Some(machine), there) => Some(ask(&a, machine, Ask::Conversation(there.into())).await?),
                _ => None,
            };
            let saving = tokio::task::spawn_blocking(move || match sent {
                Some(sent) => app.save(&session_id, Conversation { transcript: None, messages: archive::received(&sent) }, false),
                None => app.archive(&session_id, false),
            });
            let id = saving.await??.ok_or_else(|| {
                Fail(StatusCode::CONFLICT, "Could not save: the agent has no transcript for this conversation yet, or has already deleted it.".into())
            })?;
            choices::choose(&a.store(), &session, What::Archive, true, now())?;
            a.links.decided();
            id
        }
        NewEntry::Note { text, .. } if text.trim().is_empty() => return Err(Fail(StatusCode::BAD_REQUEST, "Nothing to save: the text is empty.".into())),
        NewEntry::Note { title, text } => archive::add_note(&a.store(), &title, &text, now())?,
    };
    let _ = changed(&a, None);
    Ok(Json(json!({"id": id})))
}

#[derive(Deserialize)]
struct Title {
    title: String,
}

async fn archive_rename(State(a): Ctx, Path(id): Path<i64>, Json(t): Json<Title>) -> Reply {
    let ok = archive::rename(&a.store(), id, &t.title)?;
    changed_if(&a, ok)
}

async fn archive_delete(State(a): Ctx, Path(id): Path<i64>) -> Reply {
    let ok = archive::delete(&a.store(), id, now())?;
    decided_if(&a, ok)
}

async fn stream(State(a): Ctx) -> impl IntoResponse {
    let events = futures_util::stream::unfold(a.updates.subscribe(), |mut rx| async move {
        let v = match rx.recv().await {
            Ok(v) => v,
            Err(RecvError::Lagged(_)) => json!({"type": "change"}), // the UI refetches everything it shows
            Err(RecvError::Closed) => return None,
        };
        Some((Ok::<_, std::convert::Infallible>(sse::Event::default().data(v.to_string())), rx))
    });
    Sse::new(events).keep_alive(sse::KeepAlive::default())
}
