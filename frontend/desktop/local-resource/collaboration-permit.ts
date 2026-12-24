import { createPublicKey, verify } from 'node:crypto'
import { checkoutFilesDigest } from './collaboration-clean'
import type { SyncManifest, SyncBinding } from './collaboration-store'

export type Projection = [repository: string, target: string, tree: string, patch: string]
export type Grant = { purpose: 'stage' | 'apply'; projections: Projection[]; binding_id: string; expires: number; version: string; signature: string }

export function deliveryMessage(target: SyncManifest, grant: Omit<Grant, 'signature'>) {
  const repositories = [...target.repositories]
    .sort((a, b) => Buffer.compare(Buffer.from(a.task_repository_id), Buffer.from(b.task_repository_id)))
    .map(repo => [repo.task_repository_id, repo.repository_id, repo.branch_name, repo.rel_path,
      repo.base_commit_sha, checkoutFilesDigest(repo.files)])
  return Buffer.from(JSON.stringify(['delivery', grant.purpose, grant.binding_id, grant.expires, grant.version,
    target.task_id, target.snapshot_id, target.source, target.session_generation,
    target.session_revision, target.workspace_revision, target.repository_set_digest, repositories, grant.projections]))
}

export function authorizeDelivery(binding: SyncBinding, target: SyncManifest, grant: Grant, purpose: Grant['purpose'] = 'apply') {
  const now = Date.now()
  if (!binding.delivery_key || !grant || grant.purpose !== purpose || grant.binding_id !== binding.binding_id
    || !Number.isSafeInteger(grant.expires) || grant.expires <= now || grant.expires > now + 60000)
    throw new Error('COLLABORATION_PERMIT_REQUIRED')
  const key = createPublicKey({ key: Buffer.from(binding.delivery_key, 'base64'), type: 'spki', format: 'der' })
  if (key.asymmetricKeyType !== 'ed25519' || !verify(null, deliveryMessage(target, grant), key, Buffer.from(grant.signature, 'base64')))
    throw new Error('COLLABORATION_INVALID_PERMIT')
}
