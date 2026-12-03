<script setup lang="ts">
import type { FileUIPart } from 'ai'
import { MEDIA_URL_PREFIX, fetchMediaObjectUrl } from '~/composables/useBridge'

const props = defineProps<{
  parts: FileUIPart[]
}>()

// Resolved display URLs for stored-file parts (pseudo-URL -> blob URL).
// Data URLs pass through untouched; the blob URL lives only here, never
// in the message parts, so live and history copies still dedupe.
const resolved = ref(new Map<string, string>())
const failed = ref(new Set<string>())
const loading = ref(new Set<string>())
const lightboxPart = ref<FileUIPart | null>(null)
const lightboxOpen = ref(false)

function isImage(part: FileUIPart) {
  return part.mediaType.startsWith('image/')
}

function isAudio(part: FileUIPart) {
  return part.mediaType.startsWith('audio/')
}

function isVideo(part: FileUIPart) {
  return part.mediaType.startsWith('video/')
}

function displayUrl(part: FileUIPart): string | null {
  if (part.url.startsWith('data:')) return part.url
  if (part.url.startsWith(MEDIA_URL_PREFIX)) return resolved.value.get(part.url) ?? null
  return part.url
}

async function resolvePart(part: FileUIPart) {
  if (!part.url.startsWith(MEDIA_URL_PREFIX)) return
  if (resolved.value.has(part.url) || loading.value.has(part.url) || failed.value.has(part.url)) return
  loading.value.add(part.url)
  try {
    const file = part.url.slice(MEDIA_URL_PREFIX.length)
    const objectUrl = await fetchMediaObjectUrl(file)
    resolved.value.set(part.url, objectUrl)
  } catch {
    failed.value.add(part.url)
  } finally {
    loading.value.delete(part.url)
  }
}

watch(() => props.parts, (parts) => {
  for (const part of parts) resolvePart(part)
}, { immediate: true })

onUnmounted(() => {
  for (const url of resolved.value.values()) URL.revokeObjectURL(url)
})

function openLightbox(part: FileUIPart) {
  if (!displayUrl(part)) return
  lightboxPart.value = part
  lightboxOpen.value = true
}
</script>

<template>
  <div v-if="parts.length" class="flex flex-col gap-2">
    <template v-for="(part, index) in parts" :key="index">
      <template v-if="isImage(part)">
        <img
          v-if="displayUrl(part)"
          :src="displayUrl(part)!"
          :alt="part.filename || 'Gambar'"
          class="max-w-full cursor-zoom-in rounded-lg sm:max-w-md"
          @click="openLightbox(part)"
        >
        <p v-else-if="failed.has(part.url)" class="text-sm text-error">
          Gambar tidak bisa dimuat.
        </p>
        <p v-else class="text-sm text-muted">
          Memuat gambar…
        </p>
      </template>
      <audio
        v-else-if="isAudio(part) && displayUrl(part)"
        controls
        :src="displayUrl(part)!"
        class="w-full max-w-sm"
      />
      <video
        v-else-if="isVideo(part) && displayUrl(part)"
        controls
        :src="displayUrl(part)!"
        class="max-w-full rounded-lg sm:max-w-md"
      />
      <p v-else-if="(isAudio(part) || isVideo(part)) && failed.has(part.url)" class="text-sm text-error">
        Media tidak bisa dimuat.
      </p>
      <p v-else-if="isAudio(part) || isVideo(part)" class="text-sm text-muted">
        Memuat media…
      </p>
      <a
        v-else-if="displayUrl(part)"
        :href="displayUrl(part)!"
        :download="part.filename"
        class="text-sm underline"
      >
        {{ part.filename || 'Unduh file' }}
      </a>
      <p v-else-if="failed.has(part.url)" class="text-sm text-error">
        File tidak bisa dimuat.
      </p>
      <p v-else class="text-sm text-muted">
        Memuat file…
      </p>
    </template>
  </div>

  <UModal
    v-model:open="lightboxOpen"
    :title="lightboxPart?.filename || 'Gambar'"
    description="Gambar ukuran penuh dari bridge."
    :ui="{ content: 'sm:max-w-4xl' }"
  >
    <template #body>
      <img
        v-if="lightboxPart && displayUrl(lightboxPart)"
        :src="displayUrl(lightboxPart)!"
        :alt="lightboxPart.filename || 'Gambar'"
        class="w-full rounded-lg"
      >
    </template>
  </UModal>
</template>
