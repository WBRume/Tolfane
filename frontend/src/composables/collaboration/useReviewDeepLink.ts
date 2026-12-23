import { watch } from 'vue'
import type { ChatViewVm } from '@/composables/chat/useChatViewModel'
import { listExpertReviews } from '@/services/collaborationApi'

type ReviewHost = Pick<ChatViewVm, 'route' | 'router' | 'currentWorkspace' | 'currentTask' | 'tasks' | 'collaboration' | 'isTaskProvisioning'>

export function useReviewDeepLink(
  vm: ReviewHost,
  open: (page: 'review' | 'workspace-reviews' | 'files', version: string) => void,
) {
  // Resolve workspace links before touching the current task's drawer.
  watch(
    () => [
      vm.route.fullPath,
      !vm.route.params.taskId && !vm.route.query?.review && vm.route.query?.reviewTab
        ? vm.tasks.find(task => task.execution_location === 'SERVER' && task.task_type !== 'DIAGNOSIS')?.id
        : undefined,
    ] as const,
    async ([path, fallback], _, onCleanup) => {
      const { params, query, hash } = vm.route
      if (params.taskId || !params.wsId || (!query?.review && !query?.reviewTab)) return
      let cancelled = false
      onCleanup(() => { cancelled = true })
      const wsId = String(params.wsId)
      let taskId = fallback
      if (query.review) {
        const entries = await listExpertReviews(wsId).catch(() => [])
        taskId = entries.find(row => row.version === query.review)?.anchor
      }
      if (!taskId || cancelled || vm.route.fullPath !== path) return
      await vm.router.replace({ name: 'taskChat', params: { wsId, taskId }, query, hash })
    },
    { immediate: true },
  )

  // Route changes precede task hydration and the collaboration controller handoff.
  watch(
    () => [
      vm.route.fullPath, vm.currentWorkspace?.id, vm.currentTask?.id,
      vm.currentTask?.workspace_id, vm.collaboration?.supported.value, vm.isTaskProvisioning,
    ] as const,
    () => {
      const { params, query, hash, path } = vm.route
      if (!params.taskId || (!query?.review && !query?.reviewTab)) return
      if (vm.currentWorkspace?.id !== params.wsId || vm.currentTask?.id !== params.taskId
        || (vm.currentTask.workspace_id && vm.currentTask.workspace_id !== params.wsId)
        || vm.isTaskProvisioning || !vm.collaboration?.supported.value) return
      const { review, reviewTab, ...rest } = query
      const page = reviewTab === 'files' ? 'files' : reviewTab === 'workspace-reviews' ? 'workspace-reviews' : 'review'
      open(page, String(review || ''))
      void vm.router.replace({ path, query: rest, hash })
    },
    { immediate: true, flush: 'post' },
  )
}
