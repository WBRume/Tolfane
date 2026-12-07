import * as fs from 'node:fs'
import * as path from 'node:path'
import { randomUUID } from 'node:crypto'
import { fail, inside, type Receipt } from './filesystem'
import { captureProvider, cleanupSession, forkSession, restoreProvider } from './provider'
import { captureGitSnapshot, collectGitSnapshots, readGitSnapshot, restoreGitSnapshot, withSnapshotLock } from './git-snapshots'

function snapshotUnlocked(state: string, resourceId: string, receipt: Receipt, payload: any, dshRoot: string): any {
  const owner = path.join(state, 'snapshots', resourceId + '_resource', receipt.task_id + '_task')
  if (!['opencode', 'dsh'].includes(payload.provider || 'opencode')) fail('UNSUPPORTED_LOCAL_PROVIDER')
  if (payload.action === 'create') {
    if (payload.initial_checkpoint) {
      const initialPath = inside(payload.initial_checkpoint, [owner])
      const initial = readGitSnapshot(initialPath)
      if (initial.task_root !== path.resolve(receipt.task_root) || initial.object_store !== owner) fail('SNAPSHOT_IDENTITY_CHANGED')
      for (const part of initial.partitions) if (!fs.existsSync(path.join(inside(part.git_dir, [owner]), 'index'))) fail('SNAPSHOT_INDEX_MISSING')
    }
    const root = path.join(owner, 'turn-' + randomUUID())
    const worktree = captureGitSnapshot(receipt, root, owner)
    const provider = captureProvider(dshRoot, root, payload.provider || 'opencode', payload.session_id || null)
    return { root, worktree, provider }
  }
  const checkpoint = inside(payload.checkpoint_root, [owner])
  const isTurnPath = (value: string) => path.relative(owner, value).split(path.sep)[0].startsWith('turn-')
  if (!isTurnPath(checkpoint)) fail('INVALID_CHECKPOINT_PATH')
  switch (payload.action) {
    case 'exists': return { exists: fs.existsSync(path.join(checkpoint, 'worktree.json')) }
    case 'restore_worktree': {
      const backup = inside(payload.backup_path, [owner])
      if (backup === checkpoint || !isTurnPath(backup)) fail('INVALID_BACKUP_PATH')
      restoreGitSnapshot(receipt, checkpoint, backup, owner)
      break
    }
    case 'backup_provider': return captureProvider(dshRoot, checkpoint, payload.provider, payload.session_id, true)
    case 'restore_provider': restoreProvider(dshRoot, checkpoint); break
    case 'restore_provider_backup': restoreProvider(dshRoot, checkpoint, true); break
    case 'fork_dsh': return { session_id: forkSession(dshRoot, payload.session_id, receipt.task_root) }
    case 'cleanup_dsh': cleanupSession(dshRoot, payload.session_id); break
    case 'cleanup': fs.rmSync(checkpoint, { recursive: true, force: true }); collectGitSnapshots(owner); break
    default: fail('Unsupported snapshot action')
  }
  return { ok: true }
}

export function snapshot(state: string, resourceId: string, receipt: Receipt, payload: any, dshRoot: string): any {
  const owner = path.join(state, 'snapshots', resourceId + '_resource', receipt.task_id + '_task')
  return withSnapshotLock(owner, () => snapshotUnlocked(state, resourceId, receipt, payload, dshRoot))
}
