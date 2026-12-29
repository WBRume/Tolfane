import { webcrypto } from 'node:crypto'
import { expect, it, vi } from 'vitest'
import type { CollaborationManifest } from '@/types/collaboration'
import { checkoutBase } from '../checkoutAnchor'

it('binds the checkout to the same byte hashes and Unicode order as the execution node', async () => {
  vi.stubGlobal('crypto', webcrypto)
  try {
    const base = {
      snapshot_id: '', task_id: 'task', repository_set_digest: 'set',
      repositories: [
        { task_repository_id: 'b', base_commit_sha: 'head', files: [] },
        { task_repository_id: 'a', base_commit_sha: 'base', files: [
          { path: '\u{10000}', sha256: '3', content_sha256: '4', size: 6, mode: '100755' },
          { path: '\ue000', sha256: '1', content_sha256: '2', size: 5, mode: '100644' },
        ] },
      ],
    } as CollaborationManifest
    const key = (await checkoutBase(base)).snapshot_id
    expect(key).toBe('checkout:14c2ed949907fe3bc8362051355d65281fd3313037ac09c1b91129692904e43b')
    expect(base.snapshot_id).toBe('')
    base.repositories[1].files[0].sha256 = 'other'
    expect((await checkoutBase(base)).snapshot_id).not.toBe(key)
  } finally { vi.unstubAllGlobals() }
})
