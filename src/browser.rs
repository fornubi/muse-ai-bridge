use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use chromiumoxide::browser::{Browser, BrowserConfig};
use chromiumoxide::Page;
use futures::StreamExt;
use serde::Serialize;
use thiserror::Error;
use tokio::sync::{RwLock, mpsc, oneshot};

use crate::config::{Config, DEFAULT_PROJECT};
use crate::store::ProjectStore;

#[derive(Debug, Error)]
pub enum BrowserError {
    #[error("{0}")]
    Timeout(String),
    #[error("{0}")]
    Unavailable(String),
    #[error("{0}")]
    Upstream(String),
}

#[derive(Debug, Clone, Serialize)]
pub struct ProbeReport {
    pub counts: BTreeMap<String, usize>,
    pub html_path: String,
}

#[derive(Debug, Clone, Default)]
pub struct BrowserSnapshot {
    pub ready: bool,
    pub start_error: Option<String>,
    pub current_project: Option<String>,
    pub isolation_warning: Option<String>,
}

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub trait BrowserClient: Send + Sync {
    fn ask(&self, prompt: String, project: String) -> BoxFuture<'_, Result<String, BrowserError>>;
    fn inspect(&self) -> BoxFuture<'_, Result<ProbeReport, BrowserError>>;
    fn snapshot(&self) -> BoxFuture<'_, BrowserSnapshot>;
    fn queue_depth(&self) -> usize;
}

const REPLY_TEXT_JS: &str = r#"
(selector) => {
  const els = Array.from(document.querySelectorAll(selector));
  return els.map(root => {
    const BLOCK = new Set(['P','DIV','LI','BR','PRE','H1','H2','H3','H4','H5','H6','TR','UL','OL','BLOCKQUOTE']);
    let out = '';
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
  });
}
"#;

const FILL_INPUT_JS: &str = r#"
(selector, text) => {
  const els = Array.from(document.querySelectorAll(selector));
  if (!els.length) return false;
  const el = els[els.length - 1];
  el.focus();
  if (el.tagName === 'TEXTAREA' || el.tagName === 'INPUT') {
    const proto = el.tagName === 'TEXTAREA'
      ? window.HTMLTextAreaElement.prototype
      : window.HTMLInputElement.prototype;
    const setter = Object.getOwnPropertyDescriptor(proto, 'value')?.set;
    if (setter) {
      setter.call(el, text);
    } else {
      el.value = text;
    }
    el.dispatchEvent(new Event('input', { bubbles: true }));
    el.dispatchEvent(new Event('change', { bubbles: true }));
    return true;
  }
  // contenteditable
  const sel = window.getSelection();
  const range = document.createRange();
  range.selectNodeContents(el);
  sel.removeAllRanges();
  sel.addRange(range);
  document.execCommand('insertText', false, text);
  el.dispatchEvent(new Event('input', { bubbles: true }));
  return true;
}
"#;

const CLICK_NEW_CHAT_FALLBACK_JS: &str = r#"
() => {
  const roots = Array.from(document.querySelectorAll("[role='dialog'], [role='menu'], [data-radix-popper-content-wrapper], [data-slot='popover-content']"));
  const scope = roots.length ? roots : [document];
  for (const root of scope) {
    const candidates = Array.from(root.querySelectorAll("button, a, [role='menuitem'], [role='button']"));
    for (const el of candidates) {
      const label = (el.getAttribute('aria-label') || '').toLowerCase();
      const tid = (el.getAttribute('data-testid') || '').toLowerCase();
      const txt = (el.textContent || '').trim().toLowerCase();
      if (
        tid.includes('compose') || tid.includes('new-chat') || tid.includes('new_chat') ||
        label.includes('new side chat') || label.includes('new chat') || label.includes('new thread') ||
        txt === 'new chat' || txt === 'new side chat' || txt === 'new thread'
      ) {
        el.click();
        return true;
      }
    }
  }
  return false;
}
"#;

pub struct MuseBrowser {
    cfg: Config,
    store: Arc<ProjectStore>,
    base_dir: PathBuf,
    browser: Option<Browser>,
    page: Option<Page>,
    handler_task: Option<tokio::task::JoinHandle<()>>,
    pub current: Option<String>,
    pub isolation_warning: Option<String>,
}

impl MuseBrowser {
    pub fn new(cfg: Config, store: Arc<ProjectStore>, base_dir: PathBuf) -> Self {
        Self {
            cfg,
            store,
            base_dir,
            browser: None,
            page: None,
            handler_task: None,
            current: None,
            isolation_warning: None,
        }
    }

    pub async fn open(&mut self, headless_override: Option<bool>) -> Result<(), String> {
        let headless = headless_override.unwrap_or(self.cfg.headless);
        fs::create_dir_all(&self.cfg.profile_dir)
            .map_err(|e| format!("Cannot create profile dir: {e}"))?;

        let mut builder = BrowserConfig::builder()
            .user_data_dir(&self.cfg.profile_dir)
            .window_size(1280, 900);

        if !headless {
            builder = builder.with_head();
        }

        let config = builder
            .build()
            .map_err(|e| format!("BrowserConfig error: {e}"))?;

        eprintln!(
            "Launching Chromium (headless={headless}, profile={})...",
            self.cfg.profile_dir.display()
        );
        let (browser, mut handler) =
            tokio::time::timeout(Duration::from_secs(20), Browser::launch(config))
                .await
                .map_err(|_| {
                    "Timed out launching Chromium (20s). Another Chrome/muse-bridge process may still be locking profile/; close it and try again.".to_string()
                })?
                .map_err(|e| format!("Failed to launch Chromium: {e}"))?;

        let handle = tokio::spawn(async move {
            while let Some(event) = handler.next().await {
                if event.is_err() {
                    break;
                }
            }
        });

        let pages = browser.pages().await.unwrap_or_default();
        let page = if let Some(p) = pages.into_iter().next() {
            p
        } else {
            browser
                .new_page("about:blank")
                .await
                .map_err(|e| format!("Failed to open page: {e}"))?
        };

        eprintln!("Loading {}...", self.cfg.chat_url);
        match tokio::time::timeout(Duration::from_secs(20), page.goto(&self.cfg.chat_url)).await {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => {
                return Err(format!("Failed to navigate to {}: {e}", self.cfg.chat_url));
            }
            Err(_) => {
                eprintln!("Warning: page load timed out after 20s, continuing anyway...");
            }
        }

        self.browser = Some(browser);
        self.page = Some(page);
        self.handler_task = Some(handle);
        Ok(())
    }

    pub async fn close(&mut self) {
        self.page = None;
        if let Some(mut browser) = self.browser.take() {
            let _ = browser.close().await;
        }
        if let Some(task) = self.handler_task.take() {
            task.abort();
        }
    }

    fn page(&self) -> Result<&Page, BrowserError> {
        self.page
            .as_ref()
            .ok_or_else(|| BrowserError::Unavailable("Browser is not open".to_string()))
    }

    async fn selectors(&self) -> BTreeMap<String, String> {
        self.cfg.selectors.read().await.clone()
    }

    async fn page_url(&self) -> Result<String, BrowserError> {
        let url = self
            .page()?
            .url()
            .await
            .map_err(|e| BrowserError::Upstream(format!("Failed to get URL: {e}")))?;
        Ok(url.unwrap_or_default())
    }

    async fn count_selector(&self, selector: &str) -> Result<usize, BrowserError> {
        let sel_json = serde_json::to_string(selector).unwrap();
        let js = format!("document.querySelectorAll({sel_json}).length");
        let val = self
            .page()?
            .evaluate(js)
            .await
            .map_err(|e| BrowserError::Upstream(format!("evaluate error: {e}")))?;
        Ok(val.into_value::<usize>().unwrap_or(0))
    }

    async fn wait_for_input(&self, selector: &str) -> Result<(), BrowserError> {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if self.count_selector(selector).await? > 0 {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(BrowserError::Timeout(
                    "Timed out waiting for chat input box".to_string(),
                ));
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    }

    async fn reply_texts(&self, reply_selector: &str) -> Result<Vec<String>, BrowserError> {
        let sel_json = serde_json::to_string(reply_selector).unwrap();
        let js = format!("({REPLY_TEXT_JS})({sel_json})");
        let res = self
            .page()?
            .evaluate(js)
            .await
            .map_err(|e| BrowserError::Upstream(format!("reply_texts error: {e}")))?;
        Ok(res.into_value::<Vec<String>>().unwrap_or_default())
    }

    fn is_echo(text: &str, prompt: &str) -> bool {
        if text.contains("[Project tools]")
            || text.contains("[End of project tools]")
            || text.contains("[Tool results]")
        {
            return true;
        }
        let head: String = prompt.trim().chars().take(60).collect();
        !head.is_empty() && text.starts_with(&head)
    }

    async fn fresh_reply(
        &self,
        reply_selector: &str,
        prompt: &str,
        before: &HashSet<String>,
    ) -> Result<String, BrowserError> {
        let texts = self.reply_texts(reply_selector).await?;
        let fresh = texts
            .into_iter()
            .filter(|t| !t.is_empty() && !before.contains(t) && !Self::is_echo(t, prompt))
            .last();
        Ok(fresh.unwrap_or_default())
    }

    async fn wait_for_url_change(&self, before: &str, reply_selector: &str, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            let moved = self
                .page_url()
                .await
                .map(|u| u.trim_end_matches('/') != before)
                .unwrap_or(false);
            let replies = self.count_selector(reply_selector).await.unwrap_or(1);
            if moved && replies == 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    }

    async fn open_chat_for(
        &mut self,
        project: &str,
        sel: &BTreeMap<String, String>,
    ) -> Result<(), BrowserError> {
        let entry = self.store.get(project);
        let input_sel = sel.get("input").map(String::as_str).unwrap_or("");
        let reply_sel = sel.get("reply").map(String::as_str).unwrap_or("");
        let new_chat_sel = sel.get("new_chat").map(String::as_str).unwrap_or("");

        if let Some(url) = entry.as_ref().and_then(|e| e.url.as_ref()) {
            let current_url = self.page_url().await?;
            if self.current.as_deref() != Some(project)
                || current_url.trim_end_matches('/') != url.trim_end_matches('/')
            {
                self.page()?
                    .goto(url)
                    .await
                    .map_err(|e| BrowserError::Upstream(format!("goto {url} failed: {e}")))?;
            }
        } else if self.current.as_deref() != Some(project) {
            let before = self.page_url().await?;
            let before_trimmed = before.trim_end_matches('/').to_string();

            // Wait up to 5s for new_chat button to appear; if not, try opening the chat switcher popover.
            let btn_deadline = Instant::now() + Duration::from_secs(5);
            let mut found_btn = false;
            while Instant::now() < btn_deadline {
                if self.count_selector(new_chat_sel).await.unwrap_or(0) > 0 {
                    found_btn = true;
                    break;
                }
                tokio::time::sleep(Duration::from_millis(300)).await;
            }

            if !found_btn && self.count_selector("[data-testid='hatch-chat-switcher-trigger']").await.unwrap_or(0) > 0 {
                if let Ok(switcher) = self.page()?.find_element("[data-testid='hatch-chat-switcher-trigger']").await {
                    let _ = switcher.click().await;
                    let pop_deadline = Instant::now() + Duration::from_secs(2);
                    while Instant::now() < pop_deadline {
                        if self.count_selector(new_chat_sel).await.unwrap_or(0) > 0 {
                            found_btn = true;
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(200)).await;
                    }
                }
            }

            if found_btn {
                if let Ok(el) = self.page()?.find_element(new_chat_sel).await {
                    let _ = el.click().await;
                }
                self.wait_for_url_change(&before_trimmed, reply_sel, Duration::from_secs(10))
                    .await;
            } else {
                let clicked_fallback = self
                    .page()?
                    .evaluate(format!("({CLICK_NEW_CHAT_FALLBACK_JS})()"))
                    .await
                    .ok()
                    .and_then(|v| v.into_value::<bool>().ok())
                    .unwrap_or(false);
                if clicked_fallback {
                    self.wait_for_url_change(&before_trimmed, reply_sel, Duration::from_secs(10))
                        .await;
                } else if project != DEFAULT_PROJECT {
                    self.page()?.goto(&self.cfg.chat_url).await.map_err(|e| {
                        BrowserError::Upstream(format!("goto {} failed: {e}", self.cfg.chat_url))
                    })?;
                    self.wait_for_url_change(&before_trimmed, reply_sel, Duration::from_secs(10))
                        .await;
                }
            }

            let owned: HashSet<String> = self
                .store
                .all()
                .into_iter()
                .filter(|p| p.id != project)
                .filter_map(|p| p.entry.url.map(|u| u.trim_end_matches('/').to_string()))
                .collect();
            let now = self.page_url().await?;
            let now_trimmed = now.trim_end_matches('/');
            let reply_count = self.count_selector(reply_sel).await.unwrap_or(0);
            let blocked = owned.contains(now_trimmed) || (project != DEFAULT_PROJECT && reply_count > 0);
            if blocked {
                return Err(BrowserError::Upstream(format!(
                    "could not open a new side chat for project '{project}': muse.ai is still on \
an existing conversation ({now_trimmed}). Check the new_chat selector on the Config page and run Probe."
                )));
            }
        }

        self.wait_for_input(input_sel).await?;
        self.current = Some(project.to_string());
        Ok(())
    }

    async fn remember_chat(&mut self, project: &str) {
        if self
            .store
            .get(project)
            .and_then(|e| e.url)
            .is_some()
        {
            return;
        }
        let Ok(raw_url) = self.page_url().await else {
            return;
        };
        let url = raw_url.trim_end_matches('/').to_string();
        let base = self.cfg.chat_url.trim_end_matches('/');
        let taken = self.store.all().into_iter().any(|p| {
            p.id != project
                && p.entry
                    .url
                    .as_deref()
                    .map(|u| u.trim_end_matches('/') == url)
                    .unwrap_or(false)
        });
        if url == base || taken {
            self.isolation_warning = Some(format!(
                "Project '{project}' is still sharing a chat: muse.ai did not give it its own URL. \
Check the new_chat selector on the Config page, then probe."
            ));
            return;
        }
        self.store.set_url(project, &url);
        self.isolation_warning = None;
    }

    pub async fn ask(&mut self, prompt: &str, project: &str) -> Result<String, BrowserError> {
        let sel = self.selectors().await;
        self.open_chat_for(project, &sel).await?;

        let input_sel = sel.get("input").map(String::as_str).unwrap_or("");
        let send_sel = sel.get("send").map(String::as_str).unwrap_or("");
        let reply_sel = sel.get("reply").map(String::as_str).unwrap_or("");
        let busy_sel = sel.get("busy").map(String::as_str).unwrap_or("");

        let before: HashSet<String> = self.reply_texts(reply_sel).await?.into_iter().collect();

        // Fill input via JS (fast, preserves newlines)
        let sel_json = serde_json::to_string(input_sel).unwrap();
        let text_json = serde_json::to_string(prompt).unwrap();
        let fill_js = format!("({FILL_INPUT_JS})({sel_json}, {text_json})");
        let filled = self
            .page()?
            .evaluate(fill_js)
            .await
            .map_err(|e| BrowserError::Upstream(format!("fill input failed: {e}")))?
            .into_value::<bool>()
            .unwrap_or(false);
        if !filled {
            return Err(BrowserError::Upstream(
                "Could not find input box to type prompt".to_string(),
            ));
        }

        // Click send button if found, otherwise press Enter on the last input element
        let send_els = self
            .page()?
            .find_elements(send_sel)
            .await
            .unwrap_or_default();
        if let Some(last_send) = send_els.into_iter().last() {
            last_send
                .click()
                .await
                .map_err(|e| BrowserError::Upstream(format!("send click failed: {e}")))?;
        } else {
            let input_els = self
                .page()?
                .find_elements(input_sel)
                .await
                .map_err(|e| BrowserError::Upstream(format!("find input failed: {e}")))?;
            if let Some(last_input) = input_els.into_iter().last() {
                last_input
                    .press_key("Enter")
                    .await
                    .map_err(|e| BrowserError::Upstream(format!("Enter key failed: {e}")))?;
            }
        }

        let deadline = Instant::now() + Duration::from_secs_f64(self.cfg.reply_timeout);
        while self.fresh_reply(reply_sel, prompt, &before).await?.is_empty() {
            if Instant::now() >= deadline {
                let url = self.page_url().await.unwrap_or_default();
                let count = self.count_selector(reply_sel).await.unwrap_or(0);
                return Err(BrowserError::Timeout(format!(
                    "muse.ai did not start a reply in time (page {url}, {count} assistant messages on screen)"
                )));
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }

        let settle = Duration::from_secs_f64(self.cfg.settle_seconds);
        let mut last = String::new();
        let mut stable_since = Instant::now();
        loop {
            tokio::time::sleep(Duration::from_millis(500)).await;
            let current = self.fresh_reply(reply_sel, prompt, &before).await?;
            let busy = self.count_selector(busy_sel).await.unwrap_or(0) > 0;
            let now = Instant::now();
            if current != last {
                last = current;
                stable_since = now;
            } else if !current.is_empty() && !busy && now.duration_since(stable_since) >= settle {
                break;
            }
            if now >= deadline {
                if last.is_empty() {
                    return Err(BrowserError::Timeout(
                        "muse.ai reply stayed empty".to_string(),
                    ));
                }
                break;
            }
        }

        self.remember_chat(project).await;
        Ok(last)
    }

    pub async fn inspect(&self) -> Result<ProbeReport, BrowserError> {
        let html_path = self.base_dir.join("probe.html");
        let content = self
            .page()?
            .content()
            .await
            .map_err(|e| BrowserError::Upstream(format!("Failed to read page HTML: {e}")))?;
        fs::write(&html_path, content)
            .map_err(|e| BrowserError::Upstream(format!("Failed to write probe.html: {e}")))?;

        let sel = self.selectors().await;
        let mut counts = BTreeMap::new();
        for (name, selector) in &sel {
            let count = self.count_selector(selector).await.unwrap_or(0);
            counts.insert(name.clone(), count);
        }

        if counts.get("new_chat").copied().unwrap_or(0) == 0
            && self
                .count_selector("[data-testid='hatch-chat-switcher-trigger']")
                .await
                .unwrap_or(0)
                > 0
        {
            if let Ok(switcher) = self
                .page()?
                .find_element("[data-testid='hatch-chat-switcher-trigger']")
                .await
            {
                let _ = switcher.click().await;
                tokio::time::sleep(Duration::from_millis(700)).await;
                if let Some(new_chat_sel) = sel.get("new_chat") {
                    counts.insert(
                        "new_chat".to_string(),
                        self.count_selector(new_chat_sel).await.unwrap_or(0),
                    );
                }
                if let Ok(pop_html) = self.page()?.content().await {
                    let _ = fs::write(self.base_dir.join("probe_switcher.html"), pop_html);
                }
                let _ = switcher.click().await;
            }
        }

        Ok(ProbeReport {
            counts,
            html_path: html_path.to_string_lossy().into_owned(),
        })
    }
}

enum Job {
    Ask {
        prompt: String,
        project: String,
        tx: oneshot::Sender<Result<String, BrowserError>>,
    },
    Inspect {
        tx: oneshot::Sender<Result<ProbeReport, BrowserError>>,
    },
    Shutdown {
        tx: oneshot::Sender<()>,
    },
}

pub struct Worker {
    tx: mpsc::Sender<Job>,
    snapshot: Arc<RwLock<BrowserSnapshot>>,
    pending: Arc<AtomicUsize>,
    reply_timeout: Duration,
    ready_flag: Arc<AtomicBool>,
}

impl Worker {
    pub async fn start(cfg: Config, store: Arc<ProjectStore>, base_dir: PathBuf) -> Self {
        let (tx, mut rx) = mpsc::channel::<Job>(64);
        let snapshot = Arc::new(RwLock::new(BrowserSnapshot::default()));
        let pending = Arc::new(AtomicUsize::new(0));
        let ready_flag = Arc::new(AtomicBool::new(false));
        let reply_timeout = Duration::from_secs_f64(cfg.reply_timeout + 60.0);

        let snap_clone = Arc::clone(&snapshot);
        let pending_clone = Arc::clone(&pending);
        let ready_clone = Arc::clone(&ready_flag);
        let (init_tx, init_rx) = oneshot::channel::<()>();

        tokio::spawn(async move {
            let mut browser = MuseBrowser::new(cfg, store, base_dir);
            if let Err(err) = browser.open(None).await {
                let mut guard = snap_clone.write().await;
                guard.ready = true;
                guard.start_error = Some(err);
                ready_clone.store(true, Ordering::SeqCst);
                let _ = init_tx.send(());
                while let Some(job) = rx.recv().await {
                    pending_clone.fetch_sub(1, Ordering::SeqCst);
                    let msg = "Browser is not running. Run 'login' first.".to_string();
                    match job {
                        Job::Ask { tx, .. } => {
                            let _ = tx.send(Err(BrowserError::Unavailable(msg)));
                        }
                        Job::Inspect { tx } => {
                            let _ = tx.send(Err(BrowserError::Unavailable(msg)));
                        }
                        Job::Shutdown { tx } => {
                            let _ = tx.send(());
                            break;
                        }
                    }
                }
                return;
            }

            {
                let mut guard = snap_clone.write().await;
                guard.ready = true;
                guard.start_error = None;
            }
            ready_clone.store(true, Ordering::SeqCst);
            let _ = init_tx.send(());

            while let Some(job) = rx.recv().await {
                pending_clone.fetch_sub(1, Ordering::SeqCst);
                match job {
                    Job::Ask {
                        prompt,
                        project,
                        tx,
                    } => {
                        let res = browser.ask(&prompt, &project).await;
                        let mut guard = snap_clone.write().await;
                        guard.current_project = browser.current.clone();
                        guard.isolation_warning = browser.isolation_warning.clone();
                        drop(guard);
                        let _ = tx.send(res);
                    }
                    Job::Inspect { tx } => {
                        let res = browser.inspect().await;
                        let _ = tx.send(res);
                    }
                    Job::Shutdown { tx } => {
                        browser.close().await;
                        let _ = tx.send(());
                        return;
                    }
                }
            }

            browser.close().await;
        });

        let _ = tokio::time::timeout(Duration::from_secs(120), init_rx).await;

        Self {
            tx,
            snapshot,
            pending,
            reply_timeout,
            ready_flag,
        }
    }

    pub async fn start_error(&self) -> Option<String> {
        self.snapshot.read().await.start_error.clone()
    }

    pub async fn shutdown(&self) {
        let (tx, rx) = oneshot::channel();
        if self.tx.send(Job::Shutdown { tx }).await.is_ok() {
            let _ = tokio::time::timeout(Duration::from_secs(5), rx).await;
        }
    }
}

impl BrowserClient for Worker {
    fn ask(&self, prompt: String, project: String) -> BoxFuture<'_, Result<String, BrowserError>> {
        Box::pin(async move {
            if !self.ready_flag.load(Ordering::SeqCst) {
                return Err(BrowserError::Unavailable(
                    "Browser is still starting.".to_string(),
                ));
            }
            let (tx, rx) = oneshot::channel();
            self.pending.fetch_add(1, Ordering::SeqCst);
            if self
                .tx
                .send(Job::Ask {
                    prompt,
                    project,
                    tx,
                })
                .await
                .is_err()
            {
                self.pending.fetch_sub(1, Ordering::SeqCst);
                return Err(BrowserError::Unavailable(
                    "Browser worker stopped.".to_string(),
                ));
            }
            match tokio::time::timeout(self.reply_timeout, rx).await {
                Ok(Ok(res)) => res,
                Ok(Err(_)) => Err(BrowserError::Upstream(
                    "Browser worker dropped request.".to_string(),
                )),
                Err(_) => Err(BrowserError::Timeout("request timed out".to_string())),
            }
        })
    }

    fn inspect(&self) -> BoxFuture<'_, Result<ProbeReport, BrowserError>> {
        Box::pin(async move {
            let (tx, rx) = oneshot::channel();
            self.pending.fetch_add(1, Ordering::SeqCst);
            if self.tx.send(Job::Inspect { tx }).await.is_err() {
                self.pending.fetch_sub(1, Ordering::SeqCst);
                return Err(BrowserError::Unavailable(
                    "Browser worker stopped.".to_string(),
                ));
            }
            match tokio::time::timeout(self.reply_timeout, rx).await {
                Ok(Ok(res)) => res,
                Ok(Err(_)) => Err(BrowserError::Upstream(
                    "Browser worker dropped probe.".to_string(),
                )),
                Err(_) => Err(BrowserError::Timeout("probe timed out".to_string())),
            }
        })
    }

    fn snapshot(&self) -> BoxFuture<'_, BrowserSnapshot> {
        Box::pin(async move { self.snapshot.read().await.clone() })
    }

    fn queue_depth(&self) -> usize {
        self.pending.load(Ordering::SeqCst)
    }
}
