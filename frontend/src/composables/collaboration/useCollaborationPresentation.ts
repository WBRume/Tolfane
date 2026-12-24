import { computed, proxyRefs, type ShallowUnwrapRef } from 'vue'
import { useI18n } from 'vue-i18n'
import type { JointAssessment } from '@/types/collaboration'
import { deliveryShortRank } from './delivery'
import type { LocalCollaboration } from './useLocalCollaboration'

export type CollaborationContext = ShallowUnwrapRef<LocalCollaboration>
export type CollaborationAction = 'none' | 'recover'

const JOINT_FAILURE_STATUSES = new Set([
  'weakened',
  'overlap',
  'syntax',
  'regression',
  'order_conflict',
  'semantic_conflict',
  'independent_failed',
  'unfinished',
  'scope_mismatch',
])

/** A change of revision alone should not interrupt the reader. */
export function jointAttention(j: JointAssessment) {
  const expert = j.expert?.status || j.status
  if (expert === 'expert_pending' || expert === 'expert_blocked') return expert
  if (JOINT_FAILURE_STATUSES.has(j.status)) return j.status
  const delivery = j.delivery?.status
  if (delivery === 'conflict' || delivery === 'cycle' || delivery === 'failed') return delivery
  return ''
}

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
  else if (c.error || c.local?.errors?.length || c.local?.state === 'RECOVERY_REQUIRED' || c.phase === 'RECOVERY_REQUIRED') { key = 'error'; action = 'recover'; tone = 'warning' }
  else if (c.preparationRequired || !c.local?.baseline) { key = 'unprepared'; tone = 'warning' }
  else if (c.phase === 'CONFLICT_PENDING') { key = 'conflict'; count = conflicts; tone = 'warning' }
  else if (c.phase === 'PREPARING') key = 'preparing'
  else if (running) { key = c.phase === 'WAITING_HITL' ? 'waiting' : 'running'; count = conflicts }
  else if (c.phase === 'DELIVERY_PENDING' && c.state?.joint?.allow === false) {
    key = c.state.joint.status === 'pending' ? 'checking' : 'held'
    tone = key === 'held' ? 'warning' : 'neutral'
  }
  else if (['SETTLING', 'STOPPING', 'DELIVERY_PENDING'].includes(c.phase)) key = 'transferring'
  else if (localCount) key = 'local'
  else if (c.blocked) { key = 'unavailable'; tone = 'warning' }
  const setup = Boolean(c.participating && c.driver && (c.preparationRequired || !c.local?.baseline))
  const canRestore = localAvailable && !c.busy && !c.error && (c.receivedOnce && !c.participating || c.phase === 'CONFLICT_PENDING')
  const inputKey = !c.enabled || (!c.participating && !c.remoteSender) ? '' : c.blocked ? key : localCount && localAvailable ? 'local' : ''

  const joint = c.state?.joint
  const jointReviewStatus = joint?.expert?.status || joint?.status || ''
  const jointHasVisible = Boolean(
    joint && (joint.expert || joint.delivery || (joint.status !== 'verified' && joint.status !== 'pending')),
  )
  const jointNeedsAttention = Boolean(
    joint && (
      ['expert_pending', 'expert_blocked'].includes(jointReviewStatus)
      || JOINT_FAILURE_STATUSES.has(joint.status)
      || Boolean(joint.delivery)
      || (joint.status === 'review' && !joint.accepted)
    ),
  )

  let jointTone = ''
  if (jointHasVisible && joint) {
    if (['expert_pending', 'expert_blocked'].includes(jointReviewStatus) || JOINT_FAILURE_STATUSES.has(joint.status)) {
      jointTone = 'warning'
    } else if (jointReviewStatus === 'expert_aligning') {
      jointTone = 'info'
    } else if (joint.status === 'review' && joint.accepted && c.phase === 'READY') {
      jointTone = 'success'
    } else if (joint.delivery) {
      if (['waiting', 'budget', 'unavailable'].includes(joint.delivery.status)) jointTone = 'warning'
      else if (['conflict', 'cycle', 'failed'].includes(joint.delivery.status)) jointTone = 'warning'
      else if (joint.delivery.status === 'ready') jointTone = 'info'
      else if (joint.delivery.status === 'merged') jointTone = 'success'
    } else if (joint.status === 'review') {
      jointTone = 'warning'
    }
  }

  return {
    key,
    action,
    tone: jointTone || tone,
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
    jointHasVisible,
    jointNeedsAttention,
  }
}

export function useCollaborationPresentation(controller: () => LocalCollaboration | undefined) {
  const { t } = useI18n()
  return computed(() => {
    const instance = controller()
    if (!instance) return null
    const c = proxyRefs(instance), model = collaborationPresentation(c), params = { count: model.count }
    const joint = c.state?.joint
    let jointShort = ''
    if (joint && model.jointHasVisible) {
      if (model.jointReviewStatus === 'expert_pending') jointShort = '待验收'
      else if (model.jointReviewStatus === 'expert_aligning') jointShort = '对齐中'
      else if (model.jointReviewStatus === 'expert_blocked') jointShort = '待核查'
      else if (joint.status === 'review' && joint.accepted && c.phase === 'READY') jointShort = '已接收本机'
      else if (joint.delivery && joint.delivery.status === 'waiting') jointShort = deliveryShortRank(joint.delivery)
      else if (joint.delivery && joint.delivery.status === 'ready') jointShort = joint.status === 'review' ? '可接收审阅' : '建议优先'
      else if (joint.delivery && joint.delivery.status === 'merged') jointShort = '目标分支已含'
      else if (joint.delivery && ['conflict', 'cycle', 'failed'].includes(joint.delivery.status)) jointShort = '待核查'
      else if (JOINT_FAILURE_STATUSES.has(joint.status)) jointShort = '未通过验证'
      else if (joint.status === 'review') jointShort = '待确认'
    }
    const short = jointShort || t(`collaboration.ui.states.${model.key}.short`, params)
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
