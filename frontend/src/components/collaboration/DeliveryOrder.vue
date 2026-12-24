<script setup lang="ts">
import { computed, ref } from 'vue'
import {
  AlertTriangle,
  ArrowRightIcon,
  CheckCircleIcon,
  ChevronDown,
  FileCode,
  GitBranch,
  Link,
  ListOrdered,
  Loader2,
  ShieldCheck,
} from '@/components/icons'
import { deliveryStatusMeta, deliveryTitle } from '@/composables/collaboration/delivery'
import type { DeliveryPlan, DeliveryTrial } from '@/types/collaboration'

type RepoDelivery = DeliveryPlan['repositories'][number]
type NodeState = 'merged' | 'current-ready' | 'current-waiting' | 'waiting' | 'upcoming'

const props = defineProps<{
  plan: DeliveryPlan
  compact?: boolean
}>()

const expandedRepos = ref<Record<string, boolean>>({})

const name = (id: string) => props.plan.names[id] || '关联任务'
const title = computed(() => deliveryTitle(props.plan))
const statusMeta = computed(() => deliveryStatusMeta(props.plan))

const verdictLabel: Record<DeliveryTrial['status'], string> = {
  clean: '无文本冲突',
  conflict: '代码冲突',
  different: '结果不一致',
  failed: '验证失败',
}

function nodeState(repo: RepoDelivery, id: string): NodeState {
  if (repo.merged.includes(id)) return 'merged'
  if (id === props.plan.task) {
    return repo.waiting.length === 0 && repo.status === 'ready' ? 'current-ready' : 'current-waiting'
  }
  if (repo.waiting.includes(id)) return 'waiting'
  return 'upcoming'
}

function trialSummary(trials: DeliveryTrial[]) {
  const clean = trials.filter(t => t.status === 'clean').length
  const failed = trials.filter(t => t.status === 'failed' || t.status === 'different').length
  const conflict = trials.filter(t => t.status === 'conflict').length
  return { clean, conflict, failed }
}

const rows = computed(() =>
  props.plan.repositories.map((repo) => {
    const conflicts = repo.trials.filter(t => t.status === 'conflict')
    const paths = [...new Set(conflicts.flatMap(t => t.files || []))]
    const depends = repo.edges.filter(([, to]) => to === props.plan.task)
    const position = repo.order.indexOf(props.plan.task)
    const reason = repo.status === 'merged'
      ? '改动已在目标分支'
      : ['conflict', 'cycle', 'failed'].includes(repo.status)
        ? '存在阻塞项，请先核对'
        : repo.limited
          ? '组合较多或试合超时，按业务依赖与改动复杂度排序'
          : conflicts.length
            ? `直接合入有 ${conflicts.length} 种顺序冲突`
            : repo.trials.length > 1
              ? `${repo.trials.length} 种顺序均已试合`
              : '已按最新提交试合'
    return {
      ...repo,
      depends,
      paths,
      reason,
      position,
      summary: trialSummary(repo.trials),
      conflictFiles: paths.length ? paths : repo.status === 'conflict' ? repo.files : [],
      conflictFilesLabel: paths.length ? '冲突文件' : '待核对文件',
    }
  }),
)

const primaryPosition = computed(() => {
  const first = rows.value[0]
  if (!first || first.position < 0 || first.order.length < 2) return ''
  return `第 ${first.position + 1} / ${first.order.length} 顺位`
})

function toggleTrials(repository: string) {
  expandedRepos.value = {
    ...expandedRepos.value,
    [repository]: !expandedRepos.value[repository],
  }
}

function isTrialsOpen(repository: string): boolean {
  return Boolean(expandedRepos.value[repository])
}
</script>

<template>
  <section
    class="delivery-order"
    :class="[statusMeta.tone, { 'is-compact': compact }]"
    data-testid="delivery-order"
    aria-label="合入顺序与试合结论"
  >
    <!-- 抽屉完整视图抬头 -->
    <header v-if="!compact" class="order-head">
      <div class="head-badges">
        <span class="status-pill" :class="statusMeta.tone">
          <Loader2 v-if="plan.status === 'checking'" :size="12" class="spin" />
          <CheckCircleIcon v-else-if="statusMeta.tone === 'is-emerald'" :size="12" />
          <AlertTriangle v-else-if="statusMeta.tone === 'is-rose'" :size="12" />
          <i v-else class="status-dot" aria-hidden="true" />
          <span>{{ statusMeta.badge }}</span>
        </span>
        <span v-if="primaryPosition" class="rank-pill">{{ primaryPosition }}</span>
      </div>
      <h3 class="order-title">{{ title }}</h3>
    </header>

    <div v-for="repo in rows" :key="repo.repository" class="delivery-repo">
      <!-- 水平合入顺序轨道 -->
      <div class="order-rail" :class="{ 'is-compact-rail': compact }">
        <div class="rail-steps" role="list" aria-label="建议合入顺序">
          <template v-for="(id, index) in repo.order" :key="id">
            <span v-if="index > 0" class="rail-arrow" aria-hidden="true">
              <ArrowRightIcon :size="compact ? 12 : 13" />
            </span>
            <span
              class="rail-node"
              :class="`is-${nodeState(repo, id)}`"
              role="listitem"
            >
              <span class="node-marker" aria-hidden="true">
                <CheckCircleIcon v-if="repo.merged.includes(id)" :size="compact ? 12 : 13" aria-label="已合入" />
                <span v-else class="node-index">{{ index + 1 }}</span>
              </span>
              <span class="node-name">{{ name(id) }}</span>
              <span
                v-if="!compact && nodeState(repo, id) === 'current-ready'"
                class="node-tag is-ready"
              >本任务 · 可提交</span>
              <span
                v-else-if="!compact && nodeState(repo, id) === 'current-waiting'"
                class="node-tag is-current"
              >当前任务</span>
              <span
                v-else-if="!compact && nodeState(repo, id) === 'waiting'"
                class="node-tag is-waiting"
              >需先合入</span>
              <span
                v-else-if="!compact && nodeState(repo, id) === 'merged'"
                class="node-tag is-merged"
              >已合入</span>
            </span>
          </template>
        </div>

        <!-- 基线分支 / 结论 / 独立测试状态 -->
        <div class="rail-facts">
          <span class="branch-chip">
            <GitBranch :size="11" />
            <span>{{ repo.branch }}</span>
            <span class="chip-sep">·</span>
            <code>{{ repo.target.slice(0, 8) }}</code>
          </span>
          <span class="fact-reason">{{ repo.reason }}</span>
          <span v-if="repo.tests === 'passed'" class="test-pill is-passed">
            <ShieldCheck :size="11" />
            <span>独立测试通过</span>
          </span>
          <span v-else-if="repo.tests === 'unknown' && repo.status !== 'merged'" class="test-pill is-unknown">
            <span>业务待核对</span>
          </span>
          <span v-else-if="repo.tests === 'failed'" class="test-pill is-failed">
            <AlertTriangle :size="11" />
            <span>独立测试未通过</span>
          </span>
        </div>
      </div>

      <!-- 抽屉完整视图：依赖依据、冲突文件与推演矩阵 -->
      <template v-if="!compact">
        <div v-if="repo.depends.length || repo.conflictFiles.length" class="evidence-grid">
          <div v-if="repo.conflictFiles.length" class="evidence-block">
            <span class="evidence-label">
              <FileCode :size="12" />
              <span>{{ repo.conflictFilesLabel }}</span>
            </span>
            <div class="file-chips">
              <code v-for="file in repo.conflictFiles" :key="file" class="file-chip">{{ file }}</code>
            </div>
          </div>

          <div v-if="repo.depends.length" class="evidence-block is-deps">
            <span class="evidence-label">
              <Link :size="12" />
              <span>代码依赖顺序</span>
            </span>
            <div class="dep-list">
              <div v-for="edge in repo.depends" :key="edge.join('/')" class="dep-row">
                <span class="dep-copy">
                  依赖「<strong>{{ name(edge[0]) }}</strong>」的
                  <code class="symbol-chip">{{ edge[2] }}</code>
                </span>
                <span
                  class="dep-state"
                  :class="repo.merged.includes(edge[0]) ? 'is-merged' : 'is-waiting'"
                >
                  {{ repo.merged.includes(edge[0]) ? '已合入' : '需先合入' }}
                </span>
              </div>
            </div>
          </div>
        </div>

        <div v-if="repo.trials.length" class="trials-panel">
          <button
            type="button"
            class="trials-toggle-btn"
            :aria-expanded="isTrialsOpen(repo.repository)"
            @click="toggleTrials(repo.repository)"
          >
            <span class="trials-toggle-left">
              <ListOrdered :size="13" />
              <span>查看 {{ repo.trials.length }} 种合入顺序推演</span>
            </span>
            <span class="trials-toggle-right">
              <span v-if="repo.summary.clean" class="mini-stat is-clean">{{ repo.summary.clean }} 种无冲突</span>
              <span v-if="repo.summary.conflict" class="mini-stat is-conflict">{{ repo.summary.conflict }} 种代码冲突</span>
              <span v-if="repo.summary.failed" class="mini-stat is-failed">{{ repo.summary.failed }} 种异常</span>
              <ChevronDown
                :size="14"
                class="trials-chevron"
                :class="{ 'is-open': isTrialsOpen(repo.repository) }"
              />
            </span>
          </button>

          <div v-if="isTrialsOpen(repo.repository)" class="trials-list">
            <div
              v-for="(trial, idx) in repo.trials"
              :key="trial.order.join('/')"
              class="trial-row"
            >
              <span class="trial-idx">{{ String(idx + 1).padStart(2, '0') }}</span>
              <div class="trial-seq">
                <template v-for="(tid, stepIdx) in trial.order" :key="tid">
                  <span v-if="stepIdx > 0" class="trial-sep" aria-hidden="true">→</span>
                  <span
                    class="trial-node"
                    :class="{
                      'is-self': tid === plan.task,
                      'is-blocker': trial.status !== 'clean' && trial.at === tid,
                    }"
                  >
                    {{ name(tid) }}
                  </span>
                </template>
              </div>
              <span class="trial-verdict" :class="`is-${trial.status}`">
                {{ verdictLabel[trial.status] || trial.status }}
              </span>
            </div>
          </div>
        </div>
      </template>
    </div>
  </section>
</template>

<style scoped>
.delivery-order {
  border: 1px solid #e2e8f0;
  border-radius: 14px;
  background: #ffffff;
  padding: 16px 18px;
  display: flex;
  flex-direction: column;
  gap: 14px;
  box-shadow: 0 2px 10px -4px rgba(15, 23, 42, 0.05);
}

.delivery-order.is-compact {
  margin: 0 16px 12px;
  padding: 0;
  border: 0;
  border-radius: 0;
  background: transparent;
  box-shadow: none;
  gap: 8px;
}

/* ─── 完整视图抬头 ─── */
.order-head {
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.head-badges {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 6px;
}

.status-pill {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  padding: 3px 9px;
  border-radius: 9999px;
  font-size: 11.5px;
  font-weight: 600;
  border: 1px solid #e2e8f0;
  background: #f8fafc;
  color: #475569;
}

.status-pill.is-amber {
  border-color: #fde68a;
  background: #fffbeb;
  color: #b45309;
}

.status-pill.is-blue {
  border-color: #bae6fd;
  background: #f0f9ff;
  color: #0369a1;
}

.status-pill.is-emerald {
  border-color: #a7f3d0;
  background: #ecfdf5;
  color: #047857;
}

.status-pill.is-rose {
  border-color: #fecdd3;
  background: #fff1f2;
  color: #be123c;
}

.status-dot {
  width: 6px;
  height: 6px;
  border-radius: 9999px;
  background: currentColor;
}

.rank-pill {
  display: inline-flex;
  align-items: center;
  padding: 3px 9px;
  border-radius: 9999px;
  background: #f1f5f9;
  color: #475569;
  font-size: 11.5px;
  font-weight: 600;
  font-family: var(--font-mono);
}

.order-title {
  margin: 0;
  font-size: 15px;
  font-weight: 600;
  line-height: 1.45;
  color: #0f172a;
}

.delivery-repo {
  display: flex;
  flex-direction: column;
  gap: 12px;
}

.delivery-order.is-compact .delivery-repo {
  gap: 0;
}

.delivery-repo + .delivery-repo {
  padding-top: 12px;
  border-top: 1px solid #f1f5f9;
}

/* ─── 合入顺序轨道 ─── */
.order-rail {
  border-radius: 12px;
  border: 1px solid #e2e8f0;
  background: #f8fafc;
  padding: 12px 14px;
  display: flex;
  flex-direction: column;
  gap: 10px;
}

.order-rail.is-compact-rail {
  border-radius: 10px;
  border-color: #edf2f7;
  background: #f8fafc;
  padding: 10px 12px;
  gap: 8px;
}

.rail-steps {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 6px;
}

.rail-arrow {
  display: inline-flex;
  align-items: center;
  color: #94a3b8;
  flex-shrink: 0;
}

.rail-node {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 4px 10px 4px 6px;
  border-radius: 9px;
  border: 1px solid #e2e8f0;
  background: #ffffff;
  color: #334155;
  font-size: 12.5px;
  font-weight: 500;
  line-height: 1.35;
  max-width: 100%;
}

.order-rail.is-compact-rail .rail-node {
  padding: 3px 8px 3px 5px;
  border-radius: 7px;
  font-size: 12px;
  gap: 5px;
}

.rail-node.is-merged {
  border-color: #a7f3d0;
  background: #ecfdf5;
  color: #047857;
}

.rail-node.is-waiting {
  border-color: #fde68a;
  background: #ffffff;
  color: #1e293b;
}

.rail-node.is-current-waiting,
.rail-node.is-current-ready {
  border-color: #7dd3fc;
  background: #f0f9ff;
  color: #0c4a6e;
  font-weight: 600;
  box-shadow: 0 1px 4px rgba(2, 132, 199, 0.12);
}

.rail-node.is-current-ready {
  border-color: #0284c7;
}

.node-marker {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  flex-shrink: 0;
}

.node-index {
  width: 17px;
  height: 17px;
  border-radius: 9999px;
  background: #e2e8f0;
  color: #475569;
  font-family: var(--font-mono);
  font-size: 10.5px;
  font-weight: 700;
  display: inline-flex;
  align-items: center;
  justify-content: center;
}

.order-rail.is-compact-rail .node-index {
  width: 15px;
  height: 15px;
  font-size: 10px;
}

.rail-node.is-waiting .node-index {
  background: #fef3c7;
  color: #b45309;
}

.rail-node.is-current-waiting .node-index,
.rail-node.is-current-ready .node-index {
  background: #0284c7;
  color: #ffffff;
}

.node-name {
  overflow-wrap: anywhere;
}

.node-tag {
  padding: 1px 6px;
  border-radius: 9999px;
  font-size: 10.5px;
  font-weight: 600;
  flex-shrink: 0;
}

.node-tag.is-merged { background: #d1fae5; color: #047857; }
.node-tag.is-waiting { background: #fef3c7; color: #b45309; }
.node-tag.is-current { background: #e0f2fe; color: #0369a1; }
.node-tag.is-ready { background: #0284c7; color: #ffffff; }

/* ─── 元信息底栏 ─── */
.rail-facts {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 6px 10px;
  font-size: 11.5px;
  color: #64748b;
}

.branch-chip {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  padding: 2px 7px;
  border-radius: 6px;
  border: 1px solid #e2e8f0;
  background: #ffffff;
  color: #475569;
  font-family: var(--font-mono);
  font-size: 11px;
}

.branch-chip code {
  font-family: inherit;
  color: #0369a1;
  font-weight: 600;
}

.chip-sep {
  color: #cbd5e1;
}

.fact-reason {
  color: #475569;
}

.test-pill {
  margin-left: auto;
  display: inline-flex;
  align-items: center;
  gap: 4px;
  padding: 2px 8px;
  border-radius: 9999px;
  font-size: 11px;
  font-weight: 600;
}

.test-pill.is-passed {
  background: #ecfdf5;
  color: #047857;
}

.test-pill.is-unknown {
  background: #fffbeb;
  color: #b45309;
}

.test-pill.is-failed {
  background: #fff1f2;
  color: #be123c;
}

/* ─── 冲突文件 & 依赖结构区 ─── */
.evidence-grid {
  display: flex;
  flex-direction: column;
  gap: 10px;
}

.evidence-block {
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.evidence-label {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  font-size: 11.5px;
  font-weight: 600;
  color: #64748b;
}

.file-chips {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
}

.file-chip {
  padding: 3px 9px;
  border-radius: 7px;
  border: 1px solid #e2e8f0;
  background: #f8fafc;
  color: #0f172a;
  font-family: var(--font-mono);
  font-size: 11.5px;
}

.dep-list {
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.dep-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  padding: 7px 11px;
  border-radius: 9px;
  border: 1px solid #edf2f7;
  background: #fbfcfe;
  font-size: 12px;
  color: #475569;
}

.dep-copy {
  display: inline-flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 4px;
  min-width: 0;
}

.dep-copy strong {
  color: #0f172a;
  font-weight: 600;
}

.symbol-chip {
  padding: 1px 6px;
  border-radius: 5px;
  background: #f0f9ff;
  border: 1px solid #e0f2fe;
  color: #0369a1;
  font-family: var(--font-mono);
  font-size: 11.5px;
}

.dep-state {
  padding: 2px 8px;
  border-radius: 9999px;
  font-size: 11px;
  font-weight: 600;
  flex-shrink: 0;
}

.dep-state.is-waiting {
  background: #fffbeb;
  color: #b45309;
}

.dep-state.is-merged {
  background: #ecfdf5;
  color: #047857;
}

/* ─── 合入顺序推演折叠区 ─── */
.trials-panel {
  border: 1px solid #e2e8f0;
  border-radius: 10px;
  background: #ffffff;
  overflow: hidden;
}

.trials-toggle-btn {
  width: 100%;
  border: 0;
  background: #f8fafc;
  padding: 9px 12px;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  cursor: pointer;
  color: #334155;
  font-size: 12px;
  font-weight: 600;
  transition: background 150ms ease, color 150ms ease;
}

.trials-toggle-btn:hover {
  background: #f1f5f9;
  color: #0f172a;
}

.trials-toggle-left,
.trials-toggle-right {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
}

.mini-stat {
  padding: 1px 7px;
  border-radius: 9999px;
  font-size: 11px;
  font-weight: 600;
}

.mini-stat.is-clean { background: #ecfdf5; color: #047857; }
.mini-stat.is-conflict { background: #fffbeb; color: #b45309; }
.mini-stat.is-failed { background: #fff1f2; color: #be123c; }

.trials-chevron {
  color: #64748b;
  transition: transform 180ms ease;
}

.trials-chevron.is-open {
  transform: rotate(180deg);
}

.trials-list {
  border-top: 1px solid #edf2f7;
  display: flex;
  flex-direction: column;
}

.trial-row {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 8px 12px;
  border-bottom: 1px solid #f1f5f9;
  font-size: 12px;
}

.trial-row:last-child {
  border-bottom: 0;
}

.trial-idx {
  font-family: var(--font-mono);
  font-size: 11px;
  color: #94a3b8;
  flex-shrink: 0;
  width: 18px;
}

.trial-seq {
  flex: 1;
  min-width: 0;
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 4px;
}

.trial-sep {
  color: #cbd5e1;
  font-size: 11px;
}

.trial-node {
  padding: 1px 6px;
  border-radius: 5px;
  background: #f8fafc;
  color: #334155;
  font-size: 11.5px;
}

.trial-node.is-self {
  background: #f0f9ff;
  color: #0369a1;
  font-weight: 600;
}

.trial-node.is-blocker {
  background: #fffbeb;
  color: #b45309;
  box-shadow: inset 0 0 0 1px #fde68a;
}

.trial-verdict {
  padding: 2px 8px;
  border-radius: 9999px;
  font-size: 11px;
  font-weight: 600;
  flex-shrink: 0;
}

.trial-verdict.is-clean { background: #ecfdf5; color: #047857; }
.trial-verdict.is-conflict { background: #fffbeb; color: #b45309; }
.trial-verdict.is-different { background: #fffbeb; color: #b45309; }
.trial-verdict.is-failed { background: #fff1f2; color: #be123c; }

.spin {
  animation: delivery-spin 0.9s linear infinite;
}

@keyframes delivery-spin {
  to { transform: rotate(360deg); }
}
</style>
