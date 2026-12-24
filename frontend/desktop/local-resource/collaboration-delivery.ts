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

function verifyFiles(folder: string, tree: string, initial = false) {
  // The index populated by checkout + apply carries stat data. Keeping a private
  // copy lets us check the exact tree again without rehashing the full repo.
  const index = git(folder, 'rev-parse', '--path-format=absolute', '--git-path', 'index')
  const expected = index + '.delivery-' + tree
  if (initial) fs.copyFileSync(index, expected, fs.constants.COPYFILE_EXCL)
  const env = { GIT_INDEX_FILE: expected }
  if (!fs.existsSync(expected) || gitRaw(folder, ['write-tree'], env).toString().trim() !== tree ||
    gitRaw(folder, ['diff', '--name-only'], env).length ||
    gitRaw(folder, ['ls-files', '--others', '--exclude-standard'], env).length)
    fail('交付目录有本机改动，请核对后再提交 PR')
}

function assertBranch(cwd: string, url: string, branch: string, target: string) {
  const ref = 'refs/heads/' + branch
  git(cwd, 'check-ref-format', ref)
  if (git(cwd, 'ls-remote', '--refs', '--exit-code', '--', url, ref).split(/\s/)[0] !== target)
    fail('目标分支已更新，请等待重新核验')
  return ref
}

function verifyFolder(folder: string, branch: string, target: string, tree: string) {
  if (!fs.existsSync(folder) || git(folder, 'symbolic-ref', '--short', 'HEAD') !== branch ||
    git(folder, 'rev-parse', 'HEAD') !== target || git(folder, 'diff', '--cached', '--name-only'))
    fail('交付分支、暂存区或目录已改变')
  verifyFiles(folder, tree)
}

function proof(grant: Grant) {
  return hash(JSON.stringify(grant.projections))
}

/** A new base gets a separate linked branch. The active IDE index, untracked
 * files, existing commits and earlier review directories are never reset. */
export function prepareDeliveries(binding: SyncBinding, manifest: SyncManifest, grant: Grant, scan: () => SyncManifest) {
  authorizeDelivery(binding, manifest, grant, 'stage')
  // Capture expensive repository inventories before the short write grant is requested.
  const local = scan()
  const prepared: NonNullable<SyncBinding['deliveries']> = {}
  for (const [id, target, tree, encoded] of grant.projections) {
    const repo = binding.repositories.find(r => r.task_repository_id === id)
    if (!repo || !objectId.test(target) || !objectId.test(tree)) throw new Error('交付仓库或版本已改变')
    const cwd = repo.local_worktree_path
    const onBase = target === repo.base_commit_sha && git(cwd, 'rev-parse', 'HEAD') === target
    const url = repo.configured_git_url || repo.repo_url
    if (!encoded || !url || fs.realpathSync(git(cwd, 'rev-parse', '--path-format=absolute', '--git-common-dir')) !== repo.common_git_dir)
      fail('本机仓库与交付版本不匹配')
    const ref = assertBranch(cwd, url, repo.branch_name, target)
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
    const previous = binding.stagedDelivery?.entries[id] ?? binding.deliveries?.[id]
    if (previous?.path === folder && previous.tree === tree && previous.target === target) {
      verifyFolder(folder, branch, target, tree)
      prepared[id] = { ...previous, snapshot: manifest.snapshot_id }
      continue
    }
    if (fs.existsSync(folder)) fail('交付目录已有内容，请保留本机改动并核对分支')
    git(cwd, '-c', 'core.hooksPath=' + os.devNull, 'worktree', 'add', '-b', branch, folder, target)
    // --index rejects any concurrent edit. Keep the resulting PR diff unstaged.
    gitRaw(folder, ['apply', '--index', '--whitespace=nowarn', '-'], {}, true, patch)
    if (git(folder, 'write-tree') !== tree || git(folder, 'rev-parse', 'HEAD') !== target) fail('交付内容发生变化')
    verifyFiles(folder, tree, true)
    git(folder, 'read-tree', target)
    prepared[id] = { target, tree, path: folder, branch, snapshot: manifest.snapshot_id }
  }
  binding.stagedDelivery = { local, version: grant.version, snapshot: manifest.snapshot_id, binding: grant.binding_id, proof: proof(grant), entries: prepared }
}

export function verifyDelivery(binding: SyncBinding, target: SyncManifest, grant: Grant) {
  authorizeDelivery(binding, target, grant)
  const staged = binding.stagedDelivery
  if (!staged || staged.snapshot !== target.snapshot_id || staged.binding !== grant.binding_id ||
    staged.version !== grant.version || staged.proof !== proof(grant)) return fail('交付版本已变化，请重新核验')
  for (const [id, tip, tree] of grant.projections) {
    const repo = binding.repositories.find(item => item.task_repository_id === id)!
    const cwd = repo.local_worktree_path
    const entry = staged.entries[id]
    if (entry) verifyFolder(entry.path, entry.branch, tip, tree)
    else if (git(cwd, 'rev-parse', 'HEAD') !== tip || git(cwd, 'status', '--porcelain=v1', '--untracked-files=normal'))
      fail('准备交付后本机代码发生变化')
    assertBranch(cwd, repo.configured_git_url || repo.repo_url, repo.branch_name, tip)
  }
  authorizeDelivery(binding, target, grant)
  return staged
}
