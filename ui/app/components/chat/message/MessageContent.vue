<script setup lang="ts">
import { isFileUIPart, isTextUIPart } from 'ai'
import type { FileUIPart, UIMessage } from 'ai'
import type { BridgeMessage } from '~/composables/useBridge'

defineProps<{
  message: BridgeMessage
  streaming: boolean
  editing: boolean
}>()

const emit = defineEmits<{
  save: [message: UIMessage, text: string]
  cancelEdit: []
}>()

function textOf(message: UIMessage): string {
  return message.parts.filter(isTextUIPart).map(part => part.text).join('')
}

function fileParts(message: UIMessage): FileUIPart[] {
  return message.parts.filter(isFileUIPart)
}
</script>

<template>
  <div v-if="message.replyTo" class="mb-1.5 border-l-2 border-primary/60 pl-2 text-xs text-muted">
    <span class="font-medium text-highlighted">{{ message.replyTo.role === 'assistant' ? 'Muse' : 'Anda' }}</span>
    <p class="line-clamp-2 whitespace-pre-wrap break-words">{{ message.replyTo.text }}</p>
  </div>
  <template v-if="message.role === 'assistant'">
    <ChatComark
      :value="textOf(message)"
      :streaming="streaming"
    />
    <ChatMessageMedia :parts="fileParts(message)" class="mt-2" />
  </template>
  <template v-else>
    <ChatMessageEdit
      v-if="editing"
      :message="message"
      :text="textOf(message)"
      @save="(message, text) => emit('save', message, text)"
      @cancel="emit('cancelEdit')"
    />
    <template v-else>
      <ChatMessageMedia :parts="fileParts(message)" class="mb-2" />
      <p class="whitespace-pre-wrap">
        {{ textOf(message) }}
      </p>
    </template>
  </template>
</template>
