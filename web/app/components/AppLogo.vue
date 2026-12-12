<script setup lang="ts">
// The nib mark (a triangle rotated 20°, like a pen nib touching paper) and
// the wordmark, as on the tablet (`ui/brand.slint`).
defineProps<{ collapsed?: boolean }>()
</script>

<template>
  <span class="flex items-center gap-1.5">
    <svg
      viewBox="0 0 24 24"
      class="size-6 shrink-0 text-brand"
      aria-hidden="true"
    >
      <path
        fill="currentColor"
        d="M15.42 2.60 L18.43 19.66 L2.15 13.74 Z"
      />
    </svg>
    <span
      v-if="!collapsed"
      class="text-2xl font-extrabold tracking-tight text-highlighted"
    >nib</span>
  </span>
</template>
