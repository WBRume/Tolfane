import type { DeliveryPlan } from '@/types/collaboration'

const labels: Record<string, string> = {
  checking: '正在试合最新代码',
  merged: '目标分支已包含本任务改动',
  conflict: '远端改动与本任务重叠，需核对差异',
  failed: '独立验证失败，暂缓合入',
  budget: '试合超时，先按建议顺序核查',
  cycle: '任务相互依赖，请先确认由谁交付公共逻辑',
  unavailable: '无法核对目标分支，暂缓合入',
}

export function deliveryTitle(plan: DeliveryPlan) {
  const waiting = plan.repositories.find(r => r.waiting.length)?.waiting
  if (plan.status === 'waiting' && waiting?.length) {
    const names = [...new Set(waiting)].map(t => plan.names[t] || '前置任务')
    return '等待「' + names.slice(0, 2).join('、') + '」' + (names.length > 2 ? '等任务' : '') + '合入'
  }
  if (plan.status === 'ready') {
    return plan.repositories.some(r => r.target !== r.base) ? '已按最新分支重新生成独立改动' : '本任务可先提交 PR'
  }
  return labels[plan.status] || '正在核对交付条件'
}
