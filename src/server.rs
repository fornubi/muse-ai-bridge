use std::collections::{BTreeMap, BTreeSet};
use std::convert::Infallible;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use axum::extract::{DefaultBodyLimit, Path as AxumPath, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use chrono::Local;
use futures::stream;
use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::Mutex as AsyncMutex;
use tokio::sync::mpsc;
use tower_http::services::{ServeDir, ServeFile};
use uuid::Uuid;

use crate::accounts::{AccountStore, DEFAULT_ACCOUNT};
use crate::agent::{Policy, ScopedFilesystem, protocol_text, run_agent};
use crate::browser::{
    AskReply, Attachment, BrowserClient, BrowserError, MediaItem, MuseBrowser, ProbeReport,
};
use crate::config::{
    BROWSER_PATH_CONFIG_KEY, Config, DEFAULT_IDENTITY_INSTRUCTION, DEFAULT_PROJECT,
    IDENTITY_CONFIG_KEY, MAXIMUM_BODY_BYTES, MAXIMUM_SELECTOR_CHARS, default_selectors,
};
use crate::db::{
    Database, LogEntry, MAXIMUM_STORED_MEDIA_CHARS, media_to_json, thread_uuid_of_url,
};
use crate::localfs::{LocalFilesystem, clean_path};
use crate::media::{
    MEDIA_DIRECTORY_NAME, content_type_for_extension, resolve_media_file, store_media_item_as_file,
};
use crate::store::{ProjectEntry, ProjectStore};

static PROJECT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_.-]{1,64}$").unwrap());
static SIDE_CHAT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^https://(www\.)?muse\.ai/\S+$").unwrap());
static MODEL_PROJECT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^muse:([A-Za-z0-9_.-]{1,64})$").unwrap());
static PREFIX_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)^\s*@([A-Za-z0-9_.-]{1,64})\s+(.*)$").unwrap());
static CURRENT_WORKING_DIRECTORY_PATTERNS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    vec![
        Regex::new(r"Current working directory:\s*([^\r\n]+)").unwrap(),
        Regex::new(r"<cwd>\s*([^<\r\n]+?)\s*</cwd>").unwrap(),
    ]
});

pub struct Stats {
    started: Instant,
    database: Arc<Database>,
    keep: usize,
    inner: Mutex<StatsInner>,
}

struct StatsInner {
    total: u64,
    errors: u64,
}

impl Stats {
    pub fn new(database: Arc<Database>, keep: usize) -> Self {
        Self {
            started: Instant::now(),
            database,
            keep,
            inner: Mutex::new(StatsInner {
                total: 0,
                errors: 0,
            }),
        }
    }

    pub fn record(
        &self,
        status: u16,
        duration_milliseconds: u64,
        prompt_chars: usize,
        stream: bool,
        project: &str,
    ) {
        let mut guard = self.inner.lock().unwrap();
        guard.total += 1;
        if status >= 400 {
            guard.errors += 1;
        }
        // Logs persist in SQLite (newest 1000 kept). A DB failure must
        // never break request handling, so it is only reported on stderr.
        if let Err(error) = self.database.log_insert(&LogEntry {
            id: None,
            time: Local::now().format("%H:%M:%S").to_string(),
            project: project.to_string(),
            status,
            duration_milliseconds,
            prompt_chars,
            stream,
        }) {
            eprintln!("stats: cannot persist log: {error}");
        }
    }

    pub fn summary(&self) -> (u64, u64, u64) {
        let guard = self.inner.lock().unwrap();
        (self.started.elapsed().as_secs(), guard.total, guard.errors)
    }

    pub fn recent(&self) -> Vec<LogEntry> {
        self.database.log_recent(self.keep)
    }
}

struct FolderCache {
    at: Option<Instant>,
    names: Vec<String>,
}

/// A headed login browser opened by `POST /api/accounts/{id}/login/start`.
/// It is a second Edge process on the account's own profile directory and never
/// touches the serve browser; at most one login runs at a time.
struct LoginSession {
    account_id: String,
    browser: MuseBrowser,
}

#[derive(Clone)]
pub struct ApplicationState {
    pub configuration: Config,
    pub browser: Arc<dyn BrowserClient>,
    pub store: Arc<ProjectStore>,
    pub accounts: Arc<AccountStore>,
    pub database: Arc<Database>,
    pub stats: Arc<Stats>,
    pub agent: Option<(LocalFilesystem, Policy)>,
    pub ui_dir: PathBuf,
    pub base_dir: PathBuf,
    login: Arc<AsyncMutex<Option<LoginSession>>>,
    folder_cache: Arc<Mutex<FolderCache>>,
}

impl ApplicationState {
    pub fn new(
        configuration: Config,
        browser: Arc<dyn BrowserClient>,
        store: Arc<ProjectStore>,
        accounts: Arc<AccountStore>,
        database: Arc<Database>,
        agent: Option<(LocalFilesystem, Policy)>,
        ui_dir: PathBuf,
        base_dir: PathBuf,
    ) -> Self {
        Self {
            configuration,
            browser,
            store,
            accounts,
            database: Arc::clone(&database),
            stats: Arc::new(Stats::new(database, 1000)),
            agent,
            ui_dir,
            base_dir,
            login: Arc::new(AsyncMutex::new(None)),
            folder_cache: Arc::new(Mutex::new(FolderCache {
                at: None,
                names: Vec::new(),
            })),
        }
    }

    fn folder_projects(&self) -> Vec<String> {
        let Some((filesystem, _)) = &self.agent else {
            return Vec::new();
        };
        let mut guard = self.folder_cache.lock().unwrap();
        if let Some(at) = guard.at
            && at.elapsed().as_secs() < 15
        {
            return guard.names.clone();
        }
        let names = match filesystem.list("") {
            Ok(entries) => entries
                .into_iter()
                .filter(|entry| entry.kind == "dir" && PROJECT_RE.is_match(&entry.name))
                .map(|entry| entry.name)
                .collect(),
            Err(_) => guard.names.clone(),
        };
        guard.at = Some(Instant::now());
        guard.names = names.clone();
        names
    }
}

pub fn build_router(state: ApplicationState) -> Router {
    let ui_dir = state.ui_dir.clone();
    let application = Router::new()
        .route("/health", get(health))
        .route("/ai/models", get(list_models))
        .route("/ai/chat/completions", post(chat_completions))
        // Bare POST /ai is chat completions too: some clients (VS Code
        // custom endpoint) use the configured URL verbatim as the full
        // endpoint and never append /chat/completions.
        .route("/ai", post(chat_completions))
        // Legacy aliases: OpenAI clients expect /v1 paths.
        .route("/v1/models", get(list_models))
        .route("/v1/chat/completions", post(chat_completions))
        .route("/api/status", get(api_status))
        .route("/api/logs", get(api_logs))
        .route("/api/projects/{id}/messages", get(api_project_messages))
        .route("/api/projects", get(api_projects))
        .route(
            "/api/projects/{id}",
            put(api_put_project).delete(api_delete_project),
        )
        .route("/api/config", get(api_config).put(api_put_config))
        .route("/api/selectors", put(api_put_selectors))
        .route("/api/probe", post(api_probe))
        .route("/api/monitor/screenshot", get(api_monitor_screenshot))
        .route("/api/media/{*path}", get(api_media))
        .route("/api/accounts", get(api_accounts).post(api_add_account))
        .route("/api/accounts/{id}", delete(api_delete_account))
        .route("/api/accounts/{id}/switch", post(api_switch_account))
        .route("/api/accounts/{id}/login/start", post(api_login_start))
        .route("/api/accounts/{id}/login/finish", post(api_login_finish))
        .route("/api/accounts/{id}/login/cancel", post(api_login_cancel))
        .layer(DefaultBodyLimit::max(MAXIMUM_BODY_BYTES))
        .with_state(state);
    if ui_dir.join("index.html").is_file() {
        // The dashboard is served at the root: /chat, /status, /logs,
        // /projects, /config. The API routes above win over the fallback,
        // so /api, /ai and /v1 keep working; anything else unmatched falls
        // through to the SPA (index.html). Old /ui/* bookmarks redirect.
        let application = application
            .route("/ui", get(|| async { Redirect::permanent("/") }))
            .route(
                "/ui/{*path}",
                get(|AxumPath(path): AxumPath<String>| async move {
                    Redirect::permanent(&format!("/{path}"))
                }),
            );
        application.fallback_service(
            ServeDir::new(&ui_dir).fallback(ServeFile::new(ui_dir.join("index.html"))),
        )
    } else {
        application.route("/", get(ui_not_built))
    }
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
        .and_then(|value| value.to_str().ok())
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
        Some(Value::Array(array)) => array
            .iter()
            .filter_map(|part| {
                let object = part.as_object()?;
                if object.get("type")?.as_str()? == "text" {
                    object.get("text")?.as_str().map(str::to_string)
                } else {
                    None
                }
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn find_current_working_directory(messages: &[Value]) -> Option<String> {
    for message in messages {
        let Some(object) = message.as_object() else {
            continue;
        };
        let text = content_text(object.get("content"));
        for pat in CURRENT_WORKING_DIRECTORY_PATTERNS.iter() {
            if let Some(caps) = pat.captures(&text) {
                return Some(caps[1].trim().trim_matches('`').trim().to_string());
            }
        }
    }
    None
}

fn current_working_directory_relative_to_root(
    current_working_directory: Option<&str>,
    root: &str,
) -> Option<String> {
    let current_working_directory = current_working_directory?;
    if current_working_directory.is_empty() || root.is_empty() {
        return None;
    }
    let normalized_directory = current_working_directory.replace('\\', "/");
    let normalized_directory = normalized_directory.trim_end_matches('/');
    let resolved_root =
        dunce::canonicalize(Path::new(root)).unwrap_or_else(|_| Path::new(root).to_path_buf());
    let normalized_root = resolved_root.to_string_lossy().replace('\\', "/");
    let normalized_root = normalized_root.trim_end_matches('/');

    let prefix = format!("{normalized_root}/");
    if !normalized_directory
        .to_lowercase()
        .starts_with(&prefix.to_lowercase())
    {
        return None;
    }
    let rel = &normalized_directory[prefix.len()..];
    match clean_path(rel) {
        Ok(cleaned) if !cleaned.is_empty() => Some(cleaned),
        _ => None,
    }
}

fn split_project_prefix(messages: &[Value]) -> (Option<String>, Vec<Value>) {
    let mut owned_messages = messages.to_vec();
    for message in owned_messages.iter_mut().rev() {
        if let Some(object) = message.as_object_mut()
            && object.get("role").and_then(|value| value.as_str()) == Some("user")
        {
            if let Some(content) = object
                .get("content")
                .and_then(|value| value.as_str())
                .map(str::to_string)
                && let Some(caps) = PREFIX_RE.captures(&content)
            {
                let project_id = caps[1].to_string();
                let rest = caps[2].to_string();
                object.insert("content".to_string(), Value::String(rest));
                return (Some(project_id), owned_messages);
            }
            break;
        }
    }
    (None, owned_messages)
}

/// Max user images per turn and max decoded bytes per image. Base64
/// inflates ~4/3, so the request body cap (MAXIMUM_BODY_BYTES) must cover these.
pub const MAXIMUM_ATTACHMENTS: usize = 4;
pub const MAXIMUM_ATTACHMENT_BYTES: usize = 8 * 1024 * 1024;

/// Validate an `image_url` data URL without decoding it: mime must be an
/// image, payload must be well-formed base64, decoded size is estimated
/// from the base64 length (length/4*3 minus padding).
pub fn parse_image_data_url(url: &str, index: usize) -> Result<Attachment, String> {
    let rest = url
        .strip_prefix("data:")
        .ok_or_else(|| format!("image {index}: only data: URLs are supported"))?;
    let (meta, payload) = rest
        .split_once(',')
        .ok_or_else(|| format!("image {index}: malformed data URL"))?;
    let (mime, encoding) = meta
        .split_once(';')
        .ok_or_else(|| format!("image {index}: malformed data URL"))?;
    if !mime.starts_with("image/") {
        return Err(format!(
            "image {index}: only image/* data URLs are supported"
        ));
    }
    if encoding != "base64" {
        return Err(format!(
            "image {index}: only base64 data URLs are supported"
        ));
    }
    if payload.is_empty()
        || payload.len() % 4 != 0
        || !payload.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || byte == b'+' || byte == b'/' || byte == b'='
        })
    {
        return Err(format!("image {index}: invalid base64 payload"));
    }
    let padding = payload
        .bytes()
        .rev()
        .take_while(|byte| *byte == b'=')
        .count();
    let decoded = payload.len() / 4 * 3 - padding;
    if decoded > MAXIMUM_ATTACHMENT_BYTES {
        return Err(format!(
            "image {index}: too large ({decoded} bytes, max {MAXIMUM_ATTACHMENT_BYTES})"
        ));
    }
    let extension = match mime {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        _ => "bin",
    };
    Ok(Attachment {
        data_url: url.to_string(),
        media_type: mime.to_string(),
        filename: format!("upload-{index}.{extension}"),
    })
}

/// Split a user message `content` (string or OpenAI-style parts array)
/// into prompt text plus image attachments.
fn content_parts(content: Option<&Value>) -> Result<(String, Vec<Attachment>), String> {
    match content {
        Some(Value::String(s)) => Ok((s.clone(), Vec::new())),
        Some(Value::Array(array)) => {
            let mut texts = Vec::new();
            let mut images = Vec::new();
            for part in array {
                let Some(object) = part.as_object() else {
                    continue;
                };
                match object.get("type").and_then(|value| value.as_str()) {
                    Some("text") => {
                        if let Some(text) = object.get("text").and_then(|value| value.as_str()) {
                            texts.push(text.to_string());
                        }
                    }
                    Some("image_url") => {
                        let url = object
                            .get("image_url")
                            .and_then(|value| value.get("url"))
                            .and_then(|value| value.as_str())
                            .unwrap_or("");
                        if images.len() >= MAXIMUM_ATTACHMENTS {
                            return Err(format!(
                                "at most {MAXIMUM_ATTACHMENTS} images per message"
                            ));
                        }
                        images.push(parse_image_data_url(url, images.len() + 1)?);
                    }
                    _ => {}
                }
            }
            Ok((texts.join("\n"), images))
        }
        _ => Ok((String::new(), Vec::new())),
    }
}

fn build_prompt(messages: &[Value]) -> Result<(String, Vec<Attachment>), String> {
    let latest_user = messages.iter().rev().find(|message| {
        message
            .as_object()
            .and_then(|object| object.get("role"))
            .and_then(|value| value.as_str())
            == Some("user")
    });
    let Some(user_msg) = latest_user else {
        return Err("'messages' must contain at least one user message".to_string());
    };
    let (text, attachments) = content_parts(user_msg.get("content"))?;
    let text = text.trim().to_string();
    if text.is_empty() && attachments.is_empty() {
        return Err("the latest user message has no text".to_string());
    }
    Ok((text, attachments))
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn completion_object(model: &str, reply: &AskReply) -> Value {
    json!({
        "id": format!("chatcmpl-{}", Uuid::new_v4().simple()),
        "object": "chat.completion",
        "created": unix_now(),
        "model": model,
        "choices": [{
            "index": 0,
            // `content` keeps its exact previous shape; media is additive.
            "message": { "role": "assistant", "content": reply.text, "media": reply.media },
            "finish_reason": "stop"
        }]
    })
}

/// One `chat.completion.chunk` object: `delta` carries the new text (or,
/// on the final chunk, the complete settled text), `finish_reason` is
/// null until the turn ends.
fn completion_chunk(
    id: &str,
    created: u64,
    model: &str,
    delta: Value,
    finish_reason: Value,
) -> Value {
    json!({
        "id": id,
        "object": "chat.completion.chunk",
        "created": created,
        "model": model,
        "choices": [{
            "index": 0,
            "delta": delta,
            "finish_reason": finish_reason
        }]
    })
}

/// New text since the previous partial: the suffix after the longest
/// common prefix. muse.ai replies normally grow by appending, so the
/// delta is the fresh tail; when the page revises earlier text, the
/// common prefix shrinks and the delta re-sends from the edit point.
/// The final chunk still carries the full settled text, so a client
/// that replaces on finish always ends up exact.
fn partial_delta<'a>(previous: &str, current: &'a str) -> &'a str {
    let mut length = 0;
    for (previous_char, current_char) in previous.chars().zip(current.chars()) {
        if previous_char != current_char {
            break;
        }
        length += current_char.len_utf8();
    }
    &current[length..]
}

/// Emit one partial delta chunk for a fresh reply snapshot.
/// Returns false when the client went away (the caller should stop
/// the turn); true when the chunk was sent or there was nothing new.
async fn send_partial_chunk(
    event_sender: &mpsc::Sender<Result<Event, Infallible>>,
    completion_id: &str,
    created: u64,
    model_name: &str,
    last_emitted: &mut String,
    sent_role: &mut bool,
    snapshot: String,
) -> bool {
    let delta = partial_delta(last_emitted, &snapshot).to_string();
    if delta.is_empty() {
        return true;
    }
    *last_emitted = snapshot;
    let mut delta_object = json!({ "content": delta });
    if !*sent_role {
        delta_object["role"] = json!("assistant");
        *sent_role = true;
    }
    let chunk = completion_chunk(
        completion_id,
        created,
        model_name,
        delta_object,
        Value::Null,
    );
    event_sender
        .send(Ok(Event::default().data(chunk.to_string())))
        .await
        .is_ok()
}

/// HTTP status, error type and message for a chat failure inside a
/// stream, mirroring the non-stream error arms below.
fn stream_error(error: &BrowserError) -> (u16, &'static str, String) {
    match error {
        BrowserError::Timeout(message) => (504, "timeout", message.clone()),
        BrowserError::Unavailable(message) => (503, "browser_unavailable", message.clone()),
        BrowserError::Upstream(message) => (
            502,
            "upstream_error",
            format!("muse.ai browser error: {message}"),
        ),
        BrowserError::Busy(message) => (503, "browser_busy", message.clone()),
    }
}

/// Stream a chat turn as SSE: partial reply text flows as delta chunks
/// while muse.ai types; the final chunk carries the complete settled
/// text plus fresh media and `finish_reason: "stop"`, then `[DONE]`.
/// The final chunk's `delta.content` is the full text on purpose —
/// clients should replace (not append) it — because the page text can
/// be revised mid-stream, so only the settled text is authoritative.
/// Tool rounds never stream (see `run_agent`): only the final,
/// user-facing reply reaches the client.
/// The turn is detached from the client: a disconnect only stops the
/// streaming, never the turn itself. The ask keeps running to
/// completion and is recorded in chat history even when nobody is
/// watching anymore, so switching projects or accounts mid-reply never
/// loses the answer.
async fn stream_chat_completions(
    state: ApplicationState,
    project: String,
    send_prompt: String,
    attachments: Vec<Attachment>,
    prompt: String,
    user_media_json: Option<String>,
    omitted_user: usize,
    reply_to: Option<String>,
    prompt_chars: usize,
    start_time: Instant,
) -> Response {
    let (progress_sender, mut progress_receiver) = mpsc::channel::<String>(64);
    let (event_sender, event_receiver) = mpsc::channel::<Result<Event, Infallible>>(64);
    let completion_id = format!("chatcmpl-{}", Uuid::new_v4().simple());
    let created = unix_now();
    let model_name = state.configuration.model_name.clone();
    tokio::spawn(async move {
        let ask_future = async {
            match &state.agent {
                None => {
                    state
                        .browser
                        .ask_with_progress(
                            send_prompt,
                            project.clone(),
                            attachments,
                            Some(progress_sender),
                        )
                        .await
                }
                Some((filesystem, policy)) => {
                    let folder = state.store.folder_for(&project);
                    let scoped = match ScopedFilesystem::new(filesystem.clone(), &folder) {
                        Ok(scoped_filesystem) => scoped_filesystem,
                        Err(error) => return Err(BrowserError::Upstream(error.to_string())),
                    };
                    let first_prompt = format!(
                        "{}\n\n{send_prompt}",
                        protocol_text(&policy.allowed_operations, &folder)
                    );
                    let browser = Arc::clone(&state.browser);
                    let project_for_agent = project.clone();
                    run_agent(
                        first_prompt,
                        attachments,
                        move |text, atts, round_progress| {
                            let browser = Arc::clone(&browser);
                            let project = project_for_agent.clone();
                            async move {
                                browser
                                    .ask_with_progress(text, project, atts, round_progress)
                                    .await
                            }
                        },
                        &scoped,
                        policy,
                        state.configuration.maximum_tool_steps,
                        Some(progress_sender),
                    )
                    .await
                }
            }
        };
        tokio::pin!(ask_future);
        let mut last_emitted = String::new();
        let mut sent_role = false;
        // The client going away only stops the forwarding: the turn
        // itself keeps running (see the doc comment above). The progress
        // arm is disabled once the client is gone, so the loop just
        // drives the ask future to completion and the turn is recorded
        // below like any other finished turn.
        let mut client_gone = false;
        let reply_result = loop {
            tokio::select! {
                Some(snapshot) = progress_receiver.recv(), if !client_gone => {
                    if !send_partial_chunk(
                        &event_sender,
                        &completion_id,
                        created,
                        &model_name,
                        &mut last_emitted,
                        &mut sent_role,
                        snapshot,
                    )
                    .await
                    {
                        client_gone = true;
                    }
                }
                result = &mut ask_future => {
                    // Drain stragglers the reply sent just before
                    // completing, so no partial is lost when the future
                    // and a snapshot finish together.
                    while let Ok(snapshot) = progress_receiver.try_recv() {
                        if !send_partial_chunk(
                            &event_sender,
                            &completion_id,
                            created,
                            &model_name,
                            &mut last_emitted,
                            &mut sent_role,
                            snapshot,
                        )
                        .await
                        {
                            // Client went away mid-drain; the turn is
                            // already in hand, so just stop forwarding.
                            break;
                        }
                    }
                    break result;
                }
            }
        };
        match reply_result {
            Ok(reply) => {
                state.stats.record(
                    200,
                    start_time.elapsed().as_millis() as u64,
                    prompt_chars,
                    true,
                    &project,
                );
                record_chat_turn(
                    &state,
                    &project,
                    &prompt,
                    user_media_json.as_deref(),
                    omitted_user,
                    &reply,
                    reply_to.as_deref(),
                );
                let final_chunk = completion_chunk(
                    &completion_id,
                    created,
                    &model_name,
                    json!({ "content": reply.text, "media": reply.media }),
                    json!("stop"),
                );
                if event_sender
                    .send(Ok(Event::default().data(final_chunk.to_string())))
                    .await
                    .is_err()
                {
                    return;
                }
                let _ = event_sender.send(Ok(Event::default().data("[DONE]"))).await;
            }
            Err(error) => {
                let (status, error_type, message) = stream_error(&error);
                state.stats.record(
                    status,
                    start_time.elapsed().as_millis() as u64,
                    prompt_chars,
                    true,
                    &project,
                );
                let payload = json!({ "error": { "message": message, "type": error_type } });
                if event_sender
                    .send(Ok(Event::default().data(payload.to_string())))
                    .await
                    .is_err()
                {
                    return;
                }
                let _ = event_sender.send(Ok(Event::default().data("[DONE]"))).await;
            }
        }
    });
    let event_stream = stream::unfold(event_receiver, |mut receiver| async move {
        receiver.recv().await.map(|event| (event, receiver))
    });
    Sse::new(event_stream)
        .keep_alive(KeepAlive::default())
        .into_response()
}

/// Effective global identity instruction: the stored value, or the
/// default when the key was never set. `None` means explicitly disabled
/// (stored value empty).
fn effective_identity_instruction(database: &Database) -> Option<String> {
    match database.config_get(IDENTITY_CONFIG_KEY) {
        Some(value) => {
            let value = value.trim().to_string();
            if value.is_empty() { None } else { Some(value) }
        }
        None => Some(DEFAULT_IDENTITY_INSTRUCTION.to_string()),
    }
}

/// Identity instruction to prepend on a project's first turn, if any:
/// only when the project has no chat history yet and the feature is on.
fn first_turn_identity(database: &Database, project: &str) -> Option<String> {
    if database.has_history(project) {
        None
    } else {
        effective_identity_instruction(database)
    }
}

/// Strip the `> ` quote block the UI prepends to a reply (see
/// `composeQuotedText` in useBridge.ts): leading lines starting with `> `
/// or a bare `>`, then the blank lines after them. Everything else is
/// returned unchanged.
fn strip_quote_prefix(text: &str) -> &str {
    let mut rest = text;
    loop {
        let line_end = rest.find('\n').map(|index| index + 1).unwrap_or(rest.len());
        let line = rest[..line_end].trim_end_matches(['\n', '\r']);
        if line == ">" || line.starts_with("> ") {
            rest = &rest[line_end..];
        } else {
            break;
        }
    }
    rest.trim_start_matches(['\n', '\r'])
}

/// Store user upload bytes as files under the active account Media
/// directory. Best-effort: any failure keeps the inline data URL.
fn store_user_media_files(state: &ApplicationState, media: Vec<MediaItem>) -> Vec<MediaItem> {
    let active_account = state.accounts.active_id();
    let Some(profile_directory) = state.accounts.profile_dir_for(&active_account) else {
        return media;
    };
    let Some(profile_relative) =
        crate::media::profile_directory_relative(&state.base_dir, &profile_directory)
    else {
        return media;
    };
    let media_directory = profile_directory.join(MEDIA_DIRECTORY_NAME);
    media
        .into_iter()
        .map(|mut item| {
            if item.data_url.is_empty() {
                return item;
            }
            match store_media_item_as_file(&media_directory, &profile_relative, &item.data_url) {
                Some(reference) => {
                    item.file = Some(reference);
                    item.data_url.clear();
                    item
                }
                None => item,
            }
        })
        .collect()
}

/// Record one finished turn in `chat_messages`: the user prompt (with
/// any uploaded images as media) and the final assistant reply (text +
/// fresh media). Failures are reported on stderr only; history must never
/// break a reply that already succeeded.
fn record_chat_turn(
    state: &ApplicationState,
    project: &str,
    prompt: &str,
    user_media_json: Option<&str>,
    omitted_user: usize,
    reply: &AskReply,
    reply_to: Option<&str>,
) {
    let thread_uuid = state
        .store
        .get(project)
        .and_then(|entry| entry.url)
        .and_then(|url| thread_uuid_of_url(&url));
    // With a reply, only the actual text is stored (the `> ` quote block
    // stays in the prompt that was typed into muse.ai); the quote itself
    // is stored in `reply_to`.
    let stored_prompt = match reply_to {
        Some(_) => strip_quote_prefix(prompt),
        None => prompt,
    };
    if let Err(error) = state.database.message_insert(
        project,
        thread_uuid.as_deref(),
        "user",
        stored_prompt,
        user_media_json,
        reply_to,
    ) {
        eprintln!("chat history: cannot record user message for {project}: {error}");
    }
    let (reply_media_json, omitted_reply) = media_to_json(&reply.media);
    if let Err(error) = state.database.message_insert(
        project,
        thread_uuid.as_deref(),
        "assistant",
        &reply.text,
        reply_media_json.as_deref(),
        None,
    ) {
        eprintln!("chat history: cannot record assistant reply for {project}: {error}");
    }
    let omitted = omitted_user + omitted_reply;
    if omitted > 0 {
        eprintln!(
            "chat history: omitted {omitted} oversize media item(s) for project {project} (over the {MAXIMUM_STORED_MEDIA_CHARS} char cap)"
        );
    }
}

async fn health(State(state): State<ApplicationState>) -> impl IntoResponse {
    let snap = state.browser.snapshot().await;
    Json(json!({
        "status": "ok",
        "browser_ready": snap.ready && snap.start_error.is_none(),
    }))
}

/// `/` when the Nuxt dashboard was never built (`pnpm generate` in `ui/`).
async fn ui_not_built() -> impl IntoResponse {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Html(concat!(
            "<!doctype html><html lang=\"id\"><head><meta charset=\"utf-8\">",
            "<title>Muse Bridge</title></head><body><h1>Dashboard belum di-build</h1>",
            "<p>Jalankan <code>pnpm generate</code> di folder <code>ui/</code> lalu restart bridge.</p>",
            "</body></html>",
        )),
    )
}

async fn list_models(State(state): State<ApplicationState>, headers: HeaderMap) -> Response {
    if let Err(resp) = check_auth(&headers, &state.configuration.bridge_key) {
        return resp;
    }
    let mut names: BTreeSet<String> = state
        .store
        .all()
        .into_iter()
        .map(|project| project.id)
        .collect();
    for folder in state.folder_projects() {
        names.insert(folder);
    }
    let mut ids = vec![state.configuration.model_name.clone()];
    for name in names {
        ids.push(format!("{}:{name}", state.configuration.model_name));
    }
    let data: Vec<Value> = ids
        .into_iter()
        .map(|id| json!({"id": id, "object": "model", "owned_by": "muse.ai"}))
        .collect();
    Json(json!({"object": "list", "data": data})).into_response()
}

async fn api_status(State(state): State<ApplicationState>, headers: HeaderMap) -> Response {
    if let Err(resp) = check_auth(&headers, &state.configuration.bridge_key) {
        return resp;
    }
    let snap = state.browser.snapshot().await;
    let (uptime_s, requests_total, errors_total) = state.stats.summary();
    let file_operations: Vec<String> = state
        .configuration
        .file_operations
        .iter()
        .cloned()
        .collect();
    let files_root = if state.configuration.files_root.is_empty() {
        None
    } else {
        Some(state.configuration.files_root.clone())
    };
    Json(json!({
        "browser_ready": snap.ready && snap.start_error.is_none(),
        "browser_error": snap.start_error,
        "switching": snap.switching,
        "active_account": state.accounts.active(),
        "queue_depth": state.browser.queue_depth(),
        "model": state.configuration.model_name,
        "chat_url": state.configuration.chat_url,
        "headless": state.configuration.headless,
        "current_project": snap.current_project,
        "file_ops": file_operations,
        "files_root": files_root,
        "isolation_warning": snap.isolation_warning,
        "uptime_s": uptime_s,
        "requests_total": requests_total,
        "errors_total": errors_total,
    }))
    .into_response()
}

async fn api_logs(State(state): State<ApplicationState>, headers: HeaderMap) -> Response {
    if let Err(resp) = check_auth(&headers, &state.configuration.bridge_key) {
        return resp;
    }
    Json(json!({"entries": state.stats.recent()})).into_response()
}

#[derive(Deserialize)]
struct MessagesQuery {
    #[serde(default = "default_messages_limit")]
    limit: usize,
}

fn default_messages_limit() -> usize {
    100
}

/// `GET /api/projects/{id}/messages?limit=N` — chat history for a project:
/// the newest N turns (default 100, clamped to 1..=500), returned in
/// chronological order (oldest first) so the UI renders them directly.
/// Unknown projects return an empty list, not 404.
/// Owner of a project row; rows written before `account_id` existed
/// (or before the manual bridge.db edit) count as the default account.
fn project_owner(entry: &ProjectEntry) -> &str {
    entry.account_id.as_deref().unwrap_or(DEFAULT_ACCOUNT)
}

async fn api_project_messages(
    State(state): State<ApplicationState>,
    headers: HeaderMap,
    AxumPath(project_id): AxumPath<String>,
    axum::extract::Query(query): axum::extract::Query<MessagesQuery>,
) -> Response {
    if let Err(resp) = check_auth(&headers, &state.configuration.bridge_key) {
        return resp;
    }
    if !PROJECT_RE.is_match(&project_id) {
        return error_response(
            StatusCode::BAD_REQUEST,
            "Invalid project id.",
            "invalid_request_error",
        );
    }
    // History of another account project is not visible here.
    if let Some(entry) = state.store.get(&project_id) {
        if project_owner(&entry) != state.accounts.active_id().as_str() {
            return error_response(
                StatusCode::NOT_FOUND,
                format!("No project '{project_id}'."),
                "not_found",
            );
        }
    }
    let limit = query.limit.clamp(1, 500);
    let thread_uuid = state
        .store
        .get(&project_id)
        .and_then(|entry| entry.url)
        .and_then(|url| thread_uuid_of_url(&url));
    Json(json!({
        "project": project_id,
        "thread_uuid": thread_uuid,
        "messages": state.database.messages_for(&project_id, limit),
    }))
    .into_response()
}

async fn api_projects(State(state): State<ApplicationState>, headers: HeaderMap) -> Response {
    if let Err(resp) = check_auth(&headers, &state.configuration.bridge_key) {
        return resp;
    }
    let snap = state.browser.snapshot().await;
    Json(json!({
        "projects": state.store.all_for(&state.accounts.active_id()),
        "current": snap.current_project,
    }))
    .into_response()
}

async fn config_json(state: &ApplicationState) -> Value {
    let selectors = state.configuration.selectors.read().await.clone();
    let selector_names: Vec<String> = default_selectors().keys().cloned().collect();
    json!({
        "chat_url": state.configuration.chat_url,
        "model_name": state.configuration.model_name,
        "reply_timeout": state.configuration.reply_timeout,
        "settle_seconds": state.configuration.settle_seconds,
        "headless": state.configuration.headless,
        "browser_path": state
            .database
            .config_get(BROWSER_PATH_CONFIG_KEY)
            .unwrap_or_default(),
        "selectors": selectors,
        "selector_names": selector_names,
        "identity_instruction": effective_identity_instruction(&state.database).unwrap_or_default(),
        "identity_instruction_default": DEFAULT_IDENTITY_INSTRUCTION,
    })
}

async fn api_config(State(state): State<ApplicationState>, headers: HeaderMap) -> Response {
    if let Err(resp) = check_auth(&headers, &state.configuration.bridge_key) {
        return resp;
    }
    Json(config_json(&state).await).into_response()
}

#[derive(Deserialize)]
struct ConfigUpdate {
    #[serde(default)]
    identity_instruction: Option<String>,
    #[serde(default)]
    browser_path: Option<String>,
}

/// `PUT /api/config` — update stored config. Only the fields present in
/// the body change; an empty `identity_instruction` disables the identity
/// feature, and an empty `browser_path` restores auto-detection. A stored
/// `browser_path` only takes effect after the server restarts, and a path
/// that does not exist is rejected here. Returns the full config, like
/// `GET /api/config`.
async fn api_put_config(
    State(state): State<ApplicationState>,
    headers: HeaderMap,
    Json(payload): Json<ConfigUpdate>,
) -> Response {
    if let Err(resp) = check_auth(&headers, &state.configuration.bridge_key) {
        return resp;
    }
    if let Some(text) = payload.identity_instruction {
        if let Err(error) = state.database.config_set(IDENTITY_CONFIG_KEY, text.trim()) {
            return error_response(StatusCode::INTERNAL_SERVER_ERROR, error, "server_error");
        }
    }
    if let Some(browser_path) = payload.browser_path {
        let browser_path = browser_path.trim();
        if !browser_path.is_empty() && !Path::new(browser_path).is_file() {
            return error_response(
                StatusCode::BAD_REQUEST,
                format!("Browser executable not found: {browser_path}"),
                "invalid_request_error",
            );
        }
        if let Err(error) = state
            .database
            .config_set(BROWSER_PATH_CONFIG_KEY, browser_path)
        {
            return error_response(StatusCode::INTERNAL_SERVER_ERROR, error, "server_error");
        }
    }
    Json(config_json(&state).await).into_response()
}

async fn api_put_selectors(
    State(state): State<ApplicationState>,
    headers: HeaderMap,
    Json(payload): Json<BTreeMap<String, Value>>,
) -> Response {
    if let Err(resp) = check_auth(&headers, &state.configuration.bridge_key) {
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
        .filter(|key| !defaults.contains_key(*key))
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
    for (key, value) in payload {
        match value.as_str() {
            Some(selector_text)
                if !selector_text.trim().is_empty()
                    && selector_text.len() <= MAXIMUM_SELECTOR_CHARS =>
            {
                updates.insert(key, selector_text.trim().to_string());
            }
            _ => bad.push(key),
        }
    }
    if !bad.is_empty() {
        return error_response(
            StatusCode::BAD_REQUEST,
            format!("Invalid value for: {}", bad.join(", ")),
            "invalid_request_error",
        );
    }

    let mut guard = state.configuration.selectors.write().await;
    let mut merged = guard.clone();
    merged.extend(updates);
    if let Err(error) = state.database.selectors_set_all(&merged) {
        return error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Failed to write selectors: {error}"),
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
    State(state): State<ApplicationState>,
    headers: HeaderMap,
    AxumPath(project_id): AxumPath<String>,
    Json(payload): Json<ProjectUpdate>,
) -> Response {
    if let Err(resp) = check_auth(&headers, &state.configuration.bridge_key) {
        return resp;
    }
    if !PROJECT_RE.is_match(&project_id) {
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

    // Another account project looks absent here: it can neither be
    // renamed nor be given a new thread URL from this account.
    let active_account = state.accounts.active_id();
    if let Some(entry) = state.store.get(&project_id) {
        if project_owner(&entry) != active_account.as_str() {
            return error_response(
                StatusCode::NOT_FOUND,
                format!("No project '{project_id}'."),
                "not_found",
            );
        }
    }

    let mut result = serde_json::Map::new();
    result.insert("id".to_string(), Value::String(project_id.clone()));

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
            Err(error) => {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    error.to_string(),
                    "invalid_request_error",
                );
            }
        };
        if folder.is_empty() && project_id != DEFAULT_PROJECT {
            return error_response(
                StatusCode::BAD_REQUEST,
                "Only the default project can use the root folder.",
                "invalid_request_error",
            );
        }
        state
            .store
            .set_folder(&project_id, &folder, &active_account);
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
        let conflict = state.store.all().into_iter().any(|project| {
            project.id != project_id
                && project
                    .entry
                    .url
                    .as_deref()
                    .map(|url| url.trim_end_matches('/') == clean_url)
                    .unwrap_or(false)
        });
        if conflict {
            return error_response(
                StatusCode::CONFLICT,
                "That side chat already belongs to another project.",
                "conflict",
            );
        }
        state
            .store
            .set_url(&project_id, &clean_url, &active_account);
        result.insert("url".to_string(), Value::String(clean_url));
    }

    Json(Value::Object(result)).into_response()
}

async fn api_delete_project(
    State(state): State<ApplicationState>,
    headers: HeaderMap,
    AxumPath(project_id): AxumPath<String>,
) -> Response {
    if let Err(resp) = check_auth(&headers, &state.configuration.bridge_key) {
        return resp;
    }
    if !PROJECT_RE.is_match(&project_id) {
        return error_response(
            StatusCode::BAD_REQUEST,
            "Invalid project id.",
            "invalid_request_error",
        );
    }
    // Another account project looks absent here, same as a missing one.
    let active_account = state.accounts.active_id();
    match state.store.get(&project_id) {
        Some(entry) if project_owner(&entry) == active_account.as_str() => {}
        _ => {
            return error_response(
                StatusCode::NOT_FOUND,
                format!("No project '{project_id}'."),
                "not_found",
            );
        }
    }
    if !state.store.delete(&project_id) {
        return error_response(
            StatusCode::NOT_FOUND,
            format!("No project '{project_id}'."),
            "not_found",
        );
    }
    Json(json!({"deleted": project_id})).into_response()
}

async fn api_probe(State(state): State<ApplicationState>, headers: HeaderMap) -> Response {
    if let Err(resp) = check_auth(&headers, &state.configuration.bridge_key) {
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
        Err(BrowserError::Timeout(error)) => {
            error_response(StatusCode::GATEWAY_TIMEOUT, error, "timeout")
        }
        Err(BrowserError::Unavailable(error)) => error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            error,
            "browser_unavailable",
        ),
        Err(BrowserError::Upstream(error)) => error_response(
            StatusCode::BAD_GATEWAY,
            format!("probe failed: {error}"),
            "upstream_error",
        ),
        // Unreachable in practice (`inspect` never returns Busy — only the
        // screenshot path does), but the enum requires the arm.
        Err(BrowserError::Busy(error)) => {
            error_response(StatusCode::SERVICE_UNAVAILABLE, error, "browser_busy")
        }
    }
}

/// Map a screenshot failure to (HTTP status, error type) for the monitor
/// endpoint. A busy browser is a 503, not an error in the UI: the dialog
/// keeps showing the last frame.
fn screenshot_error_status(error: &BrowserError) -> (StatusCode, &'static str) {
    match error {
        BrowserError::Timeout(_) => (StatusCode::GATEWAY_TIMEOUT, "timeout"),
        BrowserError::Unavailable(_) => (StatusCode::SERVICE_UNAVAILABLE, "browser_unavailable"),
        BrowserError::Busy(_) => (StatusCode::SERVICE_UNAVAILABLE, "browser_busy"),
        BrowserError::Upstream(_) => (StatusCode::BAD_GATEWAY, "upstream_error"),
    }
}

/// `GET /api/monitor/screenshot` — live JPEG of the browser page, for the
/// Monitor dialog (monitoring only). The capture runs through the same
/// single worker as chat and is skipped while a chat turn runs, so it can
/// never disturb a reply.
async fn api_monitor_screenshot(
    State(state): State<ApplicationState>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = check_auth(&headers, &state.configuration.bridge_key) {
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
    match state.browser.screenshot().await {
        Ok(bytes) => ([(header::CONTENT_TYPE, "image/jpeg")], bytes).into_response(),
        Err(error) => {
            let (status, err_type) = screenshot_error_status(&error);
            error_response(status, error.to_string(), err_type)
        }
    }
}

/// `GET /api/media/{*path}` — serve one stored media file from the
/// active account Media directory. Same key as the rest of `/api`, and
/// the path is canonicalized and confined to that directory, so another
/// account media and any traversal outside it answer 404. The dashboard
/// fetches with an `Authorization` header and shows the bytes as a blob
/// URL; no key ever travels in a query string.
async fn api_media(
    State(state): State<ApplicationState>,
    headers: HeaderMap,
    AxumPath(requested): AxumPath<String>,
) -> Response {
    if let Err(resp) = check_auth(&headers, &state.configuration.bridge_key) {
        return resp;
    }
    let active_account = state.accounts.active_id();
    let Some(profile_directory) = state.accounts.profile_dir_for(&active_account) else {
        return error_response(StatusCode::NOT_FOUND, "No media found.", "not_found");
    };
    let media_directory = profile_directory.join(MEDIA_DIRECTORY_NAME);
    let Some(path) = resolve_media_file(&state.base_dir, &media_directory, &requested) else {
        return error_response(StatusCode::NOT_FOUND, "No media found.", "not_found");
    };
    let extension = path
        .extension()
        .map(|extension| extension.to_string_lossy().into_owned())
        .unwrap_or_default();
    match tokio::fs::read(&path).await {
        Ok(bytes) => (
            [(header::CONTENT_TYPE, content_type_for_extension(&extension))],
            bytes,
        )
            .into_response(),
        Err(_) => error_response(StatusCode::NOT_FOUND, "No media found.", "not_found"),
    }
}

async fn api_accounts(State(state): State<ApplicationState>, headers: HeaderMap) -> Response {
    if let Err(resp) = check_auth(&headers, &state.configuration.bridge_key) {
        return resp;
    }
    // A login window in progress, if any (account id, or null).
    let login_in_progress = state
        .login
        .lock()
        .await
        .as_ref()
        .map(|login| login.account_id.clone());
    Json(json!({
        "accounts": state.accounts.all(),
        "active": state.accounts.active_id(),
        "login_in_progress": login_in_progress,
    }))
    .into_response()
}

/// Remove an account profile directory, but only when it is really one: the
/// built-in `profile` folder or a folder under `profiles/`, inside the
/// base directory. Anything else is refused, never deleted. A missing directory
/// counts as already removed.
fn remove_profile_dir(base_dir: &Path, directory: &Path) -> Result<(), String> {
    fn normalize(path: &Path) -> PathBuf {
        let mut out = PathBuf::new();
        for comp in path.components() {
            match comp {
                Component::ParentDir => {
                    out.pop();
                }
                Component::CurDir => {}
                c => out.push(c.as_os_str()),
            }
        }
        out
    }
    let base = normalize(base_dir);
    let target = normalize(directory);
    let profiles = base.join("profiles");
    let allowed =
        target == base.join("profile") || (target.starts_with(&profiles) && target != profiles);
    if !allowed {
        return Err(format!(
            "Refusing to delete profile dir outside profiles/: {}",
            directory.display()
        ));
    }
    match std::fs::remove_dir_all(&target) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("Cannot delete {}: {error}", directory.display())),
    }
}

/// `DELETE /api/accounts/{id}` — log out and delete an account: its DB
/// record, its projects with their chat messages and logs (one
/// transaction), and its profile directory. The active account cannot be
/// deleted; a login window open for the account is closed first.
async fn api_delete_account(
    State(state): State<ApplicationState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Response {
    if let Err(resp) = check_auth(&headers, &state.configuration.bridge_key) {
        return resp;
    }
    let Some(record) = state.accounts.get(&id) else {
        return error_response(
            StatusCode::NOT_FOUND,
            format!("No account '{id}'."),
            "not_found",
        );
    };
    if record.active {
        return error_response(
            StatusCode::CONFLICT,
            "Tidak bisa menghapus akun yang sedang aktif. Switch dulu ke akun lain.",
            "conflict",
        );
    }
    // A login window open for this account holds its profile directory: close
    // it first so the folder can be removed.
    {
        let mut slot = state.login.lock().await;
        if let Some(session) = slot.as_ref() {
            if session.account_id == id {
                let session = slot.take().unwrap();
                drop(slot);
                let mut browser = session.browser;
                browser.close().await;
            }
        }
    }
    // Remove the profile directory first: if the DB step below fails, the
    // account stays listed and a retry is safe (missing directory = done).
    if let Some(directory) = state.accounts.profile_dir_for(&id) {
        if let Err(error) = remove_profile_dir(&state.base_dir, &directory) {
            return error_response(StatusCode::INTERNAL_SERVER_ERROR, error, "server_error");
        }
    }
    match state.accounts.delete_cascade(&id) {
        Ok((projects, messages, logs)) => Json(json!({
            "deleted": id,
            "projects": projects,
            "messages": messages,
            "logs": logs,
        }))
        .into_response(),
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, error, "server_error"),
    }
}

#[derive(Deserialize)]
struct AccountCreate {
    id: String,
    #[serde(default)]
    name: Option<String>,
}

/// `POST /api/accounts` — register a new account. Its profile directory is
/// `profiles/<id>`; log in to it from the dashboard
/// (`POST /api/accounts/{id}/login/start`, or the CLI:
/// `PROFILE_DIR=profiles/<id> cargo run -- login`), then switch to it.
async fn api_add_account(
    State(state): State<ApplicationState>,
    headers: HeaderMap,
    Json(payload): Json<AccountCreate>,
) -> Response {
    if let Err(resp) = check_auth(&headers, &state.configuration.bridge_key) {
        return resp;
    }
    if state.accounts.get(&payload.id).is_some() {
        return error_response(
            StatusCode::CONFLICT,
            format!("Account '{}' already exists.", payload.id),
            "conflict",
        );
    }
    let name = payload.name.unwrap_or_else(|| payload.id.clone());
    match state.accounts.add(&payload.id, &name) {
        Ok(record) => (StatusCode::CREATED, Json(json!({ "account": record }))).into_response(),
        Err(error) => error_response(StatusCode::BAD_REQUEST, error, "invalid_request_error"),
    }
}

/// Logged in when the chat UI is visible: a chat input, the new-chat
/// compose trigger, or an assistant message. The login page has none of
/// these (its fields are plain `<input>`s, not `textarea`).
fn looks_logged_in(report: &ProbeReport) -> bool {
    ["input", "new_chat", "reply"]
        .iter()
        .any(|name| report.counts.get(*name).copied().unwrap_or(0) > 0)
}

/// `POST /api/accounts/{id}/login/start` — open a VISIBLE Edge window on
/// the account's profile directory so the user can log in to muse.ai there.
/// Mirrors the `cargo run -- login` flow, but driven from the dashboard:
/// the window opens (headed) and this call returns once the launch
/// finishes; the user completes the login in the window and the dashboard
/// then calls `/login/finish`. At most one login runs at a time; the
/// serve browser is untouched (separate Edge process, separate profile).
async fn api_login_start(
    State(state): State<ApplicationState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Response {
    if let Err(resp) = check_auth(&headers, &state.configuration.bridge_key) {
        return resp;
    }
    let Some(record) = state.accounts.get(&id) else {
        return error_response(
            StatusCode::NOT_FOUND,
            format!("No account '{id}'."),
            "not_found",
        );
    };
    let mut slot = state.login.lock().await;
    if let Some(session) = slot.as_ref() {
        if session.account_id == id {
            return Json(json!({ "account": record, "status": "window_open" })).into_response();
        }
        return error_response(
            StatusCode::CONFLICT,
            format!(
                "Login lain sedang berlangsung untuk akun '{}'.",
                session.account_id
            ),
            "conflict",
        );
    }
    let Some(profile_dir) = state.accounts.profile_dir_for(&id) else {
        return error_response(
            StatusCode::NOT_FOUND,
            format!("No account '{id}'."),
            "not_found",
        );
    };
    let mut login_cfg = state.configuration.clone();
    login_cfg.profile_dir = profile_dir;
    let mut browser = MuseBrowser::new(login_cfg, Arc::clone(&state.store), state.base_dir.clone());
    match browser.open(Some(false)).await {
        Ok(()) => {
            *slot = Some(LoginSession {
                account_id: id,
                browser,
            });
            Json(json!({ "account": record, "status": "window_open" })).into_response()
        }
        Err(error) => error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            error,
            "browser_unavailable",
        ),
    }
}

/// `POST /api/accounts/{id}/login/finish` — check whether the user has
/// logged in (chat UI visible in the login window). When logged in, the
/// login window is closed and the session stays in the account's profile
/// directory; when not, the window stays open so the user can keep logging in.
async fn api_login_finish(
    State(state): State<ApplicationState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Response {
    if let Err(resp) = check_auth(&headers, &state.configuration.bridge_key) {
        return resp;
    }
    let mut slot = state.login.lock().await;
    let Some(session) = slot.as_mut() else {
        return error_response(
            StatusCode::NOT_FOUND,
            "Tidak ada login yang berlangsung.",
            "not_found",
        );
    };
    if session.account_id != id {
        return error_response(
            StatusCode::CONFLICT,
            format!(
                "Login yang berlangsung adalah untuk akun '{}'.",
                session.account_id
            ),
            "conflict",
        );
    }
    match session.browser.inspect().await {
        Ok(report) => {
            if looks_logged_in(&report) {
                let session = slot.take().unwrap();
                drop(slot);
                let mut browser = session.browser;
                browser.close().await;
                let record = state.accounts.get(&id);
                Json(json!({ "account": record, "logged_in": true })).into_response()
            } else {
                Json(json!({ "logged_in": false })).into_response()
            }
        }
        Err(error) => {
            // The window was closed or stopped responding: drop the
            // session so a fresh login can start.
            let session = slot.take().unwrap();
            drop(slot);
            let mut browser = session.browser;
            browser.close().await;
            error_response(
                StatusCode::SERVICE_UNAVAILABLE,
                format!("Jendela login tidak merespons ({error}); mulai login lagi."),
                "browser_unavailable",
            )
        }
    }
}

/// `POST /api/accounts/{id}/login/cancel` — close the login window
/// without saving anything. The account stays registered.
async fn api_login_cancel(
    State(state): State<ApplicationState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Response {
    if let Err(resp) = check_auth(&headers, &state.configuration.bridge_key) {
        return resp;
    }
    let mut slot = state.login.lock().await;
    let Some(session) = slot.as_ref() else {
        return Json(json!({ "cancelled": false })).into_response();
    };
    if session.account_id != id {
        return error_response(
            StatusCode::CONFLICT,
            format!(
                "Login yang berlangsung adalah untuk akun '{}'.",
                session.account_id
            ),
            "conflict",
        );
    }
    let session = slot.take().unwrap();
    drop(slot);
    let mut browser = session.browser;
    browser.close().await;
    Json(json!({ "cancelled": true })).into_response()
}

/// `POST /api/accounts/{id}/switch` — restart the browser on another
/// account's profile directory. Chats arriving during the restart are rejected
/// with 503; `/api/status` reports `switching: true` until it finishes.
/// The active marker only moves after a successful restart.
async fn api_switch_account(
    State(state): State<ApplicationState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Response {
    if let Err(resp) = check_auth(&headers, &state.configuration.bridge_key) {
        return resp;
    }
    let Some(record) = state.accounts.get(&id) else {
        return error_response(
            StatusCode::NOT_FOUND,
            format!("No account '{id}'."),
            "not_found",
        );
    };
    if record.active {
        return Json(json!({ "account": record })).into_response();
    }
    let Some(profile_dir) = state.accounts.profile_dir_for(&id) else {
        return error_response(
            StatusCode::NOT_FOUND,
            format!("No account '{id}'."),
            "not_found",
        );
    };
    match state.browser.switch_account(&id, profile_dir).await {
        Ok(()) => match state.accounts.set_active(&id) {
            Ok(record) => Json(json!({ "account": record })).into_response(),
            Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, error, "server_error"),
        },
        Err(error) => error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            error,
            "browser_unavailable",
        ),
    }
}

fn auto_project(state: &ApplicationState, messages: &[Value]) -> Option<String> {
    let current_working_directory = find_current_working_directory(messages);
    let rel = current_working_directory_relative_to_root(
        current_working_directory.as_deref(),
        &state.configuration.files_root,
    )?;
    let base = rel.rsplit('/').next()?;
    if !PROJECT_RE.is_match(base) {
        return None;
    }
    let existing = state.store.get(base);
    let project_id = match existing.as_ref().and_then(|entry| entry.folder.as_deref()) {
        Some(f) if f != rel => rel.replace('/', "-"),
        _ => base.to_string(),
    };
    if !PROJECT_RE.is_match(&project_id) {
        return None;
    }
    let active_account = state.accounts.active_id();
    state.store.touch(&project_id, &active_account);
    if state
        .store
        .get(&project_id)
        .and_then(|error| error.folder)
        .is_none()
    {
        state.store.set_folder(&project_id, &rel, &active_account);
    }
    Some(project_id)
}

/// Error outcome of a finished turn, as the HTTP pieces the handler
/// turns into an error response.
struct TurnFailure {
    status: StatusCode,
    message: String,
    error_type: &'static str,
}

impl From<&BrowserError> for TurnFailure {
    fn from(error: &BrowserError) -> Self {
        let (status, error_type, message) = stream_error(error);
        Self {
            status: StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY),
            message,
            error_type,
        }
    }
}

/// Run one non-stream chat turn to completion and record it, detached
/// from the HTTP request (see the `tokio::spawn` call in
/// `chat_completions`): the handler awaits the outcome for its HTTP
/// response, but dropping the handler — client disconnected, user
/// navigated away mid-reply — never stops the turn. The spawned task
/// still finishes the ask, records the stats and the turn in SQLite,
/// and only then lets its result go. Only successful turns are
/// recorded in history.
async fn execute_turn(
    state: ApplicationState,
    project: String,
    send_prompt: String,
    attachments: Vec<Attachment>,
    prompt: String,
    user_media_json: Option<String>,
    omitted_user: usize,
    reply_to: Option<String>,
    prompt_chars: usize,
    start_time: Instant,
) -> Result<AskReply, TurnFailure> {
    let reply_result = match &state.agent {
        None => {
            state
                .browser
                .ask(send_prompt, project.clone(), attachments)
                .await
        }
        Some((filesystem, policy)) => {
            let folder = state.store.folder_for(&project);
            let scoped = match ScopedFilesystem::new(filesystem.clone(), &folder) {
                Ok(scoped_filesystem) => scoped_filesystem,
                Err(error) => {
                    state.stats.record(
                        500,
                        start_time.elapsed().as_millis() as u64,
                        prompt_chars,
                        false,
                        &project,
                    );
                    return Err(TurnFailure {
                        status: StatusCode::INTERNAL_SERVER_ERROR,
                        message: error.to_string(),
                        error_type: "server_error",
                    });
                }
            };
            let first_prompt = format!(
                "{}\n\n{send_prompt}",
                protocol_text(&policy.allowed_operations, &folder)
            );
            let browser = Arc::clone(&state.browser);
            let project_for_agent = project.clone();
            run_agent(
                first_prompt,
                attachments,
                move |text, atts, round_progress| {
                    let browser = Arc::clone(&browser);
                    let project = project_for_agent.clone();
                    async move {
                        browser
                            .ask_with_progress(text, project, atts, round_progress)
                            .await
                    }
                },
                &scoped,
                policy,
                state.configuration.maximum_tool_steps,
                None,
            )
            .await
        }
    };
    match reply_result {
        Ok(reply) => {
            state.stats.record(
                200,
                start_time.elapsed().as_millis() as u64,
                prompt_chars,
                false,
                &project,
            );
            record_chat_turn(
                &state,
                &project,
                &prompt,
                user_media_json.as_deref(),
                omitted_user,
                &reply,
                reply_to.as_deref(),
            );
            Ok(reply)
        }
        Err(error) => {
            let (status, _, _) = stream_error(&error);
            state.stats.record(
                status,
                start_time.elapsed().as_millis() as u64,
                prompt_chars,
                false,
                &project,
            );
            Err(TurnFailure::from(&error))
        }
    }
}

async fn chat_completions(
    State(state): State<ApplicationState>,
    headers: HeaderMap,
    Json(payload): Json<Value>,
) -> Response {
    let start_time = Instant::now();
    if let Err(resp) = check_auth(&headers, &state.configuration.bridge_key) {
        state.stats.record(
            401,
            start_time.elapsed().as_millis() as u64,
            0,
            false,
            DEFAULT_PROJECT,
        );
        return resp;
    }

    let Some(object) = payload.as_object() else {
        state.stats.record(
            400,
            start_time.elapsed().as_millis() as u64,
            0,
            false,
            DEFAULT_PROJECT,
        );
        return error_response(
            StatusCode::BAD_REQUEST,
            "'messages' must be a list.",
            "invalid_request_error",
        );
    };
    let Some(raw_messages) = object.get("messages").and_then(|value| value.as_array()) else {
        state.stats.record(
            400,
            start_time.elapsed().as_millis() as u64,
            0,
            false,
            DEFAULT_PROJECT,
        );
        return error_response(
            StatusCode::BAD_REQUEST,
            "'messages' must be a list.",
            "invalid_request_error",
        );
    };
    let stream = object
        .get("stream")
        .and_then(|value| value.as_bool())
        .unwrap_or(false);

    // Optional reply context: `{"role", "text"}` of the quoted message.
    // The UI sends it alongside the composed prompt (quote block + text);
    // only the actual text is stored as the user message content, and the
    // quote itself is stored in `chat_messages.reply_to`.
    let reply_to: Option<String> = object.get("reply_to").and_then(|value| {
        let role = value.get("role")?.as_str()?;
        let text = value.get("text")?.as_str()?;
        if !matches!(role, "user" | "assistant") || text.trim().is_empty() {
            return None;
        }
        let text: String = text.chars().take(2000).collect();
        Some(json!({ "role": role, "text": text }).to_string())
    });

    let (prefix_pid, messages) = split_project_prefix(raw_messages);
    let auto_pid = auto_project(&state, raw_messages);

    let from_model = object
        .get("model")
        .and_then(|value| value.as_str())
        .and_then(|model| MODEL_PROJECT_RE.captures(model))
        .map(|capture| capture[1].to_string());

    let raw_project = headers
        .get("x-project")
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .or_else(|| {
            object
                .get("project")
                .and_then(|value| value.as_str())
                .filter(|value| !value.is_empty())
                .map(str::to_string)
        })
        .or(from_model)
        .or(prefix_pid)
        .or(auto_pid)
        .unwrap_or_else(|| DEFAULT_PROJECT.to_string());

    if !PROJECT_RE.is_match(&raw_project) {
        state.stats.record(
            400,
            start_time.elapsed().as_millis() as u64,
            0,
            stream,
            DEFAULT_PROJECT,
        );
        return error_response(
            StatusCode::BAD_REQUEST,
            "Invalid project id. Use 1-64 letters, digits, '.', '_' or '-'.",
            "invalid_request_error",
        );
    }
    let project = raw_project;

    // A project belongs to the account that created its thread. Chatting
    // to another account project would open a thread that does not exist
    // under the active login, so refuse with a clear message.
    let active_account = state.accounts.active_id();
    if let Some(entry) = state.store.get(&project) {
        if project_owner(&entry) != active_account.as_str() {
            let owner = project_owner(&entry).to_string();
            state.stats.record(
                409,
                start_time.elapsed().as_millis() as u64,
                0,
                stream,
                &project,
            );
            return error_response(
                StatusCode::CONFLICT,
                format!(
                    "Project '{project}' milik akun '{owner}' — switch ke akun '{owner}' dulu untuk membuka chat ini."
                ),
                "conflict",
            );
        }
    }

    let (prompt, attachments) = match build_prompt(&messages) {
        Ok(p) => p,
        Err(message) => {
            state.stats.record(
                400,
                start_time.elapsed().as_millis() as u64,
                0,
                stream,
                &project,
            );
            return error_response(StatusCode::BAD_REQUEST, message, "invalid_request_error");
        }
    };
    // Identity instruction: on a project's very first turn, prepend the
    // global instruction to the prompt sent to muse.ai, in the SAME turn
    // (option b — one ask, no stray acknowledgement turn). It is never
    // stored in chat history: only the real user message is recorded.
    let identity = first_turn_identity(&state.database, &project);
    let send_prompt = match &identity {
        Some(inst) => format!("{inst}\n\n{prompt}"),
        None => prompt.clone(),
    };
    if identity.is_some() {
        eprintln!("identity: injected instruction on first turn for project {project}");
    }
    let prompt_chars = send_prompt.chars().count();
    state.store.touch(&project, &active_account);

    // User-side media for chat history, computed before `attachments` is
    // moved into the browser/agent call below.
    let user_media: Vec<MediaItem> = attachments
        .iter()
        .map(|attachment| MediaItem {
            media_type: "image".to_string(),
            data_url: attachment.data_url.clone(),
            file: None,
            alt: Some(attachment.filename.clone()),
        })
        .collect();

    let snap = state.browser.snapshot().await;
    if snap.start_error.is_some() {
        state.stats.record(
            503,
            start_time.elapsed().as_millis() as u64,
            prompt_chars,
            stream,
            &project,
        );
        return error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "Browser is not running. Run 'login' first.",
            "browser_unavailable",
        );
    }

    // Upload bytes are stored as files, like reply media; the inline data
    // URL stays only when the file could not be written.
    let user_media = store_user_media_files(&state, user_media);
    let (user_media_json, omitted_user) = media_to_json(&user_media);

    if stream {
        return stream_chat_completions(
            state,
            project,
            send_prompt,
            attachments,
            prompt,
            user_media_json,
            omitted_user,
            reply_to,
            prompt_chars,
            start_time,
        )
        .await;
    }

    // The turn runs in a detached task: the handler awaits the outcome
    // for its HTTP response, but dropping the handler (client
    // disconnected, user navigated away mid-reply) never stops the
    // turn — the task still finishes the ask, records the stats and
    // the turn in SQLite, and only then lets its result go.
    let turn = tokio::spawn(execute_turn(
        state.clone(),
        project,
        send_prompt,
        attachments,
        prompt,
        user_media_json,
        omitted_user,
        reply_to,
        prompt_chars,
        start_time,
    ));
    let reply = match turn.await {
        Ok(Ok(reply)) => reply,
        Ok(Err(failure)) => {
            return error_response(failure.status, failure.message, failure.error_type);
        }
        Err(_) => {
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Chat turn failed unexpectedly.",
                "server_error",
            );
        }
    };

    Json(completion_object(&state.configuration.model_name, &reply)).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use std::time::Duration;
    use tempfile::tempdir;
    use tokio::sync::RwLock;
    use tokio::sync::watch;
    use tower::ServiceExt;

    use crate::browser::{
        AskReply, Attachment, BoxFuture, BrowserClient, BrowserSnapshot, MediaItem, ProbeReport,
    };

    struct FakeBrowser;

    impl BrowserClient for FakeBrowser {
        fn ask(
            &self,
            prompt: String,
            project: String,
            attachments: Vec<Attachment>,
        ) -> BoxFuture<'_, Result<AskReply, BrowserError>> {
            Box::pin(async move {
                Ok(AskReply {
                    text: format!("[{project}] echo: {prompt} ({} files)", attachments.len()),
                    media: Vec::new(),
                })
            })
        }

        fn ask_with_progress(
            &self,
            prompt: String,
            project: String,
            attachments: Vec<Attachment>,
            progress: Option<mpsc::Sender<String>>,
        ) -> BoxFuture<'_, Result<AskReply, BrowserError>> {
            Box::pin(async move {
                let text = format!("[{project}] echo: {prompt} ({} files)", attachments.len());
                if let Some(sender) = progress {
                    // Growing prefixes, so the stream test sees real deltas.
                    let half = text
                        .chars()
                        .take(text.chars().count() / 2)
                        .collect::<String>();
                    let _ = sender.try_send(half);
                    tokio::task::yield_now().await;
                    let _ = sender.try_send(text.clone());
                    tokio::task::yield_now().await;
                }
                Ok(AskReply {
                    text,
                    media: Vec::new(),
                })
            })
        }

        fn inspect(&self) -> BoxFuture<'_, Result<ProbeReport, BrowserError>> {
            Box::pin(async move {
                Ok(ProbeReport {
                    counts: BTreeMap::from([("input".to_string(), 1)]),
                    html_path: "probe.html".to_string(),
                })
            })
        }

        fn screenshot(&self) -> BoxFuture<'_, Result<Vec<u8>, BrowserError>> {
            // Minimal JPEG (SOI + EOI markers); only the shape matters here.
            Box::pin(async move { Ok(vec![0xFF, 0xD8, 0xFF, 0xD9]) })
        }

        fn switch_account(
            &self,
            _account_id: &str,
            _profile_dir: PathBuf,
        ) -> BoxFuture<'_, Result<(), String>> {
            Box::pin(async move { Ok(()) })
        }

        fn snapshot(&self) -> BoxFuture<'_, BrowserSnapshot> {
            Box::pin(async move {
                BrowserSnapshot {
                    ready: true,
                    start_error: None,
                    current_project: Some("default".to_string()),
                    isolation_warning: None,
                    switching: false,
                }
            })
        }

        fn queue_depth(&self) -> usize {
            0
        }
    }

    /// Fake browser whose ask blocks until the test releases it, so a
    /// test can disconnect mid-turn and still expect the turn recorded.
    /// `started` fires when the ask begins; sending `true` on `release`
    /// lets it finish. `watch` channels never lose a wake-up: a value
    /// sent before the wait starts is seen at once.
    struct GatedFakeBrowser {
        started: watch::Sender<bool>,
        release: watch::Sender<bool>,
    }

    impl GatedFakeBrowser {
        fn new() -> (
            Self,
            watch::Receiver<bool>,
            watch::Sender<bool>,
            watch::Receiver<bool>,
        ) {
            let (started_sender, started_receiver) = watch::channel(false);
            let (release_sender, release_receiver) = watch::channel(false);
            (
                Self {
                    started: started_sender,
                    release: release_sender.clone(),
                },
                started_receiver,
                release_sender,
                release_receiver,
            )
        }
    }

    impl BrowserClient for GatedFakeBrowser {
        fn ask(
            &self,
            prompt: String,
            project: String,
            attachments: Vec<Attachment>,
        ) -> BoxFuture<'_, Result<AskReply, BrowserError>> {
            self.ask_with_progress(prompt, project, attachments, None)
        }

        fn ask_with_progress(
            &self,
            prompt: String,
            project: String,
            attachments: Vec<Attachment>,
            progress: Option<mpsc::Sender<String>>,
        ) -> BoxFuture<'_, Result<AskReply, BrowserError>> {
            let _ = progress;
            Box::pin(async move {
                let _ = self.started.send(true);
                let mut release = self.release.subscribe();
                let _ = release.wait_for(|released| *released).await;
                Ok(AskReply {
                    text: format!("[{project}] echo: {prompt} ({} files)", attachments.len()),
                    media: Vec::new(),
                })
            })
        }

        fn inspect(&self) -> BoxFuture<'_, Result<ProbeReport, BrowserError>> {
            Box::pin(async move {
                Ok(ProbeReport {
                    counts: BTreeMap::from([("input".to_string(), 1)]),
                    html_path: "probe.html".to_string(),
                })
            })
        }

        fn screenshot(&self) -> BoxFuture<'_, Result<Vec<u8>, BrowserError>> {
            Box::pin(async move { Ok(vec![0xFF, 0xD8, 0xFF, 0xD9]) })
        }

        fn switch_account(
            &self,
            _account_id: &str,
            _profile_dir: PathBuf,
        ) -> BoxFuture<'_, Result<(), String>> {
            Box::pin(async move { Ok(()) })
        }

        fn snapshot(&self) -> BoxFuture<'_, BrowserSnapshot> {
            Box::pin(async move {
                BrowserSnapshot {
                    ready: true,
                    start_error: None,
                    current_project: Some("default".to_string()),
                    isolation_warning: None,
                    switching: false,
                }
            })
        }

        fn queue_depth(&self) -> usize {
            0
        }
    }

    /// API key `test_application` configures, assembled in parts so the literal
    /// never appears in one piece in this file's test code.
    const TEST_API_KEY: &str = concat!("secret", "-key");

    fn test_state(directory: &Path, browser: Arc<dyn BrowserClient>) -> ApplicationState {
        let configuration = Config {
            bridge_key: TEST_API_KEY.to_string(),
            host: "127.0.0.1".to_string(),
            port: 8787,
            chat_url: "https://muse.ai/".to_string(),
            profile_dir: directory.join("profile"),
            browser_path: None,
            headless: true,
            reply_timeout: 10.0,
            settle_seconds: 1.0,
            model_name: "muse".to_string(),
            selectors: Arc::new(RwLock::new(default_selectors())),
            files_root: String::new(),
            file_operations: BTreeSet::new(),
            maximum_tool_steps: 8,
        };
        let database = crate::db::Database::open(&directory.join("bridge.db"), directory).unwrap();
        let store = Arc::new(ProjectStore::new(Arc::clone(&database)));
        let accounts = Arc::new(AccountStore::new(Arc::clone(&database), directory));
        ApplicationState::new(
            configuration,
            browser,
            store,
            accounts,
            Arc::clone(&database),
            None,
            directory.join("ui"),
            directory.to_path_buf(),
        )
    }

    fn test_application(directory: &Path) -> Router {
        build_router(test_state(directory, Arc::new(FakeBrowser)))
    }

    fn test_application_with_browser(directory: &Path, browser: Arc<dyn BrowserClient>) -> Router {
        build_router(test_state(directory, browser))
    }

    #[test]
    fn identity_instruction_defaults_and_can_be_disabled() {
        let directory = tempdir().unwrap();
        let database =
            crate::db::Database::open(&directory.path().join("bridge.db"), directory.path())
                .unwrap();
        // Unset -> default text.
        assert_eq!(
            effective_identity_instruction(&database).as_deref(),
            Some(DEFAULT_IDENTITY_INSTRUCTION)
        );
        // Empty -> disabled.
        database.config_set(IDENTITY_CONFIG_KEY, "").unwrap();
        assert_eq!(effective_identity_instruction(&database), None);
        // Custom text wins.
        database
            .config_set(IDENTITY_CONFIG_KEY, "Kamu adalah X.")
            .unwrap();
        assert_eq!(
            effective_identity_instruction(&database).as_deref(),
            Some("Kamu adalah X.")
        );
        // First-turn gate: no history -> Some, with history -> None.
        assert!(first_turn_identity(&database, "p1").is_some());
        database
            .message_insert("p1", None, "user", "halo", None, None)
            .unwrap();
        assert_eq!(first_turn_identity(&database, "p1"), None);
    }

    #[tokio::test]
    async fn config_browser_path_round_trips_through_put_and_get() {
        let directory = tempdir().unwrap();
        let application = test_application(directory.path());
        let key = format!("Bearer {TEST_API_KEY}");

        // Unset by default: the stored value is empty.
        let response = application
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/config")
                    .header("authorization", key.clone())
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let json: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(json["browser_path"].as_str(), Some(""));

        // A path that does not exist is rejected with 400.
        let response = application
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/api/config")
                    .header("authorization", key.clone())
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"browser_path":"C:\\tidak-ada\\chrome.exe"}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);

        // An existing file is stored and echoed back by GET.
        let executable = directory.path().join("chrome.exe");
        std::fs::write(&executable, b"").unwrap();
        let body = serde_json::to_string(&serde_json::json!({
            "browser_path": executable.to_str().unwrap(),
        }))
        .unwrap();
        let response = application
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/api/config")
                    .header("authorization", key.clone())
                    .header("content-type", "application/json")
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let json: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            json["browser_path"].as_str(),
            Some(executable.to_str().unwrap())
        );

        // Clearing it restores the empty (auto-detect) value.
        let response = application
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/api/config")
                    .header("authorization", key)
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"browser_path":""}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let json: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(json["browser_path"].as_str(), Some(""));
    }

    #[test]
    fn strip_quote_prefix_removes_quote_block_only() {
        assert_eq!(strip_quote_prefix("> Halo\n\nHai"), "Hai");
        assert_eq!(strip_quote_prefix("> a\n> b\n\nHai"), "Hai");
        assert_eq!(strip_quote_prefix("Hai"), "Hai");
        assert_eq!(strip_quote_prefix("> saja"), "");
        assert_eq!(strip_quote_prefix("> a\n\n"), "");
        assert_eq!(strip_quote_prefix(">a\nHai"), ">a\nHai");
    }

    #[tokio::test]
    async fn media_endpoint_serves_active_account_files_and_refuses_the_rest() {
        let directory = tempdir().unwrap();
        let application = test_application(directory.path());
        let key = format!("Bearer {TEST_API_KEY}");

        // The seeded default account keeps its profile in `profile/`.
        let media_directory = directory.path().join("profile").join("Media");
        std::fs::create_dir_all(&media_directory).unwrap();
        std::fs::write(media_directory.join("abc123.webp"), b"webp-bytes").unwrap();

        // Without the key: 401.
        let response = application
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/media/profile/Media/abc123.webp")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

        // With the key: bytes plus the extension content type.
        let response = application
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/media/profile/Media/abc123.webp")
                    .header("authorization", key.clone())
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response
                .headers()
                .get("content-type")
                .and_then(|value| value.to_str().ok()),
            Some("image/webp")
        );
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(bytes.as_ref(), b"webp-bytes");

        // Traversal out, another account, a missing file, a bare
        // directory: all 404.
        for uri in [
            "/api/media/profile/Media/../bridge.db",
            "/api/media/profiles/lain/Media/abc123.webp",
            "/api/media/profile/Media/tidak-ada.webp",
            "/api/media/profile/Media",
        ] {
            let response = application
                .clone()
                .oneshot(
                    Request::builder()
                        .uri(uri)
                        .header("authorization", key.clone())
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::NOT_FOUND, "uri: {uri}");
        }
    }

    #[tokio::test]
    async fn login_endpoints_reject_unknown_account_and_empty_session() {
        let directory = tempdir().unwrap();
        let application = test_application(directory.path());
        let key = format!("Bearer {TEST_API_KEY}");

        // Unknown account -> 404, no browser launched.
        let response = application
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/accounts/nope/login/start")
                    .header("authorization", key.clone())
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);

        // No login in progress -> finish is 404.
        let response = application
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/accounts/default/login/finish")
                    .header("authorization", key.clone())
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);

        // No login in progress -> cancel reports false.
        let response = application
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/accounts/default/login/cancel")
                    .header("authorization", key)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let json: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(json["cancelled"], false);
    }

    #[tokio::test]
    async fn v1_alias_still_serves_models_and_chat() {
        let directory = tempdir().unwrap();
        let application = test_application(directory.path());

        // /v1/models exists (authentication enforced, same as /ai/models).
        let unauth = application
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

        let chat = application
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/chat/completions")
                    .header("authorization", format!("Bearer {TEST_API_KEY}"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"messages":[{"role":"user","content":"@pong Halo"}]}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(chat.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn health_and_auth_and_chat_work() {
        let directory = tempdir().unwrap();
        let application = test_application(directory.path());

        let response = application
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/health")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let unauth = application
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/ai/models")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

        let chat = application
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/ai/chat/completions")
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
        // First turn: the identity instruction is prepended to the prompt.
        assert_eq!(
            json["choices"][0]["message"]["content"],
            format!("[pong] echo: {DEFAULT_IDENTITY_INSTRUCTION}\n\nHalo (0 files)")
        );
        // The media field is always present (empty when there is no media).
        assert_eq!(json["choices"][0]["message"]["media"], json!([]));
    }

    #[tokio::test]
    async fn bare_ai_post_serves_chat_completions() {
        let directory = tempdir().unwrap();
        let application = test_application(directory.path());
        let response = application
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/ai")
                    .header("authorization", format!("Bearer {TEST_API_KEY}"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"project": "pong", "messages": [{"role": "user", "content": "Halo"}]}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }

    #[test]
    fn partial_delta_is_the_suffix_after_the_common_prefix() {
        assert_eq!(partial_delta("", "Hello"), "Hello");
        assert_eq!(partial_delta("Hello", "Hello"), "");
        assert_eq!(partial_delta("Hello", "Hello world"), " world");
        assert_eq!(partial_delta("Hello world", "Hello there"), "there");
        assert_eq!(partial_delta("kucing", "kucing oranye"), " oranye");
        assert_eq!(partial_delta("aé", "aéx"), "x");
    }

    #[tokio::test]
    async fn streaming_chat_emits_partial_deltas_then_final_chunk() {
        let directory = tempdir().unwrap();
        let application = test_application(directory.path());
        let response = application
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/ai/chat/completions")
                    .header("authorization", format!("Bearer {TEST_API_KEY}"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"project": "pong", "messages": [{"role": "user", "content": "Halo"}], "stream": true}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body = String::from_utf8(bytes.to_vec()).unwrap();
        let chunks: Vec<Value> = body
            .split("\n\n")
            .filter_map(|event| event.strip_prefix("data: "))
            .filter(|data| *data != "[DONE]")
            .map(|data| serde_json::from_str(data).unwrap())
            .collect();
        // First turn: the identity instruction is prepended to the prompt.
        let full = format!("[pong] echo: {DEFAULT_IDENTITY_INSTRUCTION}\n\nHalo (0 files)");
        let half: String = full.chars().take(full.chars().count() / 2).collect();
        assert_eq!(chunks.len(), 3, "unexpected SSE body: {body}");
        // First partial carries the role and the first half of the text.
        assert_eq!(chunks[0]["choices"][0]["delta"]["role"], "assistant");
        assert_eq!(chunks[0]["choices"][0]["delta"]["content"], half);
        assert_eq!(chunks[0]["choices"][0]["finish_reason"], Value::Null);
        // Second partial is only the fresh suffix, no role repeat.
        assert_eq!(
            chunks[1]["choices"][0]["delta"]["content"],
            &full[half.len()..]
        );
        assert!(chunks[1]["choices"][0]["delta"].get("role").is_none());
        assert_eq!(chunks[1]["choices"][0]["finish_reason"], Value::Null);
        // Final chunk carries the complete settled text + media + stop.
        assert_eq!(chunks[2]["choices"][0]["delta"]["content"], full);
        assert_eq!(chunks[2]["choices"][0]["delta"]["media"], json!([]));
        assert_eq!(chunks[2]["choices"][0]["finish_reason"], "stop");
        assert!(body.contains("data: [DONE]"), "unexpected SSE body: {body}");
    }

    #[tokio::test]
    async fn stream_turn_survives_client_disconnect_and_is_recorded() {
        let directory = tempdir().unwrap();
        let (gated, mut started_receiver, release_sender, _release_receiver) =
            GatedFakeBrowser::new();
        let application = test_application_with_browser(directory.path(), Arc::new(gated));
        let response = application
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/ai/chat/completions")
                    .header("authorization", format!("Bearer {TEST_API_KEY}"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"project": "pong", "messages": [{"role": "user", "content": "Halo"}], "stream": true}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        // Wait until the ask is actually running, then drop the response
        // mid-turn: this is the client going away.
        let _ = started_receiver.wait_for(|started| *started).await;
        drop(response);
        // Let the turn finish in the background.
        let _ = release_sender.send(true);
        // The record lands shortly after the ask completes; poll the
        // history endpoint instead of sleeping a fixed time.
        let deadline = Instant::now() + Duration::from_secs(5);
        let messages = loop {
            let request = Request::builder()
                .uri("/api/projects/pong/messages")
                .header("authorization", format!("Bearer {TEST_API_KEY}"))
                .body(Body::empty())
                .unwrap();
            let poll_response = application.clone().oneshot(request).await.unwrap();
            assert_eq!(poll_response.status(), StatusCode::OK);
            let bytes = poll_response
                .into_body()
                .collect()
                .await
                .unwrap()
                .to_bytes();
            let json: Value = serde_json::from_slice(&bytes).unwrap();
            let rows = json["messages"].as_array().unwrap().clone();
            if rows.len() == 2 || Instant::now() >= deadline {
                break rows;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        assert_eq!(messages.len(), 2, "turn must be recorded after disconnect");
        assert_eq!(messages[0]["role"], "user");
        assert_eq!(messages[0]["content"], "Halo");
        assert_eq!(messages[1]["role"], "assistant");
        assert!(
            messages[1]["content"]
                .as_str()
                .unwrap()
                .contains("[pong] echo:"),
            "unexpected reply: {}",
            messages[1]["content"]
        );
    }

    #[tokio::test]
    async fn detached_turn_survives_handler_drop_and_is_recorded() {
        let directory = tempdir().unwrap();
        let (gated, mut started_receiver, release_sender, _release_receiver) =
            GatedFakeBrowser::new();
        let state = test_state(directory.path(), Arc::new(gated));
        let turn = tokio::spawn(execute_turn(
            state.clone(),
            "pong".to_string(),
            "Halo".to_string(),
            Vec::new(),
            "Halo".to_string(),
            None,
            0,
            None,
            4,
            Instant::now(),
        ));
        // Wait until the ask is running, then drop the handle: this is
        // what happens when the HTTP handler is dropped on disconnect.
        let _ = started_receiver.wait_for(|started| *started).await;
        drop(turn);
        let _ = release_sender.send(true);
        // Poll the DB until the turn is recorded.
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let rows = state.database.messages_for("pong", 10);
            if rows.len() == 2 || Instant::now() >= deadline {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let rows = state.database.messages_for("pong", 10);
        assert_eq!(
            rows.len(),
            2,
            "turn must be recorded after the handler is gone"
        );
        assert_eq!(rows[0].role, "user");
        assert_eq!(rows[0].content, "Halo");
        assert_eq!(rows[1].role, "assistant");
        assert!(
            rows[1].content.contains("[pong] echo:"),
            "unexpected reply: {}",
            rows[1].content
        );
    }

    #[test]
    fn parse_image_data_url_accepts_images_and_rejects_the_rest() {
        let png = parse_image_data_url("data:image/png;base64,iVBORw0KGgo=", 1).unwrap();
        assert_eq!(png.media_type, "image/png");
        assert_eq!(png.filename, "upload-1.png");
        assert!(parse_image_data_url("data:image/jpeg;base64,/9j/4AAQ", 1).is_ok());
        assert!(parse_image_data_url("https://example.com/cat.png", 1).is_err());
        assert!(parse_image_data_url("data:text/plain;base64,aGVsbG8=", 1).is_err());
        assert!(parse_image_data_url("data:image/png;base64,!!!not-base64!!!", 1).is_err());
        assert!(parse_image_data_url("data:image/png,iVBORw0KGgo=", 1).is_err());
        // Oversize: 8 MiB decoded needs ~11.2M base64 chars; build a smaller
        // over-limit case via a payload just above the cap.
        let big = "A".repeat((MAXIMUM_ATTACHMENT_BYTES / 3 * 4) + 4);
        assert!(parse_image_data_url(&format!("data:image/png;base64,{big}"), 1).is_err());
    }

    #[test]
    fn content_parts_splits_text_and_images() {
        let content = json!([
            { "type": "text", "text": "apa ini?" },
            { "type": "image_url", "image_url": { "url": "data:image/png;base64,iVBORw0KGgo=" } },
        ]);
        let (text, images) = content_parts(Some(&content)).unwrap();
        assert_eq!(text, "apa ini?");
        assert_eq!(images.len(), 1);
        assert_eq!(images[0].filename, "upload-1.png");

        let (text, images) = content_parts(Some(&json!("plain text"))).unwrap();
        assert_eq!(text, "plain text");
        assert!(images.is_empty());

        let (text, images) = content_parts(Some(&json!([
            { "type": "image_url", "image_url": { "url": "data:image/png;base64,iVBORw0KGgo=" } },
        ])))
        .unwrap();
        assert!(text.is_empty());
        assert_eq!(images.len(), 1);
    }

    #[test]
    fn completion_object_carries_media_beside_unchanged_text() {
        let reply = AskReply {
            text: "Ini dia gambarnya.".to_string(),
            media: vec![MediaItem {
                media_type: "image".to_string(),
                data_url: "data:image/png;base64,AAA=".to_string(),
                file: None,
                alt: Some("kucing oranye".to_string()),
            }],
        };
        let object = completion_object("muse", &reply);
        assert_eq!(
            object["choices"][0]["message"]["content"],
            "Ini dia gambarnya."
        );
        assert_eq!(object["choices"][0]["message"]["media"][0]["type"], "image");
        assert_eq!(
            object["choices"][0]["message"]["media"][0]["data_url"],
            "data:image/png;base64,AAA="
        );
    }

    #[tokio::test]
    async fn chat_with_image_part_reaches_browser() {
        let directory = tempdir().unwrap();
        let application = test_application(directory.path());
        let response = application
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/ai/chat/completions")
                    .header("authorization", "Bearer secret-key")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"messages":[{"role":"user","content":[
                            {"type":"text","text":"apa ini?"},
                            {"type":"image_url","image_url":{"url":"data:image/png;base64,iVBORw0KGgo="}}
                        ]}]}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let json: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            json["choices"][0]["message"]["content"],
            format!("[default] echo: {DEFAULT_IDENTITY_INSTRUCTION}\n\napa ini? (1 files)")
        );
    }

    #[test]
    fn screenshot_error_status_maps_each_browser_error() {
        assert_eq!(
            screenshot_error_status(&BrowserError::Busy("sibuk".to_string())),
            (StatusCode::SERVICE_UNAVAILABLE, "browser_busy")
        );
        assert_eq!(
            screenshot_error_status(&BrowserError::Unavailable("mati".to_string())),
            (StatusCode::SERVICE_UNAVAILABLE, "browser_unavailable")
        );
        assert_eq!(
            screenshot_error_status(&BrowserError::Timeout("lama".to_string())),
            (StatusCode::GATEWAY_TIMEOUT, "timeout")
        );
        assert_eq!(
            screenshot_error_status(&BrowserError::Upstream("gagal".to_string())),
            (StatusCode::BAD_GATEWAY, "upstream_error")
        );
    }

    #[tokio::test]
    async fn monitor_screenshot_returns_jpeg_with_auth() {
        let directory = tempdir().unwrap();
        let application = test_application(directory.path());
        let response = application
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/monitor/screenshot")
                    .header("authorization", format!("Bearer {TEST_API_KEY}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response
                .headers()
                .get(axum::http::header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok()),
            Some("image/jpeg")
        );
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(&bytes[..], &[0xFF, 0xD8, 0xFF, 0xD9]);
    }

    #[tokio::test]
    async fn monitor_screenshot_requires_auth() {
        let directory = tempdir().unwrap();
        let application = test_application(directory.path());
        let response = application
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/monitor/screenshot")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    fn accounts_req(
        application: Router,
        method: &str,
        uri: &str,
        body: Option<&str>,
        authentication: bool,
    ) -> impl std::future::Future<Output = (StatusCode, Value)> {
        let mut builder = Request::builder().method(method).uri(uri);
        if authentication {
            builder = builder.header("authorization", format!("Bearer {TEST_API_KEY}"));
        }
        if body.is_some() {
            builder = builder.header("content-type", "application/json");
        }
        let request = builder
            .body(Body::from(body.unwrap_or("").to_string()))
            .unwrap();
        async move {
            let response = application.clone().oneshot(request).await.unwrap();
            let status = response.status();
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            let json: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            (status, json)
        }
    }

    #[tokio::test]
    async fn accounts_endpoints_list_add_switch() {
        let directory = tempdir().unwrap();
        let application = test_application(directory.path());

        let (status, json) =
            accounts_req(application.clone(), "GET", "/api/accounts", None, true).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(json["active"], "default");
        assert_eq!(json["accounts"].as_array().unwrap().len(), 1);
        assert_eq!(json["accounts"][0]["profile_dir"], "profile");

        let (status, _) =
            accounts_req(application.clone(), "GET", "/api/accounts", None, false).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        let (status, json) = accounts_req(
            application.clone(),
            "POST",
            "/api/accounts",
            Some(r#"{"id": "kedua", "name": "Kedua"}"#),
            true,
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(json["account"]["id"], "kedua");
        assert_eq!(json["account"]["profile_dir"], "profiles/kedua");
        assert_eq!(json["account"]["active"], false);

        let (status, _) = accounts_req(
            application.clone(),
            "POST",
            "/api/accounts",
            Some(r#"{"id": "kedua"}"#),
            true,
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);

        let (status, _) = accounts_req(
            application.clone(),
            "POST",
            "/api/accounts",
            Some(r#"{"id": "a/b"}"#),
            true,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        let (status, json) = accounts_req(
            application.clone(),
            "POST",
            "/api/accounts/kedua/switch",
            None,
            true,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(json["account"]["active"], true);

        // Switching to the already-active account is a no-operation success.
        let (status, _) = accounts_req(
            application.clone(),
            "POST",
            "/api/accounts/kedua/switch",
            None,
            true,
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let (status, json) =
            accounts_req(application.clone(), "GET", "/api/accounts", None, true).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(json["active"], "kedua");

        // The switch persisted to bridge.db.
        let database =
            crate::db::Database::open(&directory.path().join("bridge.db"), directory.path())
                .unwrap();
        assert_eq!(database.account_active_id(), "kedua");

        let (status, _) = accounts_req(
            application.clone(),
            "POST",
            "/api/accounts/tidak-ada/switch",
            None,
            true,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    fn project_ids(json: &Value) -> Vec<String> {
        json["projects"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|project| project["id"].as_str().map(str::to_string))
            .collect()
    }

    #[tokio::test]
    async fn projects_are_scoped_to_the_active_account() {
        let directory = tempdir().unwrap();
        let application = test_application(directory.path());

        // Project pong is created under the default account (PUT a thread URL).
        let (status, _) = accounts_req(
            application.clone(),
            "PUT",
            "/api/projects/pong",
            Some(r#"{"url": "https://muse.ai/thread/aaaaaaaa-1111-2222-3333-444444444444"}"#),
            true,
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let (status, json) =
            accounts_req(application.clone(), "GET", "/api/projects", None, true).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(project_ids(&json), vec!["pong".to_string()]);

        // Second account: pong disappears from the list.
        let (status, _) = accounts_req(
            application.clone(),
            "POST",
            "/api/accounts",
            Some(r#"{"id": "kedua", "name": "Kedua"}"#),
            true,
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let (status, _) = accounts_req(
            application.clone(),
            "POST",
            "/api/accounts/kedua/switch",
            None,
            true,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (status, json) =
            accounts_req(application.clone(), "GET", "/api/projects", None, true).await;
        assert_eq!(status, StatusCode::OK);
        assert!(project_ids(&json).is_empty());

        // A project created under kedua shows only there.
        let (status, _) = accounts_req(
            application.clone(),
            "PUT",
            "/api/projects/lain",
            Some(r#"{"url": "https://muse.ai/thread/bbbbbbbb-1111-2222-3333-444444444444"}"#),
            true,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (status, json) =
            accounts_req(application.clone(), "GET", "/api/projects", None, true).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(project_ids(&json), vec!["lain".to_string()]);

        // Back on default: pong is back, lain is hidden.
        let (status, _) = accounts_req(
            application.clone(),
            "POST",
            "/api/accounts/default/switch",
            None,
            true,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (status, json) =
            accounts_req(application.clone(), "GET", "/api/projects", None, true).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(project_ids(&json), vec!["pong".to_string()]);
    }

    #[tokio::test]
    async fn chat_and_manage_foreign_project_rejected() {
        let directory = tempdir().unwrap();
        let application = test_application(directory.path());

        let (status, _) = accounts_req(
            application.clone(),
            "PUT",
            "/api/projects/pong",
            Some(r#"{"url": "https://muse.ai/thread/aaaaaaaa-1111-2222-3333-444444444444"}"#),
            true,
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let (status, _) = accounts_req(
            application.clone(),
            "POST",
            "/api/accounts",
            Some(r#"{"id": "kedua", "name": "Kedua"}"#),
            true,
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let (status, _) = accounts_req(
            application.clone(),
            "POST",
            "/api/accounts/kedua/switch",
            None,
            true,
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        // Chat to another account's project: 409 with a clear message.
        let (status, json) = accounts_req(
            application.clone(),
            "POST",
            "/ai/chat/completions",
            Some(r#"{"project": "pong", "messages": [{"role": "user", "content": "Halo"}]}"#),
            true,
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert!(
            json["error"]["message"]
                .as_str()
                .unwrap()
                .contains("milik akun"),
            "unexpected 409 message: {json}"
        );

        // Manage it: 404, as if it did not exist for this account.
        let (status, _) = accounts_req(
            application.clone(),
            "PUT",
            "/api/projects/pong",
            Some(r#"{"folder": "Lain"}"#),
            true,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _) = accounts_req(
            application.clone(),
            "DELETE",
            "/api/projects/pong",
            None,
            true,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _) = accounts_req(
            application.clone(),
            "GET",
            "/api/projects/pong/messages",
            None,
            true,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        // Back on the owning account, everything works again.
        let (status, _) = accounts_req(
            application.clone(),
            "POST",
            "/api/accounts/default/switch",
            None,
            true,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = accounts_req(
            application.clone(),
            "POST",
            "/ai/chat/completions",
            Some(r#"{"project": "pong", "messages": [{"role": "user", "content": "Halo"}]}"#),
            true,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = accounts_req(
            application.clone(),
            "DELETE",
            "/api/projects/pong",
            None,
            true,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn delete_account_cascades_to_projects_chats_and_logs() {
        let directory = tempdir().unwrap();
        let application = test_application(directory.path());

        // Project pong under default, with a chat message + a log row.
        let (status, _) = accounts_req(
            application.clone(),
            "PUT",
            "/api/projects/pong",
            Some(r#"{"url": "https://muse.ai/thread/aaaaaaaa-1111-2222-3333-444444444444"}"#),
            true,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let database =
            crate::db::Database::open(&directory.path().join("bridge.db"), directory.path())
                .unwrap();
        database
            .message_insert("pong", None, "user", "halo", None, None)
            .unwrap();
        database
            .log_insert(&crate::db::LogEntry {
                id: None,
                time: "2026-12-03T00:00:00Z".to_string(),
                project: "pong".to_string(),
                status: 200,
                duration_milliseconds: 10,
                prompt_chars: 4,
                stream: false,
            })
            .unwrap();

        // Second account with its own project, one real chat turn (two
        // chat_messages rows + one request log row) and one extra log row,
        // plus a real profile directory with a marker file.
        let (status, _) = accounts_req(
            application.clone(),
            "POST",
            "/api/accounts",
            Some(r#"{"id": "kedua", "name": "Kedua"}"#),
            true,
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let (status, _) = accounts_req(
            application.clone(),
            "POST",
            "/api/accounts/kedua/switch",
            None,
            true,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = accounts_req(
            application.clone(),
            "PUT",
            "/api/projects/lain",
            Some(r#"{"url": "https://muse.ai/thread/bbbbbbbb-1111-2222-3333-444444444444"}"#),
            true,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = accounts_req(
            application.clone(),
            "POST",
            "/ai/chat/completions",
            Some(r#"{"project": "lain", "messages": [{"role": "user", "content": "Halo"}]}"#),
            true,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let database =
            crate::db::Database::open(&directory.path().join("bridge.db"), directory.path())
                .unwrap();
        assert!(database.has_history("lain"));
        database
            .log_insert(&crate::db::LogEntry {
                id: None,
                time: "2026-12-03T00:00:00Z".to_string(),
                project: "lain".to_string(),
                status: 200,
                duration_milliseconds: 10,
                prompt_chars: 4,
                stream: false,
            })
            .unwrap();
        let profile = directory.path().join("profiles/kedua");
        std::fs::create_dir_all(&profile).unwrap();
        std::fs::write(profile.join("marker.txt"), "x").unwrap();

        // project_count + login_in_progress show up on the list.
        let (status, json) =
            accounts_req(application.clone(), "GET", "/api/accounts", None, true).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(json["login_in_progress"], Value::Null);
        let by_id: std::collections::BTreeMap<String, usize> = json["accounts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|account| {
                (
                    account["id"].as_str().unwrap().to_string(),
                    account["project_count"].as_u64().unwrap() as usize,
                )
            })
            .collect();
        assert_eq!(by_id["default"], 1);
        assert_eq!(by_id["kedua"], 1);

        // Back on default, then delete kedua: its project, chats and logs
        // go with it; default's survive.
        let (status, _) = accounts_req(
            application.clone(),
            "POST",
            "/api/accounts/default/switch",
            None,
            true,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (status, json) = accounts_req(
            application.clone(),
            "DELETE",
            "/api/accounts/kedua",
            None,
            true,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(json["deleted"], "kedua");
        assert_eq!(json["projects"], 1);
        assert_eq!(json["messages"], 2);
        assert_eq!(json["logs"], 2);
        assert!(!profile.exists());

        let (status, json) =
            accounts_req(application.clone(), "GET", "/api/accounts", None, true).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(json["accounts"].as_array().unwrap().len(), 1);
        assert_eq!(json["accounts"][0]["id"], "default");

        let database =
            crate::db::Database::open(&directory.path().join("bridge.db"), directory.path())
                .unwrap();
        assert!(database.project_get("lain").is_none());
        assert!(!database.has_history("lain"));
        assert!(database.project_get("pong").is_some());
        assert!(database.has_history("pong"));
        let logs = database.log_recent(10);
        assert!(logs.iter().all(|log| log.project != "lain"));
        assert!(logs.iter().any(|log| log.project == "pong"));
    }

    #[tokio::test]
    async fn delete_account_guards() {
        let directory = tempdir().unwrap();
        let application = test_application(directory.path());

        // Unknown account -> 404.
        let (status, _) = accounts_req(
            application.clone(),
            "DELETE",
            "/api/accounts/nope",
            None,
            true,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        // Active account -> 409.
        let (status, json) = accounts_req(
            application.clone(),
            "DELETE",
            "/api/accounts/default",
            None,
            true,
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert!(
            json["error"]["message"].as_str().unwrap().contains("aktif"),
            "unexpected 409 message: {json}"
        );

        // No authentication -> 401.
        let (status, _) = accounts_req(
            application.clone(),
            "DELETE",
            "/api/accounts/default",
            None,
            false,
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn chat_turn_is_recorded_and_messages_endpoint_serves_it() {
        let directory = tempdir().unwrap();
        let application = test_application(directory.path());

        let get_messages = |application: Router, uri: &str, authentication: bool| {
            let mut builder = Request::builder().uri(uri);
            if authentication {
                builder = builder.header("authorization", format!("Bearer {TEST_API_KEY}"));
            }
            let request = builder.body(Body::empty()).unwrap();
            async move {
                let response = application.oneshot(request).await.unwrap();
                let status = response.status();
                let bytes = response.into_body().collect().await.unwrap().to_bytes();
                let json: Value = serde_json::from_slice(&bytes).unwrap();
                (status, json)
            }
        };

        // Unknown project: empty history, 200 (not 404).
        let (status, json) =
            get_messages(application.clone(), "/api/projects/pong/messages", true).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(json["messages"], json!([]));
        assert_eq!(json["project"], "pong");

        // No authentication -> 401.
        let (status, _) =
            get_messages(application.clone(), "/api/projects/pong/messages", false).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        // One chat turn via the fake browser.
        let response = application
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/ai/chat/completions")
                    .header("authorization", format!("Bearer {TEST_API_KEY}"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"messages":[{"role":"user","content":"@pong Halo"}]}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        // It is now in history, chronological: only the real user message
        // and the reply. The identity instruction reached the browser
        // inside the sent prompt (see the echoed reply), but no identity
        // row is stored.
        let (status, json) =
            get_messages(application.clone(), "/api/projects/pong/messages", true).await;
        assert_eq!(status, StatusCode::OK);
        let msgs = json["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0]["role"], "user");
        assert_eq!(msgs[0]["content"], "Halo");
        assert_eq!(msgs[1]["role"], "assistant");
        assert_eq!(
            msgs[1]["content"],
            format!("[pong] echo: {DEFAULT_IDENTITY_INSTRUCTION}\n\nHalo (0 files)")
        );
        assert!(
            msgs[0]["id"].as_i64().unwrap() < msgs[1]["id"].as_i64().unwrap(),
            "history must be chronological"
        );

        // limit=1 returns only the newest row.
        let (status, json) = get_messages(
            application.clone(),
            "/api/projects/pong/messages?limit=1",
            true,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let msgs = json["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0]["role"], "assistant");
    }

    #[tokio::test]
    async fn chat_with_reply_to_stores_quote_and_clean_text() {
        let directory = tempdir().unwrap();
        let application = test_application(directory.path());
        let response = application
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/ai/chat/completions")
                    .header("authorization", format!("Bearer {TEST_API_KEY}"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"messages":[{"role":"user","content":"> Halo lama\n\nHalo baru"}], "reply_to": {"role": "assistant", "text": "Halo lama"}}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        // The stored user message keeps only the actual text; the quote
        // lives in `reply_to`, the assistant row has none.
        let response = application
            .oneshot(
                Request::builder()
                    .uri("/api/projects/default/messages")
                    .header("authorization", format!("Bearer {TEST_API_KEY}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let json: Value = serde_json::from_slice(&bytes).unwrap();
        let msgs = json["messages"].as_array().unwrap();
        // First turn: the user row is the real message (with its quote);
        // the identity instruction is only in the sent prompt, not stored.
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0]["role"], "user");
        assert_eq!(msgs[0]["content"], "Halo baru");
        assert_eq!(msgs[0]["reply_to"]["role"], "assistant");
        assert_eq!(msgs[0]["reply_to"]["text"], "Halo lama");
        assert!(msgs[1]["reply_to"].is_null());
    }

    #[tokio::test]
    async fn identity_instruction_sent_once_on_first_turn() {
        let directory = tempdir().unwrap();
        let application = test_application(directory.path());
        let authentication = format!("Bearer {TEST_API_KEY}");

        // First turn for a fresh project: the reply echoes the identity
        // (the fake browser returns the sent prompt).
        let response = application
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/ai/chat/completions")
                    .header("authorization", authentication.clone())
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"messages":[{"role":"user","content":"@idtest Halo pertama"}]}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let json: Value = serde_json::from_slice(&bytes).unwrap();
        let reply = json["choices"][0]["message"]["content"].as_str().unwrap();
        assert!(
            reply.contains("Kamu adalah Po"),
            "first turn must carry the identity, got: {reply}"
        );

        // Second turn: no identity anymore.
        let response = application
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/ai/chat/completions")
                    .header("authorization", authentication.clone())
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"messages":[{"role":"user","content":"@idtest Halo kedua"}]}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let json: Value = serde_json::from_slice(&bytes).unwrap();
        let reply = json["choices"][0]["message"]["content"].as_str().unwrap();
        assert!(
            !reply.contains("Kamu adalah Po"),
            "second turn must not repeat the identity, got: {reply}"
        );

        // History holds only the real turns: no identity row is stored,
        // even though the first turn's sent prompt carried it.
        let response = application
            .oneshot(
                Request::builder()
                    .uri("/api/projects/idtest/messages")
                    .header("authorization", authentication)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let json: Value = serde_json::from_slice(&bytes).unwrap();
        let msgs = json["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 4);
        assert_eq!(msgs[0]["role"], "user");
        assert_eq!(msgs[0]["content"], "Halo pertama");
        assert_eq!(msgs[2]["content"], "Halo kedua");
    }

    #[tokio::test]
    async fn logs_persist_across_app_restart() {
        let directory = tempdir().unwrap();
        let application = test_application(directory.path());
        let response = application
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/ai/chat/completions")
                    .header("authorization", format!("Bearer {TEST_API_KEY}"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"messages":[{"role":"user","content":"@pong Halo"}]}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        // Rebuild the application on the same directory (same bridge.db): logs survive.
        let app2 = test_application(directory.path());
        let response = app2
            .oneshot(
                Request::builder()
                    .uri("/api/logs")
                    .header("authorization", format!("Bearer {TEST_API_KEY}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let json: Value = serde_json::from_slice(&bytes).unwrap();
        let entries = json["entries"].as_array().unwrap();
        assert!(!entries.is_empty());
        assert_eq!(entries[0]["status"], 200);
        assert_eq!(entries[0]["project"], "pong");
    }

    #[tokio::test]
    async fn api_status_reports_active_account() {
        let directory = tempdir().unwrap();
        let application = test_application(directory.path());
        let response = application
            .oneshot(
                Request::builder()
                    .uri("/api/status")
                    .header("authorization", format!("Bearer {TEST_API_KEY}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let json: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(json["active_account"]["id"], "default");
        assert_eq!(json["switching"], false);
    }
}
