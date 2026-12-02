<script setup lang="ts">
import type { FileUIPart } from 'ai'

defineProps<{
  parts: FileUIPart[]
}>()

function isImage(part: FileUIPart) {
  return part.mediaType.startsWith('image/')
}

function isAudio(part: FileUIPart) {
  return part.mediaType.startsWith('audio/')
}

function isVideo(part: FileUIPart) {
  return part.mediaType.startsWith('video/')
}
</script>

<template>
  <div v-if="parts.length" class="flex flex-col gap-2">
    <template v-for="(part, index) in parts" :key="index">
      <img
        v-if="isImage(part)"
        :src="part.url"
        :alt="part.filename || 'Gambar'"
        class="max-w-full rounded-lg sm:max-w-md"
      >
      <audio
        v-else-if="isAudio(part)"
        controls
        :src="part.url"
        class="w-full max-w-sm"
      />
      <video
        v-else-if="isVideo(part)"
        controls
        :src="part.url"
        class="max-w-full rounded-lg sm:max-w-md"
      />
      <a
        v-else
        :href="part.url"
        :download="part.filename"
        class="text-sm underline"
      >
        {{ part.filename || 'Unduh file' }}
      </a>
    </template>
  </div>
</template>
