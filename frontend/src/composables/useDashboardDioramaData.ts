import { computed, onScopeDispose, shallowRef, watch } from 'vue'
import { isAxiosError } from 'axios'
import { useAuthStore } from '@/stores/auth'
import api, { getApiServerUrl } from '@/utils/api'
import {
  cacheDiorama, dioramaScope, dioramaVersion, discardDiorama, findDiorama, lastDioramaWindow,
  rememberDioramaWindow, restoreDiorama,
  type DioramaCacheEntry,
} from '@/utils/dioramaCache'
import type { DashboardDioramaPayload, DashboardDioramaResponse, DioramaDays } from '@/types/dashboardDiorama'

const RESTORE_BUDGET_MS = 100
const DAY_MS = 86_400_000
export type DioramaAccess = { scope: string; allowed: boolean } | null

function boundedRestore(pending: Promise<DioramaCacheEntry | undefined>) {
  return new Promise<DioramaCacheEntry | undefined>(resolve => {
    const timer = window.setTimeout(() => resolve(undefined), RESTORE_BUDGET_MS)
    void pending.then(entry => {
      window.clearTimeout(timer)
      resolve(entry)
    })
  })
}

export function useDashboardDioramaData(options: {
  workspaceId: () => string
  days: () => DioramaDays
  access: () => DioramaAccess
  show: (payload: DashboardDioramaPayload) => void
  clear: () => void
  reset: (days: DioramaDays) => void
}) {
  const auth = useAuthStore()
  const server = shallowRef(getApiServerUrl())
  const scope = computed(() => dioramaScope(server.value, auth.user?.id, options.workspaceId()))
  const loading = shallowRef(false)
  const error = shallowRef(false)
  const access = computed(() => {
    const result = options.access()
    return result?.scope === scope.value ? result.allowed : undefined
  })
  let active: { controller: AbortController; days: DioramaDays } | undefined
  let displayedDays: DioramaDays | undefined
  let candidate: DioramaCacheEntry | undefined

  const display = (data: DashboardDioramaPayload) => {
    displayedDays = options.days()
    rememberDioramaWindow(scope.value, displayedDays)
    options.show(data)
  }

  function showCached(entry: DioramaCacheEntry) {
    display(entry.data)
    loading.value = false
  }

  function clearView() {
    candidate = undefined
    displayedDays = undefined
    options.clear()
  }

  function stopRequest() {
    active?.controller.abort()
    active = undefined
    loading.value = false
  }

  async function load({ refresh = false } = {}) {
    const wsId = options.workspaceId()
    const requestedDays = options.days()
    const partition = scope.value
    const token = auth.token
    if (!token || !partition || access.value === false) return
    if (active?.days === requestedDays && !refresh) return

    stopRequest()
    candidate = undefined
    error.value = false
    if (refresh) discardDiorama(partition)
    const controller = new AbortController()
    active = { controller, days: requestedDays }
    const current = () => !controller.signal.aborted && scope.value === partition && auth.token === token
      && options.days() === requestedDays && access.value !== false
    loading.value = refresh || displayedDays !== requestedDays
    try {
      let cached = refresh ? undefined : findDiorama(partition, requestedDays)
      if (displayedDays !== undefined && displayedDays !== requestedDays && (!cached || !access.value)) clearView()
      if (!cached && !refresh) {
        const disk = restoreDiorama(partition, wsId, requestedDays)
        cached = await boundedRestore(disk)
        if (!cached) {
          // Slow storage must not delay the request. Its result can still render while the request is pending.
          void disk.then(entry => {
            if (!entry || !current() || active?.controller !== controller) return
            candidate = entry
            if (access.value) showCached(entry)
          })
        }
      }
      if (!current()) return
      candidate = cached
      if (cached && access.value) showCached(cached)

      const version = cached?.data.version
      const res = await api.get<DashboardDioramaResponse>(`/workspaces/${wsId}/dashboard/repo-diorama`, {
        params: { days: requestedDays, refresh },
        headers: dioramaVersion(version) ? { 'If-None-Match': `W/"${version}"` } : undefined,
        validateStatus: status => status === 304 || (status >= 200 && status < 300),
        signal: controller.signal,
      })
      if (!current()) return
      candidate = undefined
      const now = Date.now()
      if (res.status === 304 && cached) {
        cacheDiorama(partition, requestedDays, { data: cached.data, validatedAt: now }, now - cached.validatedAt >= DAY_MS)
        display(cached.data)
        return
      }
      if (res.data?.workspace_id !== wsId || res.data.days !== requestedDays) throw new Error('Unexpected dashboard period')
      const { windows: _windows, ...data } = res.data
      cacheDiorama(partition, requestedDays, { data, validatedAt: now }, true)
      display(data)
    } catch (failure) {
      const invalid = isAxiosError(failure) && [401, 403, 404].includes(failure.response?.status ?? 0)
      // The HTTP interceptor can clear the token before a 401 reaches this handler.
      if (invalid && !controller.signal.aborted) discardDiorama(partition)
      if (!current()) return
      if (invalid) clearView()
      console.error('Failed to load repository diorama', failure)
      error.value = true
    } finally {
      if (active?.controller === controller) {
        active = undefined
        loading.value = false
      }
    }
  }

  watch([scope, () => auth.token], ([partition, token], previous) => {
    if (!token && previous?.[0]) discardDiorama(previous[0])
    stopRequest()
    error.value = false
    clearView()
    options.reset(partition ? lastDioramaWindow(partition) : 30)
    if (partition && token) void load()
  }, { immediate: true })
  watch(options.days, () => { void load() })
  watch(access, (result, previous) => {
    if (result === false) {
      if (scope.value) discardDiorama(scope.value)
      stopRequest()
      clearView()
    } else if (result && candidate?.data.days === options.days()) {
      showCached(candidate)
    } else if (result && previous === false) {
      void load()
    }
  }, { immediate: true })

  const onServerChanged = () => { server.value = getApiServerUrl() }
  window.addEventListener('sdd-server-changed', onServerChanged)
  onScopeDispose(() => {
    window.removeEventListener('sdd-server-changed', onServerChanged)
    stopRequest()
  })

  return { loading, error, load }
}
