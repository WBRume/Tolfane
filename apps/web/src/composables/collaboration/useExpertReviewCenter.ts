import { computed, onScopeDispose, ref, shallowRef, watch } from 'vue'
import { collaborationApi, listExpertReviews } from '@/services/collaborationApi'
import { connectionFailed, taskBusy, timedOut } from './requestErrors'
import type { ExpertReview, ReviewEntry, ReviewPhase } from '@/types/collaboration'

export const REVIEW_PHASE_LABELS: Record<ReviewPhase, string> = {
  OPEN: '待确认',
  QUEUED: '等待接续',
  RUNNING: '正在对齐',
  BLOCKED: '需要核查',
  DONE: '已对齐',
  EXPIRED: '版本已变更',
}

export const REVIEW_STEP_LABELS: Record<string, string> = {
  QUEUED: '等待接续',
  PREPARING: '准备继续',
  EXECUTING: '正在开发',
  SUCCEEDED: '核对独立改动',
  COVERED: '由获选任务覆盖',
  FAILED: '执行中断',
  BLOCKED: '待核查',
  DONE: '已对齐',
}

export function reviewPhaseGroup(phase: ReviewPhase): 0 | 1 | 2 {
  if (phase === 'OPEN') return 0
  if (phase === 'DONE' || phase === 'EXPIRED') return 2
  return 1
}

export interface ExpertReviewCenterOptions {
  workspaceId: () => string
  taskId: () => string
  activeVersion: () => string
  onDecided?: () => void
}

/**
 * 统一管理全工作区与当前任务的协同冲突验收状态：
 * - 拉取工作区验收列表并区分当前任务关联项与全工作区待办；
 * - 按版本加载单条详情、缓存未提交草稿（choice/note）；
 * - 负责显式版本化提交与对齐阶段（QUEUED/RUNNING）自动轮询。
 */
export function useExpertReviewCenter(options: ExpertReviewCenterOptions) {
  const entries = ref<ReviewEntry[]>([])
  const loaded = shallowRef<ExpertReview>()
  const loadingList = shallowRef(false)
  const loadingDetail = shallowRef(false)
  const sending = shallowRef(false)
  const error = shallowRef('')
  const choice = shallowRef('')
  const note = shallowRef('')

  const drafts = new Map<string, { choice: string; note: string }>()
  let evidenceDeadline = 0
  let listEpoch = 0
  let detailEpoch = 0
  let pollTimer: ReturnType<typeof setTimeout> | undefined

  const taskEntries = computed(() => {
    const tid = options.taskId()
    if (!tid) return []
    return entries.value.filter(row => row.anchor === tid || tid in row.tasks)
  })

  const workspaceOpenCount = computed(() =>
    entries.value.filter(row => row.phase === 'OPEN').length,
  )

  const activeEntry = computed(() => {
    const version = options.activeVersion()
    return entries.value.find(row => row.version === version)
  })

  const item = computed(() => {
    const entry = activeEntry.value
    const detail = loaded.value
    if (!entry || detail?.version !== entry.version || detail.anchor !== entry.anchor) return
    return detail
  })

  const canConfirm = computed(() => {
    const entry = activeEntry.value
    const current = item.value
    return Boolean(entry?.mine && entry.phase === 'OPEN' && current?.can_review && current.phase === 'OPEN'
      && !current.selected && !current.waiting && !current.stale
      && !sending.value && !loadingList.value && !loadingDetail.value
      && (!current.editorial || note.value.trim()) && current.options.some(option => option.task_id === choice.value))
  })

  const nextMineEntry = computed(() => {
    const version = options.activeVersion()
    return entries.value.find(row => row.mine && row.phase === 'OPEN' && row.version !== version)
  })

  const relatedOpenEntry = computed(() => {
    const current = item.value
    if (!current) return undefined
    return entries.value.find(
      row => row.phase === 'OPEN'
        && row.version !== current.version
        && current.options.some(option => option.task_id in row.tasks),
    )
  })

  function clearPoll() {
    if (pollTimer !== undefined) {
      clearTimeout(pollTimer)
      pollTimer = undefined
    }
  }

  function saveDraft(version: string) {
    if (loaded.value?.version === version && loaded.value.can_review && !loaded.value.selected) {
      drafts.set(version, { choice: choice.value, note: note.value })
    }
  }

  function restoreDraft(version: string) {
    const saved = version ? drafts.get(version) : undefined
    choice.value = saved?.choice || ''
    note.value = saved?.note || ''
  }

  function schedulePoll() {
    clearPoll()
    const current = item.value
    const hasOngoing = Boolean(
      (current?.shadow_pending && current.phase === 'OPEN' && Date.now() < evidenceDeadline)
      || (current && ['QUEUED', 'RUNNING'].includes(current.phase))
      || entries.value.some(row => ['QUEUED', 'RUNNING'].includes(row.phase)),
    )
    if (hasOngoing && !sending.value) {
      pollTimer = setTimeout(() => { void refresh() }, 4500)
    }
  }

  async function loadDetail() {
    const ws = options.workspaceId()
    const seq = ++detailEpoch
    const entry = activeEntry.value
    if (!ws || !entry) {
      loaded.value = undefined
      loadingDetail.value = false
      if (options.activeVersion()) error.value = '当前版本已失效，请从列表中选择最新事项'
      schedulePoll()
      return
    }
    loadingDetail.value = true
    error.value = ''
    try {
      const api = collaborationApi(ws, entry.anchor)
      let detail: ExpertReview | undefined
      for (let retry = 0; ; retry++) {
        try {
          detail = (await api.expertReviews(entry.version))[0]
          break
        } catch (failure) {
          if (retry >= 4 || !(taskBusy(failure) || connectionFailed(failure) || timedOut(failure))) throw failure
          await new Promise(resolve => setTimeout(resolve, 300 * 2 ** retry))
          if (seq !== detailEpoch || entry !== activeEntry.value) return
        }
      }
      if (seq !== detailEpoch || entry !== activeEntry.value) return
      if (!detail || detail.version !== entry.version || detail.anchor !== entry.anchor) {
        loaded.value = undefined
        error.value = '任务版本已变化，请查看最新待确认项'
        return
      }
      if (detail.version !== loaded.value?.version) evidenceDeadline = Date.now() + 60000
      loaded.value = detail
      if (detail.editorial) choice.value = detail.editorial.leaders[0] || ''
      if (detail.selected) drafts.delete(entry.version)
    } catch {
      if (seq === detailEpoch) {
        loaded.value = undefined
        error.value = '暂时无法读取验收详情'
      }
    } finally {
      if (seq === detailEpoch) {
        loadingDetail.value = false
        schedulePoll()
      }
    }
  }

  async function refresh() {
    const ws = options.workspaceId()
    if (!ws || sending.value) return
    const seq = ++listEpoch
    ++detailEpoch
    loadingDetail.value = false
    clearPoll()
    loadingList.value = true
    error.value = ''
    try {
      const list = await listExpertReviews(ws)
      if (seq !== listEpoch) return
      entries.value = [...list].sort((a, b) => Number(b.mine) - Number(a.mine))
      loadingList.value = false
      await loadDetail()
    } catch {
      if (seq === listEpoch) {
        loaded.value = undefined
        error.value = '暂时无法读取验收记录'
      }
    } finally {
      if (seq === listEpoch) {
        loadingList.value = false
        schedulePoll()
      }
    }
  }

  async function confirm() {
    const current = item.value
    const selectedTaskId = choice.value
    const ws = options.workspaceId()
    if (!ws || !current || !canConfirm.value) return false
    const token = detailEpoch
    let failed = false
    clearPoll()
    sending.value = true
    error.value = ''
    try {
      const decision = { task_id: selectedTaskId, version: current.version, note: note.value.trim() }
      const api = collaborationApi(ws, current.anchor)
      // Retry only the same signed choice. A different review, changed
      // version, or loss of permission requires a fresh user decision.
      for (let retry = 0; ; retry++) {
        try {
          await api.post('review/expert', decision)
          break
        } catch (failure) {
          if (retry >= 3 || !(taskBusy(failure) || timedOut(failure) || connectionFailed(failure))) throw failure
          await new Promise(resolve => setTimeout(resolve, 350 * (retry + 1)))
          if (ws !== options.workspaceId() || token !== detailEpoch || item.value?.version !== current.version)
            return false
        }
      }
      if (token === detailEpoch) {
        drafts.delete(current.version)
        loaded.value = undefined
        options.onDecided?.()
      }
      return true
    } catch {
      failed = true
      return false
    } finally {
      if (ws === options.workspaceId()) sending.value = false
      if (token === detailEpoch) {
        await refresh()
        if (failed && item.value?.version === current.version && !item.value.selected) {
          error.value = '未能确认，请核对当前版本与审核权限'
        }
      }
    }
  }

  watch(
    options.workspaceId,
    () => {
      ++listEpoch
      ++detailEpoch
      clearPoll()
      entries.value = []
      loaded.value = undefined
      drafts.clear()
      restoreDraft('')
      error.value = ''
      loadingList.value = loadingDetail.value = false
      sending.value = false
      void refresh()
    },
    { immediate: true },
  )

  watch(
    () => options.activeVersion(),
    (nextVersion, prevVersion) => {
      if (prevVersion && prevVersion !== nextVersion) saveDraft(prevVersion)
      restoreDraft(nextVersion)
      ++detailEpoch
      loaded.value = undefined
      loadingDetail.value = false
      error.value = ''
      if (nextVersion && !activeEntry.value) void refresh()
      else void loadDetail()
    },
  )

  onScopeDispose(() => {
    ++listEpoch
    ++detailEpoch
    clearPoll()
  })

  return {
    entries,
    taskEntries,
    item,
    activeEntry,
    nextMineEntry,
    relatedOpenEntry,
    workspaceOpenCount,
    loadingList,
    loadingDetail,
    canConfirm,
    sending,
    error,
    choice,
    note,
    refresh,
    confirm,
  }
}
