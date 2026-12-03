# Muse Bridge

A local OpenAI-compatible API (`/ai/chat/completions`) that forwards requests to your
**muse.ai chat**, using a browser session that you log in to yourself.

muse.ai does not provide an API key. This bridge does not use one. It drives the
chat page in a Chromium browser (via CDP), types each message, and returns the reply.
The `BRIDGE_API_KEY` you set only protects this local server.

```
your app / SDK / UI ──► http://127.0.0.1:8787/ai ──► browser (your muse.ai login) ──► muse.ai chat
```

## Requirements

- Rust toolchain (cargo 1.85+, edition 2024)
- Node.js 20+ and pnpm (only to build the dashboard UI in `ui/`)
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

## Development

Run the backend and the UI dev server in two terminals. The UI dev server
proxies `/api` and `/ai` to the bridge, so the dashboard talks to the same
server:

```powershell
# Terminal 1: bridge (http://127.0.0.1:8787/)
cargo run -- serve
```

```powershell
# Terminal 2: dashboard dev server (http://localhost:3000/)
cd ui
pnpm install
pnpm dev
```

Useful checks while developing:

```powershell
cargo test            # Rust tests (fake browser, no muse.ai account needed)
cd ui; pnpm typecheck
```

`cargo run -- serve` rebuilds the backend on every start; `pnpm dev`
hot-reloads the UI. The bridge serves the last generated UI from
`ui/.output/public` when the dev server is not running.

## Production

The release binary is self-contained except for its data and the built UI:
it reads `.env`, `bridge.db`, and the browser profiles from the folder it is
started in, and serves the dashboard from `ui/.output/public`. **Always start
it from the project root** — the working directory is where it looks for all
of these.

```powershell
# 1. Build the dashboard UI (once per UI change)
cd ui
pnpm install
pnpm generate
cd ..

# 2. Build the release binary (once per Rust change)
cargo build --release

# 3. Run it from the project root
.\target\release\muse-bridge.exe serve
```

Open http://127.0.0.1:8787/. The server prints the active account on start
(`Active account: syifarahmat.id (...)`) — that account owns the browser
while the server runs.

Restart the server to pick up a new binary, a rebuilt UI, or a `.env`
change. Settings changed on the Config page are stored in `bridge.db`; the
browser path takes effect on restart. To stop the server, press `Ctrl+C` in
its terminal, or:

```powershell
taskkill /IM muse-bridge.exe
```

If the browser profile is locked after a forced stop, close the leftover
Edge processes whose command line mentions the project folder before
starting again.

There is no built-in service or daemon mode: keep the terminal open, or
start the binary at logon with Windows Task Scheduler (program
`D:\Projects\Rust\MuseAIBridge\target\release\muse-bridge.exe`,
arguments `serve`, "Start in" `D:\Projects\Rust\MuseAIBridge`).

Update procedure: `git pull`, rebuild the UI (`pnpm generate`) and the
binary (`cargo build --release`), then restart the server.

The server binds `127.0.0.1` by default: it is reachable only from this
machine. Keep it that way — the bridge key is the only authentication, and
the bridge can read and write files under `FILES_ROOT`.

## Use it

```bash
curl http://127.0.0.1:8787/ai/chat/completions \
  -H "Authorization: Bearer <redacted>" \
  -H "Content-Type: application/json" \
  -d '{"messages":[{"role":"user","content":"Halo"}]}'
```

Python client (OpenAI SDK):

```python
from openai import OpenAI

client = OpenAI(base_url="http://127.0.0.1:8787/ai", api_key="<redacted>")
r = client.chat.completions.create(model="muse", messages=[{"role": "user", "content": "Hi"}])
print(r.choices[0].message.content)
```

For GUI tools, use Base URL `http://127.0.0.1:8787/ai`, the bridge key as the API key, and model `muse`. (The legacy `/v1` base URL still works as an alias.) Model `muse` chats in the `default` project; `muse:<project>` (for example `muse:Demo`) chats in that project. Clients that use the configured URL verbatim instead of appending `/chat/completions` (VS Code custom endpoint) need the full `http://127.0.0.1:8787/ai/chat/completions`, or the bare `http://127.0.0.1:8787/ai`, which is the same handler.

## Dashboard UI

The dashboard at `/` is a static Nuxt build (Nuxt UI chat template),
served by the Rust binary — no Node server at runtime.

```powershell
cd ui
pnpm install
pnpm dev        # development: http://localhost:3000/ (proxies /api and /ai to :8787)
pnpm generate   # production build into ui/.output/public
```

After `pnpm generate`, start the bridge as usual (`cargo run -- serve`)
and open http://127.0.0.1:8787/. If the UI was never built, `/`
answers 503 with build instructions. The bridge key is set on the Config page and kept in the browser's localStorage.

## Endpoints

| Route | Auth | Notes |
| --- | --- | --- |
| `POST /ai/chat/completions` | Bearer | Supports `stream: true`. Streaming sends one `chat.completion.chunk` per partial reply text while muse.ai types (delta = fresh suffix), then a final chunk with the complete settled text + fresh media and `finish_reason: "stop"`, then `[DONE]`. The final chunk's `delta.content` is the full text: replace, don't append, because the page text can be revised mid-stream. Tool rounds (file-tool turns) are never streamed, only the final user-facing reply. A failure mid-stream arrives as an `{"error": {"message", "type"}}` event followed by `[DONE]`. |
| `POST /ai` | Bearer | Bare chat-completions endpoint (same handler as `/ai/chat/completions`): for clients that use the configured URL verbatim instead of appending `/chat/completions`. |
| `GET /ai/models` | Bearer | Lists the configured model name, plus `muse:<project>` per project. (`/v1/models` is the same.) |
| `GET /health` | none | Reports whether the browser started. |
| `GET /` | none | Dashboard: status, logs, projects, selectors, probe. |

Management API (all Bearer): `GET /api/status`, `GET /api/logs`,
`GET /api/projects`, `PUT /api/projects/{id}`, `DELETE /api/projects/{id}`,
`GET /api/projects/{id}/messages?limit=N`, `GET /api/config`,
`PUT /api/selectors`, `POST /api/probe`,
`GET /api/accounts`, `POST /api/accounts`, `DELETE /api/accounts/{id}`, `POST /api/accounts/{id}/switch`,
`POST /api/accounts/{id}/login/start`, `POST /api/accounts/{id}/login/finish`,
`POST /api/accounts/{id}/login/cancel`,
`GET /api/monitor/screenshot`.

## Storage (SQLite)

Accounts, projects, non-secret config, selectors, request logs and chat
history live in one SQLite database, `bridge.db`, next to `.env`
(`rusqlite` with the `bundled` feature, WAL mode). The old JSON files
(`projects.json`, `accounts.json`, `selectors.json`) are imported exactly
once on first start and then no longer read; they may stay on disk as a
backup. `BRIDGE_API_KEY` stays in `.env` and is never stored in the DB;
browser login sessions stay in `profile/` / `profiles/<id>/`.

- `GET /api/projects/{id}/messages?limit=N` returns the newest N turns
  for a project (default 100, clamped to 1..=500) in chronological order:
  `{"project", "thread_uuid", "messages": [{id, project_id, thread_uuid,
  role, content, media, created_at}]}`. Every finished chat turn (user
  prompt + final assistant reply, media included as data URLs) is
  recorded there; the chat page loads it on open, so history survives a
  reload. Media items whose data URL exceeds 16M chars (~12 MiB decoded)
  are kept as an explicit placeholder (`data_url` empty +
  `omitted_reason`) instead of being dropped silently.
- `GET /api/logs` now reads the `logs` table (newest 1000 rows, kept
  across restarts); `requests_total` / `errors_total` in `/api/status`
  still reset per restart.
- Non-secret config (`chat_url`, `model_name`, `reply_timeout`,
  `settle_seconds`, `headless`, `browser_path`) is seeded into the `config` table from
  `.env` on first start; afterwards the DB is the runtime source, so a
  later `.env` edit to one of these keys does not override the stored
  value (delete that row in `bridge.db` to re-seed it).
- The global identity instruction (`identity_instruction` in the `config`
  table, edited on the Config page) is merged into the prompt sent on a
  project's first turn, so muse.ai answers as that identity; it is never
  stored as a chat message. Empty disables it.
- The browser executable (`browser_path` in the `config` table, edited on
  the Config page or via `BROWSER_PATH` in `.env`) picks which Chromium
  browser to launch — Chrome, Brave, or Edge. Empty means auto-detection
  (Edge on this machine). It takes effect on restart, and switching
  browsers means logging in again once in the new browser's profile.

## Multiple accounts (multi-akun muse.ai)

The bridge can use more than one muse.ai account, one at a time. Each
account has its own browser profile folder; the active account owns the
browser while the server runs. Switching accounts restarts the browser on
the other profile — chats arriving during the restart are rejected with
503, and `/api/status` reports `switching: true` until it finishes.

New accounts can be added and logged in from the dashboard (user menu
at the bottom left -> Tambah akun): a visible muse.ai login window opens
for the new account. The CLI way still works:
`PROFILE_DIR=profiles/<id> cargo run -- login`.

Accounts live in the `accounts` table of `bridge.db` (the old
`accounts.json` was imported once on first start). For example, `default`
uses `profile/` and a second account `pribadi` uses `profiles/pribadi/`.

The `default` account uses the existing `profile/` folder, so the current
login keeps working with no migration. New accounts use `profiles/<id>/`.

Add and log in to a second account (PowerShell):

```powershell
# 1. Log in with a visible browser; the session is saved to profiles/kedua
$env:PROFILE_DIR = "profiles/kedua"; cargo run -- login
# 2. Register the account (needs the server running), then switch to it:
#    POST /api/accounts {"id": "kedua", "name": "Kedua"}
#    POST /api/accounts/kedua/switch
#    ...or pick it in the dashboard sidebar (Akun muse.ai).
```

`serve` always starts on the active account from `bridge.db`;
`PROFILE_DIR` only steers `login` / `probe`. Switching back is the same
call with `default`.

Caveat: project → side-chat URLs in `bridge.db` belong to the account
that created them. After switching to another account, a stored thread URL
may not exist there, and the first chat for that project can fail. Fix it
by deleting the project in the dashboard (its side chat on muse.ai is not
deleted — the bridge just opens a fresh one) or by putting the new
account's thread URL with `PUT /api/projects/{id}`.

## How a request is handled

- Only the newest user message is typed into muse.ai, because muse.ai keeps its own
  conversation history in the chat. Client system prompts are not forwarded.
- Requests run one at a time on a single browser page (a queue serializes them).
- A reply is complete when its text stops changing for `SETTLE_SECONDS` and the
  stop button is gone.
- The project is picked in this order: `X-Project` header, `project` field,
  `muse:<project>` model name, `@<project>` prefix on the latest user message,
  or the working directory under `FILES_ROOT`. Each project gets its own muse.ai
  side chat, remembered in `bridge.db`.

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
`probe.html` and update the selector on the Config page (or `PUT /api/selectors`).
Selectors live in `bridge.db`; `selectors.json` is only read once on first start
as the seed. The `PUT /api/selectors` body has the same shape:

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
  so untagged requests never reach your other projects. The `default` mapping is stored in `bridge.db`.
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
| `PROFILE_DIR` | `profile` | Browser profile for `login` / `probe`. `serve` follows the active account in `bridge.db` instead. |
| `BROWSER_PATH` | empty (auto-detect) | Path to the browser executable (Chrome, Brave, or Edge). Empty means auto-detection. Takes effect on restart; switching browsers means logging in again once in the new browser's profile. |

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
- `profiles/` holds the other accounts' sessions. Same rule: private, never commit.
- Rust-only since 2026-12-02: the original Python implementation was removed.
  Git history still holds it (`git show HEAD:muse_bridge.py`).
