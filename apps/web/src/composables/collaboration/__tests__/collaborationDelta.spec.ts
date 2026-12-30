import { readLatest } from '../requestErrors'
import { describe, expect, it, vi } from 'vitest'
import { deliveryDelta, expandManifest, expandStatus, manifestDelta, statusDelta } from '@contracts/collaboration-delta'

const base = { task_id: 'task', snapshot_id: 'base', repository_set_digest: 'set', repositories: [{ task_repository_id: 'r', branch_name: 'feature/test', base_commit_sha: 'abc', files: [{ path: 'file', sha256: 'old', content_sha256: 'old', size: 3, mode: '100644' }] }] }
describe('collaboration delta transport', () => {
  it('waits only for a busy snapshot read and stops on navigation or stale permits', async () => {
    vi.useFakeTimers()
    try {
      const conflict = (code: string) => ({ response: { status: 409, data: { detail: { code } } } })
      const read = vi.fn().mockRejectedValueOnce(conflict('TASK_BUSY')).mockResolvedValueOnce(base)
      const waiting = vi.fn()
      const done = readLatest(read, vi.fn(), waiting)
      await vi.runAllTimersAsync()
      expect(await done).toBe(base)
      expect(waiting).toHaveBeenCalledTimes(1)
      const reject = vi.fn().mockRejectedValue(conflict('STALE_STATE'))
      await expect(readLatest(reject, vi.fn(), waiting)).rejects.toBeDefined()
      expect(reject).toHaveBeenCalledTimes(1)
      const stop = vi.fn().mockImplementationOnce(() => {}).mockImplementation(() => { throw new Error('left') })
      read.mockRejectedValueOnce(conflict('TASK_BUSY'))
      const left = expect(readLatest(read, stop, waiting)).rejects.toThrow('left')
      await vi.runAllTimersAsync()
      await left
      expect(read).toHaveBeenCalledTimes(3)
    } finally { vi.useRealTimers() }
  })
  it('binds a moved delivery to the previous digest and never rebases input or a different branch', () => {
    const next = { ...base, repository_set_digest: 'new', snapshot_id: 'tip',
      repositories: [{ ...base.repositories[0], base_commit_sha: 'def' }] }
    expect(manifestDelta(base, next)).toBe(next)
    const wire = deliveryDelta(base, next)
    expect(wire.repositories[0].files).toEqual([])
    expect(expandManifest(base, wire)).toEqual(next)
    expect(() => expandManifest({ ...base, repository_set_digest: 'another' }, wire)).toThrow()
    next.repositories[0].branch_name = 'different'
    expect(deliveryDelta(base, next)).toBe(next)
  })
  it('a new target or preview reuses the prior baseline instead of transferring another full manifest', () => {
    const target = { ...base, snapshot_id: 'cloud', repositories: [{ ...base.repositories[0], files: [...base.repositories[0].files, { path: 'new', sha256: 'new', content_sha256: 'new', size: 3, mode: '100644' }] }] }
    const previous = { baseline: base, target: null, transport: { token: 'old-token' } }
    const wire = statusDelta(previous, { baseline: base, target, preview: target }, 'new-token', 'old-token')
    expect(wire.target.repositories[0].files.map((file: any) => file.path)).toEqual(['new'])
    expect(wire.preview.repositories[0].files.map((file: any) => file.path)).toEqual(['new'])
    const hydrated = expandStatus(previous, wire)
    expect(hydrated.target).toEqual(target)
    expect(hydrated.preview).toEqual(target)
    expect(() => expandStatus({ ...previous, transport: { token: 'lost' } }, wire)).toThrow('STATUS_BASE_MISMATCH')
  })
  it('sends one complete inventory in the first reply and expands every local view', () => {
    const local = { ...base, snapshot_id: 'local', repositories: [{ ...base.repositories[0], files: [...base.repositories[0].files, { path: 'extra', sha256: 'extra', content_sha256: 'extra', size: 5, mode: '100644' }] }] }
    const wire = statusDelta(undefined, { baseline: base, manifest: local, received: base }, 'first')
    expect(wire.baseline.repositories[0].files).toHaveLength(1)
    expect(wire.manifest.repositories[0].files.map((file: any) => file.path)).toEqual(['extra'])
    expect(wire.received.repositories[0].files).toEqual([])
    const hydrated = expandStatus(null, wire)
    expect(hydrated.baseline).toEqual(base)
    expect(hydrated.manifest).toEqual(local)
    expect(hydrated.received).toEqual(base)
  })
  it('rejects a wrong base, different branch and duplicate or ambiguous paths', () => {
    const wire = manifestDelta(base, base)
    expect(() => expandManifest({ ...base, snapshot_id: 'wrong' }, wire)).toThrow('DELTA_BASE_MISMATCH')
    expect(() => expandManifest(base, { ...wire, repositories: [{ ...wire.repositories[0], branch_name: 'other' }] })).toThrow('DELTA_REPOSITORY_MISMATCH')
    const duplicate = { ...wire, repositories: [{ ...wire.repositories[0], deleted: ['file', 'file'] }] }
    expect(() => expandManifest(base, duplicate)).toThrow('DELTA_PATH_MISMATCH')
    const removed = manifestDelta(base, { ...base, repositories: [{ ...base.repositories[0], files: [] }] })
    expect(expandManifest(base, removed).repositories[0].files).toEqual([])
  })
})
