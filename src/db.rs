//! SQLite storage (`bridge.db`): the single source of truth for accounts,
//! projects, non-secret config, selectors, request logs and chat history.
//!
//! The JSON files (`projects.json`, `accounts.json`, `selectors.json`) are
//! imported exactly once, the first time the database is opened; a
//! `meta` row (`imported_json_v1 = 1`) makes the import idempotent, so a
//! restart never duplicates data. The JSON files may stay on disk as a
//! backup, but nothing reads them afterwards.
//!
//! Access is one `Arc<Mutex<Connection>>` in WAL mode, as required by the
//! migration brief: critical sections are single short statements, no pool.
//! `BRIDGE_API_KEY` is never stored here (it stays in `.env`).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use chrono::Local;
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};

use crate::accounts::{AccountEntry, AccountRecord, DEFAULT_ACCOUNT, DEFAULT_PROFILE_DIR};
use crate::browser::MediaItem;
use crate::config::default_selectors;
use crate::store::{ProjectEntry, ProjectRecord};

/// Keep at most this many log rows; older rows are pruned on insert.
pub const MAXIMUM_LOG_ENTRIES: usize = 1000;

/// A stored media item is dropped from history when its data URL is longer
/// than this (~12 MiB decoded). The item is kept as an explicit placeholder
/// (empty `data_url` + `omitted_reason`) and the omission is counted, so it
/// is never silently discarded. User uploads are capped at 8 MiB decoded
/// (~10.7M chars) by the request path, so they always fit; this cap only
/// bites on very large generated media (e.g. long videos) from muse.ai.
pub const MAXIMUM_STORED_MEDIA_CHARS: usize = 16_000_000;

fn now_timestamp() -> String {
    Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

/// One request-log row. Same columns as the old in-memory `Stats` entries,
/// plus the row `id` (the `logs` table keeps the newest 1000).
#[derive(Debug, Clone, Serialize)]
pub struct LogEntry {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<i64>,
    pub time: String,
    pub project: String,
    pub status: u16,
    pub duration_milliseconds: u64,
    pub prompt_chars: usize,
    pub stream: bool,
}

/// The quoted message of a reply (`chat_messages.reply_to`, stored as a
/// JSON string in SQLite, served as an object).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReplyRef {
    pub role: String,
    pub text: String,
}

/// One recorded chat-history row, as served by
/// `GET /api/projects/{id}/messages`.
#[derive(Debug, Clone, Serialize)]
pub struct ChatMessage {
    pub id: i64,
    pub project_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_uuid: Option<String>,
    pub role: String,
    pub content: String,
    /// Quoted message of a reply (see `strip_quote_prefix` in server.rs).
    /// Absent for plain messages.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<ReplyRef>,
    #[serde(default)]
    pub media: Vec<serde_json::Value>,
    pub created_at: String,
}

/// Extract the thread UUID from a stored muse.ai thread URL
/// (`https://muse.ai/thread/<uuid>`), or `None` when there is none.
pub fn thread_uuid_of_url(url: &str) -> Option<String> {
    let rest = url.split("/thread/").nth(1)?;
    let seg = rest.split(['/', '?', '#']).next()?;
    if seg.len() == 36
        && seg
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() || byte == b'-')
    {
        Some(seg.to_string())
    } else {
        None
    }
}

/// Serialize media items for `chat_messages.media_json`.
///
/// Returns `(json_or_None, omitted_count)`: `None` when there is no media.
/// Items whose data URL exceeds [`MAXIMUM_STORED_MEDIA_CHARS`] are kept as an
/// explicit placeholder (`data_url` empty + `omitted_reason`) instead of
/// being dropped silently; the caller should log the count.
pub fn media_to_json(media: &[MediaItem]) -> (Option<String>, usize) {
    if media.is_empty() {
        return (None, 0);
    }
    let mut omitted = 0usize;
    let mut items = Vec::with_capacity(media.len());
    for media_item in media {
        if media_item.data_url.len() > MAXIMUM_STORED_MEDIA_CHARS {
            omitted += 1;
            items.push(serde_json::json!({
                "type": media_item.media_type,
                "data_url": "",
                "alt": media_item.alt,
                "omitted_reason": format!(
                    "media_too_large: {} chars exceeds the {} char storage cap",
                    media_item.data_url.len(),
                    MAXIMUM_STORED_MEDIA_CHARS
                ),
            }));
        } else {
            items.push(serde_json::to_value(media_item).unwrap_or(serde_json::Value::Null));
        }
    }
    (
        Some(serde_json::to_string(&items).unwrap_or_else(|_| "[]".to_string())),
        omitted,
    )
}

/// Whole `accounts.json` document, for the one-time import only.
#[derive(Debug, Deserialize)]
struct AccountsFileJson {
    #[serde(default = "default_active_json")]
    active: String,
    #[serde(default)]
    accounts: BTreeMap<String, AccountEntry>,
}

fn default_active_json() -> String {
    DEFAULT_ACCOUNT.to_string()
}

pub struct Database {
    connection: Mutex<Connection>,
    base_dir: PathBuf,
}

fn schema_sql() -> &'static str {
    "
    CREATE TABLE IF NOT EXISTS meta(
        key TEXT PRIMARY KEY,
        value TEXT NOT NULL
    );
    CREATE TABLE IF NOT EXISTS accounts(
        id TEXT PRIMARY KEY,
        name TEXT NOT NULL,
        profile_dir TEXT NOT NULL
    );
    CREATE TABLE IF NOT EXISTS projects(
        id TEXT PRIMARY KEY,
        url TEXT,
        folder TEXT,
        updated TEXT,
        account_id TEXT NOT NULL DEFAULT 'default'
    );
    CREATE TABLE IF NOT EXISTS config(
        key TEXT PRIMARY KEY,
        value TEXT NOT NULL
    );
    CREATE TABLE IF NOT EXISTS selectors(
        name TEXT PRIMARY KEY,
        value TEXT NOT NULL
    );
    CREATE TABLE IF NOT EXISTS logs(
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        time TEXT NOT NULL,
        project TEXT NOT NULL,
        status INTEGER NOT NULL,
        duration_milliseconds INTEGER NOT NULL,
        prompt_chars INTEGER NOT NULL,
        stream INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS chat_messages(
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        project_id TEXT NOT NULL,
        thread_uuid TEXT,
        role TEXT NOT NULL,
        content TEXT NOT NULL,
        media_json TEXT,
        reply_to TEXT,
        created_at TEXT NOT NULL
    );
    CREATE INDEX IF NOT EXISTS idx_chat_messages_project
        ON chat_messages(project_id, id);
    "
}

impl Database {
    /// Open (or create) `bridge.db`, enable WAL, create the schema, and run
    /// the one-time JSON import when `meta.imported_json_v1` is not set.
    pub fn open(db_path: &Path, base_dir: &Path) -> Result<Arc<Self>, String> {
        let connection = Connection::open(db_path)
            .map_err(|error| format!("Cannot open {}: {error}", db_path.display()))?;
        connection
            .execute_batch("PRAGMA journal_mode=WAL;")
            .map_err(|error| format!("Cannot enable WAL on {}: {error}", db_path.display()))?;
        connection
            .execute_batch(schema_sql())
            .map_err(|error| format!("Cannot create schema in {}: {error}", db_path.display()))?;
        // Added after the first release: `reply_to` on chat_messages.
        // ADD COLUMN has no IF NOT EXISTS, so the duplicate-column error
        // on already-migrated DBs is expected and ignored.
        let _ = connection.execute_batch("ALTER TABLE chat_messages ADD COLUMN reply_to TEXT;");

        let database = Arc::new(Self {
            connection: Mutex::new(connection),
            base_dir: base_dir.to_path_buf(),
        });
        database.import_json_once()?;
        database.ensure_default_account()?;
        database.ensure_active_account()?;
        database.seed_selectors_if_empty();
        Ok(database)
    }

    // -- meta ---------------------------------------------------------------

    pub fn meta_get(&self, key: &str) -> Option<String> {
        let connection = self.connection.lock().unwrap();
        match connection.query_row(
            "SELECT value FROM meta WHERE key = ?1",
            params![key],
            |row| row.get::<_, String>(0),
        ) {
            Ok(value) => Some(value),
            Err(rusqlite::Error::QueryReturnedNoRows) => None,
            Err(error) => {
                eprintln!("db: meta_get {key}: {error}");
                None
            }
        }
    }

    pub fn meta_set(&self, key: &str, value: &str) -> Result<(), String> {
        let connection = self.connection.lock().unwrap();
        connection
            .execute(
                "INSERT INTO meta(key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![key, value],
            )
            .map_err(|error| format!("meta_set {key}: {error}"))?;
        Ok(())
    }

    // -- one-time JSON import ------------------------------------------------

    /// Import `projects.json`, `accounts.json` and `selectors.json` from the
    /// base directory when the import flag is not set. Existing rows win
    /// (`INSERT OR IGNORE`), and the flag is written last, so a crash
    /// mid-import simply re-runs it on the next start without duplicating.
    /// A malformed JSON file fails startup loudly instead of losing data.
    fn import_json_once(&self) -> Result<(), String> {
        if self.meta_get("imported_json_v1") == Some("1".to_string()) {
            return Ok(());
        }

        let projects_path = self.base_dir.join("projects.json");
        if projects_path.is_file() {
            let raw = fs::read_to_string(&projects_path)
                .map_err(|error| format!("Cannot read {}: {error}", projects_path.display()))?;
            let parsed: BTreeMap<String, ProjectEntry> = serde_json::from_str(&raw)
                .map_err(|error| format!("Invalid JSON in {}: {error}", projects_path.display()))?;
            let connection = self.connection.lock().unwrap();
            for (id, entry) in parsed {
                connection
                    .execute(
                        "INSERT OR IGNORE INTO projects(id, url, folder, updated)
                     VALUES (?1, ?2, ?3, ?4)",
                        params![id, entry.url, entry.folder, entry.updated],
                    )
                    .map_err(|error| format!("Import projects: {error}"))?;
            }
        }

        let accounts_path = self.base_dir.join("accounts.json");
        if accounts_path.is_file() {
            let raw = fs::read_to_string(&accounts_path)
                .map_err(|error| format!("Cannot read {}: {error}", accounts_path.display()))?;
            let parsed: AccountsFileJson = serde_json::from_str(&raw)
                .map_err(|error| format!("Invalid JSON in {}: {error}", accounts_path.display()))?;
            let connection = self.connection.lock().unwrap();
            for (id, entry) in &parsed.accounts {
                connection
                    .execute(
                        "INSERT OR IGNORE INTO accounts(id, name, profile_dir)
                     VALUES (?1, ?2, ?3)",
                        params![id, entry.name, entry.profile_dir],
                    )
                    .map_err(|error| format!("Import accounts: {error}"))?;
            }
            if parsed.accounts.contains_key(&parsed.active) {
                connection
                    .execute(
                        "INSERT OR IGNORE INTO meta(key, value) VALUES ('active_account', ?1)",
                        params![parsed.active],
                    )
                    .map_err(|error| format!("Import active account: {error}"))?;
            }
        }

        let selectors_path = self.base_dir.join("selectors.json");
        if selectors_path.is_file() {
            let raw = fs::read_to_string(&selectors_path)
                .map_err(|error| format!("Cannot read {}: {error}", selectors_path.display()))?;
            let parsed: BTreeMap<String, String> = serde_json::from_str(&raw).map_err(|error| {
                format!("Invalid JSON in {}: {error}", selectors_path.display())
            })?;
            let connection = self.connection.lock().unwrap();
            for (name, value) in parsed {
                connection
                    .execute(
                        "INSERT OR IGNORE INTO selectors(name, value) VALUES (?1, ?2)",
                        params![name, value],
                    )
                    .map_err(|error| format!("Import selectors: {error}"))?;
            }
        }

        self.meta_set("imported_json_v1", "1")?;
        Ok(())
    }

    /// The `default` account always exists, so the pre-existing `profile/`
    /// login keeps working with no migration step.
    fn ensure_default_account(&self) -> Result<(), String> {
        let connection = self.connection.lock().unwrap();
        connection
            .execute(
                "INSERT OR IGNORE INTO accounts(id, name, profile_dir) VALUES (?1, ?2, ?3)",
                params![DEFAULT_ACCOUNT, "Default", DEFAULT_PROFILE_DIR],
            )
            .map_err(|error| format!("Ensure default account: {error}"))?;
        Ok(())
    }

    /// The active account marker must point at a known account; a stale or
    /// missing value falls back to `default`.
    fn ensure_active_account(&self) -> Result<(), String> {
        let active = self.meta_get("active_account");
        let valid = match &active {
            Some(id) => {
                let connection = self.connection.lock().unwrap();
                connection
                    .query_row(
                        "SELECT COUNT(*) FROM accounts WHERE id = ?1",
                        params![id],
                        |row| row.get::<_, i64>(0),
                    )
                    .unwrap_or(0)
                    > 0
            }
            None => false,
        };
        if !valid {
            self.meta_set("active_account", DEFAULT_ACCOUNT)?;
        }
        Ok(())
    }

    /// Default selectors when the table is empty (fresh DB, no JSON import).
    fn seed_selectors_if_empty(&self) {
        let connection = self.connection.lock().unwrap();
        let count: i64 = connection
            .query_row("SELECT COUNT(*) FROM selectors", [], |row| row.get(0))
            .unwrap_or(0);
        if count > 0 {
            return;
        }
        for (name, value) in default_selectors() {
            let _ = connection.execute(
                "INSERT OR IGNORE INTO selectors(name, value) VALUES (?1, ?2)",
                params![name, value],
            );
        }
    }

    // -- projects ------------------------------------------------------------

    pub fn project_get(&self, id: &str) -> Option<ProjectEntry> {
        let connection = self.connection.lock().unwrap();
        match connection.query_row(
            "SELECT url, folder, updated, account_id FROM projects WHERE id = ?1",
            params![id],
            |row| {
                Ok(ProjectEntry {
                    url: row.get(0)?,
                    folder: row.get(1)?,
                    updated: row.get(2)?,
                    account_id: row.get(3)?,
                })
            },
        ) {
            Ok(error) => Some(error),
            Err(rusqlite::Error::QueryReturnedNoRows) => None,
            Err(error) => {
                eprintln!("db: project_get {id}: {error}");
                None
            }
        }
    }

    pub fn project_all(&self) -> Vec<ProjectRecord> {
        let connection = self.connection.lock().unwrap();
        let mut statement = match connection
            .prepare("SELECT id, url, folder, updated, account_id FROM projects ORDER BY id")
        {
            Ok(statement) => statement,
            Err(error) => {
                eprintln!("db: project_all: {error}");
                return Vec::new();
            }
        };
        let rows = statement.query_map([], |row| {
            Ok(ProjectRecord {
                id: row.get(0)?,
                entry: ProjectEntry {
                    url: row.get(1)?,
                    folder: row.get(2)?,
                    updated: row.get(3)?,
                    account_id: row.get(4)?,
                },
            })
        });
        match rows {
            Ok(mapped) => mapped.filter_map(|result| result.ok()).collect(),
            Err(error) => {
                eprintln!("db: project_all: {error}");
                Vec::new()
            }
        }
    }

    /// Projects owned by one account. Rows written before account_id
    /// existed count as the default account (COALESCE), so a live
    /// bridge.db that has not had the manual column edit yet keeps
    /// listing its projects under default instead of vanishing.
    pub fn project_all_for(&self, account_id: &str) -> Vec<ProjectRecord> {
        let connection = self.connection.lock().unwrap();
        let mut statement = match connection.prepare(
            "SELECT id, url, folder, updated, account_id FROM projects WHERE COALESCE(account_id, 'default') = ?1 ORDER BY id",
        ) {
            Ok(statement) => statement,
            Err(error) => {
                eprintln!("db: project_all_for: {error}");
                return Vec::new();
            }
        };
        let rows = statement.query_map(params![account_id], |row| {
            Ok(ProjectRecord {
                id: row.get(0)?,
                entry: ProjectEntry {
                    url: row.get(1)?,
                    folder: row.get(2)?,
                    updated: row.get(3)?,
                    account_id: row.get(4)?,
                },
            })
        });
        match rows {
            Ok(mapped) => mapped.filter_map(|result| result.ok()).collect(),
            Err(error) => {
                eprintln!("db: project_all_for: {error}");
                Vec::new()
            }
        }
    }

    pub fn project_set_url(&self, id: &str, url: &str, account_id: &str) -> Result<(), String> {
        let connection = self.connection.lock().unwrap();
        connection.execute(
            "INSERT INTO projects(id, url, account_id, updated) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(id) DO UPDATE SET url = excluded.url, account_id = excluded.account_id, updated = excluded.updated",
            params![id, url, account_id, now_timestamp()],
        )
        .map_err(|error| format!("project_set_url {id}: {error}"))?;
        Ok(())
    }

    pub fn project_touch(&self, id: &str, account_id: &str) -> Result<(), String> {
        let connection = self.connection.lock().unwrap();
        connection
            .execute(
                "INSERT OR IGNORE INTO projects(id, account_id, updated) VALUES (?1, ?2, ?3)",
                params![id, account_id, now_timestamp()],
            )
            .map_err(|error| format!("project_touch {id}: {error}"))?;
        Ok(())
    }

    pub fn project_set_folder(
        &self,
        id: &str,
        folder: &str,
        account_id: &str,
    ) -> Result<(), String> {
        let connection = self.connection.lock().unwrap();
        connection
            .execute(
                "INSERT INTO projects(id, folder, account_id, updated) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(id) DO UPDATE SET folder = excluded.folder, updated = excluded.updated",
                params![id, folder, account_id, now_timestamp()],
            )
            .map_err(|error| format!("project_set_folder {id}: {error}"))?;
        Ok(())
    }

    pub fn project_delete(&self, id: &str) -> Result<bool, String> {
        let connection = self.connection.lock().unwrap();
        let deleted_count = connection
            .execute("DELETE FROM projects WHERE id = ?1", params![id])
            .map_err(|error| format!("project_delete {id}: {error}"))?;
        Ok(deleted_count > 0)
    }

    // -- accounts ------------------------------------------------------------

    fn account_record(
        &self,
        active_id: &str,
        id: &str,
        entry: &AccountEntry,
        project_count: usize,
    ) -> AccountRecord {
        AccountRecord {
            id: id.to_string(),
            name: entry.name.clone(),
            profile_dir: entry.profile_dir.clone(),
            active: active_id == id,
            project_count,
        }
    }

    /// Project counts per account, for the management page. Rows written
    /// before `account_id` existed count as the default account's.
    fn project_counts(&self, connection: &Connection) -> BTreeMap<String, usize> {
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        let Ok(mut statement) = connection
            .prepare("SELECT COALESCE(account_id, 'default'), COUNT(*) FROM projects GROUP BY 1")
        else {
            return counts;
        };
        let Ok(rows) = statement.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        }) else {
            return counts;
        };
        for row in rows.flatten() {
            counts.insert(row.0, row.1.max(0) as usize);
        }
        counts
    }

    pub fn account_all(&self) -> Vec<AccountRecord> {
        let active_id = self.account_active_id();
        let connection = self.connection.lock().unwrap();
        let counts = self.project_counts(&connection);
        let mut statement =
            match connection.prepare("SELECT id, name, profile_dir FROM accounts ORDER BY id") {
                Ok(statement) => statement,
                Err(error) => {
                    eprintln!("db: account_all: {error}");
                    return Vec::new();
                }
            };
        let rows = statement.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                AccountEntry {
                    name: row.get(1)?,
                    profile_dir: row.get(2)?,
                },
            ))
        });
        match rows {
            Ok(mapped) => mapped
                .filter_map(|result| result.ok())
                .map(|(id, entry)| {
                    let count = counts.get(&id).copied().unwrap_or(0);
                    self.account_record(&active_id, &id, &entry, count)
                })
                .collect(),
            Err(error) => {
                eprintln!("db: account_all: {error}");
                Vec::new()
            }
        }
    }

    pub fn account_get(&self, id: &str) -> Option<AccountRecord> {
        let active_id = self.account_active_id();
        let connection = self.connection.lock().unwrap();
        let count: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM projects WHERE COALESCE(account_id, 'default') = ?1",
                params![id],
                |row| row.get(0),
            )
            .unwrap_or(0);
        match connection.query_row(
            "SELECT name, profile_dir FROM accounts WHERE id = ?1",
            params![id],
            |row| {
                Ok(AccountEntry {
                    name: row.get(0)?,
                    profile_dir: row.get(1)?,
                })
            },
        ) {
            Ok(entry) => Some(self.account_record(&active_id, id, &entry, count.max(0) as usize)),
            Err(rusqlite::Error::QueryReturnedNoRows) => None,
            Err(error) => {
                eprintln!("db: account_get {id}: {error}");
                None
            }
        }
    }

    pub fn account_active_id(&self) -> String {
        self.meta_get("active_account")
            .unwrap_or_else(|| DEFAULT_ACCOUNT.to_string())
    }

    pub fn account_active(&self) -> AccountRecord {
        let id = self.account_active_id();
        self.account_get(&id).unwrap_or_else(|| AccountRecord {
            id: DEFAULT_ACCOUNT.to_string(),
            name: "Default".to_string(),
            profile_dir: DEFAULT_PROFILE_DIR.to_string(),
            active: true,
            project_count: 0,
        })
    }

    /// Mark an account active. The browser itself is restarted by the
    /// caller; this only flips the marker (persisted), so it must be called
    /// after a successful restart.
    pub fn account_set_active(&self, id: &str) -> Result<AccountRecord, String> {
        let record = self
            .account_get(id)
            .ok_or_else(|| format!("No account '{id}'."))?;
        self.meta_set("active_account", id)?;
        Ok(AccountRecord {
            active: true,
            ..record
        })
    }

    /// Register a new account. Its profile directory is `profiles/<id>`; the
    /// folder itself is created lazily by the browser launch (or by
    /// `cargo run -- login` with `PROFILE_DIR=profiles/<id>`).
    pub fn account_add(&self, id: &str, name: &str) -> Result<AccountRecord, String> {
        if !crate::accounts::valid_account_id(id) {
            return Err(
                "Invalid account id. Use 1-64 letters, digits, '.', '_' or '-'.".to_string(),
            );
        }
        let name = name.trim();
        if name.is_empty() || name.len() > 64 {
            return Err("Account name must be 1-64 characters.".to_string());
        }
        if self.account_get(id).is_some() {
            return Err(format!("Account '{id}' already exists."));
        }
        let entry = AccountEntry {
            name: name.to_string(),
            profile_dir: format!("profiles/{id}"),
        };
        {
            let connection = self.connection.lock().unwrap();
            connection
                .execute(
                    "INSERT INTO accounts(id, name, profile_dir) VALUES (?1, ?2, ?3)",
                    params![id, entry.name, entry.profile_dir],
                )
                .map_err(|error| format!("account_add {id}: {error}"))?;
        }
        Ok(self.account_record(&self.account_active_id(), id, &entry, 0))
    }

    /// Delete an account and everything that belongs to it — its projects,
    /// their chat messages and their request logs — in one transaction, so
    /// a failure leaves nothing half-deleted. Returns (projects, messages,
    /// logs) deleted. Rows written before `account_id` existed count as
    /// the default account's (COALESCE).
    pub fn account_delete_cascade(
        &self,
        account_id: &str,
    ) -> Result<(usize, usize, usize), String> {
        let mut connection = self.connection.lock().unwrap();
        let transaction = connection
            .transaction()
            .map_err(|error| format!("account_delete_cascade {account_id}: {error}"))?;
        let scope = "SELECT id FROM projects WHERE COALESCE(account_id, 'default') = ?1";
        let messages = transaction
            .execute(
                &format!("DELETE FROM chat_messages WHERE project_id IN ({scope})"),
                params![account_id],
            )
            .map_err(|error| format!("account_delete_cascade {account_id}: {error}"))?;
        let logs = transaction
            .execute(
                &format!("DELETE FROM logs WHERE project IN ({scope})"),
                params![account_id],
            )
            .map_err(|error| format!("account_delete_cascade {account_id}: {error}"))?;
        let projects = transaction
            .execute(
                "DELETE FROM projects WHERE COALESCE(account_id, 'default') = ?1",
                params![account_id],
            )
            .map_err(|error| format!("account_delete_cascade {account_id}: {error}"))?;
        transaction
            .execute("DELETE FROM accounts WHERE id = ?1", params![account_id])
            .map_err(|error| format!("account_delete_cascade {account_id}: {error}"))?;
        transaction
            .commit()
            .map_err(|error| format!("account_delete_cascade {account_id}: {error}"))?;
        Ok((projects, messages, logs))
    }

    // -- config --------------------------------------------------------------

    pub fn config_get(&self, key: &str) -> Option<String> {
        let connection = self.connection.lock().unwrap();
        match connection.query_row(
            "SELECT value FROM config WHERE key = ?1",
            params![key],
            |row| row.get::<_, String>(0),
        ) {
            Ok(value) => Some(value),
            Err(rusqlite::Error::QueryReturnedNoRows) => None,
            Err(error) => {
                eprintln!("db: config_get {key}: {error}");
                None
            }
        }
    }

    /// Write one runtime config value. Only used by tests today
    /// (there is no `PUT /api/config` endpoint); kept as the write side
    /// of `config_get` / `seed_config_if_empty`.
    #[allow(dead_code)]
    pub fn config_set(&self, key: &str, value: &str) -> Result<(), String> {
        let connection = self.connection.lock().unwrap();
        connection
            .execute(
                "INSERT INTO config(key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![key, value],
            )
            .map_err(|error| format!("config_set {key}: {error}"))?;
        Ok(())
    }

    /// Seed non-secret runtime config from the `.env`-derived values, but
    /// only for keys that are not already stored: `.env` is the initial
    /// source, the DB is the runtime source afterwards.
    pub fn seed_config_if_empty(&self, pairs: &[(&str, String)]) {
        let connection = self.connection.lock().unwrap();
        for (key, value) in pairs {
            let _ = connection.execute(
                "INSERT OR IGNORE INTO config(key, value) VALUES (?1, ?2)",
                params![key, value],
            );
        }
    }

    // -- selectors -----------------------------------------------------------

    pub fn selectors_all(&self) -> BTreeMap<String, String> {
        let connection = self.connection.lock().unwrap();
        let mut statement =
            match connection.prepare("SELECT name, value FROM selectors ORDER BY name") {
                Ok(statement) => statement,
                Err(error) => {
                    eprintln!("db: selectors_all: {error}");
                    return BTreeMap::new();
                }
            };
        let rows = statement.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        });
        match rows {
            Ok(mapped) => mapped.filter_map(|result| result.ok()).collect(),
            Err(error) => {
                eprintln!("db: selectors_all: {error}");
                BTreeMap::new()
            }
        }
    }

    pub fn selectors_set_all(&self, map: &BTreeMap<String, String>) -> Result<(), String> {
        let mut connection = self.connection.lock().unwrap();
        let transaction = connection
            .transaction()
            .map_err(|error| format!("selectors_set_all: {error}"))?;
        transaction
            .execute("DELETE FROM selectors", [])
            .map_err(|error| format!("selectors_set_all: {error}"))?;
        for (name, value) in map {
            transaction
                .execute(
                    "INSERT INTO selectors(name, value) VALUES (?1, ?2)",
                    params![name, value],
                )
                .map_err(|error| format!("selectors_set_all: {error}"))?;
        }
        transaction
            .commit()
            .map_err(|error| format!("selectors_set_all: {error}"))?;
        Ok(())
    }

    // -- logs ----------------------------------------------------------------

    /// Insert one log row and prune to the newest [`MAXIMUM_LOG_ENTRIES`].
    pub fn log_insert(&self, entry: &LogEntry) -> Result<(), String> {
        let connection = self.connection.lock().unwrap();
        connection.execute(
            "INSERT INTO logs(time, project, status, duration_milliseconds, prompt_chars, stream)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                entry.time,
                entry.project,
                entry.status,
                entry.duration_milliseconds,
                entry.prompt_chars,
                entry.stream as i64,
            ],
        )
        .map_err(|error| format!("log_insert: {error}"))?;
        connection
            .execute(
                "DELETE FROM logs WHERE id NOT IN
             (SELECT id FROM logs ORDER BY id DESC LIMIT ?1)",
                params![MAXIMUM_LOG_ENTRIES as i64],
            )
            .map_err(|error| format!("log prune: {error}"))?;
        Ok(())
    }

    /// Newest first, like the old in-memory ring buffer.
    pub fn log_recent(&self, limit: usize) -> Vec<LogEntry> {
        let connection = self.connection.lock().unwrap();
        let mut statement = match connection.prepare(
            "SELECT id, time, project, status, duration_milliseconds, prompt_chars, stream
             FROM logs ORDER BY id DESC LIMIT ?1",
        ) {
            Ok(statement) => statement,
            Err(error) => {
                eprintln!("db: log_recent: {error}");
                return Vec::new();
            }
        };
        let rows = statement.query_map(params![limit as i64], |row| {
            Ok(LogEntry {
                id: Some(row.get(0)?),
                time: row.get(1)?,
                project: row.get(2)?,
                status: row.get(3)?,
                duration_milliseconds: row.get(4)?,
                prompt_chars: row.get(5)?,
                stream: row.get::<_, i64>(6)? != 0,
            })
        });
        match rows {
            Ok(mapped) => mapped.filter_map(|result| result.ok()).collect(),
            Err(error) => {
                eprintln!("db: log_recent: {error}");
                Vec::new()
            }
        }
    }

    // -- chat history --------------------------------------------------------

    pub fn message_insert(
        &self,
        project_id: &str,
        thread_uuid: Option<&str>,
        role: &str,
        content: &str,
        media_json: Option<&str>,
        reply_to: Option<&str>,
    ) -> Result<i64, String> {
        let connection = self.connection.lock().unwrap();
        connection.execute(
            "INSERT INTO chat_messages(project_id, thread_uuid, role, content, media_json, reply_to, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![project_id, thread_uuid, role, content, media_json, reply_to, now_timestamp()],
        )
        .map_err(|error| format!("message_insert: {error}"))?;
        Ok(connection.last_insert_rowid())
    }

    /// Whether any chat history exists for a project (first-turn check
    /// for the identity instruction).
    pub fn has_history(&self, project_id: &str) -> bool {
        let connection = self.connection.lock().unwrap();
        connection
            .query_row(
                "SELECT 1 FROM chat_messages WHERE project_id = ?1 LIMIT 1",
                params![project_id],
                |_| Ok(()),
            )
            .is_ok()
    }

    /// The newest `limit` rows for a project, in chronological order (oldest
    /// first) so the UI can render them directly.
    pub fn messages_for(&self, project_id: &str, limit: usize) -> Vec<ChatMessage> {
        let connection = self.connection.lock().unwrap();
        let mut statement = match connection.prepare(
            "SELECT id, project_id, thread_uuid, role, content, media_json, reply_to, created_at
             FROM chat_messages WHERE project_id = ?1 ORDER BY id DESC LIMIT ?2",
        ) {
            Ok(statement) => statement,
            Err(error) => {
                eprintln!("db: messages_for: {error}");
                return Vec::new();
            }
        };
        let rows = statement.query_map(params![project_id, limit as i64], |row| {
            let media_json: Option<String> = row.get(5)?;
            let media: Vec<serde_json::Value> = media_json
                .as_deref()
                .and_then(|json| serde_json::from_str(json).ok())
                .unwrap_or_default();
            let reply_to: Option<ReplyRef> = row
                .get::<_, Option<String>>(6)?
                .as_deref()
                .and_then(|json| serde_json::from_str(json).ok());
            Ok(ChatMessage {
                id: row.get(0)?,
                project_id: row.get(1)?,
                thread_uuid: row.get(2)?,
                role: row.get(3)?,
                content: row.get(4)?,
                reply_to,
                media,
                created_at: row.get(7)?,
            })
        });
        let mut out: Vec<ChatMessage> = match rows {
            Ok(mapped) => mapped.filter_map(|result| result.ok()).collect(),
            Err(error) => {
                eprintln!("db: messages_for: {error}");
                Vec::new()
            }
        };
        out.reverse();
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn test_log(i: u64) -> LogEntry {
        LogEntry {
            id: None,
            time: "12:00:00".to_string(),
            project: format!("p{i}"),
            status: 200,
            duration_milliseconds: i,
            prompt_chars: 10,
            stream: false,
        }
    }

    #[test]
    fn thread_uuid_extraction() {
        assert_eq!(
            thread_uuid_of_url("https://muse.ai/thread/ea90662f-282a-4ae2-b5df-42c4521f8cc2"),
            Some("ea90662f-282a-4ae2-b5df-42c4521f8cc2".to_string())
        );
        assert_eq!(
            thread_uuid_of_url("https://muse.ai/thread/ea90662f-282a-4ae2-b5df-42c4521f8cc2/"),
            Some("ea90662f-282a-4ae2-b5df-42c4521f8cc2".to_string())
        );
        assert_eq!(thread_uuid_of_url("https://muse.ai/"), None);
        assert_eq!(thread_uuid_of_url("https://muse.ai/thread/xyz"), None);
    }

    #[test]
    fn json_import_is_idempotent_and_reopen_keeps_data() {
        let directory = tempdir().unwrap();
        fs::write(
            directory.path().join("projects.json"),
            r#"{"Halow": {"url": "https://muse.ai/thread/7f85582f-5325-494f-b54b-0fe0a7c3eb8f", "updated": "2026-12-02 14:25:58"}}"#,
        )
        .unwrap();
        fs::write(
            directory.path().join("accounts.json"),
            r#"{"active": "tes", "accounts": {
                "default": {"name": "Default", "profile_dir": "profile"},
                "tes": {"name": "Tes", "profile_dir": "profiles/tes"}}}"#,
        )
        .unwrap();
        fs::write(
            directory.path().join("selectors.json"),
            r#"{"reply": "[data-message-role='assistant']"}"#,
        )
        .unwrap();

        let db_path = directory.path().join("bridge.db");
        let database = Database::open(&db_path, directory.path()).unwrap();
        assert_eq!(database.project_all().len(), 1);
        assert_eq!(
            database.project_get("Halow").unwrap().url.as_deref(),
            Some("https://muse.ai/thread/7f85582f-5325-494f-b54b-0fe0a7c3eb8f")
        );
        assert_eq!(database.account_active_id(), "tes");
        assert_eq!(database.account_all().len(), 2);
        assert_eq!(
            database.selectors_all().get("reply").map(String::as_str),
            Some("[data-message-role='assistant']")
        );
        assert_eq!(database.meta_get("imported_json_v1").as_deref(), Some("1"));
        drop(database);

        // Reopen: the import must not duplicate anything.
        let database = Database::open(&db_path, directory.path()).unwrap();
        assert_eq!(database.project_all().len(), 1);
        assert_eq!(database.account_all().len(), 2);
        assert_eq!(database.account_active_id(), "tes");
    }

    #[test]
    fn fresh_db_seeds_default_account_and_selectors() {
        let directory = tempdir().unwrap();
        let database =
            Database::open(&directory.path().join("bridge.db"), directory.path()).unwrap();
        assert_eq!(database.account_active_id(), "default");
        assert_eq!(database.account_all().len(), 1);
        assert_eq!(
            database.account_get("default").unwrap().profile_dir,
            "profile"
        );
        assert_eq!(database.selectors_all().len(), default_selectors().len());
        assert_eq!(database.project_all().len(), 0);
    }

    #[test]
    fn broken_active_account_falls_back_to_default() {
        let directory = tempdir().unwrap();
        let db_path = directory.path().join("bridge.db");
        let database = Database::open(&db_path, directory.path()).unwrap();
        database.meta_set("active_account", "hilang").unwrap();
        drop(database);
        let database = Database::open(&db_path, directory.path()).unwrap();
        assert_eq!(database.account_active_id(), "default");
    }

    #[test]
    fn config_seed_only_fills_missing_keys() {
        let directory = tempdir().unwrap();
        let database =
            Database::open(&directory.path().join("bridge.db"), directory.path()).unwrap();
        database.seed_config_if_empty(&[
            ("chat_url", "https://muse.ai/".to_string()),
            ("model_name", "muse".to_string()),
        ]);
        assert_eq!(database.config_get("model_name").as_deref(), Some("muse"));
        // A later seed with a different value must not override the stored one.
        database.seed_config_if_empty(&[("model_name", "lain".to_string())]);
        assert_eq!(database.config_get("model_name").as_deref(), Some("muse"));
        database.config_set("model_name", "baru").unwrap();
        assert_eq!(database.config_get("model_name").as_deref(), Some("baru"));
    }

    #[test]
    fn logs_prune_to_1000_newest() {
        let directory = tempdir().unwrap();
        let database =
            Database::open(&directory.path().join("bridge.db"), directory.path()).unwrap();
        for index in 0..1005 {
            database.log_insert(&test_log(index)).unwrap();
        }
        let recent = database.log_recent(2000);
        assert_eq!(recent.len(), MAXIMUM_LOG_ENTRIES);
        // Newest first; the oldest surviving row is #5.
        assert_eq!(recent[0].duration_milliseconds, 1004);
        assert_eq!(recent[recent.len() - 1].duration_milliseconds, 5);
    }

    #[test]
    fn has_history_detects_first_turn() {
        let directory = tempdir().unwrap();
        let database =
            Database::open(&directory.path().join("bridge.db"), directory.path()).unwrap();
        assert!(!database.has_history("p1"));
        database
            .message_insert("p1", None, "user", "halo", None, None)
            .unwrap();
        assert!(database.has_history("p1"));
        assert!(!database.has_history("p2"));
    }

    #[test]
    fn chat_messages_round_trip_chronological_with_limit() {
        let directory = tempdir().unwrap();
        let database =
            Database::open(&directory.path().join("bridge.db"), directory.path()).unwrap();
        let uuid = "ea90662f-282a-4ae2-b5df-42c4521f8cc2";
        let (media_json, omitted) = media_to_json(&[MediaItem {
            media_type: "image".to_string(),
            data_url: "data:image/png;base64,AAA=".to_string(),
            file: None,
            alt: Some("kucing".to_string()),
        }]);
        assert_eq!(omitted, 0);
        database
            .message_insert("default", Some(uuid), "user", "halo", None, None)
            .unwrap();
        database
            .message_insert(
                "default",
                Some(uuid),
                "assistant",
                "Hai!",
                media_json.as_deref(),
                None,
            )
            .unwrap();
        database
            .message_insert(
                "default",
                Some(uuid),
                "user",
                "lagi",
                None,
                Some(r#"{"role":"assistant","text":"Hai!"}"#),
            )
            .unwrap();
        database
            .message_insert("lain", None, "user", "bukan ini", None, None)
            .unwrap();

        let all = database.messages_for("default", 100);
        assert_eq!(all.len(), 3);
        assert_eq!(all[0].role, "user");
        assert_eq!(all[0].content, "halo");
        assert_eq!(all[1].role, "assistant");
        assert_eq!(all[1].media[0]["type"], "image");
        assert_eq!(all[1].media[0]["data_url"], "data:image/png;base64,AAA=");
        assert_eq!(all[1].thread_uuid.as_deref(), Some(uuid));
        assert_eq!(all[2].content, "lagi");
        let quote = all[2].reply_to.as_ref().unwrap();
        assert_eq!(quote.role, "assistant");
        assert_eq!(quote.text, "Hai!");

        let limited = database.messages_for("default", 2);
        assert_eq!(limited.len(), 2);
        assert_eq!(limited[0].content, "Hai!");
        assert_eq!(limited[1].content, "lagi");
        assert!(database.messages_for("tidak-ada", 100).is_empty());
    }

    #[test]
    fn oversize_media_is_flagged_not_silently_dropped() {
        let big = format!(
            "data:image/png;base64,{}",
            "A".repeat(MAXIMUM_STORED_MEDIA_CHARS)
        );
        let (json, omitted) = media_to_json(&[MediaItem {
            media_type: "image".to_string(),
            data_url: big,
            file: None,
            alt: Some("besar".to_string()),
        }]);
        assert_eq!(omitted, 1);
        let parsed: Vec<serde_json::Value> =
            serde_json::from_str(json.as_deref().unwrap()).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0]["data_url"], "");
        assert!(
            parsed[0]["omitted_reason"]
                .as_str()
                .unwrap()
                .contains("media_too_large")
        );
        assert_eq!(parsed[0]["alt"], "besar");
    }
}
