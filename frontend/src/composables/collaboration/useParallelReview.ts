import { computed, shallowRef, watch } from 'vue'
import { collaborationApi } from '@/services/collaborationApi'
import type { CollaborationReviewDiff, ParallelFile } from '@/types/collaboration'
import { collaborationFileKey } from './compare'

export function useParallelReview(
  context: () => { workspaceId: string; taskId: string },
  diff: () => CollaborationReviewDiff | null,
  selected: () => string,
) {
  const snapshot = computed(() => {
    const cut = diff()
    return cut?.parallel_review && cut.files.length ? cut.cloud_snapshot_id : null
  })
  const grouped = shallowRef(new Map<string, ParallelFile[]>())
  const peers = computed(() => grouped.value.get(selected()) ?? [])
  const opened = shallowRef(false)
  const warning = shallowRef('')
  watch([selected, snapshot], () => { opened.value = false }, { flush: 'sync' })
  watch([() => context().workspaceId, () => context().taskId, diff], ([workspace, task, cut], _, cleanup) => {
    const id = snapshot.value
    grouped.value = new Map()
    warning.value = ''
    opened.value = false
    if (!id || !cut) return
    let revision: string | undefined
    const abort = new AbortController()
    let timer: ReturnType<typeof setTimeout>
    cleanup(() => { abort.abort(); clearTimeout(timer) })
    async function load() {
      try {
        const result = await collaborationApi(workspace, task).parallelFiles(id!, abort.signal, revision)
        if (abort.signal.aborted || 'unchanged' in result) return
        revision = result.revision ?? undefined
        const next = new Map<string, ParallelFile[]>()
        for (const item of result.items) {
          const key = collaborationFileKey(item.task_repository_id, item.path)
          const list = next.get(key) ?? []
          list.push(item)
          next.set(key, list)
        }
        grouped.value = next
        warning.value = result.partial ? '仅显示部分并行改动' : ''
        if (!peers.value.length) opened.value = false
      } catch {
        if (abort.signal.aborted) return
        revision = undefined
        grouped.value = new Map()
        opened.value = false
        warning.value = '并行改动暂不可用'
      } finally {
        if (!abort.signal.aborted) timer = setTimeout(poll, 20000)
      }
    }
    function poll() {
      if (document.hidden) timer = setTimeout(poll, 20000)
      else void load()
    }
    void load()
  }, { immediate: true })
  return { snapshot, grouped, peers, opened, warning }
}
