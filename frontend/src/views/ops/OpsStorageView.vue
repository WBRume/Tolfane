<script setup lang="ts">
import { shallowRef, watch } from 'vue'
import AdminGuard from '@/components/config/AdminGuard.vue'
import ConfirmActionModal from '@/components/ConfirmActionModal.vue'
import StorageCapacityCards from '@/components/ops-storage/StorageCapacityCards.vue'
import StorageDiagnostics from '@/components/ops-storage/StorageDiagnostics.vue'
import StorageHeader from '@/components/ops-storage/StorageHeader.vue'
import StorageUsagePanel from '@/components/ops-storage/StorageUsagePanel.vue'
import type { StorageAction } from '@/components/ops-storage/storageTypes'
import { useOpsStorage } from '@/composables/useOpsStorage'
import { useAuthStore } from '@/stores/auth'

const auth = useAuthStore()
const { overview, node, loading, failure, submitting, scanning, retryIn, load, execute, clear } = useOpsStorage()
const pending = shallowRef<StorageAction | null>(null)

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
      <StorageHeader :overview="overview" :loading="loading" :submitting="submitting" :scanning="scanning" :retry-in="retryIn"
        @refresh="load()" @scan="load(true)" @collect="pending = { kind: 'collect' }" />
      <p v-if="failure" class="page-error" role="alert">{{ failure }}</p>
      <p v-else-if="!overview && loading" class="page-loading" role="status">{{ $t('common.loading') }}</p>
      <StorageCapacityCards v-if="overview" :overview="overview" />
      <template v-if="node && overview">
        <StorageUsagePanel :node="node" :submitting="submitting" @purge="pending = { kind: 'purge' }" />
        <StorageDiagnostics :node="node" :submitting="submitting" :automatic-hibernation="overview.automatic_hibernation"
          @hibernate="task => pending = { kind: 'hibernate', task }" />
      </template>
    </div>
    <ConfirmActionModal v-if="pending"
      :show="true" :title="$t(`ops_storage.confirm.${pending.kind}.title`)" :message="$t(`ops_storage.confirm.${pending.kind}.message`)"
      :emphasis-value="pending.kind === 'hibernate' ? pending.task.task_name ?? pending.task.task_id : ''"
      :cancel-text="$t('common.cancel')" :confirm-text="$t('common.confirm')"
      :loading="submitting" tone="warning" @cancel="pending = null" @confirm="confirmAction" />
  </AdminGuard>
</template>

<style scoped>
.storage-page { display: grid; gap: 1rem; min-width: 0; padding-bottom: 1rem; }
.page-loading, .page-error { margin: 0; border-radius: 9px; padding: 0.75rem 1rem; background: #f1f5fa; color: #52657a; font-size: 0.85rem; }
.page-error { color: #a63530; background: #fff0ee; }
</style>
