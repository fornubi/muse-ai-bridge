<script setup lang="ts">
import type { BridgeAccount } from '~/composables/useBridge'
import { LazyModalConfirm } from '#components'

const toast = useToast()
const overlay = useOverlay()
const route = useRoute()
const { accounts, loginInProgress, refresh: refreshAccounts, deleteAccount } = useBridgeAccounts()
const { projects, refresh: refreshProjects } = useBridgeProjects()

const banner = ref<{ kind: 'success' | 'error', text: string } | null>(null)

async function load() {
  try {
    await refreshAccounts()
  } catch (error) {
    banner.value = { kind: 'error', text: `Gagal memuat akun: ${(error as Error).message}` }
  }
}

async function removeAccount(a: BridgeAccount) {
  const modal = overlay.create(LazyModalConfirm, {
    props: {
      title: 'Hapus akun',
      description: `Akun "${a.name}" (${a.id}), ${a.project_count} project, dan semua chat-nya akan dihapus permanen beserta folder profiles/${a.id}/.`,
      color: 'error'
    }
  })
  const instance = modal.open()
  const result = await instance.result
  if (!result) return

  try {
    const response = await deleteAccount(a.id)
    banner.value = { kind: 'success', text: `Akun "${a.name}" dihapus (${response.projects} project, ${response.messages} chat, ${response.logs} log).` }
    await refreshProjects()
    // The open chat may have belonged to a project of the deleted
    // account; if it is no longer listed, go home.
    const param = route.params.id as string | undefined
    if (param) {
      const visible = THREAD_UUID_RE.test(param)
        ? projects.value.some(project => threadUuidOf(project.url) === param.toLowerCase())
        : projects.value.some(project => project.id === param)
      if (!visible) await navigateTo('/')
    }
  } catch (error) {
    banner.value = { kind: 'error', text: `Gagal menghapus akun: ${(error as Error).message}` }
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
    id="accounts"
    class="min-h-0"
    :ui="{ body: 'p-0 sm:p-0' }"
  >
    <template #header>
      <Navbar>
        <template #title>
          <span class="text-sm font-medium text-highlighted truncate">Akun muse.ai</span>
        </template>
      </Navbar>
    </template>

    <template #body>
      <UContainer class="flex-1 flex flex-col gap-4 sm:gap-6 py-6">
        <p class="text-sm text-muted">
          Akun muse.ai yang terdaftar di bridge. Setiap akun memakai folder profil browser sendiri dan project-nya sendiri; ganti akun dari tombol akun di kiri bawah.
        </p>

        <UAlert
          v-if="banner"
          :color="banner.kind === 'error' ? 'error' : 'success'"
          variant="subtle"
          :icon="banner.kind === 'error' ? 'i-lucide-alert-circle' : 'i-lucide-check-circle-2'"
          :description="banner.text"
        />

        <UCard :ui="{ body: 'p-0 sm:p-0 overflow-x-auto' }">
          <table class="w-full text-sm min-w-[700px]">
            <thead>
              <tr class="border-b border-default text-left text-xs uppercase tracking-wide text-muted">
                <th class="px-4 py-3 font-medium">
                  Akun
                </th>
                <th class="px-4 py-3 font-medium">
                  Status
                </th>
                <th class="px-4 py-3 font-medium">
                  Project
                </th>
                <th class="px-4 py-3 font-medium">
                  Folder profil
                </th>
                <th class="px-4 py-3 font-medium" />
              </tr>
            </thead>
            <tbody>
              <tr v-if="!accounts.length">
                <td colspan="5" class="px-4 py-6 text-center text-muted">
                  Belum ada akun.
                </td>
              </tr>
              <tr v-for="account in accounts" :key="account.id" class="border-b border-default last:border-b-0">
                <td class="px-4 py-3">
                  <span class="font-medium">{{ account.name }}</span>
                  <span class="text-muted font-mono text-xs"> ~ {{ account.id }}</span>
                </td>
                <td class="px-4 py-3">
                  <UBadge v-if="account.active" color="success" variant="subtle" label="Aktif" />
                  <UBadge v-else-if="loginInProgress === account.id" color="warning" variant="subtle" label="Login berlangsung" />
                  <span v-else class="text-muted">—</span>
                </td>
                <td class="px-4 py-3 font-mono text-xs">
                  {{ account.project_count }}
                </td>
                <td class="px-4 py-3 font-mono text-xs break-all">
                  {{ account.profile_dir }}
                </td>
                <td class="px-4 py-3 text-right">
                  <UTooltip text="Switch dulu ke akun lain" :disabled="!account.active">
                    <UButton
                      icon="i-lucide-x"
                      color="error"
                      variant="ghost"
                      size="sm"
                      :disabled="account.active"
                      :aria-label="`Hapus akun ${account.name}`"
                      @click="removeAccount(account)"
                    />
                  </UTooltip>
                </td>
              </tr>
            </tbody>
          </table>
          <p class="text-xs text-muted px-4 py-3 border-t border-default">
            Menghapus akun juga menghapus semua project dan chat milik akun itu beserta folder profilnya. Side chat di muse.ai tidak ikut terhapus.
          </p>
        </UCard>
      </UContainer>
    </template>
  </UDashboardPanel>
</template>
