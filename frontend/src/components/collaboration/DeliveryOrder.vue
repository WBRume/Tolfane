<script setup lang="ts">
import { computed } from 'vue'
import { ArrowRightIcon, CheckCircleIcon } from '@/components/icons'
import { deliveryTitle } from '@/composables/collaboration/delivery'
import type { DeliveryPlan } from '@/types/collaboration'

const props = defineProps<{ plan: DeliveryPlan; compact?: boolean }>()
const name = (id: string) => props.plan.names[id] || '关联任务'
const title = computed(() => deliveryTitle(props.plan))
const rows = computed(() => props.plan.repositories.map(repo => {
  const conflicts = repo.trials.filter(t => t.status === 'conflict')
  const paths = [...new Set(conflicts.flatMap(t => t.files || []))]
  const depends = repo.edges.filter(([, to]) => to === props.plan.task)
  const reason = repo.status === 'merged' ? '改动已在目标分支'
    : ['conflict','cycle','failed'].includes(repo.status) ? '需要核对'
    : repo.limited ? '组合较多或试合超时，按依赖和改动量排序'
    : conflicts.length ? `直接合入有 ${conflicts.length} 种顺序冲突`
      : repo.trials.length > 1 ? `${repo.trials.length} 种顺序均已试合` : '已按最新提交试合'
  return { ...repo, depends, paths, reason }
}))
const verdict: Record<string, string> = { clean: '无文本冲突', conflict: '代码冲突', different: '结果不一致', failed: '验证失败' }
</script>

<template>
  <div class="delivery-order" :class="{ compact }" data-testid="delivery-order">
    <strong v-if="!compact">{{ title }}</strong>
    <div v-for="repo in rows" :key="repo.repository" class="delivery-repo">
      <div class="steps">
        <template v-for="(id, index) in repo.order" :key="id">
          <ArrowRightIcon v-if="index" :size="13" aria-hidden="true" />
          <span class="step" :class="{ current: id === plan.task, merged: repo.merged.includes(id) }">
            <CheckCircleIcon v-if="repo.merged.includes(id)" :size="13" aria-label="已合入" />
            {{ name(id) }}
          </span>
        </template>
      </div>
      <div class="facts">
        <span>{{ repo.branch }} · <code>{{ repo.target.slice(0, 8) }}</code></span>
        <span>{{ repo.reason }}</span>
        <span v-if="repo.tests === 'passed'">独立测试通过</span>
        <span v-else-if="repo.tests === 'unknown' && repo.status !== 'merged'">业务待核对</span>
      </div>
      <template v-if="!compact">
        <div v-if="repo.paths.length" class="path">冲突文件 · {{ repo.paths.join('、') }}</div>
        <div v-else-if="repo.status === 'conflict' && repo.files.length" class="path">请核对 · {{ repo.files.join('、') }}</div>
        <div v-for="edge in repo.depends" :key="edge.join('/')" class="dependency">
          依赖「{{ name(edge[0]) }}」的 {{ edge[2] }} · {{ repo.merged.includes(edge[0]) ? '已合入' : '需先合入' }}
        </div>
        <details v-if="repo.trials.length">
          <summary>查看 {{ repo.trials.length }} 种合入顺序</summary>
          <div v-for="trial in repo.trials" :key="trial.order.join('/')" class="trial">
            <span>{{ trial.order.map(name).join(' → ') }}</span>
            <span :class="{ warning: trial.status !== 'clean' }">{{ verdict[trial.status] }}</span>
          </div>
        </details>
      </template>
    </div>
  </div>
</template>

<style scoped>
.delivery-order { margin: 14px 18px; padding: 14px 16px; border: 1px solid var(--border-color, #dce2eb); border-radius: 12px; font-size: 13px; line-height: 1.6; overflow: auto; max-height: 46%; flex: 0 1 auto; }
.compact { margin: 0 16px; padding: 3px 0 11px; border: 0; border-top: 1px solid #edf1f6; border-radius: 0; max-height: 155px; }
.delivery-repo + .delivery-repo { margin-top: 12px; }
.steps, .facts, .trial, .step { display: flex; gap: 7px; align-items: center; flex-wrap: wrap; }
.steps, .facts { margin-top: 7px; }
.step { padding: 2px 7px; border-radius: 6px; background: color-mix(in srgb, currentColor 5%, transparent); overflow-wrap: anywhere; }
.current { color: var(--primary-color, #336ac4); background: color-mix(in srgb, currentColor 10%, transparent); font-weight: 600; }
.merged { color: #16805c; }
.facts, .path, .dependency { font-size: 12px; color: var(--text-secondary, #64748b); overflow-wrap: anywhere; }
.facts { gap: 5px 15px; }
.trial { justify-content: space-between; padding: 5px 0; border-top: 1px solid color-mix(in srgb, currentColor 9%, transparent); }
.warning { color: #bd651b; }
summary { cursor: pointer; margin: 8px 0; color: var(--primary-color, #336ac4); }
</style>
