<script setup lang="ts">
import { computed } from 'vue'
import { RefreshCw, ServerCog } from '@/components/icons'
import type { StorageOverview } from './storageTypes'
import { dateTime } from './storageFormat'

const props = defineProps<{
  overview: StorageOverview | null
  loading: boolean
  submitting: boolean
  scanning: boolean
  retryIn: number
}>()

defineEmits<{ refresh: []; scan: []; collect: [] }>()

const lastScan = computed(() => {
  const node = props.overview?.node
  return node?.status === 'online' ? node.usage.scanned_at : props.overview?.local.usage.scanned_at
})
</script>

<template>
  <header class="storage-heading mgmt-page-header">
    <div class="heading-copy">
      <div class="heading-title">
        <h2>{{ $t('ops_storage.title') }}</h2>
        <span v-if="overview" class="storage-mode">
          {{ overview.host_mode }} · {{ overview.storage_strategy }}
        </span>
        <span v-if="overview" class="node-state" :data-status="overview.node.status">
          <span class="node-state-dot" aria-hidden="true" />
          {{ $t(`ops_storage.node_status.${overview.node.status}`) }}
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
        :disabled="loading || scanning || retryIn > 0"
        @click="$emit('scan')"
      >
        <span>{{ retryIn > 0 ? $t('ops_storage.scan_in', { seconds: retryIn }) : $t('ops_storage.scan') }}</span>
      </button>
      <button
        v-if="overview?.node.status === 'online'"
        type="button"
        class="btn-primary storage-primary-btn"
        :disabled="submitting"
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
