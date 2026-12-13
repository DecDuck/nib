// https://nuxt.com/docs/api/configuration/nuxt-config

// nib-server in development (`NIB_API_URL` to change).
const devApi = process.env.NIB_API_URL ?? 'http://127.0.0.1:3000'

export default defineNuxtConfig({
  modules: [
    '@nuxt/eslint',
    '@nuxt/ui'
  ],

  devtools: {
    enabled: true
  },

  css: ['~/assets/css/main.css'],

  ui: {
    eslint: {
      rules: {
        'no-unknown-classes': 'error',
        'no-conflicting-classes': 'error',
        'no-palette-colors': 'error'
      }
    }
  },

  runtimeConfig: {
    // nib-server's API as this server reaches it, for server-side rendering
    // (NUXT_API_URL; in Kubernetes, the service's address). The browser uses
    // /api on this origin instead: the dev proxy below, or the ingress.
    apiUrl: `${devApi}/api`
  },

  // nib-server has 3000.
  devServer: {
    port: 3001
  },

  compatibilityDate: '2026-06-30',

  // In development this server stands in for the ingress: /api/** goes to
  // nib-server, so the browser only ever talks to this origin. `ws`: the
  // live connection (/api/live) is a WebSocket.
  nitro: {
    devProxy: {
      '/api': { target: `${devApi}/api`, changeOrigin: true, ws: true }
    }
  },

  eslint: {
    config: {
      stylistic: {
        commaDangle: 'never',
        braceStyle: '1tbs'
      }
    }
  },

  icon: {
    // Off /api, which belongs to nib-server (the ingress sends it there).
    localApiEndpoint: '/_nuxt_icon',
    // Bundle the icons the app uses, so they need no request at all.
    clientBundle: { scan: true }
  }
})
