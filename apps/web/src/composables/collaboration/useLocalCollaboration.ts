import { useProvisioningStore } from '@/stores/provisioning'
import type { CheckoutIntent } from '@/components/task-create/lib/localCollaborationIntent'
import { connectionFailed, sessionChanged, readLatest, retryTransport, localErrorKey, taskBusy, timedOut, writerActive, initialVersionAdvanced } from './requestErrors'
import { computed, effectScope, onScopeDispose, reactive, ref, shallowRef, watch, type EffectScope } from 'vue'
import { useI18n } from 'vue-i18n'
import { useAuthStore } from '@/stores/auth'
import { getDesktopApi } from '@/utils/runtime'
import { formatApiError } from '@/utils/error'
import { loadLocalRepoMapping, onRepoPreferencesChanged, readRepoPreferences, saveRepoPreferences } from '@/composables/localRepoPreferences'
import { remoteUrlsMatch } from '@/composables/local-agent/localAgentUtils'
import { chooseGitRemote, getLocalGitRemotes } from '@/composables/local-agent/localGitRemotes'
import { collaborationApi, base64Bytes, bytesBase64, createTrace, decodeCollaborationText, type CollaborationTrace } from '@/services/collaborationApi'
import type { CollaborationBackup, CollaborationCapture, CollaborationConflict, CollaborationInitialDelivery, CollaborationManifest, CollaborationMappingCheck, CollaborationState, LocalCollaborationStatus } from '@/types/collaboration'
import { deliveryDelta, expandManifest, expandStatus, manifestDelta, sameBindings } from '@contracts/collaboration-delta'
import { downloadTaskExport } from './useTaskFileExport'
import { hasJointReceipt, knownStageReview, sameStageReview, stageGrantMatchesReview } from './delivery'
import { checkoutBase } from './checkoutAnchor'

type Grant = {
  purpose: 'stage' | 'apply' | 'input'
  version: string
  binding_id?: string
  expires?: number
  projections?: unknown[]
  signature?: string
}
type ReceiveStagePlan = { manifest: CollaborationManifest; stage_permit?: Grant | null }
const isReceivePlan = (value: unknown): value is ReceiveStagePlan =>
  Boolean(value && typeof value === 'object' && 'manifest' in value)
const sameSnapshotEmptyDiff = (wire: CollaborationManifest, baseline: CollaborationManifest, taskId: string) =>
  wire.task_id === taskId && wire.snapshot_id === baseline.snapshot_id &&
  Boolean(wire.delta && wire.delta.base_snapshot_id === baseline.snapshot_id && !wire.delta.base_repository_set_digest) &&
  wire.repositories.length > 0 &&
  wire.repositories.every(repo => repo.files.length === 0 && (repo.deleted?.length || 0) === 0)
async function expectedStageVersion(taskId: string, snapshotId: string, bindingId: string) {
  const digest = await crypto.subtle.digest('SHA-256', new TextEncoder().encode(JSON.stringify([taskId, snapshotId, bindingId])))
  return Array.from(new Uint8Array(digest), byte => byte.toString(16).padStart(2, '0')).join('')
}
const INSTANCE_KEY = 'collaboration.instance'
const INSTANCE_ID = sessionStorage.getItem(INSTANCE_KEY) || crypto.randomUUID()
sessionStorage.setItem(INSTANCE_KEY, INSTANCE_ID)
function clientId() {
  const key = 'collaboration.client'
  let id = localStorage.getItem(key)
  if (!id) { id = crypto.randomUUID(); localStorage.setItem(key, id) }
  return id
}
function createController(options: { workspaceId: () => string; task: () => Record<string, any> | null }, t: ReturnType<typeof useI18n>['t'], auth: ReturnType<typeof useAuthStore>) {
  const desktop = getDesktopApi()
  const state = shallowRef<CollaborationState | null>(null), local = shallowRef<LocalCollaborationStatus | null>(null)
  function describeError(reason: unknown) {
    if (sessionChanged(reason)) return t('collaboration.sessionChanged')
    if (taskBusy(reason)) return t('collaboration.busy')
    if (timedOut(reason)) return t('collaboration.timeout')
    if (connectionFailed(reason)) return t('collaboration.connectionFailed')
    const localKey = localErrorKey(reason)
    return localKey ? t(`collaboration.${localKey}`) : formatApiError(reason, t('collaboration.failed'))
  }
  const input = shallowRef<CollaborationManifest | null>(null), cloud = shallowRef<CollaborationManifest | null>(null)
  const previewConflicts = shallowRef<CollaborationConflict[]>([])
  const error = shallowRef(''), busy = shallowRef(false), loading = shallowRef(true)
  const establishing = shallowRef(false)
  // A new task has no local input yet. Only its first cloud command may
  // overlap the automatic connection. Ordinary sends still require a receipt.
  const openingNewCheckout = shallowRef(false)
  const preparationRequired = shallowRef(false)
  const participating = shallowRef(false), leaving = shallowRef(false), receivedOnce = shallowRef(false)
  const deliveryRetryRequired = shallowRef(false)
  const mappingChecks = shallowRef<CollaborationMappingCheck[]>([]), operationStage = shallowRef(''), operationSeconds = shallowRef(0)
  let stageStarted = 0
  const setStage = (stage: string) => { operationStage.value = stage; operationSeconds.value = 0; stageStarted = Date.now() }
  const stageClock = setInterval(() => { if (busy.value && operationStage.value) operationSeconds.value = Math.floor((Date.now() - stageStarted) / 1000) }, 1000)
  const directories = shallowRef<{ mapped_repositories?: number; task_root: string; repositories: Array<{ task_repository_id: string; local_worktree_path: string }> } | null>(null)
  const activity = ref({ direction: '', done: 0, total: 0, bytes: 0, totalBytes: 0 })
  const progressive = shallowRef(localStorage.getItem(`collaboration.progressive:${options.task()?.id}`) === 'true')
  const view = ref({ page: 'files', tab: 'all', pair: 'auto', selected: '', selectedConflicts: [] as string[], conflictSetId: '', reviewVersion: '', reviewScope: 'task' as 'all' | 'task' })
  const mappings = ref<Record<string, { local_path: string; configured_git_url: string }>>({})
  const available = Boolean(desktop?.collaboration)
  const identity = reactive({ client_id: clientId(), instance_id: INSTANCE_ID })
  const standaloneKey = `collaboration.handoff:${options.workspaceId()}:${options.task()?.id}`
  let nativeIdentityReady = false, mappingsDirty = true, bindingMetadataLoaded = false
  const supported = computed(() => options.task()?.execution_location === 'SERVER')
  const enabled = computed(() => Boolean(state.value?.enabled))
  const driver = computed(() => state.value?.driver_user_id === auth.user?.id && state.value?.client_id === identity.client_id && state.value?.instance_id === identity.instance_id)
  const remoteSender = computed(() => !desktop && state.value?.driver_user_id === auth.user?.id && state.value?.driver_connected === true)
  const canReconnect = computed(() => available && enabled.value && state.value?.driver_user_id === auth.user?.id && (driver.value || state.value?.driver_connected === false))
  const phase = computed(() => busy.value && !enabled.value ? 'ENABLING' : local.value?.conflicts?.length && state.value?.sync_phase === 'READY' ? 'CONFLICT_PENDING' : state.value?.sync_phase || 'DISABLED')
  const label = computed(() => (preparationRequired.value ? t('collaboration.preparationRequired') : deliveryRetryRequired.value && !busy.value ? t('collaboration.deliveryRetryRequired') : t(`collaboration.phases.${phase.value}`, phase.value)) + (phase.value === 'READY' && local.value?.local_changes?.length ? ` · ${t('collaboration.localCount', { count: local.value.local_changes.length })}` : ''))
  const held = computed(() => state.value?.joint?.allow === false && phase.value === 'DELIVERY_PENDING')
  const blocked = computed(() => supported.value && (busy.value || leaving.value || (participating.value || remoteSender.value) && (loading.value || enabled.value && (preparationRequired.value || Boolean(error.value) || local.value?.state === 'RECOVERY_REQUIRED' || (!driver.value && !remoteSender.value) || state.value?.driver_connected === false || (!held.value && !['READY', 'DISABLED'].includes(phase.value))))))
  const conflicts = computed(() => participating.value && ['RUNNING', 'WAITING_HITL'].includes(phase.value) ? previewConflicts.value : local.value?.conflicts || [])
  let generation = 0, refreshing = false, disposed = false
  let refreshQueued = false, localRefreshQueued = false, eventVersion = 0, observedVersion = 0
  let lastLease = 0, leaseRetryAt = 0, lastTarget = '', lastProgress = '', lastHandoff = ''
  let failedPreparation: { submission_id: string; operation_id: string; error_message: string } | null = null
  let operationTrace: CollaborationTrace | null = null
  let operationMetrics: { ipcCalls: number; ipcBytes: number } | null = null
  const byteLength = (value: unknown) => {
    try {
      const text = typeof value === 'string' ? value : JSON.stringify(value ?? null) ?? ''
      return new TextEncoder().encode(text).length
    } catch { return 0 }
  }
  const runOperation = async <T>(action: string, run: () => Promise<T>): Promise<T> => {
    if (operationTrace) return run()
    const trace = createTrace(action)
    operationTrace = trace
    const metrics = { ipcCalls: 0, ipcBytes: 0 }
    operationMetrics = metrics
    const started = performance.now()
    let ok = false
    try {
      const result = await run()
      ok = true
      return result
    } finally {
      const ended = performance.now()
      const durationMs = Math.max(0, Math.round(ended - started))
      operationTrace = null
      operationMetrics = null
      try {
        performance.measure(`collaboration.operation.${action}`, {
          start: started,
          end: ended,
          detail: { action, trace_id: trace.trace_id, operation_id: trace.operation_id, parent_op_id: trace.parent_op_id, ipcCalls: metrics.ipcCalls, ipcBytes: metrics.ipcBytes, durationMs, ok },
        })
      } catch { /* Performance timeline is observational only. */ }
    }
  }
  const remote = () => collaborationApi(options.workspaceId(), String(options.task()?.id || ''), operationTrace)
  const executeNative = async (request: { kind: string; payload: Record<string, unknown> }) => {
    if (operationMetrics) operationMetrics.ipcCalls += 1
    const response = await desktop!.collaboration!.execute(request)
    if (operationMetrics) operationMetrics.ipcBytes += byteLength(response)
    return response
  }
  let transportStatus: LocalCollaborationStatus | null = null
  async function snapshot(id: string) {
    const api = remote()
    const start = performance.now()
    const baseline = local.value?.baseline
    const known = baseline?.snapshot_id ? baseline : cloud.value || input.value
    const base = !known && baseline && crypto.subtle ? await checkoutBase(baseline) : known
    if (base && !known) performance.measure('collaboration.snapshot.anchor', { start })
    const wire = await retryTransport(() => api.snapshot(id, base?.snapshot_id))
    performance.measure('collaboration.snapshot.fetch', { start })
    performance.measure(wire.delta ? 'collaboration.snapshot.delta' : 'collaboration.snapshot.full', { start })
    const expand = performance.now()
    const manifest = expandManifest(base, wire)
    performance.measure('collaboration.snapshot.expand', { start: expand })
    return manifest
  }
  type Download = { base?: CollaborationManifest | null; wire: CollaborationManifest }
  const native = async <T>(kind: string, payload: Record<string, unknown>, approved?: Grant, download?: Download): Promise<T> => {
    if (!desktop?.collaboration) throw new Error(t('collaboration.desktopRequired'))
    const target = payload.target as CollaborationManifest | undefined
    const snapshotId = kind === 'restore' ? local.value?.target?.snapshot_id
      : kind === 'prepare' && payload.initial_delivery ? payload.snapshot_id
      : kind === 'accept_input' || (kind === 'reconcile' && (!payload.preview || payload.progressive)) ? target?.snapshot_id : null
    const token = generation
    const request = { ...(kind === 'accept_input' ? { input_receipt: true } : {}), snapshot_id: snapshotId, binding_id: payload.binding_id || local.value?.binding_id || state.value?.binding_id }
    const permitStart = performance.now()
    let permit = snapshotId ? approved ?? await remote().post<Grant>('permit', request) : undefined
    check(token)
    if (snapshotId) performance.measure(kind === 'prepare' ? 'collaboration.first-connect.permit' : 'collaboration.delivery.permit', { start: permitStart })
    const baseline = transportStatus?.transport?.token && local.value?.baseline?.snapshot_id ? local.value.baseline : null
    const wireTarget = target && baseline
      ? permit && download?.base === baseline ? download.wire : manifestDelta(baseline, target)
      : target
    const trace = operationTrace
      ? { trace_id: operationTrace.trace_id, operation_id: operationTrace.operation_id, parent_op_id: operationTrace.parent_op_id }
      : {}
    if (permit?.purpose === 'stage') {
      const manifest = target ?? local.value?.target
      if (!manifest || manifest.snapshot_id !== snapshotId) throw new Error('COLLABORATION_CONTEXT_CHANGED')
      const wire = wireTarget ?? (baseline ? manifestDelta(baseline, manifest) : manifest)
      await executeNative({ kind: 'stage_delivery', payload: {
        task_id: manifest.task_id, target: wire, permit, json_transport: true, ...trace,
      } })
      check(token)
      const apply = performance.now()
      permit = await remote().post<Grant>('permit/apply', { ...request, version: permit.version })
      performance.measure('collaboration.delivery.grant', { start: apply })
      check(token)
    }
    const ipcStart = performance.now()
    const response = await executeNative({ kind, payload: { ...trace, ...payload, permit,
      json_transport: true,
      ...(wireTarget ? { target: wireTarget } : {}),
      delta_transport: true, status_token: transportStatus?.transport?.token,
      large_manifest: state.value?.capabilities?.large_manifest === 1,
    } }) as any
    if (kind === 'prepare') performance.measure('collaboration.first-connect.install', { start: ipcStart })
    const result = typeof response === 'string' ? JSON.parse(response) : response
    const incoming = kind === 'capture' ? result.status : result
    if (incoming?.state && incoming.task_id) {
      transportStatus = expandStatus(transportStatus, incoming)
      return (kind === 'capture' ? { ...result, status: transportStatus } : transportStatus) as T
    }
    return result as T
  }
  const fence = () => ({ ...identity, lease_epoch: state.value!.lease_epoch, expected_state_version: state.value!.state_version, expected_workspace_revision: state.value!.workspace_revision, session_generation: state.value!.session_generation, session_revision: state.value!.session_revision })
  const check = (token: number) => { if (generation !== token || disposed) throw new Error('COLLABORATION_CONTEXT_CHANGED') }
  let renewing = false
  let contentionTimer: ReturnType<typeof setTimeout> | undefined
  const heartbeatLease = () => {
    void renew().catch(reason => {
      error.value = describeError(reason)
      void refresh()
    })
  }
  const renew = async () => {
    const current = state.value
    if (renewing || !(participating.value || establishing.value) || leaving.value || !enabled.value ||
      !driver.value || !current || current.driver_connected === false || Date.now() < leaseRetryAt ||
      Date.now() - lastLease <= 20000) return
    const token = generation, epoch = current.lease_epoch
    const stale = () => disposed || leaving.value || token !== generation || epoch !== state.value?.lease_epoch
    renewing = true
    try {
      const renewed = await remote().post('lease', { ...identity, lease_epoch: epoch })
      if (stale()) return
      lastLease = Date.now(); leaseRetryAt = 0
      if (renewed?.state_version > observedVersion) onEvent({ task_id: options.task()?.id, state_version: renewed.state_version })
    } catch (reason) {
      if (stale()) return
      // A dropped heartbeat during a long checkout must not mask its outcome.
      // Retry a transport failure only once. Never extend the lease locally.
      if (!taskBusy(reason) && !(leaseRetryAt === 0 && (timedOut(reason) || connectionFailed(reason)))) throw reason
      if (!taskBusy(reason)) { leaseRetryAt = Date.now() + 10000; return }
      // A response just after a periodic tick used to skip the next tick.
      // Retry independently so short gaps between workspace locks are usable.
      const retry = Date.now() + 1500
      leaseRetryAt = retry
      clearTimeout(contentionTimer)
      contentionTimer = setTimeout(() => {
        if (stale() || leaseRetryAt !== retry || state.value?.binding_id !== current.binding_id) return
        heartbeatLease()
      }, 1500)
    } finally {
      renewing = false
    }
  }
  let retryAt = 0
  let probingBranch = false
  const refreshDelivery = async () => {
    const current = state.value, joint = current?.joint
    if (!current || probingBranch || busy.value || refreshing || disposed || leaving.value) return
    // If the task finished before its sealed snapshot was announced, catch
    // up only the active driver. A lease heartbeat is not a delivery clock.
    const sealing = participating.value && driver.value && current.sync_phase === 'RUNNING'
      && options.task()?.status === 'ROUND_COMPLETED'
    const waiting = joint?.status === 'pending' || joint?.delivery?.status === 'checking'
    if (!sealing && !((participating.value && waiting) || document.visibilityState === 'visible'
      && (joint?.delivery || waiting || joint?.status === 'expert_aligning'))) return
    probingBranch = true
    const token = generation
    try {
      const started = performance.now()
      const next = await remote().state()
      if (sealing || waiting) performance.measure('collaboration.delivery.check', { start: started })
      if (disposed || token !== generation || busy.value || refreshing || state.value !== current) return
      // A new branch tip does not increment the task's state version. Refresh
      // the card immediately without rescanning the IDE on each branch check.
      state.value = next
      if (next.state_version !== current.state_version || next.driver_connected !== current.driver_connected ||
        (next.joint?.allow && (next.joint.version !== joint?.version || !joint?.allow))) await refresh()
    } catch { /* A failed observation cannot authorize delivery. Retry while visible. */ }
    finally { probingBranch = false }
  }
  const branchClock = setInterval(() => {
    if (state.value?.joint?.delivery?.status !== 'merged') void refreshDelivery()
  }, 2500)
  document.addEventListener('visibilitychange', refreshDelivery)
  window.addEventListener('focus', refreshDelivery)
  const heartbeat = setInterval(() => {
    const current = state.value
    if (retryAt && retryAt <= Date.now() && !busy.value && !refreshing) {
      retryAt = 0
      void refresh()
    }
    if (available && !participating.value && !busy.value && current?.enabled && current.driver_connected
      && current.driver_user_id === auth.user?.id && current.lease_expires_at
      && Date.parse(current.lease_expires_at) <= Date.now()) {
      void refresh()
      return
    }
    heartbeatLease()
  }, 10000)

  function missingBinding(reason: unknown, taskId: string) {
    const message = String(reason)
    const missing = /ENOENT\b[^\r\n]*[\\/]collaboration[\\/]bindings[\\/]([^\\/'"\r\n]+)\.json(?:['"]|$)/i.exec(message)
    return missing?.[1] === taskId || /\bCOLLABORATION_BINDING_MISSING\b/.test(message)
  }
  async function readBinding() {
    const taskId = String(options.task()?.id)
    try { return await native<LocalCollaborationStatus | null>('binding', { task_id: taskId, optional: true }) }
    catch (reason) { if (missingBinding(reason, taskId)) return null; throw reason }
  }
  async function readBindingSummary() {
    const taskId = String(options.task()?.id)
    try { return await native<LocalCollaborationStatus | null>('binding', { task_id: taskId, optional: true, summary: true }) }
    catch (reason) { if (missingBinding(reason, taskId)) return null; throw reason }
  }

  const dedicated = new Map<string, string>()
  async function dedicate(repositoryId: string) {
    return runOperation('dedicate', () => dedicateCore(repositoryId))
  }
  async function dedicateCore(repositoryId: string) {
    const row = mappedRepositories().find(r => r.task_repository_id === repositoryId)
    if (!row || busy.value) return
    const token = generation
    busy.value = true
    try {
      const path = await native<string>('dedicate', { task_id: String(options.task()?.id), repositories: [row] })
      check(token)
      dedicated.set(repositoryId, path)
      // A new path has no checkout proof. Validate it once at activation
      // together with all the other repositories, before acquiring a lease.
      mappingChecks.value = mappingChecks.value.filter(check => check.task_repository_id !== repositoryId)
      await loadMappings()
      check(token)
      error.value = ''
    } catch (reason) { if (token === generation) error.value = describeError(reason) }
    finally { if (token === generation) busy.value = false }
  }
  async function loadMappings() {
    const token = generation, wsId = options.workspaceId()
    mappingsDirty = false
    const preferences = readRepoPreferences(wsId, String(auth.user?.id || ''))
    const next: typeof mappings.value = {}
    for (const repo of state.value?.repositories || []) {
      const mapping = await loadLocalRepoMapping(desktop?.config, wsId, repo, preferences)
      check(token)
      if (mapping) next[repo.task_repository_id] = { ...mapping, local_path: dedicated.get(repo.task_repository_id) || mapping.local_path }
    }
    if (available && (!nativeIdentityReady || !directories.value)) {
      const described = await native<NonNullable<typeof directories.value> & { client_id?: string; instance_id?: string }>('describe', { task_id: String(options.task()?.id), directory_mode: 'MAPPED', repositories: (state.value?.repositories || []).map(repo => ({ ...repo, ...next[repo.task_repository_id] })) })
      check(token); directories.value = described
      if (described.client_id && described.instance_id) Object.assign(identity, { client_id: described.client_id, instance_id: described.instance_id })
      nativeIdentityReady = true
    }
    if (available && !bindingMetadataLoaded) {
      local.value = await readBinding()
      check(token); bindingMetadataLoaded = true
    }
    for (const row of local.value?.repositories || []) {
      if (!row.generation || local.value?.released && !local.value.suspended) continue
      next[row.task_repository_id] = { local_path: row.local_worktree_path, configured_git_url: row.configured_git_url || row.repo_url }
    }
    mappings.value = next
  }

  function bindingPrepared(status: LocalCollaborationStatus | null) {
    const expected = state.value?.repositories.map(repo => repo.task_repository_id).sort() || []
    return Boolean(status?.directory_mode === 'MAPPED' && status.baseline && expected.length && (!status.binding_id || status.binding_id === state.value?.binding_id)
      && JSON.stringify(status.repositories?.map(repo => repo.task_repository_id).sort()) === JSON.stringify(expected)
      && JSON.stringify(status.baseline.repositories.map(repo => repo.task_repository_id).sort()) === JSON.stringify(expected))
  }

  function mappedRepositories() {
    return state.value!.repositories.map(repo => ({ ...repo, ...mappings.value[repo.task_repository_id] }))
  }
  async function inspectMappings(token: number, stage = false) {
    if (directories.value?.mapped_repositories !== 1) throw new Error(t('collaboration.restartDesktop'))
    const repositories = mappedRepositories()
    if (repositories.some(repo => !repo.local_path)) throw new Error(t('collaboration.mappingRequired'))
    setStage('checkingMappings')
    const command = stage ? 'stage_mappings' : 'inspect_mappings'
    const result = await native<{ ready: boolean; checks: CollaborationMappingCheck[] }>(command, { task_id: String(options.task()?.id), repositories })
    check(token); mappingChecks.value = result.checks
    if (!result.ready) throw new Error(t('collaboration.mappingCheckFailed'))
    return repositories
  }

  async function checkMappings() {
    return runOperation('checkMappings', () => checkMappingsCore())
  }
  async function checkMappingsCore() {
    if (busy.value || !available || participating.value && !preparationRequired.value) return
    const token = generation
    busy.value = true; error.value = ''
    try { await loadMappings(); check(token); if (!(local.value?.baseline && (!local.value.released || local.value.suspended))) await inspectMappings(token) }
    catch (reason) { if (token === generation) error.value = describeError(reason) }
    finally { if (token === generation) busy.value = false }
  }

  async function selectMapping(repositoryId: string) {
    return runOperation('selectMapping', () => selectMappingCore(repositoryId))
  }
  async function selectMappingCore(repositoryId: string) {
    if (!desktop || busy.value || participating.value && !preparationRequired.value) return
    const repo = state.value?.repositories.find(row => row.task_repository_id === repositoryId)
    if (!repo) return
    const token = generation
    busy.value = true; error.value = ''
    try {
      const selected = await desktop.git.selectDirectory(); check(token)
      if (selected.canceled || !selected.path) return
      const result = await desktop.git.validateGitRepo(selected.path); check(token)
      if (!result.ok) throw new Error(t('collaboration.ui.invalidRepo'))
      const remotes = await getLocalGitRemotes(selected.path); check(token)
      const remote = chooseGitRemote(remotes, { preferredUrl: repo.repo_url })?.fetchUrl || repo.repo_url
      await desktop.config.setRepoMapping({ workspaceId: options.workspaceId(), remoteUrl: repo.repo_url, localPath: selected.path, gitRemoteUrl: remote }); check(token)
      const preferences = readRepoPreferences(options.workspaceId(), String(auth.user?.id || ''))
        .filter(row => !(repo.repository_id && row.repository_id === repo.repository_id) && !remoteUrlsMatch(row.configured_git_url, repo.repo_url))
      saveRepoPreferences(options.workspaceId(), String(auth.user?.id || ''), [...preferences, { repository_id: repo.repository_id, configured_git_url: remote, local_path: selected.path }])
      mappingChecks.value = []; await loadMappings(); check(token)
      if (state.value?.repositories.every(row => mappings.value[row.task_repository_id])) await inspectMappings(token)
    } catch (reason) { if (token === generation) error.value = describeError(reason) }
    finally { if (token === generation) busy.value = false }
  }

  async function prepareCurrentBinding(token: number, previousBindingId = local.value?.binding_id, inspected?: ReturnType<typeof mappedRepositories>, delivery?: CollaborationInitialDelivery) {
    if (!delivery && bindingPrepared(local.value) && !local.value?.released) { preparationRequired.value = false; return }
    preparationRequired.value = true
    if (mappingsDirty || !nativeIdentityReady) await loadMappings()
    check(token)
    const accepted = state.value!
    const repositories = inspected && JSON.stringify(inspected) === JSON.stringify(mappedRepositories()) ? inspected
      : local.value?.suspended && local.value?.baseline ? mappedRepositories() : await inspectMappings(token)
    setStage(local.value?.suspended && local.value?.baseline ? 'resumingBaseline' : 'capturingBaseline')
    const prepared = await native<LocalCollaborationStatus>('prepare', { ...accepted, task_id: String(options.task()?.id),
      directory_mode: 'MAPPED', previous_binding_id: previousBindingId, repositories, initial_delivery: delivery })
    check(token); local.value = prepared
    if (prepared.initial_capture) {
      const start = Math.max(0, prepared.initial_capture.started_at - performance.timeOrigin)
      performance.measure('collaboration.first-connect.native-capture', {
        start, end: start + prepared.initial_capture.elapsed_ms, detail: prepared.initial_capture,
      })
    }
    if (!bindingPrepared(prepared)) throw new Error(prepared.errors?.join('\n') || t('collaboration.preparationRequired'))
    preparationRequired.value = false
  }

  async function cacheManifest(manifest: CollaborationManifest, token: number, checkoutDelta = false) {
    // A viewed manifest is only metadata. Download relative to the native baseline,
    // even when the server wire delta was empty relative to an already viewed input.
    const base = checkoutDelta ? null : local.value?.baseline
    if (base) manifest = deliveryDelta(base, manifest)
    const api = remote()
    const hashes = [...new Set(manifest.repositories.flatMap(repo => repo.files.map(file => file.sha256)))]
    const sizes = new Map(manifest.repositories.flatMap(repo => repo.files.map(file => [file.sha256, file.size] as const)))
    activity.value = { direction: 'download', done: 0, total: 0, bytes: 0, totalBytes: 0 }
    for (let start = 0; start < hashes.length; start += 8000) {
      const cached = await native<{ missing: string[] }>('missing_objects', { sha256: hashes.slice(start, start + 8000) })
      activity.value.total += cached.missing.length; activity.value.totalBytes += cached.missing.reduce((sum, hash) => sum + (sizes.get(hash) || 0), 0)
      for (let index = 0; index < cached.missing.length;) {
        const keys: string[] = []
        let bytes = 0
        while (index < cached.missing.length && keys.length < 128) {
          const hash = cached.missing[index]
          const size = sizes.get(hash)!
          if (keys.length && bytes + size > 1024 * 1024) break
          keys.push(hash); bytes += size; index++
        }
        check(token)
        const objects = await retryTransport(async () => {
          check(token)
          return keys.length === 1
            ? [{ sha256: keys[0], content: bytesBase64(await api.object(keys[0])) }]
            : api.post<Array<{ sha256: string; content: string }>>('objects/batch', { hashes: keys })
        })
        check(token)
        if (objects.length !== keys.length || objects.some((o, i) => o.sha256 !== keys[i])) throw new Error('CONTENT_OBJECT_DIGEST_MISMATCH')
        await native('cache_objects', { objects })
        check(token)
        activity.value.done += keys.length; activity.value.bytes += bytes
      }
    }
    return { base, wire: manifest }
  }

  async function receipt(snapshotId: string, status: LocalCollaborationStatus, token: number) {
    check(token)
    const payload = {
      ...fence(), operation_id: crypto.randomUUID(), snapshot_id: snapshotId, local_scan_id: crypto.randomUUID(),
      repository_results: (state.value?.repositories || []).map(repo => ({ task_repository_id: repo.task_repository_id, status: status.state === 'RECOVERY_REQUIRED' || status.errors?.length ? 'FAILED' : status.conflicts?.some(row => row.task_repository_id === repo.task_repository_id) ? 'CONFLICTS' : status.local_changes?.some(row => row.task_repository_id === repo.task_repository_id) ? 'LOCAL_CHANGES' : 'ALIGNED' })),
      conflicts: status.conflicts || [], pending_local_changes: status.local_changes || [],
    }
    const api = remote()
    const result = await retryTransport(() => {
      check(token)
      return api.post('receipt', payload)
    })
    check(token); state.value = result
  }

  async function receiveCheckout(delivery: CollaborationInitialDelivery, token: number,
    inspected?: ReturnType<typeof mappedRepositories>, previousBindingId = local.value?.binding_id) {
    const snapshotId = delivery.target.snapshot_id
    if (local.value?.target?.snapshot_id === snapshotId) {
      if (local.value.released) await prepareCurrentBinding(token, previousBindingId)
      await reconcile(local.value?.target || local.value!.baseline!, token)
      return performance.now()
    }
    if (local.value?.baseline?.snapshot_id === snapshotId) {
      await prepareCurrentBinding(token, previousBindingId)
      local.value = await native<LocalCollaborationStatus>('status', {task_id: delivery.target.task_id, verify: true})
    } else {
      const repositories = inspected ?? await inspectMappings(token, true)
      setStage('downloadingChanges')
      const cacheStart = performance.now()
      await cacheManifest(delivery.target, token, true)
      performance.measure('collaboration.first-connect.cache', { start: cacheStart })
      await prepareCurrentBinding(token, previousBindingId, repositories, delivery)
    }
    const target = local.value?.target || local.value?.baseline
    if (!target || target.snapshot_id !== snapshotId) throw new Error('COLLABORATION_INITIAL_DELIVERY_REQUIRED')
    const prepared = performance.now()
    await receipt(snapshotId, local.value!, token)
    cloud.value = input.value = target
    lastTarget = snapshotId
    return prepared
  }

  async function uploadManifest(manifest: CollaborationManifest, token: number, objects = new Map<string, { sha256: string; content: string }>()) {
    const api = remote()
    const uploadIdentity = { ...identity, lease_epoch: state.value!.lease_epoch }, bindingId = state.value!.binding_id
    const checkUpload = () => {
      check(token)
      if (state.value?.binding_id !== bindingId || state.value?.lease_epoch !== uploadIdentity.lease_epoch
        || identity.client_id !== uploadIdentity.client_id || identity.instance_id !== uploadIdentity.instance_id) throw new Error('COLLABORATION_CONTEXT_CHANGED')
    }
    const hashes = [...new Set(manifest.repositories.flatMap(repo => repo.files.map(file => file.sha256)))]
    if (!hashes.length) return
    const sizes = new Map(manifest.repositories.flatMap(repo => repo.files.map(file => [file.sha256, file.size] as const)))
    activity.value = { direction: 'upload', done: 0, total: 0, bytes: 0, totalBytes: 0 }
    for (let start = 0; start < hashes.length; start += 1000) {
      checkUpload()
      const batch = hashes.slice(start, start + 1000)
      const missing = await api.post<{ missing: string[] }>('objects/missing', { hashes: batch })
      checkUpload()
      activity.value.total += missing.missing.length; activity.value.totalBytes += missing.missing.reduce((sum, hash) => sum + (sizes.get(hash) || 0), 0)
      for (let index = 0; index < missing.missing.length; index += 4) {
        await Promise.all(missing.missing.slice(index, index + 4).map(async hash => {
          checkUpload()
          const object = objects.get(hash) || await native<{ sha256: string; content: string }>('read_object', { sha256: hash })
          checkUpload(); await api.upload(hash, base64Bytes(object.content), uploadIdentity)
          checkUpload()
          activity.value.done++; activity.value.bytes += sizes.get(hash) || 0
        }))
      }
    }
  }

  async function reconcile(manifest: CollaborationManifest, token: number, preview = false, approved?: Grant) {
    const ownedBusy = !busy.value
    busy.value = true
    try {
      // Keep the known cloud file list visible even if receiving its bytes fails.
      // This is preview metadata, never evidence of a received local baseline.
      check(token); cloud.value = manifest
      // An interrupted submission may have published the input but no output.
      // A verified native baseline needs only a receipt, never another file write.
      const current = state.value
      if (!preview && driver.value && participating.value && current?.sync_phase === 'DELIVERY_PENDING'
        && manifest.source === 'HUMAN_HANDOFF' && current.input_mode === 'LOCAL'
        && current.snapshot_id === manifest.snapshot_id && current.input_snapshot_id === manifest.snapshot_id
        && local.value?.baseline?.snapshot_id === manifest.snapshot_id && !local.value.target) {
        const verified = await native<LocalCollaborationStatus>('status', { task_id: manifest.task_id, verify: true })
        check(token)
        if (!bindingPrepared(verified) || verified.binding_id !== current.binding_id || verified.released
          || verified.baseline?.snapshot_id !== manifest.snapshot_id || verified.target || verified.conflicts?.length
          || verified.state === 'RECOVERY_REQUIRED' || verified.errors?.length) throw new Error(t('collaboration.preparationRequired'))
        local.value = verified
        await receipt(manifest.snapshot_id, verified, token)
        lastTarget = manifest.snapshot_id
        deliveryRetryRequired.value = false; error.value = ''
        return
      }
      setStage('downloadingChanges')
      const download = await cacheManifest(manifest, token)
      check(token)
      if (preview && progressive.value) {
        const current = await remote().state(); check(token)
        if (current.progress_snapshot_id !== manifest.snapshot_id || !['RUNNING', 'WAITING_HITL'].includes(current.sync_phase)) return
      }
      setStage('applyingChanges')
      const result = await native<LocalCollaborationStatus>('reconcile', { task_id: manifest.task_id, operation_id: `${preview ? 'preview' : 'delivery'}-${manifest.snapshot_id}`, target: manifest, preview, progressive: preview && progressive.value }, approved, download)
      check(token)
      local.value = result; cloud.value = manifest
      if (preview) previewConflicts.value = result.preview_conflicts || []
      if (!preview) { await receipt(manifest.snapshot_id, result, token); lastTarget = manifest.snapshot_id }
      deliveryRetryRequired.value = false; error.value = ''
    } catch (reason) {
      const code = (reason as {response?: {data?: {detail?: {code?: string}}}})?.response?.data?.detail?.code
      if (token === generation && (['DELIVERY_HELD', 'JOINT_CHANGED', 'SNAPSHOT_CHANGED'].includes(code ?? '') || String(reason).includes('目标分支已更新'))) {
        lastTarget = ''
        deliveryRetryRequired.value = false
        // The visible delivery timer refreshes a moved tip. Never spin inside drainUpdates.
        const current = await remote().state()
        check(token); state.value = current
        return
      }
      if (token === generation && !taskBusy(reason)) deliveryRetryRequired.value = true
      throw reason
    } finally { if (ownedBusy && token === generation) busy.value = false }
  }

  async function prepareInput(token: number) {
    const preparation = state.value?.pending_submission_id && state.value.pending_submission_id !== state.value.input_submission_id ? { submission_id: state.value.pending_submission_id, operation_id: `handoff:${state.value.pending_submission_id}` } : null
    if (!preparation || lastHandoff === preparation.operation_id) return
    const api = remote(), taskId = String(options.task()?.id)
    busy.value = true
    try {
      const capture = await native<CollaborationCapture>('capture', { task_id: taskId, operation_id: preparation.operation_id, include_objects: false, session_generation: state.value!.session_generation, session_revision: state.value!.session_revision })
      check(token); local.value = capture.status
      await uploadManifest(capture.manifest, token, new Map((capture.objects || []).map(object => [object.sha256, object])))
      check(token)
      const next = await api.post('handoff', { ...fence(), ...preparation, manifest: capture.manifest, input_cut_seq: capture.input_cut_seq ?? 0 })
      check(token); state.value = next; lastHandoff = preparation.operation_id
    } finally { if (token === generation) busy.value = false }
  }

  async function reportPreparationFailure(token: number) {
    const failure = failedPreparation
    if (!failure) return
    // A lost handoff response may already have advanced this input. Never stop
    // an accepted input, a running Agent, or a newer message on a late failure.
    if (state.value?.pending_submission_id !== failure.submission_id || state.value.input_submission_id === failure.submission_id) {
      failedPreparation = null
      return
    }
    const result = await remote().post('fail-preparation', { ...fence(), ...failure })
    check(token); state.value = result; failedPreparation = null
  }

  async function refreshOnce() {
    const token = generation
    retryAt = 0
    let acknowledgingInput = false
    let preparingId: string | null | undefined
    try {
      const before = state.value
      const started = performance.now()
      let next = await remote().state(); check(token)
      if (participating.value) performance.measure('collaboration.refresh.' + next.sync_phase, { start: started })
      if (receivedOnce.value && next.snapshot_id && cloud.value?.snapshot_id !== next.snapshot_id && !local.value?.conflicts?.length)
        receivedOnce.value = false
      state.value = next; observedVersion = next.state_version
      const sameBinding = (row: CollaborationState) => before?.binding_id === row.binding_id && before?.lease_epoch === row.lease_epoch
      // During author checkout the server holds the row lock. The read-only
      // view can still report an expired timestamp. Only the locked endpoint
      // may confirm this exact lease. TASK_BUSY keeps writes blocked and
      // schedules another state read, never a takeover or a local extension.
      if (participating.value && next.enabled && next.driver_connected === false && driver.value && sameBinding(next)) {
        try {
          const confirmed = await remote().post<CollaborationState>('lease', { ...identity, lease_epoch: next.lease_epoch })
          check(token)
          if (leaving.value || !participating.value || state.value !== next) return
          if (confirmed?.driver_connected === true && confirmed.enabled && sameBinding(confirmed)) {
            next = confirmed
            state.value = next; observedVersion = next.state_version
            lastLease = Date.now(); leaseRetryAt = 0
          }
        } catch (reason) {
          check(token)
          if (taskBusy(reason)) throw reason
          // Unconfirmed or revoked leases must go through normal suspension.
        }
      }
      if (participating.value && (next.driver_connected === false || !driver.value || !sameBinding(next))) {
        await suspendLocal()
        check(token)
        participating.value = false
      }
      if (participating.value && driver.value && next.sync_phase === 'PREPARING' && next.input_mode !== 'CLOUD' && next.pending_submission_id !== next.input_submission_id) preparingId = next.pending_submission_id
      // Retry only the failure report after reconnect; do not capture/upload the
      // same failed input again when the acknowledgement was lost.
      if (failedPreparation && participating.value && driver.value) {
        const stillPending = next.pending_submission_id === failedPreparation.submission_id && next.input_submission_id !== failedPreparation.submission_id
        await reportPreparationFailure(token)
        if (stillPending) return
      }
      if (available && next.repository_configured !== false && (mappingsDirty || !nativeIdentityReady || preparationRequired.value)) await loadMappings()
      check(token); loading.value = false
      if (!next.enabled) { preparationRequired.value = false; deliveryRetryRequired.value = false; return }
      if (!available || !driver.value || !participating.value || leaving.value) return
      if (next.driver_connected === false) return
      await renew(); check(token)
      // Preparation failures require an explicit retry; events must not hide the failure.
      if (preparationRequired.value || deliveryRetryRequired.value) {
        if (preparingId) throw new Error(error.value || t('collaboration.preparationRequired'))
        return
      }
      if (!local.value) await loadMappings()
      const capturesLocal = next.sync_phase === 'PREPARING'
        || (next.snapshot_id !== lastTarget && ['DELIVERY_PENDING', 'CONFLICT_PENDING'].includes(next.sync_phase))
        || (['RUNNING', 'WAITING_HITL'].includes(next.sync_phase) && next.progress_snapshot_id && next.progress_snapshot_id !== lastProgress)
      if (!bindingPrepared(local.value) || !capturesLocal) try {
        const scanned = await native<LocalCollaborationStatus>('status', { task_id: String(options.task()?.id), background: true }); check(token); local.value = scanned
      } catch (reason) {
        if (!bindingPrepared(local.value)) {
          await releaseUnpreparedSession()
          // Older desktop hosts return the filesystem error instead of a domain code.
          if (/COLLABORATION_BINDING_MISSING|ENOENT[^\n]*[\\/]collaboration[\\/]bindings[\\/]/i.test(String(reason))) throw new Error(t('collaboration.preparationRequired'))
        }
        throw reason
      }
      if (!bindingPrepared(local.value)) {
        await releaseUnpreparedSession()
        throw new Error(t('collaboration.preparationRequired'))
      }
      if (next.input_snapshot_id) {
        // Compare the accepted handoff against the native baseline before applying output.
        const accepted = input.value?.snapshot_id === next.input_snapshot_id ? input.value : await snapshot(next.input_snapshot_id); check(token)
        if (next.input_mode !== 'CLOUD' && accepted.source === 'HUMAN_HANDOFF' && !local.value?.target && !local.value?.conflicts?.length
          && (!local.value?.baseline || local.value.baseline.workspace_revision < accepted.workspace_revision)) {
          const operationId = next.input_submission_id ? `handoff:${next.input_submission_id}` : localStorage.getItem(standaloneKey)
          if (!operationId) throw new Error('COLLABORATION_INPUT_RECEIPT_REQUIRED')
          acknowledgingInput = true
          const advanced = await native<LocalCollaborationStatus>('accept_input', { task_id: accepted.task_id, operation_id: operationId, target: accepted }); check(token); local.value = advanced
          acknowledgingInput = false
          if (!next.input_submission_id) localStorage.removeItem(standaloneKey)
        }
        input.value = accepted
      }
      // A verified input can be followed by a held output. Its review action
      // must not inherit a transient error from the previous receipt.
      if (next.joint?.allow === false) { error.value = ''; return }
      if (next.sync_phase === 'PREPARING') await prepareInput(token)
      else if (next.snapshot_id && next.snapshot_id !== lastTarget && ['DELIVERY_PENDING', 'CONFLICT_PENDING'].includes(next.sync_phase)) {
        await reconcile(await snapshot(next.snapshot_id), token)
      } else if (next.sync_phase === 'READY' && next.snapshot_id && next.joint?.accepted &&
        next.joint.delivery && !local.value?.conflicts?.length && !hasJointReceipt(next.joint, next.sync_phase, local.value)) {
        const manifest = await snapshot(next.snapshot_id)
        await cacheManifest(manifest, token); check(token)
        local.value = await native<LocalCollaborationStatus>('reconcile', { task_id: manifest.task_id,
          operation_id: 'pr-' + next.joint.version, target: manifest, preview: false })
        check(token)
      } else if (next.sync_phase === 'READY' && next.snapshot_id && !cloud.value) {
        const final = await snapshot(next.snapshot_id); check(token); cloud.value = final; lastTarget = next.snapshot_id
      } else if (['RUNNING', 'WAITING_HITL'].includes(next.sync_phase) && next.progress_snapshot_id && next.progress_snapshot_id !== lastProgress) {
        const candidate = await snapshot(next.progress_snapshot_id); check(token)
        await reconcile(candidate, token, true)
        lastProgress = next.progress_snapshot_id
      }
      error.value = ''
    } catch (reason) {
      if (token === generation) {
        // A lock refusal has not consumed a write. A handoff timeout may have
        // committed it. Observe the authoritative submission before retrying
        // with the same frozen operation ID, never mark either as a failed cut.
        if (taskBusy(reason) || (timedOut(reason) && (preparingId || acknowledgingInput || loading.value))) {
          retryAt = Date.now() + 1000
          return
        }
        error.value = describeError(reason); loading.value = false
        if (preparingId && !failedPreparation) {
          failedPreparation = { submission_id: preparingId, operation_id: `preparation-failed:${preparingId}`, error_message: error.value.slice(0, 1000) }
          try { await reportPreparationFailure(token) } catch { /* Retain the report until a socket/state refresh can confirm it. */ }
        }
      }
    }
  }

  async function refresh() {
    if (!supported.value || !options.task()?.id || disposed || leaving.value) return
    refreshQueued = true
    await drainUpdates()
  }
  async function drainUpdates() {
    if (refreshing || busy.value || disposed || leaving.value) return
    refreshing = true
    try {
      do {
        const remoteRequested = refreshQueued || eventVersion > observedVersion
        const localRequested = localRefreshQueued
        refreshQueued = false; eventVersion = 0; localRefreshQueued = false
        if (remoteRequested) await refreshOnce()
        else if (localRequested && participating.value && !preparationRequired.value && !deliveryRetryRequired.value) await refreshComparison()
      } while ((refreshQueued || localRefreshQueued || eventVersion > observedVersion) && !busy.value && !disposed && !leaving.value)
    } finally { refreshing = false }
  }
  watch(busy, value => { if (!value) { operationStage.value = ''; if (!disposed && !leaving.value && (refreshQueued || localRefreshQueued || eventVersion)) void drainUpdates() } })

  async function releaseUnpreparedSession(leaseEpoch?: number) {
    try { await suspendLocal() } catch { /* 清理期忽略本地挂起次生错误 */ }
    const epoch = leaseEpoch ?? state.value?.lease_epoch
    if (epoch && driver.value && enabled.value) {
      try {
        state.value = await remote().post('release-driver', { ...identity, lease_epoch: epoch, operation_id: crypto.randomUUID() })
      } catch { /* 保留原始失败提示，不覆盖 error */ }
    }
    participating.value = false
    preparationRequired.value = false
  }

  async function attach(payload: Record<string, unknown>, token: number, intent?: CheckoutIntent) {
    let interruptions = 0
    let refreshed = false
    for (let attempt = 0; ; attempt++) {
      check(token)
      if (intent && !intent.active()) throw new Error('COLLABORATION_CONTEXT_CHANGED')
      try { return await remote().enable(payload) }
      catch (error) {
        // A rejected attach has no lease. Only resume an already protected
        // checkout after confirming the same repositories and branch. Never
        // reuse an operation id for a different request or retry a write.
        if (!refreshed && !intent && local.value?.suspended && local.value.baseline &&
          (error as { response?: { data?: { detail?: { code?: string } } } }).response?.data?.detail?.code === 'CHECKOUT_BASE_MISMATCH') {
          const current = await remote().state()
          check(token)
          if (current.enabled || !sameBindings(local.value.baseline.repositories, current.repositories)) throw error
          refreshed = true
          state.value = current
          payload = { ...payload, operation_id: crypto.randomUUID(), checkout: current.repositories.map(
            ({ task_repository_id, base_commit_sha }) => ({ task_repository_id, base_commit_sha })) }
          continue
        }
        // A queued writer can span the entire first turn. The existing, expiring
        // window intent owns this wait. Never claim the checkout twice or mint
        // another operation ID after an ambiguous network failure.
        if (intent && (taskBusy(error) || writerActive(error))) {
          performance.mark('collaboration.first-connect.busy')
          await new Promise(resolve => setTimeout(resolve, Math.min(2000, 200 * 2 ** attempt)))
          continue
        }
        const interrupted = timedOut(error) || connectionFailed(error)
        if (!(taskBusy(error) && attempt < 2 || interrupted && interruptions++ === 0)) throw error
        await new Promise(resolve => setTimeout(resolve, 250 * (interruptions || attempt + 1)))
      }
    }
  }

  async function enable(intent?: CheckoutIntent) {
    return runOperation('enable', () => enableCore(intent))
  }
  async function enableCore(intent?: CheckoutIntent) {
    if (busy.value || !available || !state.value || state.value.repository_configured === false) return
    if (state.value.enabled && intent) return
    if (state.value.enabled) { if (!participating.value) await claimDriver(); else await recover(); return }
    openingNewCheckout.value = Boolean(intent && !local.value && !participating.value)
    establishing.value = true
    busy.value = true; error.value = ''
    const token = generation, taskId = String(options.task()?.id), started = performance.now()
    let acquiredLeaseEpoch: number | undefined
    try {
      if (state.value.capabilities?.checkout_delivery !== 1) throw new Error(t('collaboration.checkoutServerRequired'))
      await loadMappings(); check(token)
      if (state.value.repositories.some(repo => !mappings.value[repo.task_repository_id])) throw new Error(t('collaboration.mappingRequired'))
      local.value = await readBinding()
      check(token)
      let inspected: ReturnType<typeof mappedRepositories> | undefined
      if (intent && !local.value) {
        setStage('checkingMappings')
        const before = mappedRepositories()
        const rows = await intent.claim(before, () => check(token))
        check(token)
        if (mappingsDirty || JSON.stringify(before) !== JSON.stringify(mappedRepositories())) throw new Error('COLLABORATION_CONTEXT_CHANGED')
        for (const row of rows) {
          const mapping = mappings.value[row.task_repository_id]
          if (!row.local_path || !mapping || mapping.local_path === row.local_path) continue
          dedicated.set(row.task_repository_id, row.local_path)
          mapping.local_path = row.local_path
        }
        inspected = mappedRepositories()
      } else if (!local.value?.suspended || !local.value.baseline) inspected = await inspectMappings(token, true)
      const checked = performance.now()
      setStage('enablingCloud')
      // Only retries of this exact attach may replay the operation. On restart
      // the server binding and lease determine whether to claim or enable.
      const operationId = crypto.randomUUID()
      const previousBindingId = local.value?.binding_id
      check(token)
      const { initial_delivery: delivery, ...accepted } = await attach({ ...identity, operation_id: operationId,
        checkout: state.value.repositories.map(({task_repository_id, base_commit_sha}) => ({task_repository_id, base_commit_sha})) }, token, intent)
      check(token); state.value = accepted
      // The same snapshot can require a new receipt under a new lease.
      lastTarget = ''; lastProgress = ''; lastLease = 0; leaseRetryAt = 0
      deliveryRetryRequired.value = false
      acquiredLeaseEpoch = accepted.lease_epoch
      const enabledAt = performance.now()
      preparationRequired.value = true
      let prepared: number
      if (inspected && delivery) {
        try { prepared = await receiveCheckout(delivery, token, inspected, previousBindingId) }
        catch (reason) {
          if (!openingNewCheckout.value || !initialVersionAdvanced(reason)) throw reason
          // A first command can advance the session between stage, permit
          // and receipt. Never retry an old permit or acknowledge a new cut.
          const current = await remote().state()
          check(token)
          if (!current.enabled || current.binding_id !== accepted.binding_id || current.lease_epoch !== acquiredLeaseEpoch
            || !['PREPARING', 'RUNNING', 'WAITING_HITL'].includes(current.sync_phase)
            || local.value?.state === 'RECOVERY_REQUIRED') throw reason
          state.value = current
          await prepareCurrentBinding(token, previousBindingId, inspected)
          prepared = performance.now()
        }
      } else {
        await prepareCurrentBinding(token, previousBindingId, inspected)
        prepared = performance.now()
        // An attach neither acknowledges the current output nor changes the running input.
        const current = await remote().state()
        check(token); state.value = current
        if (current.sync_phase === 'DELIVERY_PENDING' && current.snapshot_id && current.joint?.allow !== false)
          await reconcile(await snapshot(current.snapshot_id), token)
      }
      participating.value = true; receivedOnce.value = false
      performance.measure('collaboration.first-connect.mapping', { start: started, end: checked })
      performance.measure('collaboration.first-connect.server', { start: checked, end: enabledAt })
      performance.measure('collaboration.first-connect.local-wait', { start: enabledAt, end: prepared })
      performance.measure('collaboration.first-connect.delivery', { start: prepared, end: performance.now() })
      performance.measure('collaboration.first-connect.total', { start: started, end: performance.now() })
    } catch (reason) {
      if (token === generation) {
        const message = describeError(reason)
        if (acquiredLeaseEpoch !== undefined) await releaseUnpreparedSession(acquiredLeaseEpoch)
        else { participating.value = false; preparationRequired.value = false }
        error.value = message
      }
    }
    finally {
      void native('cancel_checkout', {task_id: taskId}).catch(() => {})
      if (token === generation) { openingNewCheckout.value = false; establishing.value = false; busy.value = false }
    }
  }

  async function restore(selected: CollaborationConflict[], conflictSetId: string, decision: 'accept' | 'keep' = 'accept') {
    return runOperation('restore', () => restoreCore(selected, conflictSetId, decision))
  }
  async function restoreCore(selected: CollaborationConflict[], conflictSetId: string, decision: 'accept' | 'keep' = 'accept') {
    if (!selected.length || busy.value || (!receivedOnce.value && (!participating.value || !driver.value || !state.value?.snapshot_id || phase.value !== 'CONFLICT_PENDING'))) return
    const token = generation
    busy.value = true; error.value = ''
    try {
      if (!participating.value) await resumeForDownload(token)
      local.value = await native<LocalCollaborationStatus>('restore', { task_id: String(options.task()?.id), operation_id: crypto.randomUUID(), conflict_set_id: conflictSetId, decision, selected: selected.map(row => ({ task_repository_id: row.task_repository_id, path: row.path, expected_sha256: row.expected_sha256 ?? row.local?.sha256 ?? null })) })
      check(token); if (participating.value && state.value?.sync_phase !== 'READY') await receipt(state.value!.snapshot_id!, local.value, token)
    } catch (reason) { if (token === generation) error.value = describeError(reason) }
    finally {
      try { if (!participating.value) await suspendLocal() } catch (reason) { error.value = describeError(reason) }
      if (token === generation) busy.value = false
    }
  }

  async function readRemoteObject(hash: string): Promise<ArrayBuffer> {
    let attempt = 0
    while (true) {
      try {
        return await remote().object(hash)
      } catch (reason) {
        const status = (reason as { response?: { status?: number } })?.response?.status
        const transient = status === 408 || status === 425 || status === 429
          || (typeof status === 'number' && status >= 500)
          || (reason instanceof TypeError)
        if (!transient || attempt >= 2) {
          throw new Error(t('task_deliverables.review_failed'))
        }
        await new Promise(resolve => setTimeout(resolve, 250 * 2 ** attempt))
        attempt += 1
      }
    }
  }

  async function readText(hash: string): Promise<string> {
    let object: { content: string } | null = null
    if (available && state.value?.repository_configured !== false) try { object = await native<{ content: string } | null>('read_object', { sha256: hash, optional: true }) }
    catch (reason) { if (!/\bLOCAL_CONTENT_OBJECT_MISSING\b/.test(String(reason))) throw reason }
    const data = object === null ? new Uint8Array(await readRemoteObject(hash)) : base64Bytes(object.content)
    return decodeCollaborationText(data, t('collaboration.binary'))
  }
  async function refreshComparison() {
    if (busy.value || !available) return
    if (!participating.value && !receivedOnce.value) { mappingsDirty = true; await refresh(); return }
    const token = generation
    try {
      if (mappingsDirty || preparationRequired.value || !participating.value) await loadMappings()
      check(token)
      if (!participating.value || !enabled.value || preparationRequired.value) { await inspectMappings(generation); error.value = ''; return }
      if (!driver.value) return
      const scanned = await native<LocalCollaborationStatus>('status', { task_id: String(options.task()?.id), verify: true })
      check(token); local.value = scanned
      if (cloud.value?.source === 'PROGRESS') {
        const preview = await native<LocalCollaborationStatus>('reconcile', { task_id: String(options.task()?.id), operation_id: `compare-${cloud.value.snapshot_id}`, target: cloud.value, preview: true, progressive: false })
        check(token); previewConflicts.value = preview.preview_conflicts || []
      }
    } catch (reason) { if (token === generation) error.value = describeError(reason) }
  }
  async function handoffLocalChanges() {
    return runOperation('handoffLocalChanges', () => handoffLocalChangesCore())
  }
  async function handoffLocalChangesCore() {
    if (busy.value || !participating.value || !driver.value || state.value?.driver_connected === false || local.value?.state === 'RECOVERY_REQUIRED' || phase.value !== 'READY') return
    error.value = ''
    const operationId = localStorage.getItem(standaloneKey) || `manual-${crypto.randomUUID()}`, token = generation
    localStorage.setItem(standaloneKey, operationId); busy.value = true
    try {
      const capture = await native<CollaborationCapture>('capture', { task_id: String(options.task()?.id), operation_id: operationId, include_drafts: true, include_objects: false, session_generation: state.value!.session_generation, session_revision: state.value!.session_revision })
      check(token); await uploadManifest(capture.manifest, token, new Map())
      const accepted = await remote().post('handoff', { ...fence(), operation_id: operationId, manifest: capture.manifest, input_cut_seq: capture.input_cut_seq ?? 0 }); check(token); state.value = accepted
      const manifest = await snapshot(accepted.input_snapshot_id!); check(token)
      const advanced = await native<LocalCollaborationStatus>('accept_input', { task_id: manifest.task_id, operation_id: operationId, target: manifest }); check(token)
      local.value = advanced; input.value = manifest; cloud.value = manifest; lastTarget = manifest.snapshot_id; localStorage.removeItem(standaloneKey)
    } catch (reason) { if (token === generation) error.value = describeError(reason) }
    finally { if (token === generation) busy.value = false }
  }
  async function listBackups() {
    const empty = { backup_directory: '', backups: [] as CollaborationBackup[] }
    const taskId = String(options.task()?.id || '')
    if (!available || !taskId) return empty
    try { return await native<typeof empty>('backups', { task_id: taskId }) }
    catch (reason) {
      // Older desktop hosts throw ENOENT instead of returning an empty backup list.
      if (missingBinding(reason, taskId)) return empty
      throw reason
    }
  }
  async function exportBackup(backup: CollaborationBackup) {
    if (!desktop || !backup.sha256) return
    const object = await native<{ content: string }>('read_object', { sha256: backup.sha256 })
    const blob = new Blob([base64Bytes(object.content)], { type: 'application/octet-stream' })
    await downloadTaskExport(blob, `${backup.task_repository_id}-${backup.path.replace(/[\\/]/g, '_')}`)
  }
  async function claimDriver() {
    return runOperation('claimDriver', () => claimDriverCore())
  }
  async function claimDriverCore() {
    if (!state.value?.enabled || busy.value || !available) return
    establishing.value = true
    busy.value = true
    const token = generation
    let acquiredLeaseEpoch: number | undefined
    let ready = false
    try {
      await loadMappings(); check(token)
      const claimed = await remote().post('claim-driver', { ...identity, operation_id: crypto.randomUUID() }); check(token); state.value = claimed
      acquiredLeaseEpoch = claimed.lease_epoch
      local.value = await readBinding()
      lastTarget = ''; lastProgress = ''; lastLease = 0; leaseRetryAt = 0; deliveryRetryRequired.value = false; error.value = ''
      check(token)
      if (state.value.recovery_kind === 'SERVER_INPUT') {
        state.value = await remote().post('recover-input', { ...fence(), operation_id: state.value.recovery_operation_id || `handoff:${state.value.pending_submission_id}` }); check(token)
      } else if (state.value.recovery_kind === 'SERVER_OUTPUT' || phase.value === 'STOPPING') {
        state.value = await remote().post('recover-output', { ...fence(), operation_id: crypto.randomUUID() }); check(token)
      }
      if (claimed.checkout_delivery_pending && claimed.snapshot_id) {
        await receiveCheckout(await remote().initialDelivery(claimed.snapshot_id), token)
      } else await prepareCurrentBinding(token)
      participating.value = true; receivedOnce.value = false; ready = true
    } catch (reason) {
      if (token === generation) {
        const message = describeError(reason)
        if (acquiredLeaseEpoch !== undefined) await releaseUnpreparedSession(acquiredLeaseEpoch)
        else { participating.value = false; preparationRequired.value = false }
        error.value = message
      }
    }
    finally { establishing.value = false; busy.value = false }
    if (ready) await refresh()
  }
  async function recover() {
    return runOperation('recover', () => recoverCore())
  }
  async function recoverCore() {
    if (busy.value || !driver.value || !state.value || state.value.driver_connected === false) return
    busy.value = true; error.value = ''; setStage('checkingMappings')
    const token = generation
    try {
      const current = await remote().state(); check(token); state.value = current
      if (!driver.value || !current.enabled || current.driver_connected === false) throw new Error(t('collaboration.claimDriverRequired'))
      if (current.joint?.allow === false && current.sync_phase !== 'RECOVERY_REQUIRED') return
      if (state.value.recovery_kind === 'SERVER_INPUT') state.value = await remote().post('recover-input', { ...fence(), operation_id: state.value.recovery_operation_id || `handoff:${state.value.pending_submission_id}` })
      else if (state.value.recovery_kind === 'SERVER_OUTPUT' || phase.value === 'STOPPING') state.value = await remote().post('recover-output', { ...fence(), operation_id: crypto.randomUUID() })
      else if (['RUNNING', 'WAITING_HITL'].includes(state.value.sync_phase) && state.value.progress_snapshot_id) {
        const id = state.value.progress_snapshot_id
        await reconcile(await snapshot(id), token, true); lastProgress = id
      }
      else if (['PREPARING', 'RUNNING', 'WAITING_HITL', 'SETTLING'].includes(current.sync_phase)) {
        // No new output exists yet. Rejoin the regular observer instead of
        // trying to deliver the previous snapshot as this round's output.
        retryAt = Date.now()
      }
      else if (current.checkout_delivery_pending && current.snapshot_id) {
        local.value = await readBinding()
        check(token)
        await receiveCheckout(await remote().initialDelivery(current.snapshot_id), token)
      } else if (state.value.snapshot_id) {
        if (!['DELIVERY_PENDING', 'CONFLICT_PENDING', 'RECOVERY_REQUIRED'].includes(state.value.sync_phase)) throw new Error(t('collaboration.claimDriverRequired'))
        if (preparationRequired.value || !bindingPrepared(local.value)) {
          local.value = await readBinding()
          check(token); await prepareCurrentBinding(token)
        }
        lastTarget = ''; await reconcile(await snapshot(state.value.snapshot_id), token)
      }
      deliveryRetryRequired.value = false; error.value = ''
    } catch (reason) { error.value = describeError(reason) }
    finally { busy.value = false }
  }
  function setProgressive(value: boolean) {
    if (progressive.value === value) return
    progressive.value = value; localStorage.setItem(`collaboration.progressive:${options.task()?.id}`, String(value)); lastProgress = ''
    if (participating.value) void refresh()
  }
  async function suspendLocal() {
    return runOperation('suspendLocal', () => suspendLocalCore())
  }
  async function suspendLocalCore() {
    const bindingId = local.value?.binding_id
    if (!bindingId) return
    await native('suspend', { task_id: String(options.task()?.id), binding_id: bindingId })
    if (local.value) local.value = { ...local.value, released: true, suspended: true }
  }
  async function leave(explicit = false): Promise<boolean> {
    return runOperation('leave', () => leaveCore(explicit))
  }
  async function leaveCore(explicit = false): Promise<boolean> {
    if (leaving.value) return false
    if (!participating.value) return true
    leaving.value = true; generation++; refreshQueued = false; localRefreshQueued = false; eventVersion = 0
    transportStatus = null
    const lease = state.value && { ...identity, lease_epoch: state.value.lease_epoch, operation_id: crypto.randomUUID() }
    try {
      await suspendLocal()
      if (lease && driver.value && enabled.value) {
        // Navigation releases the lease. The switch also detaches the device
        // unless a local conflict or an unfinished handoff still needs it.
        const detach = explicit && ['READY', 'DELIVERY_PENDING', 'RUNNING', 'WAITING_HITL'].includes(state.value!.sync_phase)
        const api = remote()
        const payload = detach ? { ...fence(), operation_id: lease.operation_id } : lease
        state.value = await retryTransport(() => api.post(detach ? 'disable' : 'release-driver', payload))
      }
      participating.value = false; error.value = ''; return true
    } catch (reason) { error.value = describeError(reason); return false }
    finally { leaving.value = false; busy.value = false }
  }
  async function resumeForDownload(token: number) {
    await loadMappings(); check(token)
    const binding = await readBindingSummary()
    check(token)
    const repositories = binding?.baseline && binding?.directory_mode === 'MAPPED' ? mappedRepositories() : await inspectMappings(token)
    local.value = await native<LocalCollaborationStatus>('prepare', { ...state.value, task_id: String(options.task()?.id),
      binding_id: binding?.binding_id || `receive-${options.task()?.id}`, directory_mode: 'MAPPED', repositories })
    check(token)
  }
  async function receiveReviewed(action: 'receive' | 'rework' = 'receive') {
    return runOperation('receiveReviewed', () => receiveReviewedCore(action))
  }
  async function receiveReviewedCore(action: 'receive' | 'rework' = 'receive') {
    const assessment = state.value?.joint
    if (!assessment || !driver.value || busy.value) return
    if (action === 'receive' && assessment.status !== 'review') return
    busy.value = true
    const token = generation
    try {
      const { stage_grant: grant, ...next } = await remote().post<CollaborationState & { stage_grant?: Grant }>(`review/${action}`, { ...fence(), snapshot_id: assessment.snapshot_id, version: assessment.version })
      check(token)
      state.value = next
      if (action === 'receive') {
        lastTarget = ''
        // The acceptance response is the fenced state for this driver. A
        // local copy of this exact snapshot can go straight to the signed
        // stage. Both grants still cover the full expanded manifest.
        const base = local.value?.baseline
        if (participating.value && driver.value && next.driver_connected !== false &&
          next.joint?.accepted && next.joint.allow && next.joint.version === assessment.version &&
          next.sync_phase === 'DELIVERY_PENDING' && next.input_snapshot_id === input.value?.snapshot_id &&
          base && base.snapshot_id === next.snapshot_id && !local.value?.target && !local.value?.conflicts?.length &&
          !refreshing && !preparationRequired.value) {
          await reconcile(base, token, false, grant?.purpose === 'stage' && grant.version === assessment.version ? grant : undefined)
          return
        }
      }
      busy.value = false
      await refresh()
    } catch (reason) {
      if (token === generation) error.value = describeError(reason)
    } finally { if (token === generation) busy.value = false }
  }
  async function receiveOnce() {
    return runOperation('receiveOnce', () => receiveOnceCore())
  }
  async function receiveOnceCore() {
    if (!available || busy.value || participating.value || !state.value || state.value.joint?.allow === false) return
    const token = generation
    busy.value = true; error.value = ''; receivedOnce.value = false
    try {
      await resumeForDownload(token)
      const before = local.value?.baseline || null
      setStage('downloadingChanges')
      const start = performance.now()
      const base = before && !before.snapshot_id && crypto.subtle ? await checkoutBase(before) : before
      check(token)
      const taskId = String(options.task()?.id || '')
      const bindingId = local.value?.binding_id && (!state.value?.binding_id || state.value.binding_id === local.value.binding_id)
        ? local.value.binding_id : undefined
      const stageBindingId = before?.snapshot_id && bindingId && crypto.subtle ? bindingId : undefined
      const knownReview = stageBindingId ? knownStageReview(state.value?.joint, before, taskId) : null
      const reviewCurrent = () => !knownReview ||
        Boolean(before && sameStageReview(knownStageReview(state.value?.joint, before, taskId), knownReview))
      const payload: Record<string, unknown> = { base_snapshot_id: base?.snapshot_id || null }
      if (stageBindingId) {
        payload.stage_binding_id = stageBindingId
        if (knownReview) payload.stage_review_version = knownReview.version
      }
      const response = await readLatest(
        () => remote().post<CollaborationManifest | ReceiveStagePlan>('latest-snapshot', payload),
        () => check(token), () => setStage('waitingForBaseline'))
      check(token)
      if (String(options.task()?.id || '') !== taskId || !reviewCurrent()) throw new Error('COLLABORATION_CONTEXT_CHANGED')
      const plan: ReceiveStagePlan = isReceivePlan(response) ? response : { manifest: response as CollaborationManifest }
      const wire = plan.manifest
      if (!wire || typeof wire !== 'object') throw new Error('COLLABORATION_CONTEXT_CHANGED')
      let approved: Grant | undefined
      if (plan.stage_permit) {
        const grant = plan.stage_permit
        const currentBinding = local.value?.binding_id || state.value?.binding_id
        if (!before?.snapshot_id || !stageBindingId || !sameSnapshotEmptyDiff(wire, before, taskId) ||
          String(options.task()?.id || '') !== taskId || currentBinding !== stageBindingId ||
          Boolean(state.value?.binding_id && state.value.binding_id !== stageBindingId) ||
          local.value?.baseline?.snapshot_id !== before.snapshot_id ||
          grant.purpose !== 'stage' || grant.binding_id !== stageBindingId ||
          !Array.isArray(grant.projections) ||
          typeof grant.version !== 'string' || !/^[a-f0-9]{64}$/.test(grant.version) ||
          typeof grant.expires !== 'number' || grant.expires <= Date.now() || grant.expires > Date.now() + 60000 ||
          typeof grant.signature !== 'string' || !grant.signature) {
          throw new Error('COLLABORATION_CONTEXT_CHANGED')
        }
        if (knownReview ? !stageGrantMatchesReview(grant, knownReview)
          : grant.projections.length !== 0 ||
            await expectedStageVersion(taskId, before.snapshot_id, stageBindingId) !== grant.version) {
          throw new Error('COLLABORATION_CONTEXT_CHANGED')
        }
        approved = grant
      }
      check(token)
      performance.measure(wire.delta ? 'collaboration.receive.delta' : 'collaboration.receive.full', { start })
      const manifest = expandManifest(base, wire)
      if (approved && (!before?.snapshot_id || manifest.task_id !== taskId || manifest.snapshot_id !== before.snapshot_id ||
        manifest.session_generation !== before.session_generation || manifest.session_revision !== before.session_revision ||
        manifest.workspace_revision !== before.workspace_revision || manifest.repository_set_digest !== before.repository_set_digest)) {
        throw new Error('COLLABORATION_CONTEXT_CHANGED')
      }
      const download = await cacheManifest(manifest, token); check(token)
      if (!reviewCurrent()) throw new Error('COLLABORATION_CONTEXT_CHANGED')
      input.value = before; cloud.value = manifest
      setStage('applyingChanges')
      local.value = await native<LocalCollaborationStatus>('reconcile', { task_id: manifest.task_id, operation_id: `receive-${manifest.snapshot_id}`, target: manifest, preview: false }, approved, download)
      check(token)
      if (local.value.errors?.length || local.value.state === 'RECOVERY_REQUIRED') throw new Error(local.value.errors?.join('\n') || t('collaboration.failed'))
      receivedOnce.value = true
    } catch (reason) { if (token === generation) error.value = describeError(reason) }
    finally {
      try { await suspendLocal() } catch (reason) { if (token === generation && !error.value) error.value = describeError(reason) }
      if (token === generation) busy.value = false
    }
  }
  function onEvent(payload: Record<string, unknown>) {
    const version = Number(payload.state_version || 0)
    // A command response can advance state before its input/manifest is processed.
    // Deduplicate against the last fetched state, not that response's version.
    if (disposed || leaving.value || payload.task_id !== options.task()?.id || version <= observedVersion) return
    eventVersion = Math.max(eventVersion, version)
    void drainUpdates()
  }
  function onConnectionReady(taskId: string) { if (taskId === options.task()?.id) void refresh() }
  const stopLocalUpdates = desktop?.collaboration?.onChanged?.(event => {
    if (disposed || leaving.value || !participating.value || event.task_id !== options.task()?.id) return
    localRefreshQueued = true
    void drainUpdates()
  })
  async function openDirectory(repositoryId?: string) {
    const row = local.value?.repositories?.find(r => !repositoryId || r.task_repository_id === repositoryId)
    if (!row) return
    try {
      const path = await native<string>('task_path', { task_id: local.value!.task_id, taskRepositoryId: row.task_repository_id, generation: row.generation, remoteUrl: row.repo_url })
      await desktop?.system.openPath(path)
    } catch { error.value = '任务目录或分支发生变化，请在仓库与版本中核对' }
  }
  const submissionMetadata = () => {
    // Only a persisted PREPARING state or explicit handoff may upload local input.
    return !held.value && enabled.value && state.value?.driver_connected !== false && (participating.value || remoteSender.value) ? { collaboration: { ...(remoteSender.value ? { request_driver_input: true } : identity), binding_id: state.value?.binding_id, lease_epoch: state.value?.lease_epoch } } : {}
  }
  async function initializationIdentity() {
    if (!available || !supported.value) return undefined
    busy.value = true
    await loadMappings()
    const binding = await readBinding()
    return { ...identity, binding_id: binding?.binding_id || state.value?.binding_id }
  }
  async function resetForInitialization(command: Record<string, any>) {
    if (command.task_id !== options.task()?.id) throw new Error('COLLABORATION_CONTEXT_CHANGED')
    const receipt = await native('initialize', command)
    transportStatus = null
    local.value = await readBinding()
    cloud.value = input.value = null
    lastTarget = ''; lastProgress = ''; lastHandoff = ''; lastLease = 0
    preparationRequired.value = deliveryRetryRequired.value = false
    participating.value = true; receivedOnce.value = false
    localStorage.removeItem(standaloneKey)
    return receipt
  }
  async function finishInitialization() {
    busy.value = false
    await refresh()
  }
  const stopMappingUpdates = onRepoPreferencesChanged(options.workspaceId(), String(auth.user?.id || ''), () => {
    mappingsDirty = true; mappingChecks.value = []
    void refresh()
  })
  watch(() => [options.workspaceId(), options.task()?.id], () => {
    generation++; transportStatus = null; state.value = null; local.value = null; input.value = null; cloud.value = null; error.value = ''; busy.value = false; establishing.value = false; loading.value = supported.value
    lastTarget = ''; lastProgress = ''; lastHandoff = ''; lastLease = 0; leaseRetryAt = 0; failedPreparation = null; mappings.value = {}; preparationRequired.value = false; deliveryRetryRequired.value = false
    retryAt = 0; refreshQueued = false; localRefreshQueued = false; eventVersion = 0; observedVersion = 0; mappingsDirty = true; directories.value = null
    void refresh()
  }, { immediate: true })
  onScopeDispose(() => {
    document.removeEventListener('visibilitychange', refreshDelivery)
    window.removeEventListener('focus', refreshDelivery)
    clearTimeout(contentionTimer)
    clearInterval(branchClock)
    disposed = true; generation++; clearInterval(heartbeat); clearInterval(stageClock); stopMappingUpdates(); stopLocalUpdates?.()
  })
  return { openingNewCheckout, initializationIdentity, resetForInitialization, finishInitialization, participating, leaving, receivedOnce, leave, receiveOnce, receiveReviewed, supported, available, state, local, cloud, input, error, busy, establishing, loading, preparationRequired, mappingChecks, operationStage, operationSeconds, enabled, driver, remoteSender, canReconnect, phase, label, blocked, conflicts, mappings, refresh, enable, restore, readText, openDirectory, submissionMetadata, directories, activity, progressive, setProgressive, claimDriver, recover, onEvent, onConnectionReady, refreshComparison, checkMappings, selectMapping, dedicate, view, handoffLocalChanges, listBackups, exportBackup }
}
type Controller = ReturnType<typeof createController>
const controllers = new Map<string, { scope: EffectScope; controller: Controller; users: number }>()
function ensureController(workspaceId: string, task: Record<string, any>, t: ReturnType<typeof useI18n>['t'], auth: ReturnType<typeof useAuthStore>) {
  const userId = auth.user!.id, key = JSON.stringify([userId, workspaceId, task.id])
  let entry = controllers.get(key)
  if (!entry) {
    const scope = effectScope(true)
    const controller = scope.run(() => {
      watch(() => auth.user?.id, current => { if (current !== userId) { controllers.delete(key); scope.stop() } })
      return createController({ workspaceId: () => workspaceId, task: () => task }, t, auth)
    })!
    entry = { scope, controller, users: 0 }; controllers.set(key, entry)
  }
  entry.users++
  const retained = entry
  return { controller: entry.controller, release: () => {
    retained.users--
    if (retained.users) return
    void retained.controller.leave().finally(() => {
      if (!retained.users) { if (controllers.get(key) === retained) controllers.delete(key); retained.scope.stop() }
    })
  } }
}

/** Drawers share the page controller; leaving the task releases its lease and watchers. */
export function useLocalCollaboration(options: { workspaceId: () => string; task: () => Record<string, any> | null }) {
  const { t } = useI18n(), auth = useAuthStore()
  const active = shallowRef<Controller | null>(null)
  const provision = useProvisioningStore()
  // Chat may already be RUNNING before Git has resolved a commit. Keep the
  // speculative checkout alive and claim it only after provisioning succeeds.
  const preparing = computed(() => {
    const task = options.task()
    return task?.status === 'PROVISIONING' || (task?.task_meta_json?.early_session === true &&
      provision.jobList.some(job => job.kind === 'provision' && job.taskId === task.id && !job.terminal))
  })
  watch(() => [options.workspaceId(), options.task()?.id, options.task()?.execution_location, options.task()?.task_type, preparing.value, auth.user?.id], (_, __, onCleanup) => {
    const task = options.task(), workspaceId = options.workspaceId(), userId = auth.user?.id
    if (!task?.id || preparing.value || task.execution_location !== 'SERVER' || task.task_type === 'DIAGNOSIS' || !userId) { active.value = null; return }
    const retained = ensureController(workspaceId, task, t, auth)
    active.value = retained.controller
    onCleanup(retained.release)
  }, { immediate: true })
  return {
    participating: computed(() => active.value?.participating.value || false), leaving: computed(() => active.value?.leaving.value || false),
    receivedOnce: computed(() => active.value?.receivedOnce.value || false),
    receiveReviewed: async (action?: 'receive' | 'rework') => { await active.value?.receiveReviewed(action) },
    leave: async () => active.value ? active.value.leave(true) : true, receiveOnce: async () => { await active.value?.receiveOnce() },
    viewerId: computed(() => auth.user?.id),
    supported: computed(() => Boolean(active.value)), available: Boolean(getDesktopApi()?.collaboration),
    state: computed(() => active.value?.state.value || null), local: computed(() => active.value?.local.value || null),
    cloud: computed(() => active.value?.cloud.value || null), input: computed(() => active.value?.input.value || null),
    error: computed(() => active.value?.error.value || ''), busy: computed(() => active.value?.busy.value || false),
    establishing: computed(() => active.value?.establishing.value || false),
    startBlocked: computed(() => Boolean(active.value?.blocked.value && !active.value.openingNewCheckout.value)),
    loading: computed(() => active.value?.loading.value || false), enabled: computed(() => active.value?.enabled.value || false),
    preparationRequired: computed(() => active.value?.preparationRequired.value || false),
    mappingChecks: computed(() => active.value?.mappingChecks.value || []),
    operationStage: computed(() => active.value?.operationStage.value || ''), operationSeconds: computed(() => active.value?.operationSeconds.value || 0),
    driver: computed(() => active.value?.driver.value || false), phase: computed(() => active.value?.phase.value || 'OFF'),
    canReconnect: computed(() => active.value?.canReconnect.value || false),
    remoteSender: computed(() => active.value?.remoteSender.value || false),
    label: computed(() => active.value?.label.value || ''), blocked: computed(() => active.value?.blocked.value || false),
    conflicts: computed(() => active.value?.conflicts.value || []), mappings: computed(() => active.value?.mappings.value || {}),
    directories: computed(() => active.value?.directories.value || null), activity: computed(() => active.value?.activity.value || { direction: '', done: 0, total: 0, bytes: 0, totalBytes: 0 }),
    view: computed(() => active.value?.view.value || { page: 'files', tab: 'all', pair: 'auto', selected: '', selectedConflicts: [] as string[], conflictSetId: '', reviewVersion: '', reviewScope: 'task' as 'all' | 'task' }),
    progressive: computed(() => active.value?.progressive.value || false), setProgressive: (value: boolean) => active.value?.setProgressive(value),
    initializationIdentity: async () => active.value?.initializationIdentity(),
    resetForInitialization: async (command: Record<string, any>) => { if (!active.value) throw new Error('COLLABORATION_CONTEXT_CHANGED'); return active.value.resetForInitialization(command) },
    finishInitialization: async () => { await active.value?.finishInitialization() },
    enableForCreation: async (intent: CheckoutIntent) => { await active.value?.enable(intent) },
    refresh: async () => { await active.value?.refresh() }, enable: async () => { await active.value?.enable() },
    restore: async (selected: CollaborationConflict[], id: string, decision: 'accept' | 'keep' = 'accept') => { await active.value?.restore(selected, id, decision) },
    readText: async (hash: string) => { if (!active.value) throw new Error('COLLABORATION_CONTEXT_CHANGED'); return active.value.readText(hash) },
    openDirectory: (repositoryId?: string) => active.value?.openDirectory(repositoryId), submissionMetadata: () => active.value?.submissionMetadata() || {},
    claimDriver: async () => { await active.value?.claimDriver() }, recover: async () => { await active.value?.recover() },
    onEvent: (payload: Record<string, unknown>) => active.value?.onEvent(payload),
    onConnectionReady: (taskId: string) => active.value?.onConnectionReady(taskId),
    refreshComparison: async () => { await active.value?.refreshComparison() },
    dedicate: async (id: string) => { await active.value?.dedicate(id) },
    checkMappings: async () => { await active.value?.checkMappings() }, selectMapping: async (repositoryId: string) => { await active.value?.selectMapping(repositoryId) },
    handoffLocalChanges: async () => { await active.value?.handoffLocalChanges() },
    listBackups: async () => active.value ? active.value.listBackups() : { backup_directory: '', backups: [] as CollaborationBackup[] }, exportBackup: async (backup: CollaborationBackup) => { await active.value?.exportBackup(backup) },
  }
}
export type LocalCollaboration = ReturnType<typeof useLocalCollaboration>
