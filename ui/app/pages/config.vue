<script setup lang="ts">
import type { BridgeConfig, BridgeProbe } from '~/composables/useBridge'

const toast = useToast()
const { key, load: loadKey, save: saveKey } = useBridgeKey()
const { checkConnection } = useConnectionStatus()
const config = ref<BridgeConfig | null>(null)
const banner = ref<{ kind: 'success' | 'error', text: string } | null>(null)
const selectorValues = ref<Record<string, string>>({})
const keyInput = ref("")
const probeResult = ref<BridgeProbe | null>(null)
const probing = ref(false)
const identityText = ref('')
const identityDefault = ref('')
const browserPath = ref('')

async function loadConfig() {
  try {
    const cfg = await bridgeFetch<BridgeConfig>('/api/config')
    config.value = cfg
    selectorValues.value = { ...cfg.selectors }
    identityText.value = cfg.identity_instruction ?? ''
    identityDefault.value = cfg.identity_instruction_default ?? ''
    browserPath.value = cfg.browser_path ?? ''
    banner.value = null
  } catch (error) {
    banner.value = { kind: 'error', text: `Gagal memuat config: ${(error as Error).message}` }
  }
}

async function saveToken() {
  saveKey(keyInput.value)
  toast.add({ title: "Token disimpan", description: "Token dipakai untuk semua panggilan API.", icon: "i-lucide-key-round" })
  await checkConnection()
}

async function saveSelectors() {
  const payload: Record<string, string> = {}
  for (const name of config.value?.selector_names ?? []) {
    payload[name] = (selectorValues.value[name] ?? '').trim()
  }
  try {
    await bridgeFetch('/api/selectors', { method: 'PUT', body: payload })
    banner.value = { kind: 'success', text: 'Selector disimpan dan langsung dipakai.' }
  } catch (error) {
    banner.value = { kind: 'error', text: `Gagal menyimpan: ${(error as Error).message}` }
  }
}

async function saveIdentity() {
  try {
    const cfg = await bridgeFetch<BridgeConfig>('/api/config', { method: 'PUT', body: { identity_instruction: identityText.value } })
    identityText.value = cfg.identity_instruction ?? ''
    identityDefault.value = cfg.identity_instruction_default ?? ''
    banner.value = { kind: 'success', text: 'Identitas disimpan. Berlaku untuk thread baru.' }
  } catch (error) {
    banner.value = { kind: 'error', text: `Gagal menyimpan identitas: ${(error as Error).message}` }
  }
}

async function saveBrowser() {
  try {
    const cfg = await bridgeFetch<BridgeConfig>('/api/config', { method: 'PUT', body: { browser_path: browserPath.value } })
    browserPath.value = cfg.browser_path ?? ''
    banner.value = { kind: 'success', text: 'Browser disimpan. Berlaku setelah server di-restart.' }
  } catch (error) {
    banner.value = { kind: 'error', text: `Gagal menyimpan browser: ${(error as Error).message}` }
  }
}

function restoreIdentityDefault() {
  identityText.value = identityDefault.value
}

async function runProbe() {
  probing.value = true
  probeResult.value = null
  try {
    probeResult.value = await bridgeFetch<BridgeProbe>('/api/probe', { method: 'POST' })
  } catch (error) {
    banner.value = { kind: 'error', text: `Probe gagal: ${(error as Error).message}` }
  } finally {
    probing.value = false
  }
}

onMounted(() => {
  loadKey()
  keyInput.value = key.value
  loadConfig()
})
</script>

<template>
  <UDashboardPanel
    id="config"
    class="min-h-0"
    :ui="{ body: 'p-0 sm:p-0' }"
  >
    <template #header>
      <Navbar>
        <template #title>
          <span class="text-sm font-medium text-highlighted truncate">Config</span>
        </template>
      </Navbar>
    </template>

    <template #body>
      <UContainer class="flex-1 flex flex-col gap-4 sm:gap-6 py-6">
        <p class="text-sm text-muted">
          Selector CSS untuk halaman chat muse.ai. Disimpan ke <code>selectors.json</code>.
        </p>

        <UAlert
          v-if="banner"
          :color="banner.kind === 'error' ? 'error' : 'success'"
          variant="subtle"
          :icon="banner.kind === 'error' ? 'i-lucide-alert-circle' : 'i-lucide-check-circle-2'"
          :description="banner.text"
        />

        <UCard>
          <template #header>
            <span class="text-sm font-medium">Token akses</span>
          </template>
          <div class="flex flex-col gap-3 sm:flex-row sm:items-center">
            <UInput
              v-model="keyInput"
              type="password"
              placeholder="BRIDGE_API_KEY"
              autocomplete="off"
              class="flex-1 font-mono"
            />
            <UButton label="Simpan token" color="primary" @click="saveToken" />
          </div>
          <p class="text-xs text-muted mt-3">
            Token disimpan di localStorage browser ini dan dipakai untuk semua panggilan API. Isi dengan BRIDGE_API_KEY yang sama seperti di .env server.
          </p>
        </UCard>

        <UCard>
          <template #header>
            <span class="text-sm font-medium">Identitas</span>
          </template>
          <UTextarea
            v-model="identityText"
            :rows="3"
            placeholder="Instruksi identitas…"
            class="w-full"
          />
          <div class="flex gap-2 flex-wrap mt-3">
            <UButton label="Simpan identitas" color="primary" @click="saveIdentity" />
            <UButton label="Pulihkan default" color="neutral" variant="outline" @click="restoreIdentityDefault" />
          </div>
          <p class="text-xs text-muted mt-3">
            Instruksi ini otomatis dikirim sebagai pesan pertama saat sebuah project memulai thread baru, supaya muse.ai menjawab sebagai identitas di atas. Kosongkan untuk menonaktifkan.
          </p>
        </UCard>

        <UCard>
          <template #header>
            <span class="text-sm font-medium">Browser</span>
          </template>
          <UInput
            v-model="browserPath"
            placeholder="C:\Program Files\Google\Chrome\Application\chrome.exe"
            class="w-full font-mono"
          />
          <div class="flex gap-2 flex-wrap mt-3">
            <UButton label="Simpan browser" color="primary" @click="saveBrowser" />
          </div>
          <p class="text-xs text-muted mt-3">
            Path lengkap ke executable browser Chromium (Chrome, Brave, atau Edge). Kosongkan untuk memakai discovery otomatis. Berlaku setelah server di-restart; ganti browser berarti login ulang sekali di profil browser baru.
          </p>
        </UCard>

        <UCard>
          <div class="flex flex-col gap-3">
            <div v-for="name in config?.selector_names ?? []" :key="name" class="grid grid-cols-[110px_1fr] gap-3 items-center">
              <label :for="`sel-${name}`" class="font-mono text-xs text-muted">{{ name }}</label>
              <UInput :id="`sel-${name}`" v-model="selectorValues[name]" class="font-mono" />
            </div>
          </div>
          <div class="flex gap-2 flex-wrap mt-4">
            <UButton label="Simpan selector" color="primary" @click="saveSelectors" />
            <UButton label="Muat ulang" color="neutral" variant="outline" @click="loadConfig" />
            <UButton label="Probe halaman" color="neutral" variant="outline" :loading="probing" @click="runProbe" />
          </div>
          <p class="text-xs text-muted mt-3">
            Untuk login, hentikan server lalu jalankan <code>cargo run -- login</code> di terminal.
          </p>
        </UCard>

        <UCard v-if="probeResult">
          <template #header>
            <span class="text-sm font-medium">Hasil probe</span>
          </template>
          <table class="w-full text-sm">
            <thead>
              <tr class="border-b border-default text-left text-xs uppercase tracking-wide text-muted">
                <th class="py-2 font-medium">
                  Selector
                </th>
                <th class="py-2 font-medium">
                  Cocok
                </th>
              </tr>
            </thead>
            <tbody>
              <tr v-for="(count, name) in probeResult.counts" :key="name" class="border-b border-default last:border-b-0">
                <td class="py-2 font-mono text-xs">
                  {{ name }}
                </td>
                <td class="py-2 font-mono text-xs" :class="count === 0 ? 'text-error' : ''">
                  {{ count }}
                </td>
              </tr>
            </tbody>
          </table>
          <p class="text-xs text-muted mt-3">
            HTML halaman disimpan ke {{ probeResult.html_path }}
          </p>
          <UAlert
            v-if="probeResult.counts.input === 0 || probeResult.counts.reply === 0"
            color="error"
            variant="subtle"
            icon="i-lucide-alert-circle"
            description="input atau reply tidak ditemukan. Cek probe.html lalu edit selector."
            class="mt-3"
          />
        </UCard>

        <UCard v-if="config">
          <template #header>
            <span class="text-sm font-medium">Pengaturan ~ edit di .env lalu restart</span>
          </template>
          <div class="text-sm">
            Halaman chat: {{ config.chat_url }}
          </div>
          <div class="text-sm mt-1">
            Model: {{ config.model_name }} · Timeout balasan: {{ config.reply_timeout }}s · Diam sebelum selesai: {{ config.settle_seconds }}s
          </div>
        </UCard>
      </UContainer>
    </template>
  </UDashboardPanel>
</template>
