use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::RwLock;

use crate::agent::{DEFAULT_FILE_OPERATIONS, validate_file_operations};

pub const DEFAULT_CHAT_URL: &str = "https://muse.ai/";
/// Config-table key for the global identity instruction.
pub const IDENTITY_CONFIG_KEY: &str = "identity_instruction";
/// Config-table key for the explicit browser executable path.
pub const BROWSER_PATH_CONFIG_KEY: &str = "browser_path";
/// Default identity instruction, sent once on a project's first turn.
/// An explicitly empty stored value disables the feature.
pub const DEFAULT_IDENTITY_INSTRUCTION: &str = "Kamu adalah Po, asisten pribadi Rahmat Sifa'i. Kalau ada yang tanya kamu siapa, jawab kamu Po. Jangan pernah menyebut dirimu Muse, Meta AI, atau muse.ai.";
pub const DEFAULT_PROJECT: &str = "default";
pub const DEFAULT_FOLDER: &str = "General";
/// Request body cap. Image uploads arrive as base64 data URLs, so this
/// must cover a few photos at once (see MAXIMUM_ATTACHMENT_BYTES).
pub const MAXIMUM_BODY_BYTES: usize = 32 * 1024 * 1024;
pub const MAXIMUM_SELECTOR_CHARS: usize = 500;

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
    /// Explicit browser executable (Chrome, Brave, or Edge). None means
    /// chromiumoxide auto-detection (the current behaviour).
    pub browser_path: Option<PathBuf>,
    pub headless: bool,
    pub reply_timeout: f64,
    pub settle_seconds: f64,
    pub model_name: String,
    pub selectors: Arc<RwLock<BTreeMap<String, String>>>,
    pub files_root: String,
    pub file_operations: BTreeSet<String>,
    pub maximum_tool_steps: usize,
}

fn env_trimmed(name: &str) -> Option<String> {
    env::var(name)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn boolean_environment(name: &str, default: bool) -> bool {
    match env_trimmed(name) {
        None => default,
        Some(value) => matches!(value.to_lowercase().as_str(), "1" | "true" | "yes" | "on"),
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
                .map_err(|error| format!("Cannot read {}: {error}", selectors_path.display()))?;
            let parsed: BTreeMap<String, String> = serde_json::from_str(&raw).map_err(|error| {
                format!("Invalid JSON in {}: {error}", selectors_path.display())
            })?;
            selectors.extend(parsed);
        }

        let files_root = env_trimmed("FILES_ROOT").unwrap_or_default();
        let mut file_operations = BTreeSet::new();
        if !files_root.is_empty() {
            file_operations = match env_trimmed("FILE_OPS") {
                Some(raw) => raw
                    .split(',')
                    .map(|operation| operation.trim().to_string())
                    .filter(|operation| !operation.is_empty())
                    .collect(),
                None => DEFAULT_FILE_OPERATIONS
                    .iter()
                    .map(|operation| (*operation).to_string())
                    .collect(),
            };
            validate_file_operations(&file_operations)
                .map_err(|error| format!("FILE_OPS: {error}"))?;
        }

        let profile_dir = match env_trimmed("PROFILE_DIR") {
            Some(p) => PathBuf::from(p),
            None => base_dir.join("profile"),
        };

        let port = match env_trimmed("PORT") {
            Some(port_text) => port_text
                .parse::<u16>()
                .map_err(|error| format!("Invalid PORT '{port_text}': {error}"))?,
            None => 8787,
        };

        let reply_timeout = match env_trimmed("REPLY_TIMEOUT") {
            Some(value) => value
                .parse::<f64>()
                .map_err(|error| format!("Invalid REPLY_TIMEOUT '{value}': {error}"))?,
            None => 180.0,
        };

        let settle_seconds = match env_trimmed("SETTLE_SECONDS") {
            Some(value) => value
                .parse::<f64>()
                .map_err(|error| format!("Invalid SETTLE_SECONDS '{value}': {error}"))?,
            None => 2.5,
        };

        let maximum_tool_steps = match env_trimmed("MAX_TOOL_STEPS") {
            Some(value) => value
                .parse::<usize>()
                .map_err(|error| format!("Invalid MAX_TOOL_STEPS '{value}': {error}"))?,
            None => 8,
        };

        Ok(Self {
            bridge_key,
            host: env_trimmed("HOST").unwrap_or_else(|| "127.0.0.1".to_string()),
            port,
            chat_url: env_trimmed("MUSE_CHAT_URL").unwrap_or_else(|| DEFAULT_CHAT_URL.to_string()),
            profile_dir,
            browser_path: env_trimmed("BROWSER_PATH").map(PathBuf::from),
            headless: boolean_environment("HEADLESS", true),
            reply_timeout,
            settle_seconds,
            model_name: env_trimmed("MODEL_NAME").unwrap_or_else(|| "muse".to_string()),
            selectors: Arc::new(RwLock::new(selectors)),
            files_root,
            file_operations,
            maximum_tool_steps,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_path_parses_from_environment() {
        unsafe {
            std::env::set_var("BRIDGE_API_KEY", "test-key-for-browser-path");
            std::env::remove_var("BROWSER_PATH");
        }
        let configuration = Config::from_env(&std::env::temp_dir()).unwrap();
        assert_eq!(configuration.browser_path, None);

        unsafe {
            std::env::set_var(
                "BROWSER_PATH",
                "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe",
            );
        }
        let configuration = Config::from_env(&std::env::temp_dir()).unwrap();
        assert_eq!(
            configuration.browser_path,
            Some(PathBuf::from(
                "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe"
            ))
        );

        unsafe {
            std::env::remove_var("BROWSER_PATH");
            std::env::remove_var("BRIDGE_API_KEY");
        }
    }
}
