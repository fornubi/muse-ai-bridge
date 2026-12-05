import type { FileUIPart, UIMessage } from 'ai'
import { getTextFromMessage } from '@nuxt/ui/utils/ai'
import { LazyModalConfirm } from '#components'

export const PROJECT_RE = /^[A-Za-z0-9_.-]{1,64}$/

/// A muse.ai thread UUID, as used in chat page URLs (`/chat/<uuid>`).
export const THREAD_UUID_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i

/// Extract the thread UUID from a stored muse.ai thread URL
/// (`https://muse.ai/thread/<uuid>`), or null when there is none.
export function threadUuidOf(url?: string): string | null {
  if (!url) return null
  const m = /\/thread\/([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})/i.exec(url)
  return m?.[1]?.toLowerCase() ?? null
}

/// Chat page URL for a project: the thread UUID when its thread URL is
/// known, otherwise the project id (fallback until the first reply
/// records the thread URL).
export function chatUrlFor(p: BridgeProject): string {
  const uuid = threadUuidOf(p.url)
  return uuid ? `/chat/${uuid}` : `/chat/${p.id}`
}

const KEY_STORE = 'muse-bridge-key'

export interface BridgeProject {
  id: string
  url?: string
  folder?: string
  updated?: string
}

export interface BridgeAccount {
  id: string
  name: string
  profile_dir: string
  active: boolean
  project_count: number
}

export interface BridgeAccounts {
  accounts: BridgeAccount[]
  active: string
  login_in_progress?: string | null
}

export interface BridgeStatus {
  browser_ready: boolean
  browser_error?: string | null
  switching: boolean
  active_account?: BridgeAccount | null
  queue_depth: number
  model: string
  chat_url: string
  headless: boolean
  current_project?: string | null
  file_ops: string[]
  files_root?: string | null
  isolation_warning?: string | null
  uptime_s: number
  requests_total: number
  errors_total: number
}

export interface BridgeLogEntry {
  time: string
  project: string
  status: number
  duration_milliseconds: number
  prompt_chars: number
  stream: boolean
}

export interface BridgeConfig {
  chat_url: string
  model_name: string
  reply_timeout: number
  settle_seconds: number
  headless: boolean
  browser_path: string
  selectors: Record<string, string>
  selector_names: string[]
  identity_instruction: string
  identity_instruction_default: string
}

export interface BridgeProbe {
  counts: Record<string, number>
  html_path: string
}

/// The quoted message of a reply, as stored in `chat_messages.reply_to`.
export interface BridgeReplyTo {
  role: 'user' | 'assistant'
  text: string
}

export type BridgeMessage = UIMessage & { createdAt?: string, replyTo?: BridgeReplyTo }

/// One media item from the bridge (`choices[0].message.media`): new rows
/// reference a stored file (`file`, served by `GET /api/media/...`);
/// old rows keep their inline data URL. Either form renders.
export interface BridgeMedia {
  type: 'image' | 'audio' | 'video'
  data_url?: string
  file?: string
  alt?: string
}

/// A user image picked in the prompt box, read as a data URL in the browser.
export interface BridgeAttachment {
  name: string
  mediaType: string
  dataUrl: string
}

/// What one `sendChatCompletion` call returns: reply text plus fresh media.
export interface BridgeReply {
  text: string
  media: BridgeMedia[]
}

/// One chat-history row from `GET /api/projects/{id}/messages`.
export interface BridgeHistoryMessage {
  id: number
  project_id: string
  thread_uuid?: string | null
  role: 'user' | 'assistant'
  content: string
  media?: BridgeMedia[]
  reply_to?: BridgeReplyTo | null
  created_at: string
}

/// Fetch the newest `limit` history rows for a project. The server returns
/// them in chronological order (oldest first).
export async function fetchProjectMessages(project: string, limit = 100): Promise<BridgeHistoryMessage[]> {
  const data = await bridgeFetch<{ project: string, thread_uuid: string | null, messages: BridgeHistoryMessage[] }>(`/api/projects/${encodeURIComponent(project)}/messages?limit=${limit}`)
  return data.messages ?? []
}

export function newBridgeMessage(role: 'user' | 'assistant', text: string): BridgeMessage {
  return {
    id: crypto.randomUUID(),
    role,
    parts: [{ type: 'text', text }],
    createdAt: new Date().toISOString()
  }
}

export function newBridgeMessageWithParts(role: 'user' | 'assistant', parts: UIMessage['parts']): BridgeMessage {
  return {
    id: crypto.randomUUID(),
    role,
    parts,
    createdAt: new Date().toISOString()
  }
}

function mediaTypeForExtension(ext: string): string {
  switch (ext) {
    case 'png': return 'image/png'
    case 'jpg': case 'jpeg': return 'image/jpeg'
    case 'webp': return 'image/webp'
    case 'gif': return 'image/gif'
    case 'avif': return 'image/avif'
    case 'bmp': return 'image/bmp'
    case 'svg': return 'image/svg+xml'
    case 'mp3': return 'audio/mpeg'
    case 'wav': return 'audio/wav'
    case 'ogg': return 'audio/ogg'
    case 'm4a': return 'audio/mp4'
    case 'mp4': return 'video/mp4'
    case 'webm': return 'video/webm'
    case 'mov': return 'video/quicktime'
    default: return 'application/octet-stream'
  }
}

function mediaTypeOf(item: BridgeMedia): string {
  if (item.data_url) {
    const m = /^data:([^;,]+)/.exec(item.data_url)
    if (m?.[1]) return m[1]
  }
  if (item.file) {
    const ext = item.file.split('.').pop()?.toLowerCase() ?? ''
    if (ext === 'webm') return item.type === 'audio' ? 'audio/webm' : 'video/webm'
    return mediaTypeForExtension(ext)
  }
  return item.type === 'image' ? 'image/png' : item.type === 'audio' ? 'audio/mpeg' : 'video/mp4'
}

/// Prefix marking a `FileUIPart` URL that is a stored media reference,
/// not a usable src: `MessageMedia` fetches it through `/api/media/`
/// and swaps in a blob URL. The pseudo-URL stays stable, so a live
/// message and its history twin still dedupe by parts.
export const MEDIA_URL_PREFIX = 'bridge-media:'

/// Map bridge media to standard `ai` file parts. File references become
/// a stable pseudo-URL (resolved by `MessageMedia`); data URLs pass
/// through as before. Items with neither are oversize placeholders the
/// server kept instead of silently dropping (see `omitted_reason`); they
/// render nothing.
export function bridgeMediaToParts(media: BridgeMedia[]): FileUIPart[] {
  return media.filter(media_item => media_item.data_url || media_item.file).map(media_item => ({
    type: 'file',
    mediaType: mediaTypeOf(media_item),
    url: media_item.file ? `${MEDIA_URL_PREFIX}${media_item.file}` : (media_item.data_url ?? ''),
    filename: media_item.alt
  }))
}

/// Fetch one stored media file as a blob URL. The key travels in the
/// `Authorization` header, never in the URL — raw fetch, not
/// `bridgeFetch`, which only parses JSON.
export async function fetchMediaObjectUrl(file: string): Promise<string> {
  const { key } = useBridgeKey()
  const path = file.split('/').map(segment => encodeURIComponent(segment)).join('/')
  const response = await fetch(`/api/media/${path}`, {
    headers: { Authorization: `Bearer ${key.value}` }
  })
  if (!response.ok) throw new Error(`Media tidak ditemukan (HTTP ${response.status})`)
  return URL.createObjectURL(await response.blob())
}

/// Map picked user attachments to standard `ai` file parts (for the local
/// echo of the user message; the same bytes go to the bridge as image_url
/// parts).
export function attachmentsToParts(attachments: BridgeAttachment[]): FileUIPart[] {
  return attachments.map(attachment => ({
    type: 'file',
    mediaType: attachment.mediaType,
    url: attachment.dataUrl,
    filename: attachment.name
  }))
}

export function useBridgeKey() {
  const key = useState<string>('bridge-key', () => '')

  function load() {
    if (import.meta.client) {
      try {
        key.value = localStorage.getItem(KEY_STORE) ?? ''
      } catch {
        // storage unavailable, keep the key in memory only
      }
    }
  }

  function save(value: string) {
    key.value = value.trim()
    if (import.meta.client) {
      try {
        localStorage.setItem(KEY_STORE, key.value)
      } catch {
        // storage unavailable, keep the key in memory only
      }
    }
  }

  return { key, load, save }
}

export async function bridgeFetch<T>(path: string, opts: { method?: string, body?: unknown, signal?: AbortSignal } = {}): Promise<T> {
  const { key } = useBridgeKey()
  const headers: Record<string, string> = { 'Content-Type': 'application/json' }
  if (key.value) {
    headers.Authorization = `Bearer ${key.value}`
  }
  const response = await fetch(path, {
    method: opts.method ?? 'GET',
    headers,
    body: opts.body !== undefined ? JSON.stringify(opts.body) : undefined,
    signal: opts.signal
  })
  let data: any = null
  try {
    data = await response.json()
  } catch {
    // non-JSON response, error message below falls back to the status
  }
  if (!response.ok) {
    const message = (data && data.error && data.error.message) ? data.error.message : `HTTP ${response.status}`
    const error = new Error(message) as Error & { status?: number }
    error.status = response.status
    throw error
  }
  return data as T
}

/// Compose a reply prompt: the quoted message as a `> ` blockquote,
/// then a blank line, then the actual text. The server strips the quote
/// block back out when recording history (see `strip_quote_prefix`).
export function composeQuotedText(quoted: BridgeReplyTo, text: string): string {
  const block = quoted.text.split('\n').map(line => `> ${line}`).join('\n')
  return `${block}\n\n${text}`
}

export async function sendChatCompletion(
  project: string,
  text: string,
  opts: { attachments?: BridgeAttachment[], signal?: AbortSignal, replyTo?: BridgeReplyTo } = {}
): Promise<BridgeReply> {
  const attachments = opts.attachments ?? []
  // Only the newest message is typed into muse.ai, so the quote context
  // travels inside the sent text; the server also stores it separately
  // (top-level `reply_to`) for the history header.
  const sendText = opts.replyTo ? composeQuotedText(opts.replyTo, text) : text
  const content: unknown[] = []
  if (sendText.trim()) {
    content.push({ type: 'text', text: sendText })
  }
  for (const a of attachments) {
    content.push({ type: 'image_url', image_url: { url: a.dataUrl } })
  }
  const data = await bridgeFetch<{ choices: { message: { content: string, media?: BridgeMedia[] } }[] }>('/ai/chat/completions', {
    method: 'POST',
    body: {
      project,
      messages: [{ role: 'user', content: attachments.length ? content : sendText }],
      ...(opts.replyTo ? { reply_to: opts.replyTo } : {})
    },
    signal: opts.signal
  })
  const message = data.choices[0]?.message
  return { text: message?.content ?? '', media: message?.media ?? [] }
}

/// One streamed chunk from `/ai/chat/completions` with `stream: true`.
interface BridgeStreamChunk {
  choices?: { delta?: { content?: string, media?: BridgeMedia[] }, finish_reason?: string | null }[]
  error?: { message?: string, type?: string }
}

/// Same as `sendChatCompletion`, but the reply streams live: partial
/// reply text arrives through `onPartial` while muse.ai is still
/// typing. Partials are deltas appended in order; the final chunk
/// carries the complete settled text (it replaces, not appends) plus
/// any fresh media, because the page text can be revised mid-stream.
export async function sendChatCompletionStream(
  project: string,
  text: string,
  opts: { attachments?: BridgeAttachment[], signal?: AbortSignal, replyTo?: BridgeReplyTo, onPartial?: (text: string) => void } = {}
): Promise<BridgeReply> {
  const attachments = opts.attachments ?? []
  const sendText = opts.replyTo ? composeQuotedText(opts.replyTo, text) : text
  const content: unknown[] = []
  if (sendText.trim()) {
    content.push({ type: 'text', text: sendText })
  }
  for (const a of attachments) {
    content.push({ type: 'image_url', image_url: { url: a.dataUrl } })
  }
  const { key } = useBridgeKey()
  const headers: Record<string, string> = { 'Content-Type': 'application/json' }
  if (key.value) {
    headers.Authorization = `Bearer ${key.value}`
  }
  const response = await fetch('/ai/chat/completions', {
    method: 'POST',
    headers,
    body: JSON.stringify({
      project,
      messages: [{ role: 'user', content: attachments.length ? content : sendText }],
      stream: true,
      ...(opts.replyTo ? { reply_to: opts.replyTo } : {})
    }),
    signal: opts.signal
  })
  if (!response.ok) {
    // Error JSON, same shape as bridgeFetch.
    let message = `HTTP ${response.status}`
    try {
      const data = await response.json()
      if (data?.error?.message) message = data.error.message
    } catch {
      // keep the status fallback
    }
    const error = new Error(message) as Error & { status?: number }
    error.status = response.status
    throw error
  }
  const reader = response.body?.getReader()
  if (!reader) throw new Error('Streaming tidak tersedia dari server')
  const decoder = new TextDecoder()
  let buffer = ''
  let accumulated = ''
  let final_text = ''
  let media: BridgeMedia[] = []
  let finished = false
  try {
    while (true) {
      const { done, value } = await reader.read()
      if (done) break
      buffer += decoder.decode(value, { stream: true })
      let boundary = buffer.indexOf('\n\n')
      while (boundary >= 0) {
        const event = buffer.slice(0, boundary)
        buffer = buffer.slice(boundary + 2)
        for (const line of event.split('\n')) {
          const line_text = line.startsWith('data:') ? line.slice(5).trimStart() : ''
          if (!line_text) continue
          if (line_text === '[DONE]') {
            finished = true
            break
          }
          const chunk = JSON.parse(line_text) as BridgeStreamChunk
          if (chunk.error) throw new Error(chunk.error.message || 'Streaming gagal')
          const choice = chunk.choices?.[0]
          if (!choice) continue
          if (choice.finish_reason === 'stop') {
            // Authoritative full text + media: replaces the accumulated text.
            if (choice.delta?.content !== undefined) final_text = choice.delta.content
            media = choice.delta?.media ?? []
            finished = true
          } else if (choice.delta?.content) {
            accumulated += choice.delta.content
            opts.onPartial?.(accumulated)
          }
        }
        if (finished) break
        boundary = buffer.indexOf('\n\n')
      }
      if (finished) break
    }
  } finally {
    try { reader.cancel() } catch {
      // already closed
    }
  }
  return { text: final_text || accumulated, media }
}

export function useBridgeProjects() {
  const projects = useState<BridgeProject[]>('bridge-projects', () => [])
  const current = useState<string | null>('bridge-current-project', () => null)

  async function refresh() {
    const data = await bridgeFetch<{ projects: BridgeProject[], current: string | null }>('/api/projects')
    projects.value = data.projects ?? []
    current.value = data.current ?? null
  }

  return { projects, current, refresh }
}

/// Derive a valid account id from a display name: lowercase, spaces
/// become `-`, anything outside `[a-z0-9._-]` is dropped, dots at the
/// ends are stripped (`.` / `..` would escape `profiles/`).
export function toAccountId(name: string): string {
  return name.toLowerCase().trim().replace(/\s+/g, '-').replace(/[^a-z0-9._-]/g, '').replace(/^\.+|\.+$/g, '').slice(0, 64)
}

export function useBridgeAccounts() {
  const accounts = useState<BridgeAccount[]>('bridge-accounts', () => [])
  const activeId = useState<string | null>('bridge-active-account', () => null)
  const switching = useState<boolean>('bridge-switching', () => false)
  const loginInProgress = useState<string | null>('bridge-login-in-progress', () => null)

  async function refresh() {
    const data = await bridgeFetch<BridgeAccounts>('/api/accounts')
    accounts.value = data.accounts ?? []
    activeId.value = data.active ?? null
    loginInProgress.value = data.login_in_progress ?? null
  }

  /// Restart the browser on another account's profile dir. Throws with
  /// the server's message on failure; the selector snaps back to the
  /// still-active account when the caller reloads.
  async function switchAccount(id: string): Promise<BridgeAccount> {
    switching.value = true
    try {
      const data = await bridgeFetch<{ account: BridgeAccount }>(`/api/accounts/${encodeURIComponent(id)}/switch`, { method: 'POST' })
      activeId.value = data.account.id
      accounts.value = accounts.value.map(account => ({ ...account, active: account.id === data.account.id }))
      return data.account
    } finally {
      switching.value = false
    }
  }

  /// Register a new account (profile dir `profiles/<id>`). The account
  /// still needs a login before its first chat.
  async function addAccount(id: string, name: string): Promise<BridgeAccount> {
    const data = await bridgeFetch<{ account: BridgeAccount }>('/api/accounts', { method: 'POST', body: { id, name } })
    accounts.value = [...accounts.value, data.account]
    return data.account
  }

  /// Open the visible muse.ai login window for an account.
  async function startLogin(id: string): Promise<{ account: BridgeAccount, status: string }> {
    return bridgeFetch(`/api/accounts/${encodeURIComponent(id)}/login/start`, { method: 'POST' })
  }

  /// Check whether the login finished (chat UI visible in the window).
  async function finishLogin(id: string): Promise<{ logged_in: boolean }> {
    return bridgeFetch(`/api/accounts/${encodeURIComponent(id)}/login/finish`, { method: 'POST' })
  }

  /// Close the login window without saving anything.
  async function cancelLogin(id: string): Promise<void> {
    await bridgeFetch(`/api/accounts/${encodeURIComponent(id)}/login/cancel`, { method: 'POST' })
  }

  /// Delete an account: its DB record, its projects with their chats and
  /// logs, and its profile dir. The active account is refused by the
  /// server. Returns the deletion counts.
  async function deleteAccount(id: string): Promise<{ deleted: string, projects: number, messages: number, logs: number }> {
    const data = await bridgeFetch<{ deleted: string, projects: number, messages: number, logs: number }>(`/api/accounts/${encodeURIComponent(id)}`, { method: 'DELETE' })
    accounts.value = accounts.value.filter(account => account.id !== id)
    return data
  }

  return { accounts, activeId, switching, loginInProgress, refresh, switchAccount, addAccount, startLogin, finishLogin, cancelLogin, deleteAccount }
}

/// Map one server history row to a local message. The id is stable
/// (`hist-<db id>`), so a reload renders the same message again instead of
/// duplicating it.
export function historyMessageToBridgeMessage(m: BridgeHistoryMessage): BridgeMessage {
  const parts: UIMessage['parts'] = []
  if (m.content) parts.push({ type: 'text', text: m.content })
  parts.push(...bridgeMediaToParts(m.media ?? []))
  if (!parts.length) parts.push({ type: 'text', text: '' })
  return {
    id: `hist-${m.id}`,
    role: m.role,
    parts,
    ...(m.reply_to ? { replyTo: m.reply_to } : {}),
    createdAt: m.created_at.replace(' ', 'T')
  }
}

/// Signature for matching a live message against its server-history twin
/// (same role, text and media). Used only for dedupe on history load.
function signatureOf(m: BridgeMessage): string {
  return JSON.stringify([m.role, m.parts, m.replyTo ?? null])
}

/// True when a live assistant message is a stale snapshot of a recorded
/// reply: its text is a non-empty strict prefix of a history row's text
/// (streaming deltas accumulate, so an aborted stream's last partial is
/// always a prefix of the finished reply).
function isStalePartial(message: BridgeMessage, history_texts: string[]): boolean {
  if (message.role !== 'assistant') return false
  const text = getTextFromMessage(message)
  if (!text) return false
  return history_texts.some(history_text => history_text.length > text.length && history_text.startsWith(text))
}

export function useBridgeThreads() {
  const threads = useState<Record<string, BridgeMessage[]>>('bridge-threads', () => ({}))
  const pendingFirst = useState<{ project: string, text: string } | null>('bridge-pending-first', () => null)

  function messagesFor(project: string): BridgeMessage[] {
    if (!threads.value[project]) {
      threads.value[project] = []
    }
    return threads.value[project]!
  }

  function pushMessage(project: string, message: BridgeMessage) {
    messagesFor(project).push(message)
  }

  function clearThread(project: string) {
    threads.value[project] = []
  }

  /// Merge server history into a thread. A turn sent in this session is
  /// already in the thread AND in the DB, so rows matching a live message
  /// are skipped (the live copy is kept, at the history position).
  /// Matching is multiset-based, so two identical turns sent in a row
  /// still both survive. Unmatched live messages (e.g. sent while the
  /// history was loading) stay at the end, in order.
  /// When `dropStalePartials` is set, an unmatched live assistant message
  /// whose text is a strict prefix of a recorded reply is dropped: it is
  /// the stale snapshot of an aborted stream, and the recorded reply
  /// already shows the finished text. The caller must only set it when
  /// no stream is running for the project — a partial still growing
  /// must never be dropped.
  function loadHistory(project: string, rows: BridgeHistoryMessage[], dropStalePartials = false) {
    const live = messagesFor(project)
    const used = new Set<number>()
    const merged: BridgeMessage[] = []
    for (const row of rows) {
      const message = historyMessageToBridgeMessage(row)
      const sig = signatureOf(message)
      const found_index = live.findIndex((live_message, index) => !used.has(index) && signatureOf(live_message) === sig)
      if (found_index >= 0) {
        used.add(found_index)
        merged.push(live[found_index]!)
      } else {
        merged.push(message)
      }
    }
    const history_texts = rows.filter(row => row.role === 'assistant').map(row => row.content)
    for (let i = 0; i < live.length; i++) {
      if (used.has(i)) continue
      const live_message = live[i]!
      if (dropStalePartials && isStalePartial(live_message, history_texts)) continue
      merged.push(live_message)
    }
    threads.value[project] = merged
  }

  return { threads, pendingFirst, messagesFor, pushMessage, clearThread, loadHistory }
}

export function useProjectActions() {
  const toast = useToast()
  const overlay = useOverlay()
  const { projects, refresh } = useBridgeProjects()
  const route = useRoute()

  async function deleteProject(id: string): Promise<boolean> {
    const modal = overlay.create(LazyModalConfirm, {
      props: {
        title: 'Lepas project',
        description: `Lepas project "${id}"? Side chat di muse.ai tidak dihapus, hanya petanya di bridge.`,
        color: 'error'
      }
    })
    const instance = modal.open()
    const result = await instance.result
    if (!result) return false

    // The page may be open on the UUID URL, not the project id.
    const uuid = threadUuidOf(projects.value.find(project => project.id === id)?.url)

    try {
      await bridgeFetch(`/api/projects/${encodeURIComponent(id)}`, { method: 'DELETE' })
      toast.add({ title: 'Project dilepas', description: `Project "${id}" dilepas.`, icon: 'i-lucide-trash' })
      await refresh()
      if (route.params.id === id || (uuid && route.params.id === uuid)) {
        navigateTo('/')
      }
      return true
    } catch (error) {
      toast.add({ description: `Gagal melepas project: ${(error as Error).message}`, icon: 'i-lucide-alert-circle', color: 'error' })
      return false
    }
  }

  return { deleteProject }
}
