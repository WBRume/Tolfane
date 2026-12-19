import { computed, proxyRefs, type ShallowUnwrapRef } from 'vue'
import { useI18n } from 'vue-i18n'
import type { LocalCollaboration } from './useLocalCollaboration'

export type CollaborationContext = ShallowUnwrapRef<LocalCollaboration>
export type CollaborationAction = 'none' | 'recover'

/** One presentation contract for the entry, drawer and composer; never changes execution permissions. */
export function collaborationPresentation(c: CollaborationContext) {
  const running = c.participating && ['RUNNING', 'WAITING_HITL'].includes(c.phase)
  const conflicts = c.conflicts.length || (c.participating ? c.state?.conflicts?.length : 0) || 0
  const localCount = c.local?.local_changes?.filter(file => !c.conflicts.some(conflict =>
    conflict.task_repository_id === file.task_repository_id && conflict.path === file.path)).length || 0
  const localAvailable = Boolean(c.available && (c.receivedOnce || c.participating && c.driver && c.enabled && c.state?.driver_connected !== false)
    && !c.preparationRequired && c.local?.baseline && !c.local?.errors?.length && c.local?.state !== 'RECOVERY_REQUIRED')
  const otherDriverActive = Boolean(c.enabled && c.state?.driver_connected === true && !c.driver)
  let key = 'ready', action: CollaborationAction = 'none', tone = 'neutral', count = localCount
  if (c.loading) key = 'loading'
  else if (c.leaving) key = 'leaving'
  else if (!c.participating && !c.remoteSender) {
    key = c.busy ? 'transferring' : c.error ? 'error' : c.receivedOnce ? conflicts ? 'receivedConflict' : 'received' : otherDriverActive ? 'device' : 'browse'
    if (c.error || conflicts) tone = 'warning'
  }
  else if (!c.enabled) { key = c.busy ? 'connecting' : 'connect' }
  else if (c.state?.driver_connected === false) { key = 'offline'; tone = 'warning' }
  else if (!c.driver) { key = 'device' }
  else if (c.busy) key = c.preparationRequired ? 'connecting' : c.phase === 'PREPARING' ? 'preparing' : 'transferring'
  else if (c.preparationRequired || !c.local?.baseline) { key = 'unprepared'; tone = 'warning' }
  else if (c.error || c.local?.errors?.length || c.local?.state === 'RECOVERY_REQUIRED' || c.phase === 'RECOVERY_REQUIRED') { key = 'error'; action = 'recover'; tone = 'warning' }
  else if (c.phase === 'CONFLICT_PENDING') { key = 'conflict'; count = conflicts; tone = 'warning' }
  else if (c.phase === 'PREPARING') key = 'preparing'
  else if (running) { key = c.phase === 'WAITING_HITL' ? 'waiting' : 'running'; count = conflicts }
  else if (c.phase === 'DELIVERY_PENDING' && c.state?.joint?.allow === false) {
    key = c.state.joint.status === 'pending' ? 'checking' : 'held'
    tone = key === 'held' ? 'warning' : 'neutral'
  }
  else if (['SETTLING', 'STOPPING', 'DELIVERY_PENDING'].includes(c.phase)) key = 'transferring'
  else if (localCount) key = 'local'
  else if (c.blocked) { key = 'unavailable'; action = 'recover'; tone = 'warning' }
  const setup = Boolean(c.participating && c.driver && (c.preparationRequired || !c.local?.baseline))
  const canRestore = localAvailable && !c.busy && !c.error && (c.receivedOnce && !c.participating || c.phase === 'CONFLICT_PENDING')
  const inputKey = !c.enabled || (!c.participating && !c.remoteSender) ? '' : c.blocked ? key : localCount && localAvailable ? 'local' : ''
  const joint = c.state?.joint
  const jointReviewStatus = joint?.expert?.status || joint?.status || ''
  const jointNeedsAttention = Boolean(
    joint && ['expert_pending', 'expert_blocked'].includes(jointReviewStatus),
  )
  return {
    key,
    action,
    tone: jointNeedsAttention ? 'warning' : tone,
    count,
    conflicts,
    localCount,
    localAvailable,
    otherDriverActive,
    setup,
    running,
    canRestore,
    inputKey,
    jointReviewStatus,
    jointNeedsAttention,
  }
}

export function useCollaborationPresentation(controller: () => LocalCollaboration | undefined) {
  const { t } = useI18n()
  return computed(() => {
    const instance = controller()
    if (!instance) return null
    const c = proxyRefs(instance), model = collaborationPresentation(c), params = { count: model.count }
    const jointShortMap: Record<string, string> = {
      expert_pending: '待验收',
      expert_aligning: '对齐中',
      expert_blocked: '待核查',
    }
    const short = jointShortMap[model.jointReviewStatus] || t(`collaboration.ui.states.${model.key}.short`, params)
    return {
      ...model,
      short,
      title: t(`collaboration.ui.states.${model.key}.title`, params),
      description: t(`collaboration.ui.states.${model.key}.description`, params),
      inputText: model.inputKey ? t(`collaboration.ui.states.${model.inputKey}.input`, params) : '',
      actionLabel: model.action === 'none' ? '' : t(`collaboration.ui.actions.${model.action}`),
    }
  })
}

export function openCollaborationView(controller: LocalCollaboration, device = false) {
  const c = proxyRefs(controller)
  const model = collaborationPresentation(c)
  const preferReview = !device && !model.conflicts && model.jointNeedsAttention
  controller.view.value.page = device ? 'settings' : preferReview ? 'review' : 'files'
  if (preferReview) {
    controller.view.value.reviewScope = 'task'
    if (c.state?.joint?.expert?.version) {
      controller.view.value.reviewVersion = c.state.joint.expert.version
    }
  }
  controller.view.value.tab = model.conflicts ? 'conflicts' : model.localCount && model.localAvailable ? 'local' : 'all'
  controller.view.value.pair = 'auto'
}
