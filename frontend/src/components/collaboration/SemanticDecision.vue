<script setup lang="ts">
import { computed, shallowRef, watch } from 'vue'
import {
  AlertTriangle,
  CheckIcon,
  ChevronDown,
  ChevronUp,
  Code,
  ExternalLink,
  FileText,
} from '@/components/icons'
import type { AcceptanceDraft, ExpertReview, SemanticContract } from '@/types/collaboration'

const props = defineProps<{
  contract: SemanticContract
  item: ExpertReview
  choice: string
  sending?: boolean
}>()

const emit = defineEmits<{ choose: [task: string]; 'open-task': [task: string] }>()
const bounds = defineModel<AcceptanceDraft>('bounds', { required: true })

const refOpen = shallowRef(false)
const testsOpen = shallowRef(false)
const expandedReqIds = shallowRef<Record<string, boolean>>({})

watch(() => props.item.version, () => {
  refOpen.value = false
  testsOpen.value = false
  expandedReqIds.value = {}
})

const probe = computed(() => props.contract.probe)
const independent = computed(() => props.contract.origin === 'reference')
const measured = computed(() => props.item.observations?.find(o => o.version === props.item.version))
const isBooleanProbe = computed(() => typeof probe.value?.actual === 'boolean')

function unitOf(name?: string) {
  return /(?:Ms|_ms)$/.test(name || '') ? '毫秒' : ''
}

const unit = computed(() => unitOf(probe.value?.name))

const comparisons: Array<{ label: string; value: AcceptanceDraft['comparison'] }> = [
  { label: '不超过', value: 'lte' },
  { label: '不低于', value: 'gte' },
  { label: '等于', value: 'eq' },
]

const booleans = [
  { label: '是', value: 'true' },
  { label: '否', value: 'false' },
]

const expectedLabel = computed(() => comparisons.find(o => o.value === props.contract.comparison)?.label || '')
const authorOptions = computed(() => props.item.options.filter(o => props.contract.authors.includes(o.task_id)))
const reviewerOptions = computed(() => props.item.options.filter(o => !props.contract.authors.includes(o.task_id)))
const editable = computed(() => props.item.can_review && !props.item.selected && !props.sending)

const argsSummary = computed(() => {
  if (!probe.value) return ''
  const raw = JSON.stringify(probe.value.args).slice(1, -1)
  return raw || '无参数'
})

function formatNumber(n: number): string {
  return Number.isInteger(n) ? n.toLocaleString('en-US') : String(n)
}

function display(value: number | boolean | undefined | null, suffix = unit.value) {
  if (value == null) return '无结果'
  if (typeof value === 'boolean') return value ? '是' : '否'
  return formatNumber(value) + (suffix ? ' ' + suffix : '')
}

type ObservationRow = {
  key: string
  label: string
  tag?: string
  value: number | boolean | null
  deltaText?: string
  tone: 'joint' | 'passed' | 'suggested' | 'baseline' | 'without'
}

const observationRows = computed<ObservationRow[]>(() => {
  const p = probe.value
  if (!p) return []
  const rows: ObservationRow[] = []

  if (measured.value) {
    rows.push({
      key: 'measured',
      label: '调整后复测',
      value: measured.value.actual,
      tone: 'passed',
    })
  }

  rows.push({
    key: 'actual',
    label: `${independent.value ? '独立版本' : '联合结果'}${props.item.selected ? ' · 调整前' : ''}`,
    value: p.actual,
    tone: 'joint',
  })

  if (p.suggested != null) {
    rows.push({
      key: 'suggested',
      label: '根据原实现推测',
      tag: '仅供参考',
      value: p.suggested,
      tone: 'suggested',
    })
  }

  if (p.baseline != null) {
    rows.push({
      key: 'baseline',
      label: '原始版本',
      value: p.baseline,
      tone: 'baseline',
    })
  }

  for (const option of authorOptions.value) {
    const withoutVal = p.without[option.task_id]
    if (withoutVal == null) continue
    let deltaText = ''
    if (typeof withoutVal === 'number' && typeof p.actual === 'number' && withoutVal !== p.actual) {
      const diff = withoutVal - p.actual
      const sign = diff > 0 ? '+' : '−'
      deltaText = `${sign}${formatNumber(Math.abs(diff))}${unit.value ? ' ' + unit.value : ''}`
    }
    rows.push({
      key: `without-${option.task_id}`,
      label: `移除「${option.name}」`,
      value: withoutVal,
      deltaText,
      tone: 'without',
    })
  }

  return rows
})

const barScaleMax = computed(() => {
  if (isBooleanProbe.value) return 0
  const nums = observationRows.value
    .map(r => r.value)
    .filter((v): v is number => typeof v === 'number' && Number.isFinite(v))
  if (!nums.length || nums.some(n => n < 0)) return 0
  const max = Math.max(...nums)
  return max > 0 ? max : 0
})

function barPercent(value: number | boolean | null): number {
  if (typeof value !== 'number' || barScaleMax.value <= 0) return 0
  return Math.max(4, Math.min(100, Math.round((value / barScaleMax.value) * 100)))
}

function selectAuthor(taskId: string) {
  if (!editable.value) return
  emit('choose', taskId)
}

function toggleReq(taskId: string) {
  expandedReqIds.value = {
    ...expandedReqIds.value,
    [taskId]: !expandedReqIds.value[taskId],
  }
}

function withoutHint(taskId: string): string {
  const val = probe.value?.without[taskId]
  if (val == null) return ''
  return `移除后 ${display(val)}`
}
</script>

<template>
  <section class="semantic" aria-label="跨任务行为对照">
    <!-- 影响说明：克制浅灰引述条 -->
    <p v-if="contract.impact" class="impact-banner">{{ contract.impact }}</p>

    <!-- 板块一：行为观测与量化归因面板 -->
    <div v-if="probe" class="observation-panel">
      <div class="panel-head">
        <div class="panel-head-left">
          <span class="panel-title">{{ independent ? '独立行为观测' : '联合行为观测' }}</span>
          <span class="args-pill">输入 {{ argsSummary }}</span>
        </div>
        <span v-if="item.selected" class="target-badge">
          验收标准 · {{ expectedLabel }} {{ display(contract.target) }}
        </span>
      </div>

      <div class="obs-list">
        <div
          v-for="row in observationRows"
          :key="row.key"
          class="obs-row"
          :class="`is-${row.tone}`"
        >
          <div class="obs-row-top">
            <div class="obs-label-wrap">
              <span class="obs-label">{{ row.label }}</span>
              <span v-if="row.tag" class="obs-tag">{{ row.tag }}</span>
            </div>
            <div class="obs-value-wrap">
              <span v-if="row.deltaText" class="obs-delta">{{ row.deltaText }}</span>
              <strong v-if="typeof row.value === 'boolean'" class="obs-bool" :class="row.value ? 'is-true' : 'is-false'">
                <i aria-hidden="true" />
                {{ display(row.value) }}
              </strong>
              <strong v-else class="obs-val">{{ display(row.value) }}</strong>
            </div>
          </div>
          <div v-if="barScaleMax > 0 && typeof row.value === 'number'" class="obs-bar-track" aria-hidden="true">
            <span class="obs-bar-fill" :style="{ width: `${barPercent(row.value)}%` }" />
          </div>
        </div>
      </div>

      <!-- 需保留的原联合标准 -->
      <div v-if="contract.preserve?.length" class="preserve-strip">
        <div v-for="rule in contract.preserve" :key="rule.version" class="preserve-row">
          <span class="preserve-label">
            原联合标准 · {{ comparisons.find(o => o.value === rule.comparison)?.label }} {{ display(rule.target, unitOf(rule.probe.name)) }}
          </span>
          <strong v-if="measured" class="preserve-val">
            复测 {{ display(item.observations?.find(o => o.version === rule.version)?.actual, unitOf(rule.probe.name)) }}
          </strong>
        </div>
      </div>
    </div>

    <!-- 按需展开辅助证据（自定义折叠条，零原生黑三角） -->
    <div v-if="probe?.reference || contract.failed_tests.length" class="evidence-group">
      <div v-if="probe?.reference" class="evidence-card">
        <button
          type="button"
          class="evidence-toggle"
          :aria-expanded="refOpen"
          @click="refOpen = !refOpen"
        >
          <Code :size="13" />
          <span>核对原实现 · {{ probe.reference.path.split('/').pop() }}</span>
          <ChevronUp v-if="refOpen" :size="13" class="evidence-chevron" />
          <ChevronDown v-else :size="13" class="evidence-chevron" />
        </button>
        <div v-if="refOpen" class="evidence-body">
          <pre class="quote-pre"><code>{{ probe.quote }}</code></pre>
        </div>
      </div>

      <div v-if="contract.failed_tests.length" class="evidence-card is-danger">
        <button
          type="button"
          class="evidence-toggle"
          :aria-expanded="testsOpen"
          @click="testsOpen = !testsOpen"
        >
          <AlertTriangle :size="13" />
          <span>未通过的联合检查 · {{ contract.failed_tests.length }}</span>
          <ChevronUp v-if="testsOpen" :size="13" class="evidence-chevron" />
          <ChevronDown v-else :size="13" class="evidence-chevron" />
        </button>
        <div v-if="testsOpen" class="evidence-body">
          <p v-for="test in contract.failed_tests" :key="test" class="failed-test-row">{{ test }}</p>
        </div>
      </div>
    </div>

    <!-- 板块二：待裁决交互配置区（一体化标准输入 + 清晰的负责任务指派卡片） -->
    <template v-if="!item.selected">
      <!-- ① 设定验收标准（单行流畅组合，绝不换行割裂） -->
      <div v-if="item.can_review && probe" class="criteria-card">
        <span class="criteria-title">{{ independent ? '独立验收标准' : '联合验收标准' }}</span>

        <div v-if="isBooleanProbe" class="segmented-control" role="radiogroup" aria-label="预期布尔结果">
          <button
            v-for="opt in booleans"
            :key="opt.value"
            type="button"
            class="seg-btn"
            :class="{ 'is-active': bounds.target === opt.value }"
            :disabled="sending"
            @click="bounds = { comparison: 'eq', target: opt.value }"
          >
            {{ opt.label }}
          </button>
        </div>

        <div v-else class="numeric-criteria">
          <div class="segmented-control" role="radiogroup" aria-label="比较方式">
            <button
              v-for="opt in comparisons"
              :key="opt.value"
              type="button"
              class="seg-btn"
              :class="{ 'is-active': bounds.comparison === opt.value }"
              :disabled="sending"
              @click="bounds = { ...bounds, comparison: opt.value }"
            >
              {{ opt.label }}
            </button>
          </div>
          <label class="numeric-input-box">
            <input
              type="number"
              step="any"
              class="numeric-input"
              :value="bounds.target"
              :disabled="sending"
              aria-label="验收数值"
              placeholder="输入数值"
              @input="bounds = { ...bounds, target: ($event.target as HTMLInputElement).value }"
            >
            <span v-if="unit" class="numeric-unit">{{ unit }}</span>
          </label>
        </div>
      </div>

      <!-- ② 指派负责调整的任务 -->
      <div class="assign-section">
        <div class="assign-head">
          <strong class="assign-title">{{ item.can_review ? '指派负责调整的任务' : '等待工作区专家确认' }}</strong>
          <span v-if="item.can_review && reviewerOptions.length" class="assign-sub">所选任务负责改动，其余任务联合复核</span>
        </div>

        <!-- 可指派作者任务卡片 -->
        <div class="author-list">
          <div
            v-for="option in authorOptions"
            :key="option.task_id"
            class="author-card"
            :class="{ 'is-selected': choice === option.task_id, 'is-disabled': !editable }"
          >
            <div class="author-main">
              <button
                type="button"
                class="author-select-btn"
                :disabled="!editable"
                :aria-pressed="choice === option.task_id"
                @click="selectAuthor(option.task_id)"
              >
                <span class="select-ring" :class="{ 'is-checked': choice === option.task_id }" aria-hidden="true">
                  <CheckIcon v-if="choice === option.task_id" :size="11" />
                </span>
                <span class="author-copy">
                  <strong class="author-name">{{ option.name }}</strong>
                  <span v-if="withoutHint(option.task_id)" class="author-metric">{{ withoutHint(option.task_id) }}</span>
                </span>
              </button>

              <button
                v-if="option.requirement"
                type="button"
                class="req-btn"
                :aria-expanded="Boolean(expandedReqIds[option.task_id])"
                @click="toggleReq(option.task_id)"
              >
                <FileText :size="12" />
                <span>原需求</span>
                <ChevronUp v-if="expandedReqIds[option.task_id]" :size="12" />
                <ChevronDown v-else :size="12" />
              </button>
            </div>

            <div v-if="expandedReqIds[option.task_id]" class="req-panel">
              <p class="req-text">{{ option.requirement }}</p>
              <button type="button" class="jump-task-btn" @click="emit('open-task', option.task_id)">
                前往任务对话
                <ExternalLink :size="11" />
              </button>
            </div>
          </div>
        </div>

        <!-- 只读联合复核任务（视觉分层，不与可指派任务混淆） -->
        <div v-if="reviewerOptions.length" class="reviewer-list">
          <div v-for="option in reviewerOptions" :key="option.task_id" class="reviewer-row">
            <div class="reviewer-main">
              <div class="reviewer-info">
                <span class="reviewer-name">{{ option.name }}</span>
                <span class="reviewer-badge">联合复核</span>
              </div>
              <button
                v-if="option.requirement"
                type="button"
                class="req-btn"
                :aria-expanded="Boolean(expandedReqIds[option.task_id])"
                @click="toggleReq(option.task_id)"
              >
                <FileText :size="12" />
                <span>原需求</span>
                <ChevronUp v-if="expandedReqIds[option.task_id]" :size="12" />
                <ChevronDown v-else :size="12" />
              </button>
            </div>

            <div v-if="expandedReqIds[option.task_id]" class="req-panel">
              <p class="req-text">{{ option.requirement }}</p>
              <button type="button" class="jump-task-btn" @click="emit('open-task', option.task_id)">
                前往任务对话
                <ExternalLink :size="11" />
              </button>
            </div>
          </div>
        </div>
      </div>
    </template>
  </section>
</template>

<style scoped>
.semantic {
  display: flex;
  flex-direction: column;
  gap: 14px;
  color: #334155;
  font-size: 13px;
  line-height: 1.55;
}

.impact-banner {
  margin: 0;
  padding: 10px 13px;
  border-radius: 10px;
  border: 1px solid #eef2f6;
  background: #f8fafc;
  color: #475569;
  font-size: 12.5px;
  line-height: 1.65;
  white-space: pre-wrap;
  overflow-wrap: anywhere;
}

/* ─── 行为观测与量化归因面板 ─── */
.observation-panel {
  border: 1px solid #e2e8f0;
  border-radius: 14px;
  background: #ffffff;
  overflow: hidden;
}

.panel-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  flex-wrap: wrap;
  padding: 10px 14px;
  border-bottom: 1px solid #f1f5f9;
  background: #fbfcfe;
}

.panel-head-left {
  display: flex;
  align-items: center;
  gap: 8px;
}

.panel-title {
  font-size: 12px;
  font-weight: 600;
  color: #475569;
}

.args-pill {
  padding: 1px 8px;
  border-radius: 9999px;
  background: #f1f5f9;
  color: #64748b;
  font-family: var(--font-mono);
  font-size: 11px;
}

.target-badge {
  padding: 2px 9px;
  border-radius: 9999px;
  background: #f0f9ff;
  color: #0369a1;
  font-size: 11.5px;
  font-weight: 600;
  font-variant-numeric: tabular-nums;
}

.obs-list {
  display: flex;
  flex-direction: column;
}

.obs-row {
  padding: 10px 14px;
  display: flex;
  flex-direction: column;
  gap: 7px;
}

.obs-row + .obs-row {
  border-top: 1px solid #f1f5f9;
}

.obs-row.is-joint {
  background: #fffaf5;
}

.obs-row.is-passed {
  background: #f4fdf8;
}

.obs-row-top {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
}

.obs-label-wrap {
  display: flex;
  align-items: center;
  gap: 7px;
  min-width: 0;
}

.obs-label {
  font-size: 12.5px;
  font-weight: 500;
  color: #334155;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.obs-row.is-joint .obs-label {
  color: #9a3412;
  font-weight: 600;
}

.obs-row.is-passed .obs-label {
  color: #047857;
  font-weight: 600;
}

.obs-tag {
  padding: 1px 6px;
  border-radius: 9999px;
  background: #f1f5f9;
  color: #64748b;
  font-size: 10.5px;
  flex-shrink: 0;
}

.obs-value-wrap {
  display: inline-flex;
  align-items: center;
  gap: 8px;
  flex-shrink: 0;
}

.obs-delta {
  padding: 1px 7px;
  border-radius: 9999px;
  background: #f0f9ff;
  color: #0369a1;
  font-size: 11px;
  font-weight: 600;
  font-variant-numeric: tabular-nums;
}

.obs-val {
  font-size: 13.5px;
  font-weight: 700;
  color: #0f172a;
  font-variant-numeric: tabular-nums;
}

.obs-row.is-joint .obs-val {
  color: #c2410c;
}

.obs-row.is-passed .obs-val {
  color: #059669;
}

.obs-bool {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  font-size: 12.5px;
  font-weight: 600;
}

.obs-bool i {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: currentColor;
}

.obs-bool.is-true { color: #059669; }
.obs-bool.is-false { color: #64748b; }

.obs-bar-track {
  width: 100%;
  height: 5px;
  border-radius: 9999px;
  background: #f1f5f9;
  overflow: hidden;
}

.obs-bar-fill {
  display: block;
  height: 100%;
  border-radius: 9999px;
  background: #94a3b8;
  transition: width 240ms ease;
}

.obs-row.is-joint .obs-bar-fill { background: #f97316; }
.obs-row.is-passed .obs-bar-fill { background: #10b981; }
.obs-row.is-suggested .obs-bar-fill { background: #38bdf8; }
.obs-row.is-without .obs-bar-fill { background: #cbd5e1; }

.preserve-strip {
  border-top: 1px solid #f1f5f9;
  background: #f8fafc;
  padding: 8px 14px;
  display: flex;
  flex-direction: column;
  gap: 5px;
}

.preserve-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  font-size: 12px;
}

.preserve-label {
  color: #64748b;
}

.preserve-val {
  color: #047857;
  font-variant-numeric: tabular-nums;
}

/* ─── 按需展开辅助证据 ─── */
.evidence-group {
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.evidence-card {
  border: 1px solid #e2e8f0;
  border-radius: 10px;
  background: #ffffff;
  overflow: hidden;
}

.evidence-card.is-danger {
  border-color: #fecdd3;
  background: #fffafb;
}

.evidence-toggle {
  width: 100%;
  border: 0;
  background: transparent;
  padding: 8px 12px;
  display: flex;
  align-items: center;
  gap: 7px;
  font-size: 12px;
  font-weight: 500;
  color: #475569;
  cursor: pointer;
}

.evidence-card.is-danger .evidence-toggle {
  color: #be123c;
}

.evidence-toggle:hover {
  background: #f8fafc;
}

.evidence-chevron {
  margin-left: auto;
  color: #94a3b8;
}

.evidence-body {
  padding: 0 12px 10px;
  border-top: 1px solid #f1f5f9;
}

.quote-pre {
  margin: 8px 0 0;
  padding: 9px 11px;
  border-radius: 8px;
  background: #f8fafc;
  font-family: var(--font-mono);
  font-size: 12px;
  line-height: 1.55;
  color: #1e293b;
  white-space: pre-wrap;
  word-break: break-word;
}

.failed-test-row {
  margin: 7px 0 0;
  font-family: var(--font-mono);
  font-size: 11.5px;
  color: #be123c;
  overflow-wrap: anywhere;
}

/* ─── 验收标准单行一体化配置条 ─── */
.criteria-card {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  flex-wrap: wrap;
  padding: 12px 14px;
  border-radius: 12px;
  border: 1px solid #e2e8f0;
  background: #f8fafc;
}

.criteria-title {
  font-size: 12.5px;
  font-weight: 600;
  color: #0f172a;
  white-space: nowrap;
}

.numeric-criteria {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}

.segmented-control {
  display: inline-flex;
  align-items: center;
  gap: 2px;
  padding: 2px;
  border-radius: 9999px;
  background: #e2e8f0;
}

.seg-btn {
  height: 28px;
  padding: 0 12px;
  border: 0;
  border-radius: 9999px;
  background: transparent;
  color: #475569;
  font-size: 12px;
  font-weight: 500;
  cursor: pointer;
  transition: all 140ms ease;
}

.seg-btn:hover:not(:disabled) {
  color: #0f172a;
}

.seg-btn.is-active {
  background: #ffffff;
  color: var(--color-primary-600, #0284c7);
  font-weight: 600;
  box-shadow: 0 1px 2px rgba(15, 23, 42, 0.08);
}

.numeric-input-box {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  height: 32px;
  padding: 0 12px;
  border-radius: 9999px;
  border: 1px solid #cbd5e1;
  background: #ffffff;
  transition: border-color 150ms ease, box-shadow 150ms ease;
}

.numeric-input-box:focus-within {
  border-color: var(--color-primary-500, #0ea5e9);
  box-shadow: 0 0 0 3px rgba(14, 165, 233, 0.14);
}

.numeric-input {
  width: 92px;
  border: 0;
  background: transparent;
  outline: none;
  font-size: 13px;
  font-weight: 600;
  color: #0f172a;
  font-variant-numeric: tabular-nums;
}

.numeric-input::placeholder {
  font-weight: 400;
  color: #94a3b8;
}

.numeric-unit {
  font-size: 12px;
  color: #64748b;
  flex-shrink: 0;
}

/* ─── 指派负责调整的任务 ─── */
.assign-section {
  display: flex;
  flex-direction: column;
  gap: 10px;
}

.assign-head {
  display: flex;
  align-items: baseline;
  justify-content: space-between;
  gap: 10px;
  flex-wrap: wrap;
}

.assign-title {
  font-size: 13px;
  font-weight: 600;
  color: #0f172a;
}

.assign-sub {
  font-size: 11.5px;
  color: #94a3b8;
}

.author-list {
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.author-card {
  border: 1.5px solid #e2e8f0;
  border-radius: 12px;
  background: #ffffff;
  transition: border-color 150ms ease, background 150ms ease, box-shadow 150ms ease;
  overflow: hidden;
}

.author-card:hover:not(.is-disabled) {
  border-color: #cbd5e1;
  box-shadow: 0 2px 10px -4px rgba(15, 23, 42, 0.08);
}

.author-card.is-selected {
  border-color: var(--color-primary-600, #0284c7);
  background: #f8fcff;
  box-shadow: 0 4px 14px -8px rgba(2, 132, 199, 0.28);
}

.author-main {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  padding: 4px 10px 4px 4px;
}

.author-select-btn {
  flex: 1;
  min-width: 0;
  border: 0;
  background: transparent;
  padding: 8px 10px;
  display: flex;
  align-items: center;
  gap: 10px;
  text-align: left;
  cursor: pointer;
}

.author-select-btn:disabled {
  cursor: default;
}

.select-ring {
  width: 19px;
  height: 19px;
  border-radius: 50%;
  border: 1.5px solid #cbd5e1;
  background: #ffffff;
  display: inline-grid;
  place-items: center;
  flex-shrink: 0;
  transition: all 140ms ease;
}

.select-ring.is-checked {
  border-color: var(--color-primary-600, #0284c7);
  background: var(--color-primary-600, #0284c7);
  color: #ffffff;
}

.author-copy {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
  min-width: 0;
}

.author-name {
  font-size: 13.5px;
  font-weight: 600;
  color: #0f172a;
}

.author-metric {
  padding: 1px 7px;
  border-radius: 9999px;
  background: #f1f5f9;
  color: #64748b;
  font-size: 11px;
  font-variant-numeric: tabular-nums;
}

.author-card.is-selected .author-metric {
  background: #e0f2fe;
  color: #0369a1;
}

.req-btn {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  border: 0;
  background: transparent;
  padding: 4px 8px;
  border-radius: 8px;
  color: #64748b;
  font-size: 11.5px;
  font-weight: 500;
  cursor: pointer;
  flex-shrink: 0;
  transition: background 140ms ease, color 140ms ease;
}

.req-btn:hover {
  background: #f1f5f9;
  color: #0f172a;
}

.req-panel {
  padding: 10px 14px 12px;
  border-top: 1px solid #f1f5f9;
  background: #f8fafc;
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.req-text {
  margin: 0;
  font-size: 12px;
  line-height: 1.6;
  color: #475569;
  white-space: pre-wrap;
  overflow-wrap: anywhere;
}

.jump-task-btn {
  align-self: flex-start;
  display: inline-flex;
  align-items: center;
  gap: 4px;
  border: 0;
  background: transparent;
  padding: 2px 4px;
  border-radius: 6px;
  font-size: 12px;
  font-weight: 500;
  color: var(--color-primary-600, #0284c7);
  cursor: pointer;
}

.jump-task-btn:hover {
  background: #e0f2fe;
}

/* ─── 只读联合复核任务 ─── */
.reviewer-list {
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.reviewer-row {
  border: 1px solid #eef2f6;
  border-radius: 10px;
  background: #f8fafc;
  overflow: hidden;
}

.reviewer-main {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  padding: 8px 10px 8px 13px;
}

.reviewer-info {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
  flex-wrap: wrap;
}

.reviewer-name {
  font-size: 12.5px;
  font-weight: 500;
  color: #475569;
}

.reviewer-badge {
  padding: 1px 7px;
  border-radius: 9999px;
  background: #e2e8f0;
  color: #64748b;
  font-size: 10.5px;
  font-weight: 500;
  flex-shrink: 0;
}
</style>
