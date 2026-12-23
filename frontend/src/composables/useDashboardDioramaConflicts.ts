import { computed, getCurrentInstance, onScopeDispose, shallowRef, watch } from 'vue'
import { getActivePinia, type Pinia } from 'pinia'
import { useAuthStore } from '@/stores/auth'
import { useNotificationStore } from '@/stores/notification'
import { listExpertReviews } from '@/services/collaborationApi'
import { isConflictOpenOrBlocked, mapReviewsToDioramaConflicts } from '@/utils/dioramaConflicts'
import type { ReviewEntry } from '@/types/collaboration'
import type { DashboardDioramaPayload, DioramaConflictOverlayItem } from '@/types/dashboardDiorama'
import type { DioramaAccess } from './useDashboardDioramaData'

const WS_REFRESH_DEBOUNCE_MS = 350

/**
 * 看板白模协同冲突双轨异步数据管线：
 * - 完全独立于 /repo-diorama 与 IndexedDB 缓存，绝不破坏 ETag 304 协商与毫秒级首屏恢复；
 * - 切换时间窗口（14/30/60天）绝不重拉；仅在工作区变更、收到 WS 新验收事件或裁决后增量刷新；
 * - 请求失败静默降级，永不阻塞或污染白模渲染。
 */
export function useDashboardDioramaConflicts(options: {
  workspaceId: () => string
  access: () => DioramaAccess
  payload: () => DashboardDioramaPayload | null
}) {
  const auth = useAuthStore()
  const rawEntries = shallowRef<ReviewEntry[]>([])
  const loading = shallowRef(false)
  const focusedVersion = shallowRef<string | null>(null)
  const hoveredVersion = shallowRef<string | null>(null)
  const drawerVersion = shallowRef<string | null>(null)

  let activeController: AbortController | undefined
  let debounceTimer: number | undefined
  let requestEpoch = 0

  const isAccessDenied = computed(() => {
    const a = options.access()
    return a !== null && a.allowed === false
  })

  const conflicts = computed<DioramaConflictOverlayItem[]>(() => {
    const mapped = mapReviewsToDioramaConflicts(rawEntries.value, options.payload())
    // 优先待我确认 > 续跑受阻 > 跟进中 > 已结束
    const weight = (item: DioramaConflictOverlayItem): number => {
      if (item.phase === 'OPEN' && item.mine) return 0
      if (item.phase === 'OPEN') return 1
      if (item.phase === 'BLOCKED') return 2
      if (item.phase === 'RUNNING' || item.phase === 'QUEUED') return 3
      return 4
    }
    return [...mapped].sort((a, b) => weight(a) - weight(b))
  })

  const attentionCount = computed(() =>
    conflicts.value.filter(item => isConflictOpenOrBlocked(item.phase)).length,
  )

  const conflictsByModule = computed(() => {
    const map = new Map<string, DioramaConflictOverlayItem[]>()
    for (const item of conflicts.value) {
      if (!isConflictOpenOrBlocked(item.phase)) continue
      for (const mid of item.moduleIds) {
        const list = map.get(mid) ?? []
        list.push(item)
        map.set(mid, list)
      }
    }
    return map
  })

  const conflictsByTask = computed(() => {
    const map = new Map<string, DioramaConflictOverlayItem[]>()
    for (const item of conflicts.value) {
      if (!isConflictOpenOrBlocked(item.phase)) continue
      for (const tid of item.taskIds) {
        const list = map.get(tid) ?? []
        list.push(item)
        map.set(tid, list)
      }
    }
    return map
  })

  const activeConflict = computed(() => {
    const version = hoveredVersion.value || focusedVersion.value
    return version ? (conflicts.value.find(item => item.version === version) ?? null) : null
  })

  const focusedConflict = computed(() =>
    focusedVersion.value ? (conflicts.value.find(item => item.version === focusedVersion.value) ?? null) : null,
  )

  function cancelPending() {
    if (debounceTimer !== undefined) {
      window.clearTimeout(debounceTimer)
      debounceTimer = undefined
    }
    activeController?.abort()
    activeController = undefined
    loading.value = false
  }

  function clear() {
    cancelPending()
    requestEpoch++
    rawEntries.value = []
    focusedVersion.value = null
    hoveredVersion.value = null
    drawerVersion.value = null
  }

  async function refresh() {
    const wsId = options.workspaceId()
    const token = auth.token
    if (!wsId || !token || isAccessDenied.value) {
      clear()
      return
    }
    activeController?.abort()
    const controller = new AbortController()
    activeController = controller
    const epoch = ++requestEpoch
    loading.value = true
    try {
      const list = await listExpertReviews(wsId, controller.signal)
      if (epoch !== requestEpoch || controller.signal.aborted || isAccessDenied.value) return
      rawEntries.value = list
      if (focusedVersion.value && !list.some(item => item.version === focusedVersion.value)) {
        focusedVersion.value = null
      }
      if (hoveredVersion.value && !list.some(item => item.version === hoveredVersion.value)) {
        hoveredVersion.value = null
      }
    } catch {
      // 静默降级：冲突队列拉取失败永不打断看板白模正常使用
    } finally {
      if (activeController === controller) {
        activeController = undefined
        loading.value = false
      }
    }
  }

  function scheduleRefresh() {
    if (debounceTimer !== undefined) window.clearTimeout(debounceTimer)
    debounceTimer = window.setTimeout(() => {
      debounceTimer = undefined
      void refresh()
    }, WS_REFRESH_DEBOUNCE_MS)
  }

  function clearConflictFocus() {
    focusedVersion.value = null
    hoveredVersion.value = null
  }

  // 工作区 / 凭证 / 权限变化时同步刷新（不随 days 窗口变动重拉）
  watch(
    [options.workspaceId, () => auth.token, isAccessDenied],
    ([wsId, token, denied]) => {
      if (!wsId || !token || denied) {
        clear()
        return
      }
      void refresh()
    },
    { immediate: true },
  )

  // 安全订阅全站单一 WebSocket 推送的 joint_expert_review 事件（零新增连接、零轮询）
  const vm = getCurrentInstance()
  const activePinia = (vm?.appContext?.config?.globalProperties as { $pinia?: Pinia } | undefined)?.$pinia
    ?? (vm ? undefined : getActivePinia())
  if (activePinia) {
    const notificationStore = useNotificationStore(activePinia)
    const latestReviewNotificationId = computed(() => {
      const wsId = options.workspaceId()
      const hit = notificationStore.items.find(
        item => item.type === 'joint_expert_review' && (!item.workspace_id || item.workspace_id === wsId),
      )
      return hit?.id ?? ''
    })
    watch(latestReviewNotificationId, (next, prev) => {
      if (next && next !== prev && options.workspaceId() && auth.token && !isAccessDenied.value) {
        scheduleRefresh()
      }
    })
  }

  onScopeDispose(cancelPending)

  return {
    conflicts,
    loading,
    attentionCount,
    conflictsByModule,
    conflictsByTask,
    focusedVersion,
    hoveredVersion,
    drawerVersion,
    activeConflict,
    focusedConflict,
    refresh,
    clearConflictFocus,
  }
}
