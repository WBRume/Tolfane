import { migrateStorage } from './utils/storageMigration'
import { TASK_FLOAT_ROUTE } from './types/taskFloat'

async function startApp(): Promise<void> {
  migrateStorage()
  if ('__TAURI_INTERNALS__' in window && location.hash.startsWith(`#${TASK_FLOAT_ROUTE}?`)) {
    const { initializeTaskFloatRuntime } = await import('./desktop/initialize')
    await initializeTaskFloatRuntime()
    await import('./desktop/taskFloatApp')
    return
  }
  // Initialize native IPC and HTTP before the router evaluates its API constants.
  if (!window.desktopApi && '__TAURI_INTERNALS__' in window) {
    const { initializeDesktopRuntime } = await import('./desktop/initialize')
    await initializeDesktopRuntime()
  }
  await import('./main')
}

void startApp().catch(error => {
  console.error('Failed to initialize desktop runtime', error)
  const root = document.getElementById('app')
  if (root) root.textContent = '桌面服务启动失败，请重启应用。'
  window.dispatchEvent(new Event('app:ready'))
})
