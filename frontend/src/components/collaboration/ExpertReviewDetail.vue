<script setup lang="ts">
import { computed, shallowRef, watch } from 'vue'
import {
  AlertTriangle,
  ArrowRightIcon,
  CheckCircleIcon,
  CheckIcon,
  ChevronDown,
  ChevronUp,
  Code,
  ExternalLink,
  FileText,
} from '@/components/icons'
import { REVIEW_PHASE_LABELS, REVIEW_STEP_LABELS } from '@/composables/collaboration/useExpertReviewCenter'
import EditorialDecision from './EditorialDecision.vue'
import SemanticDecision from './SemanticDecision.vue'
import type { AcceptanceDraft, ExpertReview, ReviewEntry } from '@/types/collaboration'

const bounds = defineModel<AcceptanceDraft>('bounds', { default: () => ({ comparison: 'lte', target: '' }) })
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

const expandedReqIds = shallowRef<Record<string, boolean>>({})
const pastOpen = shallowRef(false)

watch(() => props.item.version, () => {
  expandedReqIds.value = {}
  pastOpen.value = false
})

const selectedId = computed(() => props.item.selected || props.choice)
const winnerIndex = computed(() => props.item.options.findIndex(opt => opt.task_id === selectedId.value))
const winner = computed(() => (winnerIndex.value >= 0 ? props.item.options[winnerIndex.value] : undefined))
const progressMap = computed(() => props.item.progress || {})
const shortFile = computed(() => props.item.path.split('/').pop() || props.item.path)
const isMarkdownFile = computed(() => /\.(md|markdown)$/i.test(props.item.path))
const editorialKindBadge = computed(() => {
  switch (props.item.editorial?.kind) {
    case 'sentence': return '同段分歧'
    case 'mixed': return '代码与文档'
    case 'chapters': return '跨章节核对'
    default: return ''
  }
})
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

/**
 * 计算各方案代码之间的公共前后缀，高亮每项方案真正不同的核心代码段，
 * 让开发者在 1 秒内直观看出差异焦点。
 */
const diffBounds = computed(() => {
  const sources = props.item.options.map(opt => (opt.source || '').trim())
  if (sources.length < 2 || sources.some(s => !s)) return { prefixLen: 0, suffixLen: 0 }
  const first = sources[0]!
  let prefixLen = 0
  const minLen = Math.min(...sources.map(s => s.length))
  while (prefixLen < minLen && sources.every(s => s[prefixLen] === first[prefixLen])) {
    prefixLen++
  }
  let suffixLen = 0
  while (
    suffixLen < minLen - prefixLen
    && sources.every(s => s[s.length - 1 - suffixLen] === first[first.length - 1 - suffixLen])
  ) {
    suffixLen++
  }
  // 避免高亮切在模板插值 `${` 或标识符中间，回退到更自然的代码词法边界
  while (prefixLen > 0 && /[\w${]/.test(first[prefixLen - 1]!)) {
    const prev = first[prefixLen - 1]!
    if (prev === '{' && prefixLen >= 2 && first[prefixLen - 2] === '$') {
      prefixLen -= 2
      break
    }
    if (!/\w/.test(prev)) break
    prefixLen--
  }
  return { prefixLen, suffixLen }
})

function splitDiff(source: string): { before: string; changed: string; after: string } {
  const trimmed = (source || '').trim()
  if (!trimmed) return { before: '', changed: '', after: '' }
  const { prefixLen, suffixLen } = diffBounds.value
  if (prefixLen === 0 && suffixLen === 0) {
    return { before: trimmed, changed: '', after: '' }
  }
  const end = trimmed.length - suffixLen
  if (end <= prefixLen) {
    return { before: trimmed, changed: '', after: '' }
  }
  return {
    before: trimmed.slice(0, prefixLen),
    changed: trimmed.slice(prefixLen, end),
    after: trimmed.slice(end),
  }
}

function optionLetter(index: number): string {
  return String.fromCharCode(65 + index)
}

function optionImpact(opt: ExpertReview['options'][number]): string {
  const impact = opt.impact?.trim()
  if (impact) return impact
  return opt.requirement.split('\n')[0]?.trim() || '保留此任务的当前改动'
}

function optionTradeoff(opt: ExpertReview['options'][number]): string {
  const text = opt.tradeoff?.trim()
  if (!text || opt.impact?.includes(text)) return ''
  return text
}

function toggleRequirement(taskId: string) {
  expandedReqIds.value = {
    ...expandedReqIds.value,
    [taskId]: !expandedReqIds.value[taskId],
  }
}

function selectOption(taskId: string) {
  if (!props.item.can_review || props.sending || props.item.selected) return
  emit('update:choice', taskId)
}

function stepTone(stepPhase?: string): string {
  if (stepPhase === 'DONE' || stepPhase === 'COVERED') return 'is-emerald'
  if (stepPhase === 'BLOCKED' || stepPhase === 'FAILED') return 'is-rose'
  if (stepPhase === 'REPAIR') return 'is-amber'
  return 'is-blue'
}

/** 将对齐步骤映射为 3 段可视化轨道进度（1=准备，2=续跑/补修，3=完成） */
function trackStage(stepPhase?: string): { filled: number; active: number; failed: boolean } {
  switch (stepPhase) {
    case 'DONE':
    case 'COVERED':
      return { filled: 3, active: 0, failed: false }
    case 'SUCCEEDED':
    case 'REPAIR':
    case 'EXECUTING':
      return { filled: 1, active: 2, failed: false }
    case 'PREPARING':
    case 'QUEUED':
      return { filled: 0, active: 1, failed: false }
    case 'BLOCKED':
    case 'FAILED':
      return { filled: 1, active: 2, failed: true }
    default:
      return { filled: 0, active: 1, failed: false }
  }
}
</script>

<template>
  <div class="review-detail-shell">
    <div class="review-detail-scroll">
      <p v-if="error" class="inline-alert" role="alert">
        <AlertTriangle :size="14" />
        <span>{{ error }}</span>
      </p>

      <!-- 极简问题抬头：状态 + 可点击文件位置 + 核心决策问题 -->
      <header class="question-header">
        <div class="question-meta-line">
          <span class="status-pill" :class="phaseTone">
            <span class="status-dot" aria-hidden="true" />
            {{ REVIEW_PHASE_LABELS[item.phase] }}
          </span>

          <button
            v-if="canOpenFile"
            type="button"
            class="file-loc-chip is-clickable"
            :title="`在变更差异中查看 ${item.path}`"
            @click="emit('open-file', item.path)"
          >
            <FileText v-if="isMarkdownFile" :size="12" />
            <Code v-else :size="12" />
            <span>{{ shortFile }}{{ item.line == null ? '' : ':' + item.line }}</span>
          </button>
          <span v-else class="file-loc-chip" :title="item.path">
            <FileText v-if="isMarkdownFile" :size="12" />
            <Code v-else :size="12" />
            <span>{{ shortFile }}{{ item.line == null ? '' : ':' + item.line }}</span>
          </span>

          <span v-if="editorialKindBadge" class="kind-chip">{{ editorialKindBadge }}</span>

          <button
            v-if="!belongsToCurrentTask"
            type="button"
            class="meta-link-btn"
            @click="emit('open-task', item.anchor)"
          >
            前往任务对话
            <ExternalLink :size="11" />
          </button>

          <button
            v-if="nextMine"
            type="button"
            class="next-link-btn"
            @click="emit('select-version', nextMine.version)"
          >
            下一项待确认
            <ArrowRightIcon :size="13" />
          </button>
        </div>

        <h3 class="question-title">{{ item.question }}</h3>
      </header>

      <div v-if="item.references?.length" class="past-decisions-card">
        <button
          type="button"
          class="past-decisions-toggle"
          :aria-expanded="pastOpen"
          @click="pastOpen = !pastOpen"
        >
          <FileText :size="13" />
          <span>相关验收记录 · {{ item.references.length }}</span>
          <ChevronUp v-if="pastOpen" :size="13" class="past-chevron" />
          <ChevronDown v-else :size="13" class="past-chevron" />
        </button>
        <div v-show="pastOpen" class="past-decisions-body">
          <p v-for="reference in item.references" :key="reference.source" class="past-decision-row">
            <strong>{{ reference.source }}</strong>
            <span>{{ reference.summary }}</span>
          </p>
        </div>
      </div>

      <SemanticDecision
        v-if="item.contract"
        v-model:bounds="bounds"
        :contract="item.contract"
        :item="item"
        :choice="choice"
        :sending="sending"
        @choose="emit('update:choice', $event)"
        @open-task="emit('open-task', $event)"
      />

      <EditorialDecision
        v-if="item.editorial && !item.selected"
        :item="item"
        :editorial="item.editorial"
        :current-task-id="currentTaskId"
        :note="note"
        :sending="sending"
        @update:note="emit('update:note', $event)"
        @open-task="emit('open-task', $event)"
      />

      <!-- ═══ 状态 A：已裁决（结论代码卡 + 可视化任务对齐轨道） ═══ -->
      <template v-if="item.selected">
        <section class="decision-card" :class="phaseTone">
          <div class="decision-head">
            <div class="decision-title-wrap">
              <CheckCircleIcon :size="16" class="decision-icon" />
              <strong v-if="item.editorial" class="decision-winner">最终验收结论</strong>
              <strong v-else class="decision-winner">{{ item.contract ? '负责调整' : '已采用' }}「{{ winner?.name }}」</strong>
              <span v-if="item.note && !item.contract && !item.editorial" class="decision-note-pill" :title="item.note">“{{ item.note }}”</span>
            </div>
            <button
              v-if="item.phase === 'QUEUED' && relatedOpen"
              type="button"
              class="meta-link-btn"
              @click="emit('select-version', relatedOpen.version)"
            >
              确认关联冲突
              <ArrowRightIcon :size="12" />
            </button>
            <button
              v-else-if="item.phase === 'DONE' && canOpenFile"
              type="button"
              class="meta-link-btn"
              @click="emit('open-file', item.path)"
            >
              核对文件差异
              <ArrowRightIcon :size="12" />
            </button>
          </div>

          <p v-if="item.note && (item.contract || item.editorial)" class="contract-note">{{ item.note }}</p>
          <div v-if="item.proof?.length" class="proof-list">
            <div v-for="(part, index) in item.proof" :key="index" class="proof-card">
              <div class="proof-path-row">
                <FileText v-if="/\.(md|markdown)$/i.test(part.path)" :size="12" />
                <Code v-else :size="12" />
                <span class="proof-path">{{ part.path }}</span>
              </div>
              <p class="proof-quote">{{ part.quote }}</p>
            </div>
          </div>
          <div v-if="winner?.source && !item.editorial" class="winner-code-strip">
            <span class="code-line-tag">L{{ item.line }}</span>
            <code class="code-text">{{ winner.source.trim() }}</code>
          </div>
        </section>

        <!-- 可视化任务对齐流水线 -->
        <section class="track-section" aria-label="并行任务对齐进度">
          <ul class="track-list">
            <li v-for="(option, index) in item.options" :key="option.task_id" class="track-item">
              <div class="track-row">
                <div class="track-task">
                  <span v-if="!item.contract && !item.editorial" class="letter-badge is-sm" :class="{ 'is-picked': item.selected === option.task_id }">
                    {{ optionLetter(index) }}
                  </span>
                  <div class="track-task-copy">
                    <button
                      type="button"
                      class="task-jump-link"
                      @click="emit('open-task', option.task_id)"
                    >
                      {{ option.name }}
                    </button>
                    <span v-if="item.editorial" class="track-role">
                      {{ item.editorial.leaders.includes(option.task_id) ? '先行调整' : item.editorial.writes[option.task_id]?.length ? '按结论续写' : '只读复核' }}
                    </span>
                    <span v-else class="track-role">
                      {{ item.selected === option.task_id ? (item.contract ? '负责调整' : '基准方案') : (item.contract ? '联合复核' : '自动对齐') }}
                    </span>
                  </div>
                </div>

                <!-- 3 段式可视进度轨 -->
                <div
                  class="track-meter"
                  :class="stepTone(progressMap[option.task_id]?.phase)"
                  aria-hidden="true"
                >
                  <span
                    v-for="seg in 3"
                    :key="seg"
                    class="track-seg"
                    :class="{
                      'is-filled': seg <= trackStage(progressMap[option.task_id]?.phase).filled,
                      'is-active': seg === trackStage(progressMap[option.task_id]?.phase).active && !trackStage(progressMap[option.task_id]?.phase).failed,
                      'is-failed': seg === trackStage(progressMap[option.task_id]?.phase).active && trackStage(progressMap[option.task_id]?.phase).failed,
                    }"
                  />
                </div>

                <span class="track-status" :class="stepTone(progressMap[option.task_id]?.phase)">
                  <span class="status-dot" aria-hidden="true" />
                  {{ REVIEW_STEP_LABELS[progressMap[option.task_id]?.phase || 'QUEUED'] || '等待接续' }}
                </span>
              </div>

              <p v-if="progressMap[option.task_id]?.reason" class="track-error-row" role="alert">
                <AlertTriangle :size="13" />
                <span>{{ progressMap[option.task_id]?.reason }}</span>
              </p>
            </li>
          </ul>
        </section>
      </template>

      <!-- ═══ 状态 B：待裁决（并排直视决策矩阵：高亮差异代码 + 结果/代价 + 按需原需求） ═══ -->
      <section v-else-if="!item.contract && !item.editorial" class="decision-matrix">
        <div class="option-grid" :class="{ 'is-multi': item.options.length >= 3 }">
          <article
            v-for="(option, index) in item.options"
            :key="option.task_id"
            class="option-card"
            :class="{
              'is-selected': choice === option.task_id,
              'is-selectable': item.can_review && !sending,
              'is-readonly': !item.can_review,
            }"
            :role="item.can_review ? 'button' : undefined"
            :tabindex="item.can_review && !sending ? 0 : undefined"
            :aria-pressed="item.can_review ? choice === option.task_id : undefined"
            :aria-disabled="!item.can_review || sending ? 'true' : undefined"
            @click="selectOption(option.task_id)"
            @keydown.enter.prevent="selectOption(option.task_id)"
            @keydown.space.prevent="selectOption(option.task_id)"
          >
            <!-- 顶栏：方案编号 + 任务名 + 选中圆环 -->
            <div class="option-head">
              <div class="option-head-left">
                <span class="letter-badge" :class="{ 'is-picked': choice === option.task_id }">
                  {{ optionLetter(index) }}
                </span>
                <div class="option-title-wrap">
                  <strong class="option-name">{{ option.name }}</strong>
                  <span v-if="option.task_id === currentTaskId" class="current-tag">当前任务</span>
                </div>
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

            <!-- 直视冲突行代码（自动点亮差异片段，1 秒看懂改了什么） -->
            <div v-if="option.source" class="option-code-box">
              <span class="code-line-tag">L{{ item.line }}</span>
              <pre class="code-pre"><code>{{ splitDiff(option.source).before }}<mark v-if="splitDiff(option.source).changed" class="code-diff-hl">{{ splitDiff(option.source).changed }}</mark>{{ splitDiff(option.source).after }}</code></pre>
            </div>

            <!-- 结构化结果 vs 代价（零段落文字墙） -->
            <div class="option-facts">
              <div class="fact-row is-gain">
                <span class="fact-mark" aria-hidden="true">✓</span>
                <span class="fact-text">{{ optionImpact(option) }}</span>
              </div>
              <div v-if="optionTradeoff(option)" class="fact-row is-cost">
                <span class="fact-mark" aria-hidden="true">−</span>
                <span class="fact-text">{{ optionTradeoff(option) }}</span>
              </div>
            </div>

            <!-- 底部按需展开原始需求（默认彻底隐藏长需求） -->
            <div v-if="option.requirement" class="option-foot">
              <button
                type="button"
                class="req-toggle-btn"
                :aria-expanded="Boolean(expandedReqIds[option.task_id])"
                @click.stop="toggleRequirement(option.task_id)"
              >
                <FileText :size="12" />
                <span>原始需求</span>
                <ChevronUp v-if="expandedReqIds[option.task_id]" :size="12" />
                <ChevronDown v-else :size="12" />
              </button>
              <div v-if="expandedReqIds[option.task_id]" class="req-drawer" @click.stop>
                {{ option.requirement }}
              </div>
            </div>
          </article>
        </div>

        <p v-if="!item.can_review" class="readonly-hint">
          {{ item.waiting ? '关联任务仍在运行，完成后开放确认' : '只读视图 · 等待工作区指定专家确认' }}
        </p>
      </section>
    </div>

    <!-- 极简吸底单行操作舱（零多余解释句） -->
    <footer v-if="item.can_review && !item.selected" class="sticky-confirm-bar">
      <div v-if="item.editorial" class="sticky-editorial-status" :class="{ 'is-ready': canConfirm }">
        <span class="status-dot" aria-hidden="true" />
        <span>{{ canConfirm ? '已填写结论，可发起自动续写与复核' : '请先在上方填写最终验收结论' }}</span>
      </div>
      <input
        v-else
        type="text"
        class="note-input"
        :value="note"
        maxlength="600"
        aria-label="决定理由"
        :placeholder="item.contract && !item.contract.probe ? '填写验收要求' : '补充裁决备注（选填）'"
        @input="emit('update:note', ($event.target as HTMLInputElement).value)"
      >
      <button
        type="button"
        class="confirm-primary-btn"
        :disabled="!canConfirm || sending"
        :title="!item.contract && !item.editorial && winner ? `采用「${winner.name}」并继续对齐` : ''"
        @click="emit('confirm')"
      >
        <template v-if="sending">正在确认…</template>
        <template v-else-if="item.editorial">确认并自动续写</template>
        <template v-else-if="item.contract">确认并继续开发</template>
        <template v-else-if="winner">采用方案 {{ optionLetter(winnerIndex) }} · 确认继续</template>
        <template v-else>请选择上方方案</template>
      </button>
    </footer>
  </div>
</template>

<style scoped>
.kind-chip {
  display: inline-flex;
  align-items: center;
  padding: 2px 8px;
  border-radius: 9999px;
  background: #f0f9ff;
  color: #0369a1;
  font-size: 11px;
  font-weight: 500;
}
.proof-list {
  display: flex;
  flex-direction: column;
  gap: 8px;
  margin-top: 2px;
}
.proof-card {
  padding: 10px 12px;
  border-radius: 10px;
  border: 1px solid #e2e8f0;
  background: #ffffff;
  display: flex;
  flex-direction: column;
  gap: 5px;
}
.proof-path-row {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  color: #64748b;
}
.proof-path {
  font-family: var(--font-mono);
  font-size: 11.5px;
  font-weight: 600;
  color: #475569;
}
.proof-quote {
  margin: 0;
  font-size: 13px;
  line-height: 1.6;
  color: #1e293b;
  white-space: pre-wrap;
  overflow-wrap: anywhere;
}
.sticky-editorial-status {
  flex: 1;
  min-width: 0;
  display: inline-flex;
  align-items: center;
  gap: 7px;
  font-size: 12.5px;
  color: #64748b;
}
.sticky-editorial-status .status-dot {
  background: #cbd5e1;
}
.sticky-editorial-status.is-ready {
  color: #047857;
}
.sticky-editorial-status.is-ready .status-dot {
  background: #10b981;
}
.past-decisions-card {
  border: 1px solid #e2e8f0;
  border-radius: 10px;
  background: #f8fafc;
  overflow: hidden;
}
.past-decisions-toggle {
  width: 100%;
  border: 0;
  background: transparent;
  padding: 8px 12px;
  display: flex;
  align-items: center;
  gap: 7px;
  font-size: 12px;
  font-weight: 500;
  color: #0369a1;
  cursor: pointer;
}
.past-decisions-toggle:hover { background: #f0f9ff; }
.past-chevron { margin-left: auto; color: #94a3b8; }
.past-decisions-body {
  padding: 8px 12px 10px;
  border-top: 1px solid #e2e8f0;
  background: #ffffff;
  display: flex;
  flex-direction: column;
  gap: 6px;
}
.past-decision-row {
  margin: 0;
  font-size: 12px;
  line-height: 1.55;
  color: #475569;
  display: flex;
  gap: 8px;
  overflow-wrap: anywhere;
}
.past-decision-row strong { color: #0f172a; flex-shrink: 0; }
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
  padding: 20px 24px 28px;
  display: flex;
  flex-direction: column;
  gap: 18px;
}

.review-detail-scroll > * {
  flex-shrink: 0;
}

.inline-alert {
  margin: 0;
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 9px 12px;
  border-radius: 10px;
  border: 1px solid #fecdd3;
  background: #fff1f2;
  color: #be123c;
  font-size: 12.5px;
}

/* ─── 问题抬头 ─── */
.question-header {
  display: flex;
  flex-direction: column;
  gap: 10px;
}

.question-meta-line {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 8px;
  font-size: 12px;
}

.status-pill {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 2px 9px;
  border-radius: 9999px;
  font-size: 11.5px;
  font-weight: 600;
  background: #f1f5f9;
  color: #475569;
}

.status-pill.is-amber { background: #fef3c7; color: #b45309; }
.status-pill.is-blue { background: #e0f2fe; color: #0369a1; }
.status-pill.is-emerald { background: #ecfdf5; color: #047857; }
.status-pill.is-rose { background: #ffe4e6; color: #be123c; }

.status-dot {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: currentColor;
  flex-shrink: 0;
}

.file-loc-chip {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  padding: 2px 9px;
  border-radius: 9999px;
  border: 1px solid #e2e8f0;
  background: #f8fafc;
  color: #475569;
  font-family: var(--font-mono);
  font-size: 11.5px;
}

.file-loc-chip.is-clickable {
  cursor: pointer;
  transition: border-color 150ms ease, color 150ms ease, background 150ms ease;
}

.file-loc-chip.is-clickable:hover {
  border-color: #bae6fd;
  background: #f0f9ff;
  color: #0369a1;
}

.meta-link-btn,
.next-link-btn {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  border: 0;
  background: transparent;
  padding: 3px 8px;
  border-radius: 9999px;
  font-size: 12px;
  font-weight: 500;
  color: var(--color-primary-600, #0284c7);
  cursor: pointer;
  transition: background 150ms ease;
}

.meta-link-btn:hover,
.next-link-btn:hover {
  background: #f0f9ff;
}

.next-link-btn {
  margin-left: auto;
}

.question-title {
  margin: 0;
  font-size: 17px;
  font-weight: 600;
  line-height: 1.45;
  color: var(--color-text-title, #0f172a);
  letter-spacing: -0.01em;
}

/* ─── 方案字母圆标 ─── */
.letter-badge {
  width: 24px;
  height: 24px;
  border-radius: 8px;
  background: #f1f5f9;
  color: #475569;
  font-size: 12px;
  font-weight: 700;
  display: inline-grid;
  place-items: center;
  flex-shrink: 0;
  transition: background 150ms ease, color 150ms ease;
}

.letter-badge.is-sm {
  width: 22px;
  height: 22px;
  border-radius: 7px;
  font-size: 11px;
}

.letter-badge.is-picked {
  background: var(--color-primary-600, #0284c7);
  color: #ffffff;
}

/* ─── 待裁决双列决策矩阵 ─── */
.decision-matrix {
  display: flex;
  flex-direction: column;
  gap: 12px;
}

.option-grid {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  align-items: start;
  gap: 14px;
}

.option-grid.is-multi {
  grid-template-columns: repeat(auto-fit, minmax(230px, 1fr));
}

@media (max-width: 680px) {
  .option-grid {
    grid-template-columns: 1fr;
  }
}

.option-card {
  display: flex;
  flex-direction: column;
  gap: 12px;
  padding: 16px;
  border-radius: 14px;
  border: 1.5px solid #e2e8f0;
  background: #ffffff;
  transition: border-color 150ms ease, box-shadow 150ms ease, background 150ms ease;
}

.option-card.is-selectable {
  cursor: pointer;
}

.option-card.is-selectable:hover {
  border-color: #cbd5e1;
  box-shadow: 0 4px 14px -6px rgba(15, 23, 42, 0.1);
}

.option-card:focus-visible {
  outline: 2px solid #38bdf8;
  outline-offset: 2px;
}

.option-card.is-selected {
  border-color: var(--color-primary-600, #0284c7);
  background: #f8fcff;
  box-shadow: 0 6px 20px -10px rgba(2, 132, 199, 0.25);
}

.option-card.is-readonly {
  background: #fbfcfe;
}

.option-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
}

.option-head-left {
  display: flex;
  align-items: center;
  gap: 9px;
  min-width: 0;
}

.option-title-wrap {
  display: flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
  flex-wrap: wrap;
}

.option-name {
  font-size: 14px;
  font-weight: 600;
  color: var(--color-text-title, #0f172a);
  line-height: 1.35;
  overflow-wrap: anywhere;
}

.current-tag {
  padding: 1px 6px;
  border-radius: 9999px;
  background: #f0f9ff;
  color: #0369a1;
  font-size: 10.5px;
  font-weight: 600;
  flex-shrink: 0;
}

.option-check-ring {
  width: 20px;
  height: 20px;
  border-radius: 50%;
  border: 1.5px solid #cbd5e1;
  background: #ffffff;
  display: inline-grid;
  place-items: center;
  flex-shrink: 0;
  transition: all 150ms ease;
}

.option-check-ring.is-checked {
  border-color: var(--color-primary-600, #0284c7);
  background: var(--color-primary-600, #0284c7);
  color: #ffffff;
}

/* ─── 直视冲突代码差异条 ─── */
.option-code-box {
  display: flex;
  align-items: flex-start;
  gap: 8px;
  padding: 9px 11px;
  border-radius: 10px;
  border: 1px solid #e2e8f0;
  background: #f8fafc;
}

.option-card.is-selected .option-code-box {
  background: #ffffff;
  border-color: #bae6fd;
}

.code-line-tag {
  font-family: var(--font-mono);
  font-size: 10.5px;
  font-weight: 600;
  color: #94a3b8;
  padding-top: 2px;
  flex-shrink: 0;
  user-select: none;
}

.code-pre {
  margin: 0;
  flex: 1;
  min-width: 0;
  font-family: var(--font-mono);
  font-size: 12px;
  line-height: 1.55;
  color: #334155;
  white-space: pre-wrap;
  word-break: break-word;
  max-height: 96px;
  overflow-y: auto;
}

.code-diff-hl {
  background: #e0f2fe;
  color: #0369a1;
  border-radius: 3px;
  padding: 0 2px;
  font-weight: 600;
}

/* ─── 结果 vs 代价 ─── */
.option-facts {
  display: flex;
  flex-direction: column;
  gap: 7px;
  flex: 1;
}

.fact-row {
  display: flex;
  align-items: flex-start;
  gap: 7px;
  font-size: 13px;
  line-height: 1.5;
}

.fact-mark {
  width: 16px;
  height: 16px;
  border-radius: 50%;
  display: inline-grid;
  place-items: center;
  font-size: 11px;
  font-weight: 700;
  margin-top: 2px;
  flex-shrink: 0;
}

.fact-row.is-gain .fact-mark {
  background: #ecfdf5;
  color: #059669;
}

.fact-row.is-gain .fact-text {
  color: #1e293b;
}

.fact-row.is-cost {
  font-size: 12.5px;
}

.fact-row.is-cost .fact-mark {
  background: #fef3c7;
  color: #b45309;
}

.fact-row.is-cost .fact-text {
  color: #64748b;
}

/* ─── 按需展开原始需求 ─── */
.option-foot {
  padding-top: 10px;
  border-top: 1px solid #f1f5f9;
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.req-toggle-btn {
  align-self: flex-start;
  display: inline-flex;
  align-items: center;
  gap: 5px;
  border: 0;
  background: transparent;
  padding: 2px 4px;
  border-radius: 6px;
  color: #64748b;
  font-size: 11.5px;
  font-weight: 500;
  cursor: pointer;
  transition: color 150ms ease, background 150ms ease;
}

.req-toggle-btn:hover {
  color: #0f172a;
  background: #f1f5f9;
}

.req-drawer {
  padding: 9px 11px;
  border-radius: 8px;
  background: #f8fafc;
  color: #475569;
  font-size: 12px;
  line-height: 1.6;
  white-space: pre-wrap;
  word-break: break-word;
  max-height: 150px;
  overflow-y: auto;
}

.readonly-hint {
  margin: 2px 0 0;
  font-size: 12px;
  color: #64748b;
}

/* ─── 决策后结论卡片 ─── */
.decision-card {
  padding: 14px 16px;
  border-radius: 14px;
  border: 1px solid #e2e8f0;
  background: #f8fafc;
  display: flex;
  flex-direction: column;
  gap: 10px;
}

.decision-card.is-emerald {
  border-color: #d1fae5;
  background: #f6fef9;
}

.decision-card.is-blue {
  border-color: #dbeafe;
  background: #f8fbff;
}

.decision-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  flex-wrap: wrap;
}

.decision-title-wrap {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
  flex-wrap: wrap;
}

.decision-icon {
  color: #059669;
  flex-shrink: 0;
}

.decision-card.is-blue .decision-icon {
  color: #0284c7;
}

.decision-winner {
  font-size: 14px;
  font-weight: 600;
  color: var(--color-text-title, #0f172a);
}

.contract-note { margin: 6px 0 0; color: #475569; font-size: 13px; line-height: 1.65; overflow-wrap: anywhere; }
.decision-note-pill {
  font-size: 12px;
  color: #64748b;
  max-width: 320px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.winner-code-strip {
  display: flex;
  align-items: flex-start;
  gap: 8px;
  padding: 8px 10px;
  border-radius: 8px;
  border: 1px solid #e2e8f0;
  background: #ffffff;
}

.code-text {
  font-family: var(--font-mono);
  font-size: 12px;
  line-height: 1.5;
  color: #1e293b;
  white-space: pre-wrap;
  word-break: break-word;
}

/* ─── 可视化对齐轨道 ─── */
.track-section {
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.track-list {
  list-style: none;
  margin: 0;
  padding: 0;
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.track-item {
  border: 1px solid #e2e8f0;
  border-radius: 12px;
  background: #ffffff;
  overflow: hidden;
}

.track-row {
  display: grid;
  grid-template-columns: minmax(0, 1fr) 168px 116px;
  align-items: center;
  gap: 14px;
  padding: 12px 14px;
}

@media (max-width: 640px) {
  .track-row {
    grid-template-columns: minmax(0, 1fr) auto;
  }
  .track-meter {
    display: none;
  }
}

.track-task {
  display: flex;
  align-items: center;
  gap: 9px;
  min-width: 0;
}

.track-task-copy {
  display: flex;
  flex-direction: column;
  gap: 1px;
  min-width: 0;
}

.task-jump-link {
  border: 0;
  background: transparent;
  padding: 0;
  text-align: left;
  font-size: 13px;
  font-weight: 600;
  color: var(--color-text-title, #0f172a);
  cursor: pointer;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.task-jump-link:hover {
  color: var(--color-primary-600, #0284c7);
}

.track-role {
  font-size: 11px;
  color: #64748b;
}

.track-meter {
  display: grid;
  grid-template-columns: repeat(3, 1fr);
  gap: 4px;
}

.track-seg {
  height: 5px;
  border-radius: 9999px;
  background: #e2e8f0;
  transition: background 200ms ease;
}

.track-meter.is-emerald .track-seg.is-filled { background: #10b981; }
.track-meter.is-blue .track-seg.is-filled { background: #0284c7; }
.track-meter.is-blue .track-seg.is-active {
  background: linear-gradient(90deg, #0284c7 0%, #38bdf8 50%, #0284c7 100%);
  background-size: 200% 100%;
  animation: track-shimmer 1.6s linear infinite;
}
.track-meter.is-amber .track-seg.is-filled { background: #d97706; }
.track-meter.is-amber .track-seg.is-active { background: #f59e0b; }
.track-meter.is-rose .track-seg.is-filled { background: #94a3b8; }
.track-meter.is-rose .track-seg.is-failed { background: #e11d48; }

@keyframes track-shimmer {
  from { background-position: 200% 0; }
  to { background-position: 0 0; }
}

.track-status {
  display: inline-flex;
  align-items: center;
  justify-content: flex-end;
  gap: 6px;
  font-size: 12px;
  font-weight: 500;
  white-space: nowrap;
}

.track-status.is-emerald { color: #047857; }
.track-status.is-blue { color: #0284c7; }
.track-status.is-amber { color: #b45309; }
.track-status.is-rose { color: #be123c; }

.track-error-row {
  margin: 0;
  padding: 8px 14px;
  border-top: 1px solid #ffe4e6;
  background: #fff1f2;
  color: #be123c;
  font-size: 12px;
  display: flex;
  align-items: center;
  gap: 7px;
}

/* ─── 吸底极简确认舱 ─── */
.sticky-confirm-bar {
  flex-shrink: 0;
  padding: 12px 24px 14px;
  border-top: 1px solid #e2e8f0;
  background: #ffffff;
  display: flex;
  align-items: center;
  gap: 10px;
}

.note-input {
  flex: 1;
  min-width: 0;
  height: 36px;
  padding: 0 13px;
  border-radius: 9999px;
  border: 1px solid #e2e8f0;
  background: #f8fafc;
  font-size: 12.5px;
  color: var(--color-text-title, #0f172a);
  outline: none;
  transition: border-color 150ms ease, background 150ms ease, box-shadow 150ms ease;
}

.note-input:focus {
  background: #ffffff;
  border-color: var(--color-primary-500, #0ea5e9);
  box-shadow: 0 0 0 3px rgba(14, 165, 233, 0.12);
}

.note-input::placeholder {
  color: #94a3b8;
}

.confirm-primary-btn {
  height: 36px;
  padding: 0 20px;
  border: 0;
  border-radius: 9999px;
  background: var(--color-primary-600, #0284c7);
  color: #ffffff;
  font-size: 13px;
  font-weight: 600;
  cursor: pointer;
  white-space: nowrap;
  flex-shrink: 0;
  box-shadow: 0 2px 6px rgba(2, 132, 199, 0.24);
  transition: background 150ms ease, transform 150ms ease;
}

.confirm-primary-btn:hover:enabled {
  background: var(--color-primary-700, #0369a1);
  transform: translateY(-1px);
}

.confirm-primary-btn:disabled {
  background: #e2e8f0;
  color: #94a3b8;
  box-shadow: none;
  cursor: not-allowed;
}

@media (prefers-reduced-motion: reduce) {
  .track-meter.is-blue .track-seg.is-active {
    animation: none;
  }
}
</style>
