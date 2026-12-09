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
  <header class="storage-heading">
    <div>
      <div class="heading-title">
        <h2>{{ $t('ops_storage.title') }}</h2>
        <span v-if="overview" class="storage-mode">{{ overview.host_mode }} · {{ overview.storage_strategy }}</span>
        <span v-if="overview" class="node-state" :data-status="overview.node.status">
          {{ $t(`ops_storage.node_status.${overview.node.status}`) }}
        </span>
      </div>
      <p v-if="scanning" role="status">{{ $t('ops_storage.scan_state.scanning') }}</p>
      <p v-else-if="overview">{{ $t('ops_storage.last_scan', { time: dateTime(lastScan) }) }}</p>
    </div>
    <div class="heading-actions">
      <button type="button" class="btn-secondary" :disabled="loading" @click="$emit('refresh')">
        <RefreshCw class="w-4 h-4" :class="{ spin: loading }" />{{ $t('ops_storage.refresh') }}
      </button>
      <button type="button" class="btn-secondary" :disabled="loading || scanning || retryIn > 0" @click="$emit('scan')">
        {{ retryIn > 0 ? $t('ops_storage.scan_in', { seconds: retryIn }) : $t('ops_storage.scan') }}
      </button>
      <button v-if="overview?.node.status === 'online'" type="button" class="btn-primary" :disabled="submitting" @click="$emit('collect')">
        <ServerCog class="w-4 h-4" />{{ $t('ops_storage.collect') }}
      </button>
    </div>
  </header>
</template>

<style scoped src="@/styles/management/management-shared.css"></style>
<style scoped>
.storage-heading { display: flex; align-items: center; justify-content: space-between; gap: 1rem; flex-wrap: wrap; }
.heading-title, .heading-actions { display: flex; align-items: center; gap: 0.6rem; flex-wrap: wrap; }
.heading-title h2 { font-size: 1.4rem; color: #0f172a; margin: 0 0.15rem 0 0; font-weight: 700; }
.storage-heading p { margin: 0.4rem 0 0; font-size: 0.82rem; color: #52657a; }
.storage-mode, .node-state { font-size: 0.75rem; border-radius: 6px; background: #eef4fb; padding: 0.22rem 0.46rem; color: #405975; }
.storage-mode { font-family: var(--font-mono, monospace); }
.node-state { display: inline-flex; align-items: center; gap: 0.3rem; }
.node-state::before { content: ''; width: 0.44rem; height: 0.44rem; background: currentColor; border-radius: 50%; }
.node-state[data-status='online'] { background: #eaf6ef; color: #187449; }
.node-state[data-status='unreachable'] { background: #fff4e5; color: #99530e; }
.heading-actions button { display: inline-flex; align-items: center; gap: 0.38rem; }
</style>
