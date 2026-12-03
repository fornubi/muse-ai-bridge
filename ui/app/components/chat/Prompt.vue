<script setup lang="ts">
import type { ChatStatus } from 'ai'
import type { BridgeAttachment } from '~/composables/useBridge'

const MAXIMUM_ATTACHMENTS = 4
const MAXIMUM_ATTACHMENT_BYTES = 8 * 1024 * 1024

const props = withDefaults(defineProps<{
  status?: ChatStatus
  error?: Error
  disabled?: boolean
}>(), {
  status: 'ready',
  error: undefined
})

const emit = defineEmits<{
  submit: [event: Event]
  send: []
  stop: []
  reload: []
}>()

const input = defineModel<string>({ default: '' })
const project = defineModel<string>('project', { default: 'default' })
const attachments = defineModel<BridgeAttachment[]>('attachments', { default: () => [] })

const toast = useToast()
const fileInput = ref<HTMLInputElement | null>(null)

function pickFiles() {
  fileInput.value?.click()
}

function readAsDataUrl(file: File): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader()
    reader.onload = () => resolve(String(reader.result))
    reader.onerror = () => reject(new Error('gagal membaca file'))
    reader.readAsDataURL(file)
  })
}

async function addFiles(files: File[]) {
  for (const file of files) {
    if (attachments.value.length >= MAXIMUM_ATTACHMENTS) {
      toast.add({ description: `Maksimal ${MAXIMUM_ATTACHMENTS} gambar per pesan.`, icon: 'i-lucide-alert-circle', color: 'warning' })
      break
    }
    if (!file.type.startsWith('image/')) {
      toast.add({ description: `"${file.name}" bukan gambar.`, icon: 'i-lucide-alert-circle', color: 'warning' })
      continue
    }
    if (file.size > MAXIMUM_ATTACHMENT_BYTES) {
      toast.add({ description: `"${file.name}" terlalu besar (maks 8 MB).`, icon: 'i-lucide-alert-circle', color: 'warning' })
      continue
    }
    try {
      const dataUrl = await readAsDataUrl(file)
      attachments.value = [...attachments.value, { name: file.name, mediaType: file.type, dataUrl }]
    } catch {
      toast.add({ description: `Gagal membaca "${file.name}".`, icon: 'i-lucide-alert-circle', color: 'error' })
    }
  }
}

async function onFiles(event: Event) {
  const files = Array.from((event.target as HTMLInputElement).files ?? [])
  // Allow picking the same file again right after.
  ;(event.target as HTMLInputElement).value = ''
  await addFiles(files)
}

/// Paste images straight into the composer (Ctrl+V). The handler sits on
/// the prompt wrapper, so it only fires for pastes into the focused
/// textarea — pasting elsewhere never reaches it.
async function onPaste(event: ClipboardEvent) {
  const target = event.target as HTMLElement | null
  if (target?.tagName !== 'TEXTAREA') return
  const data = event.clipboardData
  const files = Array.from(data?.files ?? [])
  if (!files.length) {
    const fromItems = Array.from(data?.items ?? [])
      .filter(item => item.kind === 'file')
      .map(item => item.getAsFile())
      .filter((file): file is File => file !== null)
    if (!fromItems.length) return
    event.preventDefault()
    await addFiles(fromItems)
    return
  }
  event.preventDefault()
  await addFiles(files)
}

function removeAttachment(index: number) {
  attachments.value = attachments.value.filter((_, item_index) => item_index !== index)
}
</script>

<template>
  <div class="contents" @paste="onPaste">
  <UChatPrompt
    v-model="input"
    :status="status"
    :error="error"
    :disabled="disabled"
    color="neutral"
    variant="subtle"
    @submit="emit('submit', $event)"
    @send="emit('send')"
  >
    <template #footer>
      <div class="flex w-full flex-col gap-2">
        <div v-if="attachments.length" class="flex flex-wrap gap-3">
          <div
            v-for="(attachment, index) in attachments"
            :key="attachment.name + index"
            class="flex w-20 flex-col items-center gap-1"
          >
            <div class="relative">
              <img :src="attachment.dataUrl" :alt="attachment.name" class="h-14 w-14 rounded-lg object-cover">
              <UButton
                icon="i-lucide-x"
                color="neutral"
                variant="solid"
                size="xs"
                class="absolute -right-1.5 -top-1.5 rounded-full"
                :aria-label="`Hapus ${attachment.name}`"
                @click="removeAttachment(index)"
              />
            </div>
            <span class="w-full truncate text-center text-[10px] leading-tight text-muted" :title="attachment.name">{{ attachment.name }}</span>
          </div>
        </div>

        <div class="flex items-center justify-between gap-2">
          <div class="flex items-center gap-1">
            <ProjectSelect v-model="project" />
            <UTooltip text="Lampirkan gambar">
              <UButton
                icon="i-lucide-paperclip"
                color="neutral"
                variant="ghost"
                size="sm"
                aria-label="Lampirkan gambar"
                :disabled="disabled"
                @click="pickFiles"
              />
            </UTooltip>
          </div>

          <div class="flex items-center gap-1">
            <UChatPromptSubmit
              :status="status"
              :disabled="disabled"
              color="neutral"
              size="sm"
              @stop="emit('stop')"
              @reload="emit('reload')"
            />
          </div>
        </div>
      </div>
      <input
        ref="fileInput"
        type="file"
        accept="image/*"
        multiple
        class="hidden"
        @change="onFiles"
      >
    </template>
  </UChatPrompt>
  </div>
</template>
