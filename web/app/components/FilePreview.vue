<script setup lang="ts">
import type { SyncEntry } from '~/composables/api'

// A file's preview, drawn by nib-server (previews.rs) with the tablet's own
// drawing code: a notebook's first page, a PDF's page, an EPUB's cover. The
// type's icon for folders and other files, until the picture arrives, and if
// it can't be drawn (a server built without PDF and EPUB previews says 404).

const props = defineProps<{
  entry: SyncEntry
  icon: string
  /** The hash of the file's notes (`<file>.nib`): they say which page a PDF shows. */
  notes?: string | null
}>()

const PREVIEWED = new Set(['ink', 'map', 'pdf', 'epub', 'png', 'jpg', 'jpeg', 'gif', 'bmp', 'tif', 'tiff'])

const src = computed(() => {
  const e = props.entry
  const ext = e.path.slice(e.path.lastIndexOf('.') + 1).toLowerCase()
  if (e.kind !== 'file' || !PREVIEWED.has(ext)) return null
  // The contents are in the address, so a changed file is a new picture
  // rather than the one the browser already has. The server ignores `v`.
  const v = [e.hash, props.notes].filter(Boolean).join('.')
  return `/api/files/preview?path=${encodeURIComponent(e.path)}&v=${v}`
})

const loaded = ref(false)
const failed = ref(false)
watch(src, () => {
  loaded.value = false
  failed.value = false
})
</script>

<template>
  <div
    class="relative flex aspect-4/5 items-center justify-center overflow-hidden rounded-md border border-default"
    :class="entry.kind === 'folder' ? 'bg-elevated' : 'bg-white'"
  >
    <UIcon
      v-if="!loaded"
      :name="icon"
      class="size-10 text-muted"
    />
    <img
      v-if="src && !failed"
      :src="src"
      alt=""
      loading="lazy"
      decoding="async"
      class="absolute inset-0 size-full object-contain"
      :class="loaded ? '' : 'invisible'"
      @load="loaded = true"
      @error="failed = true"
    >
  </div>
</template>
