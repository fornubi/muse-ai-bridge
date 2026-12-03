<script setup lang="ts">
import type { BridgeProject } from '~/composables/useBridge'

const toast = useToast()
const { projects, current, refresh } = useBridgeProjects()
const { deleteProject } = useProjectActions()

const banner = ref<{ kind: 'success' | 'error', text: string } | null>(null)
const folders = ref<Record<string, string>>({})
const urls = ref<Record<string, string>>({})

/// Placeholder for the side-chat URL input. Kept as a script constant
/// (not an inline template string) because `//` inside a template
/// attribute value breaks vue-tsc scope for the rows below (TS2304).
const SIDE_CHAT_URL_PLACEHOLDER = 'https://muse.ai/thread/...'

function syncInputs(list: BridgeProject[]) {
  for (const project of list) {
    folders.value[project.id] = project.folder ?? ''
    urls.value[project.id] = project.url ?? ''
  }
}

async function load() {
  try {
    await refresh()
    syncInputs(projects.value)
  } catch (error) {
    banner.value = { kind: 'error', text: `Gagal memuat project: ${(error as Error).message}` }
  }
}

async function saveFolder(project_id: string) {
  const folder = (folders.value[project_id] ?? '').trim()
  if (!folder) {
    banner.value = { kind: 'error', text: 'Isi nama folder dulu.' }
    return
  }
  try {
    await bridgeFetch(`/api/projects/${encodeURIComponent(project_id)}`, { method: 'PUT', body: { folder } })
    banner.value = { kind: 'success', text: `Project "${project_id}" sekarang memakai folder "${folder}".` }
    load()
  } catch (error) {
    banner.value = { kind: 'error', text: `Gagal menyimpan folder: ${(error as Error).message}` }
  }
}

async function saveUrl(project_id: string) {
  const url = (urls.value[project_id] ?? '').trim()
  if (!url) {
    banner.value = { kind: 'error', text: 'Isi dengan link side chat muse.ai.' }
    return
  }
  try {
    await bridgeFetch(`/api/projects/${encodeURIComponent(project_id)}`, { method: 'PUT', body: { url } })
    banner.value = { kind: 'success', text: `Project "${project_id}" sekarang memakai side chat itu.` }
    load()
  } catch (error) {
    banner.value = { kind: 'error', text: `Gagal menyimpan side chat: ${(error as Error).message}` }
  }
}

async function release(project_id: string) {
  const ok = await deleteProject(project_id)
  if (ok) {
    banner.value = { kind: 'success', text: `Project "${project_id}" dilepas.` }
    load()
  }
}

let timer: ReturnType<typeof setInterval> | undefined

onMounted(() => {
  load()
  timer = setInterval(load, 5000)
})

onUnmounted(() => {
  clearInterval(timer)
})
</script>

<template>
  <UDashboardPanel
    id="projects"
    class="min-h-0"
    :ui="{ body: 'p-0 sm:p-0' }"
  >
    <template #header>
      <Navbar>
        <template #title>
          <span class="text-sm font-medium text-highlighted truncate">Projects</span>
        </template>
      </Navbar>
    </template>

    <template #body>
      <UContainer class="flex-1 flex flex-col gap-4 sm:gap-6 py-6">
        <p class="text-sm text-muted">
          Peta project ke side chat muse.ai. Project baru otomatis dibuat saat pertama kali dikirim.
        </p>

        <UAlert
          v-if="banner"
          :color="banner.kind === 'error' ? 'error' : 'success'"
          variant="subtle"
          :icon="banner.kind === 'error' ? 'i-lucide-alert-circle' : 'i-lucide-check-circle-2'"
          :description="banner.text"
        />

        <UCard :ui="{ body: 'p-0 sm:p-0 overflow-x-auto' }">
          <table class="w-full text-sm min-w-[900px]">
            <thead>
              <tr class="border-b border-default text-left text-xs uppercase tracking-wide text-muted">
                <th class="px-4 py-3 font-medium">
                  Project
                </th>
                <th class="px-4 py-3 font-medium">
                  Folder di root file
                </th>
                <th class="px-4 py-3 font-medium">
                  Side chat
                </th>
                <th class="px-4 py-3 font-medium">
                  Terakhir diperbarui
                </th>
                <th class="px-4 py-3 font-medium" />
              </tr>
            </thead>
            <tbody>
              <tr v-if="!projects.length">
                <td colspan="5" class="px-4 py-6 text-center text-muted">
                  Belum ada project.
                </td>
              </tr>
              <tr v-for="project in projects" :key="project.id" class="border-b border-default last:border-b-0 align-top">
                <td class="px-4 py-3 font-mono text-xs break-all">
                  {{ project.id }}
                  <span v-if="project.id === current" class="text-muted"> ~ aktif</span>
                </td>
                <td class="px-4 py-3">
                  <div class="flex items-center gap-2">
                    <UInput v-model="folders[project.id]" :placeholder="project.id" spellcheck="false" size="sm" class="w-44 font-mono" />
                    <UButton label="Simpan" size="sm" color="neutral" variant="outline" @click="saveFolder(project.id)" />
                  </div>
                </td>
                <td class="px-4 py-3">
                  <div class="flex items-center gap-2">
                    <UInput v-model="urls[project.id]" :placeholder="SIDE_CHAT_URL_PLACEHOLDER" spellcheck="false" size="sm" class="w-60 font-mono" />
                    <UButton label="Simpan" size="sm" color="neutral" variant="outline" @click="saveUrl(project.id)" />
                  </div>
                  <div v-if="!project.url" class="text-xs text-muted mt-1">
                    kosong: dibuat otomatis
                  </div>
                </td>
                <td class="px-4 py-3 font-mono text-xs">
                  {{ project.updated || '-' }}
                </td>
                <td class="px-4 py-3">
                  <UButton label="Lepas" size="sm" color="neutral" variant="outline" @click="release(project.id)" />
                </td>
              </tr>
            </tbody>
          </table>
          <p class="text-xs text-muted px-4 py-3 border-t border-default">
            "Lepas" hanya menghapus peta project di bridge. Side chat di muse.ai tidak ikut terhapus.
          </p>
        </UCard>
      </UContainer>
    </template>
  </UDashboardPanel>
</template>
