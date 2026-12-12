<script setup lang="ts">
import type { TableColumn } from '@nuxt/ui'
import type { Device, ListDevicesResponse } from '~/composables/api'

useHead({ title: 'Overview' })

const { user } = useAuth()
const api = useApi()
const toast = useToast()

const { data, refresh, status } = await useAsyncData('devices', () => api<ListDevicesResponse>('/devices'))
const devices = computed(() => data.value?.devices ?? [])

const columns: TableColumn<Device>[] = [
  { accessorKey: 'label', header: 'Device' },
  { accessorKey: 'created_at', header: 'Signed in' },
  { accessorKey: 'last_used_at', header: 'Last seen' },
  { id: 'actions', header: '' }
]

const revoking = ref<Device | null>(null)

async function revoke() {
  const device = revoking.value
  if (!device) {
    return
  }
  try {
    await api(`/devices/${device.id}`, { method: 'DELETE' })
    toast.add({ title: `${device.label} is signed out`, icon: 'i-lucide-check' })
    await refresh()
  } catch (err) {
    toast.add({ title: errorMessage(err), color: 'error', icon: 'i-lucide-circle-alert' })
  } finally {
    revoking.value = null
  }
}
</script>

<template>
  <UDashboardPanel id="overview">
    <template #header>
      <UDashboardNavbar title="Overview">
        <template #leading>
          <UDashboardSidebarCollapse />
        </template>
      </UDashboardNavbar>
    </template>

    <template #body>
      <div class="flex max-w-3xl flex-col gap-6">
        <UPageCard
          title="Account"
          variant="subtle"
        >
          <div class="flex items-center gap-3">
            <UAvatar
              :alt="user?.name"
              size="lg"
            />
            <div class="min-w-0 flex-1">
              <p class="font-semibold text-highlighted">
                {{ user?.name }}
              </p>
              <p class="truncate text-sm text-muted">
                {{ user?.email }}
              </p>
            </div>
            <UBadge
              :label="user?.role"
              color="neutral"
              variant="outline"
              class="capitalize"
            />
          </div>
        </UPageCard>

        <UPageCard
          title="Devices"
          description="Tablets signed in to your account. Sign one out if it is lost or passed on."
          variant="subtle"
        >
          <UTable
            v-if="devices.length || status === 'pending'"
            :data="devices"
            :columns="columns"
            :loading="status === 'pending'"
          >
            <template #created_at-cell="{ row }">
              <NuxtTime
                :datetime="row.original.created_at"
                date-style="medium"
              />
            </template>
            <template #last_used_at-cell="{ row }">
              <NuxtTime
                v-if="row.original.last_used_at"
                :datetime="row.original.last_used_at"
                relative
              />
              <span
                v-else
                class="text-muted"
              >Never</span>
            </template>
            <template #actions-cell="{ row }">
              <div class="flex justify-end">
                <UButton
                  label="Sign out"
                  color="neutral"
                  variant="outline"
                  size="sm"
                  @click="revoking = row.original"
                />
              </div>
            </template>
          </UTable>

          <UEmpty
            v-else
            icon="i-lucide-tablet"
            title="No devices yet"
            description="When a tablet asks you to sign in, it shows a code to enter here."
          />

          <template #footer>
            <UButton
              to="/link"
              label="Sign in a device"
              icon="i-lucide-plus"
            />
          </template>
        </UPageCard>
      </div>

      <UModal
        :open="!!revoking"
        :title="`Sign out ${revoking?.label}?`"
        description="It will need a new code to sign in again."
        @update:open="(open: boolean) => { if (!open) revoking = null }"
      >
        <template #footer>
          <div class="flex w-full justify-end gap-2">
            <UButton
              label="Cancel"
              color="neutral"
              variant="ghost"
              @click="revoking = null"
            />
            <UButton
              label="Sign out"
              color="error"
              @click="revoke"
            />
          </div>
        </template>
      </UModal>
    </template>
  </UDashboardPanel>
</template>
