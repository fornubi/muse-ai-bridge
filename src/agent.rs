use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::sync::LazyLock;

use globset::{Glob, GlobSet, GlobSetBuilder};
use regex::Regex;
use thiserror::Error;
use tokio::sync::mpsc;

use crate::browser::{AskReply, Attachment};
use crate::localfs::{DirEntry, FilesystemError, LocalFilesystem, MAXIMUM_READ_CHARS, clean_path};

pub const TOOL_OPERATIONS: &[&str] = &["list", "read", "write", "mkdir", "move", "copy", "delete"];
pub const DEFAULT_FILE_OPERATIONS: &[&str] = &["list", "read", "write", "mkdir", "move", "copy"];

const SENSITIVE_NAME_PATTERNS: &[&str] = &[
    ".env", ".env.*", "*.pem", "*.key", "*.p12", "id_rsa*", "*.kdbx",
];

const PROTOCOL_MARKERS: &[&str] = &[
    "[Project tools]",
    "[End of project tools]",
    "[Tool results]",
];

static TAG_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?ms)^[ \t]*<tool\b(?P<attrs>[^>]*?)\s*(?:/>|>(?P<body>.*?)</tool>)"#).unwrap()
});
static ATTR_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"([a-z_]+)\s*=\s*"([^"]*)""#).unwrap());
static FENCE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)^```[^\n`]*\n(.*)\n```$").unwrap());

static SENSITIVE_GLOBS: LazyLock<GlobSet> = LazyLock::new(|| {
    let mut builder = GlobSetBuilder::new();
    for pat in SENSITIVE_NAME_PATTERNS {
        builder.add(Glob::new(pat).unwrap());
    }
    builder.build().unwrap()
});

#[derive(Debug, Error)]
#[error("{0}")]
pub struct ToolError(pub String);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCall {
    pub name: String,
    pub attrs: BTreeMap<String, String>,
    pub body: Option<String>,
}

pub fn validate_file_operations(operations: &BTreeSet<String>) -> Result<(), String> {
    let unknown: Vec<&str> = operations
        .iter()
        .map(String::as_str)
        .filter(|operation| !TOOL_OPERATIONS.contains(operation))
        .collect();
    if unknown.is_empty() {
        Ok(())
    } else {
        Err(format!("unknown file operations: {}", unknown.join(", ")))
    }
}

pub fn protocol_text(allowed_operations: &BTreeSet<String>, folder: &str) -> String {
    let operations = allowed_operations
        .iter()
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    let folder_label = if folder.is_empty() {
        "the root folder (all projects)"
    } else {
        folder
    };
    format!(
        "[Project tools]\n\
You can read and edit files in the user's project folder: {folder_label}\n\
All paths are relative to that folder. The tools run on the user's machine.\n\
To use tools, put tool tags at the start of lines in your reply and do not write anything\n\
after them. The results come back in the next message.\n\n\
  <tool name=\"list\" path=\"src\"/>\n\
  <tool name=\"read\" path=\"src/app.js\"/>\n\
  <tool name=\"write\" path=\"src/new.py\">\n\
  ...the COMPLETE new content of the file...\n\
  </tool>\n\
  <tool name=\"mkdir\" path=\"src/utils\"/>\n\
  <tool name=\"move\" from=\"a.txt\" to=\"b.txt\"/>\n\
  <tool name=\"copy\" from=\"a.txt\" to=\"c.txt\"/>\n\
  <tool name=\"delete\" path=\"old.txt\"/>\n\n\
Rules:\n\
- Paths are relative to the project root. No absolute paths and no \"..\".\n\
- \"write\" replaces the whole file. Read the file first, then send the full new content.\n\
- Put the content of \"write\" inside one fenced code block with the language name, for example\n\
  ```html ... ```, so indentation is kept exactly.\n\
- Allowed tools: {operations}.\n\
- When the task is finished, reply normally with no tool tags.\n\
[End of project tools]\n"
    )
}

fn strip_code_fence(body: &str) -> String {
    let trimmed = body.trim_matches('\n');
    if let Some(caps) = FENCE_RE.captures(trimmed) {
        caps[1].to_string()
    } else {
        body.to_string()
    }
}

pub fn parse_tool_calls(text: &str) -> Vec<ToolCall> {
    if PROTOCOL_MARKERS.iter().any(|marker| text.contains(marker)) {
        return Vec::new();
    }
    let mut calls = Vec::new();
    for caps in TAG_RE.captures_iter(text) {
        let mut attrs = BTreeMap::new();
        for attr_cap in ATTR_RE.captures_iter(&caps["attrs"]) {
            attrs.insert(attr_cap[1].to_string(), attr_cap[2].to_string());
        }
        let name = attrs.remove("name").unwrap_or_default();
        let body = caps.name("body").map(|capture| {
            let mut body_text = capture.as_str();
            body_text = body_text.strip_prefix('\n').unwrap_or(body_text);
            body_text = body_text.strip_suffix('\n').unwrap_or(body_text);
            strip_code_fence(body_text)
        });
        calls.push(ToolCall { name, attrs, body });
    }
    calls
}

#[derive(Debug, Clone)]
pub struct ScopedFilesystem {
    filesystem: LocalFilesystem,
    folder: String,
}

impl ScopedFilesystem {
    pub fn new(filesystem: LocalFilesystem, folder: &str) -> Result<Self, FilesystemError> {
        Ok(Self {
            filesystem,
            folder: clean_path(folder)?,
        })
    }

    fn inside(&self, raw: &str) -> Result<String, FilesystemError> {
        let rel = clean_path(raw)?;
        if rel.is_empty() {
            return Err(FilesystemError(
                "this needs a path inside the project folder, not the folder itself".to_string(),
            ));
        }
        Ok(if self.folder.is_empty() {
            rel
        } else {
            format!("{}/{rel}", self.folder)
        })
    }

    pub fn list(&self, path: &str) -> Result<Vec<DirEntry>, FilesystemError> {
        let rel = clean_path(path)?;
        if !self.folder.is_empty() && !rel.is_empty() {
            self.filesystem.list(&format!("{}/{rel}", self.folder))
        } else if !self.folder.is_empty() {
            self.filesystem.list(&self.folder)
        } else {
            self.filesystem.list(&rel)
        }
    }

    pub fn read(&self, path: &str) -> Result<(String, usize), FilesystemError> {
        self.filesystem.read(&self.inside(path)?)
    }

    pub fn write(&self, path: &str, content: &str) -> Result<usize, FilesystemError> {
        self.filesystem.write(&self.inside(path)?, content)
    }

    pub fn mkdir(&self, path: &str) -> Result<(), FilesystemError> {
        self.filesystem.mkdir(&self.inside(path)?)
    }

    pub fn move_path(&self, source: &str, destination: &str) -> Result<(), FilesystemError> {
        self.filesystem
            .move_path(&self.inside(source)?, &self.inside(destination)?)
    }

    pub fn copy(&self, source: &str, destination: &str) -> Result<(), FilesystemError> {
        self.filesystem
            .copy(&self.inside(source)?, &self.inside(destination)?)
    }

    pub fn delete(&self, path: &str) -> Result<(), FilesystemError> {
        self.filesystem.delete(&self.inside(path)?)
    }
}

#[derive(Debug, Clone)]
pub struct Policy {
    pub allowed_operations: BTreeSet<String>,
}

impl Policy {
    pub fn new(allowed_operations: BTreeSet<String>) -> Result<Self, String> {
        validate_file_operations(&allowed_operations)?;
        Ok(Self { allowed_operations })
    }

    pub fn check_operation(&self, operation: &str) -> Result<(), ToolError> {
        if !TOOL_OPERATIONS.contains(&operation) {
            return Err(ToolError(format!("unknown tool '{operation}'")));
        }
        if !self.allowed_operations.contains(operation) {
            return Err(ToolError(format!(
                "tool '{operation}' is turned off for this bridge"
            )));
        }
        Ok(())
    }

    pub fn check_path(&self, path: &str) -> Result<(), ToolError> {
        if path.is_empty() {
            return Ok(());
        }
        let parts: Vec<&str> = path.split('/').collect();
        if parts.contains(&".git") {
            return Err(ToolError("the .git folder is not accessible".to_string()));
        }
        if let Some(last) = parts.last()
            && SENSITIVE_GLOBS.is_match(last.to_lowercase())
        {
            return Err(ToolError(format!(
                "'{last}' looks like a secret file and is blocked"
            )));
        }
        Ok(())
    }
}

fn attribute<'a>(
    call: &'a ToolCall,
    name: &str,
    default: Option<&'a str>,
) -> Result<&'a str, ToolError> {
    if let Some(value) = call.attrs.get(name) {
        return Ok(value.as_str());
    }
    if let Some(default_value) = default {
        return Ok(default_value);
    }
    Err(ToolError(format!(
        "missing attribute '{name}' in <tool name=\"{}\">",
        call.name
    )))
}

pub fn execute_tool_call(
    call: &ToolCall,
    filesystem: &ScopedFilesystem,
    policy: &Policy,
) -> String {
    let mut label = if call.name.is_empty() {
        "?".to_string()
    } else {
        call.name.clone()
    };

    let outcome: Result<String, String> = (|| {
        policy
            .check_operation(&call.name)
            .map_err(|error| error.to_string())?;
        match call.name.as_str() {
            "list" => {
                let path = clean_path(
                    attribute(call, "path", Some("")).map_err(|error| error.to_string())?,
                )
                .map_err(|error| error.to_string())?;
                policy
                    .check_path(&path)
                    .map_err(|error| error.to_string())?;
                let entries = filesystem.list(&path).map_err(|error| error.to_string())?;
                let lines: Vec<String> = entries
                    .into_iter()
                    .map(|entry| {
                        let prefix = if entry.kind == "dir" { "dir " } else { "file" };
                        let suffix = if entry.kind == "dir" { "/" } else { "" };
                        format!("{prefix} {}{suffix}", entry.name)
                    })
                    .collect();
                label = format!("list {}", if path.is_empty() { "/" } else { &path });
                Ok(if lines.is_empty() {
                    "(empty folder)".to_string()
                } else {
                    lines.join("\n")
                })
            }
            "read" => {
                let path =
                    clean_path(attribute(call, "path", None).map_err(|error| error.to_string())?)
                        .map_err(|error| error.to_string())?;
                policy
                    .check_path(&path)
                    .map_err(|error| error.to_string())?;
                let (mut text, size) = filesystem.read(&path).map_err(|error| error.to_string())?;
                let mut note = "";
                if text.chars().count() > MAXIMUM_READ_CHARS {
                    text = text.chars().take(MAXIMUM_READ_CHARS).collect();
                    note = " [truncated]";
                }
                label = format!("read {path}");
                Ok(format!(
                    "--- {path} ({size} bytes){note} ---\n{text}\n--- end of {path} ---"
                ))
            }
            "write" => {
                let path =
                    clean_path(attribute(call, "path", None).map_err(|error| error.to_string())?)
                        .map_err(|error| error.to_string())?;
                policy
                    .check_path(&path)
                    .map_err(|error| error.to_string())?;
                let written = filesystem
                    .write(&path, call.body.as_deref().unwrap_or(""))
                    .map_err(|error| error.to_string())?;
                label = format!("write {path}");
                Ok(format!("ok: wrote {written} bytes to {path}"))
            }
            "mkdir" => {
                let path =
                    clean_path(attribute(call, "path", None).map_err(|error| error.to_string())?)
                        .map_err(|error| error.to_string())?;
                policy
                    .check_path(&path)
                    .map_err(|error| error.to_string())?;
                filesystem.mkdir(&path).map_err(|error| error.to_string())?;
                label = format!("mkdir {path}");
                Ok(format!("ok: folder {path} ready"))
            }
            operation @ ("move" | "copy") => {
                let source =
                    clean_path(attribute(call, "from", None).map_err(|error| error.to_string())?)
                        .map_err(|error| error.to_string())?;
                let destination =
                    clean_path(attribute(call, "to", None).map_err(|error| error.to_string())?)
                        .map_err(|error| error.to_string())?;
                policy
                    .check_path(&source)
                    .map_err(|error| error.to_string())?;
                policy
                    .check_path(&destination)
                    .map_err(|error| error.to_string())?;
                if operation == "move" {
                    filesystem
                        .move_path(&source, &destination)
                        .map_err(|error| error.to_string())?;
                } else {
                    filesystem
                        .copy(&source, &destination)
                        .map_err(|error| error.to_string())?;
                }
                label = format!("{operation} {source} -> {destination}");
                Ok(format!("ok: {operation} {source} -> {destination}"))
            }
            "delete" => {
                let path =
                    clean_path(attribute(call, "path", None).map_err(|error| error.to_string())?)
                        .map_err(|error| error.to_string())?;
                policy
                    .check_path(&path)
                    .map_err(|error| error.to_string())?;
                filesystem
                    .delete(&path)
                    .map_err(|error| error.to_string())?;
                label = format!("delete {path}");
                Ok(format!("ok: deleted {path}"))
            }
            other => Err(format!("unknown tool '{other}'")),
        }
    })();

    match outcome {
        Ok(response) => {
            eprintln!("tool {label}: ok");
            response
        }
        Err(error) => {
            eprintln!("tool {label}: refused or failed");
            format!("error: {error}")
        }
    }
}

pub fn format_results(results: &[(ToolCall, String)]) -> String {
    let mut parts = vec!["[Tool results]".to_string()];
    for (i, (call, result)) in results.iter().enumerate() {
        parts.push(format!("({}) {}:\n{}", i + 1, call.name, result));
    }
    parts.push(
        "Continue the task. Send more tool tags if needed, or reply normally when done."
            .to_string(),
    );
    parts.join("\n\n")
}

/// Run one submit round, forwarding live partial reply text to
/// `progress` while the round is running. A round's partials are only
/// forwarded while the round's text so far contains no tool calls, so a
/// tool round is never shown to the user: its reply only reaches the UI
/// as tool input, never as visible text. The gate is per snapshot — a
/// tool tag usually opens the round, so nothing leaks at all; prose
/// written before a later tag can leak briefly, and the authoritative
/// final reply (full text) replaces it when the turn finishes.
async fn run_submit_round<F, Fut, E>(
    submit: &mut F,
    prompt: String,
    attachments: Vec<Attachment>,
    progress: &Option<mpsc::Sender<String>>,
) -> Result<AskReply, E>
where
    F: FnMut(String, Vec<Attachment>, Option<mpsc::Sender<String>>) -> Fut,
    Fut: Future<Output = Result<AskReply, E>>,
{
    let (round_sender, mut round_receiver) = mpsc::channel::<String>(64);
    let mut submit_future = std::pin::pin!(submit(prompt, attachments, Some(round_sender)));
    loop {
        tokio::select! {
            result = &mut submit_future => {
                // Drain stragglers the round sent just before returning:
                // without this, a snapshot buffered at the same instant
                // as the reply is lost when the loop breaks.
                while let Ok(snapshot) = round_receiver.try_recv() {
                    if let Some(sink) = progress {
                        if parse_tool_calls(&snapshot).is_empty() {
                            let _ = sink.try_send(snapshot);
                        }
                    }
                }
                break result;
            }
            Some(snapshot) = round_receiver.recv() => {
                if let Some(sink) = progress {
                    if parse_tool_calls(&snapshot).is_empty() {
                        let _ = sink.try_send(snapshot);
                    }
                }
            }
        }
    }
}

pub async fn run_agent<F, Fut, E>(
    first_prompt: String,
    first_attachments: Vec<Attachment>,
    mut submit: F,
    filesystem: &ScopedFilesystem,
    policy: &Policy,
    maximum_steps: usize,
    progress: Option<mpsc::Sender<String>>,
) -> Result<AskReply, E>
where
    F: FnMut(String, Vec<Attachment>, Option<mpsc::Sender<String>>) -> Fut,
    Fut: Future<Output = Result<AskReply, E>>,
{
    let mut reply =
        run_submit_round(&mut submit, first_prompt, first_attachments, &progress).await?;
    let mut previous: Option<Vec<ToolCall>> = None;
    for _ in 0..maximum_steps {
        let calls = parse_tool_calls(&reply.text);
        if calls.is_empty() {
            return Ok(reply);
        }
        if previous.as_ref() == Some(&calls) {
            eprintln!("tool loop: Muse repeated the same calls; stopping");
            return Ok(AskReply {
                text: format!(
                    "{}\n\n[Stopped: Muse repeated the same tool calls.]",
                    reply.text
                ),
                // Media (if any) came from an intermediate tool-step reply;
                // only the final reply's media is kept.
                media: Vec::new(),
            });
        }
        previous = Some(calls.clone());
        let results: Vec<(ToolCall, String)> = calls
            .into_iter()
            .map(|call| {
                let response = execute_tool_call(&call, filesystem, policy);
                (call, response)
            })
            .collect();
        reply =
            run_submit_round(&mut submit, format_results(&results), Vec::new(), &progress).await?;
    }
    if !parse_tool_calls(&reply.text).is_empty() {
        return Ok(AskReply {
            text: format!(
                "{}\n\n[Stopped: the tool step limit was reached.]",
                reply.text
            ),
            media: Vec::new(),
        });
    }
    Ok(reply)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn parse_self_closing_and_fenced_write() {
        let reply = r#"
<tool name="read" path="src/main.rs"/>
<tool name="write" path="src/new.py">
```python
def hi():
    print("hello")
```
</tool>
"#;
        let calls = parse_tool_calls(reply);
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].name, "read");
        assert_eq!(calls[0].attrs.get("path").unwrap(), "src/main.rs");
        assert_eq!(calls[1].name, "write");
        assert_eq!(
            calls[1].body.as_deref(),
            Some("def hi():\n    print(\"hello\")")
        );
    }

    #[test]
    fn policy_blocks_git_and_secrets() {
        let operations = DEFAULT_FILE_OPERATIONS
            .iter()
            .map(|operation| (*operation).to_string())
            .collect();
        let policy = Policy::new(operations).unwrap();
        assert!(policy.check_path(".git/config").is_err());
        assert!(policy.check_path("sub/.env.local").is_err());
        assert!(policy.check_path("cert.pem").is_err());
        assert!(policy.check_operation("delete").is_err());
        assert!(policy.check_path("src/main.rs").is_ok());
    }

    #[tokio::test]
    async fn run_agent_executes_tool_and_returns_final_reply() {
        let directory = tempdir().unwrap();
        let lfs = LocalFilesystem::new(directory.path()).unwrap();
        lfs.mkdir("proj").unwrap();
        lfs.write("proj/hello.txt", "abc").unwrap();
        let scoped = ScopedFilesystem::new(lfs, "proj").unwrap();
        let operations = DEFAULT_FILE_OPERATIONS
            .iter()
            .map(|operation| (*operation).to_string())
            .collect();
        let policy = Policy::new(operations).unwrap();

        let mut step = 0usize;
        let final_reply = run_agent(
            "read hello.txt".to_string(),
            Vec::new(),
            |message, _attachments, _progress| {
                step += 1;
                async move {
                    if step == 1 {
                        Ok::<_, String>(AskReply {
                            text: "<tool name=\"read\" path=\"hello.txt\"/>".to_string(),
                            media: Vec::new(),
                        })
                    } else {
                        assert!(message.contains("--- hello.txt (3 bytes) ---\nabc"));
                        Ok(AskReply {
                            text: "Done reading!".to_string(),
                            media: vec![crate::browser::MediaItem {
                                media_type: "image".to_string(),
                                data_url: "data:image/png;base64,AAA=".to_string(),
                                file: None,
                                alt: None,
                            }],
                        })
                    }
                }
            },
            &scoped,
            &policy,
            8,
            None,
        )
        .await
        .unwrap();

        assert_eq!(final_reply.text, "Done reading!");
        // Only the final reply's media is kept.
        assert_eq!(final_reply.media.len(), 1);
        assert_eq!(final_reply.media[0].media_type, "image");
    }

    /// A fake submit that streams partial snapshots into the round
    /// channel (yielding after each send so the drain loop runs) and
    /// then returns the given reply text.
    fn streaming_submit(
        rounds: Vec<(Vec<&'static str>, &'static str)>,
    ) -> impl FnMut(
        String,
        Vec<Attachment>,
        Option<mpsc::Sender<String>>,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<AskReply, String>> + Send>,
    > {
        let mut rounds = rounds.into_iter();
        move |_message, _attachments, progress| {
            let (snapshots, reply_text) = rounds.next().unwrap();
            let snapshots: Vec<String> = snapshots.into_iter().map(str::to_string).collect();
            let reply_text = reply_text.to_string();
            Box::pin(async move {
                for snapshot in snapshots {
                    if let Some(sender) = &progress {
                        let _ = sender.try_send(snapshot);
                    }
                    tokio::task::yield_now().await;
                }
                Ok::<_, String>(AskReply {
                    text: reply_text,
                    media: Vec::new(),
                })
            })
        }
    }

    #[tokio::test]
    async fn run_agent_streams_final_round_partials_in_order() {
        let directory = tempdir().unwrap();
        let scoped =
            ScopedFilesystem::new(LocalFilesystem::new(directory.path()).unwrap(), "proj").unwrap();
        let policy = Policy::new(BTreeSet::new()).unwrap();
        let (progress_sender, mut progress_receiver) = mpsc::channel::<String>(64);
        let final_reply = run_agent(
            "halo".to_string(),
            Vec::new(),
            streaming_submit(vec![(vec!["Hel", "Hello", "Hello world"], "Hello world")]),
            &scoped,
            &policy,
            8,
            Some(progress_sender),
        )
        .await
        .unwrap();
        assert_eq!(final_reply.text, "Hello world");
        let mut received = Vec::new();
        while let Ok(snapshot) = progress_receiver.try_recv() {
            received.push(snapshot);
        }
        assert_eq!(received, vec!["Hel", "Hello", "Hello world"]);
    }

    #[tokio::test]
    async fn run_agent_suppresses_tool_round_partials() {
        let directory = tempdir().unwrap();
        let scoped =
            ScopedFilesystem::new(LocalFilesystem::new(directory.path()).unwrap(), "proj").unwrap();
        let policy = Policy::new(BTreeSet::from(["read".to_string()])).unwrap();
        let (progress_sender, mut progress_receiver) = mpsc::channel::<String>(64);
        let final_reply = run_agent(
            "read hello.txt".to_string(),
            Vec::new(),
            streaming_submit(vec![
                (
                    vec!["<tool name=\"read\" path=\"hello.txt\"/>"],
                    "<tool name=\"read\" path=\"hello.txt\"/>",
                ),
                (vec!["Done", "Done reading!"], "Done reading!"),
            ]),
            &scoped,
            &policy,
            8,
            Some(progress_sender),
        )
        .await
        .unwrap();
        assert_eq!(final_reply.text, "Done reading!");
        let mut received = Vec::new();
        while let Ok(snapshot) = progress_receiver.try_recv() {
            received.push(snapshot);
        }
        // Nothing from the tool round (its first snapshot already held
        // the tool tag); only the final round streamed.
        assert_eq!(received, vec!["Done", "Done reading!"]);
    }
}
