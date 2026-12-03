// https://nuxt.com/docs/api/configuration/nuxt-config
export default defineNuxtConfig({
  modules: [
    '@nuxt/ui',
    '@comark/vue'
  ],

  devtools: {
    enabled: true
  },

  css: ['~/assets/css/main.css'],

  app: {
    // The Rust bridge serves this UI at the root (see src/server.rs),
    // so routes are /chat, /status, /logs, /projects, /config.
    baseURL: '/'
  },

  experimental: {
    viewTransition: true
  },

  compatibilityDate: '2026-06-30',

  nitro: {
    prerender: {
      // On Windows, Nitro's prerender payload cache sometimes fails with
      // EPERM on the atomic tmp->final rename (antivirus/file lock race).
      // The .output/public HTML is already written when that happens, so
      // the failure is only in the build-time cache; do not fail the build.
      failOnError: false
    }
  },

  // Development only: forward API calls to the Rust bridge on :8787.
  // (nitro.devProxy is unreliable in Nuxt 4; routeRules proxy works.)
  // The built app uses relative /api and /ai URLs on the same origin,
  // so no Node server is needed at runtime.
  $development: {
    routeRules: {
      '/api/**': { proxy: 'http://127.0.0.1:8787/api/**' },
      '/ai/**': { proxy: 'http://127.0.0.1:8787/ai/**' },
      '/v1/**': { proxy: 'http://127.0.0.1:8787/v1/**' }
    }
  }
})
