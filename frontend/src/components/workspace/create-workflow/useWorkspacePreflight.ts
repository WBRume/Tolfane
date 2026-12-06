import { onScopeDispose, shallowRef, watch } from 'vue'
import api from '@/utils/api'

interface WorkspacePreflight {
  workspace_root_configured: boolean
  name_conflict: boolean
  name_blocked: boolean
  resolved_project_path: string | null
  path_auto_suffixed?: boolean
}

export function useWorkspacePreflight(currentName: () => string, enabled: () => boolean) {
  const result = shallowRef<WorkspacePreflight | null>(null)
  const failure = shallowRef<unknown>(null)
  const pending = shallowRef(false)
  let active: AbortController | null = null

  function reset() {
    active?.abort()
    active = null
    result.value = null
    failure.value = null
    pending.value = false
  }

  async function check(): Promise<WorkspacePreflight | null> {
    if (!enabled() || !currentName()) return null
    active?.abort()
    const request = new AbortController()
    active = request
    const name = currentName()
    pending.value = true
    failure.value = null
    try {
      const { data } = await api.post<WorkspacePreflight>('/workspaces/preflight', { name }, { signal: request.signal })
      if (active !== request || !enabled() || name !== currentName()) return null
      result.value = data
      return data
    } catch (error) {
      if (active === request) {
        result.value = null
        failure.value = error
      }
      return null
    } finally {
      if (active === request) {
        pending.value = false
        active = null
      }
    }
  }

  watch(() => [currentName(), enabled()], (_, __, onCleanup) => {
    reset()
    if (!enabled() || !currentName()) return
    const timer = setTimeout(() => { if (!pending.value && !result.value) void check() }, 300)
    onCleanup(() => clearTimeout(timer))
  })
  onScopeDispose(reset)

  return { result, failure, pending, check, reset }
}
