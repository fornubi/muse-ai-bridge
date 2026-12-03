<script setup lang="ts">
// Dialog Monitor: screenshot live halaman muse.ai yang sedang dijalankan
// bridge. Monitoring saja — tidak ada kontrol (klik/ketik) dari sini.
// Polling berjalan HANYA saat dialog terbuka; berhenti saat ditutup.
const open = defineModel<boolean>('open', { default: false })

const { key } = useBridgeKey()

const imgUrl = ref<string | null>(null)
const lastUpdated = ref<string | null>(null)
const state = ref<'loading' | 'ok' | 'busy' | 'not-ready' | 'error'>('loading')
const errorMsg = ref('')

let timer: ReturnType<typeof setInterval> | undefined
let inFlight = false

function fmtTime(d: Date) {
  return d.toLocaleTimeString('id-ID', { hour: '2-digit', minute: '2-digit', second: '2-digit' })
}

async function fetchShot() {
  if (inFlight) return
  inFlight = true
  try {
    // bridgeFetch mem-parse JSON, tidak cocok untuk JPEG biner — pakai
    // fetch mentah + header Bearer lalu blob.
    const response = await fetch(`/api/monitor/screenshot?t=${Date.now()}`, {
      headers: { Authorization: `Bearer ${key.value}` }
    })
    if (response.ok) {
      const blob = await response.blob()
      const url = URL.createObjectURL(blob)
      if (imgUrl.value) URL.revokeObjectURL(imgUrl.value)
      imgUrl.value = url
      lastUpdated.value = fmtTime(new Date())
      state.value = 'ok'
    } else {
      let errType = ''
      try {
        const data = await response.json()
        errType = data?.error?.type ?? ''
        errorMsg.value = data?.error?.message || `HTTP ${response.status}`
      } catch {
        errorMsg.value = `HTTP ${response.status}`
      }
      if (errType === 'browser_busy' || response.status === 504) state.value = 'busy'
      else if (errType === 'browser_unavailable') state.value = 'not-ready'
      else state.value = 'error'
    }
  } catch (error) {
    state.value = 'error'
    errorMsg.value = (error as Error).message
  } finally {
    inFlight = false
  }
}

function startPolling() {
  state.value = imgUrl.value ? 'ok' : 'loading'
  fetchShot()
  timer = setInterval(fetchShot, 1500)
}

function stopPolling() {
  if (timer !== undefined) {
    clearInterval(timer)
    timer = undefined
  }
}

watch(open, (value) => {
  if (value) startPolling()
  else stopPolling()
})

onUnmounted(() => {
  stopPolling()
  if (imgUrl.value) URL.revokeObjectURL(imgUrl.value)
})
</script>

<template>
  <UModal
    v-model:open="open"
    title="Monitor Browser"
    description="Screenshot live halaman muse.ai — hanya memantau, tidak bisa dikontrol dari sini."
    :ui="{ content: 'sm:max-w-4xl' }"
  >
    <template #body>
      <div class="flex flex-col gap-3">
        <div class="flex items-center gap-2 text-sm">
          <span
            class="size-2 rounded-full shrink-0"
            :class="state === 'ok' ? 'bg-success' : state === 'busy' ? 'bg-warning' : state === 'loading' ? 'bg-info' : 'bg-error'"
          />
          <span v-if="state === 'ok'" class="text-muted">Diperbarui {{ lastUpdated }}</span>
          <span v-else-if="state === 'busy'" class="text-muted">Browser sibuk ~ chat sedang berjalan, menampilkan frame terakhir<span v-if="lastUpdated"> dari {{ lastUpdated }}</span></span>
          <span v-else-if="state === 'not-ready'" class="text-muted">Browser belum siap — jalankan login dulu</span>
          <span v-else-if="state === 'loading'" class="text-muted">Memuat screenshot…</span>
          <span v-else class="text-muted">Gagal memuat: {{ errorMsg }}</span>
          <span class="ms-auto text-xs text-muted hidden sm:inline">Polling 1,5 dtk · berhenti saat dialog ditutup</span>
        </div>

        <div v-if="imgUrl" class="rounded-lg ring ring-default overflow-hidden bg-elevated/50">
          <img :src="imgUrl" alt="Screenshot live halaman muse.ai" class="w-full block">
        </div>
        <div v-else class="rounded-lg ring ring-default bg-elevated/50 p-8 text-center text-sm text-muted">
          Belum ada screenshot — {{ state === 'not-ready' ? 'browser belum siap.' : 'tunggu sebentar.' }}
        </div>
      </div>
    </template>
  </UModal>
</template>
