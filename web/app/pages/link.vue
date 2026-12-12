<script setup lang="ts">
import type { FormError, FormSubmitEvent } from '@nuxt/ui'
import type { DeviceApproval, InstallLink } from '~/composables/api'

useHead({ title: 'Sign in a device' })

const route = useRoute()
const { user } = useAuth()
const api = useApi()

// The address the tablet shows can carry the code: /link?code=BCDF-GHJK.
const state = reactive({ code: typeof route.query.code === 'string' ? route.query.code : '' })
const signedIn = ref<string | null>(null)
const error = ref('')
const loading = ref(false)

// 8 letters; case, spaces and the dash don't matter. The server checks the rest.
function validate(s: typeof state): FormError[] {
  return s.code.replace(/[^a-z]/gi, '').length === 8 ? [] : [{ name: 'code', message: 'The code is 8 letters, like BCDF-GHJK.' }]
}

async function onSubmit(event: FormSubmitEvent<typeof state>) {
  error.value = ''
  signedIn.value = null
  loading.value = true
  try {
    const res = await api<DeviceApproval>('/devices/approve', { method: 'POST', body: { user_code: event.data.code } })
    signedIn.value = res.label
    state.code = ''
  } catch (err) {
    error.value = errorMessage(err)
  } finally {
    loading.value = false
  }
}

// Set up over USB: one command run on a computer, nothing typed on the tablet.
const install = ref<InstallLink | null>(null)
const installError = ref('')
const installing = ref(false)
const toast = useToast()

async function makeInstallLink() {
  installError.value = ''
  installing.value = true
  try {
    install.value = await api<InstallLink>('/devices/install', { method: 'POST', body: {} })
  } catch (err) {
    installError.value = errorMessage(err)
  } finally {
    installing.value = false
  }
}

async function copy(text: string) {
  try {
    await navigator.clipboard.writeText(text)
    toast.add({ title: 'Copied', color: 'neutral' })
  } catch {
    toast.add({ title: 'Couldn’t copy: select the command and copy it yourself', color: 'error' })
  }
}
</script>

<template>
  <UDashboardPanel id="link">
    <template #header>
      <UDashboardNavbar title="Sign in a device">
        <template #leading>
          <UDashboardSidebarCollapse />
        </template>
      </UDashboardNavbar>
    </template>

    <template #body>
      <UPageCard
        class="max-w-lg"
        variant="subtle"
        title="Enter the code your tablet shows"
        description="A code lasts 10 minutes. If it has run out, ask the tablet for a new one."
      >
        <UAlert
          v-if="signedIn"
          :title="`${signedIn} is signed in`"
          :description="`It is now signed in as ${user?.email}. You can go back to it.`"
          icon="i-lucide-circle-check"
          color="neutral"
          variant="outline"
        />

        <UForm
          :state="state"
          :validate="validate"
          :validate-on="['blur']"
          class="flex flex-col gap-4"
          @submit="onSubmit"
        >
          <UFormField
            name="code"
            label="Code"
          >
            <UInput
              v-model="state.code"
              placeholder="BCDF-GHJK"
              autocomplete="off"
              autocapitalize="characters"
              size="xl"
              class="w-full"
              :ui="{ base: 'font-mono uppercase tracking-widest' }"
            />
          </UFormField>

          <UAlert
            v-if="error"
            :title="error"
            color="error"
            variant="subtle"
            icon="i-lucide-circle-alert"
          />

          <div>
            <UButton
              type="submit"
              label="Sign in"
              :loading="loading"
            />
          </div>
        </UForm>
      </UPageCard>

      <UPageCard
        class="max-w-lg"
        variant="subtle"
        title="Set up over USB"
        description="For a new tablet, or one without a keyboard handy: plug it into this computer with its USB cable and run one command. It signs the tablet in to this server as you, with nothing to type on the tablet."
      >
        <div
          v-if="!install"
          class="flex flex-col gap-4"
        >
          <p class="text-sm text-muted">
            The tablet needs developer mode on. The command asks for its root password, which the stock reMarkable settings show once developer mode is on.
          </p>
          <UAlert
            v-if="installError"
            :title="installError"
            color="error"
            variant="subtle"
            icon="i-lucide-circle-alert"
          />
          <div>
            <UButton
              label="Make a setup command"
              icon="i-lucide-usb"
              :loading="installing"
              @click="makeInstallLink"
            />
          </div>
        </div>

        <div
          v-else
          class="flex flex-col gap-4"
        >
          <div
            v-for="cmd in [
              { label: 'macOS or Linux, in a terminal', text: install.command },
              { label: 'Windows, in PowerShell or Command Prompt', text: install.command_windows }
            ]"
            :key="cmd.label"
            class="flex flex-col gap-1"
          >
            <span class="text-sm font-medium">{{ cmd.label }}</span>
            <div class="flex items-start gap-2">
              <code class="flex-1 break-all rounded-md border border-default bg-default p-2 text-xs">{{ cmd.text }}</code>
              <UButton
                icon="i-lucide-copy"
                color="neutral"
                variant="outline"
                aria-label="Copy"
                @click="copy(cmd.text)"
              />
            </div>
          </div>
          <p class="text-sm text-muted">
            The command works once, within {{ Math.round(install.expires_in / 60) }} minutes.
            {{ install.installs_nib ? 'It installs nib and signs it in.' : 'It signs in nib, which must already be installed.' }}
            If nib is already running, open Settings, Sync &amp; account on the tablet to pick it up.
          </p>
          <div>
            <UButton
              label="Make another"
              color="neutral"
              variant="outline"
              :loading="installing"
              @click="makeInstallLink"
            />
          </div>
        </div>
      </UPageCard>
    </template>
  </UDashboardPanel>
</template>
