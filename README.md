# Muse Bridge

A local OpenAI-compatible API (`/v1/chat/completions`) that forwards requests to your
**muse.ai chat**, using a browser session that you log in to yourself.

muse.ai does not provide an API key. This bridge does not use one. It drives the
chat page in a Chromium browser (via CDP), types each message, and returns the reply.
The `BRIDGE_API_KEY` you set only protects this local server.

```
your app / SDK / UI ──► http://127.0.0.1:8787/v1 ──► browser (your muse.ai login) ──► muse.ai chat
```

## Requirements

- Rust toolchain (cargo 1.85+, edition 2024)
- A Chromium or Chrome browser the bridge can launch

Build once (PowerShell):

```powershell
cargo build --release
```

The binary is `target\release\muse-bridge.exe`. The examples below use
`cargo run -- <command>` so you do not have to type the binary path.

## Setup

1. Create `.env` from the template and set `BRIDGE_API_KEY` (any long random string):

   ```powershell
   copy .env.example .env
   [Convert]::ToBase64String([Security.Cryptography.RandomNumberGenerator]::GetBytes(32))
   ```

2. Log in to muse.ai once. A visible browser opens, and the session is saved to `profile/`:

   ```powershell
   cargo run -- login
   ```

   Log in, open the chat, then press Enter in the terminal.

3. Check the selectors (see below), then start the bridge:

   ```powershell
   cargo run -- probe
   cargo run -- serve
   ```

## Use it

```bash
curl http://127.0.0.1:8787/v1/chat/completions \
  -H "Authorization: Bearer <redacted>" \
  -H "Content-Type: application/json" \
  -d '{"messages":[{"role":"user","content":"Halo"}]}'
```

Python client (OpenAI SDK):

```python
from openai import OpenAI

client = OpenAI(base_url="http://127.0.0.1:8787/v1", api_key="<redacted>")
r = client.chat.completions.create(model="muse", messages=[{"role": "user", "content": "Hi"}])
print(r.choices[0].message.content)
```

For GUI tools, use Base URL `http://127.0.0.1:8787/v1`, the bridge key as the API key, and model `muse`.

## Endpoints

| Route | Auth | Notes |
| --- | --- | --- |
| `POST /v1/chat/completions` | Bearer | Supports `stream: true`. Streaming sends the full reply in one SSE chunk. |
| `GET /v1/models` | Bearer | Lists the configured model name, plus `muse:<project>` per project. |
| `GET /health` | none | Reports whether the browser started. |
| `GET /ui` | none | Dashboard: status, logs, projects, selectors, probe. |

Management API (all Bearer): `GET /api/status`, `GET /api/logs`,
`GET /api/projects`, `PUT /api/projects/{id}`, `DELETE /api/projects/{id}`,
`GET /api/config`, `PUT /api/selectors`, `POST /api/probe`.

## How a request is handled

- Only the newest user message is typed into muse.ai, because muse.ai keeps its own
  conversation history in the chat. Client system prompts are not forwarded.
- Requests run one at a time on a single browser page (a queue serializes them).
- A reply is complete when its text stops changing for `SETTLE_SECONDS` and the
  stop button is gone.
- The project is picked in this order: `X-Project` header, `project` field,
  `muse:<project>` model name, `@<project>` prefix on the latest user message,
  or the working directory under `FILES_ROOT`. Each project gets its own muse.ai
  side chat, remembered in `projects.json`.

## Selectors

The muse.ai chat markup is not public, so the defaults in `src/config.rs` are guesses:

| Name | Purpose |
| --- | --- |
| `input` | the message box |
| `send` | the send button (Enter is used if none is found) |
| `reply` | each assistant message |
| `busy` | a button that appears while the reply is generating |
| `new_chat` | the button that opens a new side chat |

Run `cargo run -- probe`. It saves `probe.html` and prints how many elements
each selector matches. If `input` or `reply` shows 0, find the real markup in
`probe.html` and put the correct selector in `selectors.json`:

```json
{
  "input": "div[role='textbox']",
  "reply": "div.assistant-message"
}
```

## Project file tools

muse.ai cannot reach files on your computer. The bridge runs on the same machine, so it
reads and writes the project files directly, inside `FILES_ROOT`.

```
muse.ai ──(tool tags in its reply)──► bridge ──► your project folders under FILES_ROOT
```

1. Set the folder that holds your projects in `.env`:

   ```
   FILES_ROOT=D:\Project
   ```

2. Start the bridge:

   ```powershell
   cargo run -- serve
   ```

3. Ask in chat, for example *"read src/app.js and add a docstring"*. Muse replies with tool tags,
   the bridge runs them and returns the results to the same side chat, and Muse
   gives the final answer when it is done.

Tools Muse can use: `list`, `read`, `write` (replaces the whole file), `mkdir`, `move`, `copy`,
and `delete`. `delete` is off unless you add it to `FILE_OPS`.

### One root, many projects

Set `FILES_ROOT` once to the folder that holds all your projects (e.g. `D:\Project`).
Each project id maps to a subfolder of it:

- Requests without a project name (`default`) use `D:\Project\General`. It is a dedicated folder,
  so untagged requests never reach your other projects. The `default` mapping is stored in `projects.json`.
- Any other project id defaults to a folder with that name (`D:\Project\<id>`). Set a different one
  in the dashboard if needed.
- Set another folder with the dashboard **Projects** page, or:

  ```bash
  curl -X PUT http://127.0.0.1:8787/api/projects/pong \
    -H "Authorization: Bearer <redacted>" -H "Content-Type: application/json" \
    -d '{"folder":"Others/Pong"}'
  ```

Muse gets the folder name in its instructions and sees paths relative to it, so
switching projects needs no restart. Paths cannot leave the project folder,
and the folder itself cannot be deleted, moved, or overwritten.

Safety rules in the bridge:

- Paths are relative to `FILES_ROOT`. `..`, absolute paths, drive letters, and symlinks that point
  outside the root are refused.
- `.git/` is never accessible.
- Files named `.env`, `.env.*`, `*.pem`, `*.key`, `*.p12`, `id_rsa*`, and `*.kdbx` are never read or
  written. Their contents would be sent to muse.ai.
- Writes are capped at 1 MB. Reads are cut to 20,000 characters.
- Each request runs at most `MAX_TOOL_STEPS` rounds (default 8).
- Logs show the tool, path, and result status, never file contents.

**Anything Muse reads from the project is sent to muse.ai's servers.** Only point the
bridge at folders you are comfortable sharing that way.

## Configuration

| Variable | Default | Purpose |
| --- | --- | --- |
| `BRIDGE_API_KEY` | (required) | Key for local clients. Not a muse.ai key. |
| `FILES_ROOT` | empty | Folder holding your projects, e.g. `D:\Project`. Setting it turns on file tools. |
| `FILE_OPS` | `list,read,write,mkdir,move,copy` | Tools Muse may use. Add `delete` to allow deletes. |
| `MAX_TOOL_STEPS` | `8` | Tool rounds allowed per request. |
| `HOST` / `PORT` | `127.0.0.1` / `8787` | Listen address. |
| `MODEL_NAME` | `muse` | Model name reported to clients. |
| `MUSE_CHAT_URL` | `https://muse.ai/` | Chat page to drive. |
| `HEADLESS` | `1` | Set to `0` to watch the browser. |
| `REPLY_TIMEOUT` | `180` | Seconds to wait for a reply to start. |
| `SETTLE_SECONDS` | `2.5` | Seconds of unchanged text before a reply counts as done. |
| `PROFILE_DIR` | `profile` | Browser profile holding your login. |

## Test

```powershell
cargo test
```

The tests use a fake browser, so they need no muse.ai account and no Chromium.
They cover the API key check, request validation, the response format, prompt building,
tool parsing and policy, the file sandbox, and serialized requests. They do **not**
test the real muse.ai page. Run `probe` and a real request to verify that.

## Notes

- Using a consumer web app through automation may violate muse.ai's terms of service,
  and the page layout can change at any time. Treat this as a personal, local tool.
- `profile/` contains your logged-in session. Keep it private and do not commit it.
- Rust-only since 2026-12-02: the original Python implementation was removed.
  Git history still holds it (`git show HEAD:muse_bridge.py`).
