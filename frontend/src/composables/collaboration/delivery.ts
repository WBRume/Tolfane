import type { DeliveryPlan } from '@/types/collaboration'

export type DeliveryTone = 'is-amber' | 'is-blue' | 'is-emerald' | 'is-rose'

const labels: Record<string, string> = {
  checking: '正在试合最新代码',
  merged: '目标分支已包含本任务改动',
  conflict: '远端改动与本任务重叠，需核对差异',
  failed: '独立验证失败，暂缓合入',
  budget: '试合超时，先按建议顺序核查',
  cycle: '任务相互依赖，请先确认由谁交付公共逻辑',
  unavailable: '无法核对目标分支，暂缓合入',
}

export function deliveryHasRebased(plan: DeliveryPlan): boolean {
  return plan.repositories.some(r => Boolean(r.target && r.base && r.target !== r.base))
}

export function deliveryTitle(plan: DeliveryPlan): string {
  const waiting = plan.repositories.find(r => r.waiting.length)?.waiting
  if (plan.status === 'waiting' && waiting?.length) {
    const names = [...new Set(waiting)].map(t => plan.names[t] || '前置任务')
    return '等待「' + names.slice(0, 2).join('、') + '」' + (names.length > 2 ? '等任务' : '') + '合入'
  }
  if (plan.status === 'ready') {
    return deliveryHasRebased(plan) ? '已按最新分支重新生成独立改动' : '本任务可先提交 PR'
  }
  return labels[plan.status] || '正在核对交付条件'
}

export function deliveryStatusMeta(plan: DeliveryPlan): { tone: DeliveryTone; badge: string } {
  switch (plan.status) {
    case 'checking':
      return { tone: 'is-blue', badge: '试合推演中' }
    case 'waiting':
      return { tone: 'is-amber', badge: '等待前置合入' }
    case 'ready':
      return { tone: 'is-emerald', badge: deliveryHasRebased(plan) ? '已按新基线重生' : '可优先提交 PR' }
    case 'merged':
      return { tone: 'is-emerald', badge: '已合入目标分支' }
    case 'budget':
      return { tone: 'is-amber', badge: '按建议顺序核查' }
    case 'conflict':
      return { tone: 'is-rose', badge: '远端存在重叠' }
    case 'cycle':
      return { tone: 'is-rose', badge: '存在相互依赖' }
    case 'failed':
      return { tone: 'is-rose', badge: '独立验证未通过' }
    case 'unavailable':
      return { tone: 'is-amber', badge: '暂无法核对远端' }
    default:
      return { tone: 'is-blue', badge: '核对交付条件' }
  }
}
