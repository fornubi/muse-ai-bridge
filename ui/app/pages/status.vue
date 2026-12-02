<script setup lang="ts">
import type { BridgeStatus } from '~/composables/useBridge'

const toast = useToast()
const status = ref<BridgeStatus | null>(null)
const monitorOpen = ref(false)

const cards = computed(() => {
  const s = status.value
  if (!s) return []
  return [
    { label: 'Browser', value: s.switching ? 'Ganti akun…' : (s.browser_ready ? 'Siap' : (s.browser_error ? 'Error' : 'Start...')), small: s.headless ? 'headless' : 'terlihat' },
    { label: 'Akun aktif', value: s.active_account?.name || s.active_account?.id || '-', small: '' },
    { label: 'Project aktif', value: s.current_project || '-', small: '' },
    { label: 'Uptime', value: fmtDuration(s.uptime_s), small: '' },
    { label: 'Request', value: String(s.requests_total), small: 'total' },
    { label: 'Error', value: String(s.errors_total), small: 'total' },
    { label: 'Antrean', value: String(s.queue_depth), small: 'menunggu' },
    { label: 'Model', value: s.model, small: '' }
  ]
})

function fmtDuration(sec: number) {
  const h = Math.floor(sec / 3600)
  const m = Math.floor((sec % 3600) / 60)
  const s = sec % 60
  return h ? `${h}j ${m}m` : m ? `${m}m ${s}s` : `${s}s`
}

async function load() {
  try {
    status.value = await bridgeFetch<BridgeStatus>('/api/status')
  } catch (error) {
    toast.add({ description: `Tidak bisa membaca status: ${(error as Error).message}`, icon: 'i-lucide-alert-circle', color: 'error' })
  }
}

let timer: ReturnType<typeof setInterval> | undefined

onMounted(() => {
  load()
  timer = setInterval(load, 3000)
})

onUnmounted(() => {
  clearInterval(timer)
})
</script>

<template>
  <UDashboardPanel
    id="status"
    class="min-h-0"
    :ui="{ body: 'p-0 sm:p-0' }"
  >
    <template #header>
      <Navbar>
        <template #title>
          <span class="text-sm font-medium text-highlighted truncate">Status</span>
        </template>
        <UButton
          icon="i-lucide-monitor"
          label="Monitor"
          color="neutral"
          variant="outline"
          size="sm"
          @click="monitorOpen = true"
        />
      </Navbar>
    </template>

    <template #body>
      <UContainer class="flex-1 flex flex-col gap-4 sm:gap-6 py-6">
        <p class="text-sm text-muted">
          Diperbarui otomatis setiap 3 detik.
        </p>

        <UAlert
          v-if="status?.browser_error"
          color="error"
          variant="subtle"
          icon="i-lucide-alert-circle"
          title="Browser error"
          :description="status.browser_error"
        />
        <UAlert
          v-else-if="status && !status.browser_ready"
          color="info"
          variant="subtle"
          icon="i-lucide-loader-circle"
          title="Browser sedang start"
          description="Tunggu sebentar."
        />
        <UAlert
          v-if="status?.switching"
          color="info"
          variant="subtle"
          icon="i-lucide-loader-circle"
          title="Mengganti akun"
          description="Browser restart ke profil akun lain. Chat ditolak sementara."
        />
        <UAlert
          v-if="status?.isolation_warning"
          color="warning"
          variant="subtle"
          icon="i-lucide-alert-triangle"
          title="Peringatan isolasi"
          :description="status.isolation_warning"
        />

        <div class="grid grid-cols-2 md:grid-cols-3 xl:grid-cols-4 gap-3">
          <div
            v-for="card in cards"
            :key="card.label"
            class="rounded-xl ring ring-default bg-elevated/50 p-4"
          >
            <div class="text-xs text-muted uppercase tracking-wide">
              {{ card.label }}
            </div>
            <div class="text-xl font-semibold mt-1 break-words">
              {{ card.value }}
              <small v-if="card.small" class="text-sm font-normal text-muted">{{ card.small }}</small>
            </div>
          </div>
          <div class="rounded-xl ring ring-default bg-elevated/50 p-4 col-span-full">
            <div class="text-xs text-muted uppercase tracking-wide">
              Halaman chat
            </div>
            <div class="text-xl font-semibold mt-1 break-all">
              {{ status?.chat_url || '-' }}
            </div>
          </div>
        </div>
      </UContainer>

      <MonitorDialog v-model:open="monitorOpen" />
    </template>
  </UDashboardPanel>
</template>
