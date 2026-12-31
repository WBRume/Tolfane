import type { CollaborationManifest, DeliveryPlan, JointAssessment, LocalCollaborationStatus } from '@/types/collaboration'

const REVIEW_VERSION = /^[a-f0-9]{64}$/
const GIT_OID = /^[0-9a-f]{40}(?:[0-9a-f]{24})?$/

export type KnownStageReview = {
  version: string
  snapshot_id: string
  repositories: Array<{ repository: string; branch: string; base: string; target: string; tree: string }>
}

export function knownStageReview(
  joint: JointAssessment | null | undefined,
  baseline: CollaborationManifest | null | undefined,
  taskId: string,
): KnownStageReview | null {
  if (!baseline || baseline.task_id !== taskId || !baseline.snapshot_id) return null
  if (!joint || joint.status !== 'verified' || joint.allow !== true || joint.accepted) return null
  if (typeof joint.version !== 'string' || !REVIEW_VERSION.test(joint.version) || joint.snapshot_id !== baseline.snapshot_id) return null
  const plan = joint.delivery
  if (!plan || plan.status !== 'ready' || plan.task !== taskId || !Array.isArray(plan.repositories) ||
    !plan.repositories.length || plan.repositories.length !== baseline.repositories.length) return null
  const baseRepos = new Map(baseline.repositories.map(repo => [repo.task_repository_id, repo]))
  const seen = new Set<string>()
  const repositories: KnownStageReview['repositories'] = []
  for (const row of plan.repositories) {
    if (!row || typeof row.repository !== 'string' || seen.has(row.repository)) return null
    const base = baseRepos.get(row.repository)
    if (!base || row.branch !== base.branch_name || row.status !== 'ready' || row.limited) return null
    if (typeof row.base !== 'string' || typeof row.target !== 'string' || typeof row.tree !== 'string') return null
    if (row.base !== base.base_commit_sha || row.target !== base.base_commit_sha || !GIT_OID.test(row.target) || !GIT_OID.test(row.tree)) return null
    seen.add(row.repository)
    repositories.push({ repository: row.repository, branch: row.branch, base: row.base, target: row.target, tree: row.tree })
  }
  if (seen.size !== baseRepos.size) return null
  return { version: joint.version, snapshot_id: joint.snapshot_id, repositories }
}

export function sameStageReview(left: KnownStageReview | null, right: KnownStageReview | null) {
  if (!left || !right || left.version !== right.version || left.snapshot_id !== right.snapshot_id ||
    left.repositories.length !== right.repositories.length) return false
  const rows = new Map(right.repositories.map(row => [row.repository, row]))
  return left.repositories.every(row => {
    const other = rows.get(row.repository)
    return Boolean(other && other.branch === row.branch && other.base === row.base && other.target === row.target && other.tree === row.tree)
  })
}

export function stageGrantMatchesReview(grant: { version?: unknown; projections?: unknown[] }, review: KnownStageReview) {
  if (!grant || grant.version !== review.version || !Array.isArray(grant.projections) ||
    grant.projections.length !== review.repositories.length) return false
  const rows = new Map(review.repositories.map(row => [row.repository, row]))
  const seen = new Set<string>()
  for (const projection of grant.projections) {
    if (!Array.isArray(projection) || projection.length !== 4 ||
      !projection.every(value => typeof value === 'string' && value.length > 0)) return false
    const [repository, target, tree] = projection
    const expected = rows.get(repository)
    if (!expected || seen.has(repository) || expected.target !== target || expected.tree !== tree) return false
    seen.add(repository)
  }
  return seen.size === rows.size
}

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
