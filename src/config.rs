use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::RwLock;

use crate::agent::{DEFAULT_FILE_OPS, validate_file_ops};

pub const DEFAULT_CHAT_URL: &str = "https://muse.ai/";
pub const DEFAULT_PROJECT: &str = "default";
pub const DEFAULT_FOLDER: &str = "General";
pub const MAX_BODY_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_SELECTOR_CHARS: usize = 500;

pub fn default_selectors() -> BTreeMap<String, String> {
    BTreeMap::from([
        (
            "input".to_string(),
            "textarea, [contenteditable='true']".to_string(),
        ),
        (
            "send".to_string(),
            "button[aria-label*='send' i], button[type='submit']".to_string(),
        ),
        (
            "reply".to_string(),
            "[data-message-role='assistant']".to_string(),
        ),
        (
            "busy".to_string(),
            "button[aria-label*='stop' i]".to_string(),
        ),
        (
            "new_chat".to_string(),
            "[data-testid='hatch-chat-compose'], button[aria-label='New side chat']".to_string(),
        ),
    ])
}

#[derive(Clone, Debug)]
pub struct Config {
    pub bridge_key: String,
    pub host: String,
    pub port: u16,
    pub chat_url: String,
    pub profile_dir: PathBuf,
    pub headless: bool,
    pub reply_timeout: f64,
    pub settle_seconds: f64,
    pub model_name: String,
    pub selectors: Arc<RwLock<BTreeMap<String, String>>>,
    pub selectors_path: PathBuf,
    pub projects_path: PathBuf,
    pub files_root: String,
    pub file_ops: BTreeSet<String>,
    pub max_tool_steps: usize,
}

fn env_trimmed(name: &str) -> Option<String> {
    env::var(name)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn bool_env(name: &str, default: bool) -> bool {
    match env_trimmed(name) {
        None => default,
        Some(v) => matches!(v.to_lowercase().as_str(), "1" | "true" | "yes" | "on"),
    }
}

pub fn load_dotenv(path: &Path) {
    if path.is_file() {
        let _ = dotenvy::from_path(path);
    }
}

impl Config {
    pub fn from_env(base_dir: &Path) -> Result<Self, String> {
        let bridge_key = env_trimmed("BRIDGE_API_KEY").ok_or_else(|| {
            "BRIDGE_API_KEY is not set. Choose any long random string and put it in .env."
                .to_string()
        })?;

        let mut selectors = default_selectors();
        let selectors_path = base_dir.join("selectors.json");
        if selectors_path.is_file() {
            let raw = fs::read_to_string(&selectors_path)
                .map_err(|e| format!("Cannot read {}: {e}", selectors_path.display()))?;
            let parsed: BTreeMap<String, String> = serde_json::from_str(&raw)
                .map_err(|e| format!("Invalid JSON in {}: {e}", selectors_path.display()))?;
            selectors.extend(parsed);
        }

        let files_root = env_trimmed("FILES_ROOT").unwrap_or_default();
        let mut file_ops = BTreeSet::new();
        if !files_root.is_empty() {
            file_ops = match env_trimmed("FILE_OPS") {
                Some(raw) => raw
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect(),
                None => DEFAULT_FILE_OPS.iter().map(|s| (*s).to_string()).collect(),
            };
            validate_file_ops(&file_ops).map_err(|e| format!("FILE_OPS: {e}"))?;
        }

        let profile_dir = match env_trimmed("PROFILE_DIR") {
            Some(p) => PathBuf::from(p),
            None => base_dir.join("profile"),
        };

        let port = match env_trimmed("PORT") {
            Some(p) => p
                .parse::<u16>()
                .map_err(|e| format!("Invalid PORT '{p}': {e}"))?,
            None => 8787,
        };

        let reply_timeout = match env_trimmed("REPLY_TIMEOUT") {
            Some(v) => v
                .parse::<f64>()
                .map_err(|e| format!("Invalid REPLY_TIMEOUT '{v}': {e}"))?,
            None => 180.0,
        };

        let settle_seconds = match env_trimmed("SETTLE_SECONDS") {
            Some(v) => v
                .parse::<f64>()
                .map_err(|e| format!("Invalid SETTLE_SECONDS '{v}': {e}"))?,
            None => 2.5,
        };

        let max_tool_steps = match env_trimmed("MAX_TOOL_STEPS") {
            Some(v) => v
                .parse::<usize>()
                .map_err(|e| format!("Invalid MAX_TOOL_STEPS '{v}': {e}"))?,
            None => 8,
        };

        Ok(Self {
            bridge_key,
            host: env_trimmed("HOST").unwrap_or_else(|| "127.0.0.1".to_string()),
            port,
            chat_url: env_trimmed("MUSE_CHAT_URL").unwrap_or_else(|| DEFAULT_CHAT_URL.to_string()),
            profile_dir,
            headless: bool_env("HEADLESS", true),
            reply_timeout,
            settle_seconds,
            model_name: env_trimmed("MODEL_NAME").unwrap_or_else(|| "muse".to_string()),
            selectors: Arc::new(RwLock::new(selectors)),
            selectors_path,
            projects_path: base_dir.join("projects.json"),
            files_root,
            file_ops,
            max_tool_steps,
        })
    }
}
