use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::convert::Infallible;
use std::fs;
use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use axum::extract::{DefaultBodyLimit, Path as AxumPath, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use chrono::Local;
use futures::stream;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::agent::{Policy, ScopedFS, protocol_text, run_agent};
use crate::browser::{BrowserClient, BrowserError};
use crate::config::{Config, DEFAULT_PROJECT, MAX_BODY_BYTES, MAX_SELECTOR_CHARS, default_selectors};
use crate::localfs::{LocalFS, clean_path};
use crate::store::ProjectStore;

const UI_HTML: &str = include_str!("../ui/index.html");

static PROJECT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_.-]{1,64}$").unwrap());
static SIDE_CHAT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^https://(www\.)?muse\.ai/\S+$").unwrap());
static MODEL_PROJECT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^muse:([A-Za-z0-9_.-]{1,64})$").unwrap());
static PREFIX_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)^\s*@([A-Za-z0-9_.-]{1,64})\s+(.*)$").unwrap());
static CWD_PATTERNS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    vec![
        Regex::new(r"Current working directory:\s*([^\r\n]+)").unwrap(),
        Regex::new(r"<cwd>\s*([^<\r\n]+?)\s*</cwd>").unwrap(),
    ]
});

#[derive(Debug, Clone, Serialize)]
pub struct LogEntry {
    pub time: String,
    pub project: String,
    pub status: u16,
    pub duration_ms: u64,
    pub prompt_chars: usize,
    pub stream: bool,
}

pub struct Stats {
    started: Instant,
    keep: usize,
    inner: Mutex<StatsInner>,
}

struct StatsInner {
    total: u64,
    errors: u64,
    entries: VecDeque<LogEntry>,
}

impl Stats {
    pub fn new(keep: usize) -> Self {
        Self {
            started: Instant::now(),
            keep,
            inner: Mutex::new(StatsInner {
                total: 0,
                errors: 0,
                entries: VecDeque::with_capacity(keep),
            }),
        }
    }

    pub fn record(
        &self,
        status: u16,
        duration_ms: u64,
        prompt_chars: usize,
        stream: bool,
        project: &str,
    ) {
        let mut guard = self.inner.lock().unwrap();
        guard.total += 1;
        if status >= 400 {
            guard.errors += 1;
        }
        if guard.entries.len() >= self.keep {
            guard.entries.pop_back();
        }
        guard.entries.push_front(LogEntry {
            time: Local::now().format("%H:%M:%S").to_string(),
            project: project.to_string(),
            status,
            duration_ms,
            prompt_chars,
            stream,
        });
    }

    pub fn summary(&self) -> (u64, u64, u64) {
        let guard = self.inner.lock().unwrap();
        (self.started.elapsed().as_secs(), guard.total, guard.errors)
    }

    pub fn recent(&self) -> Vec<LogEntry> {
        self.inner.lock().unwrap().entries.iter().cloned().collect()
    }
}

struct FolderCache {
    at: Option<Instant>,
    names: Vec<String>,
}

#[derive(Clone)]
pub struct AppState {
    pub cfg: Config,
    pub browser: Arc<dyn BrowserClient>,
    pub store: Arc<ProjectStore>,
    pub stats: Arc<Stats>,
    pub agent: Option<(LocalFS, Policy)>,
    folder_cache: Arc<Mutex<FolderCache>>,
}

impl AppState {
    pub fn new(
        cfg: Config,
        browser: Arc<dyn BrowserClient>,
        store: Arc<ProjectStore>,
        agent: Option<(LocalFS, Policy)>,
    ) -> Self {
        Self {
            cfg,
            browser,
            store,
            stats: Arc::new(Stats::new(200)),
            agent,
            folder_cache: Arc::new(Mutex::new(FolderCache {
                at: None,
                names: Vec::new(),
            })),
        }
    }

    fn folder_projects(&self) -> Vec<String> {
        let Some((fs, _)) = &self.agent else {
            return Vec::new();
        };
        let mut guard = self.folder_cache.lock().unwrap();
        if let Some(at) = guard.at
            && at.elapsed().as_secs() < 15
        {
            return guard.names.clone();
        }
        let names = match fs.list("") {
            Ok(entries) => entries
                .into_iter()
                .filter(|e| e.kind == "dir" && PROJECT_RE.is_match(&e.name))
                .map(|e| e.name)
                .collect(),
            Err(_) => guard.names.clone(),
        };
        guard.at = Some(Instant::now());
        guard.names = names.clone();
        names
    }
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/ui", get(ui))
        .route("/v1/models", get(list_models))
        .route("/v1/chat/completions", post(chat_completions))
        .route("/api/status", get(api_status))
        .route("/api/logs", get(api_logs))
        .route("/api/projects", get(api_projects))
        .route("/api/projects/{id}", put(api_put_project).delete(api_delete_project))
        .route("/api/config", get(api_config))
        .route("/api/selectors", put(api_put_selectors))
        .route("/api/probe", post(api_probe))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .with_state(state)
}

fn error_response(status: StatusCode, message: impl Into<String>, err_type: &str) -> Response {
    (
        status,
        Json(json!({
            "error": {
                "message": message.into(),
                "type": err_type
            }
        })),
    )
        .into_response()
}

fn check_auth(headers: &HeaderMap, expected_key: &str) -> Result<(), Response> {
    let expected = format!("Bearer {expected_key}");
    let provided = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if provided == expected {
        Ok(())
    } else {
        Err(error_response(
            StatusCode::UNAUTHORIZED,
            "Invalid API key.",
            "invalid_api_key",
        ))
    }
}

fn content_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(|p| {
                let obj = p.as_object()?;
                if obj.get("type")?.as_str()? == "text" {
                    obj.get("text")?.as_str().map(str::to_string)
                } else {
                    None
                }
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn find_cwd(messages: &[Value]) -> Option<String> {
    for m in messages {
        let Some(obj) = m.as_object() else { continue };
        let text = content_text(obj.get("content"));
        for pat in CWD_PATTERNS.iter() {
            if let Some(caps) = pat.captures(&text) {
                return Some(caps[1].trim().trim_matches('`').trim().to_string());
            }
        }
    }
    None
}

fn cwd_relative_to_root(cwd: Option<&str>, root: &str) -> Option<String> {
    let cwd = cwd?;
    if cwd.is_empty() || root.is_empty() {
        return None;
    }
    let c = cwd.replace('\\', "/");
    let c = c.trim_end_matches('/');
    let resolved_root = dunce::canonicalize(Path::new(root))
        .unwrap_or_else(|_| Path::new(root).to_path_buf());
    let r = resolved_root.to_string_lossy().replace('\\', "/");
    let r = r.trim_end_matches('/');

    let prefix = format!("{r}/");
    if !c.to_lowercase().starts_with(&prefix.to_lowercase()) {
        return None;
    }
    let rel = &c[prefix.len()..];
    match clean_path(rel) {
        Ok(cleaned) if !cleaned.is_empty() => Some(cleaned),
        _ => None,
    }
}

fn split_project_prefix(messages: &[Value]) -> (Option<String>, Vec<Value>) {
    let mut msgs = messages.to_vec();
    for m in msgs.iter_mut().rev() {
        if let Some(obj) = m.as_object_mut()
            && obj.get("role").and_then(|v| v.as_str()) == Some("user")
        {
            if let Some(content) = obj.get("content").and_then(|v| v.as_str()).map(str::to_string)
                && let Some(caps) = PREFIX_RE.captures(&content)
            {
                let pid = caps[1].to_string();
                let rest = caps[2].to_string();
                obj.insert("content".to_string(), Value::String(rest));
                return (Some(pid), msgs);
            }
            break;
        }
    }
    (None, msgs)
}

fn build_prompt(messages: &[Value]) -> Result<String, String> {
    let latest_user = messages.iter().rev().find(|m| {
        m.as_object()
            .and_then(|o| o.get("role"))
            .and_then(|r| r.as_str())
            == Some("user")
    });
    let Some(user_msg) = latest_user else {
        return Err("'messages' must contain at least one user message".to_string());
    };
    let text = content_text(user_msg.get("content")).trim().to_string();
    if text.is_empty() {
        return Err("the latest user message has no text".to_string());
    }
    Ok(text)
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn completion_object(model: &str, content: &str) -> Value {
    json!({
        "id": format!("chatcmpl-{}", Uuid::new_v4().simple()),
        "object": "chat.completion",
        "created": unix_now(),
        "model": model,
        "choices": [{
            "index": 0,
            "message": { "role": "assistant", "content": content },
            "finish_reason": "stop"
        }]
    })
}

async fn health(State(state): State<AppState>) -> impl IntoResponse {
    let snap = state.browser.snapshot().await;
    Json(json!({
        "status": "ok",
        "browser_ready": snap.ready && snap.start_error.is_none(),
    }))
}

async fn ui() -> impl IntoResponse {
    Html(UI_HTML)
}

async fn list_models(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(resp) = check_auth(&headers, &state.cfg.bridge_key) {
        return resp;
    }
    let mut names: BTreeSet<String> = state.store.all().into_iter().map(|p| p.id).collect();
    for folder in state.folder_projects() {
        names.insert(folder);
    }
    let mut ids = vec![state.cfg.model_name.clone()];
    for name in names {
        ids.push(format!("{}:{name}", state.cfg.model_name));
    }
    let data: Vec<Value> = ids
        .into_iter()
        .map(|id| json!({"id": id, "object": "model", "owned_by": "muse.ai"}))
        .collect();
    Json(json!({"object": "list", "data": data})).into_response()
}

async fn api_status(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(resp) = check_auth(&headers, &state.cfg.bridge_key) {
        return resp;
    }
    let snap = state.browser.snapshot().await;
    let (uptime_s, requests_total, errors_total) = state.stats.summary();
    let file_ops: Vec<String> = state.cfg.file_ops.iter().cloned().collect();
    let files_root = if state.cfg.files_root.is_empty() {
        None
    } else {
        Some(state.cfg.files_root.clone())
    };
    Json(json!({
        "browser_ready": snap.ready && snap.start_error.is_none(),
        "browser_error": snap.start_error,
        "queue_depth": state.browser.queue_depth(),
        "model": state.cfg.model_name,
        "chat_url": state.cfg.chat_url,
        "headless": state.cfg.headless,
        "current_project": snap.current_project,
        "file_ops": file_ops,
        "files_root": files_root,
        "isolation_warning": snap.isolation_warning,
        "uptime_s": uptime_s,
        "requests_total": requests_total,
        "errors_total": errors_total,
    }))
    .into_response()
}

async fn api_logs(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(resp) = check_auth(&headers, &state.cfg.bridge_key) {
        return resp;
    }
    Json(json!({"entries": state.stats.recent()})).into_response()
}

async fn api_projects(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(resp) = check_auth(&headers, &state.cfg.bridge_key) {
        return resp;
    }
    let snap = state.browser.snapshot().await;
    Json(json!({
        "projects": state.store.all(),
        "current": snap.current_project,
    }))
    .into_response()
}

async fn api_config(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(resp) = check_auth(&headers, &state.cfg.bridge_key) {
        return resp;
    }
    let selectors = state.cfg.selectors.read().await.clone();
    let selector_names: Vec<String> = default_selectors().keys().cloned().collect();
    Json(json!({
        "chat_url": state.cfg.chat_url,
        "model_name": state.cfg.model_name,
        "reply_timeout": state.cfg.reply_timeout,
        "settle_seconds": state.cfg.settle_seconds,
        "headless": state.cfg.headless,
        "selectors": selectors,
        "selector_names": selector_names,
    }))
    .into_response()
}

async fn api_put_selectors(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(payload): Json<BTreeMap<String, Value>>,
) -> Response {
    if let Err(resp) = check_auth(&headers, &state.cfg.bridge_key) {
        return resp;
    }
    if payload.is_empty() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "Body must be an object of selector names to CSS selectors.",
            "invalid_request_error",
        );
    }
    let defaults = default_selectors();
    let unknown: Vec<String> = payload
        .keys()
        .filter(|k| !defaults.contains_key(*k))
        .cloned()
        .collect();
    if !unknown.is_empty() {
        return error_response(
            StatusCode::BAD_REQUEST,
            format!("Unknown selector(s): {}", unknown.join(", ")),
            "invalid_request_error",
        );
    }
    let mut updates = BTreeMap::new();
    let mut bad = Vec::new();
    for (k, v) in payload {
        match v.as_str() {
            Some(s) if !s.trim().is_empty() && s.len() <= MAX_SELECTOR_CHARS => {
                updates.insert(k, s.trim().to_string());
            }
            _ => bad.push(k),
        }
    }
    if !bad.is_empty() {
        return error_response(
            StatusCode::BAD_REQUEST,
            format!("Invalid value for: {}", bad.join(", ")),
            "invalid_request_error",
        );
    }

    let mut guard = state.cfg.selectors.write().await;
    let mut merged = guard.clone();
    merged.extend(updates);
    let json_text = format!("{}\n", serde_json::to_string_pretty(&merged).unwrap());
    if let Err(e) = fs::write(&state.cfg.selectors_path, json_text) {
        return error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Failed to write selectors.json: {e}"),
            "server_error",
        );
    }
    *guard = merged.clone();
    Json(json!({"selectors": merged})).into_response()
}

#[derive(Deserialize)]
struct ProjectUpdate {
    folder: Option<Value>,
    url: Option<Value>,
}

async fn api_put_project(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(pid): AxumPath<String>,
    Json(payload): Json<ProjectUpdate>,
) -> Response {
    if let Err(resp) = check_auth(&headers, &state.cfg.bridge_key) {
        return resp;
    }
    if !PROJECT_RE.is_match(&pid) {
        return error_response(
            StatusCode::BAD_REQUEST,
            "Invalid project id.",
            "invalid_request_error",
        );
    }
    if payload.folder.is_none() && payload.url.is_none() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "Body must include \"folder\" and/or \"url\".",
            "invalid_request_error",
        );
    }

    let mut result = serde_json::Map::new();
    result.insert("id".to_string(), Value::String(pid.clone()));

    if let Some(raw_folder) = payload.folder {
        let Some(raw_str) = raw_folder.as_str() else {
            return error_response(
                StatusCode::BAD_REQUEST,
                "folder must be a string.",
                "invalid_request_error",
            );
        };
        let folder = match clean_path(raw_str) {
            Ok(f) => f,
            Err(e) => {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    e.to_string(),
                    "invalid_request_error",
                );
            }
        };
        if folder.is_empty() && pid != DEFAULT_PROJECT {
            return error_response(
                StatusCode::BAD_REQUEST,
                "Only the default project can use the root folder.",
                "invalid_request_error",
            );
        }
        state.store.set_folder(&pid, &folder);
        result.insert("folder".to_string(), Value::String(folder));
    }

    if let Some(raw_url) = payload.url {
        let Some(raw_str) = raw_url.as_str() else {
            return error_response(
                StatusCode::BAD_REQUEST,
                "url must be a muse.ai chat link, e.g. https://muse.ai/thread/<id>.",
                "invalid_request_error",
            );
        };
        let trimmed = raw_str.trim();
        if !SIDE_CHAT_RE.is_match(trimmed) {
            return error_response(
                StatusCode::BAD_REQUEST,
                "url must be a muse.ai chat link, e.g. https://muse.ai/thread/<id>.",
                "invalid_request_error",
            );
        }
        let clean_url = trimmed.trim_end_matches('/').to_string();
        let conflict = state.store.all().into_iter().any(|p| {
            p.id != pid
                && p.entry
                    .url
                    .as_deref()
                    .map(|u| u.trim_end_matches('/') == clean_url)
                    .unwrap_or(false)
        });
        if conflict {
            return error_response(
                StatusCode::CONFLICT,
                "That side chat already belongs to another project.",
                "conflict",
            );
        }
        state.store.set_url(&pid, &clean_url);
        result.insert("url".to_string(), Value::String(clean_url));
    }

    Json(Value::Object(result)).into_response()
}

async fn api_delete_project(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(pid): AxumPath<String>,
) -> Response {
    if let Err(resp) = check_auth(&headers, &state.cfg.bridge_key) {
        return resp;
    }
    if !PROJECT_RE.is_match(&pid) {
        return error_response(
            StatusCode::BAD_REQUEST,
            "Invalid project id.",
            "invalid_request_error",
        );
    }
    if !state.store.delete(&pid) {
        return error_response(
            StatusCode::NOT_FOUND,
            format!("No project '{pid}'."),
            "not_found",
        );
    }
    Json(json!({"deleted": pid})).into_response()
}

async fn api_probe(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(resp) = check_auth(&headers, &state.cfg.bridge_key) {
        return resp;
    }
    let snap = state.browser.snapshot().await;
    if snap.start_error.is_some() {
        return error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "Browser is not running. Run 'login' first.",
            "browser_unavailable",
        );
    }
    match state.browser.inspect().await {
        Ok(report) => Json(report).into_response(),
        Err(BrowserError::Timeout(e)) => error_response(StatusCode::GATEWAY_TIMEOUT, e, "timeout"),
        Err(BrowserError::Unavailable(e)) => {
            error_response(StatusCode::SERVICE_UNAVAILABLE, e, "browser_unavailable")
        }
        Err(BrowserError::Upstream(e)) => error_response(
            StatusCode::BAD_GATEWAY,
            format!("probe failed: {e}"),
            "upstream_error",
        ),
    }
}

fn auto_project(state: &AppState, messages: &[Value]) -> Option<String> {
    let cwd = find_cwd(messages);
    let rel = cwd_relative_to_root(cwd.as_deref(), &state.cfg.files_root)?;
    let base = rel.rsplit('/').next()?;
    if !PROJECT_RE.is_match(base) {
        return None;
    }
    let existing = state.store.get(base);
    let pid = match existing.as_ref().and_then(|e| e.folder.as_deref()) {
        Some(f) if f != rel => rel.replace('/', "-"),
        _ => base.to_string(),
    };
    if !PROJECT_RE.is_match(&pid) {
        return None;
    }
    state.store.touch(&pid);
    if state.store.get(&pid).and_then(|e| e.folder).is_none() {
        state.store.set_folder(&pid, &rel);
    }
    Some(pid)
}

async fn chat_completions(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(payload): Json<Value>,
) -> Response {
    let t0 = Instant::now();
    if let Err(resp) = check_auth(&headers, &state.cfg.bridge_key) {
        state.stats.record(401, t0.elapsed().as_millis() as u64, 0, false, DEFAULT_PROJECT);
        return resp;
    }

    let Some(obj) = payload.as_object() else {
        state.stats.record(400, t0.elapsed().as_millis() as u64, 0, false, DEFAULT_PROJECT);
        return error_response(
            StatusCode::BAD_REQUEST,
            "'messages' must be a list.",
            "invalid_request_error",
        );
    };
    let Some(raw_messages) = obj.get("messages").and_then(|v| v.as_array()) else {
        state.stats.record(400, t0.elapsed().as_millis() as u64, 0, false, DEFAULT_PROJECT);
        return error_response(
            StatusCode::BAD_REQUEST,
            "'messages' must be a list.",
            "invalid_request_error",
        );
    };
    let stream = obj.get("stream").and_then(|v| v.as_bool()).unwrap_or(false);

    let (prefix_pid, messages) = split_project_prefix(raw_messages);
    let auto_pid = auto_project(&state, raw_messages);

    let from_model = obj
        .get("model")
        .and_then(|v| v.as_str())
        .and_then(|m| MODEL_PROJECT_RE.captures(m))
        .map(|c| c[1].to_string());

    let raw_project = headers
        .get("x-project")
        .and_then(|v| v.to_str().ok())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            obj.get("project")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
        .or(from_model)
        .or(prefix_pid)
        .or(auto_pid)
        .unwrap_or_else(|| DEFAULT_PROJECT.to_string());

    if !PROJECT_RE.is_match(&raw_project) {
        state.stats.record(400, t0.elapsed().as_millis() as u64, 0, stream, DEFAULT_PROJECT);
        return error_response(
            StatusCode::BAD_REQUEST,
            "Invalid project id. Use 1-64 letters, digits, '.', '_' or '-'.",
            "invalid_request_error",
        );
    }
    let project = raw_project;

    let prompt = match build_prompt(&messages) {
        Ok(p) => p,
        Err(msg) => {
            state.stats.record(400, t0.elapsed().as_millis() as u64, 0, stream, &project);
            return error_response(StatusCode::BAD_REQUEST, msg, "invalid_request_error");
        }
    };
    let prompt_chars = prompt.chars().count();
    state.store.touch(&project);

    let snap = state.browser.snapshot().await;
    if snap.start_error.is_some() {
        state.stats.record(503, t0.elapsed().as_millis() as u64, prompt_chars, stream, &project);
        return error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "Browser is not running. Run 'login' first.",
            "browser_unavailable",
        );
    }

    let reply_res = match &state.agent {
        None => state.browser.ask(prompt, project.clone()).await,
        Some((fs, policy)) => {
            let folder = state.store.folder_for(&project);
            let scoped = match ScopedFS::new(fs.clone(), &folder) {
                Ok(s) => s,
                Err(e) => {
                    state.stats.record(500, t0.elapsed().as_millis() as u64, prompt_chars, stream, &project);
                    return error_response(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        e.to_string(),
                        "server_error",
                    );
                }
            };
            let first_prompt = format!("{}\n\n{prompt}", protocol_text(&policy.allowed_ops, &folder));
            let browser = Arc::clone(&state.browser);
            let proj = project.clone();
            run_agent(
                first_prompt,
                move |text| {
                    let b = Arc::clone(&browser);
                    let p = proj.clone();
                    async move { b.ask(text, p).await }
                },
                &scoped,
                policy,
                state.cfg.max_tool_steps,
            )
            .await
        }
    };

    let reply = match reply_res {
        Ok(r) => r,
        Err(BrowserError::Timeout(e)) => {
            state.stats.record(504, t0.elapsed().as_millis() as u64, prompt_chars, stream, &project);
            return error_response(StatusCode::GATEWAY_TIMEOUT, e, "timeout");
        }
        Err(BrowserError::Unavailable(e)) => {
            state.stats.record(503, t0.elapsed().as_millis() as u64, prompt_chars, stream, &project);
            return error_response(StatusCode::SERVICE_UNAVAILABLE, e, "browser_unavailable");
        }
        Err(BrowserError::Upstream(e)) => {
            state.stats.record(502, t0.elapsed().as_millis() as u64, prompt_chars, stream, &project);
            return error_response(
                StatusCode::BAD_GATEWAY,
                format!("muse.ai browser error: {e}"),
                "upstream_error",
            );
        }
    };

    state.stats.record(200, t0.elapsed().as_millis() as u64, prompt_chars, stream, &project);

    if stream {
        let id = format!("chatcmpl-{}", Uuid::new_v4().simple());
        let created = unix_now();
        let model = state.cfg.model_name.clone();
        let first = json!({
            "id": id,
            "object": "chat.completion.chunk",
            "created": created,
            "model": model,
            "choices": [{
                "index": 0,
                "delta": { "role": "assistant", "content": reply },
                "finish_reason": Value::Null
            }]
        });
        let last = json!({
            "id": id,
            "object": "chat.completion.chunk",
            "created": created,
            "model": model,
            "choices": [{
                "index": 0,
                "delta": {},
                "finish_reason": "stop"
            }]
        });
        let events = vec![
            Ok::<Event, Infallible>(Event::default().data(first.to_string())),
            Ok(Event::default().data(last.to_string())),
            Ok(Event::default().data("[DONE]")),
        ];
        Sse::new(stream::iter(events))
            .keep_alive(KeepAlive::default())
            .into_response()
    } else {
        Json(completion_object(&state.cfg.model_name, &reply)).into_response()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use tempfile::tempdir;
    use tokio::sync::RwLock;
    use tower::ServiceExt;

    use crate::browser::{BoxFuture, BrowserSnapshot, ProbeReport};

    struct FakeBrowser;

    impl BrowserClient for FakeBrowser {
        fn ask(&self, prompt: String, project: String) -> BoxFuture<'_, Result<String, BrowserError>> {
            Box::pin(async move { Ok(format!("[{project}] echo: {prompt}")) })
        }

        fn inspect(&self) -> BoxFuture<'_, Result<ProbeReport, BrowserError>> {
            Box::pin(async move {
                Ok(ProbeReport {
                    counts: BTreeMap::from([("input".to_string(), 1)]),
                    html_path: "probe.html".to_string(),
                })
            })
        }

        fn snapshot(&self) -> BoxFuture<'_, BrowserSnapshot> {
            Box::pin(async move {
                BrowserSnapshot {
                    ready: true,
                    start_error: None,
                    current_project: Some("default".to_string()),
                    isolation_warning: None,
                }
            })
        }

        fn queue_depth(&self) -> usize {
            0
        }
    }

    fn test_app(dir: &Path) -> Router {
        let cfg = Config {
            bridge_key: "secret-key".to_string(),
            host: "127.0.0.1".to_string(),
            port: 8787,
            chat_url: "https://muse.ai/".to_string(),
            profile_dir: dir.join("profile"),
            headless: true,
            reply_timeout: 10.0,
            settle_seconds: 1.0,
            model_name: "muse".to_string(),
            selectors: Arc::new(RwLock::new(default_selectors())),
            selectors_path: dir.join("selectors.json"),
            projects_path: dir.join("projects.json"),
            files_root: String::new(),
            file_ops: BTreeSet::new(),
            max_tool_steps: 8,
        };
        let store = Arc::new(ProjectStore::load(&cfg.projects_path).unwrap());
        let state = AppState::new(cfg, Arc::new(FakeBrowser), store, None);
        router(state)
    }

    #[tokio::test]
    async fn health_and_auth_and_chat_work() {
        let dir = tempdir().unwrap();
        let app = test_app(dir.path());

        let res = app
            .clone()
            .oneshot(Request::builder().uri("/health").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);

        let unauth = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/v1/models")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

        let chat = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/chat/completions")
                    .header("authorization", "Bearer secret-key")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"messages":[{"role":"user","content":"@pong Halo"}]}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(chat.status(), StatusCode::OK);
        let bytes = chat.into_body().collect().await.unwrap().to_bytes();
        let json: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            json["choices"][0]["message"]["content"],
            "[pong] echo: Halo"
        );
    }
}
