import { mergeTaskSnapshot } from '@/utils/taskStatusProjection'
import { ref, shallowRef, watch } from 'vue'
import api from '@/utils/api'
import { ElMessage } from 'element-plus'
import { useI18n } from 'vue-i18n'
import type { TaskListFilters, TaskRelationFilter, TaskSessionFilter, TaskTypeFilterValue } from '../types'
import type { TaskRailView } from '@/types/taskRail'

type TaskListPage = {
  items: any[]
  has_more: boolean
  next_cursor?: string | null
  priority_refresh_ms?: number | null
}

type TaskListLoadOptions = {
  reset?: boolean
  clear?: boolean
  trySelectRouteTask?: boolean
  preserveRange?: boolean
}

const PAGE_SIZE = 20
const REFRESH_BATCH_SIZE = 100
const ACTIVITY_REFRESH_DELAY = 200

/**
 * 会话（任务）列表：分页加载、状态/类型/关系三维筛选、跟随切换、滚动加载。
 * 会话选中（selectTask）由组合根注入，列表自身不感知会话编排。
 */
export function useTaskList(options: {
  getWorkspaceId: () => string
  selectRouteTask: (loadOptions?: { allowFetch?: boolean }) => Promise<void>
  canCreateTask: () => boolean
  getRailFilter?: () => { view: TaskRailView; requirementId?: string }
  onLoaded?: () => void
}) {
  const { t } = useI18n()

  const tasks = ref<any[]>([])
  const taskListContainer = ref<HTMLElement | null>(null)
  const taskStatusFilter = ref<TaskSessionFilter>('ALL')
  const taskRelationFilter = ref<TaskRelationFilter[]>([])
  const taskTypeFilter = ref<TaskTypeFilterValue>('ALL')
  const taskSearchQuery = shallowRef('')
  const taskListPage = ref(1)
  const taskListHasMore = ref(false)
  const taskListLoading = ref(false)
  const taskListLoadingMore = ref(false)
  const showTaskModal = ref(false)
  const taskListError = ref(false)
  let requestGeneration = 0
  let requestController: AbortController | undefined
  let nextCursor: string | undefined
  let searchTimer: ReturnType<typeof setTimeout> | undefined
  let refreshTimer: ReturnType<typeof setTimeout> | undefined
  let priorityExpiryTimer: ReturnType<typeof setTimeout> | undefined
  let refreshPending = false
  let disposed = false

  const resolveTaskStatusQuery = () => taskStatusFilter.value === 'ALL' ? undefined : taskStatusFilter.value

  function scheduleActivityRefresh() {
    if (disposed || !options.getWorkspaceId()) return
    refreshPending = true
    if (taskListLoadingMore.value) {
      requestGeneration++
      requestController?.abort()
      taskListLoadingMore.value = false
    }
    if (refreshTimer !== undefined || taskListLoading.value) return
    refreshTimer = setTimeout(() => {
      refreshTimer = undefined
      if (refreshPending && !taskListLoading.value) {
        void loadTasks({ preserveRange: true, trySelectRouteTask: false })
      }
    }, ACTIVITY_REFRESH_DELAY)
  }

  async function loadTasks(loadOptions?: TaskListLoadOptions) {
    const reset = loadOptions?.reset ?? true
    const trySelectRouteTask = loadOptions?.trySelectRouteTask ?? reset
    const shouldClear = loadOptions?.clear ?? (tasks.value.length === 0)
    const preserveRange = Boolean(loadOptions?.preserveRange)
    const requestedCount = preserveRange ? Math.max(1, taskListPage.value) * PAGE_SIZE : PAGE_SIZE
    const firstPage = reset ? 1 : taskListPage.value + 1
    if (reset) {
      clearTimeout(searchTimer)
      clearTimeout(refreshTimer)
      clearTimeout(priorityExpiryTimer)
      refreshTimer = undefined
      refreshPending = false
      requestGeneration++
      requestController?.abort()
      taskListLoading.value = true
      taskListLoadingMore.value = false
      if (shouldClear) {
        tasks.value = []
        taskListHasMore.value = false
      }
      if (!preserveRange) {
        taskListPage.value = 1
        nextCursor = undefined
        if (taskListContainer.value) taskListContainer.value.scrollTop = 0
      }
    } else {
      if (refreshPending || taskListLoading.value || taskListLoadingMore.value || !taskListHasMore.value) return
      taskListLoadingMore.value = true
    }

    const controller = new AbortController()
    requestController = controller
    const generation = requestGeneration
    taskListError.value = false

    const wsId = options.getWorkspaceId()
    const statusQuery = resolveTaskStatusQuery()
    const isCurrent = () => generation === requestGeneration && wsId === options.getWorkspaceId()
    let cursor = reset ? undefined : nextCursor
    try {
      const params: Record<string, string | number> = { ordering: 'activity' }
      if (statusQuery) {
        params.status = statusQuery
      }
      if (taskSearchQuery.value.trim()) {
        params.search = taskSearchQuery.value.trim()
      }
      if (taskTypeFilter.value !== 'ALL') {
        params.task_type = taskTypeFilter.value
      }
      if (taskRelationFilter.value.length > 0) {
        params.relation = taskRelationFilter.value.join(',')
      }
      const rail = options.getRailFilter?.()
      if (rail?.view === 'following') params.following = 'true'
      if (rail?.view === 'independent') params.independent = 'true'
      if (rail?.view === 'requirement' && rail.requirementId) params.requirement_id = rail.requirementId

      const fetched: any[] = []
      let hasMore = false
      let expiryDelay: number | null | undefined
      let requested = 0
      do {
        const pageSize = Math.min(REFRESH_BATCH_SIZE, requestedCount - requested)
        const { data } = await api.get<TaskListPage>(`/workspaces/${wsId}/tasks`, {
          params: {
            ...params,
            page: firstPage + requested / PAGE_SIZE,
            page_size: pageSize,
            ...(cursor ? { cursor } : {}),
          },
          signal: controller.signal,
        })
        if (!isCurrent()) return
        if (Array.isArray(data?.items)) fetched.push(...data.items)
        hasMore = Boolean(data?.has_more)
        cursor = data?.next_cursor || undefined
        expiryDelay = data?.priority_refresh_ms
        requested += pageSize
      } while (cursor && hasMore && requested < requestedCount)

      const existing = new Map(tasks.value.map(task => [task.id, task]))
      const ordered = reset ? new Map() : new Map(existing)
      for (const item of fetched) {
        const target = existing.get(item.id) || ordered.get(item.id) || {}
        mergeTaskSnapshot(target, item)
        ordered.set(item.id, target)
      }
      taskListPage.value = firstPage + requested / PAGE_SIZE - 1
      nextCursor = cursor
      taskListHasMore.value = hasMore
      tasks.value = [...ordered.values()]
      clearTimeout(priorityExpiryTimer)
      if (typeof expiryDelay === 'number' && Number.isFinite(expiryDelay)) {
        priorityExpiryTimer = setTimeout(scheduleActivityRefresh, Math.max(1, expiryDelay))
      }
      options.onLoaded?.()

      if (trySelectRouteTask) {
        await options.selectRouteTask({ allowFetch: reset })
      }
    } catch (e) {
      if (!isCurrent()) return
      if (cursor && (e as { response?: { status?: number } })?.response?.status === 409) {
        refreshPending = true
        return
      }
      taskListError.value = true
      console.error('Failed to load tasks', e)
    } finally {
      if (generation === requestGeneration) {
        if (reset) taskListLoading.value = false
        else taskListLoadingMore.value = false
        if (refreshPending) scheduleActivityRefresh()
      }
    }
  }

  const loadMoreTasks = async () => {
    if (!taskListHasMore.value) return
    await loadTasks({ reset: false, trySelectRouteTask: false })
  }

  const applyTaskFilters = async (filters: TaskListFilters) => {
    taskStatusFilter.value = filters.status
    taskTypeFilter.value = filters.taskType
    taskRelationFilter.value = [...new Set(filters.relations)]
    await loadTasks({ reset: true, trySelectRouteTask: false })
  }

  const resetTaskFilters = async () => {
    await applyTaskFilters({ status: 'ALL', taskType: 'ALL', relations: [] })
  }

  const stopSearchWatch = watch(taskSearchQuery, (query, previousQuery) => {
    if (query.trim() === previousQuery.trim()) return
    clearTimeout(searchTimer)
    requestGeneration++
    requestController?.abort()
    taskListLoading.value = true
    taskListLoadingMore.value = false
    searchTimer = setTimeout(() => {
      void loadTasks({ reset: true, trySelectRouteTask: false })
    }, 250)
  }, { flush: 'sync' })

  const handleTaskListScroll = () => {
    const container = taskListContainer.value
    if (!container || taskListLoading.value || taskListLoadingMore.value || !taskListHasMore.value) return
    const nearBottom = container.scrollTop + container.clientHeight >= container.scrollHeight - 40
    if (nearBottom) {
      void loadMoreTasks()
    }
  }

  const toggleTaskFollow = async (task: any) => {
    const wsId = options.getWorkspaceId()
    const taskId = String(task?.id || '')
    if (!wsId || !taskId) return
    const following = !Boolean(task.is_following)
    try {
      const response = following
        ? await api.put(`/workspaces/${wsId}/tasks/${taskId}/follow`)
        : await api.delete(`/workspaces/${wsId}/tasks/${taskId}/follow`)
      const nextFollowing = Boolean(response.data?.is_following ?? following)
      tasks.value = tasks.value.map((item: any) => (
        item.id === taskId ? { ...item, is_following: nextFollowing } : item
      ))
      if (!nextFollowing && options.getRailFilter?.().view === 'following') {
        await loadTasks({ reset: true, trySelectRouteTask: false })
      }
      return nextFollowing
    } catch (error) {
      console.error('Failed to update task follow state', error)
      ElMessage.error(t('chat.task_follow_failed'))
      return undefined
    }
  }

  // ─── 任务列表条目的定点更新（供会话编排同步状态/补拉快照） ───
  const findTask = (taskId: string) => tasks.value.find((task: any) => task.id === taskId)

  const patchTask = (taskId: string, patch: Record<string, any>) => {
    const target = tasks.value.find((task: any) => task.id === taskId)
    if (target) mergeTaskSnapshot(target, patch)
  }

  const removeTask = (taskId: string) => {
    tasks.value = tasks.value.filter((item: any) => item.id !== taskId)
  }

  /** 列表刷新后把最新摘要合并进当前会话对象，避免旧状态覆盖。 */
  const syncCurrentTaskFromList = (currentTask: any, currentTaskId: string) => {
    if (!currentTaskId) return
    const latest = tasks.value.find((task: any) => task.id === currentTaskId)
    if (latest && currentTask) {
      mergeTaskSnapshot(currentTask, latest)
    }
  }

  const openNewTaskModal = () => {
    if (!options.canCreateTask()) return
    showTaskModal.value = true
  }

  return {
    taskListError,
    dispose: () => {
      disposed = true
      stopSearchWatch()
      clearTimeout(searchTimer)
      clearTimeout(refreshTimer)
      clearTimeout(priorityExpiryTimer)
      requestGeneration++
      requestController?.abort()
    },
    tasks,
    taskListContainer,
    taskStatusFilter,
    taskRelationFilter,
    taskTypeFilter,
    taskSearchQuery,
    taskListHasMore,
    taskListLoading,
    taskListLoadingMore,
    showTaskModal,
    loadTasks,
    scheduleActivityRefresh,
    loadMoreTasks,
    applyTaskFilters,
    resetTaskFilters,
    handleTaskListScroll,
    toggleTaskFollow,
    findTask,
    patchTask,
    removeTask,
    syncCurrentTaskFromList,
    openNewTaskModal,
  }
}
