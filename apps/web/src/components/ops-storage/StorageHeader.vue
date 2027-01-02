<script setup lang="ts">
import { computed } from 'vue'
import { RefreshCw, ServerCog } from '@/components/icons'
import type { StorageNodeSummary, StorageOverview } from './storageTypes'
import { dateTime } from './storageFormat'

const props = withDefaults(defineProps<{
  overview: StorageOverview | null
  selectedNode?: StorageNodeSummary | null
  loading: boolean
  submitting: boolean
  scanning: boolean
  retryIn: number
}>(), {
  selectedNode: null,
})

defineEmits<{ refresh: []; scan: []; collect: [] }>()

const lastScan = computed(() => {
  const node = props.overview?.node
  return node?.status === 'online' ? node.usage.scanned_at : props.overview?.local.usage.scanned_at
})

const selectedOffline = computed(() => {
  if (!props.overview) return false
  if (props.selectedNode) return !props.selectedNode.online
  return props.overview.node.status === 'unreachable'
})

const selectedOnline = computed(() => {
  if (!props.overview || props.overview.node.status !== 'online') return false
  return props.selectedNode ? props.selectedNode.online : true
})

const nodeState = computed(() => {
  if (!props.overview) return 'disabled'
  if (props.selectedNode && !props.selectedNode.online) return 'unreachable'
  return props.overview.node.status
})

const scanDisabled = computed(() => (
  props.loading || props.scanning || props.retryIn > 0 || selectedOffline.value
))

const showCollect = computed(() => (
  Boolean(props.overview) && (props.overview?.node.status === 'online' || selectedOffline.value)
))
</script>

<template>
  <header class="storage-heading mgmt-page-header">
    <div class="heading-copy">
      <div class="heading-title">
        <h2>{{ $t('ops_storage.title') }}</h2>
        <span v-if="selectedNode" class="selected-node" data-selected-node>
          <ServerCog class="w-4 h-4" aria-hidden="true" />
          <strong>{{ selectedNode.display_name }}</strong>
          <code>{{ selectedNode.node_id }}</code>
        </span>
        <span v-if="overview" class="storage-mode">
          {{ overview.host_mode }} · {{ overview.storage_strategy }}
        </span>
        <span v-if="overview" class="node-state" :data-status="nodeState">
          <span class="node-state-dot" aria-hidden="true" />
          {{ $t(`ops_storage.node_status.${nodeState}`) }}
        </span>
      </div>
      <p v-if="scanning" class="mgmt-subtitle scan-status" role="status">
        <span class="scan-pulse" aria-hidden="true" />
        {{ $t('ops_storage.scan_state.scanning') }}
      </p>
      <p v-else-if="overview" class="mgmt-subtitle">
        {{ $t('ops_storage.last_scan', { time: dateTime(lastScan) }) }}
      </p>
    </div>
    <div class="heading-actions">
      <button type="button" class="storage-action-btn" :disabled="loading" @click="$emit('refresh')">
        <RefreshCw class="w-4 h-4" :class="{ spin: loading }" />
        <span>{{ $t('ops_storage.refresh') }}</span>
      </button>
      <button
        type="button"
        class="storage-action-btn"
        data-action="scan"
        :disabled="scanDisabled"
        :title="selectedOffline ? $t('ops_storage.node_switcher.offline_hint') : undefined"
        @click="$emit('scan')"
      >
        <span>{{ retryIn > 0 ? $t('ops_storage.scan_in', { seconds: retryIn }) : $t('ops_storage.scan') }}</span>
      </button>
      <button
        v-if="showCollect"
        type="button"
        class="btn-primary storage-primary-btn"
        data-action="collect"
        :disabled="submitting || !selectedOnline"
        :title="!selectedOnline ? $t('ops_storage.node_switcher.offline_hint') : undefined"
        @click="$emit('collect')"
      >
        <ServerCog class="w-4 h-4" />
        <span>{{ $t('ops_storage.collect') }}</span>
      </button>
    </div>
  </header>
</template>

<style scoped src="@/styles/management/management-shared.css"></style>
<style scoped>
.storage-heading {
  align-items: center;
  margin-bottom: 0;
  flex-wrap: wrap;
}

.heading-copy {
  display: flex;
  flex-direction: column;
  gap: 0.35rem;
  min-width: 0;
}

.heading-title,
.heading-actions {
  display: flex;
  align-items: center;
  gap: 0.6rem;
  flex-wrap: wrap;
}

.heading-title h2 {
  margin: 0 0.2rem 0 0;
}

.storage-heading .mgmt-subtitle {
  margin: 0;
  font-size: 0.8125rem;
  color: var(--color-text-muted, #64748b);
}

.scan-status {
  display: inline-flex;
  align-items: center;
  gap: 0.45rem;
  color: var(--color-primary-700, #0369a1);
}

.scan-pulse {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: var(--color-primary-500, #0ea5e9);
  box-shadow: 0 0 0 3px rgba(14, 165, 233, 0.2);
  animation: storage-pulse 1.4s ease-in-out infinite;
}

.selected-node {
  display: inline-flex;
  align-items: center;
  gap: 0.35rem;
  padding: 0.2rem 0.65rem;
  border-radius: var(--radius-full, 9999px);
  background: #f8fafc;
  border: 1px solid #e2e8f0;
  color: var(--color-text-title, #0f172a);
  font-size: 0.76rem;
}

.selected-node strong {
  font-weight: 700;
}

.selected-node code {
  font-family: var(--font-mono, ui-monospace, SFMono-Regular, Menlo, monospace);
  font-size: 0.68rem;
  color: var(--color-text-muted, #64748b);
}

.storage-mode {
  display: inline-flex;
  align-items: center;
  padding: 0.2rem 0.65rem;
  border-radius: var(--radius-full, 9999px);
  background: var(--color-primary-50, #f0f9ff);
  border: 1px solid var(--color-primary-100, #e0f2fe);
  color: var(--color-primary-700, #0369a1);
  font-family: var(--font-mono);
  font-size: 0.72rem;
  font-weight: 600;
  letter-spacing: 0.01em;
}

.node-state {
  display: inline-flex;
  align-items: center;
  gap: 0.4rem;
  padding: 0.2rem 0.7rem;
  border-radius: var(--radius-full, 9999px);
  font-size: 0.75rem;
  font-weight: 600;
  border: 1px solid #e2e8f0;
  background: #f8fafc;
  color: #475569;
  transition: all var(--transition-fast, 150ms ease);
}

.node-state-dot {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: #94a3b8;
  flex-shrink: 0;
}

.node-state[data-status='online'] {
  background: #ecfdf5;
  color: #047857;
  border-color: rgba(16, 185, 129, 0.28);
}

.node-state[data-status='online'] .node-state-dot {
  background: #10b981;
  box-shadow: 0 0 0 2.5px rgba(16, 185, 129, 0.2);
}

.node-state[data-status='unreachable'] {
  background: #fef2f2;
  color: #b91c1c;
  border-color: rgba(239, 68, 68, 0.28);
}

.node-state[data-status='unreachable'] .node-state-dot {
  background: #ef4444;
  box-shadow: 0 0 0 2.5px rgba(239, 68, 68, 0.18);
}

.storage-action-btn {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  gap: 0.42rem;
  height: 36px;
  padding: 0 0.9rem;
  border-radius: 10px;
  background: var(--color-surface-white, #ffffff);
  color: var(--color-text-body, #334155);
  border: 1px solid #e2e8f0;
  font-size: 0.8125rem;
  font-weight: 600;
  box-shadow: var(--shadow-sm);
  transition: all var(--transition-fast, 150ms ease);
}

.storage-action-btn:hover:not(:disabled) {
  background: var(--color-primary-50, #f0f9ff);
  border-color: #bae6fd;
  color: var(--color-primary-600, #0284c7);
  transform: translateY(-1px);
}

.storage-action-btn:disabled {
  opacity: 0.55;
  cursor: not-allowed;
  transform: none;
  box-shadow: none;
}

.storage-primary-btn {
  height: 36px;
  padding: 0 0.95rem;
  border-radius: 10px;
  font-size: 0.8125rem;
}

@keyframes storage-pulse {
  0%, 100% { opacity: 1; transform: scale(1); }
  50% { opacity: 0.45; transform: scale(0.85); }
}

@media (prefers-reduced-motion: reduce) {
  .scan-pulse { animation: none; }
  .storage-action-btn:hover:not(:disabled) { transform: none; }
}
</style>
