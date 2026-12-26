//! Authenticated mobile snapshots, subscriptions, and guarded actions.

// Rust guideline compliant 2026-10-07

use super::{Host, devices};
use axum::{
    Json, Router,
    extract::{
        DefaultBodyLimit, Path, Query, Request, State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    http::{HeaderMap, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use gvmux_core::{
    chat::{self, Body},
    client::{
        self,
        exe::Program,
        plan::Place,
        process::Cancel,
        wire::{Conversation, valid_session_name},
    },
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio::time::{sleep, timeout};

type Server = Arc<Host>;
type Error = StatusCode;
const INVALID: Error = StatusCode::BAD_REQUEST;
const STALE: Error = StatusCode::CONFLICT;
const BUSY: Error = StatusCode::SERVICE_UNAVAILABLE;
const MAX_REQUEST: usize = 64 * 1024;

pub(super) fn router(host: Server) -> Router {
    Router::new()
        .route("/v1/health", get(|| async { Json(json!({"protocol":"gvmux.mobile.v1"})) }))
        .route("/v1/pair", post(devices::enroll))
        .route("/v1/capabilities", get(|| async {
            Json(json!({"protocol":"gvmux.mobile.v1","features":["sessions","chat","grid","input"]}))
        }))
        .route("/v1/sessions", get(sessions))
        .route("/v1/sessions/{name}/layout",get(layout))
        .route("/v1/agents", get(agents))
        .route("/v1/agents/{id}/conversation",get(history))
        .route("/v1/actions", post(action))
        .route("/v1/events", get(stream))
        .route("/v1/terminal", get(stream))
        .layer(DefaultBodyLimit::max(MAX_REQUEST))
        .layer(middleware::from_fn_with_state(host.clone(),authenticate))
        .with_state(host)
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    headers
        .get("authorization")?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
}

async fn authenticate(State(host): State<Server>, req: Request, next: Next) -> Response {
    if req.headers().contains_key("origin")
        || (!matches!(req.uri().path(), "/v1/pair" | "/v1/health")
            && !bearer(req.headers()).is_some_and(|token| devices::authorized(&host.dir, token)))
    {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let mut response = next.run(req).await;
    response
        .headers_mut()
        .insert("cache-control", "no-store".parse().unwrap());
    response
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Command {
    op: String,
    session: String,
    instance: String,
    revision: u64,
    tab: u64,
    pane: u64,
    text: String,
    identity: String,
    status: String,
    limit: usize,
    history: u16,
}

fn directory(program: &Program) -> Result<Value, Error> {
    let cancel = Cancel::default();
    let inventory = client::inventory(program, &cancel).map_err(|_| BUSY)?;
    let mut rows = Vec::new();
    let mut capacity = 8 * 1024 * 1024;
    for s in inventory
        .sessions
        .into_iter()
        .filter(|s| s.responsive)
        .take(129)
    {
        if let Ok(layout) = client::layout(program, &s.name, &cancel) {
            let row = json!({"name":s.name,"layout":layout});
            let bytes = row.to_string().len() + 1;
            if capacity < bytes || rows.len() == 128 {
                return Err(StatusCode::PAYLOAD_TOO_LARGE);
            }
            capacity -= bytes;
            rows.push(row);
        }
    }
    Ok(json!({"sessions":rows}))
}

fn identity(c: &Conversation) -> String {
    devices::digest(json!([c.kind, c.id, c.path]).to_string().as_bytes())
}

fn conversation(p: &Program, c: &Command) -> Result<Conversation, Error> {
    client::conversation(p, &c.session, &c.instance, c.pane, &Cancel::default())
        .map_err(|_| STALE)?
        .ok_or(STALE)
}

fn messages(p: &Program, c: &Command) -> Result<Value, Error> {
    let agent = conversation(p, c)?;
    Ok(chat_page(
        Some(&agent),
        chat::snapshot(&agent, c.limit > 50),
        c.limit,
    ))
}

fn chat_page(agent: Option<&Conversation>, view: chat::View, limit: usize) -> Value {
    let (Some(agent), chat::View::Open { items, earlier }) = (agent, view) else {
        return json!({"unavailable":true});
    };
    let limit = limit.clamp(1, 500);
    let mut rows = Vec::new();
    let mut remaining = 1024 * 1024;
    for item in items.iter().rev().take(limit) {
        let (role, text, detail) = match &item.body {
            Body::User(s) => ("user", s.clone(), String::new()),
            Body::Agent(s) => ("agent", s.clone(), String::new()),
            Body::Notice(s) => ("notice", s.clone(), String::new()),
            Body::Tool(t) => (
                "tool",
                format!("{} · {}", t.name, t.summary),
                format!("{}\n{}", t.detail, t.output),
            ),
        };
        let size = text.len() + detail.len();
        if size > remaining {
            remaining = 0;
            break;
        }
        remaining -= size;
        rows.push(json!({"id":item.id.to_string(),"role":role,"text":text,"detail":detail}));
    }
    rows.reverse();
    json!({
        "identity":identity(agent), "status":agent.status,
        "earlier":(earlier||rows.len()<items.len()) && limit<500 && remaining>0, "items":rows
    })
}

fn execute(program: &Program, mut data: Value, since: Option<u64>) -> Result<Value, Error> {
    let c: Command = serde_json::from_value(data.clone()).map_err(|_| INVALID)?;
    if c.op == "sessions" {
        return directory(program);
    }
    if !valid_session_name(&c.session) {
        return Err(INVALID);
    }
    if c.op == "layout" {
        return client::layout(program, &c.session, &Cancel::default())
            .map(|layout| json!(layout))
            .map_err(|_| STALE);
    }
    if c.op == "create" {
        return client::create(program, &c.session)
            .map(|()| json!({}))
            .map_err(|_| STALE);
    }
    if c.instance.is_empty() || c.instance.len() > 256 {
        return Err(INVALID);
    }
    if matches!(c.op.as_str(), "grid" | "typing" | "paste" | "key" | "focus")
        && !data["revision"].is_u64()
    {
        return Err(INVALID);
    }
    if c.op != "tab" && c.pane == 0 {
        return Err(INVALID);
    }
    let result = match c.op.as_str() {
        "chat" => return messages(program, &c),
        "tab" => client::new_tab(program, &c.session, &c.instance),
        "focus" => client::go_to(
            program,
            &c.session,
            &c.instance,
            c.revision,
            Place::Pane {
                tab: c.tab,
                pane: c.pane,
            },
        ),
        "prompt" => {
            let agent = conversation(program, &c)?;
            if c.identity != identity(&agent)
                || agent.status.wire() != Some(&c.status)
                || c.text.trim().is_empty()
            {
                return Err(STALE);
            }
            client::reply(program, &c.session, &c.instance, c.pane, &agent, &c.text)
        }
        "grid" | "typing" | "paste" | "key" => {
            let op = if c.op == "grid" {
                client::PaneOperation::Grid {
                    since,
                    history: (c.history > 0).then_some(c.history),
                }
            } else {
                for field in ["session", "instance", "revision", "tab", "pane"] {
                    data.as_object_mut().ok_or(INVALID)?.remove(field);
                }
                serde_json::from_value(data).map_err(|_| INVALID)?
            };
            let grid = client::operate(program, &c.session, &c.instance, c.revision, c.pane, op)
                .map_err(|_| STALE)?;
            if c.op == "grid" {
                return Ok(compact(&grid));
            }
            Ok(())
        }
        _ => return Err(INVALID),
    };
    result.map(|()| json!({"ok":true})).map_err(|_| STALE)
}

// Group cells into style runs. A delta carries its own palette.
fn compact(grid: &Value) -> Value {
    let mut rows = Vec::new();
    for row in grid["rows"].as_array().into_iter().flatten() {
        let mut spans = Vec::new();
        let mut text = String::new();
        let mut previous = None;
        for (column, cell) in row["cells"].as_array().into_iter().flatten().enumerate() {
            let style = cell["style"].as_u64().unwrap_or(0);
            let cursor = grid["cursor"]["visible"] == true
                && grid["cursor"]["line"] == row["grid_line"]
                && grid["cursor"]["column"] == column;
            if previous != Some((style, cursor)) {
                if let Some((s, c)) = previous {
                    spans.push(json!([s, c, text]));
                }
                text.clear();
                previous = Some((style, cursor));
            }
            let value = cell["text"].as_str().unwrap_or("");
            text.push_str(if value == "\t" { " " } else { value });
        }
        if let Some((s, c)) = previous {
            spans.push(json!([s, c, text]));
        }
        rows.push(json!({"index":row["grid_line"],"spans":spans}));
    }
    json!({"rows":rows,"full":grid["full"],"sequence":grid["screen_sequence"],"history":grid["history_size"],"styles":grid["styles"]})
}

async fn run(host: &Server, data: Value, since: Option<u64>) -> Result<Value, Error> {
    let pool = if data["op"] == "grid" {
        &host.screens
    } else {
        &host.jobs
    };
    let slot = pool.clone().try_acquire_owned().map_err(|_| BUSY)?;
    let program = host.program.clone();
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        execute(&program, data, since)
    })
    .await
    .map_err(|_| BUSY)?
}

async fn sessions(State(host): State<Server>) -> Result<Json<Value>, Error> {
    run(&host, json!({"op":"sessions"}), None).await.map(Json)
}

async fn layout(
    State(host): State<Server>,
    Path(name): Path<String>,
) -> Result<Json<Value>, Error> {
    run(&host, json!({"op":"layout","session":name}), None)
        .await
        .map(Json)
}

async fn agents(State(host): State<Server>) -> Result<Json<Value>, Error> {
    let directory = run(&host, json!({"op":"sessions"}), None).await?;
    let mut rows = Vec::new();
    for session in directory["sessions"].as_array().into_iter().flatten() {
        let layout = &session["layout"];
        for tab in layout["tabs"].as_array().into_iter().flatten() {
            for pane in tab["panes"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|p| !p["agent"].is_null())
            {
                let id = hex::encode(
                    json!([session["name"], layout["instance"], pane["id"]]).to_string(),
                );
                rows.push(json!({"id":id,"session":session["name"],"instance":layout["instance"],"tab":tab["id"],"pane":pane["id"],"agent":pane["agent"]}));
            }
        }
    }
    Ok(Json(json!({"agents":rows})))
}

#[derive(Deserialize)]
struct Page {
    limit: Option<usize>,
}

async fn history(
    State(host): State<Server>,
    Path(id): Path<String>,
    Query(page): Query<Page>,
) -> Result<Json<Value>, Error> {
    if id.len() > 2048 {
        return Err(INVALID);
    }
    let (session, instance, pane): (String, String, u64) =
        serde_json::from_slice(&hex::decode(id).map_err(|_| INVALID)?).map_err(|_| INVALID)?;
    let command = json!({"op":"chat","session":session,"instance":instance,"pane":pane,"limit":page.limit.unwrap_or(50)});
    run(&host, command, None).await.map(Json)
}

async fn action(State(host): State<Server>, Json(data): Json<Value>) -> Result<Json<Value>, Error> {
    run(&host, data, None).await.map(Json)
}

async fn stream(
    State(host): State<Server>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Result<Response, Error> {
    let token = bearer(&headers).ok_or(INVALID)?.to_owned();
    let slot = host
        .connections
        .clone()
        .try_acquire_owned()
        .map_err(|_| BUSY)?;
    Ok(ws
        .max_message_size(MAX_REQUEST)
        .max_frame_size(MAX_REQUEST)
        .on_upgrade(move |socket| async move {
            let _slot = slot;
            let _ = feed(socket, host, token).await;
        })
        .into_response())
}

async fn feed(mut socket: WebSocket, host: Server, token: String) -> Option<()> {
    let Message::Text(first) = timeout(Duration::from_secs(5), socket.recv())
        .await
        .ok()??
        .ok()?
    else {
        return None;
    };
    let request: Value = serde_json::from_str(&first).ok()?;
    let delay = match request["op"].as_str()? {
        "sessions" => 2000,
        "chat" => {
            return follow_chat(socket, host, token, serde_json::from_value(request).ok()?).await;
        }
        "grid" if request.get("history").is_none() => 200,
        _ => return None,
    };
    let mut since = None;
    let mut last = String::new();
    loop {
        if !devices::authorized(&host.dir, &token) {
            return None;
        }
        let data = run(&host, request.clone(), since).await.ok()?;
        since = data["sequence"].as_u64();
        let encoded = data.to_string();
        if encoded.len() > 8 * 1024 * 1024 || !devices::authorized(&host.dir, &token) {
            return None;
        }
        if encoded != last {
            timeout(
                Duration::from_secs(5),
                socket.send(Message::Text(encoded.clone().into())),
            )
            .await
            .ok()?
            .ok()?;
            last = encoded;
        }
        tokio::select! {
            _=sleep(Duration::from_millis(delay))=>{},
            msg=socket.recv()=>if !matches!(msg,Some(Ok(Message::Ping(_)|Message::Pong(_)))){return None;}
        }
    }
}

// Keep only the latest complete view when the device is slow. Each update
// contains all visible messages and the identity used to guard a reply.
async fn follow_chat(
    mut socket: WebSocket,
    host: Server,
    token: String,
    request: Command,
) -> Option<()> {
    if !valid_session_name(&request.session)
        || request.instance.is_empty()
        || request.instance.len() > 256
    {
        return None;
    }
    let (tx, mut rx) = tokio::sync::watch::channel(String::new());
    let limit = request.limit.clamp(1, 500);
    let follower = chat::Follower::start_identified(
        host.program.clone(),
        request.session.clone(),
        request.instance,
        request.pane,
        move |agent, update| {
            tx.send_replace(chat_page(agent, update.view, limit).to_string());
        },
    );
    if limit > 50 {
        follower.earlier();
    }
    if limit > 200 {
        follower.earlier();
    }
    let (signal, mut changed) = tokio::sync::mpsc::channel(1);
    let _events = client::stream::subscribe(host.program.clone(), &request.session, move |event| {
        if matches!(
            event,
            client::stream::Event::Changed { agent: true, .. } | client::stream::Event::Ended
        ) {
            let _ = signal.try_send(());
        }
    });
    loop {
        if !devices::authorized(&host.dir, &token) {
            return None;
        }
        tokio::select! {
            _=sleep(Duration::from_secs(1))=>{},
            Some(())=changed.recv()=>follower.identify(),
            msg=socket.recv()=>if !matches!(msg,Some(Ok(Message::Ping(_)|Message::Pong(_)))){return None;},
            result=rx.changed()=>{
                result.ok()?;
                let data=rx.borrow_and_update().clone();
                if data.len()>8*1024*1024 || !devices::authorized(&host.dir,&token){return None;}
                timeout(Duration::from_secs(5),socket.send(Message::Text(data.into()))).await.ok()?.ok()?;
            }
        }
    }
}
