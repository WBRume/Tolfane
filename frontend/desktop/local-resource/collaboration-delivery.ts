import * as fs from 'node:fs'
import * as path from 'node:path'
import * as os from 'node:os'
import { fail, git, gitRaw, hash } from './filesystem'
import { authorizeDelivery, type Grant } from './collaboration-permit'
import type { SyncBinding, SyncManifest } from './collaboration-store'

const objectId = /^(?:[a-f0-9]{40}|[a-f0-9]{64})$/

function proveTree(cwd: string, target: string, tree: string, patch: Buffer) {
  const scratch = fs.mkdtempSync(path.join(os.tmpdir(), 'pr-index-'))
  try {
    const env = { GIT_INDEX_FILE: path.join(scratch, 'index') }
    gitRaw(cwd, ['read-tree', target], env)
    gitRaw(cwd, ['apply', '--cached', '--whitespace=nowarn', '-'], env, true, patch)
    if (gitRaw(cwd, ['write-tree'], env).toString().trim() !== tree) fail('独立补丁与验收版本不一致')
    const modes = gitRaw(cwd, ['diff', '--cached', '--raw', '--no-renames', target], env).toString()
    if (/^:\d+ (120000|160000) /m.test(modes)) fail('交付包含链接或子模块，请人工核查')
  } finally {
    fs.rmSync(scratch, { recursive: true, force: true })
  }
}

function checkDeliveryFiles(folder: string, tree: string) {
  const scratch = fs.mkdtempSync(path.join(os.tmpdir(), 'pr-check-'))
  try {
    const env = { GIT_INDEX_FILE: path.join(scratch, 'index') }
    gitRaw(folder, ['read-tree', tree], env)
    if (gitRaw(folder, ['diff', '--name-only'], env).length || gitRaw(folder, ['ls-files', '--others', '--exclude-standard'], env).length)
      fail('交付目录有本机改动，请核对后再提交 PR')
  } finally {
    fs.rmSync(scratch, { recursive: true, force: true })
  }
}

/** A new base gets a separate linked branch. The active IDE index, untracked
 * files, existing commits and earlier review directories are never reset. */
export function prepareDeliveries(binding: SyncBinding, manifest: SyncManifest, grant: Grant) {
  authorizeDelivery(binding, manifest, grant)
  const prepared: NonNullable<SyncBinding['deliveries']> = {}
  for (const [id, target, tree, encoded] of grant.projections) {
    const repo = binding.repositories.find(r => r.task_repository_id === id)
    if (!repo || !objectId.test(target) || !objectId.test(tree)) throw new Error('交付仓库或版本已改变')
    const cwd = repo.local_worktree_path
    const onBase = target === repo.base_commit_sha && git(cwd, 'rev-parse', 'HEAD') === target
    const url = repo.configured_git_url || repo.repo_url
    if (!encoded || !url || fs.realpathSync(git(cwd, 'rev-parse', '--path-format=absolute', '--git-common-dir')) !== repo.common_git_dir)
      fail('本机仓库与交付版本不匹配')
    const ref = 'refs/heads/' + repo.branch_name
    git(cwd, 'check-ref-format', ref)
    if (onBase && !git(cwd, 'status', '--porcelain=v1', '--untracked-files=normal')) {
      proveTree(cwd, target, tree, Buffer.from(encoded, 'base64'))
      continue
    }
    git(cwd, 'fetch', '--no-tags', '--no-write-fetch-head', '--', url, ref)
    git(cwd, 'merge-base', '--is-ancestor', repo.base_commit_sha, target)
    const patch = Buffer.from(encoded, 'base64')
    proveTree(cwd, target, tree, patch)
    const key = hash(JSON.stringify([binding.task_id, id, target, tree])).slice(0, 16)
    const branch = 'pr/' + key
    const folder = path.join(path.dirname(cwd), path.basename(cwd) + '-pr-' + key)
    const previous = binding.deliveries?.[id]
    if (previous?.path === folder && previous.tree === tree && previous.target === target) {
      if (!fs.existsSync(folder) || git(folder, 'symbolic-ref', '--short', 'HEAD') !== branch) fail('交付分支或目录已改变')
      checkDeliveryFiles(folder, tree)
      prepared[id] = { ...previous, snapshot: manifest.snapshot_id }
      continue
    }
    if (fs.existsSync(folder)) fail('交付目录已有内容，请保留本机改动并核对分支')
    if (git(cwd, 'ls-remote', '--refs', '--exit-code', '--', url, ref).split(/\s/)[0] !== target)
      fail('目标分支已更新，请等待重新核验')
    authorizeDelivery(binding, manifest, grant)
    git(cwd, '-c', 'core.hooksPath=' + os.devNull, 'worktree', 'add', '-b', branch, folder, target)
    // --index rejects any concurrent edit. Keep the resulting PR diff unstaged.
    gitRaw(folder, ['apply', '--index', '--whitespace=nowarn', '-'], {}, true, patch)
    if (git(folder, 'write-tree') !== tree || git(folder, 'rev-parse', 'HEAD') !== target) fail('交付内容发生变化')
    checkDeliveryFiles(folder, tree)
    git(folder, 'read-tree', target)
    prepared[id] = { target, tree, path: folder, branch, snapshot: manifest.snapshot_id }
  }
  binding.deliveries = prepared
}
