<script setup lang="ts">
import { computed } from 'vue'
import BaseSelect from '@/components/BaseSelect.vue'
import type { AcceptanceDraft, ExpertReview, SemanticContract } from '@/types/collaboration'

const props = defineProps<{
  contract: SemanticContract
  item: ExpertReview
  choice: string
  sending?: boolean
}>()
const emit = defineEmits<{ choose: [task: string]; 'open-task': [task: string] }>()
const bounds = defineModel<AcceptanceDraft>('bounds', { required: true })
const probe = computed(() => props.contract.probe)
const independent = computed(() => props.contract.origin === 'reference')
const measured = computed(() => props.item.observations?.find(o => o.version === props.item.version))
function unitOf(name?: string) {
  return /(?:Ms|_ms)$/.test(name || '') ? '毫秒' : ''
}
const unit = computed(() => unitOf(probe.value?.name))
const comparisons = [
  { label: '不超过', value: 'lte' },
  { label: '不低于', value: 'gte' },
  { label: '等于', value: 'eq' },
]
const booleans = [{ label: '是', value: 'true' }, { label: '否', value: 'false' }]
const expected = computed(() => comparisons.find(o => o.value === props.contract.comparison)?.label)
const assigned = computed(() => props.item.options.filter(o => props.contract.authors.includes(o.task_id)))
const editable = computed(() => props.item.can_review && !props.item.selected && !props.sending)

function display(value: number | boolean | undefined | null, suffix = unit.value) {
  if (value == null) return '无结果'
  if (typeof value === 'boolean') return value ? '是' : '否'
  return String(value) + (suffix ? ' ' + suffix : '')
}
</script>

<template>
  <section class="semantic" aria-label="跨任务行为对照">
    <p v-if="contract.impact">{{ contract.impact }}</p>
    <div v-if="probe" class="samples">
      <div class="sample joint">
        <span>{{ independent ? '独立版本' : '联合结果' }}{{ item.selected ? ' · 调整前' : '' }} · 输入 {{ JSON.stringify(probe.args).slice(1, -1) || '无参数' }}</span>
        <strong>{{ display(probe.actual) }}</strong>
      </div>
      <div v-if="probe.suggested != null" class="sample">
        <span>根据原实现推测</span><strong>{{ display(probe.suggested) }}</strong>
      </div>
      <div v-if="measured" class="sample passed">
        <span>调整后复测</span><strong>{{ display(measured.actual) }}</strong>
      </div>
      <div v-if="probe.baseline != null" class="sample">
        <span>原始版本</span><strong>{{ display(probe.baseline) }}</strong>
      </div>
      <div v-for="option in assigned.filter(o => probe?.without[o.task_id] != null)" :key="option.task_id" class="sample">
        <span>移除「{{ option.name }}」</span>
        <strong>{{ display(probe.without[option.task_id]) }}</strong>
      </div>
    </div>
    <div v-for="rule in contract.preserve" :key="rule.version" class="sample previous">
      <span>原联合标准 · {{ comparisons.find(o => o.value === rule.comparison)?.label }} {{ display(rule.target, unitOf(rule.probe.name)) }}</span>
      <strong v-if="measured">复测 {{ display(item.observations?.find(o => o.version === rule.version)?.actual, unitOf(rule.probe.name)) }}</strong>
    </div>
    <details v-if="probe?.reference">
      <summary>核对原实现 · {{ probe.reference.path.split('/').pop() }}</summary>
      <p><code>{{ probe.quote }}</code></p>
    </details>
    <details v-if="contract.failed_tests.length">
      <summary>未通过的联合检查 · {{ contract.failed_tests.length }}</summary>
      <p v-for="test in contract.failed_tests" :key="test">{{ test }}</p>
    </details>
    <strong v-if="item.selected && probe">验收标准 · {{ expected }} {{ display(contract.target) }}</strong>
    <template v-if="!item.selected">
      <div v-if="item.can_review && probe" class="condition">
        <strong>{{ independent ? '独立验收' : '联合验收' }}</strong>
        <BaseSelect
          v-if="typeof probe.actual === 'boolean'" size="sm"
          :model-value="bounds.target" :options="booleans" placeholder="预期结果" :disabled="sending"
          @update:model-value="bounds = { comparison: 'eq', target: $event }"
        />
        <template v-else>
          <BaseSelect
            size="sm" :model-value="bounds.comparison" :options="comparisons" :disabled="sending"
            @update:model-value="bounds = { ...bounds, comparison: $event }"
          />
          <input type="number" step="any" :value="bounds.target" :disabled="sending"
            aria-label="验收数值" placeholder="输入数值"
            @input="bounds = { ...bounds, target: ($event.target as HTMLInputElement).value }">
          <span>{{ unit }}</span>
        </template>
      </div>
      <strong>{{ item.can_review ? '选择负责调整的任务' : '等待工作区专家确认' }}</strong>
      <div v-for="option in item.options" :key="option.task_id" class="task">
        <button
          v-if="contract.authors.includes(option.task_id)"
          type="button" :disabled="!editable" :aria-pressed="choice === option.task_id"
          @click="emit('choose', option.task_id)"
        >{{ option.name }}</button>
        <span v-else>{{ option.name }} · 联合复核</span>
        <details>
          <summary>原需求</summary>
          <p>{{ option.requirement }}</p>
          <button type="button" @click="emit('open-task', option.task_id)">前往对话</button>
        </details>
      </div>
    </template>
  </section>
</template>

<style scoped>
.semantic { display: grid; gap: 12px; color: #334155; font-size: 13px; line-height: 1.6; margin-bottom: 14px; }
p { margin: 0; white-space: pre-wrap; overflow-wrap: anywhere; }
.samples { border: 1px solid #e2e8f0; border-radius: 10px; overflow: hidden; }
.sample { display: flex; align-items: center; justify-content: space-between; gap: 12px; padding: 8px 12px; }
.sample + .sample { border-top: 1px solid #f1f5f9; }
.sample strong { font-variant-numeric: tabular-nums; flex-shrink: 0; }
.joint { background: #fff7ed; color: #9a3412; }
.condition, .task { display: flex; flex-wrap: wrap; align-items: center; gap: 8px; }
.condition :deep(.base-select) { flex: 0 0 112px; width: 112px; }
.previous { border-radius: 8px; background: #f8fafc; flex-wrap: wrap; }
.passed { background: #ecfdf5; color: #047857; }
.task { justify-content: space-between; }
.task details[open] { flex: 1 0 100%; }
summary { cursor: pointer; font-size: 12px; color: #64748b; }
details p { padding: 8px 0; }
button, input { padding: 7px 10px; border-radius: 8px; color: inherit; background: white; font: inherit; border: 1px solid #cbd5e1; }
input { width: 110px; }
button { cursor: pointer; text-align: left; }
button:disabled { cursor: default; }
button[aria-pressed="true"] { border-color: #0284c7; background: #f0f9ff; color: #0369a1; }
button:not(:disabled):hover { border-color: #0284c7; }
</style>
