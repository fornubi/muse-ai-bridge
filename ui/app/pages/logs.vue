<script setup lang="ts">
import type { BridgeLogEntry } from '~/composables/useBridge'

const toast = useToast()
const entries = ref<BridgeLogEntry[]>([])

function statusClass(status: number) {
  const first = String(status)[0]
  if (first === '2') return 'text-success font-semibold'
  if (first === '4') return 'text-warning font-semibold'
  if (first === '5') return 'text-error font-semibold'
  return ''
}

async function load() {
  try {
    const data = await bridgeFetch<{ entries: BridgeLogEntry[] }>('/api/logs')
    entries.value = data.entries ?? []
  } catch (error) {
    toast.add({ description: `Tidak bisa membaca log: ${(error as Error).message}`, icon: 'i-lucide-alert-circle', color: 'error' })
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
    id="logs"
    class="min-h-0"
    :ui="{ body: 'p-0 sm:p-0' }"
  >
    <template #header>
      <Navbar>
        <template #title>
          <span class="text-sm font-medium text-highlighted truncate">Logs</span>
        </template>
      </Navbar>
    </template>

    <template #body>
      <UContainer class="flex-1 flex flex-col gap-4 sm:gap-6 py-6">
        <p class="text-sm text-muted">
          Request chat terakhir. Isi pesan tidak disimpan, hanya jumlah karakter.
        </p>

        <UCard :ui="{ body: 'p-0 sm:p-0' }">
          <table class="w-full text-sm">
            <thead>
              <tr class="border-b border-default text-left text-xs uppercase tracking-wide text-muted">
                <th class="px-4 py-3 font-medium">
                  Waktu
                </th>
                <th class="px-4 py-3 font-medium">
                  Project
                </th>
                <th class="px-4 py-3 font-medium">
                  Status
                </th>
                <th class="px-4 py-3 font-medium">
                  Durasi
                </th>
                <th class="px-4 py-3 font-medium">
                  Panjang prompt
                </th>
                <th class="px-4 py-3 font-medium">
                  Stream
                </th>
              </tr>
            </thead>
            <tbody>
              <tr v-if="!entries.length">
                <td colspan="6" class="px-4 py-6 text-center text-muted">
                  Belum ada request.
                </td>
              </tr>
              <tr v-for="entry in entries" :key="`${entry.time}-${entry.project}-${entry.duration_milliseconds}`" class="border-b border-default last:border-b-0">
                <td class="px-4 py-2.5 font-mono text-xs">
                  {{ entry.time }}
                </td>
                <td class="px-4 py-2.5 font-mono text-xs">
                  {{ entry.project }}
                </td>
                <td class="px-4 py-2.5" :class="statusClass(entry.status)">
                  {{ entry.status }}
                </td>
                <td class="px-4 py-2.5 font-mono text-xs">
                  {{ entry.duration_milliseconds }} ms
                </td>
                <td class="px-4 py-2.5 font-mono text-xs">
                  {{ entry.prompt_chars }} karakter
                </td>
                <td class="px-4 py-2.5">
                  {{ entry.stream ? 'ya' : 'tidak' }}
                </td>
              </tr>
            </tbody>
          </table>
        </UCard>
      </UContainer>
    </template>
  </UDashboardPanel>
</template>
