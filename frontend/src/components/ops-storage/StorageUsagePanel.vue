<script setup lang="ts">
import { computed } from 'vue'
import { Trash2 } from '@/components/icons'
import { bytes } from './storageFormat'
import type { ExecutionStorage } from './storageTypes'

const props = defineProps<{ node: ExecutionStorage; submitting: boolean }>()
defineEmits<{ purge: [] }>()

const keys = ['repos', 'assets', 'snapshots_undo', 'snapshots_updates', 'snapshots_collaboration', 'trash', 'previews', 'transfers', 'tasks', 'templates']
const rows = computed(() => keys.filter(key => props.node.strategy === 'xfs_reflink' || key !== 'templates')
  .map(key => ({ key, value: props.node.namespaces[key] })))
const largest = computed(() => Math.max(1, ...rows.value.map(row => row.value?.bytes ?? 0)))
</script>

<template>
  <section class="storage-panel">
    <header class="panel-heading">
      <div>
        <h3>{{ $t('ops_storage.usage_title') }}</h3>
        <p>{{ $t(`ops_storage.usage_basis.${node.usage.basis}`) }}</p>
      </div>
      <button class="purge-btn" type="button" :disabled="submitting" @click="$emit('purge')">
        <Trash2 class="w-4 h-4" />
        <span>{{ $t('ops_storage.purge') }}</span>
      </button>
    </header>
    <p v-if="node.usage.status !== 'ready'" class="scan-note" role="status">
      {{ $t(`ops_storage.scan_state.${node.usage.status}`) }}
    </p>
    <p v-else-if="node.usage.last_attempt_complete === false" class="scan-note">
      {{ $t('ops_storage.scan_state.previous') }}
    </p>
    <div class="table-scroll">
      <table class="storage-table">
        <thead>
          <tr>
            <th scope="col">{{ $t('ops_storage.fields.directory') }}</th>
            <th scope="col">{{ $t('ops_storage.fields.size') }}</th>
            <th scope="col">{{ $t('ops_storage.fields.files') }}</th>
            <th scope="col">{{ $t('ops_storage.fields.items') }}</th>
            <th scope="col">{{ $t('ops_storage.fields.retention') }}</th>
          </tr>
        </thead>
        <tbody>
          <tr v-for="row in rows" :key="row.key">
            <th scope="row">{{ $t(`ops_storage.directories.${row.key}`) }}</th>
            <td class="size-cell">
              <template v-if="row.value?.bytes != null">
                <span class="size-value">
                  {{ bytes(row.value.bytes) }}<sup v-if="row.value.complete === false">*</sup>
                </span>
                <div class="usage-track" aria-hidden="true">
                  <span class="usage-fill" :style="{ width: `${100 * row.value.bytes / largest}%` }" />
                </div>
              </template>
              <span v-else-if="row.value?.shared_reflink" class="shared-pill">
                {{ $t('ops_storage.shared_blocks') }}
              </span>
              <span v-else class="muted-dash">—</span>
            </td>
            <td class="numeric-cell">{{ row.value?.file_count ?? '—' }}</td>
            <td class="numeric-cell">{{ row.key === 'trash' ? node.trash.items : row.value?.item_count ?? '—' }}</td>
            <td class="retention-note">
              <template v-if="row.key === 'trash'">
                {{ $t('ops_storage.expired_count', { count: node.trash.expired }) }}
              </template>
              <template v-else-if="row.key === 'previews'">
                {{ $t('ops_storage.preview_counts', node.previews) }}
                <small v-if="node.previews.protected" class="retention-sub">
                  {{ $t('ops_storage.protected_count', { count: node.previews.protected }) }}
                </small>
              </template>
              <template v-else>—</template>
            </td>
          </tr>
        </tbody>
      </table>
    </div>
  </section>
</template>

<style scoped src="@/styles/management/management-shared.css"></style>
<style scoped src="./storageTables.css"></style>
<style scoped>
.purge-btn {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  gap: 0.4rem;
  height: 34px;
  padding: 0 0.85rem;
  border-radius: 10px;
  background: var(--color-surface-white, #ffffff);
  color: var(--color-text-body, #334155);
  border: 1px solid #e2e8f0;
  font-size: 0.8rem;
  font-weight: 600;
  box-shadow: var(--shadow-sm);
  transition: all var(--transition-fast, 150ms ease);
}

.purge-btn:hover:not(:disabled) {
  background: #fffbeb;
  border-color: #fde68a;
  color: #b45309;
  transform: translateY(-1px);
}

.purge-btn:disabled {
  opacity: 0.55;
  cursor: not-allowed;
  transform: none;
  box-shadow: none;
}

.size-cell {
  min-width: 9.5rem;
  font-variant-numeric: tabular-nums;
}

.size-value {
  font-weight: 600;
  color: var(--color-text-title, #0f172a);
}

.usage-track {
  margin-top: 0.35rem;
  width: 95%;
  max-width: 13rem;
  height: 6px;
  background: #e2e8f0;
  border-radius: var(--radius-full, 9999px);
  overflow: hidden;
}

.usage-fill {
  display: block;
  height: 100%;
  min-width: 0;
  border-radius: inherit;
  background: linear-gradient(90deg, #38bdf8 0%, #0284c7 100%);
  transition: width var(--transition-base, 250ms ease);
}

.shared-pill {
  display: inline-flex;
  align-items: center;
  padding: 0.14rem 0.58rem;
  border-radius: var(--radius-full, 9999px);
  background: var(--color-primary-50, #f0f9ff);
  border: 1px solid var(--color-primary-100, #e0f2fe);
  color: var(--color-primary-700, #0369a1);
  font-size: 0.72rem;
  font-weight: 600;
}

.numeric-cell {
  font-variant-numeric: tabular-nums;
  color: var(--color-text-body, #334155);
}

.muted-dash {
  color: #94a3b8;
}

.retention-note {
  color: var(--color-text-muted, #64748b);
  font-size: 0.8rem;
}

.retention-sub {
  display: block;
  margin-top: 0.2rem;
  color: #64748b;
  font-size: 0.74rem;
}
</style>
