<script setup lang="ts">
import { computed, ref } from 'vue'
import { useI18n } from 'vue-i18n'
import { Check, ServerCog } from '@/components/icons'
import type { StorageNodeSummary } from './storageTypes'

const props = withDefaults(defineProps<{
  nodes: StorageNodeSummary[]
  selectedNodeId: string | null
  loading?: boolean
}>(), {
  loading: false,
})

const emit = defineEmits<{
  select: [nodeId: string]
}>()

const { t } = useI18n()
const gridRef = ref<HTMLElement | null>(null)

const selectedNode = computed(() => (
  props.nodes.find(node => node.node_id === props.selectedNodeId) ?? null
))
const singleNode = computed(() => (props.nodes.length === 1 ? props.nodes[0]! : null))

function workspaceUsed(node: StorageNodeSummary): number {
  return node.workspace_count + node.pending_workspace_count
}

function percentOf(used: number, total: number): number {
  if (!Number.isFinite(used) || !Number.isFinite(total) || total <= 0) return 0
  return Math.max(0, Math.min(100, Math.round((used / total) * 100)))
}

function diskPercent(node: StorageNodeSummary): number | null {
  if (node.disk_used_ratio == null || !Number.isFinite(node.disk_used_ratio)) return null
  return Math.max(0, Math.min(100, Math.round(node.disk_used_ratio * 100)))
}

function statusLabel(node: StorageNodeSummary): string {
  return t(`ops_storage.status.${node.status}`)
}

function healthLabel(node: StorageNodeSummary): string {
  if (!node.online) return t('ops_storage.node_switcher.offline')
  if (node.health_status === 'healthy') return t('ops_storage.node_switcher.online')
  return t(`ops_storage.health.${node.health_status}`)
}

function healthKey(node: StorageNodeSummary): string {
  return node.online ? node.health_status : 'offline'
}

function metricLevel(percent: number): 'ok' | 'warning' | 'critical' {
  if (percent >= 90) return 'critical'
  if (percent >= 75) return 'warning'
  return 'ok'
}

function onGridKeydown(event: KeyboardEvent) {
  if (!['ArrowRight', 'ArrowDown', 'ArrowLeft', 'ArrowUp', 'Home', 'End'].includes(event.key)) return
  const cards = Array.from(gridRef.value?.querySelectorAll<HTMLButtonElement>('[data-node-id]') ?? [])
  const current = cards.findIndex(card => card === document.activeElement)
  if (current < 0 || !cards.length) return
  let nextIndex = current
  if (event.key === 'Home') nextIndex = 0
  else if (event.key === 'End') nextIndex = cards.length - 1
  else {
    const step = event.key === 'ArrowRight' || event.key === 'ArrowDown' ? 1 : -1
    nextIndex = (current + step + cards.length) % cards.length
  }
  event.preventDefault()
  cards[nextIndex]?.focus()
}
</script>

<template>
  <section
    v-if="nodes.length > 0"
    class="node-switcher"
    :aria-busy="loading ? 'true' : undefined"
    data-storage-node-switcher
  >
    <!-- Single node: compact summary line, no redundant switcher grid. -->
    <div
      v-if="singleNode"
      class="node-switcher-single"
      data-single-node
      :data-offline="singleNode.online ? 'false' : 'true'"
      :title="singleNode.online ? undefined : $t('ops_storage.node_switcher.offline_hint')"
    >
      <div class="single-head">
        <span class="single-caption">
          <ServerCog class="w-4 h-4" aria-hidden="true" />
          {{ $t('ops_storage.node_switcher.single_label') }}
        </span>
        <strong class="node-name">{{ singleNode.display_name }}</strong>
        <code class="node-id">{{ singleNode.node_id }}</code>
        <span class="strategy-tag">{{ $t(`ops_storage.node_switcher.strategy.${singleNode.storage_strategy}`) }}</span>
        <span class="status-pill" :data-status="singleNode.status">{{ statusLabel(singleNode) }}</span>
        <span class="health-chip" :data-health="healthKey(singleNode)">
          <span class="health-dot" aria-hidden="true" />
          {{ healthLabel(singleNode) }}
        </span>
        <span class="heat-badge" :data-heat="singleNode.heat_level">
          {{ $t(`ops_storage.heat.${singleNode.heat_level}`) }} · {{ singleNode.heat_score }}
        </span>
      </div>
      <dl class="single-metrics">
        <div class="metric-chip" data-metric="workspaces">
          <dt>{{ $t('ops_storage.node_switcher.metrics.workspaces') }}</dt>
          <dd>{{ workspaceUsed(singleNode) }} / {{ singleNode.max_workspaces }}</dd>
        </div>
        <div class="metric-chip" data-metric="sessions">
          <dt>{{ $t('ops_storage.node_switcher.metrics.sessions') }}</dt>
          <dd>{{ singleNode.active_sessions }} / {{ singleNode.max_concurrent_sessions }}</dd>
        </div>
        <div class="metric-chip" data-metric="disk">
          <dt>{{ $t('ops_storage.node_switcher.metrics.disk') }}</dt>
          <dd>{{ diskPercent(singleNode) != null ? `${diskPercent(singleNode)}%` : $t('ops_storage.node_switcher.unknown') }}</dd>
        </div>
        <div class="metric-chip" data-metric="hot_tasks">
          <dt>{{ $t('ops_storage.node_switcher.metrics.hot_tasks') }}</dt>
          <dd>{{ singleNode.hot_task_count }}</dd>
        </div>
      </dl>
    </div>

    <!-- Multiple nodes: selectable cards with health, heat and four load metrics. -->
    <template v-else>
      <div class="switcher-heading">
        <h3>{{ $t('ops_storage.node_switcher.title') }}</h3>
        <span class="switcher-hint">{{ $t('ops_storage.node_switcher.hint') }}</span>
      </div>
      <div
        ref="gridRef"
        class="node-switcher-grid"
        role="group"
        :aria-label="$t('ops_storage.node_switcher.title')"
        @keydown="onGridKeydown"
      >
        <button
          v-for="node in nodes"
          :key="node.node_id"
          type="button"
          class="node-card"
          :class="{ 'is-selected': node.node_id === selectedNodeId, 'is-offline': !node.online }"
          :aria-pressed="node.node_id === selectedNodeId"
          :data-node-id="node.node_id"
          :data-health="healthKey(node)"
          :data-status="node.status"
          :data-heat="node.heat_level"
          :data-offline="node.online ? 'false' : 'true'"
          :title="node.node_id === selectedNodeId
            ? $t('ops_storage.node_switcher.current')
            : $t('ops_storage.node_switcher.select_node', { name: node.display_name })"
          @click="emit('select', node.node_id)"
        >
          <span class="card-top">
            <span class="card-identity">
              <strong class="node-name">{{ node.display_name }}</strong>
              <span class="card-ids">
                <code class="node-id">{{ node.node_id }}</code>
                <span class="strategy-tag">{{ $t(`ops_storage.node_switcher.strategy.${node.storage_strategy}`) }}</span>
              </span>
            </span>
            <span v-if="node.node_id === selectedNodeId" class="selected-mark" aria-hidden="true">
              <Check class="w-3.5 h-3.5" />
            </span>
          </span>

          <span class="card-badges">
            <span class="status-pill" :data-status="node.status">{{ statusLabel(node) }}</span>
            <span class="health-chip" :data-health="healthKey(node)">
              <span class="health-dot" aria-hidden="true" />
              {{ healthLabel(node) }}
            </span>
            <span class="heat-badge" :data-heat="node.heat_level">
              {{ $t(`ops_storage.heat.${node.heat_level}`) }} · {{ node.heat_score }}
            </span>
          </span>

          <span class="card-metrics">
            <span class="card-metric" data-metric="workspaces">
              <span class="metric-head">
                <span class="metric-label">{{ $t('ops_storage.node_switcher.metrics.workspaces') }}</span>
                <strong class="metric-value">{{ workspaceUsed(node) }} / {{ node.max_workspaces }}</strong>
              </span>
              <span class="metric-track" aria-hidden="true">
                <span
                  class="metric-fill"
                  :data-level="metricLevel(percentOf(workspaceUsed(node), node.max_workspaces))"
                  :style="{ width: `${percentOf(workspaceUsed(node), node.max_workspaces)}%` }"
                />
              </span>
            </span>
            <span class="card-metric" data-metric="sessions">
              <span class="metric-head">
                <span class="metric-label">{{ $t('ops_storage.node_switcher.metrics.sessions') }}</span>
                <strong class="metric-value">{{ node.active_sessions }} / {{ node.max_concurrent_sessions }}</strong>
              </span>
              <span class="metric-track" aria-hidden="true">
                <span
                  class="metric-fill"
                  :data-level="metricLevel(percentOf(node.active_sessions, node.max_concurrent_sessions))"
                  :style="{ width: `${percentOf(node.active_sessions, node.max_concurrent_sessions)}%` }"
                />
              </span>
            </span>
            <span class="card-metric" data-metric="disk">
              <span class="metric-head">
                <span class="metric-label">{{ $t('ops_storage.node_switcher.metrics.disk') }}</span>
                <strong class="metric-value">
                  {{ diskPercent(node) != null ? `${diskPercent(node)}%` : $t('ops_storage.node_switcher.unknown') }}
                </strong>
              </span>
              <span class="metric-track" aria-hidden="true">
                <span
                  class="metric-fill"
                  :data-level="diskPercent(node) != null ? metricLevel(diskPercent(node)!) : 'unknown'"
                  :style="{ width: `${diskPercent(node) ?? 0}%` }"
                />
              </span>
            </span>
            <span class="card-metric" data-metric="hot_tasks">
              <span class="metric-head">
                <span class="metric-label">{{ $t('ops_storage.node_switcher.metrics.hot_tasks') }}</span>
                <strong class="metric-value">{{ node.hot_task_count }}</strong>
              </span>
              <span class="metric-track metric-track-static" aria-hidden="true">
                <span class="metric-fill" :data-level="node.hot_task_count > 0 ? 'warning' : 'ok'" :style="{ width: `${Math.min(100, node.hot_task_count * 10)}%` }" />
              </span>
            </span>
          </span>

          <span v-if="!node.online" class="offline-tag">
            <span class="offline-dot" aria-hidden="true" />
            {{ $t('ops_storage.node_switcher.offline') }}
            <code v-if="node.error_code">{{ node.error_code }}</code>
          </span>
        </button>
      </div>
      <p
        v-if="selectedNode && !selectedNode.online"
        class="offline-notice"
        role="status"
        data-offline-notice
      >
        <strong>{{ $t('ops_storage.node_switcher.offline_title', { name: selectedNode.display_name }) }}</strong>
        <span>{{ $t('ops_storage.node_switcher.offline_hint') }}</span>
        <code v-if="selectedNode.error_code">
          {{ $t('ops_storage.node_switcher.offline_error', { code: selectedNode.error_code }) }}
        </code>
      </p>
    </template>
  </section>
</template>

<style scoped>
.node-switcher {
  display: flex;
  flex-direction: column;
  gap: 0.65rem;
  min-width: 0;
}

.node-switcher-single {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 0.45rem 0.9rem;
  padding: 0.6rem 0.9rem;
  border-radius: var(--radius-lg, 12px);
  border: 1px solid #e2e8f0;
  background: var(--color-surface-white, #ffffff);
  box-shadow: var(--shadow-sm);
}

.node-switcher-single[data-offline='true'] {
  border-color: #fecaca;
  background: #fffafa;
}

.single-head {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 0.45rem;
}

.single-caption {
  display: inline-flex;
  align-items: center;
  gap: 0.3rem;
  color: var(--color-text-muted, #64748b);
  font-size: 0.74rem;
  font-weight: 600;
}

.single-metrics {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 0.35rem 0.85rem;
  margin: 0 0 0 auto;
}

.metric-chip {
  display: inline-flex;
  align-items: baseline;
  gap: 0.3rem;
  font-size: 0.74rem;
}

.metric-chip dt {
  color: var(--color-text-muted, #64748b);
}

.metric-chip dd {
  margin: 0;
  color: var(--color-text-title, #0f172a);
  font-weight: 700;
  font-variant-numeric: tabular-nums;
}

.switcher-heading {
  display: flex;
  align-items: baseline;
  gap: 0.6rem;
  flex-wrap: wrap;
}

.switcher-heading h3 {
  margin: 0;
  font-size: 0.9rem;
  font-weight: 700;
  color: var(--color-text-title, #0f172a);
}

.switcher-hint {
  font-size: 0.76rem;
  color: var(--color-text-muted, #64748b);
}

.node-switcher-grid {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(250px, 1fr));
  gap: 0.8rem;
}

.node-card {
  display: flex;
  flex-direction: column;
  gap: 0.62rem;
  min-width: 0;
  padding: 0.85rem 0.95rem;
  border-radius: var(--radius-xl, 16px);
  border: 1px solid #e2e8f0;
  background: var(--color-surface-white, #ffffff);
  color: var(--color-text-title, #0f172a);
  text-align: left;
  box-shadow: var(--shadow-sm);
  cursor: pointer;
  transition:
    border-color var(--transition-fast, 150ms ease),
    box-shadow var(--transition-fast, 150ms ease),
    transform var(--transition-fast, 150ms ease);
}

.node-card:hover {
  border-color: #7dd3fc;
  box-shadow: 0 8px 20px -12px rgba(15, 23, 42, 0.18);
  transform: translateY(-1px);
}

.node-card:focus-visible {
  outline: 2px solid var(--color-primary-500, #0ea5e9);
  outline-offset: 2px;
}

.node-card.is-selected {
  border: 1.5px solid #38bdf8;
  background: linear-gradient(180deg, rgba(240, 249, 255, 0.9), #ffffff);
  box-shadow: 0 6px 16px -10px rgba(14, 165, 233, 0.35), 0 2px 6px -3px rgba(15, 23, 42, 0.06);
}

.node-card.is-offline {
  border-style: dashed;
  border-color: #fca5a5;
  background: #fffafa;
}

.node-card.is-offline:hover {
  border-color: #f87171;
}

.node-card.is-offline.is-selected {
  border-width: 1.5px;
  box-shadow: 0 4px 14px -10px rgba(239, 68, 68, 0.35);
}

.card-top {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 0.5rem;
}

.card-identity {
  display: flex;
  flex-direction: column;
  gap: 0.2rem;
  min-width: 0;
}

.node-name {
  font-size: 0.9rem;
  font-weight: 700;
  color: var(--color-text-title, #0f172a);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.card-ids {
  display: inline-flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 0.3rem;
}

.node-id {
  padding: 0.04rem 0.38rem;
  border-radius: 5px;
  border: 1px solid #e2e8f0;
  background: #f1f5f9;
  color: #475569;
  font-family: var(--font-mono, ui-monospace, SFMono-Regular, Menlo, monospace);
  font-size: 0.7rem;
}

.strategy-tag {
  display: inline-flex;
  align-items: center;
  padding: 0.08rem 0.4rem;
  border-radius: 4px;
  border: 1px solid #e2e8f0;
  background: #f1f5f9;
  color: #334155;
  font-family: var(--font-mono, ui-monospace, SFMono-Regular, Menlo, monospace);
  font-size: 0.68rem;
  font-weight: 600;
}

.selected-mark {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 22px;
  height: 22px;
  border-radius: 6px;
  background: #e0f2fe;
  border: 1px solid #bae6fd;
  color: #0284c7;
  flex-shrink: 0;
}

.card-badges {
  display: inline-flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 0.3rem 0.45rem;
}

.status-pill,
.health-chip,
.heat-badge {
  display: inline-flex;
  align-items: center;
  gap: 0.28rem;
  font-size: 0.7rem;
  white-space: nowrap;
}

.status-pill {
  padding: 0.1rem 0.42rem;
  border-radius: 4px;
  border: 1px solid #e2e8f0;
  background: #f1f5f9;
  color: #475569;
  font-weight: 700;
}

.status-pill[data-status='enabled'] { border-color: #bfdbfe; background: #eff6ff; color: #1d4ed8; }
.status-pill[data-status='draining'] { border-color: #fde68a; background: #fffbeb; color: #b45309; }
.status-pill[data-status='disabled'] { border-color: #cbd5e1; background: #f1f5f9; color: #475569; }

.health-dot {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: #94a3b8;
  flex-shrink: 0;
}

.health-chip {
  padding: 0.1rem 0.15rem;
  border-radius: 4px;
  background: transparent;
  color: #64748b;
  font-weight: 700;
}

.health-chip[data-health='healthy'] { color: #047857; }
.health-chip[data-health='healthy'] .health-dot { background: #10b981; }
.health-chip[data-health='degraded'] { color: #b45309; }
.health-chip[data-health='degraded'] .health-dot { background: #f59e0b; }
.health-chip[data-health='unhealthy'],
.health-chip[data-health='offline'] {
  padding: 0.1rem 0.38rem;
  background: #fef2f2;
  color: #b91c1c;
}
.health-chip[data-health='unhealthy'] .health-dot { background: #ef4444; }
.health-chip[data-health='offline'] .health-dot { background: #ef4444; box-shadow: 0 0 0 2px rgba(239, 68, 68, 0.16); }

.heat-badge {
  padding: 0.1rem 0.4rem;
  border-radius: 4px;
  border: 1px solid #e2e8f0;
  background: #f8fafc;
  color: #047857;
  font-weight: 700;
  font-variant-numeric: tabular-nums;
}

.heat-badge[data-heat='low'] { background: #f8fafc; border-color: #e2e8f0; color: #047857; }
.heat-badge[data-heat='medium'] { background: #f0f9ff; border-color: #bae6fd; color: #0369a1; }
.heat-badge[data-heat='high'] { background: #fffbeb; border-color: #fde68a; color: #b45309; }
.heat-badge[data-heat='critical'] { background: #fef2f2; border-color: #fecaca; color: #b91c1c; }

.card-metrics {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 0.45rem 0.65rem;
}

.card-metric {
  display: flex;
  flex-direction: column;
  gap: 0.25rem;
  min-width: 0;
}

.metric-head {
  display: flex;
  align-items: baseline;
  justify-content: space-between;
  gap: 0.35rem;
}

.metric-label {
  font-size: 0.7rem;
  color: var(--color-text-muted, #64748b);
  white-space: nowrap;
}

.metric-value {
  font-size: 0.74rem;
  font-weight: 700;
  color: var(--color-text-title, #0f172a);
  font-variant-numeric: tabular-nums;
  white-space: nowrap;
}

.metric-track {
  display: block;
  height: 5px;
  border-radius: 3px;
  background: #e2e8f0;
  overflow: hidden;
}

.metric-fill {
  display: block;
  height: 100%;
  border-radius: inherit;
  background: #0ea5e9;
  transition: width var(--transition-base, 250ms ease);
}

.metric-fill[data-level='ok'] { background: linear-gradient(90deg, #34d399, #10b981); }
.metric-fill[data-level='warning'] { background: linear-gradient(90deg, #fbbf24, #f59e0b); }
.metric-fill[data-level='critical'] { background: linear-gradient(90deg, #fb7185, #e11d48); }
.metric-fill[data-level='unknown'] { background: #cbd5e1; }
.metric-track-static .metric-fill[data-level='ok'] { background: #cbd5e1; }

.offline-tag {
  display: flex;
  align-items: center;
  gap: 0.35rem;
  width: 100%;
  box-sizing: border-box;
  padding: 0.3rem 0.5rem;
  border-radius: 6px;
  border: 1px solid #fecaca;
  background: #fef2f2;
  color: #b91c1c;
  font-size: 0.7rem;
  font-weight: 700;
  line-height: 1.4;
}

.offline-tag code {
  font-family: var(--font-mono, ui-monospace, SFMono-Regular, Menlo, monospace);
  font-size: 0.66rem;
  font-weight: 500;
}

.offline-dot {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: #ef4444;
  flex-shrink: 0;
}

.offline-notice {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 0.35rem 0.6rem;
  margin: 0;
  padding: 0.55rem 0.8rem;
  border-radius: 10px;
  border: 1px solid #fecaca;
  background: #fef2f2;
  color: #991b1b;
  font-size: 0.78rem;
  line-height: 1.5;
}

.offline-notice code {
  padding: 0.05rem 0.4rem;
  border-radius: 5px;
  background: #ffffff;
  border: 1px solid #fecaca;
  font-family: var(--font-mono, ui-monospace, SFMono-Regular, Menlo, monospace);
  font-size: 0.7rem;
}

@media (prefers-reduced-motion: reduce) {
  .node-card,
  .metric-fill { transition: none; }
  .node-card:hover { transform: none; }
}
</style>
