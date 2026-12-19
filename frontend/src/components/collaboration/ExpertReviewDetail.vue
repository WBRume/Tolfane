<script setup lang="ts">
import { computed, shallowRef, watch } from 'vue'
import {
  ArrowRightIcon,
  CheckCircleIcon,
  CheckIcon,
  ChevronDown,
  ChevronUp,
  Code,
  FileText,
  AlertTriangle,
  ExternalLink,
} from '@/components/icons'
import { REVIEW_PHASE_LABELS, REVIEW_STEP_LABELS } from '@/composables/collaboration/useExpertReviewCenter'
import type { ExpertReview, ReviewEntry } from '@/types/collaboration'

const props = defineProps<{
  item: ExpertReview
  currentTaskId?: string
  choice: string
  note: string
  sending?: boolean
  canConfirm: boolean
  error?: string
  relatedOpen?: ReviewEntry
  nextMine?: ReviewEntry
  canOpenFile?: boolean
}>()

const emit = defineEmits<{
  'update:choice': [value: string]
  'update:note': [value: string]
  confirm: []
  'select-version': [version: string]
  'open-file': [path: string]
  'open-task': [taskId: string]
}>()

const referenceOpen = shallowRef(false)
const referenceTab = shallowRef<'code' | 'requirement'>('code')

watch(() => props.item.version, () => {
  referenceOpen.value = false
  referenceTab.value = 'code'
})

const selectedId = computed(() => props.item.selected || props.choice)
const winner = computed(() => props.item.options.find(opt => opt.task_id === selectedId.value))
const progressMap = computed(() => props.item.progress || {})
const blockedReason = computed(() =>
  Object.values(progressMap.value).find(entry => entry.reason)?.reason || '',
)
const hasAiSummary = computed(() => props.item.options.some(opt => Boolean(opt.impact)))
const shortFile = computed(() => props.item.path.split('/').pop() || props.item.path)
const belongsToCurrentTask = computed(() =>
  !props.currentTaskId || props.item.options.some(opt => opt.task_id === props.currentTaskId),
)

const phaseTone = computed(() => {
  switch (props.item.phase) {
    case 'OPEN': return 'is-amber'
    case 'BLOCKED': return 'is-rose'
    case 'DONE': return 'is-emerald'
    case 'QUEUED':
    case 'RUNNING': return 'is-blue'
    default: return 'is-neutral'
  }
})

function optionLead(opt: ExpertReview['options'][number]): string {
  const impactFirst = opt.impact?.split('；')[0]?.trim()
  if (impactFirst) return impactFirst
  return opt.requirement.split('\n')[0]?.trim() || '保留此任务的当前改动'
}

function optionTradeoff(opt: ExpertReview['options'][number]): string {
  const text = opt.tradeoff?.trim()
  if (!text || opt.impact?.includes(text)) return ''
  return text
}

function optionRoleHint(opt: ExpertReview['options'][number]): string {
  if (opt.task_id === props.currentTaskId) return '当前任务'
  if (opt.preferred) return props.item.role === 'owner' ? '专家负责' : '专家参与'
  if (opt.isolated) return '草稿已隔离'
  return ''
}

function stepTone(stepPhase?: string): string {
  if (stepPhase === 'DONE' || stepPhase === 'COVERED') return 'is-emerald'
  if (stepPhase === 'BLOCKED' || stepPhase === 'FAILED') return 'is-rose'
  if (stepPhase === 'REPAIR') return 'is-amber'
  return 'is-blue'
}

function selectOption(taskId: string) {
  if (!props.item.can_review || props.sending || props.item.selected) return
  emit('update:choice', taskId)
}
</script>

<template>
  <div class="review-detail-shell">
    <div class="review-detail-scroll">
      <!-- 跨任务透视轻引导条 -->
      <div v-if="!belongsToCurrentTask" class="cross-task-hint">
        <span>当前查看的是工作区其他任务的互斥案</span>
        <button type="button" class="text-link-btn" @click="emit('open-task', item.anchor)">
          前往锚点任务对话
          <ExternalLink :size="12" />
        </button>
      </div>

      <p v-if="error" class="inline-alert" role="alert">
        <AlertTriangle :size="14" />
        <span>{{ error }}</span>
      </p>

      <!-- 问题抬头：克制单行元信息 + 清晰主问题 -->
      <header class="question-header">
        <div class="question-meta-line">
          <span class="status-pill" :class="phaseTone">
            <span class="status-dot" aria-hidden="true" />
            {{ REVIEW_PHASE_LABELS[item.phase] }}
          </span>
          <span class="meta-sep">·</span>
          <span class="meta-path" :title="item.path">{{ shortFile }} 第 {{ item.line }} 行</span>
          <span class="meta-sep">·</span>
          <span>{{ item.options.length }} 个任务互斥</span>
          <button
            v-if="nextMine"
            type="button"
            class="next-link-btn"
            @click="emit('select-version', nextMine.version)"
          >
            下一项待我确认
            <ArrowRightIcon :size="13" />
          </button>
        </div>
        <h3 class="question-title">{{ item.question }}</h3>
      </header>

      <!-- ═══ 状态 A：已做决定（结论摘要 + 极简对齐进展） ═══ -->
      <template v-if="item.selected">
        <section class="decision-summary" :class="phaseTone">
          <div class="decision-summary-head">
            <CheckCircleIcon :size="17" />
            <strong>已采用「{{ winner?.name }}」</strong>
          </div>
          <p v-if="winner" class="decision-summary-desc">{{ optionLead(winner) }}</p>
          <p v-if="item.note" class="decision-summary-note">备注：{{ item.note }}</p>
        </section>

        <div v-if="item.phase === 'QUEUED' && relatedOpen" class="related-guide-row">
          <span>同一任务还有待确认的问题，确认后将统一继续开发。</span>
          <button type="button" class="text-link-btn" @click="emit('select-version', relatedOpen.version)">
            去确认关联项
            <ArrowRightIcon :size="13" />
          </button>
        </div>

        <section class="step-block">
          <div class="step-heading">
            <span class="step-index">1</span>
            <span class="step-label">各任务对齐进展</span>
          </div>
          <ul class="progress-list">
            <li v-for="option in item.options" :key="option.task_id" class="progress-row">
              <div class="progress-task-info">
                <button
                  type="button"
                  class="task-jump-link"
                  @click="emit('open-task', option.task_id)"
                >
                  {{ option.name }}
                </button>
                <span class="progress-role-note">
                  {{ item.selected === option.task_id ? '保留获批实现' : '按验收标准自动对齐' }}
                </span>
              </div>
              <span class="progress-state" :class="stepTone(progressMap[option.task_id]?.phase)">
                <span class="status-dot" aria-hidden="true" />
                {{ REVIEW_STEP_LABELS[progressMap[option.task_id]?.phase || 'QUEUED'] || '等待接续' }}
              </span>
            </li>
          </ul>
          <p v-if="item.phase === 'BLOCKED' && blockedReason" class="inline-alert" role="alert">
            <AlertTriangle :size="14" />
            <span>{{ blockedReason }}</span>
          </p>
          <div v-if="item.phase === 'DONE'" class="done-guide-row">
            <span>自动对齐已完成，可返回变更差异审阅独立改动。</span>
            <button
              v-if="canOpenFile"
              type="button"
              class="text-link-btn"
              @click="emit('open-file', item.path)"
            >
              查看文件差异
              <ArrowRightIcon :size="13" />
            </button>
          </div>
        </section>
      </template>

      <!-- ═══ 状态 B：待裁决（步骤 1：干净并排选卡，去套娃彩框） ═══ -->
      <section v-else class="step-block">
        <div class="step-heading">
          <span class="step-index">1</span>
          <span class="step-label">{{ item.can_review ? '选择要采用的方案' : '互斥方案对比' }}</span>
          <span v-if="hasAiSummary" class="step-sub-hint">摘要由 AI 归纳</span>
        </div>

        <div class="option-grid" :class="{ 'is-three': item.options.length >= 3 }">
          <button
            v-for="option in item.options"
            :key="option.task_id"
            type="button"
            class="option-card"
            :class="{
              'is-selected': choice === option.task_id,
              'is-readonly': !item.can_review,
            }"
            :disabled="!item.can_review || sending"
            :aria-pressed="item.can_review ? choice === option.task_id : undefined"
            @click="selectOption(option.task_id)"
          >
            <div class="option-head">
              <div class="option-title-col">
                <strong class="option-name">{{ option.name }}</strong>
                <span v-if="optionRoleHint(option)" class="option-role-text">
                  {{ optionRoleHint(option) }}
                </span>
              </div>
              <span
                v-if="item.can_review"
                class="option-check-ring"
                :class="{ 'is-checked': choice === option.task_id }"
                aria-hidden="true"
              >
                <CheckIcon v-if="choice === option.task_id" :size="11" />
              </span>
            </div>

            <p class="option-lead">{{ optionLead(option) }}</p>

            <p v-if="optionTradeoff(option)" class="option-tradeoff">
              <span class="tradeoff-dot" aria-hidden="true" />
              <span>权衡：{{ optionTradeoff(option) }}</span>
            </p>
          </button>
        </div>

        <p v-if="!item.can_review" class="readonly-hint">
          {{ item.waiting ? '关联任务仍在执行中，待本轮结束后自动开放确认。' : '当前为只读视图，等待工作区指定专家确认验收标准。' }}
        </p>
      </section>

      <!-- ═══ 步骤 2：按需核对代码与原始需求（默认收起，避免文字墙） ═══ -->
      <section class="reference-section">
        <div class="reference-bar">
          <button
            type="button"
            class="reference-toggle"
            :aria-expanded="referenceOpen"
            @click="referenceOpen = !referenceOpen"
          >
            <span class="step-index is-muted">2</span>
            <span class="reference-toggle-title">核对冲突行代码与原始需求</span>
            <span class="reference-toggle-meta">{{ shortFile }}:{{ item.line }}</span>
            <ChevronUp v-if="referenceOpen" :size="14" class="reference-chevron" />
            <ChevronDown v-else :size="14" class="reference-chevron" />
          </button>
          <button
            v-if="canOpenFile"
            type="button"
            class="text-link-btn"
            @click="emit('open-file', item.path)"
          >
            在变更差异中查看
          </button>
        </div>

        <div v-if="referenceOpen" class="reference-drawer">
          <div class="reference-tabs" role="tablist">
            <button
              type="button"
              role="tab"
              class="reference-tab-btn"
              :class="{ 'is-active': referenceTab === 'code' }"
              :aria-selected="referenceTab === 'code'"
              @click="referenceTab = 'code'"
            >
              <Code :size="12" />
              <span>冲突行代码</span>
            </button>
            <button
              type="button"
              role="tab"
              class="reference-tab-btn"
              :class="{ 'is-active': referenceTab === 'requirement' }"
              :aria-selected="referenceTab === 'requirement'"
              @click="referenceTab = 'requirement'"
            >
              <FileText :size="12" />
              <span>各任务原始需求</span>
            </button>
          </div>

          <div v-if="referenceTab === 'code'" class="code-compare-list">
            <div class="code-compare-meta">{{ item.path }} · 第 {{ item.line }} 行</div>
            <div
              v-for="option in item.options"
              :key="option.task_id"
              class="code-compare-row"
              :class="{ 'is-picked': selectedId === option.task_id }"
            >
              <div class="code-compare-label">
                <span>{{ option.name }}</span>
                <span v-if="selectedId === option.task_id" class="picked-tag">已选</span>
              </div>
              <pre class="code-compare-pre">{{ option.source }}</pre>
            </div>
          </div>

          <div v-else class="requirement-list">
            <div v-for="option in item.options" :key="option.task_id" class="requirement-item">
              <strong class="requirement-task">{{ option.name }}</strong>
              <p class="requirement-text">{{ option.requirement }}</p>
            </div>
          </div>
        </div>
      </section>
    </div>

    <!-- ═══ 步骤 3：吸底固定确认舱（简洁单行输入 + 一句话预期 + 主按钮） ═══ -->
    <footer v-if="item.can_review && !item.selected" class="sticky-confirm-bar">
      <div class="sticky-confirm-controls">
        <input
          type="text"
          class="note-input"
          :value="note"
          maxlength="600"
          aria-label="决定理由"
          placeholder="补充决定理由（选填）"
          @input="emit('update:note', ($event.target as HTMLInputElement).value)"
        >
        <button
          type="button"
          class="confirm-primary-btn"
          :disabled="!canConfirm"
          @click="emit('confirm')"
        >
          {{ sending ? '正在确认…' : '确认并继续开发' }}
        </button>
      </div>
      <p class="sticky-confirm-guide">
        <template v-if="winner">
          由「<strong>{{ winner.name }}</strong>」保留此行，其余任务自动对齐。
          <span v-if="relatedOpen" class="guide-accent">（本任务另有待确认项，全部确认后统一继续）</span>
        </template>
        <template v-else>
          选择上方任一方案后，系统将按标准自动续跑并保持各任务独立交付归属。
        </template>
      </p>
    </footer>
  </div>
</template>

<style scoped>
.review-detail-shell {
  flex: 1;
  min-height: 0;
  min-width: 0;
  display: flex;
  flex-direction: column;
  background: var(--color-surface-white, #ffffff);
  overflow: hidden;
}

.review-detail-scroll {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  padding: 18px 22px 24px;
  display: flex;
  flex-direction: column;
  gap: 18px;
}

.review-detail-scroll > * {
  flex-shrink: 0;
}

.cross-task-hint {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  padding: 8px 12px;
  border-radius: 10px;
  background: #f8fafc;
  border: 1px solid #e2e8f0;
  font-size: 12px;
  color: var(--color-text-muted, #64748b);
}

.inline-alert {
  margin: 0;
  display: flex;
  align-items: center;
  gap: 7px;
  padding: 9px 12px;
  border-radius: 10px;
  background: #fef2f2;
  color: #b91c1c;
  font-size: 12.5px;
  line-height: 1.5;
}

.question-header {
  display: flex;
  flex-direction: column;
  gap: 7px;
}

.question-meta-line {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 6px;
  font-size: 12px;
  color: var(--color-text-muted, #64748b);
}

.meta-sep {
  color: #cbd5e1;
}

.meta-path {
  font-family: var(--font-mono);
  font-size: 11.5px;
  color: #475569;
}

.status-pill {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  font-size: 12px;
  font-weight: 600;
  color: #475569;
}

.status-pill.is-amber { color: #b45309; }
.status-pill.is-blue { color: #0284c7; }
.status-pill.is-emerald { color: #047857; }
.status-pill.is-rose { color: #b91c1c; }

.status-dot {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: currentColor;
  flex-shrink: 0;
}

.next-link-btn,
.text-link-btn {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  border: 0;
  background: transparent;
  padding: 2px 6px;
  border-radius: 9999px;
  font-size: 12px;
  font-weight: 500;
  color: var(--color-primary-600, #0284c7);
  cursor: pointer;
  white-space: nowrap;
  transition: background 150ms ease;
}

.next-link-btn {
  margin-left: auto;
}

.next-link-btn:hover,
.text-link-btn:hover {
  background: var(--color-primary-50, #f0f9ff);
}

.question-title {
  margin: 0;
  font-size: 17px;
  font-weight: 650;
  line-height: 1.48;
  color: var(--color-text-title, #0f172a);
  letter-spacing: -0.01em;
}

/* ── 步骤引导头 ── */
.step-block {
  display: flex;
  flex-direction: column;
  gap: 11px;
}

.step-heading {
  display: flex;
  align-items: center;
  gap: 8px;
}

.step-index {
  width: 19px;
  height: 19px;
  border-radius: 9999px;
  background: var(--color-primary-50, #f0f9ff);
  color: var(--color-primary-700, #0369a1);
  border: 1px solid #bae6fd;
  font-size: 11px;
  font-weight: 700;
  display: inline-grid;
  place-items: center;
  flex-shrink: 0;
}

.step-index.is-muted {
  background: #f1f5f9;
  color: #64748b;
  border-color: #e2e8f0;
}

.step-label {
  font-size: 13px;
  font-weight: 600;
  color: var(--color-text-title, #0f172a);
}

.step-sub-hint {
  margin-left: auto;
  font-size: 11.5px;
  color: #94a3b8;
}

/* ── 干净无套娃候选方案卡 ── */
.option-grid {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(230px, 1fr));
  gap: 12px;
}

.option-grid.is-three {
  grid-template-columns: repeat(auto-fit, minmax(200px, 1fr));
}

.option-card {
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding: 14px 16px;
  border-radius: 14px;
  border: 1px solid #e2e8f0;
  background: #ffffff;
  text-align: left;
  cursor: pointer;
  transition: border-color 150ms ease, background-color 150ms ease, box-shadow 150ms ease;
}

.option-card:hover:not(:disabled) {
  border-color: #7dd3fc;
  background: #fafdff;
}

.option-card.is-selected {
  border-color: var(--color-primary-600, #0284c7);
  background: #f5faff;
  box-shadow: 0 0 0 2px rgba(2, 132, 199, 0.12);
}

.option-card.is-readonly,
.option-card:disabled {
  cursor: default;
  opacity: 1;
}

.option-head {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 10px;
}

.option-title-col {
  display: flex;
  flex-direction: column;
  gap: 2px;
  min-width: 0;
}

.option-name {
  font-size: 14px;
  font-weight: 600;
  color: var(--color-text-title, #0f172a);
  line-height: 1.38;
  overflow-wrap: anywhere;
}

.option-role-text {
  font-size: 11.5px;
  color: var(--color-primary-700, #0369a1);
}

.option-check-ring {
  width: 18px;
  height: 18px;
  border-radius: 50%;
  border: 1.5px solid #cbd5e1;
  background: #ffffff;
  display: inline-grid;
  place-items: center;
  flex-shrink: 0;
  margin-top: 2px;
  transition: all 150ms ease;
}

.option-check-ring.is-checked {
  border-color: var(--color-primary-600, #0284c7);
  background: var(--color-primary-600, #0284c7);
  color: #ffffff;
}

.option-lead {
  margin: 0;
  font-size: 13px;
  line-height: 1.58;
  color: var(--color-text-body, #334155);
}

.option-tradeoff {
  margin: 2px 0 0;
  padding-top: 8px;
  border-top: 1px solid #f1f5f9;
  display: flex;
  align-items: baseline;
  gap: 6px;
  font-size: 12px;
  line-height: 1.5;
  color: var(--color-text-muted, #64748b);
}

.tradeoff-dot {
  width: 5px;
  height: 5px;
  border-radius: 50%;
  background: #d97706;
  flex-shrink: 0;
  transform: translateY(-1px);
}

.readonly-hint {
  margin: 2px 0 0;
  font-size: 12.5px;
  color: var(--color-text-muted, #64748b);
}

/* ── 决策后态：简洁结论 + 细线对齐列表 ── */
.decision-summary {
  padding: 13px 16px;
  border-radius: 14px;
  background: #f0f9ff;
  border: 1px solid #e0f2fe;
  display: flex;
  flex-direction: column;
  gap: 5px;
}

.decision-summary.is-emerald {
  background: #ecfdf5;
  border-color: #d1fae5;
}

.decision-summary.is-rose {
  background: #fef2f2;
  border-color: #fee2e2;
}

.decision-summary-head {
  display: flex;
  align-items: center;
  gap: 7px;
  font-size: 14px;
  color: var(--color-primary-700, #0369a1);
}

.decision-summary.is-emerald .decision-summary-head { color: #047857; }
.decision-summary.is-rose .decision-summary-head { color: #b91c1c; }

.decision-summary-desc {
  margin: 0;
  font-size: 13px;
  color: var(--color-text-body, #334155);
  line-height: 1.55;
}

.decision-summary-note {
  margin: 4px 0 0;
  padding-top: 8px;
  border-top: 1px solid rgba(15, 23, 42, 0.07);
  font-size: 12.5px;
  color: var(--color-text-muted, #64748b);
  white-space: pre-wrap;
}

.related-guide-row,
.done-guide-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  flex-wrap: wrap;
  font-size: 12.5px;
  color: var(--color-text-muted, #64748b);
}

.progress-list {
  list-style: none;
  margin: 0;
  padding: 0;
  border-top: 1px solid #f1f5f9;
}

.progress-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 11px 2px;
  border-bottom: 1px solid #f1f5f9;
}

.progress-task-info {
  display: flex;
  flex-direction: column;
  gap: 2px;
  min-width: 0;
}

.task-jump-link {
  border: 0;
  background: none;
  padding: 0;
  text-align: left;
  font-size: 13.5px;
  font-weight: 500;
  color: var(--color-text-title, #0f172a);
  cursor: pointer;
}

.task-jump-link:hover {
  color: var(--color-primary-600, #0284c7);
}

.progress-role-note {
  font-size: 12px;
  color: var(--color-text-muted, #64748b);
}

.progress-state {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  font-size: 12.5px;
  font-weight: 500;
  flex-shrink: 0;
}

.progress-state.is-blue { color: #0284c7; }
.progress-state.is-amber { color: #b45309; }
.progress-state.is-emerald { color: #047857; }
.progress-state.is-rose { color: #b91c1c; }

/* ── 步骤 2：按需核对代码与原需求 ── */
.reference-section {
  border-top: 1px solid #f1f5f9;
  padding-top: 12px;
  display: flex;
  flex-direction: column;
  gap: 10px;
}

.reference-bar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  flex-wrap: wrap;
}

.reference-toggle {
  display: inline-flex;
  align-items: center;
  gap: 8px;
  border: 0;
  background: transparent;
  padding: 4px 2px;
  cursor: pointer;
  color: var(--color-text-body, #334155);
}

.reference-toggle:hover .reference-toggle-title {
  color: var(--color-primary-600, #0284c7);
}

.reference-toggle-title {
  font-size: 13px;
  font-weight: 500;
}

.reference-toggle-meta {
  font-family: var(--font-mono);
  font-size: 11.5px;
  color: #94a3b8;
}

.reference-chevron {
  color: #94a3b8;
}

.reference-drawer {
  display: flex;
  flex-direction: column;
  gap: 10px;
  padding: 12px 14px;
  border-radius: 12px;
  background: #f8fafc;
  border: 1px solid #e2e8f0;
}

.reference-tabs {
  display: inline-flex;
  align-self: flex-start;
  gap: 2px;
  padding: 2px;
  border-radius: 9999px;
  background: rgba(148, 163, 184, 0.16);
}

.reference-tab-btn {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  border: 0;
  background: transparent;
  padding: 4px 11px;
  border-radius: 9999px;
  font-size: 12px;
  color: #64748b;
  cursor: pointer;
}

.reference-tab-btn.is-active {
  background: #ffffff;
  color: var(--color-primary-700, #0369a1);
  font-weight: 600;
  box-shadow: 0 1px 2px rgba(15, 23, 42, 0.1);
}

.code-compare-list,
.requirement-list {
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.code-compare-meta {
  font-family: var(--font-mono);
  font-size: 11.5px;
  color: #64748b;
}

.code-compare-row {
  border-radius: 8px;
  background: #ffffff;
  border: 1px solid #e2e8f0;
  border-left: 3px solid #cbd5e1;
  overflow: hidden;
}

.code-compare-row.is-picked {
  border-left-color: #10b981;
}

.code-compare-label {
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding: 5px 10px;
  font-size: 11.5px;
  font-weight: 600;
  color: #475569;
  border-bottom: 1px solid #f1f5f9;
}

.picked-tag {
  font-size: 11px;
  color: #047857;
}

.code-compare-pre {
  margin: 0;
  padding: 8px 10px;
  font-family: var(--font-mono);
  font-size: 12px;
  line-height: 1.6;
  color: #1e293b;
  white-space: pre-wrap;
  overflow-x: auto;
}

.requirement-item {
  padding: 8px 10px;
  border-radius: 8px;
  background: #ffffff;
  border: 1px solid #e2e8f0;
}

.requirement-task {
  display: block;
  font-size: 12.5px;
  color: var(--color-text-title, #0f172a);
  margin-bottom: 4px;
}

.requirement-text {
  margin: 0;
  font-size: 12.5px;
  line-height: 1.6;
  color: var(--color-text-body, #334155);
  white-space: pre-wrap;
}

/* ── 步骤 3：吸底固定确认舱 ── */
.sticky-confirm-bar {
  flex-shrink: 0;
  padding: 12px 20px;
  background: #ffffff;
  border-top: 1px solid #e2e8f0;
  display: flex;
  flex-direction: column;
  gap: 7px;
}

.sticky-confirm-controls {
  display: flex;
  align-items: center;
  gap: 10px;
}

.note-input {
  flex: 1;
  min-width: 140px;
  height: 34px;
  padding: 0 14px;
  border-radius: 9999px;
  border: 1px solid #cbd5e1;
  background: #f8fafc;
  font-size: 12.5px;
  color: var(--color-text-title, #0f172a);
  outline: none;
  transition: background 150ms ease, border-color 150ms ease, box-shadow 150ms ease;
}

.note-input:focus {
  background: #ffffff;
  border-color: var(--color-primary-600, #0284c7);
  box-shadow: 0 0 0 3px #e0f2fe;
}

.confirm-primary-btn {
  flex-shrink: 0;
  height: 34px;
  padding: 0 18px;
  border: 0;
  border-radius: 9999px;
  background: var(--color-primary-600, #0284c7);
  color: #ffffff;
  font-size: 12.5px;
  font-weight: 600;
  cursor: pointer;
  white-space: nowrap;
  box-shadow: 0 2px 6px rgba(2, 132, 199, 0.24);
  transition: background 150ms ease, box-shadow 150ms ease;
}

.confirm-primary-btn:hover:enabled {
  background: var(--color-primary-700, #0369a1);
  box-shadow: 0 4px 10px rgba(2, 132, 199, 0.32);
}

.confirm-primary-btn:disabled {
  background: #cbd5e1;
  color: #64748b;
  box-shadow: none;
  cursor: not-allowed;
}

.sticky-confirm-guide {
  margin: 0;
  font-size: 12px;
  color: var(--color-text-muted, #64748b);
  line-height: 1.45;
}

.sticky-confirm-guide strong {
  color: var(--color-text-title, #0f172a);
  font-weight: 600;
}

.guide-accent {
  color: var(--color-primary-700, #0369a1);
}
</style>
