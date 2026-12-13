<script setup lang="ts">
import type { DropdownMenuItem, NavigationMenuItem } from '@nuxt/ui'

const { user, isAdmin, logout } = useAuth()

const links = computed<NavigationMenuItem[]>(() => [
  { label: 'Overview', icon: 'i-lucide-house', to: '/' },
  { label: 'Files', icon: 'i-lucide-folder', to: '/files' },
  { label: 'Sign in a device', icon: 'i-lucide-tablet', to: '/link' },
  ...(isAdmin.value ? [{ label: 'Users', icon: 'i-lucide-users', to: '/users' }] : [])
])

const account = computed<DropdownMenuItem[][]>(() => [
  [{ label: user.value?.email ?? '', type: 'label' }],
  [{ label: 'Sign out', icon: 'i-lucide-log-out', onSelect: logout }]
])
</script>

<template>
  <UDashboardGroup>
    <UDashboardSidebar
      collapsible
      :ui="{ footer: 'border-t border-default' }"
    >
      <template #header="{ collapsed }">
        <NuxtLink
          to="/"
          aria-label="nib"
        >
          <AppLogo :collapsed="collapsed" />
        </NuxtLink>
      </template>

      <template #default="{ collapsed }">
        <UNavigationMenu
          :collapsed="collapsed"
          :items="links"
          orientation="vertical"
        />
      </template>

      <template #footer="{ collapsed }">
        <UDropdownMenu
          :items="account"
          :content="{ align: 'center', collisionPadding: 12 }"
          class="w-full"
        >
          <UButton
            :avatar="{ alt: user?.name }"
            :label="collapsed ? undefined : user?.name"
            :square="collapsed"
            trailing-icon="i-lucide-chevrons-up-down"
            color="neutral"
            variant="ghost"
            block
          />
        </UDropdownMenu>
      </template>
    </UDashboardSidebar>

    <slot />
  </UDashboardGroup>
</template>
