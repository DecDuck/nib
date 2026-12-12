<script setup lang="ts">
import type { FormError, FormSubmitEvent, TableColumn } from '@nuxt/ui'
import type { AiModels, Device, ListDevicesResponse, PasswordChanged } from '~/composables/api'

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

// Changing your password.
const pw = reactive({ current: '', next: '', again: '' })
const pwError = ref('')
const pwSaving = ref(false)

function validatePassword(s: typeof pw): FormError[] {
  const errors: FormError[] = []
  if (!s.current) errors.push({ name: 'current', message: 'Required' })
  if (s.next.length < 8) errors.push({ name: 'next', message: 'At least 8 characters' })
  if (s.again !== s.next) errors.push({ name: 'again', message: 'Not the same as the new password' })
  return errors
}

async function changePassword(event: FormSubmitEvent<typeof pw>) {
  pwError.value = ''
  pwSaving.value = true
  try {
    const res = await api<PasswordChanged>('/me/password', {
      method: 'POST',
      body: { current_password: event.data.current, new_password: event.data.next }
    })
    Object.assign(pw, { current: '', next: '', again: '' })
    const others = res.sessions_ended === 1 ? '1 other browser was' : `${res.sessions_ended} other browsers were`
    toast.add({
      title: 'Password changed',
      description: res.sessions_ended ? `${others} signed out. Your tablets stay signed in.` : 'Your tablets stay signed in.',
      icon: 'i-lucide-check'
    })
  } catch (err) {
    pwError.value = (err as { status?: number }).status === 429
      ? 'Too many wrong passwords. Try again in 15 minutes.'
      : errorMessage(err)
  } finally {
    pwSaving.value = false
  }
}

// The model the notebook's Ask brush writes to. DEFAULT is the server's default: the
// select can't have an empty value, and model ids always have a '/', so it can't clash.
const DEFAULT = 'default'
const { data: models } = await useAsyncData('ai-models', () => api<AiModels>('/ai/models'))
const modelItems = computed(() => {
  const all = models.value?.models ?? []
  const fallback = all.find(m => m.id === models.value?.default)
  return [
    { label: fallback ? `Default (${fallback.label})` : 'Default', value: DEFAULT },
    ...all.map(m => ({ label: m.label, value: m.id }))
  ]
})
const model = computed({
  get: () => models.value?.selected ?? DEFAULT,
  set: (value: string) => pickModel(value)
})

async function pickModel(value: string) {
  try {
    models.value = await api<AiModels>('/me/model', { method: 'PUT', body: { model: value === DEFAULT ? null : value } })
    toast.add({ title: 'Ask model saved', icon: 'i-lucide-check' })
  } catch (err) {
    toast.add({ title: errorMessage(err), color: 'error', icon: 'i-lucide-circle-alert' })
  }
}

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
          title="Password"
          description="Changing it signs you out in your other browsers. Your tablets stay signed in."
          variant="subtle"
        >
          <UForm
            :state="pw"
            :validate="validatePassword"
            :validate-on="['blur']"
            class="flex max-w-sm flex-col gap-4"
            @submit="changePassword"
          >
            <UFormField
              name="current"
              label="Current password"
            >
              <UInput
                v-model="pw.current"
                type="password"
                autocomplete="current-password"
                class="w-full"
              />
            </UFormField>
            <UFormField
              name="next"
              label="New password"
            >
              <UInput
                v-model="pw.next"
                type="password"
                autocomplete="new-password"
                class="w-full"
              />
            </UFormField>
            <UFormField
              name="again"
              label="New password again"
            >
              <UInput
                v-model="pw.again"
                type="password"
                autocomplete="new-password"
                class="w-full"
              />
            </UFormField>
            <UAlert
              v-if="pwError"
              :title="pwError"
              color="error"
              variant="subtle"
              icon="i-lucide-circle-alert"
            />
            <div>
              <UButton
                type="submit"
                label="Change password"
                :loading="pwSaving"
              />
            </div>
          </UForm>
        </UPageCard>

        <UPageCard
          title="Ask"
          description="Write a question with the notebook's Ask brush and a language model writes the reply on the page. Pick which model answers you."
          variant="subtle"
        >
          <USelect
            v-if="models?.models.length"
            v-model="model"
            :items="modelItems"
            class="w-full max-w-sm"
          />
          <p
            v-else
            class="text-sm text-muted"
          >
            This server has no models set up. An admin adds them in the server's AI configuration (NIB_AI_CONFIG).
          </p>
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
