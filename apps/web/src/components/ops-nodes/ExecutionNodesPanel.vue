<script setup lang="ts">
import { computed, shallowRef, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { ElMessage } from 'element-plus'
import AdminGuard from '@/components/config/AdminGuard.vue'
import ConfirmActionModal from '@/components/ConfirmActionModal.vue'
import ExecutionNodeFormModal from '@/components/ops-nodes/ExecutionNodeFormModal.vue'
import ExecutionNodesKpiStrip from '@/components/ops-nodes/ExecutionNodesKpiStrip.vue'
import ExecutionNodeTable from '@/components/ops-nodes/ExecutionNodeTable.vue'
import {
  executionNodeErrorCode,
  formatExecutionNodeError,
} from '@/components/ops-nodes/executionNodeFormat'
import { useExecutionNodes } from '@/composables/useExecutionNodes'
import { useAuthStore } from '@/stores/auth'
import type { ExecutionNodeItem, ExecutionNodeStatus } from '@/types/executionNode'
import { Plus, RefreshCw, X } from '@/components/icons'

interface Notice {
  tone: 'warning' | 'error'
  text: string
}

const emit = defineEmits<{ changed: [] }>()

const { t, te } = useI18n()
const auth = useAuthStore()
const {
  items,
  loading,
  probing,
  failure,
  statusBusy,
  deleteBusy,
  testingId,
  rowTests,
  summary,
  load,
  clear,
  upsertNode,
  updateStatus,
  removeNode,
  testNode,
  dismissTest,
} = useExecutionNodes()

const formOpen = shallowRef(false)
const editingNode = shallowRef<ExecutionNodeItem | null>(null)
const pendingStatus = shallowRef<{ node: ExecutionNodeItem; target: ExecutionNodeStatus } | null>(null)
const pendingDelete = shallowRef<ExecutionNodeItem | null>(null)
const notice = shallowRef<Notice | null>(null)

const failureText = computed(() => (
  failure.value ? formatExecutionNodeError(failure.value, 'ops_nodes.load_failed', t, te) : ''
))

const pendingStatusTitle = computed(() => (
  pendingStatus.value ? t(`ops_nodes.status_confirm.${pendingStatus.value.target}.title`) : ''
))
const pendingStatusMessage = computed(() => (
  pendingStatus.value
    ? t(`ops_nodes.status_confirm.${pendingStatus.value.target}.message`, {
      name: pendingStatus.value.node.display_name,
    })
    : ''
))
const pendingStatusConfirmText = computed(() => (
  pendingStatus.value
    ? t(`ops_nodes.status_confirm.${pendingStatus.value.target}.confirm`)
    : t('common.confirm')
))
const pendingStatusTone = computed<'primary' | 'warning' | 'danger'>(() => {
  const target = pendingStatus.value?.target
  if (target === 'enabled') return 'primary'
  if (target === 'draining') return 'warning'
  return 'danger'
})
const pendingEmphasis = computed(() => {
  const node = pendingStatus.value?.node ?? pendingDelete.value
  return node ? `${node.display_name} (${node.node_id})` : ''
})

watch(() => auth.user?.is_admin ? auth.user.id : null, (id) => {
  clear()
  formOpen.value = false
  editingNode.value = null
  pendingStatus.value = null
  pendingDelete.value = null
  notice.value = null
  if (id) void load(false)
}, { immediate: true })

async function refresh() {
  notice.value = null
  await load(true)
  emit('changed')
}

function retryLoad() {
  notice.value = null
  void load(false)
}

function requestStatus(node: ExecutionNodeItem, target: ExecutionNodeStatus) {
  if (node.status === target || statusBusy.value || deleteBusy.value) return
  notice.value = null
  pendingStatus.value = { node, target }
}

async function confirmStatus() {
  const pending = pendingStatus.value
  if (!pending || statusBusy.value) return
  try {
    const updated = await updateStatus(pending.node.node_id, pending.target, pending.node.revision)
    pendingStatus.value = null
    ElMessage.success(t('ops_nodes.messages.status_updated', {
      name: updated.display_name,
      status: t(`ops_nodes.status.${updated.status}`),
    }))
    emit('changed')
  } catch (error) {
    pendingStatus.value = null
    const text = formatExecutionNodeError(error, 'ops_nodes.errors.status_failed', t, te)
    notice.value = { tone: 'error', text }
    ElMessage.error(text)
    if (executionNodeErrorCode(error) === 'EXECUTION_NODE_CONFLICT') void load(false)
  }
}

function requestDelete(node: ExecutionNodeItem) {
  if (deleteBusy.value) return
  notice.value = null
  if (!node.can_delete) {
    const reason = node.delete_block_reason || t('ops_nodes.delete.blocked_generic')
    notice.value = { tone: 'warning', text: reason }
    ElMessage.warning(reason)
    return
  }
  pendingDelete.value = node
}

async function confirmDelete() {
  const node = pendingDelete.value
  if (!node || deleteBusy.value) return
  try {
    await removeNode(node.node_id)
    pendingDelete.value = null
    ElMessage.success(t('ops_nodes.messages.deleted', { name: node.display_name }))
    emit('changed')
  } catch (error) {
    pendingDelete.value = null
    const text = formatExecutionNodeError(error, 'ops_nodes.errors.delete_failed', t, te)
    notice.value = { tone: 'error', text }
    ElMessage.error(text)
    if (executionNodeErrorCode(error) === 'EXECUTION_NODE_IN_USE') void load(false)
  }
}

async function runRowTest(node: ExecutionNodeItem) {
  if (testingId.value) return
  notice.value = null
  try {
    const result = await testNode(node)
    if (!result) return
    if (result.ok) {
      ElMessage.success(t('ops_nodes.messages.test_ok', { name: node.display_name }))
    } else {
      ElMessage.warning(t('ops_nodes.messages.test_failed', { name: node.display_name }))
    }
    emit('changed')
  } catch (error) {
    const text = formatExecutionNodeError(error, 'ops_nodes.errors.test_failed', t, te)
    notice.value = { tone: 'error', text }
    ElMessage.error(text)
  }
}

function openCreate() {
  notice.value = null
  editingNode.value = null
  formOpen.value = true
}

function openEdit(node: ExecutionNodeItem) {
  notice.value = null
  editingNode.value = node
  formOpen.value = true
}

function closeForm() {
  if (!formOpen.value) return
  formOpen.value = false
  editingNode.value = null
}

function onSaved(saved: ExecutionNodeItem) {
  const wasEditing = Boolean(editingNode.value)
  upsertNode(saved)
  formOpen.value = false
  editingNode.value = null
  ElMessage.success(t(wasEditing ? 'ops_nodes.messages.updated' : 'ops_nodes.messages.created', {
    name: saved.display_name,
  }))
  emit('changed')
}
</script>

<template>
  <AdminGuard show-hint>
    <section class="execution-nodes-panel">
      <header class="nodes-panel-head">
        <div class="nodes-panel-copy">
          <h3>{{ $t('ops_nodes.panel_title') }}</h3>
          <p>{{ $t('ops_nodes.panel_subtitle') }}</p>
        </div>
        <div class="nodes-panel-actions">
          <button
            type="button"
            class="nodes-action-btn"
            data-action="refresh"
            :disabled="loading"
            :title="$t('ops_nodes.refresh_hint')"
            @click="refresh"
          >
            <RefreshCw class="w-4 h-4" :class="{ spin: loading }" />
            <span>{{ $t(probing ? 'ops_nodes.refreshing' : 'ops_nodes.refresh') }}</span>
          </button>
          <button
            type="button"
            class="btn-primary nodes-primary-btn"
            data-action="create"
            @click="openCreate"
          >
            <Plus class="w-4 h-4" />
            <span>{{ $t('ops_nodes.create') }}</span>
          </button>
        </div>
      </header>

      <div v-if="notice" class="nodes-notice" :data-tone="notice.tone" role="alert">
        <span>{{ notice.text }}</span>
        <button
          type="button"
          class="notice-close"
          :aria-label="$t('ops_nodes.actions.close_notice')"
          @click="notice = null"
        >
          <X class="w-3.5 h-3.5" />
        </button>
      </div>

      <ExecutionNodesKpiStrip :summary="summary" />

      <p v-if="failure" class="page-error" role="alert">
        <span>{{ failureText }}</span>
        <button type="button" class="btn-secondary page-retry-btn" data-action="retry" @click="retryLoad">
          {{ $t('ops_nodes.retry') }}
        </button>
      </p>

      <div class="storage-panel">
        <div class="panel-heading">
          <div>
            <h3>{{ $t('ops_nodes.table.title') }}</h3>
            <p>{{ $t('ops_nodes.table.subtitle', { total: items.length }) }}</p>
          </div>
        </div>
        <p v-if="!items.length && loading" class="empty-table" role="status">{{ $t('ops_nodes.loading') }}</p>
        <p v-else-if="failure && !items.length" class="empty-table" role="status">{{ $t('ops_nodes.load_failed') }}</p>
        <ExecutionNodeTable
          v-else
          :nodes="items"
          :status-busy="statusBusy"
          :delete-busy="deleteBusy"
          :testing-id="testingId"
          :row-tests="rowTests"
          @status="requestStatus"
          @test="runRowTest"
          @edit="openEdit"
          @delete="requestDelete"
          @dismiss-test="dismissTest"
        />
      </div>

      <ConfirmActionModal
        :show="Boolean(pendingStatus)"
        :title="pendingStatusTitle"
        :message="pendingStatusMessage"
        :emphasis-label="$t('ops_nodes.confirm.node_label')"
        :emphasis-value="pendingEmphasis"
        :cancel-text="$t('common.cancel')"
        :confirm-text="pendingStatusConfirmText"
        :tone="pendingStatusTone"
        :loading="Boolean(statusBusy)"
        @cancel="pendingStatus = null"
        @confirm="confirmStatus"
      />

      <ConfirmActionModal
        :show="Boolean(pendingDelete)"
        :title="$t('ops_nodes.delete.title')"
        :message="pendingDelete
          ? $t('ops_nodes.delete.message', { name: pendingDelete.display_name, nodeId: pendingDelete.node_id })
          : ''"
        :emphasis-label="$t('ops_nodes.confirm.node_label')"
        :emphasis-value="pendingEmphasis"
        :cancel-text="$t('common.cancel')"
        :confirm-text="$t('ops_nodes.delete.confirm')"
        tone="danger"
        :loading="Boolean(deleteBusy)"
        @cancel="pendingDelete = null"
        @confirm="confirmDelete"
      />

      <ExecutionNodeFormModal
        :show="formOpen"
        :node="editingNode"
        @close="closeForm"
        @saved="onSaved"
      />
    </section>
  </AdminGuard>
</template>

<style scoped src="@/styles/management/management-shared.css"></style>
<style scoped src="@/components/ops-storage/storageTables.css"></style>
<style scoped>
.execution-nodes-panel {
  display: flex;
  flex-direction: column;
  gap: 1rem;
  min-width: 0;
}

.nodes-panel-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  flex-wrap: wrap;
  gap: 0.75rem 1rem;
}

.nodes-panel-copy {
  display: flex;
  flex-direction: column;
  gap: 0.3rem;
  min-width: 0;
}

.nodes-panel-copy h3 {
  margin: 0;
  font-size: 1.02rem;
  font-weight: 700;
  color: #0f172a;
}

.nodes-panel-copy p {
  margin: 0;
  font-size: 0.8125rem;
  color: var(--color-text-muted, #64748b);
  line-height: 1.5;
}

.nodes-panel-actions {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 0.6rem;
}

.nodes-action-btn {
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

.nodes-action-btn:hover:not(:disabled) {
  background: var(--color-primary-50, #f0f9ff);
  border-color: #bae6fd;
  color: var(--color-primary-600, #0284c7);
  transform: translateY(-1px);
}

.nodes-action-btn:disabled {
  opacity: 0.55;
  cursor: not-allowed;
  transform: none;
  box-shadow: none;
}

.nodes-primary-btn {
  height: 36px;
  padding: 0 0.95rem;
  border-radius: 10px;
  font-size: 0.8125rem;
}

.nodes-notice {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 0.75rem;
  padding: 0.65rem 0.9rem;
  border-radius: var(--radius-lg, 12px);
  font-size: 0.82rem;
  line-height: 1.5;
}

.nodes-notice[data-tone='warning'] {
  border: 1px solid #fde68a;
  background: #fffbeb;
  color: #92400e;
}

.nodes-notice[data-tone='error'] {
  border: 1px solid #fecaca;
  background: #fef2f2;
  color: #b91c1c;
}

.notice-close {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 24px;
  height: 24px;
  flex-shrink: 0;
  padding: 0;
  border: 0;
  border-radius: 6px;
  background: transparent;
  color: inherit;
  cursor: pointer;
  opacity: 0.75;
}

.notice-close:hover {
  opacity: 1;
  background: rgba(15, 23, 42, 0.06);
}

.page-error {
  display: flex;
  align-items: center;
  justify-content: space-between;
  flex-wrap: wrap;
  gap: 0.75rem;
  margin: 0;
  padding: 0.75rem 1rem;
  border-radius: var(--radius-lg, 12px);
  background: #fef2f2;
  border: 1px solid #fecaca;
  color: #b91c1c;
  font-size: 0.84rem;
  line-height: 1.5;
}

.page-retry-btn {
  height: 32px;
  padding: 0 0.8rem;
  border-radius: 8px;
  font-size: 0.78rem;
}

/* Keep the embedded 7-column table comfortably inside the detail page width. */
.execution-nodes-panel :deep(.node-desc),
.execution-nodes-panel :deep(.node-root) {
  max-width: 12rem;
}

.execution-nodes-panel :deep(.node-urls) {
  max-width: 10.5rem;
}

.execution-nodes-panel :deep(.node-actions-cell) {
  min-width: 10.5rem;
}
</style>
