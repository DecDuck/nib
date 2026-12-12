<script setup lang="ts">
import type { FormError, FormSubmitEvent, SelectItem, TableColumn } from '@nuxt/ui'
import type { CreateUserRequest, ListUsersResponse, PasswordChanged, Role, User } from '~/composables/api'

definePageMeta({ admin: true })
useHead({ title: 'Users' })

const { user: me } = useAuth()
const api = useApi()
const toast = useToast()

const { data, refresh, status } = await useAsyncData('users', () => api<ListUsersResponse>('/users'))
const users = computed(() => data.value?.users ?? [])

const columns: TableColumn<User>[] = [
  { accessorKey: 'name', header: 'Name' },
  { accessorKey: 'email', header: 'Email' },
  { accessorKey: 'role', header: 'Role' },
  { accessorKey: 'created_at', header: 'Added' },
  { id: 'actions', header: '' }
]

const roles: SelectItem[] = [
  { label: 'User', value: 'user' },
  { label: 'Admin', value: 'admin' }
]

// Adding a user.
const adding = ref(false)
const form = reactive({ name: '', email: '', password: '', role: 'user' as Role })
const formError = ref('')
const saving = ref(false)

function validate(s: typeof form): FormError[] {
  const errors: FormError[] = []
  if (!s.name.trim()) errors.push({ name: 'name', message: 'Required' })
  if (!s.email.includes('@')) errors.push({ name: 'email', message: 'An email address' })
  if (s.password.length < 8) errors.push({ name: 'password', message: 'At least 8 characters' })
  return errors
}

function openAdd() {
  Object.assign(form, { name: '', email: '', password: '', role: 'user' })
  formError.value = ''
  adding.value = true
}

async function add(event: FormSubmitEvent<typeof form>) {
  formError.value = ''
  saving.value = true
  try {
    const body: CreateUserRequest = { ...event.data }
    const user = await api<User>('/users', { method: 'POST', body })
    toast.add({ title: `Added ${user.email}`, icon: 'i-lucide-check' })
    adding.value = false
    await refresh()
  } catch (err) {
    formError.value = errorMessage(err)
  } finally {
    saving.value = false
  }
}

// Setting someone's password (they forgot theirs).
const resetting = ref<User | null>(null)
const reset = reactive({ password: '' })
const resetError = ref('')

function validateReset(s: typeof reset): FormError[] {
  return s.password.length < 8 ? [{ name: 'password', message: 'At least 8 characters' }] : []
}

function openReset(user: User) {
  reset.password = ''
  resetError.value = ''
  resetting.value = user
}

async function setPassword(event: FormSubmitEvent<typeof reset>) {
  const user = resetting.value
  if (!user) {
    return
  }
  resetError.value = ''
  saving.value = true
  try {
    await api<PasswordChanged>(`/users/${user.id}/password`, { method: 'PUT', body: { new_password: event.data.password } })
    toast.add({ title: `New password for ${user.email}`, description: 'Tell them it, and to change it.', icon: 'i-lucide-check' })
    resetting.value = null
  } catch (err) {
    resetError.value = errorMessage(err)
  } finally {
    saving.value = false
  }
}

// Removing a user.
const removing = ref<User | null>(null)

async function remove() {
  const user = removing.value
  if (!user) {
    return
  }
  try {
    await api(`/users/${user.id}`, { method: 'DELETE' })
    toast.add({ title: `Removed ${user.email}`, icon: 'i-lucide-check' })
    await refresh()
  } catch (err) {
    toast.add({ title: errorMessage(err), color: 'error', icon: 'i-lucide-circle-alert' })
  } finally {
    removing.value = null
  }
}
</script>

<template>
  <UDashboardPanel id="users">
    <template #header>
      <UDashboardNavbar title="Users">
        <template #leading>
          <UDashboardSidebarCollapse />
        </template>
        <template #right>
          <UButton
            label="Add user"
            icon="i-lucide-user-plus"
            @click="openAdd"
          />
        </template>
      </UDashboardNavbar>
    </template>

    <template #body>
      <UTable
        :data="users"
        :columns="columns"
        :loading="status === 'pending'"
        class="max-w-5xl"
      >
        <template #name-cell="{ row }">
          <div class="flex items-center gap-2">
            <UAvatar
              :alt="row.original.name"
              size="sm"
            />
            <span class="font-medium text-highlighted">{{ row.original.name }}</span>
            <span
              v-if="row.original.id === me?.id"
              class="text-muted"
            >(you)</span>
          </div>
        </template>
        <template #role-cell="{ row }">
          <UBadge
            :label="row.original.role"
            :variant="row.original.role === 'admin' ? 'solid' : 'outline'"
            color="neutral"
            class="capitalize"
          />
        </template>
        <template #created_at-cell="{ row }">
          <NuxtTime
            :datetime="row.original.created_at"
            date-style="medium"
          />
        </template>
        <template #actions-cell="{ row }">
          <div
            v-if="row.original.id !== me?.id"
            class="flex justify-end gap-2"
          >
            <UButton
              label="Set password"
              color="neutral"
              variant="outline"
              size="sm"
              @click="openReset(row.original)"
            />
            <UButton
              label="Remove"
              color="neutral"
              variant="outline"
              size="sm"
              @click="removing = row.original"
            />
          </div>
        </template>
      </UTable>

      <UModal
        v-model:open="adding"
        title="Add user"
        description="They sign in with this email and password, and can change the password themselves."
      >
        <template #body>
          <UForm
            id="add-user"
            :state="form"
            :validate="validate"
            class="flex flex-col gap-4"
            @submit="add"
          >
            <UFormField
              name="name"
              label="Name"
            >
              <UInput
                v-model="form.name"
                class="w-full"
              />
            </UFormField>
            <UFormField
              name="email"
              label="Email"
            >
              <UInput
                v-model="form.email"
                type="email"
                class="w-full"
              />
            </UFormField>
            <UFormField
              name="password"
              label="Password"
            >
              <UInput
                v-model="form.password"
                type="password"
                autocomplete="new-password"
                class="w-full"
              />
            </UFormField>
            <UFormField
              name="role"
              label="Role"
              help="Admins can add and remove users."
            >
              <USelect
                v-model="form.role"
                :items="roles"
                class="w-full"
              />
            </UFormField>
            <UAlert
              v-if="formError"
              :title="formError"
              color="error"
              variant="subtle"
              icon="i-lucide-circle-alert"
            />
          </UForm>
        </template>
        <template #footer>
          <div class="flex w-full justify-end gap-2">
            <UButton
              label="Cancel"
              color="neutral"
              variant="ghost"
              @click="adding = false"
            />
            <UButton
              type="submit"
              form="add-user"
              label="Add user"
              :loading="saving"
            />
          </div>
        </template>
      </UModal>

      <UModal
        :open="!!resetting"
        :title="`Set a password for ${resetting?.name}`"
        description="For when they forgot theirs. They are signed out of the web UI everywhere; their tablets stay signed in."
        @update:open="(open: boolean) => { if (!open) resetting = null }"
      >
        <template #body>
          <UForm
            id="set-password"
            :state="reset"
            :validate="validateReset"
            class="flex flex-col gap-4"
            @submit="setPassword"
          >
            <UFormField
              name="password"
              label="New password"
            >
              <UInput
                v-model="reset.password"
                type="password"
                autocomplete="new-password"
                class="w-full"
              />
            </UFormField>
            <UAlert
              v-if="resetError"
              :title="resetError"
              color="error"
              variant="subtle"
              icon="i-lucide-circle-alert"
            />
          </UForm>
        </template>
        <template #footer>
          <div class="flex w-full justify-end gap-2">
            <UButton
              label="Cancel"
              color="neutral"
              variant="ghost"
              @click="resetting = null"
            />
            <UButton
              type="submit"
              form="set-password"
              label="Set password"
              :loading="saving"
            />
          </div>
        </template>
      </UModal>

      <UModal
        :open="!!removing"
        :title="`Remove ${removing?.name}?`"
        description="Their account goes, and every device signed in to it is signed out."
        @update:open="(open: boolean) => { if (!open) removing = null }"
      >
        <template #footer>
          <div class="flex w-full justify-end gap-2">
            <UButton
              label="Cancel"
              color="neutral"
              variant="ghost"
              @click="removing = null"
            />
            <UButton
              label="Remove"
              color="error"
              @click="remove"
            />
          </div>
        </template>
      </UModal>
    </template>
  </UDashboardPanel>
</template>
