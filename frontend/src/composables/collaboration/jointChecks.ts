import type { JointAssessment } from '@/types/collaboration'

export function jointCheckSummary(checks: JointAssessment['checks']) {
  const counts = { observed: 0, passed: 0, syntax: 0, changed: 0, equal: 0, failed: 0, unknown: 0 }
  for (const check of checks) {
    if (check.status === 'failed') counts.failed++
    else if (check.status === 'different') counts.changed++
    else if (check.status === 'equal') counts.equal++
    else if (check.status === 'syntax_checked') counts.syntax++
    else if (check.status === 'passed') counts.passed++
    else if (check.status === 'observed') counts.observed += check.count
    else counts.unknown++
  }
  return [
    counts.failed && `${counts.failed} 项未通过`,
    counts.observed && `已采样 ${counts.observed} 次`,
    counts.changed && `${counts.changed} 项行为有变化`,
    counts.equal && `${counts.equal} 项行为对比一致`,
    counts.passed && `${counts.passed} 项测试通过`,
    counts.syntax && `${counts.syntax} 项仅检查了语法`,
    counts.unknown && `${counts.unknown} 项缺少判据`,
  ].filter(Boolean).join('，') || '暂无验证结果'
}
