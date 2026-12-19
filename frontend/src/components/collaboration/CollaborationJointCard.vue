<script setup lang="ts">
import { computed, proxyRefs, ref, watch } from 'vue'
import {
  AlertTriangle,
  ArrowRightIcon,
  CheckCircleIcon,
  ChevronRight,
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
  if (j.expert) return true
  if (j.status === 'verified' || j.status === 'pending') return false
  return true
})

const canReceiveReviewed = computed(() =>
  Boolean(
    joint.value?.status === 'review'
    && !joint.value.accepted
    && c.value.driver
    && c.value.participating
    && c.value.phase === 'DELIVERY_PENDING',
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

const presentation = computed(() => {
  const j = joint.value
  if (!j) return null
  if (j.expert?.status === 'expert_pending' || j.status === 'expert_pending') {
    const openCount = relevantEntries.value.filter(row => row.phase === 'OPEN').length
    return {
      tone: 'is-amber',
      icon: 'scale',
      title: openCount > 1 ? `本轮发现 ${openCount} 处互斥修改，待专家确认` : '本轮发现互斥修改，待专家确认',
      desc: '在右侧协作抽屉中对比方案并确认标准，其余并行任务将自动对齐。',
      cta: '去对比裁决',
      action: 'review' as const,
    }
  }
  if (j.expert?.status === 'expert_aligning' || j.status === 'expert_aligning') {
    return {
      tone: 'is-blue',
      icon: 'loading',
      title: '正在按验收标准自动对齐并行任务',
      desc: '获选方案保留获批实现，其余任务正在受约束续跑并核对独立改动。',
      cta: '查看进展',
      action: 'review' as const,
    }
  }
  if (j.expert?.status === 'expert_blocked' || j.status === 'expert_blocked') {
    return {
      tone: 'is-rose',
      icon: 'alert',
      title: '受约束续跑需要核查',
      desc: '部分参与任务在对齐或补修检查时受阻，请打开抽屉查看诊断详情。',
      cta: '查看诊断',
      action: 'review' as const,
    }
  }
  if (j.status === 'review') {
    if (j.accepted && c.value.phase === 'READY') {
      return {
        tone: 'is-emerald',
        icon: 'check',
        title: j.expert?.status === 'expert_aligned' ? '互斥验收已对齐，独立改动已接收至本机' : '独立改动已接收至本机',
        desc: '可在变更差异中复核本任务独立补丁，或随时查看验收结论。',
        cta: '查看结论',
        action: 'review' as const,
      }
    }
    return {
      tone: 'is-amber',
      icon: 'shield',
      title: j.expert?.status === 'expert_aligned' ? '已按验收结论对齐，待审阅独立改动' : '业务行为待确认',
      desc: `${jointCheckSummary(j.checks)}。接收前请核对业务行为。`,
      cta: canReceiveReviewed.value ? '接收到本机审阅' : '查看验收',
      action: canReceiveReviewed.value ? ('receive' as const) : ('review' as const),
    }
  }
  if (['unfinished', 'scope_mismatch'].includes(j.status)) {
    return {
      tone: 'is-rose',
      icon: 'alert',
      title: j.status === 'scope_mismatch' ? '检测到改动超出任务范围' : '本轮独立改动尚未完成',
      desc: '可打开冲突验收查看校验明细，或确认退回至本轮开工前快照（历史输出保留）。',
      cta: canRework.value ? '去处理 / 退回输入' : '查看校验',
      action: 'review' as const,
    }
  }
  const fallbackLabels: Record<string, string> = {
    weakened: '受保护断言已变化',
    overlap: '检测到并行修改重叠',
    syntax: '联合语法校验未通过',
    regression: '原有测试未通过',
    order_conflict: '组合顺序影响验证结果',
    semantic_conflict: '联合行为检查未通过',
    independent_failed: '独立版本检查未通过',
  }
  return {
    tone: 'is-amber',
    icon: 'alert',
    title: fallbackLabels[j.status] || '联合校验待确认',
    desc: `涉及 ${j.paths.length} 个文件，请在协作抽屉查看详细校验项。`,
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
        <ShieldCheck v-else-if="presentation.icon === 'shield'" :size="16" />
        <AlertTriangle v-else :size="16" />
      </span>

      <div class="card-copy">
        <strong class="card-title">{{ presentation.title }}</strong>
        <p class="card-desc">{{ presentation.desc }}</p>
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
          <span class="conflict-file">{{ shortFile(row.path) }}:{{ row.line }}</span>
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
        打开全区验收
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
  border-radius: 16px;
  border: 1px solid #e2e8f0;
  border-left: 3px solid #cbd5e1;
  background: #ffffff;
  box-shadow: 0 4px 16px -10px rgba(15, 23, 42, 0.12), 0 1px 2px rgba(15, 23, 42, 0.04);
  overflow: hidden;
}

.joint-timeline-card.is-amber { border-left-color: #f59e0b; }
.joint-timeline-card.is-blue { border-left-color: #0284c7; }
.joint-timeline-card.is-emerald { border-left-color: #10b981; }
.joint-timeline-card.is-rose { border-left-color: #f43f5e; }

.card-main-row {
  display: flex;
  align-items: center;
  gap: 12px;
  padding: 13px 16px;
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
