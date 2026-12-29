import { shallowRef, watch } from 'vue'
import { getDesktopApi } from '@/utils/runtime'
import { loadLocalRepoMapping, readRepoPreferences } from '@/composables/localRepoPreferences'
import api from '@/utils/api'
import type { WorkspaceRepo } from '../types'
import { workspaceRepoBindingId } from '../lib/repoTree'

type Input = { repository_id: string; base_commit_sha: string; branch_name: string }
export type Reservation = {
  take: (rows: Input[]) => Promise<string | undefined>
  dispose: () => void
}

// The advisory SHA can be stale. Only the task's committed SHA may be attached.
export function useCheckoutReservation(context: () => {
  workspace: string; user: string; repo?: WorkspaceRepo; branch?: string; head?: string
}) {
  const enabled = shallowRef(false)
  let slot: Reservation | undefined
  let submit: (() => void) | undefined
  watch(() => enabled.value ? context() : null, (selection, _, cleanup) => {
    const desktop = getDesktopApi()
    if (!selection?.user || !selection.repo || !selection.branch || !desktop?.collaboration) return
    const { workspace, user, repo, branch } = selection
    const repository_id = workspaceRepoBindingId(repo)
    const bridge = desktop.collaboration
    const cancel = new AbortController()
    const known = typeof selection.head === 'string' && /^[0-9a-f]{40}$/.test(selection.head) ? selection.head : ''
    let pin = known
    let pending: Promise<string | undefined> | undefined
    async function prepare() {
      const [refs, mapping] = await Promise.all([
        known ? null : api.get(`/management/repositories/${repository_id}/refs`, { signal: cancel.signal }),
        loadLocalRepoMapping(desktop!.config, workspace, { repository_id, repo_url: repo!.repo_url },
          readRepoPreferences(workspace, user)),
      ])
      pin = known || refs?.data?.branch_heads?.[branch!] || ''
      if (!mapping?.local_path || !pin || cancel.signal.aborted) return
      const result = await bridge.execute({ kind: 'reserve_checkout', payload: {
        task_id: crypto.randomUUID(), repositories: [{ ...mapping, repository_id,
          task_repository_id: repository_id, rel_path: repository_id, repo_url: repo!.repo_url,
          branch_name: branch, base_commit_sha: pin }],
      } })
      return result?.ticket as string | undefined
    }
    const start = () => { pending ??= prepare().catch(() => undefined) }
    const timer = window.setTimeout(start, 250)
    submit = () => {
      clearTimeout(timer)
      // A fast click can beat the debounce. Only use an already resolved
      // advisory commit here. take() still checks the server's actual pin.
      if (known && !cancel.signal.aborted) start()
    }
    const dispose = () => {
      if (cancel.signal.aborted) return
      cancel.abort()
      clearTimeout(timer)
      void pending?.then(ticket => ticket && bridge.execute({
        kind: 'discard_reservation', payload: { ticket },
      })).catch(() => {})
    }
    const item: Reservation = {
      async take(rows) {
        const row = rows[0]
        if (rows.length === 1 && row.repository_id === repository_id &&
          row.branch_name === branch && row.base_commit_sha === pin) return pending
        dispose()
      },
      dispose,
    }
    slot = item
    cleanup(() => {
      if (slot === item) { slot = undefined; submit = undefined; dispose() }
    })
  })
  return {
    submitting: () => submit?.(),
    setEnabled: (on: boolean) => { enabled.value = on },
    transfer: () => { const item = slot; slot = undefined; submit = undefined; return item },
  }
}
