import type {
  ExecutionNodeAgentEndpoint,
  ExecutionNodeAgentEndpoints,
  ExecutionNodeHealthStatus,
  ExecutionNodeItem,
  ExecutionNodeStatus,
  ExecutionNodeStorageStrategy,
  NodeAgentSchema,
} from '@/types/executionNode'
import { formatApiError } from '@/utils/error'

type Translator = (key: string, params?: Record<string, unknown>) => string
type KeyExists = (key: string) => boolean

export interface ExecutionNodeErrorDetail {
  code?: string
  message?: string
  details?: Record<string, unknown>
}

export interface ExecutionNodeSummary {
  total: number
  healthy: number
  degraded: number
  unhealthy: number
  unknown: number
  enabled: number
  draining: number
  disabled: number
  workspaceUsed: number
  workspaceTotal: number
  workspacePercent: number
  sessionActive: number
  sessionTotal: number
  sessionPercent: number
}

export const STATUS_OPTIONS: ExecutionNodeStatus[] = ['enabled', 'draining', 'disabled']
export const STRATEGY_OPTIONS: ExecutionNodeStorageStrategy[] = ['worktree', 'xfs_reflink']

export function nodeAgentLabel(
  backend: string,
  t: Translator,
  te?: KeyExists,
  schemas?: NodeAgentSchema[],
): string {
  const shortLabel = schemas?.find(schema => schema.name === backend)?.short_label
  if (shortLabel) return shortLabel
  const key = `ops_nodes.agent_backends.${backend}`
  if (!te || te(key)) return t(key)
  return backend
}

export function formatNodeAgentList(
  backends: string[],
  t: Translator,
  te?: KeyExists,
  schemas?: NodeAgentSchema[],
): string {
  return backends.map(backend => nodeAgentLabel(backend, t, te, schemas)).join(' / ')
}

export function agentEndpointAddress(
  endpoint: ExecutionNodeAgentEndpoint | null | undefined,
  schema?: NodeAgentSchema,
): string {
  if (!endpoint) return ''
  const field = schema?.fields.find(item => item.address_key)
    ?? schema?.fields.find(item => item.kind === 'url')
  const candidate = field ? endpoint[field.key] : endpoint.url
  if (typeof candidate === 'string') return candidate
  return typeof endpoint.url === 'string' ? endpoint.url : ''
}

export function agentEndpointHasSecret(
  endpoint: ExecutionNodeAgentEndpoint | null | undefined,
  key: string,
): boolean {
  return Boolean(endpoint?.[`has_${key}`])
}

export function agentEndpointSecretMasked(
  endpoint: ExecutionNodeAgentEndpoint | null | undefined,
  key: string,
): string {
  const masked = endpoint?.[`${key}_masked`]
  return typeof masked === 'string' ? masked : ''
}

export interface AgentDetailEntry {
  key: string
  label: string
  value: string
}

export function formatAgentDetailEntries(
  details: Record<string, string | number | boolean | null> | null | undefined,
  t: Translator,
  te: KeyExists,
): AgentDetailEntry[] {
  if (!details) return []
  const entries: AgentDetailEntry[] = []
  for (const [key, rawValue] of Object.entries(details)) {
    if (rawValue === null || rawValue === undefined || rawValue === '') continue
    const labelKey = `ops_nodes.diagnostics.detail_keys.${key}`
    const label = te(labelKey) ? t(labelKey) : key
    let value: string
    if (typeof rawValue === 'boolean') {
      if (key.startsWith('has_')) {
        value = t(rawValue
          ? 'ops_nodes.diagnostics.detail_configured'
          : 'ops_nodes.diagnostics.detail_not_configured')
      } else {
        value = t(rawValue
          ? 'ops_nodes.diagnostics.detail_bool_true'
          : 'ops_nodes.diagnostics.detail_bool_false')
      }
    } else if (key === 'auth_mode') {
      const modeKey = `ops_nodes.diagnostics.auth_modes.${rawValue}`
      value = te(modeKey) ? t(modeKey) : String(rawValue)
    } else {
      value = String(rawValue)
    }
    entries.push({ key, label, value })
  }
  return entries
}

export function nodeAgentEndpointEntries(
  endpoints: ExecutionNodeAgentEndpoints | null | undefined,
): Array<[string, ExecutionNodeAgentEndpoint]> {
  if (!endpoints) return []
  const entries: Array<[string, ExecutionNodeAgentEndpoint]> = []
  for (const [name, value] of Object.entries(endpoints)) {
    if (value) entries.push([name, value])
  }
  return entries
}

export function executionNodeErrorDetail(error: unknown): ExecutionNodeErrorDetail | null {
  const detail = (error as { response?: { data?: { detail?: unknown } } } | null | undefined)?.response?.data?.detail
  if (typeof detail === 'object' && detail !== null) return detail as ExecutionNodeErrorDetail
  return null
}

export function executionNodeErrorCode(error: unknown): string | null {
  const code = executionNodeErrorDetail(error)?.code
  return typeof code === 'string' && code ? code : null
}

function countValue(details: Record<string, unknown> | undefined, key: string): number {
  const value = details?.[key]
  return typeof value === 'number' && Number.isFinite(value) ? value : 0
}

export function formatExecutionNodeError(
  error: unknown,
  fallbackKey: string,
  t: Translator,
  te: KeyExists,
  schemas?: NodeAgentSchema[],
): string {
  const detail = executionNodeErrorDetail(error)
  const code = typeof detail?.code === 'string' ? detail.code : null
  if (code) {
    if (code === 'EXECUTION_NODE_IN_USE') {
      const details = detail?.details
      if (details) {
        const backends = Array.isArray(details.backends)
          ? details.backends.filter((item): item is string => typeof item === 'string' && item.length > 0)
          : []
        if (backends.length) {
          return t('ops_nodes.errors.EXECUTION_NODE_IN_USE_BACKENDS', {
            backends: formatNodeAgentList(backends, t, te, schemas),
            workspaces: countValue(details, 'workspace_count'),
            pending: countValue(details, 'pending_workspace_count'),
            jobs: countValue(details, 'active_jobs'),
          })
        }
        return t('ops_nodes.errors.EXECUTION_NODE_IN_USE', {
          workspaces: countValue(details, 'workspace_count'),
          pending: countValue(details, 'pending_workspace_count'),
          jobs: countValue(details, 'active_jobs'),
          deletions: countValue(details, 'pending_deletions'),
        })
      }
      return t('ops_nodes.errors.EXECUTION_NODE_IN_USE_UNKNOWN')
    }
    const key = `ops_nodes.errors.${code}`
    if (te(key)) return t(key)
  }
  return formatApiError(error, t(fallbackKey), t)
}

export function endpointErrorText(
  code: string | null | undefined,
  message: string | null | undefined,
  t: Translator,
  te: KeyExists,
): string {
  if (code) {
    const key = `ops_nodes.errors.${code}`
    if (te(key)) return t(key)
  }
  return message || code || t('ops_nodes.errors.PROBE_FAILED')
}

export function clampPercent(value: number): number {
  if (!Number.isFinite(value)) return 0
  return Math.max(0, Math.min(100, Math.round(value)))
}

export function percentOf(used: number, total: number): number {
  if (!Number.isFinite(used) || !Number.isFinite(total) || total <= 0) return 0
  return clampPercent((used / total) * 100)
}

export function ratioPercent(ratio: number | null | undefined): number {
  if (ratio == null || !Number.isFinite(ratio)) return 0
  return clampPercent(ratio * 100)
}

export function quotaLevel(percent: number): 'ok' | 'warning' | 'critical' {
  if (percent >= 90) return 'critical'
  if (percent >= 75) return 'warning'
  return 'ok'
}

export function formatDateTime(value?: string | null): string {
  if (!value) return '—'
  const date = new Date(value)
  return Number.isNaN(date.getTime()) ? value : date.toLocaleString()
}

export function formatBytes(value?: number | null): string {
  if (value == null || !Number.isFinite(value)) return '—'
  const units = ['B', 'KiB', 'MiB', 'GiB', 'TiB', 'PiB']
  const power = value <= 0 ? 0 : Math.min(Math.floor(Math.log(value) / Math.log(1024)), units.length - 1)
  const scaled = value / 1024 ** power
  return `${scaled.toLocaleString(undefined, { maximumFractionDigits: power === 0 ? 0 : 1 })} ${units[power]}`
}

export function statusTone(status: ExecutionNodeStatus): 'blue' | 'amber' | 'gray' {
  if (status === 'enabled') return 'blue'
  if (status === 'draining') return 'amber'
  return 'gray'
}

export function healthTone(status: ExecutionNodeHealthStatus): 'green' | 'amber' | 'red' | 'gray' {
  if (status === 'healthy') return 'green'
  if (status === 'degraded') return 'amber'
  if (status === 'unhealthy') return 'red'
  return 'gray'
}

export function computeExecutionNodeSummary(items: ExecutionNodeItem[]): ExecutionNodeSummary {
  let healthy = 0
  let degraded = 0
  let unhealthy = 0
  let unknown = 0
  let enabled = 0
  let draining = 0
  let disabled = 0
  let workspaceUsed = 0
  let workspaceTotal = 0
  let sessionActive = 0
  let sessionTotal = 0
  for (const item of items) {
    if (item.health.health_status === 'healthy') healthy += 1
    else if (item.health.health_status === 'degraded') degraded += 1
    else if (item.health.health_status === 'unhealthy') unhealthy += 1
    else unknown += 1
    if (item.status === 'enabled') enabled += 1
    else if (item.status === 'draining') draining += 1
    else disabled += 1
    workspaceUsed += item.usage.workspace_count + item.usage.pending_workspace_count
    workspaceTotal += item.max_workspaces
    sessionActive += item.usage.active_sessions
    sessionTotal += item.max_concurrent_sessions
  }
  return {
    total: items.length,
    healthy,
    degraded,
    unhealthy,
    unknown,
    enabled,
    draining,
    disabled,
    workspaceUsed,
    workspaceTotal,
    workspacePercent: percentOf(workspaceUsed, workspaceTotal),
    sessionActive,
    sessionTotal,
    sessionPercent: percentOf(sessionActive, sessionTotal),
  }
}
