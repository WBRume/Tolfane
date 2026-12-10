import { effectScope, reactive, ref } from 'vue'
import { describe, expect, it, vi } from 'vitest'
import { useChatHistory } from '../message/useChatHistory'
import { useTerminalLogs } from '../message/useTerminalLogs'
import { useChatMessageContext } from '@/composables/useChatMessageContext'
import { liveTurnPreview } from '../message/useChatTurnNavigation'

const api = vi.hoisted(() => ({ get: vi.fn() }))
vi.mock('@/utils/api', () => ({ default: api }))

const setup = (terminalVisible = false) => {
  const scope = effectScope()
  const taskId = ref('task')
  const container = document.createElement('div')
  Object.defineProperty(container, 'scrollHeight', { configurable: true, value: 1000 })
  const restore = vi.fn().mockResolvedValue(true)
  const applyHistoryPage = vi.fn()
  const appendPage = vi.fn()
  const scrollToChatBottom = vi.fn()
  const terminalLogs = useTerminalLogs()
  const prependFromHistory = vi.spyOn(terminalLogs, 'prependFromHistory')
  const historyContext = scope.run(() => useChatMessageContext())!
  const history = scope.run(() => useChatHistory({
    getWorkspaceId: () => 'w', getCurrentTask: () => ({ id: taskId.value }),
    route: reactive({ params: { taskId: 'task' }, query: {} }), router: { replace: vi.fn() },
    historyContext,
    isTerminalVisible: () => terminalVisible,
    messages: { reset: vi.fn(), replaceAll: vi.fn(), captureIdentitySnapshot: () => new Map(), applyHistoryPage, appendPage },
    terminalLogs,
    cards: { syncConfirmationCards: vi.fn() },
    highlight: { highlightedMessageId: { value: '' }, scheduleClear: vi.fn(), clear: vi.fn() },
    getChatContainer: () => container, restoreWorkbenchScroll: restore, scrollToChatBottom,
  }))!
  api.get.mockReset().mockResolvedValue({ data: { messages: [], logs: [], has_more: true } })
  return { scope, taskId, container, restore, history, historyContext, applyHistoryPage, appendPage, scrollToChatBottom, prependFromHistory, terminalLogs }
}

describe('chat history scroll continuity', () => {
  it('restores the saved view once on entry, without restoring old positions on later snapshots', async () => {
    const runtime = setup()
    try {
      await runtime.history.loadHistory('task')
      expect(runtime.restore).toHaveBeenCalledOnce()
      runtime.container.scrollTop = 680
      await runtime.history.loadHistory('task')
      expect(runtime.restore).toHaveBeenCalledOnce()
      expect(runtime.container.scrollTop).toBe(680)
      runtime.history.resetPaging()
      await runtime.history.loadHistory('task')
      expect(runtime.restore).toHaveBeenCalledTimes(2)
    } finally { runtime.scope.stop() }
  })

  it('preserves the original offset when older messages are prepended near the top', async () => {
    const runtime = setup()
    try {
      await runtime.history.loadHistory('task')
      runtime.container.scrollTop = 32
      runtime.applyHistoryPage.mockImplementation(() => {
        Object.defineProperty(runtime.container, 'scrollHeight', { value: 1600 })
      })
      await runtime.history.loadOlderMessages()
      expect(runtime.container.scrollTop).toBe(632)
    } finally { runtime.scope.stop() }
  })

  it('keeps older-page loading from interrupting a jump within the current page', async () => {
    const runtime = setup()
    vi.stubGlobal('CSS', { escape: (value: string) => value })
    const input = document.createElement('div')
    input.dataset.messageId = 'turn-1'
    input.scrollIntoView = vi.fn()
    runtime.container.appendChild(input)
    try {
      await runtime.history.loadHistory('task')
      await expect(runtime.history.jumpToTurn('turn-1')).resolves.toBe(true)
      expect(input.scrollIntoView).toHaveBeenCalledOnce()
      runtime.history.handleChatScroll()
      expect(api.get).toHaveBeenCalledOnce()
      runtime.history.resumeManualScroll()
      runtime.history.handleChatScroll()
      expect(api.get).toHaveBeenCalledTimes(2)
    } finally {
      vi.unstubAllGlobals()
      runtime.scope.stop()
    }
  })

  it('loads older terminal events after the message history has reached its first page', async () => {
    const runtime = setup(true)
    const older = [{ id: 'older-log', type: 'STATUS', content: 'ready', created_at: '2026-01-01T00:00:00Z' }]
    try {
      api.get.mockResolvedValueOnce({ data: { messages: [], logs: [], has_more: false, logs_has_more: true } })
      api.get.mockResolvedValueOnce({ data: { logs: older, logs_has_more: false } })
      await runtime.history.loadHistory('task')
      expect(runtime.history.hasMore.value).toBe(false)
      await runtime.history.loadOlderTerminalLogs()
      expect(api.get).toHaveBeenLastCalledWith('/workspaces/w/tasks/task/history', {
        params: { page_size: 1, log_page: 2 },
        signal: expect.any(AbortSignal),
      })
      expect(runtime.prependFromHistory).toHaveBeenCalledWith(older)
      expect(runtime.history.hasMoreTerminalLogs.value).toBe(false)
    } finally { runtime.scope.stop() }
  })

  it('limits log downloads for the platform view and loads full terminal history once on demand', async () => {
    const runtime = setup()
    const entry = { id: 'log', type: 'STATUS', content: 'ready', created_at: '2026-01-01T00:00:00Z' }
    api.get.mockResolvedValue({ data: { messages: [], logs: [entry], has_more: false, logs_has_more: true } })
    try {
      await runtime.history.loadHistory('task')
      expect(api.get).toHaveBeenCalledOnce()
      expect(api.get).toHaveBeenLastCalledWith('/workspaces/w/tasks/task/history', {
        params: { page: 1, page_size: 50, log_limit: 1 }, signal: expect.any(AbortSignal),
      })
      expect(runtime.terminalLogs.logs.value).toHaveLength(0)

      await runtime.history.loadTerminalHistory()
      await runtime.history.loadTerminalHistory()
      expect(api.get).toHaveBeenCalledTimes(2)
      expect(api.get).toHaveBeenLastCalledWith('/workspaces/w/tasks/task/history', {
        params: { page_size: 1, log_page: 1 }, signal: expect.any(AbortSignal),
      })
      expect(runtime.terminalLogs.logs.value).toMatchObject([{ id: 'log' }])
      expect(runtime.history.hasMoreTerminalLogs.value).toBe(true)
    } finally { runtime.scope.stop() }
  })

  it('reports reset history loading until the request settles', async () => {
    const runtime = setup()
    const response = { data: { messages: [], logs: [], has_more: false } }
    let finish!: (value: typeof response) => void
    api.get.mockImplementationOnce(() => new Promise(resolve => { finish = resolve }))
    try {
      const flight = runtime.history.loadHistory('task')
      expect(runtime.history.historyLoading.value).toBe(true)
      finish(response)
      await flight
      expect(runtime.history.historyLoading.value).toBe(false)
    } finally { runtime.scope.stop() }
  })

  it('cancels the previous task history and ignores a late response after switching tasks', async () => {
    const runtime = setup()
    const response = { data: { messages: [], logs: [], has_more: false } }
    let finishPrevious!: (value: typeof response) => void
    api.get.mockImplementationOnce(() => new Promise(resolve => { finishPrevious = resolve }))
    try {
      const previous = runtime.history.loadHistory('task')
      const previousSignal = api.get.mock.lastCall?.[1].signal
      runtime.history.bumpGeneration()
      runtime.taskId.value = 'next'

      await expect(runtime.history.loadHistory('next')).resolves.toBe(true)
      finishPrevious(response)
      await expect(previous).resolves.toBe(false)
      expect(previousSignal.aborted).toBe(true)
      expect(runtime.applyHistoryPage).toHaveBeenCalledOnce()
    } finally { runtime.scope.stop() }
  })

  it('loads later pages when scrolling down at the end of a historical window', async () => {
    const { scope, history, historyContext, container, appendPage } = setup()
    Object.defineProperty(container, 'clientHeight', { value: 400 })
    try {
      api.get.mockResolvedValueOnce({ data: { messages: [], has_after: true, after_cursor: 'cursor-1' } })
      await historyContext.load('w', 'task', 'old')
      api.get.mockResolvedValueOnce({ data: { messages: [], has_after: false } })
      container.scrollTop = 300
      history.handleChatScroll(120)
      expect(api.get).toHaveBeenCalledOnce()
      container.scrollTop = 600
      history.handleChatScroll(120)
      expect(api.get).toHaveBeenLastCalledWith('/workspaces/w/tasks/task/messages/context', {
        params: { cursor: 'cursor-1', direction: 'after' }, signal: expect.any(AbortSignal),
      })
      await vi.waitFor(() => expect(appendPage).toHaveBeenCalledWith([], 'after'))
      expect(historyContext.anchored.value).toBe(true)
      history.resetPaging()
      expect(historyContext.context.value).toBeNull()
    } finally { scope.stop() }
  })

  it('only fetches a new latest page when returning from a historical window', async () => {
    const { scope, history, historyContext, scrollToChatBottom } = setup()
    try {
      await history.returnToLatest()
      expect(api.get).not.toHaveBeenCalled()
      expect(scrollToChatBottom).toHaveBeenCalledOnce()

      api.get.mockResolvedValueOnce({ data: { messages: [] } })
      await historyContext.load('w', 'task', 'old')
      const flight = history.returnToLatest()
      expect(history.returnToLatest()).toBe(flight)
      expect(historyContext.anchored.value).toBe(true)
      await flight
      expect(api.get).toHaveBeenCalledTimes(2)
      expect(historyContext.anchored.value).toBe(false)
      expect(scrollToChatBottom).toHaveBeenCalledTimes(2)
    } finally { scope.stop() }
  })
})

it('limits a streaming preview to the current effective input interval', () => {
  const messages = [
    { id: 'first', role: 'user', content: 'First request' },
    { id: 'pending', role: 'user', content: 'Pending', metadata: { steering: { status: 'pending' } } },
    { id: 'submission-new', role: 'user', content: 'Provisional receipt', delivery_status: 'preparing' },
    { id: 'partial', role: 'assistant', content: 'First reply', streaming: true },
    { id: 'receipt', role: 'assistant', content: 'Hidden', metadata: { confirmation_resolution: {} } },
    { id: 'image', role: 'user', delivery_status: 'executing', metadata: { chat_images: [{ id: 'image-1' }] } },
    { id: 'new-reply', role: 'assistant', content: 'Image reply', streaming: true },
  ]
  expect(liveTurnPreview(messages, 'first').reply).toBe('First reply')
  expect(liveTurnPreview(messages, 'pending').reply).toBe('')
  expect(liveTurnPreview(messages, 'image').reply).toBe('Image reply')
})
