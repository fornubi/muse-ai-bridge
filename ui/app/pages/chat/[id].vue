<script setup lang="ts">
import type { UIMessage } from 'ai'
import { getTextFromMessage } from '@nuxt/ui/utils/ai'

const route = useRoute()
const toast = useToast()

/// Raw route param: either a thread UUID (`/chat/<uuid>`) or a legacy
/// project id (`/chat/<project-id>`).
const param = computed(() => route.params.id as string)
const isUuid = computed(() => THREAD_UUID_RE.test(param.value))

const { messagesFor, pushMessage, clearThread, pendingFirst, loadHistory } = useBridgeThreads()
const { projects, refresh: refreshProjects } = useBridgeProjects()

/// Project id this page operates on. A UUID param resolves through the
/// stored thread URL of each project; a legacy id param is used as-is.
const project = computed(() => {
  if (!isUuid.value) return param.value
  return projects.value.find(candidate => threadUuidOf(candidate.url) === param.value.toLowerCase())?.id ?? ''
})

/// True once the project list has loaded (client-side). Until then a UUID
/// URL cannot be resolved yet, so the page waits instead of flashing 404.
const ready = ref(false)

const valid = computed(() => {
  if (!ready.value) return false
  if (isUuid.value) return project.value !== ''
  return PROJECT_RE.test(param.value)
})

/// Legacy `/chat/<project-id>`: once the thread UUID is known, replace
/// the URL with `/chat/<uuid>` (replace, so Back doesn't loop back here).
/// projects is watched too: a new project has no thread URL until its first reply, and refreshProjects() after send() is what learns it.
watch([ready, project, param, projects], () => {
  if (!ready.value || isUuid.value || !project.value) return
  const uuid = threadUuidOf(projects.value.find(candidate => candidate.id === project.value)?.url)
  if (uuid) navigateTo(`/chat/${uuid}`, { replace: true })
})

const messages = computed(() => messagesFor(project.value))

/// Server history for the open project. It is refetched on every
/// navigation to the project, not just once per page session: a turn
/// that was still running in the background when the user left can
/// have finished and been recorded since, and only a fresh fetch
/// shows it. Merging is idempotent (see `loadHistory`), so refetching
/// never duplicates.
/// No stream is running for this project while the page is not in a
/// submitted state, so a stale partial left by an aborted stream may
/// be dropped in favour of the recorded reply.
async function loadServerHistory() {
  const project_id = project.value
  if (!project_id || !valid.value) return
  try {
    const rows = await fetchProjectMessages(project_id, 100)
    loadHistory(project_id, rows, status.value !== 'submitted')
  } catch {
    // History is best-effort: a failed fetch must not block live chat.
  }
}

watch([ready, project], () => {
  if (ready.value) void loadServerHistory()
})

const input = ref('')
const attachments = ref<BridgeAttachment[]>([])
const status = ref<'ready' | 'submitted' | 'error'>('ready')
const error = ref<Error | undefined>(undefined)
let abort: AbortController | null = null

const editingMessageId = ref<string | null>(null)

/// Message being replied to (quote bar above the composer).
const replyTo = ref<{ role: 'user' | 'assistant', text: string } | null>(null)

const projectModel = computed({
  get: () => project.value,
  set: (value: string) => {
    if (value && value !== project.value) {
      const target = projects.value.find(candidate => candidate.id === value)
      navigateTo(target ? chatUrlFor(target) : `/chat/${value}`)
    }
  }
})

async function send(text: string, pushUser = true, atts: BridgeAttachment[] = [], quote: { role: 'user' | 'assistant', text: string } | null = null) {
  if (!valid.value || (!text.trim() && !atts.length) || status.value !== 'ready') return
  const project_id = project.value

  if (pushUser) {
    const parts: UIMessage['parts'] = []
    if (atts.length) parts.push(...attachmentsToParts(atts))
    if (text.trim()) parts.push({ type: 'text', text })
    const message = newBridgeMessageWithParts('user', parts)
    if (quote) message.replyTo = quote
    pushMessage(project_id, message)
  }
  status.value = 'submitted'
  error.value = undefined
  abort = new AbortController()

  // The assistant reply streams live: an empty message is pushed first
  // and its text part grows with every partial, so the answer appears
  // while muse.ai is still typing.
  const live_message = newBridgeMessageWithParts('assistant', [{ type: 'text', text: '' }])
  let live_text = ''
  const drop_live_message = () => {
    const thread = messagesFor(project_id)
    const live_index = thread.findIndex(message => message.id === live_message.id)
    if (live_index >= 0) thread.splice(live_index, 1)
  }
  pushMessage(project_id, live_message)

  try {
    const reply = await sendChatCompletionStream(project_id, text, {
      attachments: atts,
      signal: abort.signal,
      replyTo: quote ?? undefined,
      onPartial: (partial_text) => {
        live_text = partial_text
        live_message.parts = [{ type: 'text', text: partial_text }]
      }
    })
    const parts: UIMessage['parts'] = []
    if (reply.text) parts.push({ type: 'text', text: reply.text })
    parts.push(...bridgeMediaToParts(reply.media))
    live_message.parts = parts.length ? parts : [{ type: 'text', text: '' }]
    await refreshProjects()
  } catch (caught_error) {
    // Stopped by the user, or failed mid-stream: drop the live reply
    // when it stayed empty, otherwise keep the partial text that
    // already arrived.
    if (!live_text) drop_live_message()
    if ((caught_error as Error).name !== 'AbortError') {
      error.value = caught_error as Error
      toast.add({ description: (caught_error as Error).message, icon: 'i-lucide-alert-circle', color: 'error' })
    }
  } finally {
    status.value = 'ready'
    abort = null
  }
}

function handleSubmit(e: Event) {
  e.preventDefault()
  const text = input.value.trim()
  const atts = attachments.value
  if (!text && !atts.length) return
  const quote = replyTo.value
  replyTo.value = null
  input.value = ''
  attachments.value = []
  send(text, true, atts, quote)
}

function onSend() {
  if (status.value !== 'ready') {
    stop()
  }
}

function stop() {
  abort?.abort()
}

async function regenerate() {
  const list = messages.value
  const lastUser = [...list].reverse().find(message => message.role === 'user')
  if (!lastUser) return
  // Drop the last assistant reply, if any, then resend the last user message.
  if (list.length && list[list.length - 1]?.role === 'assistant') {
    list.pop()
  }
  await send(getTextFromMessage(lastUser), false)
}

function startReply(message: UIMessage) {
  const text = getTextFromMessage(message)
  if (!text.trim()) return
  replyTo.value = { role: message.role === 'assistant' ? 'assistant' : 'user', text }
}

function startEdit(message: UIMessage) {
  if (editingMessageId.value) return
  editingMessageId.value = message.id
}

async function saveEdit(_message: UIMessage, text: string) {
  editingMessageId.value = null
  // An edit is sent as a new turn: the bridge only types the newest
  // user message into muse.ai, and the history lives in the side chat.
  await send(text)
}

onMounted(async () => {
  try {
    await refreshProjects()
  } catch {
    // No key / server down: the layout already reported it. Legacy
    // project-id URLs still work; UUID URLs need the list to resolve.
  } finally {
    ready.value = true
  }
  if (pendingFirst.value && pendingFirst.value.project === project.value) {
    const text = pendingFirst.value.text
    pendingFirst.value = null
    send(text)
  }
})
</script>

<template>
  <UDashboardPanel
    v-if="ready && valid"
    id="chat"
    class="relative min-h-0"
    :ui="{ body: 'p-0 sm:p-0 overscroll-none scroll-pt-(--ui-header-height)' }"
  >
    <template #header>
      <Navbar>
        <template #title>
          <ChatTitle
            :project-id="project"
            :title="project"
          />
        </template>

        <UTooltip text="Bersihkan tampilan (riwayat di muse.ai tetap ada)">
          <UButton
            color="neutral"
            variant="ghost"
            icon="i-lucide-eraser"
            aria-label="Bersihkan tampilan"
            @click="clearThread(project)"
          />
        </UTooltip>
      </Navbar>
    </template>

    <template #body>
      <div class="flex flex-1">
        <UContainer class="flex-1 flex flex-col gap-4 sm:gap-6">
          <UChatMessages
            should-auto-scroll
            :messages="messages"
            :status="status"
            :class="['pt-(--ui-header-height)']"
            :ui="{ footer: 'pt-4 sm:pt-6' }"
          >
            <template #indicator>
              <div class="flex items-center gap-1.5">
                <ChatIndicator />

                <UChatShimmer text="Muse sedang menjawab..." class="text-sm" />
              </div>
            </template>

            <template #content="{ message, streaming }">
              <ChatMessageContent
                :message="message"
                :streaming="streaming"
                :editing="editingMessageId === message.id"
                @save="saveEdit"
                @cancel-edit="editingMessageId = null"
              />
            </template>

            <template #actions="{ message }">
              <ChatMessageActions
                :message="message"
                :streaming="status === 'submitted' && message.id === messages[messages.length - 1]?.id"
                :editing="editingMessageId === message.id"
                @edit="startEdit"
                @regenerate="regenerate"
                @reply="startReply"
              />
            </template>

            <template #footer>
              <div v-if="replyTo" class="flex items-start gap-2 rounded-lg bg-accented/60 px-3 py-2 text-xs">
                <UIcon name="i-lucide-reply" class="size-4 shrink-0 mt-0.5 text-muted" />
                <div class="min-w-0 flex-1">
                  <p class="font-medium text-highlighted">Membalas {{ replyTo.role === 'assistant' ? 'Muse' : 'Anda' }}</p>
                  <p class="text-muted line-clamp-2 whitespace-pre-wrap break-words">{{ replyTo.text }}</p>
                </div>
                <UButton icon="i-lucide-x" color="neutral" variant="ghost" size="xs" aria-label="Batalkan balasan" @click="replyTo = null" />
              </div>
              <ChatPrompt
                v-model="input"
                v-model:project="projectModel"
                v-model:attachments="attachments"
                :status="status"
                :error="error"
                class="[view-transition-name:chat-prompt] rounded-b-none backdrop-blur-sm"
                @submit="handleSubmit"
                @send="onSend"
                @stop="stop()"
                @reload="regenerate()"
              />
            </template>
          </UChatMessages>
        </UContainer>
      </div>
    </template>
  </UDashboardPanel>

  <UContainer v-else-if="ready" class="flex-1 flex flex-col gap-4 sm:gap-6">
    <UError :error="{ statusMessage: isUuid ? 'Thread tidak ditemukan' : 'Project tidak valid', statusCode: 404 }" class="min-h-full" />
  </UContainer>

  <UContainer v-else class="flex-1 flex flex-col items-center justify-center gap-4 sm:gap-6">
    <p class="text-muted">Memuat chat…</p>
  </UContainer>
</template>
