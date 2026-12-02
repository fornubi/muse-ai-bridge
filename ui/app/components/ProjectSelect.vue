<script setup lang="ts">
const { projects } = useBridgeProjects()

const project = defineModel<string>({ default: 'default' })

const isNew = ref(false)
const newName = ref('')

/// Display names are Title Case; the value stays the lowercase id.
function titleCase(id: string): string {
  return id.split(/[-_ ]+/).filter(Boolean).map(word => word.charAt(0).toUpperCase() + word.slice(1)).join(' ')
}

const items = computed(() => [
  ...projects.value.map(project => ({ label: titleCase(project.id), value: project.id, icon: 'i-lucide-message-circle' })),
  { label: 'Project baru…', value: '__new__', icon: 'i-lucide-plus' }
])

function onSelect(value: string) {
  if (value === '__new__') {
    isNew.value = true
    return
  }
  isNew.value = false
  project.value = value
}

function confirmNew() {
  const name = newName.value.trim()
  if (!PROJECT_RE.test(name)) return
  project.value = name
  newName.value = ''
  isNew.value = false
}
</script>

<template>
  <div class="flex items-center gap-1">
    <USelectMenu
      :model-value="project"
      :items="items"
      value-key="value"
      size="sm"
      color="neutral"
      variant="ghost"
      class="data-[state=open]:bg-elevated"
      :ui="{
        content: 'w-80 max-w-[90vw]',
        trailingIcon: 'group-data-[state=open]:rotate-180 transition-transform duration-200'
      }"
      @update:model-value="onSelect"
    />
    <template v-if="isNew">
      <UInput
        v-model="newName"
        placeholder="Nama project baru"
        size="sm"
        class="w-40"
        autofocus
        @keydown.enter="confirmNew"
      />
      <UButton
        icon="i-lucide-check"
        color="neutral"
        variant="ghost"
        size="sm"
        aria-label="Buat project"
        :disabled="!PROJECT_RE.test(newName.trim())"
        @click="confirmNew"
      />
    </template>
  </div>
</template>
