mod agent;
mod browser;
mod config;
mod localfs;
mod server;
mod store;

use std::io::{self, BufRead};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use clap::{Parser, Subcommand};
use tokio::net::TcpListener;

use crate::agent::Policy;
use crate::browser::{MuseBrowser, Worker};
use crate::config::{Config, load_dotenv};
use crate::localfs::LocalFS;
use crate::server::{AppState, router};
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

async fn cmd_login(cfg: Config, base: PathBuf) -> ExitCode {
    let store = match ProjectStore::load(&cfg.projects_path) {
        Ok(s) => Arc::new(s),
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };
    let mut browser = MuseBrowser::new(cfg.clone(), store, base);
    if let Err(e) = browser.open(Some(false)).await {
        eprintln!("Failed to open browser: {e}");
        return ExitCode::FAILURE;
    }
    println!("A browser window is open. Log in to muse.ai there.");
    println!("When you are logged in and can see the chat, press Enter here to save the session... ");
    let _ = tokio::task::spawn_blocking(|| {
        let mut line = String::new();
        let _ = io::stdin().lock().read_line(&mut line);
    })
    .await;
    browser.close().await;
    println!("Session saved in {}", cfg.profile_dir.display());
    ExitCode::SUCCESS
}

async fn cmd_probe(cfg: Config, base: PathBuf) -> ExitCode {
    let store = match ProjectStore::load(&cfg.projects_path) {
        Ok(s) => Arc::new(s),
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };
    let mut browser = MuseBrowser::new(cfg.clone(), store, base);
    if let Err(e) = browser.open(None).await {
        eprintln!("Failed to open browser: {e}");
        return ExitCode::FAILURE;
    }
    tokio::time::sleep(Duration::from_secs(3)).await;
    let selectors = cfg.selectors.read().await.clone();
    let code = match browser.inspect().await {
        Ok(report) => {
            println!("Saved page HTML to {}", report.html_path);
            for (name, count) in report.counts {
                let sel = selectors.get(&name).map(String::as_str).unwrap_or("");
                println!("  {name:<9} matches={count:<3} selector={sel}");
            }
            println!("If a count is 0 for 'input' or 'reply', edit selectors.json using probe.html.");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("Probe failed: {e}");
            ExitCode::FAILURE
        }
    };
    browser.close().await;
    code
}

async fn cmd_serve(cfg: Config, base: PathBuf) -> ExitCode {
    let store = match ProjectStore::load(&cfg.projects_path) {
        Ok(s) => Arc::new(s),
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };

    let worker = Arc::new(Worker::start(cfg.clone(), Arc::clone(&store), base).await);
    if let Some(err) = worker.start_error().await {
        eprintln!("Browser failed to start: {err}");
        eprintln!("Run 'muse-bridge login' first, and check your Chromium installation.");
        return ExitCode::FAILURE;
    }

    let agent = if !cfg.file_ops.is_empty() {
        let fs = match LocalFS::new(&cfg.files_root) {
            Ok(f) => f,
            Err(e) => {
                eprintln!("{e}. Check FILES_ROOT in .env.");
                return ExitCode::FAILURE;
            }
        };
        let policy = match Policy::new(cfg.file_ops.clone()) {
            Ok(p) => p,
            Err(e) => {
                eprintln!("{e}");
                return ExitCode::FAILURE;
            }
        };
        let ops_list: Vec<String> = cfg.file_ops.iter().cloned().collect();
        println!("File tools: {} ({})", cfg.files_root, ops_list.join(", "));
        Some((fs, policy))
    } else {
        None
    };

    let addr = format!("{}:{}", cfg.host, cfg.port);
    let listener = match TcpListener::bind(&addr).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("Failed to bind {addr}: {e}");
            return ExitCode::FAILURE;
        }
    };

    println!(
        "Muse bridge on http://{}/v1  model={}",
        addr, cfg.model_name
    );
    println!("Dashboard: http://{}/ui", addr);

    let state = AppState::new(cfg, Arc::clone(&worker) as Arc<dyn crate::browser::BrowserClient>, store, agent);
    let app = router(state);

    let res = axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await;
    worker.shutdown().await;
    if let Err(e) = res {
        eprintln!("Server error: {e}");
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

    let cfg = match Config::from_env(&base) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };

    match cli.command.unwrap_or(Commands::Serve) {
        Commands::Login => cmd_login(cfg, base).await,
        Commands::Probe => cmd_probe(cfg, base).await,
        Commands::Serve => cmd_serve(cfg, base).await,
    }
}
