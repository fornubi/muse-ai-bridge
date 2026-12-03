<script setup lang="ts">
const toast = useToast()
const input = ref('')
const project = ref('default')
const { pendingFirst } = useBridgeThreads()
const { projects } = useBridgeProjects()

const greeting = computed(() => {
  const hour = new Date().getHours()
  if (hour < 11) return 'Selamat pagi'
  if (hour < 15) return 'Selamat siang'
  if (hour < 19) return 'Selamat sore'
  return 'Selamat malam'
})

const quickChats = [
  {
    label: 'Apa yang bisa kamu bantu?',
    icon: 'i-lucide-sparkles'
  },
  {
    label: 'Baca README.md dan jelaskan proyek ini',
    icon: 'i-lucide-book-open'
  },
  {
    label: 'Buatkan ringkasan file di folder ini',
    icon: 'i-lucide-file-text'
  },
  {
    label: 'Tulis contoh kode Rust',
    icon: 'i-lucide-code'
  }
]

function startChat(text: string) {
  const prompt = text.trim()
  if (!prompt) return
  const project_id = project.value.trim() || 'default'
  if (!PROJECT_RE.test(project_id)) {
    toast.add({ description: 'Nama project hanya huruf, angka, titik, _ atau -', icon: 'i-lucide-alert-circle', color: 'error' })
    return
  }
  pendingFirst.value = { project: project_id, text: prompt }
  input.value = ''
  const target = projects.value.find(candidate => candidate.id === project_id)
  navigateTo(target ? chatUrlFor(target) : `/chat/${project_id}`)
}

function onSubmit(e: Event) {
  e.preventDefault()
  startChat(input.value)
}
</script>

<template>
  <UDashboardPanel
    id="home"
    class="min-h-0"
    :ui="{ body: 'p-0 sm:p-0' }"
  >
    <template #header>
      <Navbar />
    </template>

    <template #body>
      <div class="flex flex-1">
        <UContainer class="flex-1 flex flex-col justify-center gap-4 sm:gap-6 py-8">
          <h1 class="text-3xl sm:text-4xl text-highlighted font-bold">
            {{ greeting }}
          </h1>

          <ChatPrompt
            v-model="input"
            v-model:project="project"
            class="[view-transition-name:chat-prompt]"
            @submit="onSubmit"
          />

          <div class="flex flex-wrap gap-2">
            <UButton
              v-for="quickChat in quickChats"
              :key="quickChat.label"
              :icon="quickChat.icon"
              :label="quickChat.label"
              size="sm"
              color="neutral"
              variant="outline"
              class="rounded-full"
              @click="startChat(quickChat.label)"
            />
          </div>
        </UContainer>
      </div>
    </template>
  </UDashboardPanel>
</template>
