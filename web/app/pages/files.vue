<script setup lang="ts">
import type { BreadcrumbItem, DropdownMenuItem, TableColumn } from '@nuxt/ui'
import type { FileList as Library, FilesChanged, SyncEntry } from '~/composables/api'

// The library tablets sync (nib-server's files.rs), one folder at a time:
// ?path= is the folder. Documents' notes (`<file>.nib`) aren't listed, as on
// the tablet; they go wherever their document goes.

useHead({ title: 'Files' })

const SIDECAR = '.nib'

const api = useApi()
const toast = useToast()
const route = useRoute()

const { data, refresh, status } = await useAsyncData('files', () => api<Library>('/files'))
// Anything changed anywhere (a tablet synced): list again.
useLive(() => refresh())

const folder = computed(() => typeof route.query.path === 'string' ? route.query.path : '')
const entries = computed(() => data.value?.entries ?? [])
const paths = computed(() => new Set(entries.value.map(e => e.path)))

function parentOf(path: string) {
  const i = path.lastIndexOf('/')
  return i < 0 ? '' : path.slice(0, i)
}
function nameOf(path: string) {
  return path.slice(path.lastIndexOf('/') + 1)
}
function join(dir: string, name: string) {
  return dir ? `${dir}/${name}` : name
}
function extOf(name: string) {
  const i = name.lastIndexOf('.')
  return i > 0 ? name.slice(i + 1).toLowerCase() : ''
}
function isNotes(e: SyncEntry) {
  return e.kind === 'file' && e.path.endsWith(SIDECAR) && paths.value.has(e.path.slice(0, -SIDECAR.length))
}

const TYPES: Record<string, { label: string, icon: string }> = {
  ink: { label: 'Notebook', icon: 'i-lucide-notebook-pen' },
  pdf: { label: 'PDF', icon: 'i-lucide-file-text' },
  epub: { label: 'EPUB', icon: 'i-lucide-book-open' }
}
function typeOf(e: SyncEntry) {
  if (e.kind === 'folder') return { label: 'Folder', icon: 'i-lucide-folder' }
  const ext = extOf(nameOf(e.path))
  return TYPES[ext] ?? { label: ext ? ext.toUpperCase() : 'File', icon: 'i-lucide-file' }
}
/** As the tablet shows it: a file without its extension. */
function shown(e: SyncEntry) {
  const name = nameOf(e.path)
  const ext = e.kind === 'file' ? extOf(name) : ''
  return ext ? name.slice(0, -(ext.length + 1)) : name
}

// The folder's contents: folders first, then by name, as on the tablet.
const rows = computed(() => entries.value
  .filter(e => parentOf(e.path) === folder.value && !isNotes(e))
  .sort((a, b) => (a.kind === b.kind ? 0 : a.kind === 'folder' ? -1 : 1)
    || shown(a).localeCompare(shown(b), undefined, { sensitivity: 'base', numeric: true })))

// The folder vanished (deleted or moved elsewhere): back to the top.
watch([folder, data], () => {
  if (folder.value && data.value && !paths.value.has(folder.value)) {
    navigateTo('/files')
  }
})

const crumbs = computed<BreadcrumbItem[]>(() => {
  const items: BreadcrumbItem[] = [{ label: 'My files', icon: 'i-lucide-folder', to: '/files' }]
  let at = ''
  for (const part of folder.value ? folder.value.split('/') : []) {
    at = join(at, part)
    items.push({ label: part, to: { path: '/files', query: { path: at } } })
  }
  return items
})

const columns: TableColumn<SyncEntry>[] = [
  { accessorKey: 'path', header: 'Name' },
  { id: 'type', header: 'Type' },
  { accessorKey: 'size', header: 'Size' },
  { accessorKey: 'modified', header: 'Changed' },
  { id: 'actions', header: '' }
]

function size(bytes: number) {
  if (bytes < 1024) return `${bytes} B`
  const units = ['KB', 'MB', 'GB']
  let n = bytes / 1024
  let u = 0
  while (n >= 1024 && u < units.length - 1) {
    n /= 1024
    u++
  }
  return `${n < 10 ? n.toFixed(1) : Math.round(n)} ${units[u]}`
}

function failed(err: unknown) {
  toast.add({ title: errorMessage(err), color: 'error', icon: 'i-lucide-circle-alert' })
}

function download(e: SyncEntry) {
  window.location.href = `/api/files/download?path=${encodeURIComponent(e.path)}`
}

function actions(e: SyncEntry): DropdownMenuItem[][] {
  const open: DropdownMenuItem[] = e.kind === 'file'
    ? [{ label: 'Download', icon: 'i-lucide-download', onSelect: () => download(e) }]
    : [{ label: 'Open', icon: 'i-lucide-folder-open', to: { path: '/files', query: { path: e.path } } }]
  return [
    open,
    [
      { label: 'Rename', icon: 'i-lucide-pencil', onSelect: () => openRename(e) },
      { label: 'Move', icon: 'i-lucide-folder-input', onSelect: () => openMove(e) }
    ],
    [{ label: 'Delete', icon: 'i-lucide-trash-2', onSelect: () => { deleting.value = e } }]
  ]
}

// Uploading: the button, or files dropped on the page.
const picker = useTemplateRef<HTMLInputElement>('picker')
const uploading = ref<string[]>([])
const dragging = ref(false)

async function upload(files: FileList | File[] | null) {
  const into = folder.value
  for (const file of Array.from(files ?? [])) {
    uploading.value.push(file.name)
    try {
      const made = await api<SyncEntry>('/files/upload', { method: 'PUT', query: { path: join(into, file.name) }, body: file })
      if (nameOf(made.path) !== file.name) {
        toast.add({ title: `Uploaded as ${nameOf(made.path)}`, description: `${file.name} was taken.`, icon: 'i-lucide-check' })
      }
    } catch (err) {
      failed(err)
    } finally {
      uploading.value.splice(uploading.value.indexOf(file.name), 1)
    }
  }
  await refresh()
}

function picked(event: Event) {
  const input = event.target as HTMLInputElement
  upload(input.files)
  input.value = ''
}

function dropped(event: DragEvent) {
  dragging.value = false
  upload(event.dataTransfer?.files ?? null)
}

// A new folder, and renaming: one name dialog.
const naming = ref<{ entry: SyncEntry | null } | null>(null)
const name = ref('')
const nameError = ref('')
const saving = ref(false)

function openNewFolder() {
  name.value = ''
  nameError.value = ''
  naming.value = { entry: null }
}

function openRename(e: SyncEntry) {
  name.value = shown(e)
  nameError.value = ''
  naming.value = { entry: e }
}

async function saveName() {
  const entry = naming.value?.entry
  const typed = name.value.trim()
  nameError.value = ''
  saving.value = true
  try {
    if (!entry) {
      await api<SyncEntry>('/files/folder', { method: 'POST', body: { path: join(folder.value, typed) } })
    } else {
      // A file keeps its extension.
      const ext = entry.kind === 'file' ? extOf(nameOf(entry.path)) : ''
      const to = join(parentOf(entry.path), ext ? `${typed}.${ext}` : typed)
      await api<FilesChanged>('/files/move', { method: 'POST', body: { from: entry.path, to } })
    }
    naming.value = null
    await refresh()
  } catch (err) {
    nameError.value = errorMessage(err)
  } finally {
    saving.value = false
  }
}

// Moving: pick a folder.
const moving = ref<SyncEntry | null>(null)
const target = ref('')

const ROOT = '/'
const targets = computed(() => {
  const from = moving.value
  const folders = entries.value
    .filter(e => e.kind === 'folder')
    // Not into itself or anything in it.
    .filter(e => !from || (e.path !== from.path && !e.path.startsWith(`${from.path}/`)))
    .map(e => ({ label: e.path.replaceAll('/', ' / '), value: e.path }))
  return [{ label: 'My files', value: ROOT }, ...folders]
    .filter(t => !from || t.value !== (parentOf(from.path) || ROOT))
})

function openMove(e: SyncEntry) {
  moving.value = e
  target.value = targets.value[0]?.value ?? ROOT
}

async function move() {
  const e = moving.value
  if (!e) return
  saving.value = true
  try {
    const into = target.value === ROOT ? '' : target.value
    await api<FilesChanged>('/files/move', { method: 'POST', body: { from: e.path, to: join(into, nameOf(e.path)) } })
    moving.value = null
    await refresh()
  } catch (err) {
    failed(err)
  } finally {
    saving.value = false
  }
}

// Deleting.
const deleting = ref<SyncEntry | null>(null)

async function remove() {
  const e = deleting.value
  if (!e) return
  try {
    await api<FilesChanged>('/files/delete', { method: 'POST', body: { paths: [e.path] } })
    await refresh()
  } catch (err) {
    failed(err)
  } finally {
    deleting.value = null
  }
}
</script>

<template>
  <UDashboardPanel id="files">
    <template #header>
      <UDashboardNavbar title="Files">
        <template #leading>
          <UDashboardSidebarCollapse />
        </template>
        <template #right>
          <UButton
            label="New folder"
            icon="i-lucide-folder-plus"
            color="neutral"
            variant="outline"
            @click="openNewFolder"
          />
          <UButton
            label="Upload"
            icon="i-lucide-upload"
            :loading="uploading.length > 0"
            @click="picker?.click()"
          />
          <input
            ref="picker"
            type="file"
            multiple
            class="hidden"
            @change="picked"
          >
        </template>
      </UDashboardNavbar>
    </template>

    <template #body>
      <div
        class="flex min-h-full max-w-5xl flex-col gap-4"
        :class="dragging ? 'outline-2 outline-offset-4 outline-default' : ''"
        @dragover.prevent="dragging = true"
        @dragleave.self="dragging = false"
        @drop.prevent="dropped"
      >
        <UBreadcrumb :items="crumbs" />

        <p
          v-if="uploading.length"
          class="text-sm text-muted"
        >
          Uploading {{ uploading.join(', ') }}…
        </p>

        <!-- Client-only: the table's server render doesn't hydrate cleanly, and the page is behind sign-in anyway. -->
        <ClientOnly>
          <template #fallback>
            <USkeleton class="h-48 w-full" />
          </template>
          <UTable
            :data="rows"
            :columns="columns"
            :loading="status === 'pending'"
          >
            <template #path-cell="{ row }">
              <NuxtLink
                v-if="row.original.kind === 'folder'"
                :to="{ path: '/files', query: { path: row.original.path } }"
                class="flex items-center gap-2 font-medium text-highlighted hover:underline"
              >
                <UIcon
                  :name="typeOf(row.original).icon"
                  class="size-5 shrink-0"
                />
                {{ shown(row.original) }}
              </NuxtLink>
              <div
                v-else
                class="flex items-center gap-2"
              >
                <UIcon
                  :name="typeOf(row.original).icon"
                  class="size-5 shrink-0"
                />
                <span class="font-medium text-highlighted">{{ shown(row.original) }}</span>
                <UBadge
                  v-if="paths.has(row.original.path + SIDECAR)"
                  label="Notes"
                  icon="i-lucide-pen-line"
                  color="neutral"
                  variant="outline"
                  size="sm"
                />
              </div>
            </template>
            <template #type-cell="{ row }">
              <span class="text-muted">{{ typeOf(row.original).label }}</span>
            </template>
            <template #size-cell="{ row }">
              <!-- Always an element: an empty slot falls back to the raw value. -->
              <span class="text-muted">{{ row.original.kind === 'file' ? size(row.original.size) : '' }}</span>
            </template>
            <template #modified-cell="{ row }">
              <!-- In the browser's time zone, which the server doesn't know: the table renders client-side only. -->
              <NuxtTime
                :datetime="row.original.modified"
                date-style="medium"
                time-style="short"
                class="text-muted"
              />
            </template>
            <template #actions-cell="{ row }">
              <div class="flex justify-end">
                <UDropdownMenu
                  :items="actions(row.original)"
                  :content="{ align: 'end' }"
                >
                  <UButton
                    icon="i-lucide-ellipsis"
                    color="neutral"
                    variant="ghost"
                    size="sm"
                    :aria-label="`Actions for ${shown(row.original)}`"
                  />
                </UDropdownMenu>
              </div>
            </template>
            <template #empty>
              <div class="flex flex-col items-center gap-2 py-8 text-muted">
                <UIcon
                  name="i-lucide-folder-open"
                  class="size-8"
                />
                <p>Nothing here yet. Drop files here, or upload them.</p>
                <p class="text-sm">
                  Tablets signed in to your account get them at once.
                </p>
              </div>
            </template>
          </UTable>
        </ClientOnly>
      </div>

      <UModal
        :open="!!naming"
        :title="naming?.entry ? `Rename ${shown(naming.entry)}` : 'New folder'"
        @update:open="(open: boolean) => { if (!open) naming = null }"
      >
        <template #body>
          <form
            id="name-form"
            class="flex flex-col gap-4"
            @submit.prevent="saveName"
          >
            <UFormField
              label="Name"
              :error="nameError || undefined"
            >
              <UInput
                v-model="name"
                autofocus
                class="w-full"
              />
            </UFormField>
          </form>
        </template>
        <template #footer>
          <div class="flex w-full justify-end gap-2">
            <UButton
              label="Cancel"
              color="neutral"
              variant="ghost"
              @click="naming = null"
            />
            <UButton
              type="submit"
              form="name-form"
              :label="naming?.entry ? 'Rename' : 'Make folder'"
              :loading="saving"
              :disabled="!name.trim()"
            />
          </div>
        </template>
      </UModal>

      <UModal
        :open="!!moving"
        :title="`Move ${moving ? shown(moving) : ''}`"
        description="Into which folder?"
        @update:open="(open: boolean) => { if (!open) moving = null }"
      >
        <template #body>
          <USelectMenu
            v-model="target"
            :items="targets"
            value-key="value"
            class="w-full"
          />
        </template>
        <template #footer>
          <div class="flex w-full justify-end gap-2">
            <UButton
              label="Cancel"
              color="neutral"
              variant="ghost"
              @click="moving = null"
            />
            <UButton
              label="Move here"
              :loading="saving"
              :disabled="targets.length === 0"
              @click="move"
            />
          </div>
        </template>
      </UModal>

      <UModal
        :open="!!deleting"
        :title="`Delete ${deleting ? shown(deleting) : ''}?`"
        :description="deleting?.kind === 'folder'
          ? 'It goes with everything in it, on every device. Tablets keep it in their Trash.'
          : 'It goes from every device, with any notes on it. Tablets keep it in their Trash.'"
        @update:open="(open: boolean) => { if (!open) deleting = null }"
      >
        <template #footer>
          <div class="flex w-full justify-end gap-2">
            <UButton
              label="Cancel"
              color="neutral"
              variant="ghost"
              @click="deleting = null"
            />
            <UButton
              label="Delete"
              color="error"
              @click="remove"
            />
          </div>
        </template>
      </UModal>
    </template>
  </UDashboardPanel>
</template>
