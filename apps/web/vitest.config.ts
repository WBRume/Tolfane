import { fileURLToPath, URL } from 'node:url'
import { configDefaults, defineConfig } from 'vitest/config'
import vue from '@vitejs/plugin-vue'

export default defineConfig({
  plugins: [vue()],
  resolve: {
    alias: {
      '@contracts': fileURLToPath(new URL('../../contracts', import.meta.url)),
      '@': fileURLToPath(new URL('./src', import.meta.url)),
      '@harmonyos-sans': fileURLToPath(new URL('../../node_modules/harmonyos-sans-sc-webfont-splitted/dist', import.meta.url)),
    },
  },
  test: {
    environment: 'jsdom',
    exclude: [...configDefaults.exclude, 'output/**'],
    globals: true,
    setupFiles: ['./src/test/setup.ts'],
    clearMocks: true,
    restoreMocks: true,
    mockReset: true,
  },
})
