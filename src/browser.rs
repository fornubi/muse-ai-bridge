use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use chromiumoxide::Page;
use chromiumoxide::browser::{Browser, BrowserConfig};
use chromiumoxide::cdp::browser_protocol::page::CaptureScreenshotFormat;
use chromiumoxide::cdp::js_protocol::runtime::EvaluateParams;
use chromiumoxide::page::ScreenshotParams;
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::sync::{RwLock, mpsc, oneshot};

use crate::accounts::DEFAULT_ACCOUNT;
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
    /// The single browser worker is busy with a chat turn; a screenshot
    /// must be skipped, not queued behind the reply.
    #[error("{0}")]
    Busy(String),
}

#[derive(Debug, Clone, Serialize)]
pub struct ProbeReport {
    pub counts: BTreeMap<String, usize>,
    pub html_path: String,
}

/// One media item from a fresh muse.ai reply, carried as a data URL because
/// muse.ai serves generated media only as in-page `blob:` URLs (no public
/// https URL exists to hotlink or download server-side). Once stored, the
/// bytes live as a file under the account Media directory and `file` holds
/// its reference (`profiles/<account>/Media/<uuid>.<ext>`); `data_url` is
/// then empty. Old rows keep their inline data URL and still render.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaItem {
    /// `"image"`, `"audio"` or `"video"`.
    #[serde(rename = "type")]
    pub media_type: String,
    /// `data:<mime>;base64,...` (mime taken from the blob). Empty once
    /// the bytes are stored as a file (see `file`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub data_url: String,
    /// Stored file reference, relative to the bridge base dir. Absent for
    /// legacy inline items and when file storage failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// Title/alt text when the page provides one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alt: Option<String>,
}

/// One full-size image fetched through the viewer, as returned by
/// `VIEWER_FULL_SIZE_JAVASCRIPT`. `data_url` is present only when the
/// viewer image is strictly larger than the preview blob. `viewer_src`
/// and `preview_src` identify the viewer image for the close check.
#[derive(Debug, Clone, Deserialize)]
struct FullSizeImage {
    #[serde(default)]
    data_url: Option<String>,
    #[serde(default)]
    byte_size: usize,
    #[serde(default)]
    viewer_src: Option<String>,
    #[serde(default)]
    preview_src: Option<String>,
}

/// What `AUDIO_CAPTURE_JAVASCRIPT` returns: the captured audio items plus
/// whether every player was confirmed stopped afterwards.
#[derive(Debug, Clone, Deserialize)]
struct CapturedAudio {
    #[serde(default)]
    items: Vec<MediaItem>,
    #[serde(default)]
    all_stopped: bool,
}

/// What one `ask()` turn returns: the reply text plus any fresh media.
#[derive(Debug, Clone, Default)]
pub struct AskReply {
    pub text: String,
    pub media: Vec<MediaItem>,
}

/// A user file to attach to the muse.ai composer before the prompt is sent.
/// Bytes travel as a data URL so the page itself can build a `File` for the
/// hidden `input[type=file]` (no temp file on disk, no CDP file-input API).
#[derive(Debug, Clone, Serialize)]
pub struct Attachment {
    pub data_url: String,
    pub media_type: String,
    pub filename: String,
}

/// Result of the attach-files JS: how many files landed in the file input.
#[derive(Debug, Clone, Deserialize)]
struct AttachResult {
    attached: usize,
    error: Option<String>,
    #[serde(default)]
    dbg: Option<String>,
}

/// One assistant message element plus whether it sits after the last user
/// message in DOM order (i.e. it belongs to the current turn, not an older
/// reply still rendering when we arrived).
#[derive(Debug, Clone, Deserialize)]
struct ReplyState {
    text: String,
    after_last_user: bool,
}

#[derive(Debug, Clone, Default)]
pub struct BrowserSnapshot {
    pub ready: bool,
    pub start_error: Option<String>,
    pub current_project: Option<String>,
    pub isolation_warning: Option<String>,
    /// True while the worker is restarting the browser on another
    /// account's profile directory. Chats are rejected during the switch.
    pub switching: bool,
}

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub trait BrowserClient: Send + Sync {
    fn ask(
        &self,
        prompt: String,
        project: String,
        attachments: Vec<Attachment>,
    ) -> BoxFuture<'_, Result<AskReply, BrowserError>>;
    /// Same as `ask`, but live partial reply text (full combined text,
    /// whenever it changes) is sent on `progress` while muse.ai types.
    /// The default ignores progress and behaves exactly like `ask`, so
    /// clients without a worker (tests, fakes) need no change.
    fn ask_with_progress(
        &self,
        prompt: String,
        project: String,
        attachments: Vec<Attachment>,
        progress: Option<mpsc::Sender<String>>,
    ) -> BoxFuture<'_, Result<AskReply, BrowserError>> {
        let _ = progress;
        self.ask(prompt, project, attachments)
    }
    fn inspect(&self) -> BoxFuture<'_, Result<ProbeReport, BrowserError>>;
    /// Capture the current page as a JPEG. Returns `BrowserError::Busy`
    /// (without queueing) when a chat turn is running or queued, so a
    /// monitor poll never waits out — or disturbs — a reply.
    fn screenshot(&self) -> BoxFuture<'_, Result<Vec<u8>, BrowserError>>;
    /// Restart the worker on another account's profile directory. While the
    /// restart runs, `ask`/`inspect` answer Unavailable and `screenshot`
    /// answers Busy; `snapshot().switching` is true.
    fn switch_account(
        &self,
        account_id: &str,
        profile_dir: PathBuf,
    ) -> BoxFuture<'_, Result<(), String>>;
    fn snapshot(&self) -> BoxFuture<'_, BrowserSnapshot>;
    fn queue_depth(&self) -> usize;
}

const REPLY_STATE_JAVASCRIPT: &str = r#"
(selector) => {
  const users = Array.from(document.querySelectorAll("[data-message-role='user']"));
  const lastUser = users.length ? users[users.length - 1] : null;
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
    let after = true;
    if (lastUser) {
      const pos = lastUser.compareDocumentPosition(root);
      after = !!(pos & Node.DOCUMENT_POSITION_FOLLOWING);
    }
    return { text: out.replace(/\n+$/, ''), after_last_user: after };
  });
}
"#;

/// Fresh media from the current turn: generated images (and videos, if the
/// page ever presents one) live as `blob:` URLs inside presentation
/// containers. Fetch each blob in-page and return it as a data URL.
/// Only assistant messages positioned after the last user message count:
/// older images stay on screen and their blob URLs can change when the page
/// re-renders (observed live: a text-only turn otherwise reported the
/// previous turn's 1920x1280 image as fresh). `known` holds blob URLs seen
/// before this turn as a second guard. Audio is not returned here: its
/// player creates the blob only when Play is pressed, so it is captured by
/// `AUDIO_CAPTURE_JAVASCRIPT` instead (see `capture_reply_audio`).
const REPLY_MEDIA_JAVASCRIPT: &str = r#"
async (selector, known) => {
  const knownSet = new Set(known || []);
  const out = [];
  const users = Array.from(document.querySelectorAll("[data-message-role='user']"));
  const lastUser = users.length ? users[users.length - 1] : null;
  const isFreshRoot = (root) => {
    if (!lastUser) return true;
    const pos = lastUser.compareDocumentPosition(root);
    return !!(pos & Node.DOCUMENT_POSITION_FOLLOWING);
  };
  const toDataUrl = async (blob) => {
    return await new Promise((resolve, reject) => {
      const r = new FileReader();
      r.onload = () => resolve(r.result);
      r.onerror = () => reject(new Error('read blob failed'));
      r.readAsDataURL(blob);
    });
  };
  const roots = Array.from(document.querySelectorAll(selector)).filter(isFreshRoot);
  for (const root of roots) {
    const imgs = root.querySelectorAll('[data-testid="hatch-chat-attachment-presentation-image"] img[src^="blob:"]');
    for (const img of imgs) {
      const src = img.getAttribute('src');
      if (!src || knownSet.has(src)) continue;
      try {
        const blob = await fetch(src).then(r => r.blob());
        if (!blob || blob.size === 0 || blob.size > 20 * 1024 * 1024) continue;
        const dataUrl = await toDataUrl(blob);
        const btn = img.closest('button');
        let alt = (btn && (btn.getAttribute('aria-label') || btn.getAttribute('title'))) || img.getAttribute('alt') || '';
        alt = alt.replace(/^Open generated image\s*/i, '').trim();
        out.push({ type: 'image', data_url: dataUrl, alt: alt || undefined });
      } catch (e) { /* unreadable image: skip, keep the text reply */ }
    }
    const vids = root.querySelectorAll('[data-testid="hatch-chat-attachment-presentation-video"] video[src^="blob:"]');
    for (const v of vids) {
      const src = v.getAttribute('src');
      if (!src || knownSet.has(src)) continue;
      try {
        const blob = await fetch(src).then(r => r.blob());
        if (!blob || blob.size === 0 || blob.size > 50 * 1024 * 1024) continue;
        out.push({ type: 'video', data_url: await toDataUrl(blob), alt: undefined });
      } catch (e) { /* skip */ }
    }
  }
  return out.slice(0, 8);
}
"#;

/// One full-size image through the viewer: the chat only renders a small
/// preview blob (~500px), so open the viewer with the image's "Open
/// generated image" button and fetch the largest image that appears there.
/// Returns `{ data_url, byte_size, viewer_src }`, or `null` when the button
/// is missing or the viewer shows nothing larger than the preview. The
/// viewer is left open; the caller must close it with
/// `CLOSE_VIEWER_JAVASCRIPT` right after. `known` holds blob URLs seen
/// before this turn, so page icons are never mistaken for viewer images.
/// `wantedIndex` picks which same-title button to open, so two generated
/// images sharing a title still upgrade in order.
const VIEWER_FULL_SIZE_JAVASCRIPT: &str = r#"
async (selector, known, wantedAlt, wantedIndex) => {
  const knownSet = new Set(known || []);
  const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
  const toDataUrl = async (blob) => {
    return await new Promise((resolve, reject) => {
      const r = new FileReader();
      r.onload = () => resolve(r.result);
      r.onerror = () => reject(new Error('read blob failed'));
      r.readAsDataURL(blob);
    });
  };
  const cleanAlt = (label) => (label || '').replace(/^Open generated image\s*/i, '').trim();
  const users = Array.from(document.querySelectorAll("[data-message-role='user']"));
  const lastUser = users.length ? users[users.length - 1] : null;
  const isFreshRoot = (root) => {
    if (!lastUser) return true;
    const pos = lastUser.compareDocumentPosition(root);
    return !!(pos & Node.DOCUMENT_POSITION_FOLLOWING);
  };
  const roots = Array.from(document.querySelectorAll(selector)).filter(isFreshRoot);
  const matches = [];
  for (const root of roots) {
    for (const candidate of root.querySelectorAll('button[aria-label^="Open generated image"]')) {
      if (cleanAlt(candidate.getAttribute('aria-label')) === wantedAlt) matches.push(candidate);
    }
  }
  const button = matches[wantedIndex] || null;
  if (!button) return null;
  const previewImg = button.querySelector('img[src^="blob:"]');
  const previewSrc = previewImg ? previewImg.getAttribute('src') : null;
  let baselineBytes = 0;
  try {
    if (previewSrc) {
      const previewBlob = await fetch(previewSrc).then((response) => response.blob());
      baselineBytes = previewBlob ? previewBlob.size : 0;
    }
  } catch (e) { /* baseline stays 0; the size check below still guards */ }
  const beforeSrcs = new Set(Array.from(document.querySelectorAll('img[src]')).map((img) => img.getAttribute('src')));
  button.click();
  const deadline = Date.now() + 3000;
  let candidates = [];
  while (Date.now() < deadline) {
    const fresh = Array.from(document.querySelectorAll('img[src]'))
      .map((img) => img.getAttribute('src'))
      .filter((src) => src && !beforeSrcs.has(src) && !knownSet.has(src) && (src.startsWith('blob:') || src.startsWith('https://')));
    if (fresh.length) { candidates = fresh; break; }
    await sleep(250);
  }
  let best = null;
  for (const src of candidates) {
    try {
      const blob = await fetch(src).then((response) => response.blob());
      if (!blob || blob.size === 0 || blob.size > 20 * 1024 * 1024) continue;
      if (!best || blob.size > best.size) best = { size: blob.size, blob: blob, src: src };
    } catch (e) { /* unreadable candidate: skip */ }
  }
  if (!best || best.size <= baselineBytes) {
    return { data_url: null, byte_size: 0, viewer_src: best ? best.src : null, preview_src: previewSrc };
  }
  return { data_url: await toDataUrl(best.blob), byte_size: best.size, viewer_src: best.src, preview_src: previewSrc };
}
"#;

/// Close the media viewer opened by `VIEWER_FULL_SIZE_JAVASCRIPT`:
/// Escape first, then the dialog close button when one is present.
/// Returns whether no viewer image is left on screen. `viewerSrc` is the
/// viewer image src when one was captured (else null); `previewSrc` is the
/// preview blob src, because a viewer showing the same blob is detected by
/// an extra copy of it outside the message list. `known` holds blob URLs
/// seen before the turn, so page icons are never mistaken for the viewer.
const CLOSE_VIEWER_JAVASCRIPT: &str = r#"
async (viewerSrc, previewSrc, known) => {
  const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
  const knownSet = new Set(known || []);
  const viewerStillOpen = () => {
    for (const img of document.querySelectorAll('img[src]')) {
      const src = img.getAttribute('src');
      if (img.closest("[data-message-role='assistant'], [data-message-role='user']")) continue;
      if (viewerSrc && src === viewerSrc) return true;
      if (previewSrc && src === previewSrc) return true;
      if (!viewerSrc && !previewSrc && (src.startsWith('blob:') || src.startsWith('https://')) && !knownSet.has(src) && img.naturalWidth > 100) return true;
    }
    return false;
  };
  document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
  document.dispatchEvent(new KeyboardEvent('keyup', { key: 'Escape', bubbles: true, cancelable: true }));
  await sleep(400);
  if (viewerStillOpen()) {
    const closeButton = document.querySelector("[role='dialog'] button[aria-label*='close' i], [role='dialog'] button[aria-label*='tutup' i]");
    if (closeButton) {
      closeButton.click();
      await sleep(400);
    }
  }
  return !viewerStillOpen();
}
"#;

/// Press Play on each fresh audio player and fetch the blob it creates:
/// the audio player holds no bytes in the DOM until then (custom player, no
/// `<audio>` tag, no src), so unlike images there is nothing to fetch
/// before the button is pressed. Blobs created while a player loads are
/// recorded by wrapping `URL.createObjectURL` (restored afterwards), so a
/// detached Audio object still yields its URL; an `<audio>` element or any
/// fresh blob: URL whose bytes sniff as audio is accepted the same way.
/// Playback is stopped before moving on (pause the audio element when one
/// exists, else press the toggle again) and the player must be back to its
/// idle state. Returns `{ items, all_stopped }`; an item appears only when
/// its blob was fetched and sniffed as audio. `known` holds blob URLs seen
/// before this turn, so page icons are never mistaken for audio.
const AUDIO_CAPTURE_JAVASCRIPT: &str = r#"
async (selector, known) => {
  const knownSet = new Set(known || []);
  const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
  const toDataUrl = async (blob) => {
    return await new Promise((resolve, reject) => {
      const r = new FileReader();
      r.onload = () => resolve(r.result);
      r.onerror = () => reject(new Error('read blob failed'));
      r.readAsDataURL(blob);
    });
  };
  const sniffAudioMime = async (blob) => {
    if (blob.type && blob.type.startsWith('audio/')) return blob.type;
    try {
      const head = new Uint8Array(await blob.slice(0, 12).arrayBuffer());
      const ascii = (at, length) => String.fromCharCode(...head.slice(at, at + length));
      if (ascii(0, 3) === 'ID3' || (head[0] === 0xFF && (head[1] & 0xE0) === 0xE0)) return 'audio/mpeg';
      if (ascii(0, 4) === 'RIFF' && ascii(8, 4) === 'WAVE') return 'audio/wav';
      if (ascii(0, 4) === 'OggS') return 'audio/ogg';
      if (head[0] === 0x1A && head[1] === 0x45 && head[2] === 0xDF && head[3] === 0xA3) return 'audio/webm';
      if (ascii(4, 4) === 'ftyp') return 'audio/mp4';
      if (ascii(0, 4) === 'fLaC') return 'audio/flac';
    } catch (e) { /* unreadable head: not audio */ }
    return null;
  };
  const users = Array.from(document.querySelectorAll("[data-message-role='user']"));
  const lastUser = users.length ? users[users.length - 1] : null;
  const isFreshRoot = (root) => {
    if (!lastUser) return true;
    const pos = lastUser.compareDocumentPosition(root);
    return !!(pos & Node.DOCUMENT_POSITION_FOLLOWING);
  };
  const roots = Array.from(document.querySelectorAll(selector)).filter(isFreshRoot);
  const containers = [];
  for (const root of roots) {
    for (const container of root.querySelectorAll('[data-testid="hatch-chat-attachment-presentation-audio"]')) {
      containers.push(container);
    }
  }
  const out = [];
  let allStopped = true;
  const checkedSrcs = new Set();
  const tryBlobUrl = async (url) => {
    if (!url || checkedSrcs.has(url) || knownSet.has(url)) return null;
    checkedSrcs.add(url);
    try {
      const candidate = await fetch(url).then((response) => response.blob());
      const mime = candidate ? await sniffAudioMime(candidate) : null;
      if (candidate && mime && candidate.size > 0 && candidate.size <= 20 * 1024 * 1024) {
        return candidate.type === mime ? candidate : new Blob([candidate], { type: mime });
      }
    } catch (e) { /* unreadable blob: skip */ }
    return null;
  };
  const createdBlobs = [];
  const originalCreateObjectUrl = URL.createObjectURL.bind(URL);
  URL.createObjectURL = (blob) => {
    const url = originalCreateObjectUrl(blob);
    createdBlobs.push(url);
    return url;
  };
  try {
    for (const container of containers.slice(0, 8)) {
      const playButton = container.querySelector('button[aria-label="Putar"]');
      if (!playButton) continue;
      const beforeSrcs = new Set(Array.from(document.querySelectorAll('[src^="blob:"]')).map((el) => el.getAttribute('src')));
      const createdBefore = createdBlobs.length;
      playButton.click();
      let blob = null;
      const deadline = Date.now() + 5000;
      while (Date.now() < deadline) {
        for (let i = createdBefore; i < createdBlobs.length; i++) {
          blob = await tryBlobUrl(createdBlobs[i]);
          if (blob) break;
        }
        if (blob) break;
        for (const audio of document.querySelectorAll('audio[src^="blob:"]')) {
          const src = audio.getAttribute('src');
          if (!src || beforeSrcs.has(src)) continue;
          blob = await tryBlobUrl(src);
          if (blob) break;
        }
        if (blob) break;
        for (const el of document.querySelectorAll('[src^="blob:"]')) {
          const src = el.getAttribute('src');
          if (!src || beforeSrcs.has(src)) continue;
          blob = await tryBlobUrl(src);
          if (blob) break;
        }
        if (blob) break;
        await sleep(250);
      }
      const audioElement = container.querySelector('audio') || document.querySelector('audio');
      if (audioElement) {
        if (!audioElement.paused) audioElement.pause();
        await sleep(300);
        if (!audioElement.paused) allStopped = false;
      } else {
        const toggle = container.querySelector('button[aria-label="Jeda"]');
        if (toggle) {
          toggle.click();
          await sleep(300);
          if (container.querySelector('button[aria-label="Jeda"]')) allStopped = false;
        }
      }
      if (blob) {
        try {
          out.push({ type: 'audio', data_url: await toDataUrl(blob), alt: undefined });
        } catch (e) { /* unreadable blob: skip, keep the text reply */ }
      }
    }
  } finally {
    URL.createObjectURL = originalCreateObjectUrl;
  }
  return { items: out, all_stopped: allStopped };
}
"#;

/// All blob: media URLs currently on screen (assistant messages only), used
/// to snapshot "already seen" media before a turn starts.
const MEDIA_SOURCES_JAVASCRIPT: &str = r#"
(selector) => {
  const srcs = new Set();
  for (const root of document.querySelectorAll(selector)) {
    root.querySelectorAll('img[src^="blob:"], video[src^="blob:"], audio[src^="blob:"]').forEach(el => {
      const s = el.getAttribute('src');
      if (s) srcs.add(s);
    });
  }
  return Array.from(srcs);
}
"#;

/// Set user files into the composer's hidden `input[type=file]` via
/// DataTransfer (the only `input[type=file]` on the page, no `accept`
/// attribute). Bytes arrive as data URLs and are rebuilt into `File`
/// objects in-page. Returns `{ attached, error }`.
const ATTACH_FILES_JAVASCRIPT: &str = r#"
async (files) => {
  const input = document.querySelector('input[type=file]');
  if (!input) return { attached: 0, error: 'no file input on page' };
  const dt = new DataTransfer();
  for (const f of files) {
    try {
      // Decode base64 in-page (atob), not via fetch(): fetching a data:
      // URL is blocked on this page (observed live: fetch rejects), while
      // blob: fetches for reply media work fine.
      const m = f.data_url.match(/^data:([^;,]+);base64,([A-Za-z0-9+/=]+)$/);
      if (!m) return { attached: 0, error: 'bad data URL: ' + f.filename };
      const bin = atob(m[2]);
      const bytes = new Uint8Array(bin.length);
      for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
      const blob = new Blob([bytes], { type: f.media_type || m[1] });
      dt.items.add(new File([blob], f.filename, { type: blob.type }));
    } catch (e) {
      return { attached: 0, error: 'could not read file: ' + f.filename };
    }
  }
  // NOTE: read the count BEFORE dispatching events. The page's change
  // handler reads the file and clears the input (standard clear-after-
  // attach); input.files and dt.files share the list, so reading
  // dt.files.length after dispatch reports 0 even on success.
  const added = dt.items.length;
  input.files = dt.files;
  const attached = input.files ? input.files.length : 0;
  const inputFiles = attached;
  input.dispatchEvent(new Event('input', { bubbles: true }));
  input.dispatchEvent(new Event('change', { bubbles: true }));
  return { attached: attached, error: null, dbg: 'added=' + added + ' items=' + dt.items.length + ' inputFiles=' + inputFiles };
}
"#;

const FILL_INPUT_JAVASCRIPT: &str = r#"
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

const CLICK_NEW_CHAT_FALLBACK_JAVASCRIPT: &str = r#"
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
    configuration: Config,
    store: Arc<ProjectStore>,
    base_dir: PathBuf,
    /// Account that owns the browser profile currently open. Thread URLs
    /// captured by this browser are recorded under this account.
    account_id: String,
    browser: Option<Browser>,
    page: Option<Page>,
    handler_task: Option<tokio::task::JoinHandle<()>>,
    pub current: Option<String>,
    pub isolation_warning: Option<String>,
}

impl MuseBrowser {
    pub fn new(configuration: Config, store: Arc<ProjectStore>, base_dir: PathBuf) -> Self {
        Self {
            configuration,
            store,
            base_dir,
            account_id: DEFAULT_ACCOUNT.to_string(),
            browser: None,
            page: None,
            handler_task: None,
            current: None,
            isolation_warning: None,
        }
    }

    pub async fn open(&mut self, headless_override: Option<bool>) -> Result<(), String> {
        let headless = headless_override.unwrap_or(self.configuration.headless);
        fs::create_dir_all(&self.configuration.profile_dir)
            .map_err(|error| format!("Cannot create profile dir: {error}"))?;

        let mut builder = BrowserConfig::builder()
            .user_data_dir(&self.configuration.profile_dir)
            .window_size(1280, 900);

        if let Some(executable) = &self.configuration.browser_path {
            if !executable.is_file() {
                return Err(format!(
                    "Browser executable not found: {}",
                    executable.display()
                ));
            }
            builder = builder.chrome_executable(executable);
        }

        if !headless {
            builder = builder.with_head();
        }

        let config = builder
            .build()
            .map_err(|error| format!("BrowserConfig error: {error}"))?;

        let executable_description = self
            .configuration
            .browser_path
            .as_ref()
            .map(|executable| format!(", executable={}", executable.display()))
            .unwrap_or_default();
        eprintln!(
            "Launching Chromium (headless={headless}{executable_description}, profile={})...",
            self.configuration.profile_dir.display()
        );
        let (browser, mut handler) =
            tokio::time::timeout(Duration::from_secs(20), Browser::launch(config))
                .await
                .map_err(|_| {
                    "Timed out launching Chromium (20s). Another Chrome/muse-bridge process may still be locking profile/; close it and try again.".to_string()
                })?
                .map_err(|error| format!("Failed to launch Chromium: {error}"))?;

        let handle = tokio::spawn(async move {
            while let Some(event) = handler.next().await {
                if event.is_err() {
                    break;
                }
            }
        });

        let pages = browser.pages().await.unwrap_or_default();
        let page = if let Some(first_page) = pages.into_iter().next() {
            first_page
        } else {
            browser
                .new_page("about:blank")
                .await
                .map_err(|error| format!("Failed to open page: {error}"))?
        };

        eprintln!("Loading {}...", self.configuration.chat_url);
        match tokio::time::timeout(
            Duration::from_secs(20),
            page.goto(&self.configuration.chat_url),
        )
        .await
        {
            Ok(Ok(_)) => {}
            Ok(Err(error)) => {
                return Err(format!(
                    "Failed to navigate to {}: {error}",
                    self.configuration.chat_url
                ));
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

    /// Close the current browser and open a fresh one on another profile
    /// directory (account switch). The old profile is fully released before the
    /// new browser starts, so no lock survives the switch. The current
    /// project is reset: the new account has its own side chats.
    pub async fn reopen(&mut self, profile_dir: PathBuf, account_id: String) -> Result<(), String> {
        self.close().await;
        self.current = None;
        self.isolation_warning = None;
        self.configuration.profile_dir = profile_dir;
        self.account_id = account_id;
        self.open(None).await
    }

    fn page(&self) -> Result<&Page, BrowserError> {
        self.page
            .as_ref()
            .ok_or_else(|| BrowserError::Unavailable("Browser is not open".to_string()))
    }

    async fn selectors(&self) -> BTreeMap<String, String> {
        self.configuration.selectors.read().await.clone()
    }

    async fn page_url(&self) -> Result<String, BrowserError> {
        let url = self
            .page()?
            .url()
            .await
            .map_err(|error| BrowserError::Upstream(format!("Failed to get URL: {error}")))?;
        Ok(url.unwrap_or_default())
    }

    async fn count_selector(&self, selector: &str) -> Result<usize, BrowserError> {
        let selector_json = serde_json::to_string(selector).unwrap();
        let js = format!("document.querySelectorAll({selector_json}).length");
        let value = self
            .page()?
            .evaluate(js)
            .await
            .map_err(|error| BrowserError::Upstream(format!("evaluate error: {error}")))?;
        Ok(value.into_value::<usize>().unwrap_or(0))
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

    async fn reply_states(&self, reply_selector: &str) -> Result<Vec<ReplyState>, BrowserError> {
        let selector_json = serde_json::to_string(reply_selector).unwrap();
        let js = format!("({REPLY_STATE_JAVASCRIPT})({selector_json})");
        let response = self
            .page()?
            .evaluate(js)
            .await
            .map_err(|error| BrowserError::Upstream(format!("reply_states error: {error}")))?;
        Ok(response.into_value::<Vec<ReplyState>>().unwrap_or_default())
    }

    async fn reply_texts(&self, reply_selector: &str) -> Result<Vec<String>, BrowserError> {
        Ok(self
            .reply_states(reply_selector)
            .await?
            .into_iter()
            .map(|state| state.text)
            .collect())
    }

    /// Blob media URLs already on screen (assistant messages only).
    async fn known_media_srcs(&self, reply_selector: &str) -> HashSet<String> {
        let selector_json = serde_json::to_string(reply_selector).unwrap();
        let js = format!("({MEDIA_SOURCES_JAVASCRIPT})({selector_json})");
        let Ok(response) = self.page() else {
            return HashSet::new();
        };
        response
            .evaluate(js)
            .await
            .ok()
            .and_then(|value| value.into_value::<Vec<String>>().ok())
            .unwrap_or_default()
            .into_iter()
            .collect()
    }

    /// Fresh media of the current turn, fetched in-page as data URLs.
    /// Best-effort: a failure here must never lose the text reply.
    /// Fresh media of the current turn, fetched in-page as data URLs.
    /// Best-effort: a failure here must never lose the text reply.
    /// Polls until the set is stable across two polls (1s apart, max ~6s):
    /// the image element can appear after the text settles, and its blob
    /// can be replaced by a larger version while it loads, so a single
    /// snapshot may catch a thumbnail or miss the image entirely.
    async fn reply_media(
        &self,
        reply_selector: &str,
        before_media: &HashSet<String>,
    ) -> Vec<MediaItem> {
        let selector_json = serde_json::to_string(reply_selector).unwrap();
        let known_json = serde_json::to_string(&before_media.iter().collect::<Vec<_>>()).unwrap();
        let js = format!("({REPLY_MEDIA_JAVASCRIPT})({selector_json}, {known_json})");
        let params = match EvaluateParams::builder()
            .expression(js)
            .await_promise(true)
            .return_by_value(true)
            .build()
        {
            Ok(p) => p,
            Err(error) => {
                eprintln!("reply_media: cannot build evaluate params: {error}");
                return Vec::new();
            }
        };
        let Ok(page) = self.page() else {
            return Vec::new();
        };
        let mut last: Vec<MediaItem> = Vec::new();
        let mut last_sig: Vec<(String, Option<String>, usize)> = Vec::new();
        let mut polls = 0;
        for _ in 0..6 {
            let items: Vec<MediaItem> = match page.evaluate(params.clone()).await {
                Ok(response) => response.into_value::<Vec<MediaItem>>().unwrap_or_default(),
                Err(error) => {
                    eprintln!("reply_media: evaluate failed: {error}");
                    break;
                }
            };
            // Signature: (type, alt, data URL length). A blob replaced by a
            // larger version changes the length, so it keeps polling.
            let sig: Vec<(String, Option<String>, usize)> = items
                .iter()
                .map(|media| {
                    (
                        media.media_type.clone(),
                        media.alt.clone(),
                        media.data_url.len(),
                    )
                })
                .collect();
            polls += 1;
            // Two identical consecutive polls mean stable; always take at
            // least two so a late-rendered image gets a chance to appear.
            // (A text-only turn therefore costs ~1s here, not ~6s.)
            let stable = polls >= 2 && sig == last_sig;
            last = items;
            last_sig = sig;
            if stable {
                break;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        last
    }

    /// Evaluate an async in-page function and parse its JSON value.
    /// Best-effort: any failure returns `None` and is logged, never raised.
    async fn evaluate_json<T>(&self, expression: String) -> Option<T>
    where
        T: for<'de> Deserialize<'de>,
    {
        let params = match EvaluateParams::builder()
            .expression(expression)
            .await_promise(true)
            .return_by_value(true)
            .build()
        {
            Ok(params) => params,
            Err(error) => {
                eprintln!("evaluate_json: cannot build evaluate params: {error}");
                return None;
            }
        };
        let Ok(page) = self.page() else {
            return None;
        };
        match page.evaluate(params).await {
            Ok(response) => response.into_value::<T>().ok(),
            Err(error) => {
                eprintln!("evaluate_json: evaluate failed: {error}");
                None
            }
        }
    }

    /// Replace a preview with a full-size viewer image when the viewer blob
    /// is strictly larger (decoded bytes); otherwise keep the preview.
    fn apply_full_size_image(preview: MediaItem, full_size: FullSizeImage) -> MediaItem {
        let Some(data_url) = full_size.data_url else {
            return preview;
        };
        if full_size.byte_size <= crate::media::decoded_size_of_data_url(&preview.data_url) {
            return preview;
        }
        MediaItem {
            data_url,
            ..preview
        }
    }

    /// Fetch one preview image at full size through the viewer, then close
    /// the viewer. The close is attempted even when nothing larger was
    /// found, so the page always returns to its normal state.
    async fn fetch_full_size_image(
        &self,
        reply_selector: &str,
        before_media: &HashSet<String>,
        preview: &MediaItem,
        occurrence: usize,
    ) -> MediaItem {
        let Some(alt) = preview.alt.clone() else {
            return preview.clone();
        };
        let selector_json = serde_json::to_string(reply_selector).unwrap();
        let known_json = serde_json::to_string(&before_media.iter().collect::<Vec<_>>()).unwrap();
        let alt_json = serde_json::to_string(&alt).unwrap();
        let expression = format!(
            "({VIEWER_FULL_SIZE_JAVASCRIPT})({selector_json}, {known_json}, {alt_json}, {occurrence})"
        );
        let found: Option<FullSizeImage> = self.evaluate_json(expression).await;
        let viewer_src = found.as_ref().and_then(|image| image.viewer_src.clone());
        let preview_src = found.as_ref().and_then(|image| image.preview_src.clone());
        let close_expression = format!(
            "({CLOSE_VIEWER_JAVASCRIPT})({}, {}, {known_json})",
            serde_json::to_string(&viewer_src).unwrap(),
            serde_json::to_string(&preview_src).unwrap(),
        );
        let mut closed = self
            .evaluate_json::<bool>(close_expression.clone())
            .await
            .unwrap_or(false);
        if !closed {
            closed = self
                .evaluate_json::<bool>(close_expression)
                .await
                .unwrap_or(false);
        }
        if !closed {
            eprintln!("viewer: could not confirm the media viewer closed for image '{alt}'");
        }
        match found {
            Some(image) => Self::apply_full_size_image(preview.clone(), image),
            None => preview.clone(),
        }
    }

    /// One-shot viewer pass over the settled preview media: for each fresh
    /// image, fetch its full-size version through the viewer. Runs once per
    /// turn, after `reply_media` settles — never inside the polling loop.
    /// Best-effort: any failure keeps the preview and never loses the text.
    async fn capture_full_size_media(
        &self,
        reply_selector: &str,
        before_media: &HashSet<String>,
        previews: Vec<MediaItem>,
    ) -> Vec<MediaItem> {
        let mut upgraded = Vec::with_capacity(previews.len());
        let mut seen_titles: Vec<Option<String>> = Vec::new();
        for preview in previews {
            if preview.media_type == "image" && !preview.data_url.is_empty() {
                // Same-title images upgrade in order: the occurrence counts
                // earlier previews sharing this title.
                let occurrence = seen_titles
                    .iter()
                    .filter(|title| **title == preview.alt)
                    .count();
                seen_titles.push(preview.alt.clone());
                upgraded.push(
                    self.fetch_full_size_image(reply_selector, before_media, &preview, occurrence)
                        .await,
                );
            } else {
                upgraded.push(preview);
            }
        }
        upgraded
    }

    /// One-shot audio pass over the fresh audio players: press Play on
    /// each, capture the blob the player creates, then stop playback. Runs
    /// once per turn, after `capture_full_size_media` — never inside the
    /// polling loop. Best-effort: a missing blob (or a player that streams
    /// without one) keeps the text reply, and a warning is logged when
    /// stopping cannot be confirmed.
    async fn capture_reply_audio(
        &self,
        reply_selector: &str,
        before_media: &HashSet<String>,
        mut media: Vec<MediaItem>,
    ) -> Vec<MediaItem> {
        let selector_json = serde_json::to_string(reply_selector).unwrap();
        let known_json = serde_json::to_string(&before_media.iter().collect::<Vec<_>>()).unwrap();
        let expression = format!("({AUDIO_CAPTURE_JAVASCRIPT})({selector_json}, {known_json})");
        match self.evaluate_json::<CapturedAudio>(expression).await {
            Some(captured) => {
                if !captured.all_stopped {
                    eprintln!("audio: could not confirm every audio player stopped after capture");
                }
                media.extend(captured.items);
            }
            None => {
                eprintln!("audio: could not parse audio capture result");
            }
        }
        media
    }

    /// Store settled media bytes as files under the account Media directory.
    /// Each item keeps its inline data URL when storage fails, so a disk
    /// problem never loses the reply media.
    fn store_media_files(&self, media: Vec<MediaItem>) -> Vec<MediaItem> {
        let Some(profile_relative) = crate::media::profile_directory_relative(
            &self.base_dir,
            &self.configuration.profile_dir,
        ) else {
            return media;
        };
        let media_directory = self
            .configuration
            .profile_dir
            .join(crate::media::MEDIA_DIRECTORY_NAME);
        media
            .into_iter()
            .map(|mut item| {
                if item.data_url.is_empty() {
                    return item;
                }
                match crate::media::store_media_item_as_file(
                    &media_directory,
                    &profile_relative,
                    &item.data_url,
                ) {
                    Some(reference) => {
                        item.file = Some(reference);
                        item.data_url.clear();
                        item
                    }
                    None => {
                        eprintln!(
                            "media: could not store media item as a file, keeping inline data URL"
                        );
                        item
                    }
                }
            })
            .collect()
    }

    /// Put user files into the composer's hidden file input. Returns how
    /// many files landed there.
    async fn attach_files(&self, attachments: &[Attachment]) -> Result<usize, BrowserError> {
        let files_json = serde_json::to_string(attachments).unwrap();
        let js = format!("({ATTACH_FILES_JAVASCRIPT})({files_json})");
        let params = EvaluateParams::builder()
            .expression(js)
            .await_promise(true)
            .return_by_value(true)
            .build()
            .map_err(|error| {
                BrowserError::Upstream(format!("attach_files: bad params: {error}"))
            })?;
        let response = self
            .page()?
            .evaluate(params)
            .await
            .map_err(|error| BrowserError::Upstream(format!("attach_files error: {error}")))?;
        let out = response
            .into_value::<AttachResult>()
            .unwrap_or(AttachResult {
                attached: 0,
                error: Some("unparseable attach result".to_string()),
                dbg: None,
            });
        if let Some(error) = out.error {
            return Err(BrowserError::Upstream(format!("attach_files: {error}")));
        }
        if out.attached == 0 {
            eprintln!(
                "attach_files: input accepted nothing (dbg={})",
                out.dbg.as_deref().unwrap_or("?")
            );
        }
        Ok(out.attached)
    }

    /// Wait until the page looks idle: no busy (stop) indicator and the
    /// assistant texts unchanged across two polls (500ms apart), up to 10s.
    /// This is the stale-reply mitigation: without it, a `before` snapshot
    /// taken while an older reply is still rendering lets that reply's
    /// final text be mistaken for the fresh reply of the next turn.
    async fn wait_for_quiescent(&self, reply_selector: &str, busy_selector: &str) {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut prev: Option<Vec<String>> = None;
        let mut stable_polls = 0;
        loop {
            let busy = self.count_selector(busy_selector).await.unwrap_or(0) > 0;
            let texts = self.reply_texts(reply_selector).await.unwrap_or_default();
            if !busy {
                if prev.as_ref() == Some(&texts) {
                    stable_polls += 1;
                    if stable_polls >= 2 {
                        return;
                    }
                } else {
                    stable_polls = 0;
                }
            } else {
                stable_polls = 0;
            }
            prev = Some(texts);
            if Instant::now() >= deadline {
                return;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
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
    ) -> Result<String, BrowserError> {
        let states = self.reply_states(reply_selector).await?;
        Ok(Self::combine_fresh_replies(states, prompt))
    }

    /// Join every fresh assistant bubble of this turn into one reply,
    /// separated by a blank line. muse.ai sometimes answers one question
    /// with two (or more) separate bubbles; taking only the last one
    /// silently dropped the first (observed live: "kamu bisa apa?"
    /// answered in two bubbles, the bridge showed only the second).
    /// One bubble behaves exactly as before.
    fn combine_fresh_replies(states: Vec<ReplyState>, prompt: &str) -> String {
        // Only messages after the last user message belong to this turn.
        // An older reply that finishes rendering late sits before it and
        // is ignored. NOTE: do NOT also filter on a `before` text set —
        // a legitimate reply often repeats an earlier reply's exact text
        // ("OK", "Ini dia gambarnya."), and the set would exclude the
        // new reply forever (observed live: 504 on both text and image).
        let fresh: Vec<String> = states
            .into_iter()
            .filter(|state| state.after_last_user)
            .map(|state| state.text)
            .filter(|text| !text.is_empty() && !Self::is_echo(text, prompt))
            .collect();
        fresh.join("\n\n")
    }

    async fn wait_for_url_change(&self, before: &str, reply_selector: &str, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            let moved = self
                .page_url()
                .await
                .map(|url| url.trim_end_matches('/') != before)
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
        selectors: &BTreeMap<String, String>,
    ) -> Result<(), BrowserError> {
        let entry = self.store.get(project);
        let input_selector = selectors.get("input").map(String::as_str).unwrap_or("");
        let reply_selector = selectors.get("reply").map(String::as_str).unwrap_or("");
        let new_chat_selector = selectors.get("new_chat").map(String::as_str).unwrap_or("");

        if let Some(url) = entry.as_ref().and_then(|entry| entry.url.as_ref()) {
            let current_url = self.page_url().await?;
            if self.current.as_deref() != Some(project)
                || current_url.trim_end_matches('/') != url.trim_end_matches('/')
            {
                self.page()?.goto(url).await.map_err(|error| {
                    BrowserError::Upstream(format!("goto {url} failed: {error}"))
                })?;
            }
        } else if self.current.as_deref() != Some(project) {
            let before = self.page_url().await?;
            let before_trimmed = before.trim_end_matches('/').to_string();

            // Wait up to 5s for new_chat button to appear; if not, try opening the chat switcher popover.
            let btn_deadline = Instant::now() + Duration::from_secs(5);
            let mut found_btn = false;
            while Instant::now() < btn_deadline {
                if self.count_selector(new_chat_selector).await.unwrap_or(0) > 0 {
                    found_btn = true;
                    break;
                }
                tokio::time::sleep(Duration::from_millis(300)).await;
            }

            if !found_btn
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
                    let pop_deadline = Instant::now() + Duration::from_secs(2);
                    while Instant::now() < pop_deadline {
                        if self.count_selector(new_chat_selector).await.unwrap_or(0) > 0 {
                            found_btn = true;
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(200)).await;
                    }
                }
            }

            if found_btn {
                if let Ok(el) = self.page()?.find_element(new_chat_selector).await {
                    let _ = el.click().await;
                }
                self.wait_for_url_change(&before_trimmed, reply_selector, Duration::from_secs(10))
                    .await;
            } else {
                let clicked_fallback = self
                    .page()?
                    .evaluate(format!("({CLICK_NEW_CHAT_FALLBACK_JAVASCRIPT})()"))
                    .await
                    .ok()
                    .and_then(|value| value.into_value::<bool>().ok())
                    .unwrap_or(false);
                if clicked_fallback {
                    self.wait_for_url_change(
                        &before_trimmed,
                        reply_selector,
                        Duration::from_secs(10),
                    )
                    .await;
                } else if project != DEFAULT_PROJECT {
                    self.page()?
                        .goto(&self.configuration.chat_url)
                        .await
                        .map_err(|error| {
                            BrowserError::Upstream(format!(
                                "goto {} failed: {error}",
                                self.configuration.chat_url
                            ))
                        })?;
                    self.wait_for_url_change(
                        &before_trimmed,
                        reply_selector,
                        Duration::from_secs(10),
                    )
                    .await;
                }
            }

            let owned: HashSet<String> = self
                .store
                .all()
                .into_iter()
                .filter(|other_project| other_project.id != project)
                .filter_map(|other_project| {
                    other_project
                        .entry
                        .url
                        .map(|url| url.trim_end_matches('/').to_string())
                })
                .collect();
            let now = self.page_url().await?;
            let now_trimmed = now.trim_end_matches('/');
            let reply_count = self.count_selector(reply_selector).await.unwrap_or(0);
            let blocked =
                owned.contains(now_trimmed) || (project != DEFAULT_PROJECT && reply_count > 0);
            if blocked {
                return Err(BrowserError::Upstream(format!(
                    "could not open a new side chat for project '{project}': muse.ai is still on \
an existing conversation ({now_trimmed}). Check the new_chat selector on the Config page and run Probe."
                )));
            }
        }

        self.wait_for_input(input_selector).await?;
        self.current = Some(project.to_string());
        Ok(())
    }

    async fn remember_chat(&mut self, project: &str) {
        if self
            .store
            .get(project)
            .and_then(|entry| entry.url)
            .is_some()
        {
            return;
        }
        let Ok(raw_url) = self.page_url().await else {
            return;
        };
        let url = raw_url.trim_end_matches('/').to_string();
        let base = self.configuration.chat_url.trim_end_matches('/');
        let taken = self.store.all().into_iter().any(|other_project| {
            other_project.id != project
                && other_project
                    .entry
                    .url
                    .as_deref()
                    .map(|other_url| other_url.trim_end_matches('/') == url)
                    .unwrap_or(false)
        });
        if url == base || taken {
            self.isolation_warning = Some(format!(
                "Project '{project}' is still sharing a chat: muse.ai did not give it its own URL. \
Check the new_chat selector on the Config page, then probe."
            ));
            return;
        }
        self.store.set_url(project, &url, &self.account_id);
        self.isolation_warning = None;
    }

    /// Same as `ask`, but the combined fresh reply text is also sent on
    /// `progress` (full text so far, whenever it changes) while muse.ai
    /// types, so the caller can stream it live. Sends are best effort:
    /// a dropped snapshot is harmless because the settled full text is
    /// returned as the final reply.
    pub async fn ask_with_progress(
        &mut self,
        prompt: &str,
        project: &str,
        attachments: &[Attachment],
        progress: Option<mpsc::Sender<String>>,
    ) -> Result<AskReply, BrowserError> {
        let selectors = self.selectors().await;
        self.open_chat_for(project, &selectors).await?;

        let input_selector = selectors.get("input").map(String::as_str).unwrap_or("");
        let send_selector = selectors.get("send").map(String::as_str).unwrap_or("");
        let reply_selector = selectors.get("reply").map(String::as_str).unwrap_or("");
        let busy_selector = selectors.get("busy").map(String::as_str).unwrap_or("");

        // Stale-reply mitigation: wait for the page to settle before
        // snapshotting, so an older reply cannot be mistaken for fresh.
        self.wait_for_quiescent(reply_selector, busy_selector).await;

        let before_media: HashSet<String> = self.known_media_srcs(reply_selector).await;

        // Attach user files to the hidden file input BEFORE typing the
        // prompt, so muse.ai receives them with this turn.
        if !attachments.is_empty() {
            let attached = self.attach_files(attachments).await?;
            if attached == 0 {
                return Err(BrowserError::Upstream(
                    "Could not attach files: muse.ai file input did not accept them".to_string(),
                ));
            }
        }

        // Fill input via JS (fast, preserves newlines)
        let selector_json = serde_json::to_string(input_selector).unwrap();
        let text_json = serde_json::to_string(prompt).unwrap();
        let fill_js = format!("({FILL_INPUT_JAVASCRIPT})({selector_json}, {text_json})");
        let filled = self
            .page()?
            .evaluate(fill_js)
            .await
            .map_err(|error| BrowserError::Upstream(format!("fill input failed: {error}")))?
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
            .find_elements(send_selector)
            .await
            .unwrap_or_default();
        if let Some(last_send) = send_els.into_iter().last() {
            last_send
                .click()
                .await
                .map_err(|error| BrowserError::Upstream(format!("send click failed: {error}")))?;
        } else {
            let input_els = self
                .page()?
                .find_elements(input_selector)
                .await
                .map_err(|error| BrowserError::Upstream(format!("find input failed: {error}")))?;
            if let Some(last_input) = input_els.into_iter().last() {
                last_input.press_key("Enter").await.map_err(|error| {
                    BrowserError::Upstream(format!("Enter key failed: {error}"))
                })?;
            }
        }

        let deadline = Instant::now() + Duration::from_secs_f64(self.configuration.reply_timeout);
        while self.fresh_reply(reply_selector, prompt).await?.is_empty() {
            if Instant::now() >= deadline {
                let url = self.page_url().await.unwrap_or_default();
                let count = self.count_selector(reply_selector).await.unwrap_or(0);
                return Err(BrowserError::Timeout(format!(
                    "muse.ai did not start a reply in time (page {url}, {count} assistant messages on screen)"
                )));
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }

        let settle = Duration::from_secs_f64(self.configuration.settle_seconds);
        let mut last = String::new();
        let mut stable_since = Instant::now();
        loop {
            tokio::time::sleep(Duration::from_millis(500)).await;
            let current = self.fresh_reply(reply_selector, prompt).await?;
            let busy = self.count_selector(busy_selector).await.unwrap_or(0) > 0;
            let now = Instant::now();
            if current != last {
                last = current;
                stable_since = now;
                if let Some(progress_sender) = &progress {
                    // Best effort: never stall the browser loop on a slow
                    // consumer; the settled full text is returned anyway.
                    let _ = progress_sender.try_send(last.clone());
                }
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

        // Media only exists as blob: URLs in the page; fetch it in-page
        // right now, while the reply is still alive (reply_media polls
        // until the set is stable, so late or upgrading images are caught).
        // The viewer pass then upgrades each preview to its full-size
        // image, the audio pass presses Play on each fresh audio player
        // to capture the blob it creates, and the bytes are stored as
        // files under the account Media directory instead of inline base64.
        let media = self.reply_media(reply_selector, &before_media).await;
        let media = self
            .capture_full_size_media(reply_selector, &before_media, media)
            .await;
        let media = self
            .capture_reply_audio(reply_selector, &before_media, media)
            .await;
        let media = self.store_media_files(media);

        Ok(AskReply { text: last, media })
    }

    pub async fn inspect(&self) -> Result<ProbeReport, BrowserError> {
        let html_path = self.base_dir.join("probe.html");
        let content = self.page()?.content().await.map_err(|error| {
            BrowserError::Upstream(format!("Failed to read page HTML: {error}"))
        })?;
        fs::write(&html_path, content).map_err(|error| {
            BrowserError::Upstream(format!("Failed to write probe.html: {error}"))
        })?;

        let selectors = self.selectors().await;
        let mut counts = BTreeMap::new();
        for (name, selector) in &selectors {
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
                if let Some(new_chat_selector) = selectors.get("new_chat") {
                    counts.insert(
                        "new_chat".to_string(),
                        self.count_selector(new_chat_selector).await.unwrap_or(0),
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

    /// Screenshot the live page as a JPEG (quality 60, viewport-sized).
    /// Runs on the worker's own page only; callers must go through the
    /// worker job channel so this never runs concurrently with `ask`.
    pub async fn screenshot(&self) -> Result<Vec<u8>, BrowserError> {
        let bytes = self
            .page()?
            .screenshot(
                ScreenshotParams::builder()
                    .format(CaptureScreenshotFormat::Jpeg)
                    .quality(60)
                    .build(),
            )
            .await
            .map_err(|error| BrowserError::Upstream(format!("screenshot failed: {error}")))?;
        Ok(bytes)
    }
}

enum Job {
    Ask {
        prompt: String,
        project: String,
        attachments: Vec<Attachment>,
        sender: oneshot::Sender<Result<AskReply, BrowserError>>,
        progress: Option<mpsc::Sender<String>>,
    },
    Inspect {
        sender: oneshot::Sender<Result<ProbeReport, BrowserError>>,
    },
    Screenshot {
        sender: oneshot::Sender<Result<Vec<u8>, BrowserError>>,
    },
    /// Restart the browser on another account's profile directory.
    Switch {
        account_id: String,
        profile_dir: PathBuf,
        sender: oneshot::Sender<Result<(), String>>,
    },
    Shutdown {
        sender: oneshot::Sender<()>,
    },
}

pub struct Worker {
    sender: mpsc::Sender<Job>,
    snapshot: Arc<RwLock<BrowserSnapshot>>,
    pending: Arc<AtomicUsize>,
    reply_timeout: Duration,
    ready_flag: Arc<AtomicBool>,
    /// True while the worker task is inside a chat turn (`ask`). A
    /// screenshot poll checks this first and answers Busy instead of
    /// queueing behind the reply.
    busy: Arc<AtomicBool>,
    /// True while an account switch is in progress (set by the caller,
    /// cleared by the worker task when the Switch job finishes). While
    /// set, `ask`/`inspect` answer Unavailable instead of queueing.
    switching: Arc<AtomicBool>,
}

impl Worker {
    pub async fn start(
        configuration: Config,
        store: Arc<ProjectStore>,
        base_dir: PathBuf,
        account_id: String,
    ) -> Self {
        let (sender, mut receiver) = mpsc::channel::<Job>(64);
        let snapshot = Arc::new(RwLock::new(BrowserSnapshot::default()));
        let pending = Arc::new(AtomicUsize::new(0));
        let ready_flag = Arc::new(AtomicBool::new(false));
        let busy = Arc::new(AtomicBool::new(false));
        let switching = Arc::new(AtomicBool::new(false));
        let reply_timeout = Duration::from_secs_f64(configuration.reply_timeout + 60.0);

        let snap_clone = Arc::clone(&snapshot);
        let pending_clone = Arc::clone(&pending);
        let ready_clone = Arc::clone(&ready_flag);
        let busy_clone = Arc::clone(&busy);
        let switching_clone = Arc::clone(&switching);
        let (init_sender, init_receiver) = oneshot::channel::<()>();

        tokio::spawn(async move {
            let mut browser = MuseBrowser::new(configuration, store, base_dir);
            browser.account_id = account_id;
            if let Err(error) = browser.open(None).await {
                let mut guard = snap_clone.write().await;
                guard.ready = true;
                guard.start_error = Some(error);
                ready_clone.store(true, Ordering::SeqCst);
                let _ = init_sender.send(());
                while let Some(job) = receiver.recv().await {
                    pending_clone.fetch_sub(1, Ordering::SeqCst);
                    let message = "Browser is not running. Run 'login' first.".to_string();
                    match job {
                        Job::Ask { sender, .. } => {
                            let _ = sender.send(Err(BrowserError::Unavailable(message)));
                        }
                        Job::Inspect { sender } => {
                            let _ = sender.send(Err(BrowserError::Unavailable(message)));
                        }
                        Job::Screenshot { sender } => {
                            let _ = sender.send(Err(BrowserError::Unavailable(message)));
                        }
                        Job::Switch { sender, .. } => {
                            switching_clone.store(false, Ordering::SeqCst);
                            let _ = sender.send(Err(
                                "Browser is not running. Run 'login' first.".to_string()
                            ));
                        }
                        Job::Shutdown { sender } => {
                            let _ = sender.send(());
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
            let _ = init_sender.send(());

            while let Some(job) = receiver.recv().await {
                pending_clone.fetch_sub(1, Ordering::SeqCst);
                match job {
                    Job::Ask {
                        prompt,
                        project,
                        attachments,
                        sender,
                        progress,
                    } => {
                        busy_clone.store(true, Ordering::SeqCst);
                        let response = browser
                            .ask_with_progress(&prompt, &project, &attachments, progress)
                            .await;
                        busy_clone.store(false, Ordering::SeqCst);
                        let mut guard = snap_clone.write().await;
                        guard.current_project = browser.current.clone();
                        guard.isolation_warning = browser.isolation_warning.clone();
                        drop(guard);
                        let _ = sender.send(response);
                    }
                    Job::Inspect { sender } => {
                        let response = browser.inspect().await;
                        let _ = sender.send(response);
                    }
                    Job::Screenshot { sender } => {
                        let response = browser.screenshot().await;
                        let _ = sender.send(response);
                    }
                    Job::Switch {
                        account_id,
                        profile_dir,
                        sender,
                    } => {
                        {
                            let mut guard = snap_clone.write().await;
                            guard.switching = true;
                            guard.ready = false;
                        }
                        let old_dir = browser.configuration.profile_dir.clone();
                        let old_account = browser.account_id.clone();
                        let response = match browser.reopen(profile_dir, account_id).await {
                            Ok(()) => Ok(()),
                            Err(error) => {
                                // The old browser is already closed; try to
                                // come back on the previous profile so the
                                // server is not left browserless. The
                                // switch still reports the original failure.
                                eprintln!(
                                    "Account switch failed ({error}); reopening previous profile..."
                                );
                                match browser.reopen(old_dir, old_account).await {
                                    Ok(()) => Err(format!(
                                        "{error} (browser kept running on the previous account)"
                                    )),
                                    Err(back_err) => {
                                        eprintln!("Could not reopen previous profile: {back_err}");
                                        Err(error)
                                    }
                                }
                            }
                        };
                        {
                            let mut guard = snap_clone.write().await;
                            guard.switching = false;
                            guard.ready = true;
                            guard.current_project = None;
                            // Only report a start error when the browser is
                            // actually down; a failed switch that fell back
                            // to the previous profile is still usable.
                            guard.start_error = if browser.page.is_some() {
                                None
                            } else {
                                response.clone().err()
                            };
                            if response.is_ok() {
                                guard.isolation_warning = None;
                            }
                        }
                        switching_clone.store(false, Ordering::SeqCst);
                        let _ = sender.send(response);
                    }
                    Job::Shutdown { sender } => {
                        browser.close().await;
                        let _ = sender.send(());
                        return;
                    }
                }
            }

            browser.close().await;
        });

        let _ = tokio::time::timeout(Duration::from_secs(120), init_receiver).await;

        Self {
            sender,
            snapshot,
            pending,
            reply_timeout,
            ready_flag,
            busy,
            switching,
        }
    }

    pub async fn start_error(&self) -> Option<String> {
        self.snapshot.read().await.start_error.clone()
    }

    pub async fn shutdown(&self) {
        let (sender, receiver) = oneshot::channel();
        if self.sender.send(Job::Shutdown { sender }).await.is_ok() {
            let _ = tokio::time::timeout(Duration::from_secs(5), receiver).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_item_json_shape_matches_api_contract() {
        let item = MediaItem {
            media_type: "image".to_string(),
            data_url: "data:image/png;base64,iVBORw0KGgo=".to_string(),
            file: None,
            alt: Some("kucing oranye".to_string()),
        };
        let json = serde_json::to_value(&item).unwrap();
        assert_eq!(json["type"], "image");
        assert_eq!(json["data_url"], "data:image/png;base64,iVBORw0KGgo=");
        assert_eq!(json["alt"], "kucing oranye");
        assert!(json.get("file").is_none());
        // Round-trip from the shape the in-page JS returns (alt absent).
        let back: MediaItem =
            serde_json::from_str(r#"{"type":"audio","data_url":"data:audio/mp3;base64,AAA="}"#)
                .unwrap();
        assert_eq!(back.media_type, "audio");
        assert_eq!(back.alt, None);
        assert_eq!(back.file, None);
    }

    #[test]
    fn media_item_with_file_reference_omits_the_inline_data_url() {
        let item = MediaItem {
            media_type: "image".to_string(),
            data_url: String::new(),
            file: Some("profiles/tes/Media/abc123.webp".to_string()),
            alt: Some("nenek membawa kayu".to_string()),
        };
        let json = serde_json::to_value(&item).unwrap();
        assert_eq!(json["file"], "profiles/tes/Media/abc123.webp");
        assert!(json.get("data_url").is_none());
        // Legacy rows (data URL only) still parse, with no file.
        let legacy: MediaItem = serde_json::from_str(
            r#"{"type":"image","data_url":"data:image/png;base64,AAA=","alt":"lama"}"#,
        )
        .unwrap();
        assert_eq!(legacy.data_url, "data:image/png;base64,AAA=");
        assert_eq!(legacy.file, None);
    }

    fn preview_media_item(data_url: &str) -> MediaItem {
        MediaItem {
            media_type: "image".to_string(),
            data_url: data_url.to_string(),
            file: None,
            alt: Some("nenek membawa kayu".to_string()),
        }
    }

    fn full_size_image(data_url: Option<&str>, byte_size: usize) -> FullSizeImage {
        FullSizeImage {
            data_url: data_url.map(str::to_string),
            byte_size,
            viewer_src: None,
            preview_src: None,
        }
    }

    #[test]
    fn full_size_image_replaces_the_preview_only_when_strictly_larger() {
        let preview = preview_media_item("data:image/png;base64,AAA=");
        let larger = MuseBrowser::apply_full_size_image(
            preview.clone(),
            full_size_image(Some("data:image/png;base64,AAAAAA=="), 4),
        );
        assert_eq!(larger.data_url, "data:image/png;base64,AAAAAA==");
        // Same size: keep the preview.
        let same = MuseBrowser::apply_full_size_image(
            preview.clone(),
            full_size_image(Some("data:image/png;base64,BBBB"), 2),
        );
        assert_eq!(same.data_url, preview.data_url);
        // Smaller: keep the preview.
        let smaller = MuseBrowser::apply_full_size_image(
            preview.clone(),
            full_size_image(Some("data:image/png;base64,AA=="), 1),
        );
        assert_eq!(smaller.data_url, preview.data_url);
        // No viewer image: keep the preview.
        let missing = MuseBrowser::apply_full_size_image(preview.clone(), full_size_image(None, 0));
        assert_eq!(missing.data_url, preview.data_url);
    }

    #[test]
    fn captured_audio_parses_items_and_stop_flag() {
        let captured: CapturedAudio = serde_json::from_str(
            r#"{"items":[{"type":"audio","data_url":"data:audio/mpeg;base64,AAA="}],"all_stopped":true}"#,
        )
        .unwrap();
        assert_eq!(captured.items.len(), 1);
        assert_eq!(captured.items[0].media_type, "audio");
        assert!(captured.all_stopped);
        let stopped_only: CapturedAudio =
            serde_json::from_str(r#"{"items":[],"all_stopped":false}"#).unwrap();
        assert!(stopped_only.items.is_empty());
        assert!(!stopped_only.all_stopped);
        // Missing fields default: no items, stopping unconfirmed.
        let empty: CapturedAudio = serde_json::from_str(r#"{}"#).unwrap();
        assert!(empty.items.is_empty());
        assert!(!empty.all_stopped);
    }

    #[test]
    fn busy_error_carries_its_message() {
        let error = BrowserError::Busy("Browser is busy with a chat request.".to_string());
        assert_eq!(error.to_string(), "Browser is busy with a chat request.");
    }

    #[tokio::test]
    async fn open_rejects_missing_browser_executable() {
        use tempfile::tempdir;

        let directory = tempdir().unwrap();
        let database = std::sync::Arc::new(
            crate::db::Database::open(&directory.path().join("bridge.db"), directory.path())
                .unwrap(),
        );
        let store = std::sync::Arc::new(crate::store::ProjectStore::new(std::sync::Arc::clone(
            &database,
        )));
        let configuration = crate::config::Config {
            bridge_key: "test-key".to_string(),
            host: "127.0.0.1".to_string(),
            port: 8787,
            chat_url: "https://muse.ai/".to_string(),
            profile_dir: directory.path().join("profile"),
            browser_path: Some(directory.path().join("tidak-ada").join("chrome.exe")),
            headless: true,
            reply_timeout: 10.0,
            settle_seconds: 1.0,
            model_name: "muse".to_string(),
            selectors: std::sync::Arc::new(tokio::sync::RwLock::new(
                crate::config::default_selectors(),
            )),
            files_root: String::new(),
            file_operations: std::collections::BTreeSet::new(),
            maximum_tool_steps: 8,
        };
        let mut browser = MuseBrowser::new(configuration, store, directory.path().to_path_buf());
        let error = browser.open(None).await.unwrap_err();
        assert!(
            error.contains("Browser executable not found"),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn ask_reply_defaults_to_text_only() {
        let reply = AskReply {
            text: "halo".to_string(),
            media: Vec::new(),
        };
        assert_eq!(reply.text, "halo");
        assert!(reply.media.is_empty());
    }

    fn reply_state(text: &str, after_last_user: bool) -> ReplyState {
        ReplyState {
            text: text.to_string(),
            after_last_user,
        }
    }

    #[test]
    fn two_fresh_bubbles_join_with_a_blank_line() {
        let states = vec![
            reply_state("jawaban lama", false),
            reply_state("Banyak hal, terutama buat kerjaan coding kamu.", true),
            reply_state("", true),
            reply_state(
                "Selain itu aku juga bisa baca dan ringkas Gmail kamu.",
                true,
            ),
        ];
        assert_eq!(
            MuseBrowser::combine_fresh_replies(states, "kamu bisa apa?"),
            "Banyak hal, terutama buat kerjaan coding kamu.\n\nSelain itu aku juga bisa baca dan ringkas Gmail kamu."
        );
    }

    #[test]
    fn single_fresh_bubble_is_returned_unchanged() {
        let states = vec![reply_state("Hai! Po di sini.", true)];
        assert_eq!(
            MuseBrowser::combine_fresh_replies(states, "hai"),
            "Hai! Po di sini."
        );
    }

    #[test]
    fn echo_bubbles_are_still_dropped() {
        let states = vec![
            reply_state("kamu bisa apa?", true),
            reply_state("Bisa banyak hal.", true),
        ];
        assert_eq!(
            MuseBrowser::combine_fresh_replies(states, "kamu bisa apa?"),
            "Bisa banyak hal."
        );
        let echo_only = vec![reply_state("[Project tools] something", true)];
        assert_eq!(MuseBrowser::combine_fresh_replies(echo_only, "hai"), "");
        let empty: Vec<ReplyState> = Vec::new();
        assert_eq!(MuseBrowser::combine_fresh_replies(empty, "hai"), "");
    }
}

impl Worker {
    /// Queue one chat turn on the single browser worker, optionally
    /// streaming live partial reply text on `progress`.
    fn submit_ask(
        &self,
        prompt: String,
        project: String,
        attachments: Vec<Attachment>,
        progress: Option<mpsc::Sender<String>>,
    ) -> BoxFuture<'_, Result<AskReply, BrowserError>> {
        Box::pin(async move {
            if !self.ready_flag.load(Ordering::SeqCst) {
                return Err(BrowserError::Unavailable(
                    "Browser is still starting.".to_string(),
                ));
            }
            if self.switching.load(Ordering::SeqCst) {
                return Err(BrowserError::Unavailable(
                    "Browser is switching accounts, please retry in a moment.".to_string(),
                ));
            }
            let (sender, receiver) = oneshot::channel();
            self.pending.fetch_add(1, Ordering::SeqCst);
            if self
                .sender
                .send(Job::Ask {
                    prompt,
                    project,
                    attachments,
                    sender,
                    progress,
                })
                .await
                .is_err()
            {
                self.pending.fetch_sub(1, Ordering::SeqCst);
                return Err(BrowserError::Unavailable(
                    "Browser worker stopped.".to_string(),
                ));
            }
            match tokio::time::timeout(self.reply_timeout, receiver).await {
                Ok(Ok(response)) => response,
                Ok(Err(_)) => Err(BrowserError::Upstream(
                    "Browser worker dropped request.".to_string(),
                )),
                Err(_) => Err(BrowserError::Timeout("request timed out".to_string())),
            }
        })
    }
}

impl BrowserClient for Worker {
    fn ask(
        &self,
        prompt: String,
        project: String,
        attachments: Vec<Attachment>,
    ) -> BoxFuture<'_, Result<AskReply, BrowserError>> {
        self.submit_ask(prompt, project, attachments, None)
    }

    fn ask_with_progress(
        &self,
        prompt: String,
        project: String,
        attachments: Vec<Attachment>,
        progress: Option<mpsc::Sender<String>>,
    ) -> BoxFuture<'_, Result<AskReply, BrowserError>> {
        self.submit_ask(prompt, project, attachments, progress)
    }

    fn inspect(&self) -> BoxFuture<'_, Result<ProbeReport, BrowserError>> {
        Box::pin(async move {
            if self.switching.load(Ordering::SeqCst) {
                return Err(BrowserError::Unavailable(
                    "Browser is switching accounts, please retry in a moment.".to_string(),
                ));
            }
            let (sender, receiver) = oneshot::channel();
            self.pending.fetch_add(1, Ordering::SeqCst);
            if self.sender.send(Job::Inspect { sender }).await.is_err() {
                self.pending.fetch_sub(1, Ordering::SeqCst);
                return Err(BrowserError::Unavailable(
                    "Browser worker stopped.".to_string(),
                ));
            }
            match tokio::time::timeout(self.reply_timeout, receiver).await {
                Ok(Ok(response)) => response,
                Ok(Err(_)) => Err(BrowserError::Upstream(
                    "Browser worker dropped probe.".to_string(),
                )),
                Err(_) => Err(BrowserError::Timeout("probe timed out".to_string())),
            }
        })
    }

    fn screenshot(&self) -> BoxFuture<'_, Result<Vec<u8>, BrowserError>> {
        Box::pin(async move {
            // Fast path: never queue a capture behind (or during) a chat
            // turn. A monitor poll that arrives while the worker is busy
            // answers Busy at once; the UI keeps showing the last frame.
            // `pending` covers a chat job sent but not yet dequeued, when
            // `busy` has not been set yet.
            if self.switching.load(Ordering::SeqCst) {
                return Err(BrowserError::Busy(
                    "Browser is switching accounts.".to_string(),
                ));
            }
            if self.busy.load(Ordering::SeqCst) || self.pending.load(Ordering::SeqCst) > 0 {
                return Err(BrowserError::Busy(
                    "Browser is busy with a chat request.".to_string(),
                ));
            }
            let (sender, receiver) = oneshot::channel();
            self.pending.fetch_add(1, Ordering::SeqCst);
            if self.sender.send(Job::Screenshot { sender }).await.is_err() {
                self.pending.fetch_sub(1, Ordering::SeqCst);
                return Err(BrowserError::Unavailable(
                    "Browser worker stopped.".to_string(),
                ));
            }
            // Short timeout on purpose: if a chat turn slipped in between
            // the check above and the send, this job waits in the channel
            // until the turn ends — answer Busy-ish instead of hanging the
            // poll for the whole reply.
            match tokio::time::timeout(Duration::from_secs(15), receiver).await {
                Ok(Ok(response)) => response,
                Ok(Err(_)) => Err(BrowserError::Upstream(
                    "Browser worker dropped screenshot.".to_string(),
                )),
                Err(_) => Err(BrowserError::Timeout("screenshot timed out".to_string())),
            }
        })
    }

    fn switch_account(
        &self,
        account_id: &str,
        profile_dir: PathBuf,
    ) -> BoxFuture<'_, Result<(), String>> {
        // Own the id first: the returned future may only borrow `self`,
        // not the caller's `&str`.
        let account_id = account_id.to_string();
        Box::pin(async move {
            if self.switching.swap(true, Ordering::SeqCst) {
                return Err("An account switch is already in progress.".to_string());
            }
            let (sender, receiver) = oneshot::channel();
            self.pending.fetch_add(1, Ordering::SeqCst);
            if self
                .sender
                .send(Job::Switch {
                    account_id,
                    profile_dir,
                    sender,
                })
                .await
                .is_err()
            {
                self.pending.fetch_sub(1, Ordering::SeqCst);
                self.switching.store(false, Ordering::SeqCst);
                return Err("Browser worker stopped.".to_string());
            }
            // The switch job queues behind a running ask in the worker,
            // so the wait must cover a full ask (up to `reply_timeout`)
            // plus the browser restart — otherwise a long reply makes
            // the switch look failed while it is still legitimately
            // queued behind the turn.
            let switch_timeout = self.reply_timeout + Duration::from_secs(120);
            match tokio::time::timeout(switch_timeout, receiver).await {
                Ok(Ok(response)) => response,
                Ok(Err(_)) => {
                    // The worker dropped the request; nothing will clear
                    // the flag for us.
                    self.switching.store(false, Ordering::SeqCst);
                    Err("Browser worker dropped the switch request.".to_string())
                }
                // The worker clears `switching` when the job finishes; the
                // switch may still complete after this timeout.
                Err(_) => Err(format!(
                    "Timed out switching accounts ({}s). The switch may still finish; check /api/status.",
                    switch_timeout.as_secs()
                )),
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
