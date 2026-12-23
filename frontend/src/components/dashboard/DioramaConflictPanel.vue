<script setup lang="ts">
import { computed, shallowRef, watch } from 'vue'
import {
  CheckCircleIcon,
  ChevronLeft,
  ChevronRight,
  ExternalLink,
  RefreshCw,
  Scale,
  Target,
} from '@/components/icons'
import UserAvatar from '@/components/user/UserAvatar.vue'
import { REVIEW_PHASE_LABELS } from '@/composables/collaboration/useExpertReviewCenter'
import type {
  DioramaConflictOverlayItem,
  DioramaMemberItem,
  DioramaTaskItem,
} from '@/types/dashboardDiorama'

type FilterBucket = 'open' | 'active' | 'done'

const props = defineProps<{
  conflicts: DioramaConflictOverlayItem[]
  members: DioramaMemberItem[]
  tasks: DioramaTaskItem[]
  focusedVersion: string | null
  hasRepos: boolean
  isTheaterMode: boolean
  loading?: boolean
}>()

const emit = defineEmits<{
  'focus-conflict': [item: DioramaConflictOverlayItem, moveCamera: boolean]
  'hover-conflict': [version: string | null]
  'open-drawer': [item: DioramaConflictOverlayItem]
  'open-task-chat': [taskId: string, version: string]
  refresh: []
}>()

const filterBucket = shallowRef<FilterBucket>('open')

const openItems = computed(() => props.conflicts.filter(c => c.phase === 'OPEN'))
const activeItems = computed(() =>
  props.conflicts.filter(c => c.phase === 'BLOCKED' || c.phase === 'RUNNING' || c.phase === 'QUEUED'),
)
const doneItems = computed(() =>
  props.conflicts.filter(c => c.phase === 'DONE' || c.phase === 'EXPIRED'),
)

const mineOpenCount = computed(() => openItems.value.filter(c => c.mine).length)
const blockedCount = computed(() => activeItems.value.filter(c => c.phase === 'BLOCKED').length)

const bucketPool = computed(() => {
  if (filterBucket.value === 'open') return openItems.value
  if (filterBucket.value === 'active') return activeItems.value
  return doneItems.value
})

const effectivePool = computed(() => (bucketPool.value.length ? bucketPool.value : props.conflicts))

function bucketOf(phase: DioramaConflictOverlayItem['phase']): FilterBucket {
  if (phase === 'OPEN') return 'open'
  if (phase === 'BLOCKED' || phase === 'RUNNING' || phase === 'QUEUED') return 'active'
  return 'done'
}

watch(
  () => [props.conflicts, props.focusedVersion] as const,
  ([list, focused]) => {
    if (!list.length) return
    if (focused) {
      const hit = list.find(item => item.version === focused)
      if (hit) {
        filterBucket.value = bucketOf(hit.phase)
        return
      }
    }
    if (!bucketPool.value.length) {
      if (openItems.value.length) filterBucket.value = 'open'
      else if (activeItems.value.length) filterBucket.value = 'active'
      else filterBucket.value = 'done'
    }
  },
  { immediate: true },
)

const spotlightIndex = computed(() => {
  const pool = effectivePool.value
  if (!pool.length) return -1
  if (props.focusedVersion) {
    const idx = pool.findIndex(item => item.version === props.focusedVersion)
    if (idx >= 0) return idx
  }
  return 0
})

const spotlightItem = computed(() =>
  spotlightIndex.value >= 0 ? effectivePool.value[spotlightIndex.value] ?? null : null,
)

const taskById = computed(() => new Map(props.tasks.map(t => [t.id, t])))
const memberById = computed(() => new Map(props.members.map(m => [m.id, m])))

const spotlightActors = computed<DioramaMemberItem[]>(() => {
  const item = spotlightItem.value
  if (!item) return []
  const seen = new Set<string>()
  const result: DioramaMemberItem[] = []
  for (const tid of item.taskIds) {
    const task = taskById.value.get(tid)
    if (!task) continue
    const member = memberById.value.get(task.creator_id)
    if (member && !seen.has(member.id)) {
      seen.add(member.id)
      result.push(member)
    }
  }
  return result.slice(0, 4)
})

const spotlightTasks = computed(() => {
  const item = spotlightItem.value
  if (!item) return []
  return Object.entries(item.tasks).map(([id, name]) => ({ id, name }))
})

function phaseTone(phase: DioramaConflictOverlayItem['phase']): string {
  if (phase === 'OPEN') return 'is-amber'
  if (phase === 'BLOCKED') return 'is-rose'
  if (phase === 'RUNNING' || phase === 'QUEUED') return 'is-blue'
  if (phase === 'DONE') return 'is-emerald'
  return 'is-neutral'
}

function selectBucket(next: FilterBucket) {
  filterBucket.value = next
  const targetPool = next === 'open' ? openItems.value : next === 'active' ? activeItems.value : doneItems.value
  if (targetPool[0]) emit('focus-conflict', targetPool[0], true)
}

function stepSpotlight(delta: -1 | 1) {
  const pool = effectivePool.value
  if (pool.length < 2) return
  const cur = Math.max(0, spotlightIndex.value)
  const next = pool[(cur + delta + pool.length) % pool.length]
  if (next) emit('focus-conflict', next, true)
}

function pickFromIndex(item: DioramaConflictOverlayItem) {
  filterBucket.value = bucketOf(item.phase)
  emit('focus-conflict', item, true)
}
</script>

<template>
  <div class="conflict-panel-4d">
    <!-- 顶部 3 格汇总健康仪表卡（兼具筛选功能） -->
    <div class="kpi-grid" role="group" aria-label="冲突状态汇总">
      <button
        type="button"
        class="kpi-card"
        :class="{ 'is-active': filterBucket === 'open' }"
        @click="selectBucket('open')"
      >
        <span class="kpi-num is-amber">{{ openItems.length }}</span>
        <span class="kpi-label">{{ mineOpenCount > 0 ? `待我确认 (${mineOpenCount})` : '待确认' }}</span>
      </button>
      <button
        type="button"
        class="kpi-card"
        :class="{ 'is-active': filterBucket === 'active' }"
        @click="selectBucket('active')"
      >
        <span class="kpi-num" :class="blockedCount > 0 ? 'is-rose' : 'is-blue'">{{ activeItems.length }}</span>
        <span class="kpi-label">{{ blockedCount > 0 ? '续跑受阻' : '跟进对齐' }}</span>
      </button>
      <button
        type="button"
        class="kpi-card"
        :class="{ 'is-active': filterBucket === 'done' }"
        @click="selectBucket('done')"
      >
        <span class="kpi-num is-emerald">{{ doneItems.length }}</span>
        <span class="kpi-label">已对齐</span>
      </button>
    </div>

    <!-- 空状态：全工作区无冲突 -->
    <div v-if="!conflicts.length" class="empty-conflict-card">
      <div class="empty-icon-wrap">
        <CheckCircleIcon :size="20" />
      </div>
      <strong>当前工作区无协同冲突</strong>
      <p>并行任务的互斥修改、跨模块观测与文档口径分歧会自动汇聚于此。</p>
      <button type="button" class="mini-pill-btn" :disabled="loading" @click="emit('refresh')">
        <RefreshCw :size="12" :class="{ 'is-spinning': loading }" />
        <span>同步状态</span>
      </button>
    </div>

    <template v-else>
      <!-- 中部：当前焦点巡检卡 -->
      <section v-if="spotlightItem" class="spotlight-card">
        <div class="spotlight-head">
          <span class="status-pill" :class="phaseTone(spotlightItem.phase)">
            <i class="status-dot" aria-hidden="true" />
            <span>焦点巡检 {{ spotlightIndex + 1 }} / {{ effectivePool.length }}</span>
          </span>
          <div class="spotlight-nav">
            <button
              type="button"
              class="nav-icon-btn"
              title="刷新冲突状态"
              aria-label="刷新冲突状态"
              :disabled="loading"
              @click="emit('refresh')"
            >
              <RefreshCw :size="12" :class="{ 'is-spinning': loading }" />
            </button>
            <button
              v-if="effectivePool.length > 1"
              type="button"
              class="nav-icon-btn"
              title="上一项"
              aria-label="上一项冲突"
              @click="stepSpotlight(-1)"
            >
              <ChevronLeft :size="13" />
            </button>
            <button
              v-if="effectivePool.length > 1"
              type="button"
              class="nav-icon-btn"
              title="下一项"
              aria-label="下一项冲突"
              @click="stepSpotlight(1)"
            >
              <ChevronRight :size="13" />
            </button>
          </div>
        </div>

        <div class="spotlight-meta">
          <span class="cat-pill">{{ spotlightItem.categoryLabel }}</span>
          <span class="file-chip" :title="spotlightItem.path">
            {{ spotlightItem.shortFile }}{{ spotlightItem.line == null ? '' : ':' + spotlightItem.line }}
          </span>
          <span v-if="spotlightItem.repoName && spotlightItem.moduleName" class="loc-chip">
            {{ spotlightItem.repoName }}/{{ spotlightItem.moduleName }}
          </span>
        </div>

        <h4 class="spotlight-question">{{ spotlightItem.question }}</h4>

        <div v-if="spotlightTasks.length" class="spotlight-tasks">
          <button
            v-for="task in spotlightTasks.slice(0, 3)"
            :key="task.id"
            type="button"
            class="task-chip-link"
            :title="`前往任务「${task.name}」`"
            @click="emit('open-task-chat', task.id, spotlightItem.version)"
          >
            <span class="task-chip-text">{{ task.name }}</span>
            <ExternalLink :size="10" class="task-chip-icon" />
          </button>
        </div>

        <div class="spotlight-actors-row">
          <div v-if="spotlightActors.length" class="actors-group">
            <div class="avatar-stack">
              <UserAvatar
                v-for="member in spotlightActors"
                :key="member.id"
                :display-name="member.display_name"
                :email="member.email"
                :user-id="member.id"
                :avatar-url="member.avatar_url"
                :avatar-svg="member.avatar_svg"
                :accent-color="member.color"
                size="xs"
                class="stacked-avatar"
              />
            </div>
            <span class="actors-label">关联成员</span>
          </div>
          <span v-else class="actors-label">
            {{ REVIEW_PHASE_LABELS[spotlightItem.phase] }} · {{ spotlightItem.taskIds.length }} 项任务
          </span>

          <button
            v-if="hasRepos && !isTheaterMode && spotlightItem.moduleIds.length"
            type="button"
            class="locate-link-btn"
            @click="emit('focus-conflict', spotlightItem, true)"
          >
            <Target :size="12" />
            <span>居中建筑</span>
          </button>
        </div>

        <button
          type="button"
          class="spotlight-primary-btn"
          :class="{ 'is-secondary': spotlightItem.phase !== 'OPEN' }"
          @click="emit('open-drawer', spotlightItem)"
        >
          <Scale :size="14" />
          <span>{{ spotlightItem.phase === 'OPEN' ? '打开裁决抽屉' : '查看验收详情' }}</span>
        </button>
      </section>

      <!-- 底部：全部冲突紧凑队列索引 -->
      <div class="index-section">
        <div class="index-head">
          <span>全部队列索引</span>
          <span class="index-count">{{ conflicts.length }}</span>
        </div>
        <div class="index-list">
          <button
            v-for="item in conflicts"
            :key="item.version"
            type="button"
            class="index-row"
            :class="{ 'is-active': spotlightItem?.version === item.version }"
            @mouseenter="emit('hover-conflict', item.version)"
            @mouseleave="emit('hover-conflict', null)"
            @click="pickFromIndex(item)"
          >
            <span class="index-dot" :class="phaseTone(item.phase)" aria-hidden="true" />
            <span class="index-question">{{ item.question }}</span>
            <span class="index-file" :title="item.path">{{ item.shortFile }}</span>
          </button>
        </div>
      </div>
    </template>
  </div>
</template>

<style scoped>
.conflict-panel-4d {
  display: flex;
  flex-direction: column;
  gap: 12px;
}

/* ─── 顶部 3 格汇总仪表卡 ─── */
.kpi-grid {
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr));
  gap: 6px;
}

.kpi-card {
  display: flex;
  flex-direction: column;
  gap: 2px;
  padding: 8px 9px;
  border-radius: 10px;
  border: 1px solid #e2e8f0;
  background: #ffffff;
  text-align: left;
  cursor: pointer;
  transition: border-color 150ms ease, background 150ms ease, box-shadow 150ms ease;
}

.kpi-card:hover {
  border-color: #cbd5e1;
  background: #fafdff;
}

.kpi-card.is-active {
  border-color: var(--color-primary-500, #0ea5e9);
  background: var(--color-primary-50, #f0f9ff);
  box-shadow: 0 2px 8px -4px rgba(14, 165, 233, 0.22);
}

.kpi-num {
  font-family: var(--font-mono);
  font-size: 16px;
  font-weight: 700;
  line-height: 1.2;
  color: #0f172a;
}

.kpi-num.is-amber { color: #d97706; }
.kpi-num.is-rose { color: #e11d48; }
.kpi-num.is-blue { color: #0284c7; }
.kpi-num.is-emerald { color: #059669; }

.kpi-label {
  font-size: 10.5px;
  font-weight: 500;
  color: #64748b;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

/* ─── 零冲突空态 ─── */
.empty-conflict-card {
  padding: 24px 14px;
  border-radius: 12px;
  border: 1px solid #e2e8f0;
  background: #ffffff;
  display: flex;
  flex-direction: column;
  align-items: center;
  text-align: center;
  gap: 7px;
}

.empty-icon-wrap {
  width: 36px;
  height: 36px;
  border-radius: 10px;
  background: #ecfdf5;
  color: #059669;
  display: inline-grid;
  place-items: center;
}

.empty-conflict-card strong {
  font-size: 13px;
  color: #0f172a;
}

.empty-conflict-card p {
  margin: 0;
  font-size: 11.5px;
  line-height: 1.5;
  color: #64748b;
}

.mini-pill-btn {
  margin-top: 4px;
  display: inline-flex;
  align-items: center;
  gap: 5px;
  height: 26px;
  padding: 0 11px;
  border-radius: 9999px;
  border: 1px solid #e2e8f0;
  background: #f8fafc;
  color: #475569;
  font-size: 11.5px;
  font-weight: 500;
  cursor: pointer;
}

.mini-pill-btn:hover:enabled {
  border-color: #bae6fd;
  background: #f0f9ff;
  color: #0369a1;
}

/* ─── 中部焦点巡检卡 ─── */
.spotlight-card {
  padding: 12px 13px;
  border-radius: 12px;
  border: 1px solid #bae6fd;
  background: #ffffff;
  box-shadow: 0 4px 14px -6px rgba(2, 132, 199, 0.16);
  display: flex;
  flex-direction: column;
  gap: 9px;
}

.spotlight-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}

.status-pill {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  padding: 2px 8px;
  border-radius: 9999px;
  font-size: 11px;
  font-weight: 600;
  background: #f1f5f9;
  color: #475569;
}

.status-pill.is-amber { background: #fef3c7; color: #b45309; }
.status-pill.is-rose { background: #ffe4e6; color: #be123c; }
.status-pill.is-blue { background: #e0f2fe; color: #0369a1; }
.status-pill.is-emerald { background: #ecfdf5; color: #047857; }

.status-dot {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: currentColor;
  flex-shrink: 0;
}

.spotlight-nav {
  display: inline-flex;
  align-items: center;
  gap: 4px;
}

.nav-icon-btn {
  display: inline-grid;
  place-items: center;
  width: 24px;
  height: 24px;
  border-radius: 9999px;
  border: 1px solid #e2e8f0;
  background: #ffffff;
  color: #475569;
  cursor: pointer;
  transition: all 150ms ease;
}

.nav-icon-btn:hover:enabled {
  border-color: #7dd3fc;
  background: #f0f9ff;
  color: #0369a1;
}

.spotlight-meta {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 5px;
}

.cat-pill {
  padding: 1px 7px;
  border-radius: 9999px;
  background: #f1f5f9;
  color: #475569;
  font-size: 10.5px;
  font-weight: 600;
}

.file-chip {
  padding: 1px 6px;
  border-radius: 5px;
  background: #f8fafc;
  border: 1px solid #e2e8f0;
  font-family: var(--font-mono);
  font-size: 10.5px;
  color: #334155;
  max-width: 170px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.loc-chip {
  font-family: var(--font-mono);
  font-size: 10.5px;
  color: #0369a1;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.spotlight-question {
  margin: 0;
  font-size: 13px;
  font-weight: 600;
  line-height: 1.48;
  color: #0f172a;
  overflow-wrap: anywhere;
}

.spotlight-tasks {
  display: flex;
  flex-wrap: wrap;
  gap: 5px;
}

.task-chip-link {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  max-width: 100%;
  padding: 3px 8px;
  border-radius: 7px;
  border: 1px solid #edf2f7;
  background: #f8fafc;
  color: #475569;
  font-size: 11px;
  cursor: pointer;
  transition: border-color 150ms ease, color 150ms ease, background 150ms ease;
}

.task-chip-link:hover {
  border-color: #bae6fd;
  background: #f0f9ff;
  color: #0369a1;
}

.task-chip-text {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  max-width: 190px;
}

.task-chip-icon {
  flex-shrink: 0;
  opacity: 0.7;
}

.spotlight-actors-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}

.actors-group {
  display: inline-flex;
  align-items: center;
  gap: 6px;
}

.avatar-stack {
  display: inline-flex;
  align-items: center;
}

.stacked-avatar {
  margin-left: -4px;
}

.stacked-avatar:first-child {
  margin-left: 0;
}

.actors-label {
  font-size: 11px;
  color: #64748b;
}

.locate-link-btn {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  border: 0;
  background: transparent;
  padding: 2px 6px;
  border-radius: 6px;
  color: #0284c7;
  font-size: 11px;
  font-weight: 500;
  cursor: pointer;
}

.locate-link-btn:hover {
  background: #f0f9ff;
}

.spotlight-primary-btn {
  width: 100%;
  height: 32px;
  border: 0;
  border-radius: 9999px;
  background: var(--color-primary-600, #0284c7);
  color: #ffffff;
  font-size: 12px;
  font-weight: 600;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  gap: 6px;
  cursor: pointer;
  box-shadow: 0 2px 6px rgba(2, 132, 199, 0.22);
  transition: background 150ms ease;
}

.spotlight-primary-btn:hover {
  background: var(--color-primary-700, #0369a1);
}

.spotlight-primary-btn.is-secondary {
  background: #f8fafc;
  color: #334155;
  border: 1px solid #cbd5e1;
  box-shadow: none;
}

.spotlight-primary-btn.is-secondary:hover {
  background: #f1f5f9;
  color: #0f172a;
}

/* ─── 底部紧凑队列索引 ─── */
.index-section {
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.index-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  font-size: 11px;
  font-weight: 600;
  color: #64748b;
  padding: 0 2px;
}

.index-count {
  font-family: var(--font-mono);
  font-size: 10.5px;
  color: #94a3b8;
}

.index-list {
  display: flex;
  flex-direction: column;
  gap: 4px;
}

.index-row {
  width: 100%;
  display: flex;
  align-items: center;
  gap: 7px;
  padding: 7px 9px;
  border-radius: 8px;
  border: 1px solid transparent;
  background: #ffffff;
  text-align: left;
  cursor: pointer;
  transition: border-color 150ms ease, background 150ms ease;
}

.index-row:hover {
  border-color: #e2e8f0;
  background: #fafdff;
}

.index-row.is-active {
  border-color: #7dd3fc;
  background: #f0f9ff;
}

.index-dot {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  flex-shrink: 0;
  background: #94a3b8;
}

.index-dot.is-amber { background: #f59e0b; }
.index-dot.is-rose { background: #e11d48; }
.index-dot.is-blue { background: #0284c7; }
.index-dot.is-emerald { background: #10b981; }

.index-question {
  flex: 1;
  min-width: 0;
  font-size: 11.5px;
  font-weight: 500;
  color: #0f172a;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.index-row.is-active .index-question {
  font-weight: 600;
}

.index-file {
  font-family: var(--font-mono);
  font-size: 10.5px;
  color: #64748b;
  max-width: 96px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  flex-shrink: 0;
}

.is-spinning {
  animation: spin-icon 0.9s linear infinite;
}

@keyframes spin-icon {
  from { transform: rotate(0deg); }
  to { transform: rotate(360deg); }
}
</style>
