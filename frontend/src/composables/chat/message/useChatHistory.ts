import { computed, nextTick, ref, shallowRef, watch } from 'vue'
import api from '@/utils/api'
import { ElMessage } from 'element-plus'
import type { useChatMessageContext } from '@/composables/useChatMessageContext'
import { mapHistoryMessages } from '../shared/messageIdentity'
import type { TerminalHistoryRow, useTerminalLogs } from './useTerminalLogs'

type HistoryContext = ReturnType<typeof useChatMessageContext>

/**
 * 历史消息加载：分页历史、锚点上下文（定位某条消息的历史窗口）、
 * 向上翻页的滚动位置保持、路由 messageId 联动。
 * 历史代次（generation）守护所有在途请求：会话切换/撤销后旧响应一律丢弃。
 */
export function useChatHistory(options: {
  getWorkspaceId: () => string
  getCurrentTask: () => any
  route: any
  router: any
  historyContext: HistoryContext
  isTerminalVisible: () => boolean
  messages: {
    reset: () => void
    replaceAll: (items: any[]) => void
    captureIdentitySnapshot: () => Map<string, any>
    applyHistoryPage: (mapped: any[], reset: boolean, snapshot?: Map<string, any>) => void
    appendPage: (mapped: any[], direction: 'before' | 'after') => void
  }
  terminalLogs: Pick<ReturnType<typeof useTerminalLogs>, 'clear' | 'captureSnapshot' | 'restoreFromHistory' | 'prependFromHistory'>
  cards: {
    syncConfirmationCards: () => void
  }
  highlight: {
    highlightedMessageId: { value: string }
    scheduleClear: () => void
    clear: () => void
  }
  getChatContainer: () => HTMLElement | null
  restoreWorkbenchScroll: (taskId: string) => Promise<boolean>
  scrollToChatBottom: () => Promise<void> | void
}) {
  const { historyContext } = options

  const currentPage = ref(1)
  const hasMore = ref(false)
  const loadingMore = ref(false)
  // 首屏/锚点重置加载中：区分“会话正在加载”与“会话确实没有消息”，
  // 避免空态在加载期间误显示“选择一个任务查看会话”。
  const historyLoading = ref(false)
  const hasMoreTerminalLogs = ref(false)
  let terminalLogPage = 0
  let terminalRequest: AbortController | undefined
  let historyGeneration = 0
  let historyRequest: AbortController | undefined
  let restoredTaskId = ''
  let anchorScrollUntil = 0
  let lastScrollTop = 0
  const latestFlight = shallowRef<Promise<void> | null>(null)
  const returningLatest = computed(() => Boolean(latestFlight.value))

  const abortTerminalRequest = () => {
    terminalRequest?.abort()
    terminalRequest = undefined
  }

  const resetTerminalPaging = () => {
    abortTerminalRequest()
    terminalLogPage = 0
    hasMoreTerminalLogs.value = false
  }

  const clearTerminalHistory = () => {
    resetTerminalPaging()
    options.terminalLogs.clear()
  }

  const bumpGeneration = () => {
    historyGeneration += 1
    historyRequest?.abort()
    abortTerminalRequest()
    historyLoading.value = false
    latestFlight.value = null
  }

  const isCurrentTaskId = (taskId: string) => (
    String(options.getCurrentTask()?.id || '') === String(taskId)
  )

  const loadTerminalPage = async (page: number) => {
    const taskId = String(options.getCurrentTask()?.id || '')
    if (!taskId || terminalRequest) return
    const workspaceId = options.getWorkspaceId()
    const request = new AbortController()
    terminalRequest = request
    const liveLogs = page === 1 ? options.terminalLogs.captureSnapshot() : undefined
    try {
      const { data } = await api.get<{ logs: TerminalHistoryRow[]; logs_has_more: boolean }>(
        `/workspaces/${workspaceId}/tasks/${taskId}/history`,
        { params: { page_size: 1, log_page: page }, signal: request.signal },
      )
      if (request.signal.aborted || !isCurrentTaskId(taskId) || workspaceId !== options.getWorkspaceId()) return
      if (liveLogs) options.terminalLogs.restoreFromHistory(data.logs, liveLogs)
      else options.terminalLogs.prependFromHistory(data.logs)
      terminalLogPage = page
      hasMoreTerminalLogs.value = data.logs_has_more
    } catch (error) {
      if (!request.signal.aborted) console.error('Failed to load terminal history', error)
    } finally {
      if (terminalRequest === request) terminalRequest = undefined
    }
  }

  const loadTerminalHistory = async () => {
    if (terminalLogPage === 0) await loadTerminalPage(1)
  }

  const loadOlderTerminalLogs = async () => {
    if (hasMoreTerminalLogs.value) await loadTerminalPage(terminalLogPage + 1)
  }

  const highlightMessage = async (messageId: string, offsetRatio?: number | null): Promise<boolean> => {
    if (!messageId) return false
    await nextTick()
    const container = options.getChatContainer()
    const target = container?.querySelector<HTMLElement>(`[data-message-id="${CSS.escape(messageId)}"]`)
    if (!container || !target) return false
    options.highlight.highlightedMessageId.value = messageId
    const reduceMotion = window.matchMedia?.('(prefers-reduced-motion: reduce)')?.matches
    // The first frames of a smooth jump can still be near the top. Prepending
    // the previous page in those frames would override the browser's scroll.
    anchorScrollUntil = performance.now() + 650
    if (typeof offsetRatio === 'number' && target.offsetHeight > container.clientHeight * 0.5) {
      container.scrollTop += target.getBoundingClientRect().top - container.getBoundingClientRect().top
        - container.clientHeight * 0.2 + target.offsetHeight * offsetRatio
    } else {
      target.scrollIntoView({ block: 'center', behavior: reduceMotion ? 'auto' : 'smooth' })
    }
    options.highlight.scheduleClear()
    return true
  }

  const highlightMessageFromRouteQuery = () => highlightMessage(String(options.route.query.messageId || '').trim())

  const loadHistory = async (taskId: string, reset = true, latest = false) => {
    if (reset && !latest) {
      const routeAnchor = String(options.route.params.taskId) === taskId ? options.route.query.messageId : ''
      const anchor = routeAnchor || historyContext.context.value?.anchor_message_id
      if (anchor) return loadAnchorContext(String(anchor))
      historyContext.reset()
    }
    const workspaceId = options.getWorkspaceId()
    const requestGeneration = ++historyGeneration
    historyRequest?.abort()
    const request = new AbortController()
    historyRequest = request
    if (reset) historyLoading.value = true
    const stillCurrent = () => requestGeneration === historyGeneration && isCurrentTaskId(taskId) && workspaceId === options.getWorkspaceId()
    try {
      if (reset) {
        currentPage.value = 1
      }

      // 请求前先记录身份快照：期间新增的本地消息（如正在发送的气泡）不会被快照覆盖
      const identitySnapshot = reset ? options.messages.captureIdentitySnapshot() : undefined
      const liveLogs = reset && options.isTerminalVisible() ? options.terminalLogs.captureSnapshot() : undefined

      const res = await api.get(`/workspaces/${workspaceId}/tasks/${taskId}/history`, {
        params: { page: currentPage.value, page_size: 50, log_limit: liveLogs ? undefined : 1 },
        signal: request.signal,
      })
      if (!stillCurrent()) return false
      const { messages: hMessages, logs: hLogs, has_more, logs_has_more } = res.data
      hasMore.value = has_more

      const mapped = mapHistoryMessages(hMessages)

      if (reset) {
        if (latest) historyContext.reset()
        options.messages.applyHistoryPage(mapped, true, identitySnapshot)
        options.cards.syncConfirmationCards()
        // 对话区只取接口允许的最小日志页。终端首屏在打开时取完整的日志页。
        if (liveLogs) {
          resetTerminalPaging()
          options.terminalLogs.restoreFromHistory(hLogs, liveLogs)
          terminalLogPage = 1
          hasMoreTerminalLogs.value = Boolean(logs_has_more)
        }

        await nextTick()
        if (!stillCurrent()) return false
        if (!latest && options.route.query.messageId) {
          await highlightMessageFromRouteQuery()
        } else if (!latest && restoredTaskId !== taskId) {
          await options.restoreWorkbenchScroll(taskId)
          if (stillCurrent()) restoredTaskId = taskId
        }
      } else {
        // 向上加载更早消息：prepend 到列表前面
        options.messages.applyHistoryPage(mapped, false)
      }
      return stillCurrent()
    } catch (e) {
      if (!request.signal.aborted) console.error('Failed to load history', e)
      return false
    } finally {
      if (historyRequest === request) historyRequest = undefined
      if (reset && requestGeneration === historyGeneration) historyLoading.value = false
    }
  }

  const loadAnchorContext = async (messageId: string, offsetRatio?: number | null, requireTarget = false) => {
    const taskId = String(options.getCurrentTask()?.id || '')
    if (!taskId) return false
    historyRequest?.abort()
    const requestGeneration = ++historyGeneration
    historyLoading.value = true
    try {
      const result = await historyContext.load(options.getWorkspaceId(), taskId, messageId)
      if (!result || requestGeneration !== historyGeneration || !isCurrentTaskId(taskId)) return false
      options.messages.replaceAll(mapHistoryMessages(result.messages))
      hasMore.value = result.has_before
      const located = await highlightMessage(messageId, offsetRatio)
      return (!requireTarget || located) && requestGeneration === historyGeneration && isCurrentTaskId(taskId)
    } catch (error: any) {
      const missing = error.response?.status === 404
      if (error.code !== 'ERR_CANCELED') ElMessage.warning(missing ? '该消息已被撤销或删除' : '历史上下文暂不可用，请回到最新会话')
      return !requireTarget && missing && isCurrentTaskId(taskId) && String(options.route.query.messageId || '') === messageId
    } finally {
      if (requestGeneration === historyGeneration) historyLoading.value = false
    }
  }

  const jumpToTurn = async (messageId: string, offsetRatio?: number | null) => {
    const taskId = String(options.getCurrentTask()?.id || '')
    if (await highlightMessage(messageId, offsetRatio)) return isCurrentTaskId(taskId)
    return Boolean(taskId && isCurrentTaskId(taskId)) && loadAnchorContext(messageId, offsetRatio, true)
  }

  const loadContextDirection = async (direction: 'before' | 'after') => {
    const task = options.getCurrentTask()
    if (!task || historyContext.loading.value || returningLatest.value) return
    const atGeneration = historyGeneration
    try {
      const result = await historyContext.more(options.getWorkspaceId(), task.id, direction)
      if (!result || !isCurrentTaskId(task.id) || atGeneration !== historyGeneration) return
      const container = options.getChatContainer()
      const oldHeight = container?.scrollHeight || 0
      const oldTop = container?.scrollTop || 0
      const mapped = mapHistoryMessages(result.messages)
      options.messages.appendPage(mapped, direction)
      hasMore.value = Boolean(historyContext.context.value?.has_before)
      await nextTick()
      if (container && direction === 'before' && atGeneration === historyGeneration && isCurrentTaskId(task.id)) {
        container.scrollTop = oldTop + container.scrollHeight - oldHeight
      }
    } catch (error: any) {
      if (error?.code !== 'ERR_CANCELED') ElMessage.warning('历史窗口已失效，请重新定位或回到最新')
    }
  }

  const returnToLatest = (refresh = false): Promise<void> => {
    if (latestFlight.value) return latestFlight.value
    const taskId = String(options.getCurrentTask()?.id || '')
    if (!taskId) return Promise.resolve()
    const run = async () => {
      if (refresh || historyContext.anchored.value || options.route.query.messageId) {
        if (!await loadHistory(taskId, true, true) || !isCurrentTaskId(taskId)) return
        if (options.route.query.messageId) {
          const query = { ...options.route.query }
          delete query.messageId
          await options.router.replace({ query })
        }
      }
      if (!isCurrentTaskId(taskId)) return
      options.highlight.clear()
      restoredTaskId = taskId
      await options.scrollToChatBottom()
    }
    const flight = run().finally(() => {
      if (latestFlight.value === flight) latestFlight.value = null
    })
    latestFlight.value = flight
    return flight
  }

  const loadOlderMessages = async () => {
    const task = options.getCurrentTask()
    if (historyContext.anchored.value) { await loadContextDirection('before'); return }
    if (!hasMore.value || historyLoading.value || returningLatest.value || loadingMore.value || !task) return

    loadingMore.value = true
    const container = options.getChatContainer()
    const prevScrollHeight = container?.scrollHeight || 0
    const prevScrollTop = container?.scrollTop || 0

    const page = currentPage.value + 1
    currentPage.value = page
    try {
      if (!await loadHistory(task.id, false)) {
        if (isCurrentTaskId(task.id) && currentPage.value === page) currentPage.value = page - 1
        return
      }

      // 保持滚动位置不跳动
      await nextTick()
      if (container && isCurrentTaskId(task.id) && container === options.getChatContainer()) {
        const newScrollHeight = container.scrollHeight
        container.scrollTop = prevScrollTop + newScrollHeight - prevScrollHeight
      }
    } finally {
      loadingMore.value = false
    }
  }

  const handleChatScroll = (wheelDelta = 0) => {
    const container = options.getChatContainer()
    if (!container) return
    const top = container.scrollTop
    const movingDown = wheelDelta > 0 || (wheelDelta === 0 && top > lastScrollTop)
    lastScrollTop = top
    if (historyLoading.value || returningLatest.value || performance.now() < anchorScrollUntil) return
    if (movingDown && historyContext.anchored.value && historyContext.context.value?.has_after
      && container.scrollHeight - container.clientHeight - top <= 80) {
      void loadContextDirection('after')
      return
    }
    // 滚动到顶部附近时加载更早消息
    if (wheelDelta <= 0 && top < 50 && hasMore.value && !loadingMore.value) {
      void loadOlderMessages()
    }
  }

  const resetPaging = () => {
    historyContext.reset()
    restoredTaskId = ''
    anchorScrollUntil = 0
    lastScrollTop = 0
    currentPage.value = 1
    hasMore.value = false
  }

  // 路由 messageId 联动：定位/回到最新
  watch(() => String(options.route.query.messageId || ''), (messageId, old) => {
    const currentTaskId = String(options.getCurrentTask()?.id || '')
    if (currentTaskId !== String(options.route.params.taskId)) return
    if (messageId && messageId !== old) void loadAnchorContext(messageId)
    else if (!messageId && historyContext.anchored.value) {
      historyContext.reset()
      if (currentTaskId) void loadHistory(currentTaskId, true)
    }
  })

  return {
    currentPage,
    hasMore,
    loadingMore,
    historyLoading,
    bumpGeneration,
    loadHistory,
    loadTerminalHistory,
    clearTerminalHistory,
    loadOlderTerminalLogs,
    hasMoreTerminalLogs,
    loadAnchorContext,
    jumpToTurn,
    loadContextDirection,
    returnToLatest,
    returningLatest,
    loadOlderMessages,
    handleChatScroll,
    resumeManualScroll: () => { anchorScrollUntil = 0 },
    highlightMessageFromRouteQuery,
    resetPaging,
  }
}
