<script setup lang="ts">
import { computed, onBeforeUnmount, reactive, shallowRef, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import BaseSelect from '@/components/BaseSelect.vue'
import ToggleSwitch from '@/components/ToggleSwitch.vue'
import { BoltIcon, Loader2, Lock, X } from '@/components/icons'
import {
  createExecutionNode,
  testExecutionNodeConnection,
  updateExecutionNode,
} from '@/services/executionNodeApi'
import type {
  ExecutionNodeConnectionTestPayload,
  ExecutionNodeConnectionTestResult,
  ExecutionNodeCreatePayload,
  ExecutionNodeItem,
  ExecutionNodeStatus,
  ExecutionNodeStorageStrategy,
  ExecutionNodeUpdatePayload,
} from '@/types/executionNode'
import ExecutionNodeDiagnostics from './ExecutionNodeDiagnostics.vue'
import { STRATEGY_OPTIONS, formatExecutionNodeError } from './executionNodeFormat'

interface ExecutionNodeFormState {
  node_id: string
  display_name: string
  description: string
  storage_strategy: ExecutionNodeStorageStrategy
  status: ExecutionNodeStatus
  workspace_agent_url: string
  workspace_agent_token: string
  workspace_agent_timeout_seconds: number
  opencode_url: string
  opencode_username: string
  opencode_password: string
  clear_opencode_password: boolean
  max_workspaces: number
  max_concurrent_sessions: number
}

const props = defineProps<{
  show: boolean
  node?: ExecutionNodeItem | null
}>()

const emit = defineEmits<{
  close: []
  saved: [node: ExecutionNodeItem]
}>()

const { t, te } = useI18n()
const form = reactive<ExecutionNodeFormState>(emptyForm())
const saving = shallowRef(false)
const testing = shallowRef(false)
const error = shallowRef('')
const testError = shallowRef('')
const testResult = shallowRef<ExecutionNodeConnectionTestResult | null>(null)
const testedSignature = shallowRef('')

const NODE_ID_PATTERN = /^[A-Za-z0-9][A-Za-z0-9_.-]*$/
const SECRET_MASK = '********'

function emptyForm(): ExecutionNodeFormState {
  return {
    node_id: '',
    display_name: '',
    description: '',
    storage_strategy: 'worktree',
    status: 'enabled',
    workspace_agent_url: '',
    workspace_agent_token: '',
    workspace_agent_timeout_seconds: 300,
    opencode_url: '',
    opencode_username: 'opencode',
    opencode_password: '',
    clear_opencode_password: false,
    max_workspaces: 50,
    max_concurrent_sessions: 10,
  }
}

function formFromNode(node: ExecutionNodeItem): ExecutionNodeFormState {
  return {
    node_id: node.node_id,
    display_name: node.display_name,
    description: node.description,
    storage_strategy: node.storage_strategy,
    status: node.status,
    workspace_agent_url: node.workspace_agent_url,
    // Never backfill secrets: the server masked placeholder is only used as a placeholder.
    workspace_agent_token: '',
    workspace_agent_timeout_seconds: node.workspace_agent_timeout_seconds,
    opencode_url: node.opencode_url,
    opencode_username: node.opencode_username,
    opencode_password: '',
    clear_opencode_password: false,
    max_workspaces: node.max_workspaces,
    max_concurrent_sessions: node.max_concurrent_sessions,
  }
}

function clearSensitiveState() {
  form.workspace_agent_token = ''
  form.opencode_password = ''
  form.clear_opencode_password = false
  error.value = ''
  testError.value = ''
  testResult.value = null
  testedSignature.value = ''
}

function resetForm(node?: ExecutionNodeItem | null) {
  Object.assign(form, node ? formFromNode(node) : emptyForm())
  saving.value = false
  testing.value = false
  clearSensitiveState()
}

watch([() => props.show, () => props.node], ([show, node]) => {
  if (show) resetForm(node)
  else clearSensitiveState()
}, { immediate: true })

const isEdit = computed(() => Boolean(props.node))
const busy = computed(() => saving.value || testing.value)
const editingWorkspaceUsage = computed(() => {
  const node = props.node
  if (!node) return 0
  return node.usage.workspace_count + node.usage.pending_workspace_count
})
const strategyLocked = computed(() => isEdit.value && editingWorkspaceUsage.value > 0)
const agentTokenConfigured = computed(() => Boolean(props.node?.workspace_agent_token_configured))
const opencodePasswordConfigured = computed(() => Boolean(props.node?.opencode_password_configured))
const tokenRequired = computed(() => !isEdit.value || !agentTokenConfigured.value)

const title = computed(() => t(isEdit.value ? 'ops_nodes.form.edit_title' : 'ops_nodes.form.create_title'))
const subtitle = computed(() => t(isEdit.value ? 'ops_nodes.form.edit_subtitle' : 'ops_nodes.form.create_subtitle'))
const statusOptions = computed(() => (['enabled', 'draining', 'disabled'] as ExecutionNodeStatus[])
  .map(value => ({ value, label: t(`ops_nodes.status.${value}`) })))

const tokenPlaceholder = computed(() => {
  if (isEdit.value && agentTokenConfigured.value) {
    return t('ops_nodes.form.token_keep_placeholder', {
      masked: props.node?.workspace_agent_token_masked || SECRET_MASK,
    })
  }
  return t('ops_nodes.form.token_placeholder')
})

const passwordPlaceholder = computed(() => {
  if (form.clear_opencode_password) return t('ops_nodes.form.password_cleared_placeholder')
  if (!isEdit.value) return t('ops_nodes.form.password_placeholder')
  if (opencodePasswordConfigured.value) {
    return t('ops_nodes.form.password_keep_placeholder', {
      masked: props.node?.opencode_password_masked || SECRET_MASK,
    })
  }
  return t('ops_nodes.form.password_not_configured_placeholder')
})

const passwordHint = computed(() => {
  if (form.clear_opencode_password) return t('ops_nodes.form.clear_opencode_hint')
  return t(isEdit.value ? 'ops_nodes.form.password_keep_hint' : 'ops_nodes.form.password_create_hint')
})

function setClearPassword(value: boolean) {
  form.clear_opencode_password = value
  if (value) form.opencode_password = ''
}

function buildTestPayload(): ExecutionNodeConnectionTestPayload {
  const node = props.node
  const payload: ExecutionNodeConnectionTestPayload = {
    node_id: form.node_id.trim(),
    storage_strategy: form.storage_strategy,
    workspace_agent_url: form.workspace_agent_url.trim(),
    workspace_agent_timeout_seconds: Number(form.workspace_agent_timeout_seconds),
    opencode_url: form.opencode_url.trim(),
    opencode_username: form.opencode_username.trim(),
  }
  if (node) payload.existing_node_id = node.node_id
  if (form.workspace_agent_token) payload.workspace_agent_token = form.workspace_agent_token
  if (node) {
    payload.clear_opencode_password = form.clear_opencode_password
    if (!form.clear_opencode_password && form.opencode_password) payload.opencode_password = form.opencode_password
  } else if (form.opencode_password) {
    payload.opencode_password = form.opencode_password
  }
  return payload
}

const testSignature = computed(() => JSON.stringify(form))
const testStale = computed(() => (
  Boolean(testResult.value)
  && testedSignature.value !== ''
  && testedSignature.value !== testSignature.value
))

function isValidHttpUrl(value: string): boolean {
  const text = value.trim()
  if (!text || /\s/.test(text)) return false
  try {
    const url = new URL(text)
    if (url.protocol !== 'http:' && url.protocol !== 'https:') return false
    if (!url.hostname) return false
    if (url.username || url.password) return false
    if (url.search || url.hash || text.includes('?') || text.includes('#')) return false
    return true
  } catch {
    return false
  }
}

function secretIssue(value: string): string {
  if (!value) return ''
  if (!value.trim()) return t('ops_nodes.form.secret_whitespace')
  if (value.includes(SECRET_MASK)) return t('ops_nodes.form.secret_mask_forbidden')
  return ''
}

function validateForm(): string {
  const nodeId = form.node_id.trim()
  if (
    !nodeId
    || nodeId.length > 160
    || !NODE_ID_PATTERN.test(nodeId)
    || nodeId.toLowerCase() === 'auto'
  ) {
    return t('ops_nodes.form.invalid_node_id')
  }
  const displayName = form.display_name.trim()
  if (!displayName || displayName.length > 120) return t('ops_nodes.form.display_name_required')
  if (form.description.trim().length > 500) return t('ops_nodes.form.description_too_long')
  if (!isValidHttpUrl(form.workspace_agent_url)) return t('ops_nodes.form.invalid_agent_url')
  const timeout = Number(form.workspace_agent_timeout_seconds)
  if (!Number.isFinite(timeout) || timeout <= 0) return t('ops_nodes.form.invalid_timeout')
  if (tokenRequired.value && !form.workspace_agent_token.trim()) return t('ops_nodes.form.token_required')
  const tokenIssue = secretIssue(form.workspace_agent_token)
  if (tokenIssue) return tokenIssue
  if (!isValidHttpUrl(form.opencode_url)) return t('ops_nodes.form.invalid_opencode_url')
  const username = form.opencode_username.trim()
  if (!username || username.length > 120) return t('ops_nodes.form.opencode_username_required')
  if (!form.clear_opencode_password) {
    const passwordIssue = secretIssue(form.opencode_password)
    if (passwordIssue) return passwordIssue
  }
  if (isEdit.value && strategyLocked.value && props.node && form.storage_strategy !== props.node.storage_strategy) {
    return t('ops_nodes.form.storage_strategy_locked')
  }
  const maxWorkspaces = Number(form.max_workspaces)
  if (!Number.isInteger(maxWorkspaces) || maxWorkspaces < 1) return t('ops_nodes.form.invalid_positive_int')
  const maxSessions = Number(form.max_concurrent_sessions)
  if (!Number.isInteger(maxSessions) || maxSessions < 1) return t('ops_nodes.form.invalid_positive_int')
  return ''
}

async function runTest() {
  if (busy.value) return
  error.value = ''
  testError.value = ''
  const validation = validateForm()
  if (validation) {
    error.value = validation
    return
  }
  const payload = buildTestPayload()
  const signature = testSignature.value
  testing.value = true
  try {
    const result = await testExecutionNodeConnection(payload)
    testResult.value = result
    testedSignature.value = signature
  } catch (err) {
    testResult.value = null
    testedSignature.value = ''
    testError.value = formatExecutionNodeError(err, 'ops_nodes.errors.test_failed', t, te)
  } finally {
    testing.value = false
  }
}

async function submit() {
  if (busy.value) return
  error.value = ''
  const validation = validateForm()
  if (validation) {
    error.value = validation
    return
  }
  const node = props.node
  saving.value = true
  try {
    let saved: ExecutionNodeItem
    if (node) {
      const payload: ExecutionNodeUpdatePayload = {
        node_id: node.node_id,
        display_name: form.display_name.trim(),
        description: form.description.trim(),
        storage_strategy: form.storage_strategy,
        workspace_agent_url: form.workspace_agent_url.trim(),
        workspace_agent_timeout_seconds: Number(form.workspace_agent_timeout_seconds),
        opencode_url: form.opencode_url.trim(),
        opencode_username: form.opencode_username.trim(),
        max_workspaces: Number(form.max_workspaces),
        max_concurrent_sessions: Number(form.max_concurrent_sessions),
        revision: node.revision,
      }
      // Blank credentials keep the stored ciphertext; never send the masked placeholder.
      if (form.workspace_agent_token) payload.workspace_agent_token = form.workspace_agent_token
      if (form.clear_opencode_password) payload.clear_opencode_password = true
      else if (form.opencode_password) payload.opencode_password = form.opencode_password
      saved = await updateExecutionNode(node.node_id, payload)
    } else {
      const payload: ExecutionNodeCreatePayload = {
        node_id: form.node_id.trim(),
        display_name: form.display_name.trim(),
        description: form.description.trim(),
        storage_strategy: form.storage_strategy,
        status: form.status,
        workspace_agent_url: form.workspace_agent_url.trim(),
        workspace_agent_token: form.workspace_agent_token,
        workspace_agent_timeout_seconds: Number(form.workspace_agent_timeout_seconds),
        opencode_url: form.opencode_url.trim(),
        opencode_username: form.opencode_username.trim(),
        opencode_password: form.opencode_password,
        max_workspaces: Number(form.max_workspaces),
        max_concurrent_sessions: Number(form.max_concurrent_sessions),
      }
      saved = await createExecutionNode(payload)
    }
    // Clear entered plaintext credentials immediately after a successful save.
    form.workspace_agent_token = ''
    form.opencode_password = ''
    form.clear_opencode_password = false
    testResult.value = null
    testedSignature.value = ''
    emit('saved', saved)
  } catch (err) {
    error.value = formatExecutionNodeError(
      err,
      isEdit.value ? 'ops_nodes.errors.update_failed' : 'ops_nodes.errors.create_failed',
      t,
      te,
    )
  } finally {
    saving.value = false
  }
}

function requestClose() {
  if (busy.value) return
  emit('close')
}

function onKeydown(event: KeyboardEvent) {
  if (event.key !== 'Escape' || !props.show) return
  event.preventDefault()
  requestClose()
}

watch(() => props.show, show => {
  if (typeof window === 'undefined') return
  if (show) window.addEventListener('keydown', onKeydown)
  else window.removeEventListener('keydown', onKeydown)
}, { immediate: true })

onBeforeUnmount(() => {
  if (typeof window !== 'undefined') window.removeEventListener('keydown', onKeydown)
})
</script>

<template>
  <div v-if="show" class="mgmt-modal-overlay node-form-overlay" @pointerdown.self="requestClose">
    <div
      class="mgmt-modal node-form-modal"
      role="dialog"
      aria-modal="true"
      aria-labelledby="execution-node-form-title"
    >
      <header class="node-form-header">
        <div>
          <h3 id="execution-node-form-title">{{ title }}</h3>
          <p class="node-form-subtitle">{{ subtitle }}</p>
        </div>
        <button
          type="button"
          class="node-form-close"
          :aria-label="$t('ops_nodes.form.close')"
          :disabled="busy"
          @click="requestClose"
        >
          <X class="w-4 h-4" />
        </button>
      </header>

      <form class="node-form" novalidate @submit.prevent="submit">
        <fieldset class="node-form-section" :disabled="busy">
          <legend>{{ $t('ops_nodes.form.sections.basic') }}</legend>
          <div class="mgmt-form-grid">
            <div class="mgmt-field">
              <label for="node-form-node-id">{{ $t('ops_nodes.form.node_id') }}</label>
              <input
                id="node-form-node-id"
                v-model="form.node_id"
                data-field="node_id"
                class="mgmt-input"
                type="text"
                maxlength="160"
                autocomplete="off"
                spellcheck="false"
                :disabled="isEdit || busy"
                :placeholder="$t('ops_nodes.form.node_id_placeholder')"
              />
              <span class="field-hint">
                {{ isEdit ? $t('ops_nodes.form.node_id_locked') : $t('ops_nodes.form.node_id_hint') }}
              </span>
            </div>
            <div class="mgmt-field">
              <label for="node-form-display-name">{{ $t('ops_nodes.form.display_name') }}</label>
              <input
                id="node-form-display-name"
                v-model="form.display_name"
                data-field="display_name"
                class="mgmt-input"
                type="text"
                maxlength="120"
                :placeholder="$t('ops_nodes.form.display_name_placeholder')"
              />
            </div>
            <div class="mgmt-field full">
              <label for="node-form-description">{{ $t('ops_nodes.form.description') }}</label>
              <textarea
                id="node-form-description"
                v-model="form.description"
                data-field="description"
                class="mgmt-input node-textarea"
                rows="2"
                maxlength="500"
                :placeholder="$t('ops_nodes.form.description_placeholder')"
              />
            </div>
            <div class="mgmt-field full">
              <span class="field-label">{{ $t('ops_nodes.form.storage_strategy') }}</span>
              <div class="strategy-options" role="group" :aria-label="$t('ops_nodes.form.storage_strategy')">
                <button
                  v-for="option in STRATEGY_OPTIONS"
                  :key="option"
                  type="button"
                  class="strategy-option"
                  :class="{ 'is-active': form.storage_strategy === option }"
                  :data-strategy="option"
                  :aria-pressed="form.storage_strategy === option"
                  :disabled="strategyLocked || busy"
                  @click="form.storage_strategy = option"
                >
                  <strong>{{ $t('ops_nodes.strategy.' + option) }}</strong>
                  <span>{{ $t('ops_nodes.strategy_hint.' + option) }}</span>
                </button>
              </div>
              <span
                v-if="strategyLocked"
                class="field-hint field-hint-warn"
                data-field-hint="strategy_locked"
              >
                <Lock class="w-3.5 h-3.5" />
                {{ $t('ops_nodes.form.storage_strategy_locked') }}
              </span>
            </div>
            <div v-if="!isEdit" class="mgmt-field">
              <label for="node-form-status">{{ $t('ops_nodes.form.initial_status') }}</label>
              <BaseSelect
                id="node-form-status"
                v-model="form.status"
                :options="statusOptions"
                :disabled="busy"
                :aria-label="$t('ops_nodes.form.initial_status')"
              />
            </div>
          </div>
        </fieldset>

        <fieldset class="node-form-section" :disabled="busy">
          <legend>{{ $t('ops_nodes.form.sections.quota') }}</legend>
          <div class="mgmt-form-grid">
            <div class="mgmt-field">
              <label for="node-form-max-workspaces">{{ $t('ops_nodes.form.max_workspaces') }}</label>
              <input
                id="node-form-max-workspaces"
                v-model.number="form.max_workspaces"
                data-field="max_workspaces"
                class="mgmt-input"
                type="number"
                min="1"
                step="1"
              />
              <span class="field-hint">{{ $t('ops_nodes.form.max_workspaces_hint') }}</span>
            </div>
            <div class="mgmt-field">
              <label for="node-form-max-sessions">{{ $t('ops_nodes.form.max_concurrent_sessions') }}</label>
              <input
                id="node-form-max-sessions"
                v-model.number="form.max_concurrent_sessions"
                data-field="max_concurrent_sessions"
                class="mgmt-input"
                type="number"
                min="1"
                step="1"
              />
              <span class="field-hint">{{ $t('ops_nodes.form.max_concurrent_sessions_hint') }}</span>
            </div>
          </div>
        </fieldset>

        <fieldset class="node-form-section" :disabled="busy">
          <legend>{{ $t('ops_nodes.form.sections.agent') }}</legend>
          <div class="mgmt-form-grid">
            <div class="mgmt-field">
              <label for="node-form-agent-url">{{ $t('ops_nodes.form.workspace_agent_url') }}</label>
              <input
                id="node-form-agent-url"
                v-model="form.workspace_agent_url"
                data-field="workspace_agent_url"
                class="mgmt-input"
                type="url"
                autocomplete="off"
                spellcheck="false"
                :placeholder="$t('ops_nodes.form.workspace_agent_url_placeholder')"
              />
            </div>
            <div class="mgmt-field">
              <label for="node-form-agent-timeout">{{ $t('ops_nodes.form.workspace_agent_timeout_seconds') }}</label>
              <input
                id="node-form-agent-timeout"
                v-model.number="form.workspace_agent_timeout_seconds"
                data-field="workspace_agent_timeout_seconds"
                class="mgmt-input"
                type="number"
                min="0.1"
                step="0.1"
              />
            </div>
            <div class="mgmt-field full">
              <label for="node-form-agent-token">{{ $t('ops_nodes.form.workspace_agent_token') }}</label>
              <input
                id="node-form-agent-token"
                v-model="form.workspace_agent_token"
                data-field="workspace_agent_token"
                class="mgmt-input"
                type="password"
                autocomplete="new-password"
                :placeholder="tokenPlaceholder"
              />
              <span class="field-hint">
                {{ isEdit ? $t('ops_nodes.form.token_keep_hint') : $t('ops_nodes.form.token_create_hint') }}
              </span>
            </div>
          </div>
        </fieldset>

        <fieldset class="node-form-section" :disabled="busy">
          <legend>{{ $t('ops_nodes.form.sections.opencode') }}</legend>
          <div class="mgmt-form-grid">
            <div class="mgmt-field">
              <label for="node-form-opencode-url">{{ $t('ops_nodes.form.opencode_url') }}</label>
              <input
                id="node-form-opencode-url"
                v-model="form.opencode_url"
                data-field="opencode_url"
                class="mgmt-input"
                type="url"
                autocomplete="off"
                spellcheck="false"
                :placeholder="$t('ops_nodes.form.opencode_url_placeholder')"
              />
            </div>
            <div class="mgmt-field">
              <label for="node-form-opencode-username">{{ $t('ops_nodes.form.opencode_username') }}</label>
              <input
                id="node-form-opencode-username"
                v-model="form.opencode_username"
                data-field="opencode_username"
                class="mgmt-input"
                type="text"
                maxlength="120"
                autocomplete="off"
                :placeholder="$t('ops_nodes.form.opencode_username_placeholder')"
              />
            </div>
            <div class="mgmt-field full">
              <label for="node-form-opencode-password">{{ $t('ops_nodes.form.opencode_password') }}</label>
              <input
                id="node-form-opencode-password"
                v-model="form.opencode_password"
                data-field="opencode_password"
                class="mgmt-input"
                type="password"
                autocomplete="new-password"
                :disabled="form.clear_opencode_password"
                :placeholder="passwordPlaceholder"
              />
              <span class="field-hint">{{ passwordHint }}</span>
              <div v-if="isEdit" class="clear-password-row">
                <ToggleSwitch
                  :model-value="form.clear_opencode_password"
                  :disabled="busy"
                  data-field="clear_opencode_password"
                  :aria-label="$t('ops_nodes.form.clear_opencode_password')"
                  @update:model-value="setClearPassword"
                />
                <div class="clear-password-copy">
                  <span class="clear-password-label">{{ $t('ops_nodes.form.clear_opencode_password') }}</span>
                  <span class="field-hint">{{ $t('ops_nodes.form.clear_opencode_aria_hint') }}</span>
                </div>
              </div>
            </div>
          </div>
        </fieldset>

        <section class="node-form-section node-test-section">
          <div class="test-section-head">
            <div>
              <h4>{{ $t('ops_nodes.form.sections.diagnostics') }}</h4>
              <p class="field-hint">{{ $t('ops_nodes.form.test_hint') }}</p>
            </div>
            <button
              type="button"
              class="btn-secondary test-button"
              data-action="test-connection"
              :disabled="busy"
              @click="runTest"
            >
              <Loader2 v-if="testing" class="w-4 h-4 spin" />
              <BoltIcon v-else class="w-4 h-4" />
              <span>{{ $t(testing ? 'ops_nodes.form.testing' : 'ops_nodes.form.test_connection') }}</span>
            </button>
          </div>
          <p v-if="testError" class="form-message is-error" role="alert">{{ testError }}</p>
          <div v-if="testResult" class="test-result" data-test-result>
            <ExecutionNodeDiagnostics
              :result="testResult"
              :username="form.opencode_username"
              :closable="false"
            />
            <p v-if="testStale" class="test-stale" data-testid="test-stale" role="status">
              {{ $t('ops_nodes.form.test_stale') }}
            </p>
          </div>
        </section>

        <div v-if="error" class="form-message is-error" role="alert">{{ error }}</div>
        <footer class="node-form-footer">
          <span class="secret-note">{{ $t('ops_nodes.form.saving_secret_note') }}</span>
          <div class="form-actions">
            <button type="button" class="btn-secondary" :disabled="saving" @click="requestClose">
              {{ $t('ops_nodes.form.cancel') }}
            </button>
            <button type="submit" class="btn-primary" data-action="save" :disabled="busy">
              <Loader2 v-if="saving" class="w-4 h-4 spin" />
              <span>{{ $t(saving ? 'ops_nodes.form.saving' : 'ops_nodes.form.save') }}</span>
            </button>
          </div>
        </footer>
      </form>
    </div>
  </div>
</template>

<style scoped src="@/styles/management/management-shared.css"></style>
<style scoped src="./executionNodeForm.css"></style>
