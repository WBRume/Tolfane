type RequestFailure = {
  code?: string
  response?: { status: number; data?: { detail?: { code?: string } } }
}

export function taskBusy(error: unknown) {
  const response = (error as RequestFailure | null)?.response
  return response?.status === 409 && response.data?.detail?.code === 'TASK_BUSY'
}

export function timedOut(error: unknown) {
  const code = (error as RequestFailure | null)?.code
  return code === 'ECONNABORTED' || code === 'ETIMEDOUT'
}
