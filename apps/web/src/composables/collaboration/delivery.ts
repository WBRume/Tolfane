import type { DeliveryPlan, JointAssessment, LocalCollaborationStatus } from '@/types/collaboration'

export function hasJointReceipt(joint: JointAssessment, phase: string, local?: LocalCollaborationStatus | null) {
  if (local?.state === 'RECOVERY_REQUIRED' || local?.conflicts?.length || phase !== 'READY' || !joint.allow || !local) return false
  const onBase = local.baseline?.snapshot_id === joint.snapshot_id
  if (!joint.delivery) return onBase
  return joint.delivery.repositories.length > 0 && joint.delivery.repositories.every(repo => {
    const folder = local.deliveries?.[repo.repository]
    if (!folder) return onBase && repo.base === repo.target
    return folder.snapshot === joint.snapshot_id && folder.target === repo.target && folder.tree === repo.tree
  })
}

export type DeliveryTone = 'is-amber' | 'is-blue' | 'is-emerald' | 'is-rose'

const labels: Record<string, string> = {
  checking: '正在试合最新代码',
  merged: '目标分支已包含本任务改动',
  conflict: '远端改动与本任务重叠，需核对差异',
  failed: '试合结果与联合代码不一致，暂缓合入',
  budget: '试合超时，请按建议顺序核查',
  cycle: '任务相互依赖，请先确认公共逻辑归属',
  unavailable: '暂无法核对目标分支',
}

export function deliveryHasRebased(plan: DeliveryPlan): boolean {
  return plan.repositories.some(r => Boolean(r.target && r.base && r.target !== r.base))
}

export function deliveryPrimaryRank(plan: DeliveryPlan): { position: number; total: number } | null {
  const first = plan.repositories[0]
  if (!first || first.order.length < 2) return null
  const idx = first.order.indexOf(plan.task)
  if (idx < 0) return null
  return { position: idx + 1, total: first.order.length }
}

export function deliveryRankText(plan: DeliveryPlan): string {
  const rank = deliveryPrimaryRank(plan)
  return rank ? `建议第 ${rank.position} / ${rank.total} 顺位` : ''
}

export function deliveryShortRank(plan: DeliveryPlan): string {
  const rank = deliveryPrimaryRank(plan)
  return rank ? `建议顺位 ${rank.position}/${rank.total}` : '建议后置'
}

export function deliveryTitle(plan: DeliveryPlan): string {
  const changed = plan.repositories.find(repo => repo.callers)?.callers
  if (plan.status === 'conflict' && changed) {
    const names = [...new Set(Object.values(changed).flat())]
    return `目标分支已修改 ${names.slice(0, 2).join('、')} 的调用方式，请核对`
  }
  const waiting = plan.repositories.find(r => r.waiting.length)?.waiting
  if (plan.status === 'waiting' && waiting?.length) {
    const names = [...new Set(waiting)].map(t => plan.names[t] || '前置任务')
    return '建议待「' + names.slice(0, 2).join('、') + '」' + (names.length > 2 ? '等任务' : '') + '先合入'
  }
  if (plan.status === 'ready') {
    if (deliveryHasRebased(plan)) return '已按最新分支重新生成独立改动'
    if (plan.repositories.some(repo => repo.limited)) return '未核对全部顺序，请按建议顺序合入'
    return '独立改动可接收'
  }
  return labels[plan.status] || '正在核对协同条件'
}

export function deliveryStatusMeta(plan: DeliveryPlan): { tone: DeliveryTone; badge: string } {
  switch (plan.status) {
    case 'checking':
      return { tone: 'is-blue', badge: '试合推演中' }
    case 'waiting':
      return { tone: 'is-amber', badge: '建议后置合入' }
    case 'ready':
      if (deliveryHasRebased(plan)) return { tone: 'is-blue', badge: '待更新目录' }
      if (plan.repositories.some(repo => repo.limited)) return { tone: 'is-amber', badge: '待核对顺序' }
      return { tone: 'is-emerald', badge: '合并检查通过' }
    case 'merged':
      return { tone: 'is-emerald', badge: '目标分支已含' }
    case 'budget':
      return { tone: 'is-amber', badge: '按建议顺序核查' }
    case 'conflict':
      return { tone: 'is-rose', badge: '远端存在重叠' }
    case 'cycle':
      return { tone: 'is-rose', badge: '存在相互依赖' }
    case 'failed':
      return { tone: 'is-rose', badge: '试合结果不一致' }
    case 'unavailable':
      return { tone: 'is-amber', badge: '暂无法核对远端' }
    default:
      return { tone: 'is-blue', badge: '核对协同条件' }
  }
}
