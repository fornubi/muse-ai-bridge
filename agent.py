"""Let muse.ai read and edit project files through a text tool protocol.

muse.ai cannot call tools itself, so the protocol is plain text:

  1. The bridge prepends PROTOCOL_TEXT to each prompt.
  2. Muse answers with tool tags on their own lines, for example
         <tool name="read" path="src/app.js"/>
         <tool name="write" path="src/new.py">
         ...complete file content...
         </tool>
  3. The bridge runs the tags against the files and sends the results back
     into the same muse.ai side chat.
  4. This repeats until Muse replies without any tag, or MAX_TOOL_STEPS is hit.

Only the final text reply is returned to the API caller. Tool results and
file contents are never written to the log, only tool name, path and status.
"""

from __future__ import annotations

import fnmatch
import re
import sys
from dataclasses import dataclass, field
from typing import Callable

from localfs import MAX_READ_CHARS, FsError, clean_path


class ScopedFS:
    """Wraps a LocalFS so every path lives under one project folder.

    Muse only ever sees paths relative to that folder. The folder itself cannot
    be written, moved, copied, or deleted, so a mistake cannot remove the whole project.
    An empty folder means the files root (all projects under it).
    """

    def __init__(self, fs, folder: str):
        self.fs = fs
        self.folder = clean_path(folder)

    def _inside(self, raw) -> str:
        rel = clean_path(raw)
        if not rel:
            raise FsError("this needs a path inside the project folder, not the folder itself")
        return f"{self.folder}/{rel}" if self.folder else rel

    def list(self, path: str = ""):
        rel = clean_path(path)
        if self.folder and rel:
            return self.fs.list(f"{self.folder}/{rel}")
        return self.fs.list(self.folder or rel)

    def read(self, path):
        return self.fs.read(self._inside(path))

    def write(self, path, content):
        return self.fs.write(self._inside(path), content)

    def mkdir(self, path):
        return self.fs.mkdir(self._inside(path))

    def move(self, src, dst):
        return self.fs.move(self._inside(src), self._inside(dst))

    def copy(self, src, dst):
        return self.fs.copy(self._inside(src), self._inside(dst))

    def delete(self, path):
        return self.fs.delete(self._inside(path))

TOOL_OPS = frozenset({"list", "read", "write", "mkdir", "move", "copy", "delete"})
DEFAULT_FILE_OPS = frozenset({"list", "read", "write", "mkdir", "move", "copy"})  # no delete

# Never read, write, move or copy files matching these (their contents would be
# sent to muse.ai). The .git folder is always off limits.
SENSITIVE_NAME_PATTERNS = (".env", ".env.*", "*.pem", "*.key", "*.p12", "id_rsa*", "*.kdbx")

TAG_RE = re.compile(r'^[ \t]*<tool\b(?P<attrs>[^>]*?)\s*(?:/>|>(?P<body>.*?)</tool>)',
                    re.MULTILINE | re.DOTALL)
ATTR_RE = re.compile(r'([a-z_]+)\s*=\s*"([^"]*)"')

PROTOCOL_TEXT = """\
[Project tools]
You can read and edit files in the user's project folder: {folder}
All paths are relative to that folder. The tools run on the user's machine.
To use tools, put tool tags at the start of lines in your reply and do not write anything
after them. The results come back in the next message.

  <tool name="list" path="src"/>
  <tool name="read" path="src/app.js"/>
  <tool name="write" path="src/new.py">
  ...the COMPLETE new content of the file...
  </tool>
  <tool name="mkdir" path="src/utils"/>
  <tool name="move" from="a.txt" to="b.txt"/>
  <tool name="copy" from="a.txt" to="c.txt"/>
  <tool name="delete" path="old.txt"/>

Rules:
- Paths are relative to the project root. No absolute paths and no "..".
- "write" replaces the whole file. Read the file first, then send the full new content.
- Put the content of "write" inside one fenced code block with the language name, for example
  ```html ... ```, so indentation is kept exactly.
- Allowed tools: {ops}.
- When the task is finished, reply normally with no tool tags.
[End of project tools]
"""


class ToolError(Exception):
    """A tool call the bridge refuses to run."""


@dataclass
class ToolCall:
    name: str
    attrs: dict = field(default_factory=dict)
    body: str | None = None


def protocol_text(allowed_ops: frozenset, folder: str = "") -> str:
    return PROTOCOL_TEXT.format(ops=", ".join(sorted(allowed_ops)),
                                folder=folder or "the root folder (all projects)")


PROTOCOL_MARKERS = ("[Project tools]", "[End of project tools]", "[Tool results]")


FENCE_RE = re.compile(r"^```[^\n`]*\n(.*)\n```$", re.DOTALL)


def _strip_code_fence(body: str) -> str:
    """Remove one ```lang ... ``` wrapper. Code inside a fence keeps its indentation."""
    match = FENCE_RE.match(body.strip("\n"))
    return match.group(1) if match else body


def parse_tool_calls(text: str) -> list[ToolCall]:
    # A reply that quotes the protocol or our results is an echo, not a request to act.
    if any(marker in (text or "") for marker in PROTOCOL_MARKERS):
        return []
    calls = []
    for m in TAG_RE.finditer(text or ""):
        attrs = dict(ATTR_RE.findall(m.group("attrs")))
        name = attrs.pop("name", "")
        body = m.group("body")
        if body is not None:
            if body.startswith("\n"):
                body = body[1:]
            if body.endswith("\n"):
                body = body[:-1]
            body = _strip_code_fence(body)
        calls.append(ToolCall(name=name, attrs=attrs, body=body))
    return calls


class Policy:
    """Decides which operations and paths the bridge will run."""

    def __init__(self, allowed_ops: frozenset):
        unknown = set(allowed_ops) - TOOL_OPS
        if unknown:
            raise ValueError(f"unknown file ops: {', '.join(sorted(unknown))}")
        self.allowed_ops = frozenset(allowed_ops)

    def check_op(self, op: str) -> None:
        if op not in TOOL_OPS:
            raise ToolError(f"unknown tool '{op}'")
        if op not in self.allowed_ops:
            raise ToolError(f"tool '{op}' is turned off for this bridge")

    def check_path(self, path: str) -> None:
        parts = path.split("/") if path else []
        if ".git" in parts:
            raise ToolError("the .git folder is not accessible")
        base = parts[-1].lower() if parts else ""
        if base and any(fnmatch.fnmatch(base, pat) for pat in SENSITIVE_NAME_PATTERNS):
            raise ToolError(f"'{parts[-1]}' looks like a secret file and is blocked")


def _attr(call: ToolCall, name: str, default: str | None = None) -> str:
    if name in call.attrs:
        return call.attrs[name]
    if default is not None:
        return default
    raise ToolError(f"missing attribute '{name}' in <tool name=\"{call.name}\">")


def execute(call: ToolCall, fs, policy: Policy, log: Callable[[str], None]) -> str:
    """Run one tool call. Never raises: failures come back as text for Muse to read."""
    label = call.name or "?"
    try:
        policy.check_op(call.name)
        if call.name == "list":
            path = clean_path(_attr(call, "path", ""))
            policy.check_path(path)
            entries = fs.list(path)
            lines = [f"{'dir ' if e['type'] == 'dir' else 'file'} {e['name']}{'/' if e['type'] == 'dir' else ''}"
                     for e in entries]
            result = "\n".join(lines) or "(empty folder)"
            label = f"list {path or '/'}"
        elif call.name == "read":
            path = clean_path(_attr(call, "path"))
            policy.check_path(path)
            text, size = fs.read(path)
            note = ""
            if len(text) > MAX_READ_CHARS:
                text = text[:MAX_READ_CHARS]
                note = " [truncated]"
            result = f"--- {path} ({size} bytes){note} ---\n{text}\n--- end of {path} ---"
            label = f"read {path}"
        elif call.name == "write":
            path = clean_path(_attr(call, "path"))
            policy.check_path(path)
            written = fs.write(path, call.body or "")
            result = f"ok: wrote {written} bytes to {path}"
            label = f"write {path}"
        elif call.name == "mkdir":
            path = clean_path(_attr(call, "path"))
            policy.check_path(path)
            fs.mkdir(path)
            result = f"ok: folder {path} ready"
            label = f"mkdir {path}"
        elif call.name in ("move", "copy"):
            src = clean_path(_attr(call, "from"))
            dst = clean_path(_attr(call, "to"))
            policy.check_path(src)
            policy.check_path(dst)
            getattr(fs, call.name)(src, dst)
            result = f"ok: {call.name} {src} -> {dst}"
            label = f"{call.name} {src} -> {dst}"
        elif call.name == "delete":
            path = clean_path(_attr(call, "path"))
            policy.check_path(path)
            fs.delete(path)
            result = f"ok: deleted {path}"
            label = f"delete {path}"
        else:
            raise ToolError(f"unknown tool '{call.name}'")
        log(f"tool {label}: ok")
        return result
    except (ToolError, FsError) as e:
        log(f"tool {label}: refused or failed")
        return f"error: {e}"


def format_results(results: list[tuple[ToolCall, str]]) -> str:
    parts = ["[Tool results]"]
    for i, (call, result) in enumerate(results, 1):
        parts.append(f"({i}) {call.name}:\n{result}")
    parts.append("Continue the task. Send more tool tags if needed, or reply normally when done.")
    return "\n\n".join(parts)


def _signature(calls: list[ToolCall]) -> tuple:
    return tuple((c.name, tuple(sorted(c.attrs.items())), c.body) for c in calls)


def run_agent(first_prompt: str, submit: Callable[[str], str], fs, policy: Policy,
              max_steps: int = 8, log: Callable[[str], None] = None) -> str:
    """Send the prompt, run any tool tags in the reply, and repeat until Muse stops calling tools.

    Stops early if Muse repeats the exact same tool calls, so a bad loop cannot keep
    sending the same results back into the chat.
    """
    if log is None:
        log = lambda msg: sys.stderr.write(msg + "\n")  # noqa: E731
    reply = submit(first_prompt)
    previous = None
    for _ in range(max_steps):
        calls = parse_tool_calls(reply)
        if not calls:
            return reply
        sig = _signature(calls)
        if sig == previous:
            log("tool loop: Muse repeated the same calls; stopping")
            return reply + "\n\n[Stopped: Muse repeated the same tool calls.]"
        previous = sig
        results = [(c, execute(c, fs, policy, log)) for c in calls]
        reply = submit(format_results(results))
    if parse_tool_calls(reply):
        return reply + "\n\n[Stopped: the tool step limit was reached.]"
    return reply
