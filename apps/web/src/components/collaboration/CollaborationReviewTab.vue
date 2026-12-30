<script setup lang="ts">
import JointVerification from './JointVerification.vue'
import DeliveryOrder from './DeliveryOrder.vue'
import { computed, shallowRef, watch } from 'vue'
import {
  CheckCircleIcon,
  ChevronDown,
  ChevronUp,
  RefreshCw,
  Search,
  ShieldCheck,
} from '@/components/icons'
import { jointCheckSummary } from '@/composables/collaboration/jointChecks'
import {
  REVIEW_PHASE_LABELS,
  reviewPhaseGroup,
  useExpertReviewCenter,
} from '@/composables/collaboration/useExpertReviewCenter'
import type { CollaborationRepository, CollaborationPerformance, JointAssessment, ReviewEntry } from '@/types/collaboration'
import ExpertReviewDetail from './ExpertReviewDetail.vue'

const props = defineProps<{
  scope: 'all' | 'task'
  workspaceId: string
  taskId: string
  activeVersion: string
  joint?: JointAssessment | null
  jointLabel?: string
  canReceiveReviewed?: boolean
  canRework?: boolean
  installed?: boolean
  busy?: boolean
  repositories?: CollaborationRepository[]
  performance?: CollaborationPerformance[]
}>()

const emit = defineEmits<{
  'update:scope': [scope: 'all' | 'task']
  'update:activeVersion': [version: string]
  'open-file': [path: string]
  'open-task': [taskId: string]
  'receive-reviewed': []
  rework: []
  refresh: []
  decided: []
}>()

const phaseTabs = ['待确认', '跟进中', '已结束'] as const
const groupTab = shallowRef<0 | 1 | 2>(0)
const query = shallowRef('')
const checksOpen = shallowRef(false)
const standaloneChecksOpen = shallowRef(false)

const center = useExpertReviewCenter({
  workspaceId: () => props.workspaceId,
  taskId: () => props.taskId,
  activeVersion: () => props.activeVersion,
  onDecided: () => emit('decided'),
})

function jointCheckLabel(raw: string): string {
  if (raw === 'pairwise') return '与其他任务逐项试合'
  return raw === 'replay' ? '独立补丁重放' : '联合试合与顺序核对'
}

function jointCheckStatusText(check: JointAssessment['checks'][number]): string {
  if (check.label === 'pairwise') return `与 ${check.count} 个任务分别试合通过`
  return check.status === 'passed' ? `${check.count} 个文件一致` : '未通过'
}

function isCurrentTaskEntry(row: ReviewEntry): boolean {
  return Boolean(props.taskId && (row.anchor === props.taskId || props.taskId in row.tasks))
}

const scopedEntries = computed(() => {
  const base = props.scope === 'task' ? center.taskEntries.value : center.entries.value
  // 同范围下，优先置顶当前任务条目，再按“待我确认”排序
  return [...base].sort((a, b) => {
    const taskDelta = Number(isCurrentTaskEntry(b)) - Number(isCurrentTaskEntry(a))
    if (taskDelta !== 0) return taskDelta
    return Number(b.mine) - Number(a.mine)
  })
})

const groupCounts = computed(() => [
  scopedEntries.value.filter(row => reviewPhaseGroup(row.phase) === 0).length,
  scopedEntries.value.filter(row => reviewPhaseGroup(row.phase) === 1).length,
  scopedEntries.value.filter(row => reviewPhaseGroup(row.phase) === 2).length,
])

const filteredEntries = computed(() => {
  const q = query.value.trim().toLowerCase()
  return scopedEntries.value.filter((row) => {
    if (reviewPhaseGroup(row.phase) !== groupTab.value) return false
    if (!q) return true
    return [row.question, row.path, ...Object.values(row.tasks)]
      .join(' ')
      .toLowerCase()
      .includes(q)
  })
})

const visibleDetail = computed(() => {
  const detail = center.item.value
  if (!detail) return undefined
  if (props.activeVersion && detail.version !== props.activeVersion) return undefined
  return detail
})

const checksSummary = computed(() => {
  const list = props.joint?.checks || []
  const passed = list.filter(c => c.status === 'passed').length
  const failed = list.filter(c => c.status === 'failed').length
  return { total: list.length, passed, failed }
})

const showDeliveryInTask = computed(() => Boolean(props.joint?.delivery && props.scope === 'task'))

const showStandaloneChecksExpanded = computed(() => {
  if (!showDeliveryInTask.value) return true
  if (checksSummary.value.failed > 0) return true
  return standaloneChecksOpen.value
})

function checkTone(status: string): string {
  if (status === 'failed') return 'is-failed'
  if (status === 'passed') return 'is-passed'
  return 'is-neutral'
}

const viewingCurrentTask = computed(() =>
  !visibleDetail.value || visibleDetail.value.options.some(opt => opt.task_id === props.taskId),
)

const showJointActionStrip = computed(() =>
  Boolean(props.joint && viewingCurrentTask.value && (props.canReceiveReviewed || props.canRework)),
)

const otherWorkspaceCount = computed(() =>
  center.entries.value.filter(row => !isCurrentTaskEntry(row)).length,
)

const showStandaloneJointCard = computed(() =>
  Boolean(!visibleDetail.value && props.joint && (props.joint.status !== 'verified' || showDeliveryInTask.value || props.joint.path_a?.stack?.reason || props.joint.verification?.length)),
)

const performanceRows = computed(() => (props.performance || []).slice(-8).reverse())

const hideEmptySidebar = computed(() =>
  !center.loadingList.value && center.entries.value.length === 0 && (showStandaloneJointCard.value || showDeliveryInTask.value),
)

function shortFile(path: string): string {
  return path.split('/').pop() || path
}

function selectEntry(row?: ReviewEntry) {
  if (center.sending.value) return
  emit('update:activeVersion', row?.version || '')
}

function selectScope(nextScope: 'all' | 'task') {
  if (center.sending.value || props.scope === nextScope) return
  emit('update:scope', nextScope)
  query.value = ''
}

function selectGroupTab(index: 0 | 1 | 2) {
  if (center.sending.value) return
  groupTab.value = index
  query.value = ''
  selectEntry(filteredEntries.value[0])
}

function jumpToReview(version: string) {
  if (center.sending.value) return
  const row = center.entries.value.find(item => item.version === version)
  if (row) {
    if (props.scope === 'task' && !isCurrentTaskEntry(row)) {
      emit('update:scope', 'all')
    }
    groupTab.value = reviewPhaseGroup(row.phase)
    query.value = ''
  }
  emit('update:activeVersion', version)
}

function filterQueue(event: Event) {
  query.value = (event.target as HTMLInputElement).value
  if (!filteredEntries.value.some(row => row.version === props.activeVersion)) {
    selectEntry(filteredEntries.value[0])
  }
}

watch(
  () => [props.scope, props.activeVersion, center.entries.value, props.taskId] as const,
  ([scope, version, rows]) => {
    const matched = center.activeEntry.value
    // A link to a missing version must never silently select another decision.
    if (!rows.length || (version && !matched)) return
    if (matched) {
      if (scope === 'task' && !isCurrentTaskEntry(matched)) {
        const nextRow = filteredEntries.value[0] || scopedEntries.value[0]
        if (nextRow) {
          groupTab.value = reviewPhaseGroup(nextRow.phase)
          selectEntry(nextRow)
        } else {
          selectEntry(undefined)
        }
        return
      }
      groupTab.value = reviewPhaseGroup(matched.phase)
      return
    }
    // 未指定版本且当前过滤列表有条目时，仅自动落选当前分组首项（不劫持用户主动切入的空分组或空搜索）
    if (!query.value.trim() && filteredEntries.value.length) {
      selectEntry(filteredEntries.value[0])
    }
  },
  { immediate: true },
)
</script>

<template>
  <div class="unified-review-layout">
    <!-- 左栏：全工作区 / 当前任务一体化队列（无任何专家案的纯联合校验失败态自动隐藏，避免空栏占位） -->
    <aside v-if="!hideEmptySidebar" class="review-sidebar" aria-label="冲突验收列表">
      <div class="sidebar-scope-row">
        <div class="scope-segmented" role="tablist" aria-label="验收范围">
          <button
            type="button"
            role="tab"
            class="scope-btn"
            :class="{ 'is-active': scope === 'task' }"
            :aria-selected="scope === 'task'"
            @click="selectScope('task')"
          >
            <span>本任务</span>
            <small>{{ center.taskEntries.value.length }}</small>
          </button>
          <button
            type="button"
            role="tab"
            class="scope-btn"
            :class="{ 'is-active': scope === 'all' }"
            :aria-selected="scope === 'all'"
            @click="selectScope('all')"
          >
            <span>全部</span>
            <small>{{ center.entries.value.length }}</small>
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

      <div class="group-tabs" role="tablist" aria-label="验收状态">
        <button
          v-for="(title, index) in phaseTabs"
          :key="title"
          type="button"
          role="tab"
          class="group-tab-btn"
          :class="{ 'is-active': groupTab === index }"
          :aria-selected="groupTab === index"
          @click="selectGroupTab(index as 0 | 1 | 2)"
        >
          <span>{{ title }}</span>
          <span class="group-count">{{ groupCounts[index] }}</span>
        </button>
      </div>

      <label class="sidebar-search">
        <Search :size="13" />
        <input
          :value="query"
          :disabled="center.sending.value"
          type="search"
          class="sidebar-search-input"
          placeholder="搜索问题、文件或任务"
          aria-label="搜索问题或任务"
          @input="filterQueue"
        >
      </label>

      <div class="sidebar-queue">
        <button
          v-for="row in filteredEntries"
          :key="row.version"
          type="button"
          class="queue-row"
          :class="{ 'is-active': activeVersion === row.version }"
          :aria-current="activeVersion === row.version ? 'true' : undefined"
          @click="selectEntry(row)"
        >
          <span class="queue-question">{{ row.question }}</span>
          <span class="queue-meta">
            <span class="queue-file">{{ shortFile(row.path) }}{{ row.line == null ? '' : ':' + row.line }}</span>
            <span v-if="isCurrentTaskEntry(row) && scope === 'all'" class="queue-task-tag">本任务</span>
            <span v-if="row.mine && row.phase === 'OPEN'" class="queue-mine-hint">待我确认</span>
            <span v-else class="queue-phase-hint" :class="`is-${row.phase.toLowerCase()}`">
              {{ REVIEW_PHASE_LABELS[row.phase] }}
            </span>
          </span>
        </button>
        <p v-if="!center.loadingList.value && !filteredEntries.length" class="queue-empty">
          {{ query ? '没有匹配项' : '暂无记录' }}
        </p>
      </div>
    </aside>

    <!-- 右栏：极简决策工作台 -->
    <div class="review-main">
      <!-- 本任务联合门禁可执行动作轻条（仅在可接收或可退回时出现） -->
      <div v-if="showJointActionStrip && joint" class="joint-action-strip">
        <div class="joint-action-info">
          <ShieldCheck :size="15" />
          <strong>{{ jointLabel || (joint.status === 'review' ? '独立改动待接收' : '合并检查') }}</strong>
          <span v-if="joint.checks.length" class="joint-action-summary">{{ jointCheckSummary(joint.checks) }}</span>
        </div>
        <div class="joint-action-btns">
          <button
            v-if="canReceiveReviewed"
            type="button"
            class="strip-primary-btn"
            :disabled="busy"
            @click="emit('receive-reviewed')"
          >
            {{ joint.delivery?.repositories.some(r => r.target !== r.base) ? '保存后更新当前目录' : '接收到本机审阅' }}
          </button>
          <button
            v-if="canRework"
            type="button"
            class="strip-secondary-btn"
            :disabled="busy"
            @click="emit('rework')"
          >
            退回本轮输入
          </button>
        </div>
      </div>

      <template v-if="visibleDetail">
        <div v-if="showDeliveryInTask && joint?.delivery" class="detail-delivery-banner">
          <DeliveryOrder :plan="joint.delivery" :installed="installed" compact />
        </div>
        <ExpertReviewDetail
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
      </template>

      <!-- 无专家互斥、但有合入顺序或联合校验门禁时的统一流畅滚动区 -->
      <div v-else-if="!activeVersion && (showDeliveryInTask || showStandaloneJointCard) && joint" class="review-standalone-scroll">
        <JointVerification v-if="scope === 'task'" :key="taskId" :assessment="joint" :workspace-id="workspaceId"
          :task-id="taskId" :repositories="repositories || []" @refresh="emit('refresh')" />
        <DeliveryOrder v-if="showDeliveryInTask && joint.delivery" :plan="joint.delivery" :installed="installed" />

        <div v-if="joint.checks.length || !showDeliveryInTask" class="standalone-joint-card">
          <div class="standalone-joint-head">
            <div class="standalone-head-left">
              <span class="standalone-shield-icon" :class="{ 'is-failed': joint.status === 'unfinished' || checksSummary.failed > 0 }">
                <ShieldCheck :size="15" />
              </span>
              <div class="standalone-head-copy">
                <strong>{{ joint.status === 'unfinished' ? '独立改动未完成' : joint.delivery ? '合并检查' : jointLabel || '联合校验待核对' }}</strong>
                <span v-if="joint.status === 'unfinished'">本轮改动未完整保留，暂不能接收。请在会话中继续处理。</span>
                <span v-else>涉及 {{ joint.path_count ?? joint.paths.length }} 个文件 · 通过 {{ checksSummary.passed }}/{{ checksSummary.total }} 项检查</span>
              </div>
            </div>

            <div class="standalone-head-right">
              <span v-if="checksSummary.failed > 0" class="summary-chip is-failed">
                {{ checksSummary.failed }} 项未通过
              </span>
              <span v-else-if="joint.status !== 'unfinished' && checksSummary.total > 0" class="summary-chip is-passed">
                {{ checksSummary.passed }}/{{ checksSummary.total }} 通过
              </span>
              <button
                v-if="showDeliveryInTask && joint.checks.length && checksSummary.failed === 0"
                type="button"
                class="checks-toggle-link"
                :aria-expanded="showStandaloneChecksExpanded"
                @click="standaloneChecksOpen = !standaloneChecksOpen"
              >
                <span>{{ showStandaloneChecksExpanded ? '收起' : '展开明细' }}</span>
                <ChevronUp v-if="showStandaloneChecksExpanded" :size="13" />
                <ChevronDown v-else :size="13" />
              </button>
            </div>
          </div>

          <div v-if="joint.checks.length && showStandaloneChecksExpanded && (joint.status !== 'unfinished' || checksSummary.failed > 0)" class="checks-list-box">
            <div v-for="(check, idx) in joint.checks" :key="idx" class="check-row">
              <span class="check-name-group">
                <i class="check-dot" :class="checkTone(check.status)" aria-hidden="true" />
                <span class="check-name">{{ jointCheckLabel(check.label) }}</span>
              </span>
              <span class="check-val" :class="checkTone(check.status)">
                {{ jointCheckStatusText(check) }}
              </span>
            </div>
          </div>
        </div>
      </div>

      <div v-else class="empty-detail">
        <CheckCircleIcon v-if="!center.loadingList.value && !center.loadingDetail.value && !center.error.value" :size="26" class="empty-ok-icon" />
        <p class="empty-detail-text">
          {{ center.error.value || (center.loadingList.value || center.loadingDetail.value ? '正在读取…' : scope === 'task' ? '本任务暂无待处理的冲突验收' : '当前没有待处理的冲突验收') }}
        </p>
        <button
          v-if="scope === 'task' && otherWorkspaceCount > 0 && !center.loadingList.value && !center.error.value"
          type="button"
          class="strip-secondary-btn"
          @click="selectScope('all')"
        >
          查看工作区全部 {{ center.entries.value.length }} 项
        </button>
      </div>

      <!-- 联合校验明细（有专家案时保持底部默认折叠，零干扰） -->
      <div v-if="visibleDetail && joint && joint.checks.length" class="checks-collapse-bar">
        <button
          type="button"
          class="checks-collapse-btn"
          :aria-expanded="checksOpen"
          @click="checksOpen = !checksOpen"
        >
          <span>联合校验（{{ checksSummary.passed }}/{{ checksSummary.total }} 通过）</span>
          <ChevronUp v-if="checksOpen" :size="13" />
          <ChevronDown v-else :size="13" />
        </button>
        <div v-if="checksOpen" class="checks-collapse-body">
          <div v-for="(check, idx) in joint.checks" :key="idx" class="check-row">
            <span class="check-name">{{ jointCheckLabel(check.label) }}</span>
            <span class="check-val" :class="{ 'is-failed': check.status === 'failed' }">
              {{ jointCheckStatusText(check) }}
            </span>
          </div>
        </div>
      </div>

      <details v-if="performanceRows.length" class="performance-details">
        <summary>性能阶段（最近 {{ performanceRows.length }} 次）</summary>
        <div class="performance-table" data-testid="collaboration-performance">
          <div v-for="row in performanceRows" :key="`${row.trace_id}-${row.stage}-${row.duration_ms}`" class="performance-row">
            <span>{{ row.stage }}</span>
            <strong>{{ row.duration_ms }} ms</strong>
            <small :class="{ 'is-failed': row.outcome !== 'ok' }">{{ row.outcome === 'ok' ? '完成' : row.outcome }}</small>
          </div>
        </div>
      </details>
    </div>
  </div>
</template>

<style scoped>
.unified-review-layout {
  flex: 1;
  min-height: 0;
  min-width: 0;
  display: flex;
  background: #ffffff;
  overflow: hidden;
}

.performance-details {
  margin: 10px 14px 14px;
  border: 1px solid #e2e8f0;
  border-radius: 8px;
  background: #f8fafc;
  color: #475569;
  font-size: 11px;
}

.performance-details summary {
  padding: 8px 10px;
  cursor: pointer;
  font-weight: 600;
  color: #334155;
}

.performance-table {
  padding: 0 10px 8px;
}

.performance-row {
  display: grid;
  grid-template-columns: minmax(0, 1fr) auto 42px;
  gap: 8px;
  align-items: center;
  padding: 5px 0;
  border-top: 1px solid #e2e8f0;
  font-variant-numeric: tabular-nums;
}

.performance-row strong {
  color: #0f172a;
  font-family: var(--font-mono);
  font-size: 11px;
}

.performance-row small {
  text-align: right;
  color: #059669;
}

.performance-row small.is-failed {
  color: #dc2626;
}

/* ─── 左栏队列 ─── */
.review-sidebar {
  width: 268px;
  flex-shrink: 0;
  display: flex;
  flex-direction: column;
  gap: 10px;
  padding: 12px;
  border-right: 1px solid #e2e8f0;
  background: #f8fafc;
  overflow: hidden;
}

@media (max-width: 720px) {
  .unified-review-layout {
    flex-direction: column;
  }
  .review-sidebar {
    width: 100%;
    max-height: 220px;
    border-right: 0;
    border-bottom: 1px solid #e2e8f0;
  }
}

.sidebar-scope-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
}

.scope-segmented {
  display: inline-flex;
  align-items: center;
  gap: 2px;
  padding: 2px;
  border-radius: 9999px;
  background: #eef2f6;
  flex: 1;
}

.scope-btn {
  flex: 1;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  gap: 5px;
  height: 26px;
  padding: 0 10px;
  border: 0;
  border-radius: 9999px;
  background: transparent;
  color: #64748b;
  font-size: 12px;
  font-weight: 500;
  cursor: pointer;
  transition: all 150ms ease;
}

.scope-btn.is-active {
  background: #ffffff;
  color: #0f172a;
  font-weight: 600;
  box-shadow: 0 1px 2px rgba(15, 23, 42, 0.08);
}

.scope-btn small {
  font-size: 10.5px;
  color: #94a3b8;
}

.scope-btn.is-active small {
  color: var(--color-primary-600, #0284c7);
}

.refresh-icon-btn {
  width: 28px;
  height: 28px;
  border-radius: 9999px;
  border: 0;
  background: transparent;
  color: #64748b;
  display: inline-grid;
  place-items: center;
  cursor: pointer;
  flex-shrink: 0;
}

.refresh-icon-btn:hover:enabled {
  background: #e2e8f0;
  color: #0f172a;
}

.group-tabs {
  display: grid;
  grid-template-columns: repeat(3, 1fr);
  gap: 4px;
}

.group-tab-btn {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  gap: 4px;
  height: 26px;
  border: 1px solid transparent;
  border-radius: 8px;
  background: transparent;
  color: #64748b;
  font-size: 11.5px;
  font-weight: 500;
  cursor: pointer;
  transition: all 150ms ease;
}

.group-tab-btn:hover {
  color: #0f172a;
  background: #f1f5f9;
}

.group-tab-btn.is-active {
  background: #ffffff;
  border-color: #e2e8f0;
  color: var(--color-primary-600, #0284c7);
  font-weight: 600;
}

.group-count {
  font-size: 10.5px;
  opacity: 0.75;
}

.sidebar-search {
  display: flex;
  align-items: center;
  gap: 7px;
  padding: 0 10px;
  height: 32px;
  border-radius: 9999px;
  border: 1px solid #e2e8f0;
  background: #ffffff;
  color: #94a3b8;
}

.sidebar-search:focus-within {
  border-color: #38bdf8;
  box-shadow: 0 0 0 2px rgba(56, 189, 248, 0.14);
}

.sidebar-search-input {
  flex: 1;
  min-width: 0;
  border: 0;
  background: transparent;
  outline: none;
  font-size: 12px;
  color: #0f172a;
}

.sidebar-search-input::placeholder {
  color: #94a3b8;
}

.sidebar-queue {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.queue-row {
  width: 100%;
  border: 1px solid transparent;
  border-radius: 11px;
  background: transparent;
  padding: 10px 11px;
  text-align: left;
  display: flex;
  flex-direction: column;
  gap: 6px;
  cursor: pointer;
  transition: background 150ms ease, border-color 150ms ease, box-shadow 150ms ease;
}

.queue-row:hover {
  background: #ffffff;
  border-color: #e2e8f0;
}

.queue-row.is-active {
  background: #ffffff;
  border-color: #bae6fd;
  box-shadow: 0 2px 8px -4px rgba(2, 132, 199, 0.18);
}

.queue-question {
  font-size: 12.5px;
  font-weight: 500;
  line-height: 1.45;
  color: #0f172a;
  display: -webkit-box;
  -webkit-line-clamp: 2;
  -webkit-box-orient: vertical;
  overflow: hidden;
}

.queue-row.is-active .queue-question {
  font-weight: 600;
}

.queue-meta {
  display: flex;
  align-items: center;
  gap: 6px;
  font-size: 11px;
  color: #64748b;
}

.queue-file {
  font-family: var(--font-mono);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  flex: 1;
  min-width: 0;
}

.queue-task-tag {
  padding: 1px 5px;
  border-radius: 9999px;
  background: #f0f9ff;
  color: #0369a1;
  font-size: 10px;
  font-weight: 600;
  flex-shrink: 0;
}

.queue-mine-hint {
  color: #b45309;
  font-weight: 600;
  flex-shrink: 0;
}

.queue-phase-hint {
  flex-shrink: 0;
}

.queue-phase-hint.is-running,
.queue-phase-hint.is-queued { color: #0284c7; }
.queue-phase-hint.is-blocked { color: #be123c; }
.queue-phase-hint.is-done { color: #047857; }

.queue-empty {
  margin: 24px 0;
  text-align: center;
  font-size: 12px;
  color: #94a3b8;
}

/* ─── 右栏主工作台 ─── */
.review-main {
  flex: 1;
  min-width: 0;
  min-height: 0;
  display: flex;
  flex-direction: column;
  background: #ffffff;
  overflow: hidden;
}

.joint-action-strip {
  flex-shrink: 0;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 10px 24px;
  border-bottom: 1px solid #e2e8f0;
  background: #f8fafc;
}

.joint-action-info {
  display: flex;
  align-items: center;
  gap: 7px;
  color: #0f172a;
  font-size: 12.5px;
  flex-wrap: wrap;
}

.joint-action-summary {
  color: #64748b;
  font-size: 12px;
}

.joint-action-btns {
  display: flex;
  align-items: center;
  gap: 8px;
}

.strip-primary-btn {
  padding: 5px 13px;
  border: 0;
  border-radius: 6px;
  background: var(--color-primary-600, #0284c7);
  color: #ffffff;
  font-size: 12px;
  font-weight: 600;
  cursor: pointer;
}

.strip-primary-btn:hover:enabled {
  background: var(--color-primary-700, #0369a1);
}

.strip-secondary-btn {
  padding: 5px 11px;
  border: 1px solid #cbd5e1;
  border-radius: 6px;
  background: #ffffff;
  color: #334155;
  font-size: 12px;
  font-weight: 500;
  cursor: pointer;
}

.detail-delivery-banner {
  flex-shrink: 0;
  padding-top: 12px;
  border-bottom: 1px solid #f1f5f9;
  background: #ffffff;
}

.review-standalone-scroll {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  padding: 20px 24px 28px;
  display: flex;
  flex-direction: column;
  gap: 16px;
}

.standalone-joint-card {
  border: 1px solid #e2e8f0;
  border-radius: 14px;
  background: #ffffff;
  overflow: hidden;
  box-shadow: 0 2px 10px -4px rgba(15, 23, 42, 0.04);
}

.standalone-joint-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 13px 16px;
  background: #f8fafc;
  flex-wrap: wrap;
}

.standalone-head-left {
  display: flex;
  align-items: center;
  gap: 10px;
  min-width: 0;
}

.standalone-shield-icon {
  width: 30px;
  height: 30px;
  border-radius: 9px;
  background: #e0f2fe;
  color: #0284c7;
  display: inline-grid;
  place-items: center;
  flex-shrink: 0;
}

.standalone-shield-icon.is-failed {
  background: #fff1f2;
  color: #be123c;
}

.standalone-head-copy strong {
  display: block;
  font-size: 13.5px;
  font-weight: 600;
  color: #0f172a;
}

.standalone-head-copy span {
  font-size: 12px;
  color: #64748b;
}

.standalone-head-right {
  display: inline-flex;
  align-items: center;
  gap: 8px;
}

.summary-chip {
  padding: 2px 7px;
  border-radius: 5px;
  font-size: 11px;
  font-weight: 600;
}

.summary-chip.is-passed {
  background: #ecfdf5;
  color: #047857;
}

.summary-chip.is-failed {
  background: #fff1f2;
  color: #be123c;
}

.checks-toggle-link {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  padding: 4px 9px;
  border-radius: 6px;
  border: 1px solid #e2e8f0;
  background: #ffffff;
  color: #475569;
  font-size: 11.5px;
  font-weight: 500;
  cursor: pointer;
  transition: border-color 150ms ease, color 150ms ease, background 150ms ease;
}

.checks-toggle-link:hover {
  border-color: #bae6fd;
  background: #f0f9ff;
  color: #0369a1;
}

.checks-list-box {
  border-top: 1px solid #edf2f7;
  padding: 6px 16px;
  display: flex;
  flex-direction: column;
}

.check-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  padding: 7px 0;
  border-bottom: 1px solid #f1f5f9;
  font-size: 12px;
}

.check-row:last-child {
  border-bottom: 0;
}

.check-name-group {
  display: inline-flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
}

.check-dot {
  width: 6px;
  height: 6px;
  border-radius: 9999px;
  background: #94a3b8;
  flex-shrink: 0;
}

.check-dot.is-passed { background: #10b981; }
.check-dot.is-failed { background: #e11d48; }

.check-name {
  color: #334155;
}

.check-val {
  padding: 1px 7px;
  border-radius: 5px;
  font-size: 11px;
  font-weight: 600;
  background: #f1f5f9;
  color: #475569;
  flex-shrink: 0;
}

.check-val.is-passed {
  background: #ecfdf5;
  color: #047857;
}

.check-val.is-failed {
  background: #fff1f2;
  color: #be123c;
}

.empty-detail {
  flex: 1;
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 10px;
  padding: 36px;
}

.empty-ok-icon {
  color: #10b981;
}

.empty-detail-text {
  margin: 0;
  font-size: 13px;
  color: #64748b;
}

.checks-collapse-bar {
  flex-shrink: 0;
  border-top: 1px solid #f1f5f9;
  background: #fbfcfe;
  padding: 6px 24px;
}

.checks-collapse-btn {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  border: 0;
  background: transparent;
  padding: 2px 0;
  color: #64748b;
  font-size: 11.5px;
  cursor: pointer;
}

.checks-collapse-btn:hover {
  color: #0f172a;
}

.checks-collapse-body {
  margin-top: 8px;
  padding-bottom: 6px;
  display: flex;
  flex-direction: column;
  gap: 6px;
}
</style>
