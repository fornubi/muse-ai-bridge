<script setup lang="ts">
import type { DropdownMenuItem } from '@nuxt/ui'

const props = defineProps<{
  projectId: string
  title?: string | null
}>()

const { deleteProject } = useProjectActions()

const displayTitle = computed(() => props.title || props.projectId)

const items = computed<DropdownMenuItem[][]>(() => [[
  {
    label: 'Lepas project',
    icon: 'i-lucide-trash',
    color: 'error' as const,
    onSelect: () => deleteProject(props.projectId)
  }
]])
</script>

<template>
  <UDropdownMenu
    :items="items"
    :content="{ align: 'end' }"
    :ui="{ content: 'min-w-44' }"
  >
    <UButton
      color="neutral"
      variant="ghost"
      trailing-icon="i-lucide-chevron-down"
      :label="displayTitle"
      class="group min-w-0 max-w-3xs data-[state=open]:bg-elevated"
      :ui="{
        trailingIcon: 'text-dimmed shrink-0 group-data-[state=open]:rotate-180 transition-transform duration-200'
      }"
    />
  </UDropdownMenu>
</template>
