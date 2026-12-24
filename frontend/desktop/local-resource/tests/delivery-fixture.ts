import { generateKeyPairSync, sign } from 'node:crypto'
import { deliveryMessage } from '../collaboration-permit'
import type { SyncManifest } from '../collaboration-store'

const keys = generateKeyPairSync('ed25519')
export const delivery_key = keys.publicKey.export({ type: 'spki', format: 'der' }).toString('base64')
export function permit(target: SyncManifest, binding_id = 'binding1', expires = Date.now() + 30000) {
  const grant = { purpose: 'apply' as const, binding_id, expires, version: 'test', projections: [] }
  return { ...grant, signature: sign(null, deliveryMessage(target, grant), keys.privateKey).toString('base64') }
}
