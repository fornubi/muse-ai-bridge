<script setup lang="ts">
import type { DropdownMenuItem } from '@nuxt/ui'

const toast = useToast()
const route = useRoute()
const sidebarOpen = ref(false)
const searchOpen = ref(false)

const { load: loadKey } = useBridgeKey()
const { checkConnection } = useConnectionStatus()
const { projects, refresh: refreshProjects } = useBridgeProjects()
const { accounts, activeId, switching, refresh: refreshAccounts, switchAccount, addAccount, startLogin, finishLogin, cancelLogin } = useBridgeAccounts()
const { deleteProject } = useProjectActions()

const activeAccount = computed(() => accounts.value.find(account => account.id === activeId.value) ?? null)

/// Initials for the user-button avatar (up to 2 letters of the name).
const initials = computed(() => {
  const name = activeAccount.value?.name ?? ''
  const letters = name.replace(/[^A-Za-z0-9 ]/g, '').split(' ').filter(Boolean).map(word => word[0]).join('')
  return (letters || 'M').slice(0, 2).toUpperCase()
})

/// KoperTrack-style user menu: label, account list (check = active),
/// then "Tambah akun".
const accountMenuItems = computed<DropdownMenuItem[][]>(() => [
  accounts.value.map(account => ({
    label: account.name,
    icon: 'i-lucide-user-round',
    type: 'checkbox' as const,
    checked: account.id === activeId.value,
    onSelect: () => onSelectAccount(account.id)
  })),
  [{
    label: 'Tambah akun',
    icon: 'i-lucide-user-round-plus',
    onSelect: () => {
      addAccountOpen.value = true
    }
  }]
])

const chats = computed(() => (projects.value ?? []).map(project => ({
  id: project.id,
  label: project.id,
  to: chatUrlFor(project),
  icon: 'i-lucide-message-circle',
  createdAt: project.updated || new Date().toISOString()
})))

const { groups } = useChats(chats)

const items = computed(() => groups.value?.flatMap((group) => {
  return [{
    label: group.label,
    type: 'label' as const
  }, ...group.items.map(item => ({
    ...item,
    slot: 'chat' as const,
    icon: undefined,
    class: item.label === 'Untitled' ? 'text-muted' : ''
  }))]
}))

const navItems = [
  { label: 'Status', to: '/status', icon: 'i-lucide-activity' },
  { label: 'Projects', to: '/projects', icon: 'i-lucide-folder' },
  { label: 'Logs', to: '/logs', icon: 'i-lucide-scroll-text' },
  { label: 'Config', to: '/config', icon: 'i-lucide-settings' }
]

function getChatActions(item: { id: string, label: string }): DropdownMenuItem[][] {
  return [[
    {
      label: 'Lepas project',
      icon: 'i-lucide-trash',
      color: 'error' as const,
      onSelect: () => deleteProject(item.id)
    }
  ]]
}

const accountMenuOpen = ref(false)
const addAccountOpen = ref(false)
const addAccountName = ref('')
const addAccountStep = ref<'form' | 'login'>('form')
const addAccountId = ref('')
const addAccountBusy = ref(false)
const addAccountError = ref('')
const loginNotReady = ref(false)

function resetAddAccount() {
  addAccountName.value = ''
  addAccountStep.value = 'form'
  addAccountId.value = ''
  addAccountBusy.value = false
  addAccountError.value = ''
  loginNotReady.value = false
}

async function createAccountAndLogin() {
  const name = addAccountName.value.trim()
  if (!name || addAccountBusy.value) return
  const id = toAccountId(name)
  if (!id) {
    addAccountError.value = 'Nama akun harus mengandung huruf atau angka.'
    return
  }
  addAccountBusy.value = true
  addAccountError.value = ''
  loginNotReady.value = false
  try {
    await addAccount(id, name)
    addAccountId.value = id
    await startLogin(id)
    addAccountStep.value = 'login'
  } catch (error) {
    addAccountError.value = (error as Error).message
  } finally {
    addAccountBusy.value = false
  }
}

async function confirmLoggedIn() {
  if (!addAccountId.value || addAccountBusy.value) return
  addAccountBusy.value = true
  addAccountError.value = ''
  loginNotReady.value = false
  try {
    const response = await finishLogin(addAccountId.value)
    if (!response.logged_in) {
      loginNotReady.value = true
      return
    }
    const id = addAccountId.value
    addAccountOpen.value = false
    resetAddAccount()
    await onSelectAccount(id)
  } catch (error) {
    addAccountError.value = (error as Error).message
  } finally {
    addAccountBusy.value = false
  }
}

/// Close the dialog; when the login window is still open, close it too
/// so no orphan Edge window is left behind.
async function closeAddAccount() {
  if (addAccountStep.value === 'login' && addAccountId.value) {
    const id = addAccountId.value
    addAccountOpen.value = false
    resetAddAccount()
    await cancelLogin(id).catch(() => {})
  } else {
    addAccountOpen.value = false
    resetAddAccount()
  }
}

// Closing the dialog with X / Escape while the login window is open
// cancels the login as well.
watch(addAccountOpen, (open) => {
  if (!open && addAccountStep.value === 'login' && addAccountId.value) {
    const id = addAccountId.value
    resetAddAccount()
    void cancelLogin(id).catch(() => {})
  }
})

async function onSelectAccount(id: string) {
  if (!id || id === activeId.value || switching.value) return
  try {
    const acc = await switchAccount(id)
    toast.add({ title: 'Akun diganti', description: `Akun aktif sekarang "${acc.name}".`, icon: 'i-lucide-user-round-check' })
    await refreshProjects()
    // The list now shows only the new account's projects; if the open
    // chat belongs to a project that is no longer listed, go home.
    const param = route.params.id as string | undefined
    if (param) {
      const visible = THREAD_UUID_RE.test(param)
        ? projects.value.some(project => threadUuidOf(project.url) === param.toLowerCase())
        : projects.value.some(project => project.id === param)
      if (!visible) await navigateTo('/')
    }
    checkConnection()
  } catch (error) {
    toast.add({ description: `Gagal ganti akun: ${(error as Error).message}`, icon: 'i-lucide-alert-circle', color: 'error' })
    // Snap the selector back to the account that is still active.
    await refreshAccounts().catch(() => {})
  }
}

onMounted(async () => {
  loadKey()
  try {
    await refreshProjects()
  } catch (error) {
    toast.add({ description: `Gagal memuat project: ${(error as Error).message}`, icon: 'i-lucide-alert-circle', color: 'error' })
  }
  // Silent: no key / wrong key yet means no accounts to show; the key
  // is set on the Config page.
  await refreshAccounts().catch(() => {})
})

defineShortcuts({
  meta_o: () => navigateTo('/'),
  meta_k: () => {
    searchOpen.value = true
  }
})
</script>

<template>
  <UDashboardGroup unit="rem">
    <UDashboardSidebar
      id="default"
      v-model:open="sidebarOpen"
      :min-size="12"
      collapsible
      resizable
      :menu="{ inset: true }"
      :ui="{ footer: 'px-0' }"
      class="border-r-0 py-4 dark:[--ui-bg-elevated:var(--ui-color-neutral-900)]"
    >
      <template #header="{ collapsed }">
        <NuxtLink
          v-if="!collapsed"
          to="/"
          class="flex items-end gap-0.5 outline-primary/25 focus-visible:outline-3 rounded-md"
        >
          <Logo class="h-8 w-auto shrink-0" />
          <span class="text-xl font-bold text-highlighted">Muse Bridge</span>
        </NuxtLink>

        <UDashboardSidebarCollapse class="ms-auto" />
      </template>

      <template #default="{ collapsed }">
        <UNavigationMenu
          :items="[{
            label: 'Chat baru',
            to: '/',
            kbds: ['meta', 'o'],
            icon: 'i-lucide-circle-plus'
          }, {
            label: 'Cari',
            icon: 'i-lucide-search',
            kbds: ['meta', 'k'],
            onSelect: () => {
              searchOpen = true
            }
          }]"
          :collapsed="collapsed"
          orientation="vertical"
        >
          <template #item-trailing="{ item }">
            <div v-if="item.kbds?.length" class="flex items-center gap-px opacity-0 group-hover:opacity-100 transition-opacity">
              <UKbd
                v-for="shortcut in item.kbds"
                :key="shortcut"
                :value="shortcut"
                size="sm"
                variant="soft"
                class="bg-accented/50"
              />
            </div>
          </template>
        </UNavigationMenu>

        <UNavigationMenu
          :items="navItems"
          :collapsed="collapsed"
          orientation="vertical"
        />

        <UNavigationMenu
          v-if="!collapsed"
          :items="items"
          :collapsed="collapsed"
          orientation="vertical"
          :ui="{
            link: 'overflow-hidden pr-7.5',
            linkTrailing: 'translate-x-full group-hover:opacity-100 group-has-data-[state=open]:translate-x-0 transition-transform ms-0 absolute inset-e-px'
          }"
        >
          <template #chat-trailing="{ item }">
            <UDropdownMenu
              :items="getChatActions(item as { id: string, label: string })"
              :content="{ align: 'end' }"
            >
              <UButton
                as="div"
                icon="i-lucide-ellipsis"
                color="neutral"
                variant="link"
                size="sm"
                class="rounded-[5px] hover:bg-accented/50 focus-visible:bg-accented/50 data-[state=open]:bg-accented/50"
                aria-label="Aksi project"
                tabindex="-1"
                @click.stop.prevent
              />
            </UDropdownMenu>
          </template>
        </UNavigationMenu>
      </template>

      <template #footer="{ collapsed }">
        <div class="flex flex-col gap-2">
          <UDropdownMenu
            v-model:open="accountMenuOpen"
            :items="accountMenuItems"
            :content="{ align: 'center', side: 'top', collisionPadding: 12 }"
            :ui="{ content: 'w-56' }"
            :class="collapsed ? 'w-auto self-center' : 'w-full'"
          >
            <template #content-top>
              <div class="flex items-center justify-between px-3 py-2">
                <span class="text-xs font-medium text-muted">Akun muse.ai</span>
                <UButton
                  icon="i-lucide-settings"
                  color="neutral"
                  variant="ghost"
                  size="xs"
                  aria-label="Kelola akun"
                  @click="accountMenuOpen = false; navigateTo('/accounts')"
                />
              </div>
            </template>
            <button type="button" class="flex items-center gap-2 p-1.5 rounded-lg hover:bg-accented transition-all text-left select-none cursor-pointer focus:outline-none" :class="collapsed ? 'justify-center size-10' : 'w-full justify-between px-3'">
              <UAvatar :text="initials" size="sm" class="shrink-0" />
              <div v-if="!collapsed" class="flex flex-col min-w-0 flex-1 leading-tight">
                <span class="text-xs font-semibold truncate">{{ activeAccount?.name ?? 'Belum ada akun' }}</span>
                <span class="text-[10px] text-muted truncate mt-0.5">{{ switching ? 'Mengganti akun…' : 'muse.ai' }}</span>
              </div>
              <UIcon v-if="!collapsed" name="i-lucide-chevrons-up-down" class="size-4 text-muted shrink-0" />
            </button>
          </UDropdownMenu>
          <span v-if="!collapsed && switching" class="px-3 text-xs text-muted">Mengganti akun, browser restart…</span>
        </div>
      </template>
    </UDashboardSidebar>

    <UDashboardSearch
      v-model:open="searchOpen"
      placeholder="Cari project..."
      :groups="[{
        id: 'links',
        items: [{
          label: 'Chat baru',
          to: '/',
          icon: 'i-lucide-circle-plus',
          kbds: ['meta', 'o']
        }]
      }, ...groups]"
    />

    <div class="flex-1 flex m-4 lg:ml-0 rounded-lg ring ring-default bg-default/75 shadow-sm min-w-0 overflow-hidden">
      <slot />
    </div>
  </UDashboardGroup>

  <UModal v-model:open="addAccountOpen" title="Tambah akun muse.ai">
    <template #body>
      <div v-if="addAccountStep === 'form'" class="flex flex-col gap-3">
        <p class="text-sm text-muted">
          Nama untuk akun baru. Setelah akun dibuat, jendela login muse.ai akan dibuka.
        </p>
        <UInput
          v-model="addAccountName"
          placeholder="cth: kerja"
          autocomplete="off"
          @keyup.enter="createAccountAndLogin"
        />
        <UAlert v-if="addAccountError" color="error" variant="subtle" :description="addAccountError" />
      </div>
      <div v-else class="flex flex-col gap-3">
        <p class="text-sm">
          Jendela login muse.ai sudah dibuka. Login dengan akun <b>{{ addAccountName }}</b> di jendela itu sampai halaman chat terlihat, lalu klik tombol di bawah.
        </p>
        <UAlert v-if="loginNotReady" color="warning" variant="subtle" title="Belum terdeteksi login" description="Pastikan sudah login di jendela muse.ai sampai halaman chat terlihat, lalu coba lagi." />
        <UAlert v-if="addAccountError" color="error" variant="subtle" :description="addAccountError" />
      </div>
    </template>
    <template #footer>
      <div class="flex gap-2 justify-end w-full">
        <template v-if="addAccountStep === 'form'">
          <UButton label="Batal" color="neutral" variant="ghost" @click="addAccountOpen = false" />
          <UButton label="Buat akun & buka login" color="primary" :loading="addAccountBusy" :disabled="!addAccountName.trim()" @click="createAccountAndLogin" />
        </template>
        <template v-else>
          <UButton label="Batalkan login" color="neutral" variant="ghost" :loading="addAccountBusy" @click="closeAddAccount" />
          <UButton label="Saya sudah login" color="primary" :loading="addAccountBusy" @click="confirmLoggedIn" />
        </template>
      </div>
    </template>
  </UModal>
</template>
