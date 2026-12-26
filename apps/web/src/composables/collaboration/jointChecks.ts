import type { JointAssessment } from '@/types/collaboration'

export function jointCheckSummary(checks: JointAssessment['checks']) {
  return checks.map(({ label, status }) => {
    if (label === 'replay') return status === 'passed' ? '独立补丁可重放' : '独立补丁无法重放'
    return status === 'passed' ? '联合改动可拆回各任务' : '联合改动无法拆分'
  }).join('，')
}
