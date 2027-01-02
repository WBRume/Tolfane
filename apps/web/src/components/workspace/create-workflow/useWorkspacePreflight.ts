import { onScopeDispose, shallowRef, watch } from 'vue'
import api from '@/utils/api'

export interface WorkspacePreflight {
  workspace_root_configured: boolean
  name_conflict: boolean
  name_blocked: boolean
  resolved_project_path: string | null
  path_auto_suffixed?: boolean
  target_node_id?: string | null
  resolved_node_id?: string | null
  resolved_node_name?: string | null
  allocation_mode?: string | null
}

function normalizeTargetNodeId(value?: string | null): string | null {
  const cleaned = (value ?? '').trim()
  return cleaned && cleaned.toLowerCase() !== 'auto' ? cleaned : null
}

/**
 * Preflight workspace creation (name conflicts + path preview + node placement).
 * Changing the selected target node re-runs preflight automatically with `target_node_id`.
 */
export function useWorkspacePreflight(
  currentName: () => string,
  enabled: () => boolean,
  targetNodeId?: () => string | null | undefined,
) {
  const result = shallowRef<WorkspacePreflight | null>(null)
  const failure = shallowRef<unknown>(null)
  const pending = shallowRef(false)
  let active: AbortController | null = null

  const currentTarget = () => normalizeTargetNodeId(targetNodeId?.())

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
    const target = currentTarget()
    const payload: { name: string; target_node_id?: string } = { name }
    if (target) payload.target_node_id = target
    pending.value = true
    failure.value = null
    try {
      const { data } = await api.post<WorkspacePreflight>('/workspaces/preflight', payload, { signal: request.signal })
      if (active !== request || !enabled() || name !== currentName() || target !== currentTarget()) return null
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

  watch(() => [currentName(), enabled(), currentTarget()], (_, __, onCleanup) => {
    reset()
    if (!enabled() || !currentName()) return
    const timer = setTimeout(() => { if (!pending.value && !result.value) void check() }, 300)
    onCleanup(() => clearTimeout(timer))
  })
  onScopeDispose(reset)

  return { result, failure, pending, check, reset }
}
