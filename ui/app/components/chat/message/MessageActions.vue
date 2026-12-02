<script setup lang="ts">
import type { UIMessage } from 'ai'
import { getTextFromMessage } from '@nuxt/ui/utils/ai'

const props = defineProps<{
  message: UIMessage & { createdAt?: string | Date }
  streaming: boolean
  editing: boolean
}>()

const formattedDate = computed(() => {
  if (!props.message.createdAt) return null

  const date = new Date(props.message.createdAt)

  return {
    time: date.toLocaleTimeString('id-ID', { hour: 'numeric', minute: '2-digit' }),
    full: date.toLocaleString('id-ID', { dateStyle: 'medium', timeStyle: 'short' }),
    iso: date.toISOString()
  }
})

const emit = defineEmits<{
  edit: [message: UIMessage]
  regenerate: [message: UIMessage]
  reply: [message: UIMessage]
}>()

const toast = useToast()
const copied = ref(false)

async function copy() {
  try {
    await navigator.clipboard.writeText(getTextFromMessage(props.message))
    copied.value = true
    setTimeout(() => {
      copied.value = false
    }, 2000)
  } catch {
    toast.add({ description: 'Gagal menyalin.', icon: 'i-lucide-alert-circle', color: 'error' })
  }
}
</script>

<template>
  <template v-if="message.role === 'assistant' && !streaming">
    <UTooltip text="Salin jawaban">
      <UButton
        size="sm"
        :color="copied ? 'primary' : 'neutral'"
        variant="ghost"
        :icon="copied ? 'i-lucide-copy-check' : 'i-lucide-copy'"
        aria-label="Salin jawaban"
        @click="copy"
      />
    </UTooltip>

    <UTooltip text="Minta jawaban ulang">
      <UButton
        size="sm"
        color="neutral"
        variant="ghost"
        icon="i-lucide-rotate-cw"
        aria-label="Minta jawaban ulang"
        @click="emit('regenerate', message)"
      />
    </UTooltip>

    <UTooltip text="Balas pesan">
      <UButton
        size="sm"
        color="neutral"
        variant="ghost"
        icon="i-lucide-reply"
        aria-label="Balas pesan"
        @click="emit('reply', message)"
      />
    </UTooltip>
  </template>

  <template v-if="message.role === 'user' && !streaming && !editing">
    <UTooltip v-if="formattedDate" :text="formattedDate.full">
      <time :datetime="formattedDate.iso" class="text-xs text-muted mr-1.5">
        {{ formattedDate.time }}
      </time>
    </UTooltip>

    <UTooltip text="Ubah pesan">
      <UButton
        size="sm"
        color="neutral"
        variant="ghost"
        icon="i-lucide-pencil"
        aria-label="Ubah pesan"
        @click="emit('edit', message)"
      />
    </UTooltip>

    <UTooltip text="Balas pesan">
      <UButton
        size="sm"
        color="neutral"
        variant="ghost"
        icon="i-lucide-reply"
        aria-label="Balas pesan"
        @click="emit('reply', message)"
      />
    </UTooltip>
  </template>
</template>
