import { computed, onScopeDispose, shallowRef } from 'vue'
import { useI18n } from 'vue-i18n'
import { ElMessage } from 'element-plus'
import api from '@/utils/api'
import type { StorageAction, StorageOverview } from '@/components/ops-storage/storageTypes'

const endpoint = '/admin/storage'

export function useOpsStorage() {
  const { t, te } = useI18n()
  const overview = shallowRef<StorageOverview | null>(null)
  const selectedNodeId = shallowRef<string | null>(null)
  const loading = shallowRef(false)
  const failure = shallowRef('')
  const submitting = shallowRef(false)
  const retryAt = shallowRef(0)
  const now = shallowRef(Date.now())
  let abort: AbortController | undefined
  let poll: number | undefined
  let disposed = false
  const clock = window.setInterval(() => { now.value = Date.now() }, 1000)
  const nodes = computed(() => overview.value?.nodes ?? [])
  const selectedSummary = computed(() => {
    const list = nodes.value
    if (!list.length) return null
    const id = selectedNodeId.value ?? overview.value?.selected_node_id ?? null
    return list.find(node => node.node_id === id) ?? null
  })
  const node = computed(() => overview.value?.node.status === 'online' ? overview.value.node : null)
  const sources = computed(() => [overview.value?.local.usage, node.value?.usage].filter(usage => usage != null))
  const scanning = computed(() => sources.value.some(usage => usage.status === 'scanning'))
  const retryIn = computed(() => Math.max(0, Math.ceil((retryAt.value - now.value) / 1000)))

  function errorMessage(error: unknown, fallback: string): string {
    const detail = (error as { response?: { data?: { detail?: { code?: string } } } }).response?.data?.detail
    const key = `ops_storage.errors.${detail?.code}`
    return detail?.code && te(key) ? t(key) : t(fallback)
  }

  function clearPoll() {
    window.clearTimeout(poll)
    poll = undefined
  }

  function clear() {
    abort?.abort()
    clearPoll()
    overview.value = null
    selectedNodeId.value = null
    failure.value = ''
    loading.value = false
    retryAt.value = 0
  }

  async function load(refresh = false, background = false, nodeId?: string) {
    clearPoll()
    abort?.abort()
    const controller = new AbortController()
    abort = controller
    if (!background) loading.value = true
    const targetNodeId = nodeId ?? selectedNodeId.value ?? undefined
    const params: Record<string, unknown> = {}
    if (refresh) params.refresh_usage = true
    if (targetNodeId) params.node_id = targetNodeId
    try {
      const { data } = await api.get<StorageOverview>(`${endpoint}/overview`, {
        ...(Object.keys(params).length ? { params } : {}),
        signal: controller.signal,
      })
      if (controller.signal.aborted) return
      overview.value = data
      selectedNodeId.value = data.selected_node_id ?? nodeId ?? null
      failure.value = ''
      now.value = Date.now()
      retryAt.value = now.value + 1000 * Math.min(...sources.value.map(usage => usage.retry_after_seconds))
      if (scanning.value) poll = window.setTimeout(() => { void load(false, true) }, 1800)
    } catch (error) {
      if (!controller.signal.aborted) failure.value = errorMessage(error, 'ops_storage.load_failed')
    } finally {
      if (abort === controller) loading.value = false
    }
  }

  function selectNode(nodeId: string) {
    if (!nodeId) return
    selectedNodeId.value = nodeId
    failure.value = ''
    return load(false, false, nodeId)
  }

  async function execute(action: StorageAction) {
    if (submitting.value) return
    submitting.value = true
    const targetNodeId = selectedNodeId.value
    const nodeLabel = selectedSummary.value?.display_name || targetNodeId || ''
    const nodeParams = targetNodeId ? { params: { node_id: targetNodeId } } : {}
    try {
      if (action.kind === 'collect') {
        const { data } = await api.post<{ status: 'scheduled' | 'completed' }>(`${endpoint}/collect`, undefined, { ...nodeParams, timeout: 0 })
        if (!disposed) ElMessage.success(t(`ops_storage.result.collect_${data.status}`, { node: nodeLabel }))
      } else if (action.kind === 'purge') {
        const { data } = await api.post<{ trash: { removed: number; retained: number }; previews: { removed: number; retained: number } }>(`${endpoint}/purge-expired`, undefined, { ...nodeParams, timeout: 0 })
        if (!disposed) ElMessage.success(t('ops_storage.result.purge', { node: nodeLabel, trash: data.trash.removed, previews: data.previews.removed, retained: data.trash.retained + data.previews.retained }))
      } else {
        await api.post(`${endpoint}/tasks/${encodeURIComponent(action.task.task_id)}/hibernate`, undefined, { timeout: 0 })
        if (!disposed) ElMessage.success(t('ops_storage.result.hibernate'))
      }
      if (!disposed) await load(false, false, selectedNodeId.value ?? undefined)
    } catch (error) {
      if (!disposed) ElMessage.error(errorMessage(error, 'ops_storage.action_failed'))
    } finally {
      submitting.value = false
    }
  }

  onScopeDispose(() => {
    disposed = true
    clear()
    window.clearInterval(clock)
  })

  return {
    overview,
    node,
    nodes,
    selectedNodeId,
    selectedSummary,
    loading,
    failure,
    submitting,
    scanning,
    retryIn,
    load,
    selectNode,
    execute,
    clear,
  }
}
