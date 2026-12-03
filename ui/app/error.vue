<script setup lang="ts">
import type { NuxtError } from '#app'

defineProps<{
  error: NuxtError
}>()

useSeoMeta({
  title: 'Halaman tidak ditemukan',
  description: 'Maaf, halaman yang dicari tidak ada.'
})

useHead({
  htmlAttrs: {
    lang: 'id'
  }
})
</script>

<template>
  <UApp>
    <UError :error="error" />
  </UApp>
</template>
