<script setup lang="ts">
import { computed, shallowRef, watch } from 'vue'
import {
  CheckIcon,
  ChevronDown,
  ChevronUp,
  ExternalLink,
  FileText,
  PencilLine,
  X,
} from '@/components/icons'
import type { ExpertReview } from '@/types/collaboration'

type Editorial = NonNullable<ExpertReview['editorial']>

const props = defineProps<{
  item: ExpertReview
  editorial: Editorial
  currentTaskId?: string
  note: string
  sending?: boolean
}>()

const emit = defineEmits<{
  'update:note': [value: string]
  'open-task': [taskId: string]
}>()

const expandedReqIds = shallowRef<Record<string, boolean>>({})

watch(() => props.item.version, () => {
  expandedReqIds.value = {}
})

const kindLabel = computed(() => {
  switch (props.editorial.kind) {
    case 'sentence':
      return '候选表述对比'
    case 'mixed':
      return '代码与文档表述对照'
    default:
      return '各章节相关表述'
  }
})

const quotedOptions = computed(() => props.item.options.filter(opt => Boolean(opt.source?.trim())))
const reviewerOptions = computed(() => props.item.options.filter(opt => !opt.source?.trim()))

function taskRole(taskId: string): { label: string; tone: 'leader' | 'writer' | 'reader' } {
  if (props.editorial.leaders.includes(taskId)) {
    return { label: '先行调整', tone: 'leader' }
  }
  if (props.editorial.writes[taskId]?.length) {
    return { label: '按结论续写', tone: 'writer' }
  }
  return { label: '只读复核', tone: 'reader' }
}

const writerCount = computed(() =>
  props.item.options.filter(opt => props.editorial.leaders.includes(opt.task_id) || props.editorial.writes[opt.task_id]?.length).length,
)

const readerCount = computed(() => props.item.options.length - writerCount.value)

/**
 * 同段多版本场景下提取公共前后缀，精准高亮不同表述之间的关键分歧片段
 * （例如「6小时」/「4小时」/「8小时」），让专家一扫即懂核心差异。
 */
const diffBounds = computed(() => {
  if (props.editorial.kind !== 'sentence') return { prefixLen: 0, suffixLen: 0 }
  const sources = quotedOptions.value.map(opt => opt.source.trim())
  if (sources.length < 2) return { prefixLen: 0, suffixLen: 0 }
  const first = sources[0]!
  const minLen = Math.min(...sources.map(s => s.length))
  let prefixLen = 0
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
  // 公共前后缀太短时不高亮，避免整段反白带来视觉噪声
  if (prefixLen + suffixLen < 4) return { prefixLen: 0, suffixLen: 0 }
  // 若英文字母或数字被切在词中间，稍微回退到边界
  while (prefixLen > 0 && /[A-Za-z0-9]/.test(first[prefixLen - 1]!) && /[A-Za-z0-9]/.test(first[prefixLen] || '')) {
    prefixLen--
  }
  return { prefixLen, suffixLen }
})

function splitPassage(source: string): { before: string; changed: string; after: string } {
  const trimmed = source.trim()
  const { prefixLen, suffixLen } = diffBounds.value
  if (!trimmed || (prefixLen === 0 && suffixLen === 0)) {
    return { before: trimmed, changed: '', after: '' }
  }
  const end = trimmed.length - suffixLen
  if (end <= prefixLen || (end - prefixLen) > trimmed.length * 0.65) {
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

function isAppliedToNote(source: string): boolean {
  const snippet = source.slice(0, 600).trim()
  return Boolean(snippet && props.note.trim() === snippet)
}

function applyPassage(source: string) {
  if (!props.item.can_review || props.sending) return
  emit('update:note', source.slice(0, 600))
}

function toggleRequirement(taskId: string) {
  expandedReqIds.value = {
    ...expandedReqIds.value,
    [taskId]: !expandedReqIds.value[taskId],
  }
}

function matchPassageLine(source: string): number | null {
  const trimmed = source.trim()
  if (!trimmed || !props.editorial.passages?.length) return null
  const hit = props.editorial.passages.find(p => p.quote.trim() === trimmed || trimmed.includes(p.quote.trim()))
  return hit ? hit.line : null
}
</script>

<template>
  <section class="editorial-shell">
    <!-- 板块一：各任务原文表述对照（纯净白卡 + 差异高亮，零左侧粗色条） -->
    <div v-if="quotedOptions.length" class="passages-block">
      <div class="section-bar">
        <span class="section-title">{{ kindLabel }}</span>
        <span class="section-meta">{{ quotedOptions.length }} 个版本</span>
      </div>

      <div class="passage-list">
        <article
          v-for="(option, index) in quotedOptions"
          :key="option.task_id"
          class="passage-card"
          :class="{ 'is-applied': isAppliedToNote(option.source) }"
        >
          <div class="passage-head">
            <div class="passage-task-meta">
              <span class="passage-letter" :class="{ 'is-applied': isAppliedToNote(option.source) }">
                {{ optionLetter(index) }}
              </span>
              <button
                type="button"
                class="passage-task-name"
                @click="emit('open-task', option.task_id)"
              >
                <span>{{ option.name }}</span>
                <ExternalLink :size="11" class="jump-icon" />
              </button>
              <span v-if="option.task_id === currentTaskId" class="meta-pill is-current">当前任务</span>
              <span class="meta-pill" :class="`is-${taskRole(option.task_id).tone}`">
                {{ taskRole(option.task_id).label }}
              </span>
              <span v-if="editorial.kind !== 'sentence' && matchPassageLine(option.source)" class="line-pill">
                L{{ matchPassageLine(option.source) }}
              </span>
            </div>

            <div class="passage-actions">
              <button
                v-if="option.requirement"
                type="button"
                class="req-toggle-btn"
                :aria-expanded="Boolean(expandedReqIds[option.task_id])"
                @click="toggleRequirement(option.task_id)"
              >
                <span>原需求</span>
                <ChevronUp v-if="expandedReqIds[option.task_id]" :size="12" />
                <ChevronDown v-else :size="12" />
              </button>
              <button
                v-if="item.can_review && editorial.kind === 'sentence'"
                type="button"
                class="use-passage-btn"
                :class="{ 'is-active': isAppliedToNote(option.source) }"
                :disabled="sending"
                @click="applyPassage(option.source)"
              >
                <CheckIcon v-if="isAppliedToNote(option.source)" :size="12" />
                <span>{{ isAppliedToNote(option.source) ? '已填入结论' : '用这句修改' }}</span>
              </button>
            </div>
          </div>

          <div class="passage-quote-box">
            <p class="passage-quote">
              {{ splitPassage(option.source).before }}<mark
                v-if="splitPassage(option.source).changed"
                class="passage-diff-hl"
              >{{ splitPassage(option.source).changed }}</mark>{{ splitPassage(option.source).after }}
            </p>
          </div>

          <div v-if="option.requirement && expandedReqIds[option.task_id]" class="req-drawer">
            <span class="req-drawer-tag"><FileText :size="11" />原始需求</span>
            <span>{{ option.requirement }}</span>
          </div>
        </article>
      </div>
    </div>

    <!-- 仅参与只读复核的任务：柔和单行 chips 归拢，不占大块卡片空间 -->
    <div v-if="reviewerOptions.length" class="reviewers-strip">
      <span class="reviewers-label">参与复核</span>
      <div class="reviewers-chips">
        <button
          v-for="option in reviewerOptions"
          :key="option.task_id"
          type="button"
          class="reviewer-chip"
          @click="emit('open-task', option.task_id)"
        >
          <span>{{ option.name }}</span>
          <ExternalLink :size="10" />
        </button>
      </div>
    </div>

    <!-- 板块二：最终验收结论撰写卡（统一柔和聚焦光晕 + 实时字数 + 角色执行摘要） -->
    <div v-if="item.can_review" class="verdict-card">
      <div class="verdict-head">
        <label class="verdict-label" :for="`editorial-verdict-${item.version}`">
          <PencilLine :size="14" class="verdict-icon" />
          <span>最终验收结论</span>
          <span class="required-pill">必填</span>
        </label>
        <div class="verdict-tools">
          <button
            v-if="note.length > 0 && !sending"
            type="button"
            class="clear-note-btn"
            @click="emit('update:note', '')"
          >
            <X :size="12" />
            <span>清空</span>
          </button>
          <span class="char-counter" :class="{ 'is-near-limit': note.length > 540 }">
            {{ note.length }} / 600
          </span>
        </div>
      </div>

      <textarea
        :id="`editorial-verdict-${item.version}`"
        class="verdict-textarea"
        :value="note"
        maxlength="600"
        :disabled="sending"
        rows="2"
        placeholder="写下最终统一规则或采用表述，相关任务将按此自动续写并复核"
        @input="emit('update:note', ($event.target as HTMLTextAreaElement).value)"
      />

      <div class="verdict-foot">
        <span class="verdict-scope-hint">
          确认后自动续写 {{ writerCount }} 项任务<template v-if="readerCount > 0">，其余 {{ readerCount }} 项只读复核</template>
        </span>
      </div>
    </div>

    <p v-else class="readonly-banner">
      {{ item.waiting ? '关联任务仍在运行，完成后开放确认' : '只读视图 · 等待工作区专家确认最终结论' }}
    </p>
  </section>
</template>

<style scoped>
.editorial-shell {
  display: flex;
  flex-direction: column;
  gap: 14px;
}

.passages-block {
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.section-bar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}

.section-title {
  font-size: 12.5px;
  font-weight: 600;
  color: #334155;
}

.section-meta {
  font-size: 11.5px;
  color: #94a3b8;
}

.passage-list {
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.passage-card {
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding: 11px 14px;
  border-radius: 12px;
  border: 1px solid #e2e8f0;
  background: #ffffff;
  transition: border-color 150ms ease, background 150ms ease, box-shadow 150ms ease;
}

.passage-card:hover {
  border-color: #cbd5e1;
  box-shadow: 0 3px 10px -6px rgba(15, 23, 42, 0.08);
}

.passage-card.is-applied {
  border-color: #7dd3fc;
  background: #f8fcff;
  box-shadow: 0 4px 14px -8px rgba(2, 132, 199, 0.22);
}

.passage-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  flex-wrap: wrap;
}

.passage-task-meta {
  display: flex;
  align-items: center;
  gap: 7px;
  min-width: 0;
  flex-wrap: wrap;
}

.passage-letter {
  width: 22px;
  height: 22px;
  border-radius: 7px;
  background: #f1f5f9;
  color: #475569;
  font-size: 11px;
  font-weight: 700;
  display: inline-grid;
  place-items: center;
  flex-shrink: 0;
  transition: background 150ms ease, color 150ms ease;
}

.passage-letter.is-applied {
  background: var(--color-primary-600, #0284c7);
  color: #ffffff;
}

.passage-task-name {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  border: 0;
  background: transparent;
  padding: 0;
  font-size: 13.5px;
  font-weight: 600;
  color: var(--color-text-title, #0f172a);
  cursor: pointer;
  text-align: left;
  transition: color 150ms ease;
}

.passage-task-name:hover {
  color: var(--color-primary-600, #0284c7);
}

.jump-icon {
  color: #94a3b8;
  opacity: 0;
  transition: opacity 150ms ease;
}

.passage-task-name:hover .jump-icon {
  opacity: 1;
  color: var(--color-primary-600, #0284c7);
}

.meta-pill {
  padding: 1px 7px;
  border-radius: 9999px;
  font-size: 10.5px;
  font-weight: 600;
  background: #f1f5f9;
  color: #64748b;
  flex-shrink: 0;
}

.meta-pill.is-current,
.meta-pill.is-leader {
  background: #f0f9ff;
  color: #0369a1;
}

.meta-pill.is-writer {
  background: #f1f5f9;
  color: #475569;
}

.line-pill {
  padding: 1px 6px;
  border-radius: 6px;
  background: #f8fafc;
  border: 1px solid #e2e8f0;
  color: #64748b;
  font-family: var(--font-mono);
  font-size: 10.5px;
  font-weight: 500;
}

.use-passage-btn {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  height: 26px;
  padding: 0 11px;
  border-radius: 9999px;
  border: 1px solid #e2e8f0;
  background: #ffffff;
  color: #475569;
  font-size: 11.5px;
  font-weight: 500;
  cursor: pointer;
  flex-shrink: 0;
  transition: border-color 150ms ease, background 150ms ease, color 150ms ease;
}

.use-passage-btn:hover:enabled {
  border-color: #7dd3fc;
  background: #f0f9ff;
  color: #0369a1;
}

.use-passage-btn.is-active {
  border-color: #bae6fd;
  background: #e0f2fe;
  color: #0369a1;
  font-weight: 600;
}

.use-passage-btn:disabled {
  opacity: 0.45;
  cursor: not-allowed;
}

.passage-actions {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  flex-shrink: 0;
}

.passage-quote-box {
  padding: 9px 12px;
  border-radius: 9px;
  background: #f8fafc;
  border: 1px solid #edf2f7;
}

.passage-card.is-applied .passage-quote-box {
  background: #ffffff;
  border-color: #e0f2fe;
}

.passage-quote {
  margin: 0;
  font-size: 13.5px;
  line-height: 1.6;
  color: #1e293b;
  white-space: pre-wrap;
  overflow-wrap: anywhere;
}

.passage-diff-hl {
  background: #e0f2fe;
  color: #0369a1;
  border-radius: 4px;
  padding: 1px 4px;
  margin: 0 1px;
  font-weight: 600;
}

.req-toggle-btn {
  display: inline-flex;
  align-items: center;
  gap: 3px;
  height: 26px;
  border: 0;
  background: transparent;
  padding: 0 7px;
  border-radius: 9999px;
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
  display: flex;
  align-items: baseline;
  gap: 8px;
  padding: 8px 11px;
  border-radius: 8px;
  background: #f8fafc;
  border: 1px solid #eef2f6;
  color: #475569;
  font-size: 12px;
  line-height: 1.55;
  white-space: pre-wrap;
  word-break: break-word;
}

.req-drawer-tag {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  font-size: 11px;
  font-weight: 600;
  color: #64748b;
  flex-shrink: 0;
}

/* ─── 只读复核任务行 ─── */
.reviewers-strip {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 8px;
  padding: 9px 12px;
  border-radius: 10px;
  background: #f8fafc;
  border: 1px solid #eef2f6;
}

.reviewers-label {
  font-size: 11.5px;
  font-weight: 600;
  color: #64748b;
  flex-shrink: 0;
}

.reviewers-chips {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 6px;
}

.reviewer-chip {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  padding: 3px 9px;
  border-radius: 9999px;
  border: 1px solid #e2e8f0;
  background: #ffffff;
  color: #475569;
  font-size: 11.5px;
  cursor: pointer;
  transition: border-color 150ms ease, color 150ms ease;
}

.reviewer-chip:hover {
  border-color: #bae6fd;
  color: #0369a1;
}

/* ─── 最终验收结论撰写卡 ─── */
.verdict-card {
  border-radius: 12px;
  border: 1px solid #dbe4ee;
  background: #ffffff;
  overflow: hidden;
  transition: border-color 150ms ease, box-shadow 150ms ease;
}

.verdict-card:focus-within {
  border-color: var(--color-primary-500, #0ea5e9);
  box-shadow: 0 0 0 3px rgba(14, 165, 233, 0.12);
}

.verdict-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding: 10px 14px;
  background: #f8fafc;
  border-bottom: 1px solid #edf2f7;
}

.verdict-label {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  font-size: 12.5px;
  font-weight: 600;
  color: var(--color-text-title, #0f172a);
  cursor: pointer;
}

.verdict-icon {
  color: var(--color-primary-600, #0284c7);
}

.required-pill {
  padding: 1px 6px;
  border-radius: 9999px;
  background: #fef3c7;
  color: #b45309;
  font-size: 10px;
  font-weight: 600;
}

.verdict-tools {
  display: inline-flex;
  align-items: center;
  gap: 8px;
}

.clear-note-btn {
  display: inline-flex;
  align-items: center;
  gap: 3px;
  border: 0;
  background: transparent;
  padding: 2px 6px;
  border-radius: 6px;
  font-size: 11.5px;
  color: #64748b;
  cursor: pointer;
  transition: background 150ms ease, color 150ms ease;
}

.clear-note-btn:hover {
  background: #eef2f6;
  color: #0f172a;
}

.char-counter {
  font-size: 11px;
  color: #94a3b8;
  font-variant-numeric: tabular-nums;
}

.char-counter.is-near-limit {
  color: #d97706;
  font-weight: 600;
}

.verdict-textarea {
  display: block;
  width: 100%;
  box-sizing: border-box;
  border: 0;
  outline: none;
  resize: vertical;
  min-height: 66px;
  padding: 11px 14px;
  background: #ffffff;
  font-family: inherit;
  font-size: 13.5px;
  line-height: 1.6;
  color: var(--color-text-title, #0f172a);
}

.verdict-textarea::placeholder {
  color: #94a3b8;
}

.verdict-textarea:disabled {
  background: #f8fafc;
  color: #94a3b8;
}

.verdict-foot {
  padding: 7px 14px;
  border-top: 1px solid #f1f5f9;
  background: #fbfdff;
}

.verdict-scope-hint {
  font-size: 11.5px;
  color: #64748b;
}

.readonly-banner {
  margin: 0;
  padding: 10px 14px;
  border-radius: 10px;
  border: 1px solid #e2e8f0;
  background: #f8fafc;
  font-size: 12.5px;
  color: #64748b;
}
</style>
