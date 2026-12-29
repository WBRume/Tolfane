import type { CollaborationManifest } from '@/types/collaboration'

async function sha256(value: unknown): Promise<string> {
  const bytes = new TextEncoder().encode(JSON.stringify(value))
  const hash = new Uint8Array(await crypto.subtle.digest('SHA-256', bytes))
  return Array.from(hash, byte => byte.toString(16).padStart(2, '0')).join('')
}

// Match Rust UTF-8 and Python scalar order even for supplementary characters.
function compare(a: string, b: string) {
  for (let i = 0; i < Math.min(a.length, b.length); i++) {
    const x = a.codePointAt(i)!, y = b.codePointAt(i)!
    if (x !== y) return x - y
    if (x > 0xffff) i++
  }
  return a.length - b.length
}

/** A read-only delta reference. Never mark a local checkout as received. */
export async function checkoutBase(base: CollaborationManifest) {
  const rows = await Promise.all(base.repositories.map(async repo => {
    const files = [...repo.files].sort((a, b) => compare(a.path, b.path))
    const digest = await sha256(files.map(f => [f.path, f.sha256, f.content_sha256, f.size, f.mode]))
    return [repo.task_repository_id, repo.base_commit_sha, digest]
  }))
  rows.sort((a, b) => compare(a[0], b[0]))
  const digest = await sha256([base.task_id, base.repository_set_digest, rows])
  return { ...base, snapshot_id: 'checkout:' + digest }
}
