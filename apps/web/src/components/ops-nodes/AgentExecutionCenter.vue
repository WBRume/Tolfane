<script setup lang="ts">
import { computed, shallowRef, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { ElMessage } from 'element-plus'
import AdminGuard from '@/components/config/AdminGuard.vue'
import BaseSelect from '@/components/BaseSelect.vue'
import ConfirmActionModal from '@/components/ConfirmActionModal.vue'
import ExecutionNodeFormModal from '@/components/ops-nodes/ExecutionNodeFormModal.vue'
import ExecutionNodesKpiStrip from '@/components/ops-nodes/ExecutionNodesKpiStrip.vue'
import ExecutionNodeTable from '@/components/ops-nodes/ExecutionNodeTable.vue'
import {
  executionNodeErrorCode,
  formatExecutionNodeError,
  nodeAgentLabel,
} from '@/components/ops-nodes/executionNodeFormat'
import {
  CircleHelp,
  CpuChipIcon,
  ExclamationTriangleIcon,
  Plus,
  RefreshCw,
  X,
} from '@/components/icons'
import { useExecutionNodes } from '@/composables/useExecutionNodes'
import { useFeatureConfig } from '@/composables/useFeatureConfig'
import { useAuthStore } from '@/stores/auth'
import { formatApiError } from '@/utils/error'
import type { Capability, CapabilityStatus, FeatureConfig, FeatureField } from '@/services/featureConfigApi'
import type { ExecutionNodeItem, ExecutionNodeStatus, NodeAgentSchema } from '@/types/executionNode'

interface AgentServiceView {
  feature: string
  title: string
  config?: FeatureConfig
  capability?: Capability
}

interface Notice {
  tone: 'warning' | 'error'
  text: string
}

const props = withDefaults(defineProps<{
  service?: AgentServiceView
  serviceLoading?: boolean
}>(), { serviceLoading: false })

const emit = defineEmits<{
  saved: [config: FeatureConfig, applied: boolean]
  'refresh-capability': []
}>()

const { t, te } = useI18n()
const auth = useAuthStore()

const EMPTY_CONFIG: FeatureConfig = {
  feature: 'agent',
  title: '',
  revision: 0,
  configured: false,
  fields: [],
}
const config = computed<FeatureConfig>(() => props.service?.config ?? EMPTY_CONFIG)
const hasConfig = computed(() => Boolean(props.service?.config))

const {
  values,
  busy,
  testResult,
  testStale,
  invalidSecret,
  error,
  test,
  save,
} = useFeatureConfig(() => config.value)

const {
  items,
  agentSchemas,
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

const EMPTY_SCHEMAS: NodeAgentSchema[] = []
const effectiveSchemas = computed<NodeAgentSchema[]>(() => (
  agentSchemas.value.length ? agentSchemas.value : (config.value.agent_schemas ?? EMPTY_SCHEMAS)
))
const nodeHostedEngineSet = computed<Set<string>>(() => {
  const schemaNames = effectiveSchemas.value.map(schema => schema.name)
  const source = schemaNames.length ? schemaNames : (config.value.node_hosted_backends ?? [])
  return new Set(source)
})
const backendField = computed<FeatureField | undefined>(() => (
  config.value.fields.find(field => field.key === 'backend')
))
const engineOptions = computed(() => (backendField.value?.options ?? []).map(value => ({
  value,
  label: backendField.value?.option_labels?.[value] ?? t('feature_config.options.' + value, value),
})))
const savedEngine = computed(() => {
  const value = backendField.value?.value
  if (typeof value === 'string' && value) return value
  const mode = props.service?.capability?.mode
  return mode && mode !== 'unavailable' ? mode : 'opencode'
})
const selectedEngine = computed(() => {
  const draft = values.backend
  return typeof draft === 'string' && draft ? draft : savedEngine.value
})
const selectedSchema = computed(() => (
  effectiveSchemas.value.find(schema => schema.name === selectedEngine.value)
))
const isNodeHostedEngine = computed(() => nodeHostedEngineSet.value.has(selectedEngine.value))
const engineDirty = computed(() => Boolean(backendField.value) && selectedEngine.value !== savedEngine.value)
const modeLabel = computed(() => {
  if (isNodeHostedEngine.value && selectedSchema.value) return selectedSchema.value.label
  const key = `agent_center.modes.${selectedEngine.value}`
  return te(key) ? t(key) : t('feature_config.options.' + selectedEngine.value, selectedEngine.value)
})
const engineLabel = computed(() => {
  if (isNodeHostedEngine.value) {
    if (selectedSchema.value?.short_label) return selectedSchema.value.short_label
    return nodeAgentLabel(selectedEngine.value, t, te, effectiveSchemas.value)
  }
  return modeLabel.value
})
const engineDescription = computed(() => {
  if (isNodeHostedEngine.value) {
    return t('agent_center.engine_desc.node_hosted', { engine: engineLabel.value })
  }
  const key = `agent_center.engine_desc.${selectedEngine.value}`
  return te(key) ? t(key) : t('agent_center.engine_desc.fallback', { engine: modeLabel.value })
})
const onEngineChange = (value: string) => { values.backend = value }

const enabledNodes = computed(() => items.value.filter(node => node.status === 'enabled'))
const abnormalEnabledNodes = computed(() => (
  enabledNodes.value.filter(node => node.health.health_status !== 'healthy')
))

const configuredNodes = computed(() => (
  items.value.filter(node => Boolean(node.agent_endpoints?.[selectedEngine.value]))
))
const enabledConfiguredNodes = computed(() => (
  configuredNodes.value.filter(node => node.status === 'enabled')
))
const healthyEnabledConfiguredNodes = computed(() => (
  enabledConfiguredNodes.value.filter(node => (
    Boolean(node.health.workspace_agent_ok)
    && Boolean(node.health.agents?.[selectedEngine.value]?.ok)
  ))
))
const abnormalEnabledConfiguredNodes = computed(() => (
  enabledConfiguredNodes.value.filter(node => !(
    Boolean(node.health.workspace_agent_ok)
    && Boolean(node.health.agents?.[selectedEngine.value]?.ok)
  ))
))

const capabilityStatus = computed<CapabilityStatus>(() => props.service?.capability?.status ?? 'UNAVAILABLE')
const clusterState = computed<CapabilityStatus | null>(() => {
  if (!isNodeHostedEngine.value) return null
  if (loading.value && !items.value.length) return null
  if (!configuredNodes.value.length) return 'NOT_CONFIGURED'
  const enabled = enabledConfiguredNodes.value.length
  if (!enabled) return 'UNAVAILABLE'
  const healthy = healthyEnabledConfiguredNodes.value.length
  if (healthy === enabled) return 'READY'
  return healthy > 0 ? 'DEGRADED' : 'UNAVAILABLE'
})
const headerStatus = computed<CapabilityStatus>(() => clusterState.value ?? capabilityStatus.value)
const headerStatusLabel = computed(() => (
  clusterState.value === 'DEGRADED'
    ? t('agent_center.status_partial')
    : t('feature_config.status_' + headerStatus.value)
))
const headerSubtitle = computed(() => {
  if (!isNodeHostedEngine.value) return props.service?.capability?.explanation || engineDescription.value
  if (loading.value && !items.value.length) {
    return props.service?.capability?.explanation || t('agent_center.cluster_loading')
  }
  const total = items.value.length
  const configured = configuredNodes.value.length
  const enabled = enabledConfiguredNodes.value.length
  const healthy = healthyEnabledConfiguredNodes.value.length
  const engine = engineLabel.value
  if (!configured) return t('agent_center.cluster_summary_not_configured', { engine, total })
  if (!enabled) return t('agent_center.cluster_summary_no_healthy', { engine, enabled, total, configured })
  if (healthy === enabled) return t('agent_center.cluster_summary_ready', { engine, healthy, enabled, total })
  if (healthy > 0) return t('agent_center.cluster_summary_degraded', { engine, healthy, enabled, total, configured })
  return t('agent_center.cluster_summary_no_healthy', { engine, enabled, total, configured })
})
const clusterAlertText = computed(() => {
  if (loading.value && !items.value.length) return ''
  if (isNodeHostedEngine.value) {
    if (!configuredNodes.value.length) {
      return t('agent_center.cluster_alert_not_configured', { engine: engineLabel.value })
    }
    const abnormal = abnormalEnabledConfiguredNodes.value
    if (!abnormal.length) return ''
    return t('agent_center.cluster_alert', {
      count: abnormal.length,
      degraded: abnormal.filter(node => node.health.health_status === 'degraded').length,
      unhealthy: abnormal.filter(node => node.health.health_status === 'unhealthy').length,
      unknown: abnormal.filter(node => node.health.health_status === 'unknown').length,
    })
  }
  const abnormal = abnormalEnabledNodes.value
  if (!abnormal.length) return ''
  return t('agent_center.cluster_alert', {
    count: abnormal.length,
    degraded: abnormal.filter(node => node.health.health_status === 'degraded').length,
    unhealthy: abnormal.filter(node => node.health.health_status === 'unhealthy').length,
    unknown: abnormal.filter(node => node.health.health_status === 'unknown').length,
  })
})
const showNodesSection = computed(() => (
  isNodeHostedEngine.value || nodeHostedEngineSet.value.has(savedEngine.value) || items.value.length > 0
))
const showLegacyNotice = computed(() => !isNodeHostedEngine.value && items.value.length > 0)

const failureText = computed(() => (
  failure.value ? formatExecutionNodeError(failure.value, 'ops_nodes.load_failed', t, te, effectiveSchemas.value) : ''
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

watch(() => (auth.user?.is_admin ? auth.user.id : null), (id) => {
  clear()
  formOpen.value = false
  editingNode.value = null
  pendingStatus.value = null
  pendingDelete.value = null
  notice.value = null
  if (id) void load(false)
}, { immediate: true })

async function refreshAll() {
  notice.value = null
  emit('refresh-capability')
  await load(true)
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
    emit('refresh-capability')
  } catch (err) {
    pendingStatus.value = null
    const text = formatExecutionNodeError(err, 'ops_nodes.errors.status_failed', t, te, effectiveSchemas.value)
    notice.value = { tone: 'error', text }
    ElMessage.error(text)
    if (executionNodeErrorCode(err) === 'EXECUTION_NODE_CONFLICT') void load(false)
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
    emit('refresh-capability')
  } catch (err) {
    pendingDelete.value = null
    const text = formatExecutionNodeError(err, 'ops_nodes.errors.delete_failed', t, te, effectiveSchemas.value)
    notice.value = { tone: 'error', text }
    ElMessage.error(text)
    if (executionNodeErrorCode(err) === 'EXECUTION_NODE_IN_USE') void load(false)
  }
}

async function runRowTest(node: ExecutionNodeItem) {
  if (testingId.value) return
  notice.value = null
  try {
    const result = await testNode(node)
    if (!result) return
    if (result.ok) ElMessage.success(t('ops_nodes.messages.test_ok', { name: node.display_name }))
    else ElMessage.warning(t('ops_nodes.messages.test_failed', { name: node.display_name }))
    emit('refresh-capability')
  } catch (err) {
    const text = formatExecutionNodeError(err, 'ops_nodes.errors.test_failed', t, te, effectiveSchemas.value)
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
  emit('refresh-capability')
}

async function runTest() {
  if (busy.value || invalidSecret.value) return
  try {
    await test()
  } catch (err) {
    error.value = formatApiError(err, t('feature_config.failed'), t)
  }
}

async function performSave() {
  try {
    const response = await save()
    if (response) emit('saved', response.config, response.applied)
  } catch (err) {
    error.value = formatApiError(err, t('feature_config.failed'), t)
  }
}

async function runSave() {
  if (busy.value || invalidSecret.value) return
  await performSave()
}

function cancelEngineChange() {
  if (busy.value) return
  values.backend = savedEngine.value
}
</script>

<template>
  <AdminGuard show-hint>
    <section class="agent-execution-center" data-testid="agent-execution-center">
      <header class="agent-center-header">
        <div class="agent-center-identity">
          <div class="agent-header-icon"><CpuChipIcon class="agent-icon" /></div>
          <div class="agent-identity-copy">
            <div class="agent-title-row">
              <h2>{{ $t('feature_config.features.agent') }}</h2>
              <span class="agent-status-badge" :class="headerStatus" data-testid="header-status">
                <i />{{ headerStatusLabel }}
              </span>
              <span class="agent-mode-badge" data-testid="header-mode">{{ modeLabel }}</span>
            </div>
            <p class="agent-header-subtitle" data-testid="header-subtitle">{{ headerSubtitle }}</p>
          </div>
        </div>

        <div class="agent-header-actions">
          <template v-if="isNodeHostedEngine">
            <button type="button" class="btn-secondary agent-action-btn" data-action="refresh" :disabled="loading"
              :title="$t('ops_nodes.refresh_hint')" @click="refreshAll">
              <RefreshCw class="agent-btn-icon" :class="{ spin: loading }" />
              <span>{{ $t(probing ? 'ops_nodes.refreshing' : 'ops_nodes.refresh') }}</span>
            </button>
            <button type="button" class="btn-primary agent-action-btn" data-action="create" @click="openCreate">
              <Plus class="agent-btn-icon" />
              <span>{{ $t('ops_nodes.create') }}</span>
            </button>
          </template>
          <template v-else>
            <button type="button" class="btn-secondary agent-action-btn" data-action="test-config"
              :disabled="!!busy || invalidSecret || !!config.error" @click="runTest">
              <span>{{ $t(busy === 'test' ? 'feature_config.testing' : 'agent_center.test_connection') }}</span>
            </button>
            <button type="button" class="btn-primary agent-action-btn" data-action="save-config"
              :disabled="!!busy || invalidSecret || !!config.error" @click="runSave">
              <span>{{ $t(busy === 'save' ? 'feature_config.saving' : 'feature_config.save') }}</span>
            </button>
          </template>
        </div>
      </header>

      <section class="agent-engine-card" data-section="agent-engine">
        <div class="agent-engine-bar">
          <div class="engine-picker">
            <div class="engine-label-row">
              <label for="feature-agent-backend" class="engine-label">{{ $t('agent_center.engine_label') }}</label>
              <el-tooltip :content="$t('agent_center.engine_hint')" placement="top" :show-after="80">
                <button type="button" class="engine-help"
                  :aria-label="$t('agent_center.engine_label') + '：' + $t('agent_center.engine_hint')">
                  <CircleHelp />
                </button>
              </el-tooltip>
            </div>
            <BaseSelect v-if="backendField" id="feature-agent-backend" class="agent-engine-select"
              :model-value="selectedEngine" :options="engineOptions" :disabled="!!busy"
              :aria-label="$t('agent_center.engine_label')" @update:model-value="onEngineChange" />
          </div>

          <p class="engine-desc" data-testid="engine-desc">{{ engineDescription }}</p>

          <div v-if="engineDirty" class="engine-dirty-actions" data-section="engine-dirty-actions">
            <button type="button" class="btn-primary agent-inline-btn" data-action="save-engine"
              :disabled="!!busy || invalidSecret || !!config.error" @click="runSave">
              {{ $t(busy === 'save' ? 'feature_config.saving' : 'agent_center.save_engine') }}
            </button>
            <button type="button" class="btn-secondary agent-inline-btn" data-action="cancel-engine"
              :disabled="!!busy" @click="cancelEngineChange">
              {{ $t('common.cancel') }}
            </button>
          </div>
        </div>

        <div v-if="!hasConfig" class="engine-empty" role="status">
          {{ $t(serviceLoading ? 'feature_config.probing' : 'feature_config.config_unavailable') }}
        </div>
        <template v-else>
          <p v-if="config.error" class="agent-form-error" role="alert">{{ config.error }}</p>
          <p v-if="error" class="agent-form-error" role="alert">{{ error }}</p>

          <div v-if="testResult" class="probe-result" :class="testResult.status" role="status" aria-live="polite"
            data-testid="test-result">
            <strong>{{ $t('feature_config.status_' + testResult.status) }}</strong>
            <p>{{ testResult.explanation }}</p>
            <p v-if="testResult.guidance" class="probe-guidance">{{ testResult.guidance }}</p>
            <p v-if="testStale" class="stale-result">{{ $t('feature_config.test_stale') }}</p>
          </div>
        </template>
      </section>

      <section v-if="showNodesSection" class="agent-nodes-section" data-section="execution-nodes">
        <div v-if="showLegacyNotice" class="legacy-notice" role="note" data-testid="legacy-notice">
          {{ $t('agent_center.legacy_nodes_notice', { engine: modeLabel }) }}
        </div>

        <div v-if="notice || failure || clusterAlertText" class="agent-alerts">
          <div v-if="notice" class="agent-notice nodes-notice" :data-tone="notice.tone" role="alert">
            <span>{{ notice.text }}</span>
            <button type="button" class="notice-close" :aria-label="$t('ops_nodes.actions.close_notice')"
              @click="notice = null">
              <X class="notice-icon" />
            </button>
          </div>
          <div v-if="failure" class="agent-notice" data-tone="error" role="alert" data-alert="failure">
            <span>{{ failureText }}</span>
            <button type="button" class="btn-secondary agent-retry-btn" data-action="retry" @click="retryLoad">
              {{ $t('ops_nodes.retry') }}
            </button>
          </div>
          <div v-if="clusterAlertText" class="agent-notice cluster-alert" data-tone="warning" role="status"
            data-alert="cluster">
            <ExclamationTriangleIcon class="notice-warning-icon" />
            <span>{{ clusterAlertText }}</span>
          </div>
        </div>

        <ExecutionNodesKpiStrip :summary="summary" />

        <div class="storage-panel agent-node-list">
          <div class="panel-heading">
            <div>
              <h3>{{ $t('ops_nodes.table.title') }}</h3>
              <p>{{ $t('ops_nodes.table.subtitle', { total: items.length }) }}</p>
            </div>
            <button v-if="!isNodeHostedEngine" type="button" class="btn-secondary agent-table-create"
              data-action="create" @click="openCreate">
              <Plus class="agent-btn-icon" />
              <span>{{ $t('ops_nodes.create') }}</span>
            </button>
          </div>
          <p v-if="!items.length && loading" class="empty-table" role="status">{{ $t('ops_nodes.loading') }}</p>
          <p v-else-if="failure && !items.length" class="empty-table" role="status">{{ $t('ops_nodes.load_failed') }}</p>
          <ExecutionNodeTable v-else :nodes="items" :schemas="effectiveSchemas" :status-busy="statusBusy"
            :delete-busy="deleteBusy" :testing-id="testingId" :row-tests="rowTests" @status="requestStatus"
            @test="runRowTest" @edit="openEdit" @delete="requestDelete" @dismiss-test="dismissTest" />
        </div>
      </section>

      <ConfirmActionModal :show="Boolean(pendingStatus)" :title="pendingStatusTitle" :message="pendingStatusMessage"
        :emphasis-label="$t('ops_nodes.confirm.node_label')" :emphasis-value="pendingEmphasis"
        :cancel-text="$t('common.cancel')" :confirm-text="pendingStatusConfirmText" :tone="pendingStatusTone"
        :loading="Boolean(statusBusy)" @cancel="pendingStatus = null" @confirm="confirmStatus" />

      <ConfirmActionModal :show="Boolean(pendingDelete)" :title="$t('ops_nodes.delete.title')"
        :message="pendingDelete
          ? $t('ops_nodes.delete.message', { name: pendingDelete.display_name, nodeId: pendingDelete.node_id })
          : ''"
        :emphasis-label="$t('ops_nodes.confirm.node_label')" :emphasis-value="pendingEmphasis"
        :cancel-text="$t('common.cancel')" :confirm-text="$t('ops_nodes.delete.confirm')" tone="danger"
        :loading="Boolean(deleteBusy)" @cancel="pendingDelete = null" @confirm="confirmDelete" />

      <ExecutionNodeFormModal :show="formOpen" :node="editingNode" :schemas="effectiveSchemas"
        @close="closeForm" @saved="onSaved" />
    </section>
  </AdminGuard>
</template>

<style scoped src="@/styles/management/management-shared.css"></style>
<style scoped src="@/components/ops-storage/storageTables.css"></style>
<style scoped src="@/components/ops-nodes/agentExecutionCenter.css"></style>
