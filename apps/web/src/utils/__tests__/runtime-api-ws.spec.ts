import { afterEach, beforeEach, describe, expect, it } from 'vitest'
import { createPinia, setActivePinia } from 'pinia'
import api, { buildApiBaseUrl, getApiServerUrl, setApiServerUrl } from '@/utils/api'
import { isDesktop } from '@/utils/runtime'
import { buildBackendWsUrl } from '@/utils/ws'
import type { DesktopApi } from '@/types/desktop'

const desktopWindow = window as Window & { desktopApi?: DesktopApi }

describe('runtime and backend URL helpers', () => {
  beforeEach(() => { setActivePinia(createPinia()) })
  afterEach(() => {
    delete desktopWindow.desktopApi
    setApiServerUrl('http://localhost:8000')
  })

  it('detects desktop only with desktopApi', () => {
    expect(isDesktop()).toBe(false)
    desktopWindow.desktopApi = {} as DesktopApi
    expect(isDesktop()).toBe(true)
  })

  it('normalizes API base URL', () => {
    expect(buildApiBaseUrl('http://localhost:8000/')).toBe('http://localhost:8000/api')
    setApiServerUrl('https://workspace.example.com/')
    expect(api.defaults.baseURL).toBe('https://workspace.example.com/api')
    expect(getApiServerUrl()).toBe('https://workspace.example.com')
  })

  it.each(['web', 'tauri'] as const)('marks requests from %s using the native bridge', async (runtime) => {
    if (runtime !== 'web') desktopWindow.desktopApi = { runtime } as DesktopApi
    const response = await api.post('/workspaces/ws/tasks', {}, {
      headers: { 'X-Client-Platform': 'desktop' },
      adapter: async config => ({ data: config.headers.get('X-Client-Platform'), status: 200,
        statusText: 'OK', headers: {}, config }),
    })
    expect(response.data).toBe(runtime === 'web' ? 'web' : 'desktop')
  })

  it('builds websocket URLs from the current API base', () => {
    setApiServerUrl('https://workspace.example.com')
    expect(buildBackendWsUrl('/ws/task/task-1')).toBe('wss://workspace.example.com/ws/task/task-1')
    expect(buildBackendWsUrl('/ws/api-mock/project-1', { token: 'token-1' })).toBe(
      'wss://workspace.example.com/ws/api-mock/project-1?token=token-1',
    )
  })
})
