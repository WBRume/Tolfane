import type { Reservation } from '../composables/useCheckoutReservation'
import { effectScope, watch } from 'vue'
import type { ProvisionJobView } from '@/stores/provisioning'
import type { CollaborationRepository } from '@/types/collaboration'
import { loadLocalRepoMapping, readRepoPreferences } from '@/composables/localRepoPreferences'
import { getDesktopApi } from '@/utils/runtime'
import api from '@/utils/api'

type Job = Pick<ProvisionJobView, 'taskId' | 'workspaceId' | 'status' | 'stage' | 'progress' | 'cancelRequested'>
type Row = Omit<CollaborationRepository, 'files'> & { local_path?: string; configured_git_url?: string }
type Binding = Omit<Row, 'task_repository_id'> & { id: string; task_id: string }
type Ticket = { ticket: string }
export type CheckoutIntent = {
  active: () => boolean
  claim: (rows: Row[], check: () => void) => Promise<Row[]>
  dispose: () => void
}

// Only the creating window can act on the opt-in. Never replay on a new login.
const intents = new Map<string, CheckoutIntent>()
const key = (ws: string, task: string) => JSON.stringify([ws, task])

export function rememberCollaborationIntent(workspaceId: string, taskId: string,
  job: () => Job | undefined, owner: () => string, reservation?: Reservation) {
  const desktop = getDesktopApi(), bridge = desktop?.collaboration
  const userId = owner(), id = key(workspaceId, taskId)
  if (!bridge || !userId) { reservation?.dispose(); return }
  intents.get(id)?.dispose()
  const scope = effectScope(true)
  let disposed = false, claimed = false
  let pending: Promise<Ticket | undefined> | undefined
  const active = () => !disposed && owner() === userId
  async function stage(repositories: Row[]) {
    if (!active() || !repositories.length || repositories.some(r => !r.local_path || !r.base_commit_sha)) return
    const start = performance.now()
    try {
      const ticket = await reservation?.take(repositories)
      if (!active()) return
      return await bridge!.execute({ kind: 'precheckout', payload: { task_id: taskId, repositories, reservation: ticket } }) as Ticket
    } finally {
      reservation?.dispose()
      performance.measure('collaboration.precheckout', { start })
    }
  }
  async function warm() {
    const { data } = await api.get(`/workspaces/${workspaceId}/tasks/${taskId}/repositories`, { params: { include_checkout: false } })
    if (!active() || data.execution_location !== 'SERVER' || data.task_id !== taskId) return
    const bindings = data.items as Binding[]
    if (bindings.some(r => r.task_id !== taskId || !r.base_commit_sha)) return
    const prefs = readRepoPreferences(workspaceId, userId)
    const rows = await Promise.all(bindings.map(async r => ({
      task_repository_id: r.id, repository_id: r.repository_id, repo_url: r.repo_url, repo_slug: r.repo_slug,
      rel_path: r.rel_path, branch_name: r.branch_name, base_commit_sha: r.base_commit_sha,
      ...await loadLocalRepoMapping(desktop?.config, workspaceId, r, prefs),
    })))
    return stage(rows.sort((a, b) => a.task_repository_id.localeCompare(b.task_repository_id)))
  }
  const dispose = () => {
    if (disposed) return
    disposed = true
    reservation?.dispose()
    scope.stop()
    clearTimeout(timer)
    window.removeEventListener('pagehide', dispose)
    if (intents.get(id) === intent) intents.delete(id)
    if (!claimed) void pending?.then(ticket => ticket && bridge.execute({
      kind: 'discard_precheckout', payload: { task_id: taskId, ticket: ticket.ticket },
    })).catch(() => {})
  }
  const intent: CheckoutIntent = {
    active, dispose,
    async claim(rows, check) {
      pending ??= stage(rows)
      let proof = await pending
      check()
      if (active() && !proof) proof = await (pending = stage(rows))
      check()
      if (!proof || !active() || claimed) throw new Error('COLLABORATION_CHECKOUT_CHANGED')
      const result = await bridge.execute({ kind: 'claim_precheckout', payload: {
        task_id: taskId, repositories: rows, ticket: proof.ticket,
      } })
      claimed = true
      check()
      if (!active()) throw new Error('COLLABORATION_CHECKOUT_CHANGED')
      return result.repositories
    },
  }
  intents.set(id, intent)
  const timer = window.setTimeout(dispose, 10 * 60_000)
  window.addEventListener('pagehide', dispose)
  scope.run(() => watch([job, owner], ([view, user]) => {
    if (user !== userId) { dispose(); return }
    if (!view) return
    if (view.cancelRequested || !['PENDING', 'RUNNING', 'SUCCESS'].includes(view.status)
      || (view.workspaceId && view.workspaceId !== workspaceId) || (view.taskId && view.taskId !== taskId)) {
      dispose(); return
    }
    // The provisioning worker has committed the immutable per-repo SHAs.
    if (view.status === 'RUNNING' && ((view.stage === 'PREPARING_WORKTREE' && view.progress >= 55)
      || view.stage === 'INITIALIZING_SNAPSHOT')) pending ??= warm().catch(() => undefined)
  }, { immediate: true }))
}

export function consumeCollaborationIntent(workspaceId: string, taskId: string) {
  const id = key(workspaceId, taskId), intent = intents.get(id)
  intents.delete(id)
  return intent
}
