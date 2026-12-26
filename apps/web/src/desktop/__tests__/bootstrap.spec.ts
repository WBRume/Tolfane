import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

const initializeRuntime = vi.fn()
const initializeFloatRuntime = vi.fn()
const loadRuntime = vi.fn()
const loadApp = vi.fn()
const loadFloatApp = vi.fn()

describe('application bootstrap', () => {
  beforeEach(() => {
    vi.resetModules()
    initializeRuntime.mockReset().mockResolvedValue(undefined)
    initializeFloatRuntime.mockReset().mockResolvedValue(undefined)
    loadRuntime.mockReset()
    loadApp.mockReset()
    loadFloatApp.mockReset()
    delete window.desktopApi
    delete window.taskFloatControls
    delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__
    document.body.innerHTML = '<div id="app"></div>'
    vi.doMock('../../main', () => { loadApp(); return {} })
    vi.doMock('../taskFloatApp', () => { loadFloatApp(); return {} })
    vi.doMock('../initialize', () => {
      loadRuntime()
      return { initializeDesktopRuntime: initializeRuntime, initializeTaskFloatRuntime: initializeFloatRuntime }
    })
  })

  afterEach(() => {
    vi.doUnmock('../../main')
    vi.doUnmock('../taskFloatApp')
    vi.doUnmock('../initialize')
    delete window.desktopApi
    delete window.taskFloatControls
    delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__
    history.replaceState(null, '', location.pathname)
  })

  it('loads Web without evaluating Tauri initialization', async () => {
    await import('../../bootstrap')
    await vi.dynamicImportSettled()
    expect(loadApp).toHaveBeenCalledOnce()
    expect(loadRuntime).not.toHaveBeenCalled()
  })

  it('waits for Tauri IPC and HTTP initialization before evaluating application modules', async () => {
    ;(window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {}
    let complete!: () => void
    initializeRuntime.mockReturnValue(new Promise<void>(resolve => { complete = resolve }))
    await import('../../bootstrap')
    await vi.waitFor(() => expect(initializeRuntime).toHaveBeenCalledOnce())
    expect(loadApp).not.toHaveBeenCalled()
    complete()
    await vi.dynamicImportSettled()
    expect(loadApp).toHaveBeenCalledOnce()
  })

  it('mounts only the standalone preview in a task float', async () => {
    history.replaceState(null, '', '#/task-float?id=float-1&workspaceId=w1&taskId=t1')
    ;(window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {}
    await import('../../bootstrap')
    await vi.dynamicImportSettled()
    expect(loadApp).not.toHaveBeenCalled()
    expect(initializeRuntime).not.toHaveBeenCalled()
    expect(initializeFloatRuntime).toHaveBeenCalledTimes(1)
    expect(loadFloatApp).toHaveBeenCalledOnce()
  })

  it('shows initialization failure without loading a partially configured Tauri application', async () => {
    ;(window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {}
    const error = new Error('IPC unavailable')
    const log = vi.spyOn(console, 'error').mockImplementation(() => {})
    const ready = vi.fn()
    window.addEventListener('app:ready', ready, { once: true })
    initializeRuntime.mockRejectedValue(error)
    await import('../../bootstrap')
    await vi.dynamicImportSettled()
    expect(loadApp).not.toHaveBeenCalled()
    expect(document.getElementById('app')?.textContent).toContain('桌面服务启动失败')
    expect(log).toHaveBeenCalledWith('Failed to initialize desktop runtime', error)
    expect(ready).toHaveBeenCalledOnce()
  })
})
