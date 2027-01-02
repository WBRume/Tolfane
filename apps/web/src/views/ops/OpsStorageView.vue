<script setup lang="ts">
import { computed, shallowRef, watch } from 'vue'
import AdminGuard from '@/components/config/AdminGuard.vue'
import ConfirmActionModal from '@/components/ConfirmActionModal.vue'
import StorageCapacityCards from '@/components/ops-storage/StorageCapacityCards.vue'
import StorageDiagnostics from '@/components/ops-storage/StorageDiagnostics.vue'
import StorageHeader from '@/components/ops-storage/StorageHeader.vue'
import StorageNodeSwitcher from '@/components/ops-storage/StorageNodeSwitcher.vue'
import StorageUsagePanel from '@/components/ops-storage/StorageUsagePanel.vue'
import type { StorageAction } from '@/components/ops-storage/storageTypes'
import { useOpsStorage } from '@/composables/useOpsStorage'
import { useAuthStore } from '@/stores/auth'

const auth = useAuthStore()
const {
  overview,
  node,
  nodes,
  selectedNodeId,
  selectedSummary,
  loading,
  failure,
  submitting,
  scanning,
  retryIn,
  load,
  selectNode,
  execute,
  clear,
} = useOpsStorage()
const pending = shallowRef<StorageAction | null>(null)
const confirmEmphasis = computed(() => {
  if (!pending.value) return ''
  if (pending.value.kind === 'hibernate') return pending.value.task.task_name ?? pending.value.task.task_id
  return selectedSummary.value?.display_name || selectedSummary.value?.node_id || ''
})

watch(() => auth.user?.is_admin ? auth.user.id : null, (id) => {
  clear()
  pending.value = null
  if (id) void load()
}, { immediate: true })

async function confirmAction() {
  if (!pending.value || submitting.value) return
  const action = pending.value
  await execute(action)
  pending.value = null
}
</script>

<template>
  <AdminGuard show-hint>
    <div class="storage-page">
      <StorageHeader
        :overview="overview"
        :selected-node="selectedSummary"
        :loading="loading"
        :submitting="submitting"
        :scanning="scanning"
        :retry-in="retryIn"
        @refresh="load()"
        @scan="load(true)"
        @collect="pending = { kind: 'collect' }"
      />
      <StorageNodeSwitcher
        v-if="nodes.length"
        :nodes="nodes"
        :selected-node-id="selectedNodeId"
        :loading="loading"
        @select="selectNode"
      />
      <p v-if="failure" class="page-error" role="alert">{{ failure }}</p>
      <p v-else-if="!overview && loading" class="page-loading" role="status">{{ $t('common.loading') }}</p>
      <StorageCapacityCards v-if="overview" :overview="overview" :selected-node="selectedSummary" />
      <template v-if="node && overview">
        <StorageUsagePanel :node="node" :submitting="submitting" @purge="pending = { kind: 'purge' }" />
        <StorageDiagnostics :node="node" :submitting="submitting" :automatic-hibernation="overview.automatic_hibernation"
          @hibernate="task => pending = { kind: 'hibernate', task }" />
      </template>
    </div>
    <ConfirmActionModal v-if="pending"
      :show="true"
      :title="$t(`ops_storage.confirm.${pending.kind}.title`)"
      :message="$t(`ops_storage.confirm.${pending.kind}.message`)"
      :emphasis-label="pending.kind === 'hibernate' ? '' : $t('ops_storage.confirm.target_node')"
      :emphasis-value="confirmEmphasis"
      :cancel-text="$t('common.cancel')"
      :confirm-text="$t('common.confirm')"
      :loading="submitting"
      tone="warning"
      @cancel="pending = null"
      @confirm="confirmAction"
    />
  </AdminGuard>
</template>

<style scoped>
.storage-page {
  display: flex;
  flex-direction: column;
  gap: 1.25rem;
  min-width: 0;
  padding-bottom: 1.5rem;
}

.page-loading,
.page-error {
  display: flex;
  align-items: center;
  gap: 0.5rem;
  margin: 0;
  border-radius: var(--radius-lg, 12px);
  padding: 0.85rem 1.1rem;
  font-size: 0.875rem;
  line-height: 1.5;
}

.page-loading {
  background: var(--color-surface-white, #ffffff);
  border: 1px solid #e2e8f0;
  color: var(--color-text-muted, #64748b);
  box-shadow: var(--shadow-sm);
}

.page-error {
  background: #fef2f2;
  border: 1px solid #fecaca;
  color: #b91c1c;
}
</style>
