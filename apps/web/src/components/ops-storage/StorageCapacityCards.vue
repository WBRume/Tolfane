<script setup lang="ts">
import { computed } from 'vue'
import { Database, ServerCog } from '@/components/icons'
import { bytes } from './storageFormat'
import type { StorageNodeSummary, StorageOverview } from './storageTypes'

const props = withDefaults(defineProps<{
  overview: StorageOverview
  selectedNode?: StorageNodeSummary | null
}>(), {
  selectedNode: null,
})
const node = computed(() => props.overview.node.status === 'online' ? props.overview.node : null)
const nodeIdentity = computed(() => {
  if (props.selectedNode) {
    return { name: props.selectedNode.display_name, id: props.selectedNode.node_id }
  }
  const currentNode = props.overview.node
  if (currentNode.status === 'online') {
    return { name: currentNode.node_id, id: currentNode.node_id }
  }
  const fallbackId = 'node_id' in currentNode ? currentNode.node_id : undefined
  return fallbackId ? { name: fallbackId, id: fallbackId } : null
})
const selectedHealthKey = computed(() => {
  if (!props.selectedNode) return null
  return props.selectedNode.online ? props.selectedNode.health_status : 'offline'
})
const panels = computed(() => [
  {
    key: 'node', icon: ServerCog,
    volumes: node.value ? [{ id: node.value.node_id, path: node.value.data_root, capacity: node.value.capacity }] : [],
  },
  { key: 'local', icon: Database, volumes: props.overview.local.volumes },
])

const nodeMetrics = computed(() => {
  const stats = node.value
  return stats ? [
    { key: 'hot', value: stats.tasks.hot }, { key: 'cold', value: stats.tasks.cold },
    { key: 'retry_failed_count', value: stats.tasks.retry_failed_count }, { key: 'active_previews', value: stats.previews.active },
  ] : []
})
</script>

<template>
  <div class="capacity-grid">
    <section v-for="panel in panels" :key="panel.key" class="capacity-card">
      <div class="card-header">
        <span class="card-icon-badge" :data-panel="panel.key">
          <component :is="panel.icon" class="w-4 h-4" />
        </span>
        <h3 class="card-title">{{ $t(`ops_storage.capacity.${panel.key}`) }}</h3>
        <div v-if="panel.key === 'node' && nodeIdentity" class="card-node-identity" data-card-node>
          <strong class="card-node-name">{{ nodeIdentity.name }}</strong>
          <code class="card-node-id">{{ nodeIdentity.id }}</code>
        </div>
      </div>

      <article v-for="volume in panel.volumes" :key="volume.id" class="volume" :data-level="volume.capacity.status">
        <div class="volume-location">
          <code class="volume-path" :title="volume.path">{{ volume.path }}</code>
          <span class="level">{{ $t(`ops_storage.capacity.${volume.capacity.status}`) }}</span>
        </div>
        <div class="watermark">
          <strong class="watermark-used">{{ bytes(volume.capacity.used_bytes) }}</strong>
          <span class="watermark-total">/ {{ bytes(volume.capacity.total_bytes) }}</span>
          <b class="watermark-percent">{{ volume.capacity.used_percent }}%</b>
        </div>
        <div
          class="volume-track"
          role="progressbar"
          :aria-label="$t('ops_storage.capacity.used')"
          :aria-valuenow="volume.capacity.used_percent"
          :aria-valuemin="0"
          :aria-valuemax="100"
        >
          <span class="volume-fill" :style="{ width: `${volume.capacity.used_percent}%` }" />
          <i
            v-if="volume.capacity.total_bytes && volume.capacity.gc_min_free_bytes"
            class="volume-reserve-mark"
            :style="{ right: `${Math.min(100, 100 * volume.capacity.gc_min_free_bytes / volume.capacity.total_bytes)}%` }"
            :title="$t('ops_storage.capacity.gc_reserve', { size: bytes(volume.capacity.gc_min_free_bytes) })"
          />
        </div>
        <div class="volume-details">
          <span>{{ $t('ops_storage.capacity.free', { size: bytes(volume.capacity.free_bytes) }) }}</span>
          <span v-if="volume.capacity.gc_min_free_bytes">
            {{ $t('ops_storage.capacity.gc_reserve', { size: bytes(volume.capacity.gc_min_free_bytes) }) }}
          </span>
          <span v-if="volume.capacity.inodes_total && volume.capacity.inodes_used != null">
            {{ $t('ops_storage.capacity.inodes', { used: volume.capacity.inodes_used.toLocaleString(), total: volume.capacity.inodes_total.toLocaleString(), percent: Math.round(100 * volume.capacity.inodes_used / volume.capacity.inodes_total) }) }}
          </span>
        </div>
      </article>

      <template v-if="panel.key === 'node'">
        <template v-if="node">
          <dl class="node-metrics">
            <div
              v-for="metric in nodeMetrics"
              :key="metric.key"
              class="metric-tile"
              :data-metric="metric.key"
              :data-alert="metric.key === 'retry_failed_count' && metric.value > 0 ? 'true' : undefined"
            >
              <dt class="metric-label">{{ $t(`ops_storage.metrics.${metric.key}`) }}</dt>
              <dd class="metric-value">{{ metric.value }}</dd>
            </div>
          </dl>
          <p class="phase-summary">
            {{ $t('ops_storage.metrics.task_phases', { preparing: node.tasks.provisioning, transitioning: node.tasks.cooling_or_waking }) }}
          </p>
          <p v-if="node.strategy === 'xfs_reflink'" class="reflink-note">
            {{ $t('ops_storage.reflink_note') }}
          </p>
        </template>
        <div v-else class="node-unavailable" role="status" data-node-unavailable>
          <p v-if="selectedNode" class="unavailable-node">
            <strong>{{ selectedNode.display_name }}</strong>
            <code class="card-node-id">{{ selectedNode.node_id }}</code>
            <span class="unavailable-health" :data-health="selectedHealthKey">
              <span class="health-dot" aria-hidden="true" />
              {{ selectedNode.online
                ? $t(`ops_storage.health.${selectedNode.health_status}`)
                : $t('ops_storage.node_switcher.offline') }}
            </span>
          </p>
          <p class="unavailable-title">{{ $t(`ops_storage.node_detail.${overview.node.status}`) }}</p>
          <code v-if="overview.node.status === 'unreachable'" class="unavailable-code">{{ overview.node.error_code }}</code>
          <p v-if="selectedNode && !selectedNode.online" class="unavailable-hint">
            {{ $t('ops_storage.node_switcher.offline_hint') }}
          </p>
          <p class="unavailable-meta">{{ $t('ops_storage.metrics.database', overview.database) }}</p>
        </div>
      </template>
      <template v-else>
        <p v-if="!panel.volumes.length" class="card-muted">{{ $t('ops_storage.capacity.unavailable') }}</p>
        <ul class="local-directories">
          <li v-for="directory in overview.local.directories" :key="directory.key" class="local-dir-item">
            <div class="local-dir-copy">
              <span class="local-dir-name">{{ $t(`ops_storage.directories.${directory.key}`) }}</span>
              <code class="local-dir-path" :title="directory.path">{{ directory.path }}</code>
            </div>
            <strong class="local-dir-size">
              {{ bytes(directory.usage?.bytes) }}<sup v-if="directory.usage?.complete === false">*</sup>
            </strong>
          </li>
        </ul>
        <p v-if="overview.local.usage.status !== 'ready'" class="local-scan-note">
          {{ $t(`ops_storage.scan_state.${overview.local.usage.status}`) }}
        </p>
      </template>
    </section>
  </div>
</template>

<style scoped>
.capacity-grid {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 1.15rem;
}

.capacity-card {
  display: flex;
  flex-direction: column;
  gap: 0.9rem;
  min-width: 0;
  padding: 1.25rem;
  border-radius: var(--radius-xl, 16px);
  background: var(--color-surface-white, #ffffff);
  border: 1px solid #e2e8f0;
  box-shadow: var(--shadow-sm);
  transition: border-color var(--transition-fast, 150ms ease), box-shadow var(--transition-fast, 150ms ease);
}

.capacity-card:hover {
  border-color: #cbd5e1;
  box-shadow: 0 8px 20px -12px rgba(15, 23, 42, 0.14), 0 2px 6px -2px rgba(15, 23, 42, 0.04);
}

.card-header {
  display: flex;
  align-items: center;
  gap: 0.65rem;
}

.card-icon-badge {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 34px;
  height: 34px;
  border-radius: 10px;
  background: var(--color-primary-50, #f0f9ff);
  border: 1px solid var(--color-primary-100, #e0f2fe);
  color: var(--color-primary-600, #0284c7);
  flex-shrink: 0;
}

.card-title {
  margin: 0;
  font-size: 1rem;
  font-weight: 700;
  color: var(--color-primary-900, #0c4a6e);
  letter-spacing: -0.01em;
}

.card-node-identity {
  display: inline-flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 0.35rem;
  margin-left: auto;
  min-width: 0;
  font-size: 0.76rem;
}

.card-node-name {
  font-weight: 700;
  color: var(--color-text-title, #0f172a);
}

.card-node-id {
  padding: 0.04rem 0.38rem;
  border-radius: 5px;
  border: 1px solid #e2e8f0;
  background: #f1f5f9;
  color: #475569;
  font-family: var(--font-mono, ui-monospace, SFMono-Regular, Menlo, monospace);
  font-size: 0.68rem;
}

.volume {
  padding: 0.9rem 1rem;
  border-radius: var(--radius-lg, 12px);
  background: rgba(248, 250, 252, 0.85);
  border: 1px solid #f1f5f9;
}

.volume + .volume {
  margin-top: -0.2rem;
}

.volume-location,
.watermark {
  display: flex;
  align-items: baseline;
  gap: 0.45rem;
}

.volume-location {
  align-items: center;
  justify-content: space-between;
  gap: 0.75rem;
}

.volume-path {
  display: inline-block;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  padding: 0.15rem 0.5rem;
  border-radius: 6px;
  background: var(--color-surface-white, #ffffff);
  border: 1px solid #e2e8f0;
  font-size: 0.72rem;
  color: var(--color-text-muted, #64748b);
}

.level {
  display: inline-flex;
  align-items: center;
  padding: 0.16rem 0.62rem;
  border-radius: var(--radius-full, 9999px);
  font-size: 0.72rem;
  font-weight: 700;
  white-space: nowrap;
  background: #f0fdf4;
  color: #15803d;
  border: 1px solid #bbf7d0;
}

.watermark {
  margin: 0.7rem 0 0.5rem;
  font-variant-numeric: tabular-nums;
}

.watermark-used {
  font-size: 1.55rem;
  line-height: 1.85rem;
  font-weight: 700;
  color: var(--color-primary-900, #0c4a6e);
  letter-spacing: -0.02em;
}

.watermark-total {
  font-size: 0.84rem;
  color: var(--color-text-muted, #64748b);
}

.watermark-percent {
  margin-left: auto;
  font-size: 0.85rem;
  font-weight: 700;
  color: var(--color-primary-700, #0369a1);
}

.volume-track {
  position: relative;
  height: 8px;
  background: #e2e8f0;
  border-radius: var(--radius-full, 9999px);
}

.volume-fill {
  display: block;
  height: 100%;
  border-radius: inherit;
  background: linear-gradient(90deg, #0ea5e9 0%, #3b82f6 100%);
  transition: width var(--transition-base, 250ms ease);
}

.volume-reserve-mark {
  position: absolute;
  top: -3px;
  height: 14px;
  width: 2px;
  border-radius: 2px;
  background: #475569;
}

[data-level='warning'] .level {
  background: #fffbeb;
  color: #92400e;
  border-color: #fde68a;
}

[data-level='warning'] .watermark-used,
[data-level='warning'] .watermark-percent {
  color: #b45309;
}

[data-level='warning'] .volume-fill {
  background: linear-gradient(90deg, #fbbf24 0%, #f59e0b 100%);
}

[data-level='critical'] .level {
  background: #fef2f2;
  color: #b91c1c;
  border-color: #fecaca;
}

[data-level='critical'] .watermark-used,
[data-level='critical'] .watermark-percent {
  color: #be123c;
}

[data-level='critical'] .volume-fill {
  background: linear-gradient(90deg, #fb7185 0%, #e11d48 100%);
}

.volume-details {
  display: flex;
  flex-wrap: wrap;
  gap: 0.3rem 0.9rem;
  margin-top: 0.6rem;
  color: var(--color-text-muted, #64748b);
  font-size: 0.76rem;
}

.node-metrics {
  display: grid;
  grid-template-columns: repeat(4, minmax(0, 1fr));
  gap: 0.65rem;
  margin: 0;
}

.metric-tile {
  display: flex;
  flex-direction: column;
  gap: 0.25rem;
  padding: 0.7rem 0.8rem;
  border-radius: var(--radius-lg, 12px);
  background: var(--color-surface-white, #ffffff);
  border: 1px solid #e2e8f0;
  box-shadow: var(--shadow-sm);
  transition: transform var(--transition-fast, 150ms ease), border-color var(--transition-fast, 150ms ease);
}

.metric-tile:hover {
  transform: translateY(-1px);
  border-color: #bae6fd;
}

.metric-tile[data-alert='true'] {
  background: #fffbeb;
  border-color: #fde68a;
}

.metric-label {
  font-size: 0.75rem;
  font-weight: 500;
  color: var(--color-text-muted, #64748b);
}

.metric-value {
  margin: 0;
  font-size: 1.35rem;
  line-height: 1.6rem;
  font-weight: 700;
  font-variant-numeric: tabular-nums;
  color: var(--color-text-title, #0f172a);
}

.metric-tile[data-metric='hot'] .metric-value {
  color: var(--color-primary-600, #0284c7);
}

.metric-tile[data-metric='cold'] .metric-value {
  color: var(--color-text-body, #334155);
}

.metric-tile[data-metric='retry_failed_count'][data-alert='true'] .metric-value {
  color: #b45309;
}

.metric-tile[data-metric='active_previews'] .metric-value {
  color: #059669;
}

.phase-summary,
.card-muted {
  margin: 0;
  font-size: 0.78rem;
  color: var(--color-text-muted, #64748b);
}

.reflink-note {
  margin: 0;
  padding: 0.6rem 0.85rem;
  border-radius: 10px;
  background: var(--color-primary-50, #f0f9ff);
  border: 1px solid var(--color-primary-100, #e0f2fe);
  color: var(--color-primary-900, #0c4a6e);
  font-size: 0.78rem;
  line-height: 1.5;
}

.node-unavailable {
  display: flex;
  flex-direction: column;
  align-items: flex-start;
  gap: 0.45rem;
  padding: 0.9rem 1rem;
  border-radius: var(--radius-lg, 12px);
  background: #f8fafc;
  border: 1px dashed #cbd5e1;
}

.unavailable-node {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 0.35rem;
  margin: 0;
  font-size: 0.82rem;
  color: var(--color-text-title, #0f172a);
}

.unavailable-health {
  display: inline-flex;
  align-items: center;
  gap: 0.28rem;
  padding: 0.08rem 0.5rem;
  border-radius: 999px;
  border: 1px solid #fecaca;
  background: #fef2f2;
  color: #b91c1c;
  font-size: 0.7rem;
  font-weight: 600;
}

.unavailable-health .health-dot {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: #ef4444;
}

.unavailable-hint {
  margin: 0;
  font-size: 0.78rem;
  line-height: 1.5;
  color: #b45309;
}

.unavailable-title,
.unavailable-meta {
  margin: 0;
  font-size: 0.82rem;
  color: var(--color-text-body, #334155);
}

.unavailable-meta {
  font-size: 0.78rem;
  color: var(--color-text-muted, #64748b);
}

.unavailable-code {
  padding: 0.16rem 0.5rem;
  border-radius: 6px;
  background: #fef2f2;
  border: 1px solid #fecaca;
  color: #b91c1c;
  font-size: 0.74rem;
}

.local-directories {
  display: flex;
  flex-direction: column;
  list-style: none;
  padding: 0;
  margin: 0;
  border-radius: var(--radius-lg, 12px);
  border: 1px solid #f1f5f9;
  background: rgba(248, 250, 252, 0.55);
  overflow: hidden;
}

.local-dir-item {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 0.75rem;
  padding: 0.62rem 0.9rem;
  font-size: 0.8rem;
  transition: background-color var(--transition-fast, 150ms ease);
}

.local-dir-item + .local-dir-item {
  border-top: 1px solid #f1f5f9;
}

.local-dir-item:hover {
  background: rgba(14, 165, 233, 0.04);
}

.local-dir-copy {
  display: flex;
  flex-direction: column;
  gap: 0.16rem;
  min-width: 0;
}

.local-dir-name {
  font-weight: 600;
  color: var(--color-text-title, #0f172a);
}

.local-dir-path {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-size: 0.72rem;
  color: var(--color-text-muted, #64748b);
}

.local-dir-size {
  color: var(--color-primary-900, #0c4a6e);
  font-variant-numeric: tabular-nums;
  white-space: nowrap;
  font-weight: 700;
}

.local-scan-note {
  margin: 0;
  padding: 0.5rem 0.75rem;
  border-radius: 8px;
  background: #fffbeb;
  border: 1px solid #fde68a;
  color: #92400e;
  font-size: 0.78rem;
}

@media (max-width: 960px) {
  .capacity-grid {
    grid-template-columns: 1fr;
  }
}

@media (max-width: 520px) {
  .node-metrics {
    grid-template-columns: repeat(2, minmax(0, 1fr));
  }
}
</style>
