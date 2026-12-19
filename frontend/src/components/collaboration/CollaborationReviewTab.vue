<script setup lang="ts">
import { computed, shallowRef, watch } from 'vue'
import {
  ArrowRightIcon,
  CheckCircleIcon,
  ChevronDown,
  ChevronUp,
  RefreshCw,
  Search,
  ShieldCheck,
} from '@/components/icons'
import {
  REVIEW_PHASE_LABELS,
  reviewPhaseGroup,
  useExpertReviewCenter,
} from '@/composables/collaboration/useExpertReviewCenter'
import type { JointAssessment, ReviewEntry } from '@/types/collaboration'
import { jointCheckSummary } from '@/composables/collaboration/jointChecks'
import ExpertReviewDetail from './ExpertReviewDetail.vue'

const props = defineProps<{
  mode: 'task' | 'workspace'
  workspaceId: string
  taskId: string
  activeVersion: string
  joint?: JointAssessment | null
  jointLabel?: string
  canReceiveReviewed?: boolean
  canRework?: boolean
  busy?: boolean
}>()

const emit = defineEmits<{
  'update:activeVersion': [version: string]
  'open-file': [path: string]
  'open-task': [taskId: string]
  'switch-workspace-tab': []
  'receive-reviewed': []
  rework: []
  decided: []
}>()

const tabs = ['待确认', '跟进中', '已结束'] as const
const wsGroupTab = shallowRef<0 | 1 | 2>(0)
const query = shallowRef('')
const checksOpen = shallowRef(false)

const center = useExpertReviewCenter({
  workspaceId: () => props.workspaceId,
  taskId: () => props.taskId,
  activeVersion: () => props.activeVersion,
  onDecided: () => emit('decided'),
})

const groupCounts = computed(() => [
  center.entries.value.filter(row => reviewPhaseGroup(row.phase) === 0).length,
  center.entries.value.filter(row => reviewPhaseGroup(row.phase) === 1).length,
  center.entries.value.filter(row => reviewPhaseGroup(row.phase) === 2).length,
])

const filteredWorkspaceEntries = computed(() => {
  const q = query.value.trim().toLowerCase()
  return center.entries.value.filter((row) => {
    if (reviewPhaseGroup(row.phase) !== wsGroupTab.value) return false
    if (!q) return true
    return [row.question, row.path, ...Object.values(row.tasks)]
      .join(' ')
      .toLowerCase()
      .includes(q)
  })
})

const taskEntries = computed(() => center.taskEntries.value)

const checksSummary = computed(() => jointCheckSummary(props.joint?.checks || []))
const visibleDetail = computed(() => filteredWorkspaceEntries.value.some(row => row.version === props.activeVersion)
  ? center.item.value : undefined)

const showJointClosure = computed(() => {
  if (props.mode !== 'task' || !props.joint) return false
  return Boolean(props.canReceiveReviewed || props.canRework || (props.joint.status !== 'verified' && !center.item.value))
})

const checkNameMap: Record<string, string> = {
  owner_probe: '独立行为对比',
  joint_probe: '联合行为对比',
  base: '基线构建',
  owner: '独立版本',
  frozen: '原有测试',
  joint: '联合版本',
  reverse: '反向组合',
}

function checkLabel(raw: string): string {
  return checkNameMap[raw] || (raw.startsWith('protected') ? '受保护检查' : '移除单个任务')
}

function checkStatusText(check: JointAssessment['checks'][number]): string {
  if (check.changes !== undefined) return `${check.changes} / ${check.count} 项变化`
  if (check.status === 'syntax_checked') return `${check.count} 项语法通过`
  if (check.status === 'passed') return `${check.count} 项通过`
  if (check.status === 'failed') return '未通过'
  return '缺少判据'
}

function shortFile(path: string): string {
  return path.split('/').pop() || path
}

function selectEntry(row?: ReviewEntry) {
  if (center.sending.value) return
  emit('update:activeVersion', row?.version || '')
}

function jumpToReview(version: string) {
  const row = center.entries.value.find(entry => entry.version === version)
  if (!row || center.sending.value) return
  query.value = ''
  if (props.mode === 'task' && !taskEntries.value.includes(row)) emit('switch-workspace-tab')
  wsGroupTab.value = reviewPhaseGroup(row.phase)
  selectEntry(row)
}

function selectGroupTab(index: 0 | 1 | 2) {
  if (center.sending.value) return
  wsGroupTab.value = index
  query.value = ''
  selectEntry(filteredWorkspaceEntries.value[0])
}

function filterQueue(event: Event) {
  query.value = (event.target as HTMLInputElement).value
  if (!filteredWorkspaceEntries.value.some(row => row.version === props.activeVersion)) {
    selectEntry(filteredWorkspaceEntries.value[0])
  }
}

watch(
  () => [props.mode, props.activeVersion, center.entries.value, props.taskId] as const,
  ([mode, version, rows]) => {
    const matched = center.activeEntry.value
    // A link to a missing version must never silently select another decision.
    if (!rows.length || (version && !matched)) return
    if (mode === 'workspace') {
      if (matched) {
        wsGroupTab.value = reviewPhaseGroup(matched.phase)
      } else if (filteredWorkspaceEntries.value.length) {
        selectEntry(filteredWorkspaceEntries.value[0])
      }
      return
    }
    // 本任务模式：如果当前选中项不属于本任务，自动回切到本任务首个待确认项
    const belongs = matched && (matched.anchor === props.taskId || props.taskId in matched.tasks)
    if (!belongs && taskEntries.value.length) {
      const preferred = taskEntries.value.find(row => row.phase === 'OPEN') || taskEntries.value[0]!
      emit('update:activeVersion', preferred.version)
    }
  },
  { immediate: true },
)
</script>

<template>
  <!-- ═══ Tab 模式 A：全区验收（全工作区双栏透视） ═══ -->
  <div v-if="mode === 'workspace'" class="workspace-review-layout">
    <aside class="workspace-review-sidebar" aria-label="全工作区验收列表">
      <div class="sidebar-top-row">
        <div class="group-tabs" role="tablist" aria-label="验收状态">
          <button
            v-for="(title, index) in tabs"
            :key="title"
            type="button"
            role="tab"
            class="group-tab-btn"
            :class="{ 'is-active': wsGroupTab === index }"
            :aria-selected="wsGroupTab === index"
            @click="selectGroupTab(index as 0 | 1 | 2)"
          >
            <span>{{ title }}</span>
            <span class="group-count">{{ groupCounts[index] }}</span>
          </button>
        </div>
        <button
          type="button"
          class="refresh-icon-btn"
          aria-label="刷新验收列表"
          :disabled="center.sending.value"
          @click="center.refresh()"
        >
          <RefreshCw :size="14" />
        </button>
      </div>

      <label class="sidebar-search">
        <Search :size="13" />
        <input
          :value="query"
          @input="filterQueue"
          :disabled="center.sending.value"
          type="search"
          class="sidebar-search-input"
          placeholder="搜索问题、文件或任务"
          aria-label="搜索问题或任务"
        >
      </label>

      <div class="sidebar-queue">
        <button
          v-for="row in filteredWorkspaceEntries"
          :key="row.version"
          type="button"
          class="queue-row"
          :class="{ 'is-active': activeVersion === row.version }"
          :aria-current="activeVersion === row.version ? 'true' : undefined"
          @click="selectEntry(row)"
        >
          <span class="queue-question">{{ row.question }}</span>
          <span class="queue-meta">
            <span class="queue-file">{{ shortFile(row.path) }}:{{ row.line }}</span>
            <span v-if="row.mine && row.phase === 'OPEN'" class="queue-mine-hint">待我确认</span>
            <span v-else class="queue-phase-hint">{{ REVIEW_PHASE_LABELS[row.phase] }}</span>
          </span>
        </button>
        <p v-if="!center.loadingList.value && !filteredWorkspaceEntries.length" class="queue-empty">
          {{ query ? '没有匹配的问题' : '该分类下暂无记录' }}
        </p>
      </div>
    </aside>

    <div class="workspace-review-main">
      <ExpertReviewDetail
        v-if="visibleDetail"
        :item="visibleDetail"
        :current-task-id="taskId"
        :choice="center.choice.value"
        :note="center.note.value"
        :sending="center.sending.value"
        :can-confirm="center.canConfirm.value"
        :error="center.error.value"
        :related-open="center.relatedOpenEntry.value"
        :next-mine="center.nextMineEntry.value"
        :can-open-file="visibleDetail.options.some(opt => opt.task_id === taskId)"
        @update:choice="center.choice.value = $event"
        @update:note="center.note.value = $event"
        @confirm="center.confirm()"
        @select-version="jumpToReview"
        @open-file="emit('open-file', $event)"
        @open-task="emit('open-task', $event)"
      />
      <div v-else class="empty-detail">
        <p class="empty-detail-text">
          {{ center.error.value || (center.loadingList.value || center.loadingDetail.value ? '正在读取验收记录…' : '暂无需要处理的验收事项') }}
        </p>
      </div>
    </div>
  </div>

  <!-- ═══ Tab 模式 B：本任务冲突验收（聚焦单任务 + 联合门禁闭环） ═══ -->
  <div v-else class="task-review-layout">
    <!-- 同任务多处关联冲突轻导航 -->
    <div v-if="taskEntries.length > 1" class="task-conflict-strip">
      <div class="conflict-pills">
        <button
          v-for="(row, idx) in taskEntries"
          :key="row.version"
          type="button"
          class="conflict-pill-btn"
          :class="{ 'is-active': activeVersion === row.version }"
          @click="selectEntry(row)"
        >
          <span class="pill-dot" :class="`is-${row.phase.toLowerCase()}`" aria-hidden="true" />
          <span>{{ idx + 1 }}. {{ shortFile(row.path) }}:{{ row.line }}</span>
          <span class="pill-state">{{ REVIEW_PHASE_LABELS[row.phase] }}</span>
        </button>
      </div>
      <button
        type="button"
        class="refresh-icon-btn"
        aria-label="刷新验收状态"
        :disabled="center.sending.value"
        @click="center.refresh()"
      >
        <RefreshCw :size="14" />
      </button>
    </div>

    <!-- 联合门禁动作栏（业务待确认接收 / 范围不符退回输入） -->
    <div v-if="showJointClosure" class="joint-closure-bar">
      <div class="joint-closure-copy">
        <strong>{{ jointLabel || '联合验证待处理' }}</strong>
        <span v-if="canReceiveReviewed">{{ checksSummary }}。接收前请核对业务行为。</span>
        <span v-else-if="canRework">可退回至本轮开工前代码，本轮独立输出仍保留在历史中。</span>
      </div>
      <div class="joint-closure-actions">
        <button
          v-if="canReceiveReviewed"
          type="button"
          class="closure-primary-btn"
          :disabled="busy"
          @click="emit('receive-reviewed')"
        >
          接收到本机审阅
        </button>
        <button
          v-if="canRework"
          type="button"
          class="closure-danger-btn"
          :disabled="busy"
          @click="emit('rework')"
        >
          退回本轮输入
        </button>
      </div>
    </div>

    <!-- 本任务验收主体 -->
    <ExpertReviewDetail
      v-if="center.item.value && (center.item.value.anchor === taskId || center.item.value.options.some(opt => opt.task_id === taskId))"
      :item="center.item.value"
      :current-task-id="taskId"
      :choice="center.choice.value"
      :note="center.note.value"
      :sending="center.sending.value"
      :can-confirm="center.canConfirm.value"
      :error="center.error.value"
      :related-open="center.relatedOpenEntry.value"
      :next-mine="center.nextMineEntry.value"
      can-open-file
      @update:choice="center.choice.value = $event"
      @update:note="center.note.value = $event"
      @confirm="center.confirm()"
      @select-version="jumpToReview"
      @open-file="emit('open-file', $event)"
      @open-task="emit('open-task', $event)"
    />
    <div v-else class="empty-detail">
      <CheckCircleIcon v-if="!center.loadingList.value && !center.error.value" :size="26" class="empty-ok-icon" />
      <p class="empty-detail-text">
        {{ center.error.value || (center.loadingList.value || center.loadingDetail.value ? '正在读取验收状态…' : '当前任务没有待裁决的互斥冲突') }}
      </p>
      <button
        v-if="center.workspaceOpenCount.value > 0"
        type="button"
        class="empty-ws-link"
        @click="emit('switch-workspace-tab')"
      >
        查看全区待确认（{{ center.workspaceOpenCount.value }}）
        <ArrowRightIcon :size="13" />
      </button>
    </div>

    <!-- 默认折叠的联合验证检查明细（不再占据主阅读视野） -->
    <div v-if="joint && joint.checks.length" class="joint-checks-footer">
      <button
        type="button"
        class="checks-toggle-bar"
        :aria-expanded="checksOpen"
        @click="checksOpen = !checksOpen"
      >
        <ShieldCheck :size="14" />
        <span>联合校验明细（{{ checksSummary }} · {{ joint.paths.length }} 个文件）</span>
        <ChevronUp v-if="checksOpen" :size="14" class="checks-chevron" />
        <ChevronDown v-else :size="14" class="checks-chevron" />
      </button>
      <div v-if="checksOpen" class="checks-list">
        <div v-for="(check, idx) in joint.checks" :key="idx" class="checks-row">
          <span class="checks-name">{{ checkLabel(check.label) }}</span>
          <span class="checks-val" :class="{ 'is-failed': check.status === 'failed' }">
            {{ checkStatusText(check) }}
          </span>
        </div>
      </div>
    </div>
  </div>
</template>

<style scoped>
/* ═══ 全区验收双栏布局 ═══ */
.workspace-review-layout {
  flex: 1;
  min-height: 0;
  display: grid;
  grid-template-columns: clamp(232px, 29%, 296px) minmax(0, 1fr);
  overflow: hidden;
  background: #ffffff;
}

.workspace-review-sidebar {
  display: flex;
  flex-direction: column;
  min-height: 0;
  background: #fbfcfe;
  border-right: 1px solid #e2e8f0;
  padding: 12px 10px;
  gap: 10px;
}

.sidebar-top-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
}

.group-tabs {
  display: inline-flex;
  gap: 2px;
  padding: 2px;
  border-radius: 9999px;
  background: #f1f5f9;
  min-width: 0;
}

.group-tab-btn {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  border: 0;
  background: transparent;
  padding: 4px 8px;
  border-radius: 9999px;
  font-size: 11.5px;
  color: #64748b;
  cursor: pointer;
  white-space: nowrap;
}

.group-tab-btn.is-active {
  background: #ffffff;
  color: var(--color-primary-700, #0369a1);
  font-weight: 600;
  box-shadow: 0 1px 2px rgba(15, 23, 42, 0.08);
}

.group-count {
  font-size: 10.5px;
  color: #94a3b8;
}

.group-tab-btn.is-active .group-count {
  color: var(--color-primary-600, #0284c7);
}

.refresh-icon-btn {
  width: 28px;
  height: 28px;
  border: 0;
  border-radius: 9999px;
  background: transparent;
  color: #64748b;
  display: inline-grid;
  place-items: center;
  cursor: pointer;
  flex-shrink: 0;
}

.refresh-icon-btn:hover:enabled {
  background: #f1f5f9;
  color: var(--color-primary-600, #0284c7);
}

.sidebar-search {
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 5px 10px;
  border-radius: 9999px;
  border: 1px solid #dce4ed;
  background: #ffffff;
  color: #94a3b8;
}

.sidebar-search:focus-within {
  border-color: var(--color-primary-500, #0ea5e9);
  box-shadow: 0 0 0 2px #e0f2fe;
}

.sidebar-search-input {
  border: 0;
  background: transparent;
  outline: none;
  width: 100%;
  font-size: 12px;
  color: var(--color-text-title, #0f172a);
}

.sidebar-queue {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  display: flex;
  flex-direction: column;
  gap: 4px;
}

.queue-row {
  width: 100%;
  border: 1px solid transparent;
  border-radius: 10px;
  background: transparent;
  padding: 10px 11px;
  text-align: left;
  cursor: pointer;
  display: flex;
  flex-direction: column;
  gap: 6px;
  transition: background 150ms ease, border-color 150ms ease;
}

.queue-row:hover {
  background: #f1f5f9;
}

.queue-row.is-active {
  background: #ffffff;
  border-color: rgba(14, 165, 233, 0.3);
  box-shadow: 0 2px 8px -2px rgba(14, 165, 233, 0.14);
}

.queue-question {
  font-size: 12.5px;
  font-weight: 500;
  line-height: 1.45;
  color: var(--color-text-title, #0f172a);
  display: -webkit-box;
  -webkit-line-clamp: 2;
  -webkit-box-orient: vertical;
  overflow: hidden;
}

.queue-meta {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
  font-size: 11px;
}

.queue-file {
  font-family: var(--font-mono);
  color: #64748b;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.queue-mine-hint {
  color: #b45309;
  font-weight: 600;
  flex-shrink: 0;
}

.queue-phase-hint {
  color: #64748b;
  flex-shrink: 0;
}

.queue-empty {
  margin: 24px 8px;
  text-align: center;
  font-size: 12px;
  color: #94a3b8;
}

.workspace-review-main {
  flex: 1;
  min-width: 0;
  min-height: 0;
  display: flex;
  flex-direction: column;
  overflow: hidden;
}

/* ═══ 本任务冲突验收布局 ═══ */
.task-review-layout {
  flex: 1;
  min-height: 0;
  display: flex;
  flex-direction: column;
  overflow: hidden;
  background: #ffffff;
}

.task-conflict-strip {
  flex-shrink: 0;
  padding: 8px 18px;
  border-bottom: 1px solid #f1f5f9;
  background: #fbfcfe;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
}

.conflict-pills {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
}

.conflict-pill-btn {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 4px 11px;
  border-radius: 9999px;
  border: 1px solid #e2e8f0;
  background: #ffffff;
  font-size: 12px;
  color: #334155;
  cursor: pointer;
  transition: all 150ms ease;
}

.conflict-pill-btn:hover {
  border-color: #7dd3fc;
}

.conflict-pill-btn.is-active {
  border-color: var(--color-primary-600, #0284c7);
  background: var(--color-primary-50, #f0f9ff);
  color: var(--color-primary-700, #0369a1);
  font-weight: 600;
}

.pill-dot {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: #94a3b8;
}

.pill-dot.is-open { background: #d97706; }
.pill-dot.is-queued,
.pill-dot.is-running { background: #0284c7; }
.pill-dot.is-blocked { background: #dc2626; }
.pill-dot.is-done { background: #059669; }

.pill-state {
  font-size: 11px;
  color: #64748b;
}

.joint-closure-bar {
  flex-shrink: 0;
  padding: 11px 20px;
  background: #f8fafc;
  border-bottom: 1px solid #e2e8f0;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  flex-wrap: wrap;
}

.joint-closure-copy {
  display: flex;
  flex-direction: column;
  gap: 2px;
  font-size: 12px;
  color: #64748b;
}

.joint-closure-copy strong {
  font-size: 13px;
  color: var(--color-text-title, #0f172a);
}

.joint-closure-actions {
  display: flex;
  align-items: center;
  gap: 8px;
}

.closure-primary-btn {
  padding: 6px 14px;
  border: 0;
  border-radius: 9999px;
  background: var(--color-primary-600, #0284c7);
  color: #ffffff;
  font-size: 12px;
  font-weight: 600;
  cursor: pointer;
}

.closure-primary-btn:hover:enabled {
  background: var(--color-primary-700, #0369a1);
}

.closure-danger-btn {
  padding: 5px 14px;
  border: 1px solid #fecaca;
  border-radius: 9999px;
  background: #fef2f2;
  color: #b91c1c;
  font-size: 12px;
  font-weight: 500;
  cursor: pointer;
}

.closure-danger-btn:hover:enabled {
  background: #fee2e2;
}

/* ── 空状态 ── */
.empty-detail {
  flex: 1;
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 10px;
  padding: 36px 20px;
  text-align: center;
}

.empty-ok-icon {
  color: #10b981;
}

.empty-detail-text {
  margin: 0;
  font-size: 13px;
  color: var(--color-text-muted, #64748b);
}

.empty-ws-link {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  border: 1px solid #bae6fd;
  border-radius: 9999px;
  background: #f0f9ff;
  color: var(--color-primary-700, #0369a1);
  padding: 6px 14px;
  font-size: 12px;
  font-weight: 500;
  cursor: pointer;
}

/* ── 底部折叠联合检查明细 ── */
.joint-checks-footer {
  flex-shrink: 0;
  border-top: 1px solid #f1f5f9;
  background: #fbfcfe;
}

.checks-toggle-bar {
  width: 100%;
  border: 0;
  background: transparent;
  padding: 9px 20px;
  display: flex;
  align-items: center;
  gap: 7px;
  font-size: 12px;
  color: #64748b;
  cursor: pointer;
}

.checks-toggle-bar:hover {
  color: var(--color-text-title, #0f172a);
}

.checks-chevron {
  margin-left: auto;
}

.checks-list {
  padding: 0 20px 12px;
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(190px, 1fr));
  gap: 6px 18px;
}

.checks-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding: 4px 0;
  font-size: 12px;
  border-bottom: 1px solid #f1f5f9;
}

.checks-name {
  color: #475569;
}

.checks-val {
  color: #047857;
  font-weight: 500;
}

.checks-val.is-failed {
  color: #b91c1c;
}

@media (max-width: 720px) {
  .workspace-review-layout {
    display: flex;
    flex-direction: column;
  }

  .workspace-review-sidebar {
    border-right: 0;
    border-bottom: 1px solid #e2e8f0;
    max-height: 210px;
  }
}
</style>
