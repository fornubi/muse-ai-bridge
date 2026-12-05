mod accounts;
mod agent;
mod browser;
mod config;
mod db;
mod localfs;
mod media;
mod server;
mod store;

use std::io::{self, BufRead};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use clap::{Parser, Subcommand};
use tokio::net::TcpListener;
use tokio::sync::RwLock;

use crate::accounts::AccountStore;
use crate::agent::Policy;
use crate::browser::{MuseBrowser, Worker};
use crate::config::{Config, load_dotenv};
use crate::db::Database;
use crate::localfs::LocalFilesystem;
use crate::server::{ApplicationState, build_router};
use crate::store::ProjectStore;

#[derive(Parser)]
#[command(
    name = "muse-bridge",
    about = "Local OpenAI-compatible bridge for muse.ai side chats."
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,

    #[arg(long, default_value = ".env", global = true)]
    env_file: PathBuf,
}

#[derive(Subcommand)]
enum Commands {
    /// Open a visible browser so you can log in to muse.ai once
    Login,
    /// Save the chat page to probe.html and report which selectors match
    Probe,
    /// Start the local API and dashboard (default)
    Serve,
}

fn base_dir() -> PathBuf {
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

/// Open `bridge.db` (one-time JSON import happens inside), seed the
/// non-secret runtime config from the `.env`-derived values when the table
/// is empty, then apply the stored values back onto `configuration`: `.env` is the
/// initial source, the DB is the runtime source afterwards, so a later
/// `.env` edit to one of these keys does not override the stored value
/// (delete that row in `bridge.db` to re-seed it). Selectors also come
/// from the DB from here on.
fn open_db_and_apply_config(
    configuration: &mut Config,
    base: &std::path::Path,
) -> Result<Arc<Database>, String> {
    let database = Database::open(&base.join("bridge.db"), base)?;
    database.seed_config_if_empty(&[
        ("chat_url", configuration.chat_url.clone()),
        ("model_name", configuration.model_name.clone()),
        ("reply_timeout", configuration.reply_timeout.to_string()),
        ("settle_seconds", configuration.settle_seconds.to_string()),
        (
            "headless",
            if configuration.headless {
                "1".to_string()
            } else {
                "0".to_string()
            },
        ),
        (
            "browser_path",
            configuration
                .browser_path
                .as_ref()
                .map(|browser_path| browser_path.display().to_string())
                .unwrap_or_default(),
        ),
    ]);
    if let Some(value) = database.config_get("chat_url") {
        configuration.chat_url = value;
    }
    if let Some(value) = database.config_get("model_name") {
        configuration.model_name = value;
    }
    if let Some(value) = database
        .config_get("reply_timeout")
        .and_then(|value| value.parse::<f64>().ok())
    {
        configuration.reply_timeout = value;
    }
    if let Some(value) = database
        .config_get("settle_seconds")
        .and_then(|value| value.parse::<f64>().ok())
    {
        configuration.settle_seconds = value;
    }
    if let Some(value) = database.config_get("headless") {
        configuration.headless =
            matches!(value.to_lowercase().as_str(), "1" | "true" | "yes" | "on");
    }
    if let Some(value) = database.config_get("browser_path") {
        if value.is_empty() {
            configuration.browser_path = None;
        } else {
            configuration.browser_path = Some(PathBuf::from(value));
        }
    }
    configuration.selectors = Arc::new(RwLock::new(database.selectors_all()));
    Ok(database)
}

async fn command_login(mut configuration: Config, base: PathBuf) -> ExitCode {
    let database = match open_db_and_apply_config(&mut configuration, &base) {
        Ok(d) => d,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::FAILURE;
        }
    };
    let store = Arc::new(ProjectStore::new(database));
    let mut browser = MuseBrowser::new(configuration.clone(), store, base);
    if let Err(error) = browser.open(Some(false)).await {
        eprintln!("Failed to open browser: {error}");
        return ExitCode::FAILURE;
    }
    println!("A browser window is open. Log in to muse.ai there.");
    println!(
        "When you are logged in and can see the chat, press Enter here to save the session... "
    );
    let _ = tokio::task::spawn_blocking(|| {
        let mut line = String::new();
        let _ = io::stdin().lock().read_line(&mut line);
    })
    .await;
    browser.close().await;
    println!("Session saved in {}", configuration.profile_dir.display());
    ExitCode::SUCCESS
}

async fn command_probe(mut configuration: Config, base: PathBuf) -> ExitCode {
    let database = match open_db_and_apply_config(&mut configuration, &base) {
        Ok(d) => d,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::FAILURE;
        }
    };
    let store = Arc::new(ProjectStore::new(database));
    let mut browser = MuseBrowser::new(configuration.clone(), store, base);
    if let Err(error) = browser.open(None).await {
        eprintln!("Failed to open browser: {error}");
        return ExitCode::FAILURE;
    }
    tokio::time::sleep(Duration::from_secs(3)).await;
    let selectors = configuration.selectors.read().await.clone();
    let code = match browser.inspect().await {
        Ok(report) => {
            println!("Saved page HTML to {}", report.html_path);
            for (name, count) in report.counts {
                let selector = selectors.get(&name).map(String::as_str).unwrap_or("");
                println!("  {name:<9} matches={count:<3} selector={selector}");
            }
            println!(
                "If a count is 0 for 'input' or 'reply', edit selectors.json using probe.html."
            );
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("Probe failed: {error}");
            ExitCode::FAILURE
        }
    };
    browser.close().await;
    code
}

async fn command_serve(mut configuration: Config, base: PathBuf) -> ExitCode {
    let database = match open_db_and_apply_config(&mut configuration, &base) {
        Ok(d) => d,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::FAILURE;
        }
    };
    let store = Arc::new(ProjectStore::new(Arc::clone(&database)));
    let accounts = Arc::new(AccountStore::new(Arc::clone(&database), &base));
    // The active account owns the browser profile: `serve` always starts
    // on its folder. PROFILE_DIR only steers `login` / `probe`.
    let active = accounts.active();
    configuration.profile_dir = accounts.resolve_profile_dir(&active.profile_dir);
    println!(
        "Active account: {} ({})",
        active.id,
        configuration.profile_dir.display()
    );

    let ui_dir = base.join("ui").join(".output").join("public");
    let worker = Arc::new(
        Worker::start(
            configuration.clone(),
            Arc::clone(&store),
            base.clone(),
            active.id.clone(),
        )
        .await,
    );
    if let Some(error) = worker.start_error().await {
        eprintln!("Browser failed to start: {error}");
        eprintln!("Run 'muse-bridge login' first, and check your Chromium installation.");
        return ExitCode::FAILURE;
    }

    let agent = if !configuration.file_operations.is_empty() {
        let filesystem = match LocalFilesystem::new(&configuration.files_root) {
            Ok(f) => f,
            Err(error) => {
                eprintln!("{error}. Check FILES_ROOT in .env.");
                return ExitCode::FAILURE;
            }
        };
        let policy = match Policy::new(configuration.file_operations.clone()) {
            Ok(p) => p,
            Err(error) => {
                eprintln!("{error}");
                return ExitCode::FAILURE;
            }
        };
        let operations_list: Vec<String> = configuration.file_operations.iter().cloned().collect();
        println!(
            "File tools: {} ({})",
            configuration.files_root,
            operations_list.join(", ")
        );
        Some((filesystem, policy))
    } else {
        None
    };

    let addr = format!("{}:{}", configuration.host, configuration.port);
    let listener = match TcpListener::bind(&addr).await {
        Ok(l) => l,
        Err(error) => {
            eprintln!("Failed to bind {addr}: {error}");
            return ExitCode::FAILURE;
        }
    };

    println!(
        "Muse bridge on http://{}/ai  model={}",
        addr, configuration.model_name
    );
    println!("Dashboard: http://{}/", addr);

    let state = ApplicationState::new(
        configuration,
        Arc::clone(&worker) as Arc<dyn crate::browser::BrowserClient>,
        store,
        accounts,
        database,
        agent,
        ui_dir,
        base,
    );
    let application = build_router(state);

    let response = axum::serve(listener, application)
        .with_graceful_shutdown(shutdown_signal())
        .await;
    worker.shutdown().await;
    if let Err(error) = response {
        eprintln!("Server error: {error}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    let base = base_dir();
    let env_path = if cli.env_file.is_absolute() {
        cli.env_file
    } else {
        base.join(&cli.env_file)
    };
    load_dotenv(&env_path);

    let configuration = match Config::from_env(&base) {
        Ok(c) => c,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::FAILURE;
        }
    };

    match cli.command.unwrap_or(Commands::Serve) {
        Commands::Login => command_login(configuration, base).await,
        Commands::Probe => command_probe(configuration, base).await,
        Commands::Serve => command_serve(configuration, base).await,
    }
}
