#!/usr/bin/env python3
"""Local OpenAI-compatible bridge for muse.ai side chats, driven through a browser.

muse.ai has no public API key. This bridge keeps a logged-in browser profile
on your machine and types each request into a muse.ai side chat. Each project
gets its own side chat, so contexts never mix. The BRIDGE_API_KEY you set
protects only this local server; it is not a muse.ai key.

Commands:
  python muse_bridge.py login   open a visible browser so you can log in to muse.ai once
  python muse_bridge.py probe   save the chat page to probe.html and report which selectors match
  python muse_bridge.py serve   start the local API and dashboard (default)

Dashboard: http://127.0.0.1:8787/ui
"""

from __future__ import annotations

import argparse
import json
import os
import queue
import re
import sys
import threading
import time
import uuid
from collections import deque
from dataclasses import dataclass, field
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

from agent import DEFAULT_FILE_OPS, Policy, ScopedFS, protocol_text, run_agent
from localfs import LocalFS, FsError, clean_path

BASE_DIR = Path(__file__).resolve().parent
UI_FILE = BASE_DIR / "ui" / "index.html"
DEFAULT_CHAT_URL = "https://muse.ai/"
DEFAULT_PROJECT = "default"
DEFAULT_FOLDER = "General"
PROJECT_RE = re.compile(r"^[A-Za-z0-9_.-]{1,64}$")
SIDE_CHAT_RE = re.compile(r"^https://(www\.)?muse\.ai/\S+$")
MODEL_PROJECT_RE = re.compile(r"^muse:([A-Za-z0-9_.-]{1,64})$")
PREFIX_RE = re.compile(r"^\s*@([A-Za-z0-9_.-]{1,64})\s+(.*)$", re.S)


CWD_PATTERNS = (
    re.compile(r"Current working directory:\s*([^\r\n]+)"),   # VS Code / Copilot
    re.compile(r"<cwd>\s*([^<\r\n]+?)\s*</cwd>"),             # Pi
)


def find_cwd(messages: list) -> str | None:
    """The client's working directory, as VS Code/Copilot and similar agents put it in their prompt."""
    for m in messages:
        if not isinstance(m, dict):
            continue
        text = _content_text(m.get("content"))
        for pattern in CWD_PATTERNS:
            match = pattern.search(text)
            if match:
                return match.group(1).strip().strip("`").strip()
    return None


def cwd_relative_to_root(cwd: str, root: str) -> str | None:
    """Folder path of cwd relative to root, or None if cwd is the root itself or outside it."""
    if not cwd or not root:
        return None
    c = cwd.replace("\\", "/").rstrip("/")
    r = str(Path(root).expanduser().resolve()).replace("\\", "/").rstrip("/")
    if not c.casefold().startswith(r.casefold() + "/"):
        return None
    try:
        return clean_path(c[len(r) + 1:]) or None
    except FsError:
        return None


def split_project_prefix(messages: list) -> tuple[str | None, list]:
    """If the latest user message starts with '@project ', return (project, messages without it)."""
    msgs = [dict(m) if isinstance(m, dict) else m for m in messages]
    for m in reversed(msgs):
        if isinstance(m, dict) and m.get("role") == "user":
            content = m.get("content")
            if isinstance(content, str):
                match = PREFIX_RE.match(content)
                if match:
                    m["content"] = match.group(2)
                    return match.group(1), msgs
            break
    return None, msgs
MAX_BODY_BYTES = 2 * 1024 * 1024
MAX_SELECTOR_CHARS = 500

# CSS selectors for the muse.ai page. These are generic guesses until `probe`
# is run against your logged-in session. Edit them in the dashboard (Config page)
# or in selectors.json next to this file.
DEFAULT_SELECTORS = {
    "input": "textarea, [contenteditable='true']",
    "send": "button[aria-label*='send' i], button[type='submit']",
    "reply": "[data-message-role='assistant']",
    "busy": "button[aria-label*='stop' i]",
    "new_chat": "[data-testid='hatch-chat-compose'], button[aria-label='New side chat']",
}


@dataclass
class Config:
    bridge_key: str
    host: str = "127.0.0.1"
    port: int = 8787
    chat_url: str = DEFAULT_CHAT_URL
    profile_dir: Path = BASE_DIR / "profile"
    headless: bool = True
    reply_timeout: float = 180.0   # seconds to wait for a reply to start
    settle_seconds: float = 2.5    # reply text must stay unchanged this long
    model_name: str = "muse"
    selectors: dict = field(default_factory=lambda: dict(DEFAULT_SELECTORS))
    selectors_path: Path = BASE_DIR / "selectors.json"
    projects_path: Path = BASE_DIR / "projects.json"
    files_root: str = ""                # folder holding all projects; empty = file tools off
    file_ops: frozenset = frozenset()   # subset of agent.TOOL_OPS; empty = file tools off
    max_tool_steps: int = 8


# --------------------------------------------------------------------------
# Project -> side chat mapping
# --------------------------------------------------------------------------
class ProjectStore:
    """Maps a project id to the muse.ai side chat URL that belongs to it."""

    def __init__(self, path: Path):
        self.path = path
        self.lock = threading.Lock()
        self.data: dict = self._load()

    def _load(self) -> dict:
        try:
            raw = json.loads(self.path.read_text(encoding="utf-8"))
        except FileNotFoundError:
            return {}
        except (OSError, json.JSONDecodeError) as e:
            raise SystemExit(f"Cannot read {self.path}: {e}")
        return raw if isinstance(raw, dict) else {}

    def _save(self) -> None:
        tmp = self.path.with_name(self.path.name + ".tmp")
        tmp.write_text(json.dumps(self.data, indent=2) + "\n", encoding="utf-8")
        tmp.replace(self.path)

    def get(self, pid: str) -> dict | None:
        with self.lock:
            entry = self.data.get(pid)
            return dict(entry) if entry else None

    def set_url(self, pid: str, url: str) -> None:
        with self.lock:
            entry = dict(self.data.get(pid) or {})
            entry.update({"url": url, "updated": time.strftime("%Y-%m-%d %H:%M:%S")})
            self.data[pid] = entry
            self._save()

    def touch(self, pid: str) -> None:
        """Register a project the first time a request names it, even before any reply."""
        with self.lock:
            if pid not in self.data:
                self.data[pid] = {"updated": time.strftime("%Y-%m-%d %H:%M:%S")}
                self._save()

    def set_folder(self, pid: str, folder: str) -> None:
        with self.lock:
            entry = dict(self.data.get(pid) or {})
            entry.update({"folder": folder, "updated": time.strftime("%Y-%m-%d %H:%M:%S")})
            self.data[pid] = entry
            self._save()

    def folder_for(self, pid: str) -> str:
        """Subfolder of the files root for this project.

        Explicit folder wins. Otherwise the project id is the folder name, except
        the default project, which uses the root itself ("").
        """
        entry = self.get(pid) or {}
        if "folder" in entry:
            return entry["folder"]
        # The default project is kept to a dedicated folder, never the whole files root.
        return DEFAULT_FOLDER if pid == DEFAULT_PROJECT else pid

    def delete(self, pid: str) -> bool:
        with self.lock:
            if pid not in self.data:
                return False
            del self.data[pid]
            self._save()
            return True

    def all(self) -> list:
        with self.lock:
            return [{"id": k, **v} for k, v in sorted(self.data.items())]


# --------------------------------------------------------------------------
# Browser driver. Playwright's sync API must stay on one thread: see Worker.
# --------------------------------------------------------------------------
class MuseBrowser:
    def __init__(self, cfg: Config, store: ProjectStore):
        self.cfg = cfg
        self.store = store
        self._pw = None
        self._ctx = None
        self.page = None
        self.current: str | None = None         # project whose chat is open now
        self.isolation_warning: str | None = None

    def open(self, headless: bool | None = None) -> None:
        from playwright.sync_api import sync_playwright

        self._pw = sync_playwright().start()
        self._ctx = self._pw.chromium.launch_persistent_context(
            str(self.cfg.profile_dir),
            headless=self.cfg.headless if headless is None else headless,
            viewport={"width": 1280, "height": 900},
        )
        self.page = self._ctx.pages[0] if self._ctx.pages else self._ctx.new_page()
        self.page.goto(self.cfg.chat_url, wait_until="domcontentloaded")

    def close(self) -> None:
        if self._ctx is not None:
            self._ctx.close()
        if self._pw is not None:
            self._pw.stop()
        self._ctx = self._pw = self.page = None

    def _input_box(self):
        box = self.page.locator(self.cfg.selectors["input"]).last
        box.wait_for(timeout=30_000)
        return box

    def _replies(self):
        return self.page.locator(self.cfg.selectors["reply"])

    # Walks the DOM and keeps raw text. innerText collapses spaces, which destroys indentation
    # in code shown in a reply; text inside <pre>/<code> is taken exactly as written.
    REPLY_TEXT_JS = r"""
    els => els.map(root => {
      const BLOCK = new Set(['P','DIV','LI','BR','PRE','H1','H2','H3','H4','H5','H6','TR','UL','OL','BLOCKQUOTE']);
      let out = '';
      // A language label ("html", "python") shown above a code block is UI, not content.
      const LABEL = /^\s*[A-Za-z0-9+#.-]{1,20}\s*$/;
      const isLabel = (n) => {
        const next = n.nextSibling;
        return next && next.nodeType === 1 && next.tagName === 'PRE' && LABEL.test(n.textContent || '');
      };
      const walk = (n, inCode) => {
        if (!inCode && n.nodeType !== 1 && isLabel(n)) return;
        if (n.nodeType === 3) { out += n.nodeValue; return; }
        if (n.nodeType !== 1) return;
        const tag = n.tagName;
        if (['BUTTON','SCRIPT','STYLE','SVG'].includes(tag)) return;
        if (!inCode && n.children.length <= 2 && isLabel(n)) return;
        if (tag === 'BR') { out += '\n'; return; }
        const code = inCode || tag === 'PRE' || tag === 'CODE';
        const block = BLOCK.has(tag) && !code;
        if (block && out && !out.endsWith('\n')) out += '\n';
        for (const c of n.childNodes) walk(c, code);
        if (block && !out.endsWith('\n')) out += '\n';
      };
      walk(root, false);
      return out.replace(/\n+$/, '');
    })
    """

    def _reply_texts(self) -> list[str]:
        return self._replies().evaluate_all(self.REPLY_TEXT_JS)

    @staticmethod
    def _is_echo(text: str, prompt: str) -> bool:
        """True for our own message or protocol text that the reply selector may also match."""
        if any(marker in text for marker in ("[Project tools]", "[End of project tools]",
                                             "[Tool results]")):
            return True
        head = prompt.strip()[:60]
        return bool(head) and text.startswith(head)

    def _fresh_reply(self, prompt: str, before: set) -> str:
        """Latest assistant text that is new since we sent the prompt. Empty if none yet."""
        fresh = [t for t in self._reply_texts()
                 if t and t not in before and not self._is_echo(t, prompt)]
        return fresh[-1] if fresh else ""

    def _open_chat_for(self, project: str) -> None:
        """Switch the page to the side chat that belongs to `project`."""
        entry = self.store.get(project) or {}
        if entry.get("url"):
            if self.current != project or self.page.url.rstrip("/") != entry["url"].rstrip("/"):
                self.page.goto(entry["url"], wait_until="domcontentloaded")
        elif self.current != project:
            # New project: start a fresh side chat instead of reusing another project's.
            before = self.page.url.rstrip("/")
            new_btn = self.page.locator(self.cfg.selectors["new_chat"])
            try:
                # The page renders after DOMContentLoaded; wait for the button instead of
                # assuming it is missing.
                new_btn.first.wait_for(state="visible", timeout=15_000)
            except Exception:
                pass
            if new_btn.count() > 0:
                new_btn.first.click()
            else:
                self.page.goto(self.cfg.chat_url, wait_until="domcontentloaded")
            self._wait_for_url_change(before)
            owned = {p.get("url", "").rstrip("/") for p in self.store.all()
                     if p["id"] != project and p.get("url")}
            now = self.page.url.rstrip("/")
            # A genuinely new chat has no replies yet. Replies on screen, or a URL that
            # belongs to another project, mean we are still in someone else's conversation.
            if now in owned or self._replies().count() > 0:
                raise RuntimeError(
                    f"could not open a new side chat for project '{project}': muse.ai is still on "
                    f"an existing conversation ({now}). Check the new_chat selector on the Config "
                    f"page and run Probe."
                )
        self._input_box()
        self.current = project

    def _wait_for_url_change(self, before: str, timeout: float = 10.0) -> None:
        """Wait until the page has moved away from `before` and the old replies are gone.

        A brand-new side chat shows no replies. Give the single-page app time to swap
        the previous conversation out before judging the page.
        """
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            moved = self.page.url.rstrip("/") != before
            if moved and self._replies().count() == 0:
                return
            time.sleep(0.3)

    def _remember_chat(self, project: str) -> None:
        """After the first reply, save the URL of the side chat this project now uses."""
        if (self.store.get(project) or {}).get("url"):
            return
        url = self.page.url.rstrip("/")
        base = self.cfg.chat_url.rstrip("/")
        taken = any(p.get("url", "").rstrip("/") == url for p in self.store.all() if p["id"] != project)
        if url == base or taken:
            self.isolation_warning = (
                f"Project '{project}' is still sharing a chat: muse.ai did not give it its own URL. "
                "Check the new_chat selector on the Config page, then probe."
            )
            return
        self.store.set_url(project, url)
        self.isolation_warning = None

    def ask(self, prompt: str, project: str = DEFAULT_PROJECT) -> str:
        self._open_chat_for(project)
        sel = self.cfg.selectors
        before = set(self._reply_texts())

        box = self._input_box()
        box.click()
        box.fill(prompt)
        send = self.page.locator(sel["send"])
        if send.count() > 0:
            send.last.click()
        else:
            box.press("Enter")

        deadline = time.monotonic() + self.cfg.reply_timeout
        while not self._fresh_reply(prompt, before):
            if time.monotonic() > deadline:
                raise TimeoutError(
                    f"muse.ai did not start a reply in time (page {self.page.url}, "
                    f"{self._replies().count()} assistant messages on screen)")
            time.sleep(0.5)

        # Wait until the reply text stops changing and the UI is no longer busy.
        last, stable_since = "", time.monotonic()
        while True:
            time.sleep(0.5)
            current = self._fresh_reply(prompt, before)
            busy = self.page.locator(sel["busy"]).count() > 0
            now = time.monotonic()
            if current != last:
                last, stable_since = current, now
            elif current and not busy and now - stable_since >= self.cfg.settle_seconds:
                break
            if now > deadline:
                if not last:
                    raise TimeoutError("muse.ai reply stayed empty")
                break

        self._remember_chat(project)
        return last

    def inspect(self) -> dict:
        """Save the current page HTML and count how many elements each selector matches."""
        html_path = BASE_DIR / "probe.html"
        html_path.write_text(self.page.content(), encoding="utf-8")
        counts = {name: self.page.locator(s).count() for name, s in self.cfg.selectors.items()}
        return {"counts": counts, "html_path": str(html_path)}


class Worker(threading.Thread):
    """Owns the browser. Every browser action runs here, one at a time."""

    def __init__(self, browser, reply_timeout: float):
        super().__init__(daemon=True)
        self.browser = browser
        self.reply_timeout = reply_timeout
        self.jobs: queue.Queue = queue.Queue()
        self.ready = threading.Event()
        self.start_error: Exception | None = None

    def run(self) -> None:
        try:
            self.browser.open()
        except Exception as e:  # reported to callers; see serve()
            self.start_error = e
            self.ready.set()
            return
        self.ready.set()
        while True:
            job = self.jobs.get()
            if job is None:
                break
            fn, slot = job
            try:
                slot["result"] = fn(self.browser)
            except Exception as e:
                slot["error"] = e
            finally:
                slot["done"].set()
        self.browser.close()

    def run_job(self, fn):
        slot = {"done": threading.Event()}
        self.jobs.put((fn, slot))
        if not slot["done"].wait(self.reply_timeout + 60):
            raise TimeoutError("request timed out")
        if "error" in slot:
            raise slot["error"]
        return slot["result"]

    def submit(self, prompt: str, project: str = DEFAULT_PROJECT) -> str:
        return self.run_job(lambda b: b.ask(prompt, project))

    def stop(self) -> None:
        self.jobs.put(None)


# --------------------------------------------------------------------------
# Request statistics for the dashboard
# --------------------------------------------------------------------------
class Stats:
    def __init__(self, keep: int = 200):
        self.started = time.time()
        self.lock = threading.Lock()
        self.total = 0
        self.errors = 0
        self.entries: deque = deque(maxlen=keep)   # newest first; never holds prompt text

    def record(self, status: int, duration_ms: float, prompt_chars: int,
               stream: bool, project: str) -> None:
        with self.lock:
            self.total += 1
            if status >= 400:
                self.errors += 1
            self.entries.appendleft({
                "time": time.strftime("%H:%M:%S"),
                "project": project,
                "status": status,
                "duration_ms": round(duration_ms),
                "prompt_chars": prompt_chars,
                "stream": stream,
            })

    def summary(self) -> dict:
        with self.lock:
            return {"uptime_s": int(time.time() - self.started),
                    "requests_total": self.total, "errors_total": self.errors}

    def recent(self) -> list:
        with self.lock:
            return list(self.entries)


# --------------------------------------------------------------------------
# OpenAI-compatible request/response helpers
# --------------------------------------------------------------------------
def _content_text(content) -> str:
    if isinstance(content, str):
        return content
    if isinstance(content, list):
        return "\n".join(
            p.get("text", "") for p in content
            if isinstance(p, dict) and p.get("type") == "text"
        )
    return ""


def build_prompt(messages: list) -> str:
    """muse.ai keeps history inside each side chat, so only the latest user turn is typed.

    System/developer messages are prepended to it, since muse.ai has no system field.
    """
    user_turns = [m for m in messages if isinstance(m, dict) and m.get("role") == "user"]
    if not user_turns:
        raise ValueError("'messages' must contain at least one user message")
    latest = _content_text(user_turns[-1].get("content")).strip()
    if not latest:
        raise ValueError("the latest user message has no text")
    # Client system prompts (e.g. VS Code Copilot's) are NOT forwarded: they are long,
    # they conflict with the tool protocol, and they would be typed into muse.ai every turn.
    return latest


def completion_object(model: str, content: str) -> dict:
    return {
        "id": "chatcmpl-" + uuid.uuid4().hex,
        "object": "chat.completion",
        "created": int(time.time()),
        "model": model,
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": content},
            "finish_reason": "stop",
        }],
    }


def sse_chunks(model: str, content: str):
    """Yield OpenAI-style SSE events. Muse's reply is complete before we send it,
    so the content arrives as a single delta."""
    base = {"id": "chatcmpl-" + uuid.uuid4().hex, "object": "chat.completion.chunk",
            "created": int(time.time()), "model": model}
    first = {**base, "choices": [{"index": 0, "delta": {"role": "assistant", "content": content},
                                  "finish_reason": None}]}
    last = {**base, "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]}
    yield f"data: {json.dumps(first)}\n\n"
    yield f"data: {json.dumps(last)}\n\n"
    yield "data: [DONE]\n\n"


# --------------------------------------------------------------------------
# HTTP server
# --------------------------------------------------------------------------
def make_handler(cfg: Config, worker: Worker, stats: Stats, store: ProjectStore, agent=None):
    """agent is None (chat only) or (LocalFS, Policy) for project file tools."""
    folder_cache = {"at": 0.0, "names": []}

    def folder_projects() -> list:
        """Folders directly under the files root, usable as project names. Cached 15s."""
        if agent is None:
            return []
        if time.monotonic() - folder_cache["at"] < 15:
            return folder_cache["names"]
        try:
            names = [e["name"] for e in agent[0].list("")
                     if e.get("type") == "dir" and PROJECT_RE.match(e["name"])]
        except Exception:
            names = folder_cache["names"]
        folder_cache.update(at=time.monotonic(), names=names)
        return names

    class Handler(BaseHTTPRequestHandler):
        server_version = "muse-bridge/4.0"
        _track = None  # (start_time, prompt_chars, stream, project) for chat requests only

        def log_message(self, fmt: str, *args) -> None:  # never logs headers or bodies
            sys.stderr.write(f"{self.address_string()} {fmt % args}\n")

        # -- response helpers ---------------------------------------------
        def _send(self, status: int, body: bytes, ctype: str) -> None:
            self.send_response(status)
            self.send_header("Content-Type", ctype)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
            self._done(status)

        def _json(self, status: int, obj: dict) -> None:
            self._send(status, json.dumps(obj).encode("utf-8"), "application/json")

        def _error(self, status: int, message: str, err_type: str) -> None:
            self._json(status, {"error": {"message": message, "type": err_type}})

        def _done(self, status: int) -> None:
            if self._track is not None:
                t0, chars, stream, project = self._track
                self._track = None
                stats.record(status, (time.monotonic() - t0) * 1000, chars, stream, project)

        def _auth_ok(self) -> bool:
            if self.headers.get("Authorization", "") == f"Bearer {cfg.bridge_key}":
                return True
            self._error(401, "Invalid API key.", "invalid_api_key")
            return False

        def _read_json(self):
            """Return (ok, payload). On failure the error response has already been sent."""
            try:
                length = int(self.headers.get("Content-Length", "0"))
            except ValueError:
                self._error(400, "Invalid Content-Length.", "invalid_request_error")
                return False, None
            if length <= 0:
                self._error(400, "Request body is required.", "invalid_request_error")
                return False, None
            if length > MAX_BODY_BYTES:
                self._error(413, "Request body too large.", "invalid_request_error")
                return False, None
            try:
                return True, json.loads(self.rfile.read(length))
            except (UnicodeDecodeError, json.JSONDecodeError):
                self._error(400, "Body must be valid JSON.", "invalid_request_error")
                return False, None

        def _path(self) -> str:
            path = self.path.split("?", 1)[0]
            return path.rstrip("/") if len(path) > 1 else path

        def _auto_project(self, messages: list) -> str | None:
            """Project from the client's working directory, registered with its folder."""
            rel = cwd_relative_to_root(find_cwd(messages), cfg.files_root)
            if not rel:
                return None
            base = rel.split("/")[-1]
            if not PROJECT_RE.match(base):
                return None
            # If the plain name already belongs to another folder, use a unique name instead.
            entry = store.get(base) or {}
            pid = base if entry.get("folder", rel) == rel else rel.replace("/", "-")
            if not PROJECT_RE.match(pid):
                return None
            store.touch(pid)
            if "folder" not in (store.get(pid) or {}):
                store.set_folder(pid, rel)
            return pid

        def _project_from(self, payload: dict, prefix_pid: str | None = None,
                          auto_pid: str | None = None):
            """Project id from the request. Returns None after sending a 400 if it is invalid.

            Priority: X-Project header, "project" body field, model name "muse:<project>",
            "@project" at the start of the message, then the default project.
            """
            model = payload.get("model")
            from_model = None
            if isinstance(model, str):
                m = MODEL_PROJECT_RE.match(model)
                from_model = m.group(1) if m else None
            raw = (self.headers.get("X-Project") or payload.get("project")
                   or from_model or prefix_pid or auto_pid or DEFAULT_PROJECT)
            if not isinstance(raw, str) or not PROJECT_RE.match(raw):
                self._error(400, "Invalid project id. Use 1-64 letters, digits, '.', '_' or '-'.",
                            "invalid_request_error")
                return None
            return raw

        # -- GET ----------------------------------------------------------
        def do_GET(self) -> None:
            path = self._path()
            browser = worker.browser
            if path == "/health":
                self._json(200, {"status": "ok", "browser_ready": worker.ready.is_set()
                                 and worker.start_error is None})
            elif path == "/ui":
                try:
                    body = UI_FILE.read_bytes()
                except OSError:
                    self._error(404, "Dashboard file is missing.", "not_found")
                    return
                self._send(200, body, "text/html; charset=utf-8")
            elif path == "/v1/models":
                if self._auth_ok():
                    # One model per project, so model pickers (VS Code, Pi) can switch projects.
                    names = sorted({p["id"] for p in store.all()} | set(folder_projects()))
                    ids = [cfg.model_name] + [f"{cfg.model_name}:{n}" for n in names]
                    self._json(200, {"object": "list", "data": [
                        {"id": mid, "object": "model", "owned_by": "muse.ai"} for mid in ids]})
            elif path == "/api/status":
                if self._auth_ok():
                    self._json(200, {
                        "browser_ready": worker.ready.is_set() and worker.start_error is None,
                        "browser_error": str(worker.start_error) if worker.start_error else None,
                        "queue_depth": worker.jobs.qsize(),
                        "model": cfg.model_name,
                        "chat_url": cfg.chat_url,
                        "headless": cfg.headless,
                        "current_project": getattr(browser, "current", None),
                        "file_ops": sorted(cfg.file_ops),
                        "files_root": cfg.files_root or None,
                        "isolation_warning": getattr(browser, "isolation_warning", None),
                        **stats.summary(),
                    })
            elif path == "/api/logs":
                if self._auth_ok():
                    self._json(200, {"entries": stats.recent()})
            elif path == "/api/projects":
                if self._auth_ok():
                    self._json(200, {"projects": store.all(),
                                     "current": getattr(browser, "current", None)})
            elif path == "/api/config":
                if self._auth_ok():
                    self._json(200, {
                        "chat_url": cfg.chat_url,
                        "model_name": cfg.model_name,
                        "reply_timeout": cfg.reply_timeout,
                        "settle_seconds": cfg.settle_seconds,
                        "headless": cfg.headless,
                        "selectors": cfg.selectors,
                        "selector_names": list(DEFAULT_SELECTORS),
                    })
            else:
                self._error(404, "Not found.", "not_found")

        # -- PUT / DELETE -------------------------------------------------
        def do_PUT(self) -> None:
            if self._path().startswith("/api/projects/"):
                self._set_project_fields()
                return
            if self._path() != "/api/selectors":
                self._error(404, "Not found.", "not_found")
                return
            if not self._auth_ok():
                return
            ok, payload = self._read_json()
            if not ok:
                return
            if not isinstance(payload, dict) or not payload:
                self._error(400, "Body must be an object of selector names to CSS selectors.",
                            "invalid_request_error")
                return
            unknown = [k for k in payload if k not in DEFAULT_SELECTORS]
            if unknown:
                self._error(400, f"Unknown selector(s): {', '.join(unknown)}", "invalid_request_error")
                return
            bad = [k for k, v in payload.items()
                   if not isinstance(v, str) or not v.strip() or len(v) > MAX_SELECTOR_CHARS]
            if bad:
                self._error(400, f"Invalid value for: {', '.join(bad)}", "invalid_request_error")
                return
            new = {**cfg.selectors, **{k: v.strip() for k, v in payload.items()}}
            cfg.selectors_path.write_text(json.dumps(new, indent=2) + "\n", encoding="utf-8")
            cfg.selectors.clear()
            cfg.selectors.update(new)
            self._json(200, {"selectors": cfg.selectors})

        def _set_project_fields(self) -> None:
            """PUT /api/projects/<id> with {"folder": "...", "url": "..."} (either or both)."""
            if not self._auth_ok():
                return
            pid = self._path()[len("/api/projects/"):]
            if not PROJECT_RE.match(pid):
                self._error(400, "Invalid project id.", "invalid_request_error")
                return
            ok, payload = self._read_json()
            if not ok:
                return
            if not isinstance(payload, dict) or not ({"folder", "url"} & set(payload)):
                self._error(400, 'Body must include "folder" and/or "url".', "invalid_request_error")
                return
            result = {"id": pid}
            if "folder" in payload:
                raw = payload["folder"]
                try:
                    folder = clean_path(raw) if isinstance(raw, str) else None
                except FsError as e:
                    self._error(400, str(e), "invalid_request_error")
                    return
                if folder is None:
                    self._error(400, "folder must be a string.", "invalid_request_error")
                    return
                if not folder and pid != DEFAULT_PROJECT:
                    self._error(400, "Only the default project can use the root folder.",
                                "invalid_request_error")
                    return
                store.set_folder(pid, folder)
                result["folder"] = folder
            if "url" in payload:
                raw = payload["url"]
                if not isinstance(raw, str) or not SIDE_CHAT_RE.match(raw.strip()):
                    self._error(400, "url must be a muse.ai chat link, e.g. https://muse.ai/thread/<id>.",
                                "invalid_request_error")
                    return
                url = raw.strip().rstrip("/")
                if any(p.get("url", "").rstrip("/") == url for p in store.all()
                       if p["id"] != pid and p.get("url")):
                    self._error(409, "That side chat already belongs to another project.", "conflict")
                    return
                store.set_url(pid, url)
                result["url"] = url
            self._json(200, result)

        def do_DELETE(self) -> None:
            path = self._path()
            if not path.startswith("/api/projects/"):
                self._error(404, "Not found.", "not_found")
                return
            if not self._auth_ok():
                return
            pid = path[len("/api/projects/"):]
            if not PROJECT_RE.match(pid):
                self._error(400, "Invalid project id.", "invalid_request_error")
                return
            if not store.delete(pid):
                self._error(404, f"No project '{pid}'.", "not_found")
                return
            # Only the mapping is removed. The side chat stays on muse.ai.
            self._json(200, {"deleted": pid})

        # -- POST ---------------------------------------------------------
        def do_POST(self) -> None:
            path = self._path()
            if path == "/v1/chat/completions":
                self._chat()
            elif path == "/api/probe":
                self._probe()
            else:
                self._error(404, "Not found.", "not_found")

        def _probe(self) -> None:
            if not self._auth_ok():
                return
            if worker.start_error is not None:
                self._error(503, "Browser is not running. Run 'login' first.", "browser_unavailable")
                return
            try:
                report = worker.run_job(lambda b: b.inspect())
            except TimeoutError as e:
                self._error(504, str(e), "timeout")
                return
            except Exception as e:
                self._error(502, f"probe failed: {e}", "upstream_error")
                return
            self._json(200, report)

        def _chat(self) -> None:
            t0 = time.monotonic()
            self._track = (t0, 0, False, DEFAULT_PROJECT)
            if not self._auth_ok():
                return
            ok, payload = self._read_json()
            if not ok:
                return
            if not isinstance(payload, dict) or not isinstance(payload.get("messages"), list):
                self._error(400, "'messages' must be a list.", "invalid_request_error")
                return
            stream = bool(payload.get("stream"))
            if os.environ.get("BRIDGE_DEBUG"):
                # Shows how a client describes its folder, without message text or secrets.
                names = sorted(k for k in self.headers.keys() if k.lower() != "authorization")
                sys.stderr.write(f"debug headers={names} body_keys={sorted(payload.keys())}\n")
                for m in payload["messages"]:
                    if not isinstance(m, dict):
                        continue
                    for line in _content_text(m.get("content")).splitlines():
                        if re.search(r"cwd|working dir|directory|folder|workspace", line, re.I):
                            sys.stderr.write(f"debug {m.get('role')}: {line.strip()[:200]}\n")
            prefix_pid, messages = split_project_prefix(payload["messages"])
            auto_pid = self._auto_project(payload["messages"])
            project = self._project_from(payload, prefix_pid, auto_pid)
            if project is None:
                self._track = (t0, 0, stream, DEFAULT_PROJECT)
                return
            try:
                prompt = build_prompt(messages)
            except ValueError as e:
                self._track = (t0, 0, stream, project)
                self._error(400, str(e), "invalid_request_error")
                return
            self._track = (t0, len(prompt), stream, project)
            store.touch(project)

            if worker.start_error is not None:
                self._error(503, "Browser is not running. Run 'login' first.", "browser_unavailable")
                return
            try:
                if agent is None:
                    reply = worker.submit(prompt, project)
                else:
                    fs, policy = agent
                    folder = store.folder_for(project)
                    reply = run_agent(
                        protocol_text(policy.allowed_ops, folder) + "\n\n" + prompt,
                        lambda text: worker.submit(text, project),
                        ScopedFS(fs, folder), policy, cfg.max_tool_steps,
                    )
            except TimeoutError as e:
                self._error(504, str(e), "timeout")
                return
            except Exception as e:
                self._error(502, f"muse.ai browser error: {e.__class__.__name__}", "upstream_error")
                return

            if stream:
                self.send_response(200)
                self.send_header("Content-Type", "text/event-stream")
                self.send_header("Cache-Control", "no-cache")
                self.send_header("Connection", "close")
                self.end_headers()
                for event in sse_chunks(cfg.model_name, reply):
                    self.wfile.write(event.encode("utf-8"))
                    self.wfile.flush()
                self._done(200)
            else:
                self._json(200, completion_object(cfg.model_name, reply))

    return Handler


def create_server(cfg: Config, worker: Worker, store: ProjectStore, agent=None) -> ThreadingHTTPServer:
    stats = Stats()
    server = ThreadingHTTPServer((cfg.host, cfg.port),
                                 make_handler(cfg, worker, stats, store, agent))
    server.stats = stats
    return server


# --------------------------------------------------------------------------
# Configuration and commands
# --------------------------------------------------------------------------
def load_dotenv(path: Path) -> None:
    if not path.is_file():
        return
    for raw in path.read_text(encoding="utf-8").splitlines():
        line = raw.strip()
        if not line or line.startswith("#") or "=" not in line:
            continue
        key, value = line.split("=", 1)
        os.environ.setdefault(key.strip(), value.strip().strip('"').strip("'"))


def _bool_env(name: str, default: bool) -> bool:
    raw = os.environ.get(name)
    if raw is None or raw.strip() == "":
        return default
    return raw.strip().lower() in ("1", "true", "yes", "on")


def config_from_env() -> Config:
    bridge_key = os.environ.get("BRIDGE_API_KEY", "").strip()
    if not bridge_key:
        raise SystemExit("BRIDGE_API_KEY is not set. Choose any long random string and put it in .env.")

    selectors = dict(DEFAULT_SELECTORS)
    selectors_path = BASE_DIR / "selectors.json"
    if selectors_path.is_file():
        selectors.update(json.loads(selectors_path.read_text(encoding="utf-8")))

    profile = os.environ.get("PROFILE_DIR", "").strip()

    files_root = os.environ.get("FILES_ROOT", "").strip()
    file_ops = frozenset()
    if files_root:
        raw_ops = os.environ.get("FILE_OPS", "").strip()
        if raw_ops:
            file_ops = frozenset(o.strip() for o in raw_ops.split(",") if o.strip())
        else:
            file_ops = DEFAULT_FILE_OPS
        try:
            Policy(file_ops)
        except ValueError as e:
            raise SystemExit(f"FILE_OPS: {e}")

    return Config(
        files_root=files_root,
        file_ops=file_ops,
        max_tool_steps=int(os.environ.get("MAX_TOOL_STEPS", "8")),
        bridge_key=bridge_key,
        host=os.environ.get("HOST", "127.0.0.1").strip(),
        port=int(os.environ.get("PORT", "8787")),
        chat_url=os.environ.get("MUSE_CHAT_URL", DEFAULT_CHAT_URL).strip() or DEFAULT_CHAT_URL,
        profile_dir=Path(profile) if profile else BASE_DIR / "profile",
        headless=_bool_env("HEADLESS", True),
        reply_timeout=float(os.environ.get("REPLY_TIMEOUT", "180")),
        settle_seconds=float(os.environ.get("SETTLE_SECONDS", "2.5")),
        model_name=os.environ.get("MODEL_NAME", "muse").strip() or "muse",
        selectors=selectors,
        selectors_path=selectors_path,
        projects_path=BASE_DIR / "projects.json",
    )


def cmd_login(cfg: Config) -> int:
    browser = MuseBrowser(cfg, ProjectStore(cfg.projects_path))
    browser.open(headless=False)
    print("A browser window is open. Log in to muse.ai there.")
    input("When you are logged in and can see the chat, press Enter here to save the session... ")
    browser.close()
    print(f"Session saved in {cfg.profile_dir}")
    return 0


def cmd_probe(cfg: Config) -> int:
    browser = MuseBrowser(cfg, ProjectStore(cfg.projects_path))
    browser.open()
    try:
        time.sleep(3)
        report = browser.inspect()
        print(f"Saved page HTML to {report['html_path']}")
        for name, count in report["counts"].items():
            print(f"  {name:<9} matches={count:<3} selector={cfg.selectors[name]}")
        print("If a count is 0 for 'input' or 'reply', edit selectors.json using probe.html.")
    finally:
        browser.close()
    return 0


def cmd_serve(cfg: Config) -> int:
    store = ProjectStore(cfg.projects_path)
    worker = Worker(MuseBrowser(cfg, store), cfg.reply_timeout)
    worker.start()
    worker.ready.wait(120)
    if worker.start_error is not None:
        print(f"Browser failed to start: {worker.start_error}", file=sys.stderr)
        print("Run 'python muse_bridge.py login' first, and check the Playwright install.", file=sys.stderr)
        return 1

    agent = None
    if cfg.file_ops:
        try:
            fs = LocalFS(cfg.files_root)
        except FsError as e:
            raise SystemExit(f"{e}. Check FILES_ROOT in .env.")
        print(f"File tools: {cfg.files_root} ({', '.join(sorted(cfg.file_ops))})", flush=True)
        agent = (fs, Policy(cfg.file_ops))

    server = create_server(cfg, worker, store, agent)
    print(f"Muse bridge on http://{cfg.host}:{cfg.port}/v1  model={cfg.model_name}", flush=True)
    print(f"Dashboard: http://{cfg.host}:{cfg.port}/ui", flush=True)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        server.server_close()
        worker.stop()
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Local OpenAI-compatible bridge for muse.ai side chats.")
    parser.add_argument("command", nargs="?", default="serve",
                        choices=["serve", "login", "probe"])
    parser.add_argument("--env-file", default=str(BASE_DIR / ".env"))
    args = parser.parse_args(argv)

    load_dotenv(Path(args.env_file))
    cfg = config_from_env()
    if args.command == "login":
        return cmd_login(cfg)
    if args.command == "probe":
        return cmd_probe(cfg)
    return cmd_serve(cfg)


if __name__ == "__main__":
    raise SystemExit(main())
