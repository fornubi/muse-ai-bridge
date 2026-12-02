<script setup lang="ts">
const { connectionText, connectionDotClass, ensureConnectionWatch } = useConnectionStatus()
const { isDark, toggleThemePainted } = useThemePaint()

onMounted(() => {
  ensureConnectionWatch()
})
</script>

<template>
  <UDashboardNavbar
    class="absolute top-0 inset-x-0 border-b-0 z-10 backdrop-blur-sm sm:px-4"
    :ui="{ left: 'min-w-0' }"
  >
    <template #left>
      <slot name="title" />
    </template>

    <template #right>
      <slot />

      <div class="flex items-center gap-2 text-sm text-muted">
        <span class="size-2 rounded-full shrink-0" :class="connectionDotClass" />
        <span class="hidden md:inline">{{ connectionText }}</span>
      </div>

      <UButton
        color="neutral"
        variant="ghost"
        :icon="isDark ? 'i-lucide-moon' : 'i-lucide-sun'"
        :aria-label="isDark ? 'Ganti ke terang' : 'Ganti ke gelap'"
        @click="toggleThemePainted"
      />

      <UButton
        color="neutral"
        variant="ghost"
        icon="i-lucide-circle-plus"
        to="/"
        class="lg:hidden"
        aria-label="New chat"
      />
    </template>
  </UDashboardNavbar>
</template>
