<script setup lang="ts">
import DeliveryOrder from './DeliveryOrder.vue'
import { deliveryHasRebased, deliveryStatusMeta, deliveryTitle } from '@/composables/collaboration/delivery'
import { computed, proxyRefs, ref, watch } from 'vue'
import {
  AlertTriangle,
  ArrowRightIcon,
  CheckCircleIcon,
  ChevronRight,
  ExternalLink,
  FolderOpen,
  GitPullRequest,
  Loader2,
  Scale,
  ShieldCheck,
} from '@/components/icons'
import { listExpertReviews } from '@/services/collaborationApi'
import { jointCheckSummary } from '@/composables/collaboration/jointChecks'
import { REVIEW_PHASE_LABELS } from '@/composables/collaboration/useExpertReviewCenter'
import type { LocalCollaboration } from '@/composables/collaboration/useLocalCollaboration'
import type { ReviewEntry } from '@/types/collaboration'

const props = defineProps<{
  controller: LocalCollaboration
  workspaceId: string
  taskId: string
}>()

const emit = defineEmits<{
  'open-review': [version?: string]
  'open-workspace-reviews': []
  'open-diff': []
}>()

const c = computed(() => proxyRefs(props.controller))
const joint = computed(() => c.value.state?.joint || null)
const entries = ref<ReviewEntry[]>([])
let fetchEpoch = 0

const relevantEntries = computed(() =>
  entries.value.filter(row => row.anchor === props.taskId || props.taskId in row.tasks),
)

const otherWorkspaceOpenCount = computed(() =>
  entries.value.filter(
    row => row.phase === 'OPEN'
      && row.mine
      && row.anchor !== props.taskId
      && !(props.taskId in row.tasks),
  ).length,
)

const visible = computed(() => {
  const j = joint.value
  if (!j) return false
  if (j.expert || j.delivery) return true
  if (j.status === 'verified' || j.status === 'pending') return false
  return true
})

const canReceiveReviewed = computed(() =>
  Boolean(
    joint.value?.status === 'review'
    && !joint.value.accepted
    && c.value.driver
    && c.value.participating
    && ['DELIVERY_PENDING', 'READY'].includes(c.value.phase),
  ),
)

const canRework = computed(() =>
  Boolean(
    joint.value
    && ['unfinished', 'scope_mismatch'].includes(joint.value.status)
    && c.value.driver
    && c.value.participating
    && c.value.phase === 'DELIVERY_PENDING',
  ),
)

const readyDeliveries = computed(() => {
  if (!joint.value?.allow || c.value.phase !== 'READY') return []
  return (joint.value.delivery?.repositories || [])
    .map((repo) => {
      const local = c.value.local?.deliveries?.[repo.repository]
      if (!repo.tree || !local || local.tree !== repo.tree) return null
      return { repository: repo.repository, branch: local.branch, path: local.path }
    })
    .filter((item): item is { repository: string; branch: string; path: string } => Boolean(item))
})

const presentation = computed(() => {
  const j = joint.value
  if (!j) return null
  const hasEntries = relevantEntries.value.length > 0
  if (j.expert?.status === 'expert_pending' || j.status === 'expert_pending') {
    const openCount = relevantEntries.value.filter(row => row.phase === 'OPEN').length
    return {
      tone: 'is-amber',
      icon: 'scale',
      title: openCount > 1 ? `存在 ${openCount} 处互斥修改，待确认方案` : '存在互斥修改，待确认方案',
      desc: hasEntries ? '' : '确认采用方案后，其余任务自动对齐',
      cta: '去对比裁决',
      action: 'review' as const,
    }
  }
  if (j.expert?.status === 'expert_aligning' || j.status === 'expert_aligning') {
    return {
      tone: 'is-blue',
      icon: 'loading',
      title: '正在按已选方案对齐并行任务',
      desc: hasEntries ? '' : '对齐完成后即可审阅独立改动',
      cta: '查看进展',
      action: 'review' as const,
    }
  }
  if (j.expert?.status === 'expert_blocked' || j.status === 'expert_blocked') {
    return {
      tone: 'is-rose',
      icon: 'alert',
      title: '并行任务对齐受阻，需核查',
      desc: hasEntries ? '' : '请打开冲突验收查看受阻原因',
      cta: '查看诊断',
      action: 'review' as const,
    }
  }
  if (j.delivery && j.delivery.status !== 'ready') {
    const meta = deliveryStatusMeta(j.delivery)
    return {
      tone: meta.tone,
      icon: j.delivery.status === 'checking'
        ? 'loading'
        : meta.tone === 'is-rose'
          ? 'alert'
          : meta.tone === 'is-emerald'
            ? 'check'
            : 'pr',
      title: deliveryTitle(j.delivery),
      desc: '',
      cta: '查看详情',
      action: 'review' as const,
    }
  }
  if (j.status === 'verified' && j.delivery) {
    return { tone: 'is-emerald', icon: 'check', title: deliveryTitle(j.delivery), desc: '', cta: '查看详情', action: 'review' as const }
  }
  if (j.status === 'review') {
    if (j.accepted && c.value.phase === 'READY') {
      return {
        tone: 'is-emerald',
        icon: 'check',
        title: j.expert?.status === 'expert_aligned' ? '已对齐并接收至本机' : '独立改动已接收至本机',
        desc: '',
        cta: '查看结论',
        action: 'review' as const,
      }
    }
    const deliveryReady = Boolean(j.delivery && j.delivery.status === 'ready')
    return {
      tone: deliveryReady && deliveryHasRebased(j.delivery!) ? 'is-blue' : 'is-amber',
      icon: deliveryReady ? 'pr' : 'shield',
      title: j.delivery ? deliveryTitle(j.delivery) : j.expert?.status === 'expert_aligned' ? '已按方案对齐，待接收至本机' : '业务行为待确认',
      desc: jointCheckSummary(j.checks),
      cta: canReceiveReviewed.value ? '接收到本机审阅' : '查看验收',
      action: canReceiveReviewed.value ? ('receive' as const) : ('review' as const),
    }
  }
  if (['unfinished', 'scope_mismatch'].includes(j.status)) {
    return {
      tone: 'is-rose',
      icon: 'alert',
      title: j.status === 'scope_mismatch' ? '改动超出任务范围' : '本轮独立改动未完成',
      desc: '可查看校验明细或退回至本轮开工前快照',
      cta: canRework.value ? '查看 / 退回' : '查看校验',
      action: 'review' as const,
    }
  }
  const fallbackLabels: Record<string, string> = {
    weakened: '受保护断言已变化',
    overlap: '并行修改重叠',
    syntax: '联合语法校验未通过',
    regression: '原有测试未通过',
    order_conflict: '组合顺序影响结果',
    semantic_conflict: '并行改动组合后未通过验证',
    independent_failed: '独立检查未通过',
  }
  const failed = j.checks.find(check => check.status === 'failed')
  return {
    tone: 'is-amber',
    icon: 'alert',
    title: fallbackLabels[j.status] || '联合校验待确认',
    desc: failed?.failures?.[0] || failed?.diagnostics?.[0] || `涉及 ${j.paths.length} 个文件`,
    cta: '查看详情',
    action: 'review' as const,
  }
})

function shortFile(path: string): string {
  return path.split('/').pop() || path
}

async function handlePrimaryAction() {
  const p = presentation.value
  if (!p) return
  if (p.action === 'receive') {
    await c.value.receiveReviewed()
    return
  }
  emit('open-review', joint.value?.expert?.version)
}

watch(
  () => [props.workspaceId, props.taskId, joint.value?.expert?.version, joint.value?.expert?.status, joint.value?.status] as const,
  async ([ws, tid, expertVersion]) => {
    const seq = ++fetchEpoch
    if (!ws || !tid || !joint.value?.expert) {
      entries.value = []
      return
    }
    try {
      const list = await listExpertReviews(ws)
      if (seq === fetchEpoch) entries.value = list
    } catch {
      if (seq === fetchEpoch && !expertVersion) entries.value = []
    }
  },
  { immediate: true },
)
</script>

<template>
  <section
    v-if="visible && presentation"
    class="joint-timeline-card"
    :class="presentation.tone"
    data-testid="collaboration-joint-card"
    aria-label="本轮联合校验结果"
  >
    <div class="card-main-row">
      <span class="card-icon" aria-hidden="true">
        <Scale v-if="presentation.icon === 'scale'" :size="16" />
        <Loader2 v-else-if="presentation.icon === 'loading'" :size="16" class="spin" />
        <CheckCircleIcon v-else-if="presentation.icon === 'check'" :size="16" />
        <GitPullRequest v-else-if="presentation.icon === 'pr'" :size="16" />
        <ShieldCheck v-else-if="presentation.icon === 'shield'" :size="16" />
        <AlertTriangle v-else :size="16" />
      </span>

      <div class="card-copy">
        <strong class="card-title">{{ presentation.title }}</strong>
        <p v-if="presentation.desc" class="card-desc">{{ presentation.desc }}</p>
      </div>

      <div class="card-actions">
        <button type="button" class="card-ghost-btn" @click="emit('open-diff')">
          变更差异
        </button>
        <button
          type="button"
          class="card-primary-btn"
          :disabled="c.busy"
          @click="handlePrimaryAction"
        >
          {{ presentation.cta }}
        </button>
      </div>
    </div>

    <DeliveryOrder v-if="joint?.delivery?.repositories.length" :plan="joint.delivery" compact />
    <div v-if="readyDeliveries.length" class="pr-delivery-bar">
      <div v-for="item in readyDeliveries" :key="item.repository" class="pr-delivery-row">
        <div class="pr-delivery-info">
          <FolderOpen :size="14" class="pr-folder-icon" />
          <span class="pr-delivery-label">独立 PR 工作区</span>
          <code class="pr-branch-tag">{{ item.branch }}</code>
        </div>
        <button
          type="button"
          class="pr-open-btn pr-folder"
          @click="c.openDirectory(item.repository)"
        >
          <span>打开 PR 目录</span>
          <ExternalLink :size="12" />
        </button>
      </div>
    </div>
    <div v-if="relevantEntries.length" class="card-conflict-list">
      <button
        v-for="row in relevantEntries.slice(0, 3)"
        :key="row.version"
        type="button"
        class="card-conflict-item"
        @click="emit('open-review', row.version)"
      >
        <span class="conflict-question">{{ row.question }}</span>
        <span class="conflict-meta">
          <span class="conflict-file">{{ shortFile(row.path) }}{{ row.line == null ? '' : ':' + row.line }}</span>
          <span class="conflict-phase" :class="`is-${row.phase.toLowerCase()}`">
            {{ REVIEW_PHASE_LABELS[row.phase] }}
          </span>
          <ChevronRight :size="14" class="conflict-arrow" />
        </span>
      </button>
    </div>

    <div v-if="otherWorkspaceOpenCount > 0" class="card-ws-footer">
      <span>工作区其他任务另有 {{ otherWorkspaceOpenCount }} 项待你确认</span>
      <button type="button" class="ws-link-btn" @click="emit('open-workspace-reviews')">
        查看全部
        <ArrowRightIcon :size="12" />
      </button>
    </div>
  </section>
</template>

<style scoped>
.joint-timeline-card {
  width: 100%;
  max-width: 780px;
  margin: 12px auto 4px;
  flex-shrink: 0;
  border-radius: 14px;
  border: 1px solid #e2e8f0;
  background: #ffffff;
  box-shadow: 0 2px 10px -4px rgba(15, 23, 42, 0.08), 0 1px 2px rgba(15, 23, 42, 0.03);
  overflow: hidden;
}

.card-main-row {
  display: flex;
  align-items: center;
  gap: 12px;
  padding: 12px 16px;
  flex-wrap: wrap;
}

.card-icon {
  width: 32px;
  height: 32px;
  border-radius: 10px;
  background: #f1f5f9;
  color: #475569;
  display: inline-grid;
  place-items: center;
  flex-shrink: 0;
}

.joint-timeline-card.is-amber .card-icon { background: #fef3c7; color: #b45309; }
.joint-timeline-card.is-blue .card-icon { background: #e0f2fe; color: #0284c7; }
.joint-timeline-card.is-emerald .card-icon { background: #ecfdf5; color: #059669; }
.joint-timeline-card.is-rose .card-icon { background: #fef2f2; color: #b91c1c; }

.card-copy {
  flex: 1;
  min-width: 200px;
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.card-title {
  font-size: 13.5px;
  font-weight: 600;
  color: var(--color-text-title, #0f172a);
}

.card-desc {
  margin: 0;
  font-size: 12px;
  line-height: 1.5;
  color: var(--color-text-muted, #64748b);
}

.card-actions {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-shrink: 0;
}

.card-ghost-btn {
  padding: 5px 12px;
  border-radius: 9999px;
  border: 1px solid #e2e8f0;
  background: #ffffff;
  color: #475569;
  font-size: 12px;
  font-weight: 500;
  cursor: pointer;
  transition: background 150ms ease, border-color 150ms ease, color 150ms ease;
}

.pr-delivery-bar {
  border-top: 1px solid #e0f2fe;
  background: #f0f9ff;
  padding: 9px 16px;
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.pr-delivery-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  flex-wrap: wrap;
}

.pr-delivery-info {
  display: inline-flex;
  align-items: center;
  gap: 7px;
  min-width: 0;
  flex-wrap: wrap;
}

.pr-folder-icon {
  color: #0284c7;
  flex-shrink: 0;
}

.pr-delivery-label {
  font-size: 12px;
  font-weight: 600;
  color: #0c4a6e;
}

.pr-branch-tag {
  padding: 2px 8px;
  border-radius: 6px;
  border: 1px solid #bae6fd;
  background: #ffffff;
  color: #0369a1;
  font-family: var(--font-mono);
  font-size: 11.5px;
  font-weight: 600;
  overflow-wrap: anywhere;
}

.pr-open-btn {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  padding: 4px 11px;
  border-radius: 9999px;
  border: 1px solid #7dd3fc;
  background: #ffffff;
  color: #0369a1;
  font-size: 12px;
  font-weight: 600;
  cursor: pointer;
  flex-shrink: 0;
  transition: background 150ms ease, border-color 150ms ease, color 150ms ease;
}

.pr-open-btn:hover {
  background: #0284c7;
  border-color: #0284c7;
  color: #ffffff;
}

.card-ghost-btn:hover {
  background: #f0f9ff;
  border-color: #bae6fd;
  color: #0369a1;
}

.card-primary-btn {
  padding: 6px 14px;
  border: 0;
  border-radius: 9999px;
  background: var(--color-primary-600, #0284c7);
  color: #ffffff;
  font-size: 12px;
  font-weight: 600;
  cursor: pointer;
  white-space: nowrap;
  box-shadow: 0 1px 4px rgba(2, 132, 199, 0.22);
  transition: background 150ms ease;
}

.card-primary-btn:hover:enabled {
  background: var(--color-primary-700, #0369a1);
}

.card-primary-btn:disabled {
  opacity: 0.55;
  cursor: not-allowed;
}

.card-conflict-list {
  border-top: 1px solid #f1f5f9;
  display: flex;
  flex-direction: column;
}

.card-conflict-item {
  width: 100%;
  border: 0;
  border-bottom: 1px solid #f8fafc;
  background: transparent;
  padding: 9px 16px;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  text-align: left;
  cursor: pointer;
  transition: background 150ms ease;
}

.card-conflict-item:last-child {
  border-bottom: 0;
}

.card-conflict-item:hover {
  background: #f8fafc;
}

.conflict-question {
  font-size: 12.5px;
  font-weight: 500;
  color: var(--color-text-title, #0f172a);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  min-width: 0;
  flex: 1;
}

.conflict-meta {
  display: inline-flex;
  align-items: center;
  gap: 8px;
  flex-shrink: 0;
  font-size: 11.5px;
}

.conflict-file {
  font-family: var(--font-mono);
  color: #64748b;
}

.conflict-phase {
  font-weight: 500;
  color: #64748b;
}

.conflict-phase.is-open { color: #b45309; }
.conflict-phase.is-queued,
.conflict-phase.is-running { color: #0284c7; }
.conflict-phase.is-blocked { color: #b91c1c; }
.conflict-phase.is-done { color: #047857; }

.conflict-arrow {
  color: #94a3b8;
}

.card-ws-footer {
  padding: 8px 16px;
  background: #fbfcfe;
  border-top: 1px solid #f1f5f9;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  font-size: 12px;
  color: #64748b;
}

.ws-link-btn {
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
}

.ws-link-btn:hover {
  background: #f0f9ff;
}
</style>
