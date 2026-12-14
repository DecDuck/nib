<script setup lang="ts">
import type { FileList as Library, FileView } from '~/composables/api'

// A file's pages, big (nib-server's previews.rs draws them with the tablet's
// own code): a notebook whole, a PDF or EPUB page by page as the tablet's
// reader lays it out, with the notes written on it. ?path= is the file.

const SIDECAR = '.nib'
/** Page widths on screen, in CSS pixels: the zoom steps. */
const WIDTHS = [480, 640, 800, 960, 1200, 1500]

const api = useApi()
const route = useRoute()

const path = computed(() => typeof route.query.path === 'string' ? route.query.path : '')
const name = computed(() => path.value.slice(path.value.lastIndexOf('/') + 1))
const folder = computed(() => {
  const i = path.value.lastIndexOf('/')
  return i < 0 ? '' : path.value.slice(0, i)
})
const back = computed(() => folder.value ? { path: '/files', query: { path: folder.value } } : '/files')

useHead({ title: () => name.value.replace(/\.[^.]+$/, '') || 'View' })

// The library, for the file's contents hash: pages are named by it, so an
// edit on a tablet shows as soon as it syncs.
const { data: library, refresh: relist } = await useAsyncData('files', () => api<Library>('/files'))
const entry = computed(() => library.value?.entries.find(e => e.path === path.value && e.kind === 'file'))
const notes = computed(() => library.value?.entries.find(e => e.path === path.value + SIDECAR))
const version = computed(() => [entry.value?.hash, notes.value?.hash].filter(Boolean).join('.'))

// Keyed by the version: a changed file is counted again.
const { data: view, error, status } = await useAsyncData(
  () => `view:${path.value}:${version.value}`,
  () => api<FileView>('/files/view', { query: { path: path.value } }),
  { server: false }
)
useLive(() => relist())

// Zoom: a page width on screen, kept between visits.
const zoom = useCookie<number>('nib_view_zoom', { default: () => 2, sameSite: 'lax' })
const width = computed(() => WIDTHS[Math.min(Math.max(zoom.value, 0), WIDTHS.length - 1)]!)
// Pixels asked for: sharp on high-density screens (the server rounds up to
// a few widths, so it draws each page once for many screens).
const pixels = ref(0)
onMounted(() => {
  pixels.value = Math.ceil(width.value * (window.devicePixelRatio || 1))
})
watch(width, (w) => {
  pixels.value = Math.ceil(w * (window.devicePixelRatio || 1))
})

function src(page: number) {
  const q = new URLSearchParams({ path: path.value, page: String(page), width: String(pixels.value), v: version.value })
  return `/api/files/page?${q}`
}

const pages = computed(() => view.value?.pages ?? 0)
const aspect = computed(() => view.value?.aspect ?? Math.SQRT2)
const KINDS: Record<FileView['kind'], string> = { notebook: 'Notebook', map: 'Map', pdf: 'PDF', epub: 'EPUB', image: 'Image' }
const kindLabel = computed(() => KINDS[view.value?.kind ?? 'pdf'])

// The page in view: the one nearest the top of the scroller.
const scroller = useTemplateRef<HTMLElement>('scroller')
const current = ref(0)
const pageEls = new Map<number, HTMLElement>()
function pageRef(i: number) {
  return (el: unknown) => {
    if (el instanceof HTMLElement) pageEls.set(i, el)
    else pageEls.delete(i)
  }
}
/** A page's own shape once it arrives (pages of a PDF can differ). */
function fit(e: Event) {
  const img = e.target as HTMLImageElement
  if (img.parentElement && img.naturalWidth) {
    img.parentElement.style.aspectRatio = `${img.naturalWidth} / ${img.naturalHeight}`
  }
}
let observer: IntersectionObserver | undefined
const visible = new Set<number>()
function observe() {
  observer?.disconnect()
  visible.clear()
  if (!scroller.value) return
  observer = new IntersectionObserver((seen) => {
    for (const s of seen) {
      const i = Number((s.target as HTMLElement).dataset.page)
      if (s.isIntersecting) visible.add(i)
      else visible.delete(i)
    }
    if (visible.size) current.value = Math.min(...visible)
  }, { root: scroller.value, rootMargin: '0px 0px -60% 0px' })
  for (const el of pageEls.values()) observer.observe(el)
}
watch([pages, scroller], () => nextTick(observe), { flush: 'post' })
onBeforeUnmount(() => observer?.disconnect())

function go(page: number) {
  const i = Math.min(Math.max(page, 0), pages.value - 1)
  pageEls.get(i)?.scrollIntoView({ block: 'start' })
}
const typed = ref('')
watch(current, (i) => {
  typed.value = String(i + 1)
}, { immediate: true })
function jump() {
  const n = Number.parseInt(typed.value, 10)
  if (Number.isFinite(n)) go(n - 1)
  else typed.value = String(current.value + 1)
}

function setZoom(step: number) {
  // Keep the page in view where it was.
  const keep = current.value
  zoom.value = Math.min(Math.max(zoom.value + step, 0), WIDTHS.length - 1)
  nextTick(() => go(keep))
}

function onKey(e: KeyboardEvent) {
  if (e.target instanceof HTMLInputElement) return
  if (e.key === 'Escape') navigateTo(back.value)
  else if (e.key === '+' || e.key === '=') setZoom(1)
  else if (e.key === '-') setZoom(-1)
  else if ((e.key === 'ArrowRight' || (e.key === 'ArrowDown' && e.altKey)) && pages.value > 1) go(current.value + 1)
  else if ((e.key === 'ArrowLeft' || (e.key === 'ArrowUp' && e.altKey)) && pages.value > 1) go(current.value - 1)
}
onMounted(() => window.addEventListener('keydown', onKey))
onBeforeUnmount(() => window.removeEventListener('keydown', onKey))

const failed = ref(new Set<number>())
watch(version, () => {
  failed.value = new Set()
})

function download() {
  window.location.href = `/api/files/download?path=${encodeURIComponent(path.value)}`
}

const exportMap = useMapExport()
const exports = computed(() => [MAP_SCALES.map(s => ({ label: s.label, onSelect: () => exportMap(path.value, s.scale) }))])
</script>

<template>
  <UDashboardPanel id="view">
    <template #header>
      <UDashboardNavbar :title="name">
        <template #leading>
          <UButton
            icon="i-lucide-arrow-left"
            color="neutral"
            variant="ghost"
            :to="back"
            aria-label="Back to the folder"
          />
        </template>
        <template #right>
          <div
            v-if="pages > 1"
            class="flex items-center gap-1.5 text-sm text-muted"
          >
            <UButton
              icon="i-lucide-chevron-up"
              color="neutral"
              variant="ghost"
              size="sm"
              aria-label="Previous page"
              :disabled="current === 0"
              @click="go(current - 1)"
            />
            <UInput
              v-model="typed"
              size="sm"
              class="w-14"
              :ui="{ base: 'text-center' }"
              aria-label="Page"
              @keydown.enter="jump"
              @blur="jump"
            />
            <span class="whitespace-nowrap">of {{ pages }}</span>
            <UButton
              icon="i-lucide-chevron-down"
              color="neutral"
              variant="ghost"
              size="sm"
              aria-label="Next page"
              :disabled="current >= pages - 1"
              @click="go(current + 1)"
            />
          </div>
          <UFieldGroup v-if="pages">
            <UButton
              icon="i-lucide-zoom-out"
              color="neutral"
              variant="outline"
              size="sm"
              aria-label="Smaller"
              :disabled="zoom <= 0"
              @click="setZoom(-1)"
            />
            <UButton
              icon="i-lucide-zoom-in"
              color="neutral"
              variant="outline"
              size="sm"
              aria-label="Bigger"
              :disabled="zoom >= WIDTHS.length - 1"
              @click="setZoom(1)"
            />
          </UFieldGroup>
          <UDropdownMenu
            v-if="view?.kind === 'map'"
            :items="exports"
          >
            <UButton
              label="Export PNG"
              icon="i-lucide-image-down"
              color="neutral"
              variant="outline"
              size="sm"
              :disabled="!entry"
            />
          </UDropdownMenu>
          <UButton
            label="Download"
            icon="i-lucide-download"
            color="neutral"
            variant="outline"
            size="sm"
            :disabled="!entry"
            @click="download"
          />
        </template>
      </UDashboardNavbar>
    </template>

    <template #body>
      <div
        ref="scroller"
        class="-m-4 h-[calc(100%+2rem)] overflow-auto bg-elevated p-4 sm:-m-6 sm:h-[calc(100%+3rem)] sm:p-6"
      >
        <div
          v-if="!entry && library"
          class="flex flex-col items-center gap-3 py-16 text-muted"
        >
          <UIcon
            name="i-lucide-file-x"
            class="size-10"
          />
          <p>{{ name || 'This file' }} isn't there any more.</p>
          <UButton
            label="Back to the folder"
            color="neutral"
            variant="outline"
            :to="back"
          />
        </div>
        <div
          v-else-if="error"
          class="flex flex-col items-center gap-3 py-16 text-muted"
        >
          <UIcon
            name="i-lucide-eye-off"
            class="size-10"
          />
          <p>{{ errorMessage(error, "This file can't be shown here.") }}</p>
          <UButton
            label="Download it"
            icon="i-lucide-download"
            @click="download"
          />
        </div>
        <div
          v-else-if="status === 'pending' && !view"
          class="mx-auto flex flex-col gap-6"
          :style="{ width: `${width}px`, maxWidth: '100%' }"
        >
          <USkeleton
            class="w-full rounded-sm"
            :style="{ aspectRatio: `1 / ${aspect}` }"
          />
        </div>
        <div
          v-else-if="view"
          class="mx-auto flex flex-col gap-6 pb-6"
          :style="{ width: `${width}px`, maxWidth: zoom > 2 ? 'none' : '100%' }"
          :aria-label="`${kindLabel}, ${pages} ${pages === 1 ? 'page' : 'pages'}`"
        >
          <div
            v-for="i in pages"
            :key="`${i}-${version}`"
            :ref="pageRef(i - 1)"
            :data-page="i - 1"
            class="relative w-full overflow-hidden rounded-sm bg-white shadow-md ring-1 ring-default"
            :style="{ aspectRatio: `1 / ${aspect}` }"
          >
            <div
              v-if="failed.has(i - 1)"
              class="absolute inset-0 flex items-center justify-center text-sm text-muted"
            >
              Page {{ i }} couldn't be drawn.
            </div>
            <img
              v-else-if="pixels"
              :src="src(i - 1)"
              :alt="`Page ${i}`"
              loading="lazy"
              decoding="async"
              class="block h-auto w-full"
              @load="fit"
              @error="failed = new Set(failed).add(i - 1)"
            >
          </div>
        </div>
      </div>
    </template>
  </UDashboardPanel>
</template>
