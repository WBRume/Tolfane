import { createDesktopApi } from '../../desktop/api'
import type { DesktopSaveRequest } from '../types/desktop'
import { configureNativeHttp } from '../utils/http'

export async function initializeTaskFloatRuntime(): Promise<void> {
  const [{ invoke }, { fetch }] = await Promise.all([
    import('@tauri-apps/api/core'),
    import('@tauri-apps/plugin-http'),
  ])
  configureNativeHttp(fetch)
  window.taskFloatControls = {
    close: () => invoke('task_float_finish', { returnToClient: false }),
    returnToClient: () => invoke('task_float_finish', { returnToClient: true }),
    drag: navigator.platform.startsWith('Mac') ? request => invoke('task_float_drag', { request }) : undefined,
  }
}

export async function initializeDesktopRuntime(): Promise<void> {
  if (window.desktopApi || !('__TAURI_INTERNALS__' in window)) return
  const [{ invoke }, { listen }, { fetch }, { getCurrentWindow }] = await Promise.all([
    import('@tauri-apps/api/core'),
    import('@tauri-apps/api/event'),
    import('@tauri-apps/plugin-http'),
    import('@tauri-apps/api/window'),
  ])
  if (navigator.platform.startsWith('Win')) {
    window.addEventListener('app:ready', () => {
      void invoke('desktop_invoke', { channel: 'workspace-window:ready', payload: null }).catch(console.error)
    }, { once: true })
  }
  const listeners = new Map<string, Set<(payload: any) => void>>()
  const unlisten = await listen<{ channel: string; payload: unknown }>('desktop-event', event => {
    for (const listener of listeners.get(event.payload.channel) ?? []) listener(event.payload.payload)
  })
  window.addEventListener('beforeunload', unlisten, { once: true })
  const platform = await invoke<string>('desktop_platform')
  configureNativeHttp(fetch)
  window.desktopApi = createDesktopApi({
    runtime: 'tauri',
    platform,
    secondaryWorkspaceWindow: getCurrentWindow().label !== 'main',
    invoke: (channel, payload) => {
      if (channel === 'download:save') return saveBinary(invoke, payload as DesktopSaveRequest)
      return invoke('desktop_invoke', { channel, payload: payload ?? null })
    },
    subscribe: (channel, listener) => {
      let channelListeners = listeners.get(channel)
      if (!channelListeners) listeners.set(channel, channelListeners = new Set())
      channelListeners.add(listener)
      return () => { channelListeners.delete(listener) }
    },
  })
}

export function saveBinary<T>(invoke: typeof import('@tauri-apps/api/core').invoke, request: DesktopSaveRequest) {
  const bytes = request.data instanceof Uint8Array ? request.data : new Uint8Array(request.data)
  return invoke<T>('desktop_save', bytes, {
    headers: { 'x-save-name': encodeURIComponent(request.suggestedName || 'download.bin') },
  })
}
