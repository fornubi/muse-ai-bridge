use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::sync::LazyLock;

use globset::{Glob, GlobSet, GlobSetBuilder};
use regex::Regex;
use thiserror::Error;

use crate::localfs::{DirEntry, FsError, LocalFS, MAX_READ_CHARS, clean_path};

pub const TOOL_OPS: &[&str] = &["list", "read", "write", "mkdir", "move", "copy", "delete"];
pub const DEFAULT_FILE_OPS: &[&str] = &["list", "read", "write", "mkdir", "move", "copy"];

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

pub fn validate_file_ops(ops: &BTreeSet<String>) -> Result<(), String> {
    let unknown: Vec<&str> = ops
        .iter()
        .map(String::as_str)
        .filter(|op| !TOOL_OPS.contains(op))
        .collect();
    if unknown.is_empty() {
        Ok(())
    } else {
        Err(format!("unknown file ops: {}", unknown.join(", ")))
    }
}

pub fn protocol_text(allowed_ops: &BTreeSet<String>, folder: &str) -> String {
    let ops = allowed_ops.iter().cloned().collect::<Vec<_>>().join(", ");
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
- Allowed tools: {ops}.\n\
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
    if PROTOCOL_MARKERS.iter().any(|m| text.contains(m)) {
        return Vec::new();
    }
    let mut calls = Vec::new();
    for caps in TAG_RE.captures_iter(text) {
        let mut attrs = BTreeMap::new();
        for attr_cap in ATTR_RE.captures_iter(&caps["attrs"]) {
            attrs.insert(attr_cap[1].to_string(), attr_cap[2].to_string());
        }
        let name = attrs.remove("name").unwrap_or_default();
        let body = caps.name("body").map(|m| {
            let mut b = m.as_str();
            b = b.strip_prefix('\n').unwrap_or(b);
            b = b.strip_suffix('\n').unwrap_or(b);
            strip_code_fence(b)
        });
        calls.push(ToolCall { name, attrs, body });
    }
    calls
}

#[derive(Debug, Clone)]
pub struct ScopedFS {
    fs: LocalFS,
    folder: String,
}

impl ScopedFS {
    pub fn new(fs: LocalFS, folder: &str) -> Result<Self, FsError> {
        Ok(Self {
            fs,
            folder: clean_path(folder)?,
        })
    }

    fn inside(&self, raw: &str) -> Result<String, FsError> {
        let rel = clean_path(raw)?;
        if rel.is_empty() {
            return Err(FsError(
                "this needs a path inside the project folder, not the folder itself".to_string(),
            ));
        }
        Ok(if self.folder.is_empty() {
            rel
        } else {
            format!("{}/{rel}", self.folder)
        })
    }

    pub fn list(&self, path: &str) -> Result<Vec<DirEntry>, FsError> {
        let rel = clean_path(path)?;
        if !self.folder.is_empty() && !rel.is_empty() {
            self.fs.list(&format!("{}/{rel}", self.folder))
        } else if !self.folder.is_empty() {
            self.fs.list(&self.folder)
        } else {
            self.fs.list(&rel)
        }
    }

    pub fn read(&self, path: &str) -> Result<(String, usize), FsError> {
        self.fs.read(&self.inside(path)?)
    }

    pub fn write(&self, path: &str, content: &str) -> Result<usize, FsError> {
        self.fs.write(&self.inside(path)?, content)
    }

    pub fn mkdir(&self, path: &str) -> Result<(), FsError> {
        self.fs.mkdir(&self.inside(path)?)
    }

    pub fn move_path(&self, src: &str, dst: &str) -> Result<(), FsError> {
        self.fs.move_path(&self.inside(src)?, &self.inside(dst)?)
    }

    pub fn copy(&self, src: &str, dst: &str) -> Result<(), FsError> {
        self.fs.copy(&self.inside(src)?, &self.inside(dst)?)
    }

    pub fn delete(&self, path: &str) -> Result<(), FsError> {
        self.fs.delete(&self.inside(path)?)
    }
}

#[derive(Debug, Clone)]
pub struct Policy {
    pub allowed_ops: BTreeSet<String>,
}

impl Policy {
    pub fn new(allowed_ops: BTreeSet<String>) -> Result<Self, String> {
        validate_file_ops(&allowed_ops)?;
        Ok(Self { allowed_ops })
    }

    pub fn check_op(&self, op: &str) -> Result<(), ToolError> {
        if !TOOL_OPS.contains(&op) {
            return Err(ToolError(format!("unknown tool '{op}'")));
        }
        if !self.allowed_ops.contains(op) {
            return Err(ToolError(format!(
                "tool '{op}' is turned off for this bridge"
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

fn attr<'a>(call: &'a ToolCall, name: &str, default: Option<&'a str>) -> Result<&'a str, ToolError> {
    if let Some(v) = call.attrs.get(name) {
        return Ok(v.as_str());
    }
    if let Some(d) = default {
        return Ok(d);
    }
    Err(ToolError(format!(
        "missing attribute '{name}' in <tool name=\"{}\">",
        call.name
    )))
}

pub fn execute(call: &ToolCall, fs: &ScopedFS, policy: &Policy) -> String {
    let mut label = if call.name.is_empty() {
        "?".to_string()
    } else {
        call.name.clone()
    };

    let outcome: Result<String, String> = (|| {
        policy.check_op(&call.name).map_err(|e| e.to_string())?;
        match call.name.as_str() {
            "list" => {
                let path = clean_path(attr(call, "path", Some("")).map_err(|e| e.to_string())?)
                    .map_err(|e| e.to_string())?;
                policy.check_path(&path).map_err(|e| e.to_string())?;
                let entries = fs.list(&path).map_err(|e| e.to_string())?;
                let lines: Vec<String> = entries
                    .into_iter()
                    .map(|e| {
                        let prefix = if e.kind == "dir" { "dir " } else { "file" };
                        let suffix = if e.kind == "dir" { "/" } else { "" };
                        format!("{prefix} {}{suffix}", e.name)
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
                let path = clean_path(attr(call, "path", None).map_err(|e| e.to_string())?)
                    .map_err(|e| e.to_string())?;
                policy.check_path(&path).map_err(|e| e.to_string())?;
                let (mut text, size) = fs.read(&path).map_err(|e| e.to_string())?;
                let mut note = "";
                if text.chars().count() > MAX_READ_CHARS {
                    text = text.chars().take(MAX_READ_CHARS).collect();
                    note = " [truncated]";
                }
                label = format!("read {path}");
                Ok(format!(
                    "--- {path} ({size} bytes){note} ---\n{text}\n--- end of {path} ---"
                ))
            }
            "write" => {
                let path = clean_path(attr(call, "path", None).map_err(|e| e.to_string())?)
                    .map_err(|e| e.to_string())?;
                policy.check_path(&path).map_err(|e| e.to_string())?;
                let written = fs
                    .write(&path, call.body.as_deref().unwrap_or(""))
                    .map_err(|e| e.to_string())?;
                label = format!("write {path}");
                Ok(format!("ok: wrote {written} bytes to {path}"))
            }
            "mkdir" => {
                let path = clean_path(attr(call, "path", None).map_err(|e| e.to_string())?)
                    .map_err(|e| e.to_string())?;
                policy.check_path(&path).map_err(|e| e.to_string())?;
                fs.mkdir(&path).map_err(|e| e.to_string())?;
                label = format!("mkdir {path}");
                Ok(format!("ok: folder {path} ready"))
            }
            op @ ("move" | "copy") => {
                let src = clean_path(attr(call, "from", None).map_err(|e| e.to_string())?)
                    .map_err(|e| e.to_string())?;
                let dst = clean_path(attr(call, "to", None).map_err(|e| e.to_string())?)
                    .map_err(|e| e.to_string())?;
                policy.check_path(&src).map_err(|e| e.to_string())?;
                policy.check_path(&dst).map_err(|e| e.to_string())?;
                if op == "move" {
                    fs.move_path(&src, &dst).map_err(|e| e.to_string())?;
                } else {
                    fs.copy(&src, &dst).map_err(|e| e.to_string())?;
                }
                label = format!("{op} {src} -> {dst}");
                Ok(format!("ok: {op} {src} -> {dst}"))
            }
            "delete" => {
                let path = clean_path(attr(call, "path", None).map_err(|e| e.to_string())?)
                    .map_err(|e| e.to_string())?;
                policy.check_path(&path).map_err(|e| e.to_string())?;
                fs.delete(&path).map_err(|e| e.to_string())?;
                label = format!("delete {path}");
                Ok(format!("ok: deleted {path}"))
            }
            other => Err(format!("unknown tool '{other}'")),
        }
    })();

    match outcome {
        Ok(res) => {
            eprintln!("tool {label}: ok");
            res
        }
        Err(err) => {
            eprintln!("tool {label}: refused or failed");
            format!("error: {err}")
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

pub async fn run_agent<F, Fut, E>(
    first_prompt: String,
    mut submit: F,
    fs: &ScopedFS,
    policy: &Policy,
    max_steps: usize,
) -> Result<String, E>
where
    F: FnMut(String) -> Fut,
    Fut: Future<Output = Result<String, E>>,
{
    let mut reply = submit(first_prompt).await?;
    let mut previous: Option<Vec<ToolCall>> = None;
    for _ in 0..max_steps {
        let calls = parse_tool_calls(&reply);
        if calls.is_empty() {
            return Ok(reply);
        }
        if previous.as_ref() == Some(&calls) {
            eprintln!("tool loop: Muse repeated the same calls; stopping");
            return Ok(format!(
                "{reply}\n\n[Stopped: Muse repeated the same tool calls.]"
            ));
        }
        previous = Some(calls.clone());
        let results: Vec<(ToolCall, String)> = calls
            .into_iter()
            .map(|c| {
                let res = execute(&c, fs, policy);
                (c, res)
            })
            .collect();
        reply = submit(format_results(&results)).await?;
    }
    if !parse_tool_calls(&reply).is_empty() {
        return Ok(format!(
            "{reply}\n\n[Stopped: the tool step limit was reached.]"
        ));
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
        let ops = DEFAULT_FILE_OPS.iter().map(|s| (*s).to_string()).collect();
        let policy = Policy::new(ops).unwrap();
        assert!(policy.check_path(".git/config").is_err());
        assert!(policy.check_path("sub/.env.local").is_err());
        assert!(policy.check_path("cert.pem").is_err());
        assert!(policy.check_op("delete").is_err());
        assert!(policy.check_path("src/main.rs").is_ok());
    }

    #[tokio::test]
    async fn run_agent_executes_tool_and_returns_final_reply() {
        let dir = tempdir().unwrap();
        let lfs = LocalFS::new(dir.path()).unwrap();
        lfs.mkdir("proj").unwrap();
        lfs.write("proj/hello.txt", "abc").unwrap();
        let scoped = ScopedFS::new(lfs, "proj").unwrap();
        let ops = DEFAULT_FILE_OPS.iter().map(|s| (*s).to_string()).collect();
        let policy = Policy::new(ops).unwrap();

        let mut step = 0usize;
        let final_reply = run_agent(
            "read hello.txt".to_string(),
            |msg| {
                step += 1;
                async move {
                    if step == 1 {
                        Ok::<_, String>("<tool name=\"read\" path=\"hello.txt\"/>".to_string())
                    } else {
                        assert!(msg.contains("--- hello.txt (3 bytes) ---\nabc"));
                        Ok("Done reading!".to_string())
                    }
                }
            },
            &scoped,
            &policy,
            8,
        )
        .await
        .unwrap();

        assert_eq!(final_reply, "Done reading!");
    }
}
