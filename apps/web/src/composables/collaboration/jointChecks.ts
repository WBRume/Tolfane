import type { JointAssessment } from '@/types/collaboration'

export function jointCheckSummary(checks: JointAssessment['checks']) {
  return checks.map(({ label, status }) => {
    if (label === 'replay') return status === 'passed' ? '独立补丁可重放' : '独立补丁无法重放'
    if (label === 'pairwise') return '与其他任务逐项试合通过'
    return status === 'passed' ? '联合试合通过' : '联合试合存在冲突'
  }).join('，')
}
