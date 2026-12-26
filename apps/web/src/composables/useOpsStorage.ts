import { computed, onScopeDispose, shallowRef } from 'vue'
import { useI18n } from 'vue-i18n'
import { ElMessage } from 'element-plus'
import api from '@/utils/api'
import type { StorageAction, StorageOverview } from '@/components/ops-storage/storageTypes'

const endpoint = '/admin/storage'

export function useOpsStorage() {
  const { t, te } = useI18n()
  const overview = shallowRef<StorageOverview | null>(null)
  const loading = shallowRef(false)
  const failure = shallowRef('')
  const submitting = shallowRef(false)
  const retryAt = shallowRef(0)
  const now = shallowRef(Date.now())
  let abort: AbortController | undefined
  let poll: number | undefined
  let disposed = false
  const clock = window.setInterval(() => { now.value = Date.now() }, 1000)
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
    failure.value = ''
    loading.value = false
    retryAt.value = 0
  }

  async function load(refresh = false, background = false) {
    clearPoll()
    abort?.abort()
    const controller = new AbortController()
    abort = controller
    if (!background) loading.value = true
    try {
      const { data } = await api.get<StorageOverview>(`${endpoint}/overview`, {
        params: refresh ? { refresh_usage: true } : undefined,
        signal: controller.signal,
      })
      if (controller.signal.aborted) return
      overview.value = data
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

  async function execute(action: StorageAction) {
    if (submitting.value) return
    submitting.value = true
    try {
      if (action.kind === 'collect') {
        const { data } = await api.post<{ status: 'scheduled' | 'completed' }>(`${endpoint}/collect`, undefined, { timeout: 0 })
        if (!disposed) ElMessage.success(t(`ops_storage.result.collect_${data.status}`))
      } else if (action.kind === 'purge') {
        const { data } = await api.post<{ trash: { removed: number; retained: number }; previews: { removed: number; retained: number } }>(`${endpoint}/purge-expired`, undefined, { timeout: 0 })
        if (!disposed) ElMessage.success(t('ops_storage.result.purge', { trash: data.trash.removed, previews: data.previews.removed, retained: data.trash.retained + data.previews.retained }))
      } else {
        await api.post(`${endpoint}/tasks/${encodeURIComponent(action.task.task_id)}/hibernate`, undefined, { timeout: 0 })
        if (!disposed) ElMessage.success(t('ops_storage.result.hibernate'))
      }
      if (!disposed) await load()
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

  return { overview, node, loading, failure, submitting, scanning, retryIn, load, execute, clear }
}
