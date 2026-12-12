<script setup lang="ts">
import type { AuthFormField, FormSubmitEvent } from '@nuxt/ui'

definePageMeta({ layout: false, public: true })
useHead({ title: 'Sign in' })

const route = useRoute()
const { user, login } = useAuth()
const error = ref('')
const loading = ref(false)

// Only paths on this site: `next` comes from the address bar.
const next = computed(() => {
  const n = route.query.next
  return typeof n === 'string' && n.startsWith('/') && !n.startsWith('//') ? n : '/'
})

if (user.value) {
  await navigateTo(next.value)
}

const fields: AuthFormField[] = [
  { name: 'email', type: 'email', label: 'Email', placeholder: 'you@example.com', required: true, autocomplete: 'username' },
  { name: 'password', type: 'password', label: 'Password', required: true, autocomplete: 'current-password' }
]

async function onSubmit(event: FormSubmitEvent<{ email: string, password: string }>) {
  error.value = ''
  loading.value = true
  try {
    await login(event.data.email, event.data.password)
    await navigateTo(next.value)
  } catch (err) {
    const status = (err as { status?: number }).status
    error.value = status === 401
      ? 'That email and password don\'t match.'
      : status === 429
        ? 'Too many wrong passwords for this email. Try again in 15 minutes.'
        : errorMessage(err)
  } finally {
    loading.value = false
  }
}
</script>

<template>
  <div class="flex min-h-screen items-center justify-center p-4">
    <UPageCard class="w-full max-w-sm">
      <UAuthForm
        :fields="fields"
        :loading="loading"
        :submit="{ label: 'Sign in', block: true }"
        title="Sign in to nib"
        @submit="onSubmit"
      >
        <template #leading>
          <div class="mb-2 flex justify-center">
            <AppLogo />
          </div>
        </template>

        <template #validation>
          <UAlert
            v-if="error"
            :title="error"
            color="error"
            variant="subtle"
            icon="i-lucide-circle-alert"
          />
        </template>
      </UAuthForm>
    </UPageCard>
  </div>
</template>
