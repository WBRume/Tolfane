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
      <button class="btn-secondary" type="button" :disabled="submitting" @click="$emit('purge')">
        <Trash2 class="w-4 h-4" />{{ $t('ops_storage.purge') }}
      </button>
    </header>
    <p v-if="node.usage.status !== 'ready'" class="scan-note" role="status">{{ $t(`ops_storage.scan_state.${node.usage.status}`) }}</p>
    <p v-else-if="node.usage.last_attempt_complete === false" class="scan-note">{{ $t('ops_storage.scan_state.previous') }}</p>
    <div class="table-scroll">
      <table class="storage-table">
        <thead><tr>
          <th scope="col">{{ $t('ops_storage.fields.directory') }}</th>
          <th scope="col">{{ $t('ops_storage.fields.size') }}</th>
          <th scope="col">{{ $t('ops_storage.fields.files') }}</th>
          <th scope="col">{{ $t('ops_storage.fields.items') }}</th>
          <th scope="col">{{ $t('ops_storage.fields.retention') }}</th>
        </tr></thead>
        <tbody>
          <tr v-for="row in rows" :key="row.key">
            <th scope="row">{{ $t(`ops_storage.directories.${row.key}`) }}</th>
            <td class="size-cell">
              <template v-if="row.value?.bytes != null">
                {{ bytes(row.value.bytes) }}<sup v-if="row.value.complete === false">*</sup>
                <div class="usage-track" aria-hidden="true"><span :style="{ width: `${100 * row.value.bytes / largest}%` }" /></div>
              </template>
              <span v-else-if="row.value?.shared_reflink" class="retention-note">{{ $t('ops_storage.shared_blocks') }}</span>
              <span v-else>—</span>
            </td>
            <td>{{ row.value?.file_count ?? '—' }}</td>
            <td>{{ row.key === 'trash' ? node.trash.items : row.value?.item_count ?? '—' }}</td>
            <td class="retention-note">
              <template v-if="row.key === 'trash'">{{ $t('ops_storage.expired_count', { count: node.trash.expired }) }}</template>
              <template v-else-if="row.key === 'previews'">
                {{ $t('ops_storage.preview_counts', node.previews) }}
                <small v-if="node.previews.protected">{{ $t('ops_storage.protected_count', { count: node.previews.protected }) }}</small>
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
.panel-heading button { display: inline-flex; align-items: center; gap: 0.4rem; }
.size-cell { min-width: 8rem; font-variant-numeric: tabular-nums; }
.usage-track { margin-top: 0.26rem; width: 95%; max-width: 13rem; height: 0.23rem; background: #eaf0f7; border-radius: 6px; }
.usage-track span { display: block; height: 100%; min-width: 0; border-radius: inherit; background: #6da1de; }
.retention-note { color: #52657a; }
.retention-note small { display: block; margin-top: 0.2rem; }
</style>
