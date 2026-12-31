type RequestFailure = {
  code?: string
  response?: { status: number; data?: { detail?: { code?: string; retryable?: boolean } } }
}

export function sessionChanged(error: unknown) {
  const response = (error as RequestFailure | null)?.response
  return response?.status === 409 && response.data?.detail?.code === 'SESSION_CHANGED'
}

export function taskBusy(error: unknown) {
  const response = (error as RequestFailure | null)?.response
  return response?.status === 409 && response.data?.detail?.code === 'TASK_BUSY'
}

// Only the read-only snapshot query can wait behind a target branch update.
// Never extend an existing grant or retry the subsequent prepare/apply commands.
export async function readLatest<T>(read: () => Promise<T>, check: () => void, waiting: () => void) {
  const deadline = performance.now() + 75_000
  for (let i = 0; ; i++) {
    check()
    try { return await read() }
    catch (error) {
      const retryable = (error as RequestFailure | null)?.response?.data?.detail?.retryable !== false
      if (!taskBusy(error) || !retryable || performance.now() >= deadline) throw error
      if (i === 0) waiting()
      await new Promise(resolve => setTimeout(resolve, Math.min(250 * (i + 1), 1500)))
    }
  }
}

export function timedOut(error: unknown) {
  const code = (error as RequestFailure | null)?.code
  return code === 'ECONNABORTED' || code === 'ETIMEDOUT'
}

export function connectionFailed(reason: unknown) {
  const error = reason as RequestFailure | null
  if (error?.response) return false
  const message = reason instanceof Error ? reason.message : typeof reason === 'string' ? reason : ''
  return error?.code === 'ERR_NETWORK' || /^error sending request for url\b/i.test(message)
}

// Only for reads and fenced operations with a stable operation ID. Never
// reissue a permit, write to disk or repeat a rejected business decision.
export async function retryTransport<T>(call: () => Promise<T>): Promise<T> {
  try { return await call() }
  catch (reason) {
    if (!timedOut(reason) && !connectionFailed(reason)) throw reason
    await new Promise(resolve => setTimeout(resolve, 250))
    return call()
  }
}

// Tauri rejects failed commands with a string. Map only known codes and
// never render raw Git diagnostics, repository paths or serialized payloads.
const localErrors = new Map([
  ['SNAPSHOT_FILE_CHANGED_DURING_CAPTURE', 'checkoutChanged'],
  ['COLLABORATION_CHECKOUT_BASE_MISMATCH', 'checkoutMismatch'],
  ['COLLABORATION_COMMIT_CHECKOUT_REQUIRED', 'checkoutMismatch'],
  ['COLLABORATION_REPOSITORY_IDENTITY_CHANGED', 'checkoutMismatch'],
  ['COLLABORATION_MAPPING_CHECK_FAILED', 'mappingCheckFailed'],
  ['COLLABORATION_PERMIT_REQUIRED', 'grantExpired'],
  ['COLLABORATION_INVALID_PERMIT', 'grantRejected'],
  ['COLLABORATION_LOCAL_HISTORY_CHANGED', 'localHistoryChanged'],
  ['COLLABORATION_DIRECTORY_IN_USE', 'directoryOccupied'],
])

export function localErrorKey(reason: unknown) {
  const message = reason instanceof Error ? reason.message : typeof reason === 'string' ? reason : ''
  if (/^fatal: (?:unable to connect to |unable to access |could not read from remote repository|could not resolve host)/im.test(message)) return 'gitUnavailable'
  const code = /^(?:Error: )?([A-Z][A-Z0-9_]+)(?=[:\s]|$)/.exec(message)?.[1]
  return code && localErrors.get(code)
}

export function writerActive(error: unknown) {
  const response = (error as RequestFailure | null)?.response
  return response?.status === 409 && response.data?.detail?.code === 'WRITER_ACTIVE'
}

export function initialVersionAdvanced(error: unknown) {
  const response = (error as RequestFailure | null)?.response
  return response?.status === 409 && [
    'TASK_BUSY', 'SESSION_CHANGED', 'SNAPSHOT_CHANGED', 'DELIVERY_HELD',
    'DELIVERY_NOT_PENDING', 'STATE_CHANGED', 'STALE_STATE',
  ].includes(response.data?.detail?.code || '')
}
