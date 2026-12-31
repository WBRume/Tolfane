/// <reference types="node" />
import { createHash } from 'node:crypto'
import { existsSync, readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { describe, expect, it, vi } from 'vitest'
import {
  MAX_LEAF_SIZE_BYTES,
  MAX_PAGE_BYTES,
  MAX_PAGE_ENTRIES,
  MIN_PAGE_ENTRIES,
  PATH_ANCHOR_MASK,
  PageStreamAssembler,
  buildVersionTree,
  computePageHash,
  computeTreeRoot,
  diffTrees,
  isPathAnchor,
  leafHash,
  signCursor,
  validateCanonicalPath,
  validateFileLeaf,
  verifyCursor,
  type ChangeSet,
  type FileLeaf,
  type PageCursor,
  type PageSummary,
  type TreePage,
  type VersionTree,
} from '@contracts/version-tree'
import { affectedTreeRanges, expandManifest, manifestDelta, samePageSummaries, sameVersionTree } from '@contracts/collaboration-delta'
import api from '@/utils/api'
import { collaborationApi } from '@/services/collaborationApi'

vi.mock('@/utils/api', () => ({ default: { get: vi.fn(), post: vi.fn(), put: vi.fn() } }))

type GoldenTreeRecord = {
  tree_root: string
  total_entries: number
  total_bytes: number
  page_summaries: PageSummary[]
}

type GoldenInvalidCase = {
  name: string
  kind: 'path' | 'build' | 'leaf'
  path?: string
  leaves?: FileLeaf[]
  leaf?: FileLeaf
  expected_error: string
}

type Golden = {
  constants: {
    min_page_entries: number
    max_page_entries: number
    max_page_bytes: number
    max_leaf_size_bytes: number
    path_anchor_mask: number
  }
  hash_domains: Record<string, string>
  notes: string[]
  cases: {
    empty_tree: { leaves: FileLeaf[]; tree: GoldenTreeRecord }
    basic_and_crlf: { leaves: FileLeaf[]; tree: GoldenTreeRecord }
    delete_and_recreate: { before: { leaves: FileLeaf[]; tree: GoldenTreeRecord }; after: { leaves: FileLeaf[]; tree: GoldenTreeRecord }; diff: ChangeSet }
    large_sharded_dir: {
      before: { leaves: FileLeaf[]; tree: GoldenTreeRecord }
      modifications: FileLeaf[]
      after: { tree: GoldenTreeRecord }
      diff: ChangeSet
    }
    invalid_cases: GoldenInvalidCase[]
  }
  cursor_vectors: Array<{ key_utf8: string; cursor: PageCursor; now_ms_valid: number; now_ms_expired: number }>
}

function goldenFile(): string {
  const candidates = [
    resolve(process.cwd(), 'contracts/golden/version-tree.json'),
    resolve(process.cwd(), '../../contracts/golden/version-tree.json'),
  ]
  const found = candidates.find(candidate => existsSync(candidate))
  if (!found) throw new Error('contracts/golden/version-tree.json is missing')
  return found
}

const golden = JSON.parse(readFileSync(goldenFile(), 'utf8')) as Golden

const textEncoder = new TextEncoder()
const keyBytes = (value: string) => textEncoder.encode(value)
const clone = <T>(value: T): T => JSON.parse(JSON.stringify(value)) as T
const h64 = (seed: string) => createHash('sha256').update(seed).digest('hex')

function treeRecord(tree: VersionTree): GoldenTreeRecord {
  return {
    tree_root: tree.tree_root,
    total_entries: tree.total_entries,
    total_bytes: tree.total_bytes,
    page_summaries: tree.pages.map(page => page.summary),
  }
}

function errorFrom(run: () => unknown): string {
  let caught: unknown
  try {
    run()
  } catch (error) {
    caught = error
  }
  expect(caught, 'expected operation to throw').toBeInstanceOf(Error)
  return (caught as Error).message
}

function expectCode(run: () => unknown, code: string) {
  const message = errorFrom(run)
  expect(message.startsWith(code), `expected ${code}, got ${message}`).toBe(true)
}

function expectPushError(assembler: PageStreamAssembler, pageIndex: number, page: TreePage, isLast: boolean, code: string) {
  expectCode(() => assembler.pushPage(pageIndex, page, isLast), code)
}

function pageFromEntries(entries: FileLeaf[]): TreePage {
  const pageHash = computePageHash(entries)
  const totalBytes = entries.reduce((total, leaf) => total + leaf.size, 0)
  return {
    summary: {
      first_path: entries[0].path,
      last_path: entries[entries.length - 1].path,
      count: entries.length,
      total_bytes: totalBytes,
      page_hash: pageHash,
    },
    entries,
  }
}

function applyModifications(leaves: FileLeaf[], modifications: FileLeaf[]): FileLeaf[] {
  const next = leaves.map(leaf => ({ ...leaf }))
  for (const modified of modifications) {
    const index = next.findIndex(leaf => leaf.path === modified.path)
    if (index < 0) throw new Error(`missing modified path ${modified.path}`)
    next[index] = { ...modified }
  }
  return next
}

let cachedLargeTree: VersionTree | undefined
function largeTree(): VersionTree {
  if (!cachedLargeTree) cachedLargeTree = buildVersionTree(golden.cases.large_sharded_dir.before.leaves)
  return cachedLargeTree
}

describe('version tree golden vectors', () => {
  it('exposes the frozen constants and hash metadata', () => {
    expect({
      min_page_entries: MIN_PAGE_ENTRIES,
      max_page_entries: MAX_PAGE_ENTRIES,
      max_page_bytes: MAX_PAGE_BYTES,
      max_leaf_size_bytes: MAX_LEAF_SIZE_BYTES,
      path_anchor_mask: PATH_ANCHOR_MASK,
    }).toEqual(golden.constants)
    expect(golden.hash_domains).toEqual({
      leaf: 'tolfane:leaf\0',
      page: 'tolfane:page\0',
      tree: 'tolfane:tree\0',
      cursor_hmac: 'tolfane:cursor\0',
    })
    expect(golden.notes).toHaveLength(8)
  })

  it('matches empty_tree and basic_and_crlf byte for byte', () => {
    const empty = buildVersionTree(golden.cases.empty_tree.leaves)
    expect(empty.pages).toEqual([])
    expect(treeRecord(empty)).toEqual(golden.cases.empty_tree.tree)
    expect(empty.tree_root).toBe(computeTreeRoot([]))

    const basicLeaves = golden.cases.basic_and_crlf.leaves
    const basic = buildVersionTree(basicLeaves)
    expect(treeRecord(basic)).toEqual(golden.cases.basic_and_crlf.tree)
    expect(basic.pages).toHaveLength(1)
    const page = basic.pages[0]
    expect(page.summary.page_hash).toBe(computePageHash(page.entries))
    expect(page.summary.count).toBe(6)
    expect(page.entries.map(leaf => leaf.path)).toEqual([
      'README.md',
      'docs/latest',
      'docs/with space.txt',
      'docs/文档 说明.md',
      'private/secret.key',
      'src/lib.rs',
    ])
    expect(page.entries.some(leaf => leaf.raw_sha256 !== leaf.content_sha256)).toBe(true)
    expect(page.entries.some(leaf => leaf.mode === '120000')).toBe(true)
    expect(page.entries.some(leaf => leaf.oid_alg === 'sha1')).toBe(true)
    expect(page.entries.some(leaf => leaf.oid_alg === 'sha256')).toBe(true)
    const reversed = buildVersionTree([...basicLeaves].reverse())
    expect(treeRecord(reversed)).toEqual(treeRecord(basic))
  })

  it('matches delete_and_recreate tree roots and diff', () => {
    const testCase = golden.cases.delete_and_recreate
    const before = buildVersionTree(testCase.before.leaves)
    const after = buildVersionTree(testCase.after.leaves)
    expect(treeRecord(before)).toEqual(testCase.before.tree)
    expect(treeRecord(after)).toEqual(testCase.after.tree)
    expect(before.tree_root).not.toBe(after.tree_root)
    const diff = diffTrees(before, after)
    expect(diff).toEqual(testCase.diff)
    expect([diff.additions.length, diff.replacements.length, diff.tombstones.length]).toEqual([1, 1, 1])
    expect(diff.replacements[0].path).toBe('src/rebuild.rs')
    expect(diff.tombstones[0].path).toBe('src/gone.rs')
    expect(diff.tombstones[0].leaf_hash).toBe(leafHash(diff.tombstones[0].old))
  })

  it('matches large_sharded_dir (2,600 entries) with skipped_pages 5 and affected_pages 1', () => {
    const testCase = golden.cases.large_sharded_dir
    expect(testCase.before.leaves).toHaveLength(2600)
    const before = buildVersionTree(testCase.before.leaves)
    expect(treeRecord(before)).toEqual(testCase.before.tree)
    expect(before.pages.map(page => page.summary.count)).toEqual([386, 493, 328, 621, 317, 455])
    const afterLeaves = applyModifications(testCase.before.leaves, testCase.modifications)
    const after = buildVersionTree(afterLeaves)
    expect(treeRecord(after)).toEqual(testCase.after.tree)
    const diff = diffTrees(before, after)
    expect(diff).toEqual(testCase.diff)
    expect(diff.skipped_pages).toBe(5)
    expect(diff.affected_pages).toBe(1)
    expect(diff.replacements).toHaveLength(3)
    expect(diff.additions).toEqual([])
    expect(diff.tombstones).toEqual([])
    const unchanged = before.pages.filter((page, index) => page.summary.page_hash === after.pages[index]?.summary.page_hash).length
    expect(unchanged).toBe(5)
    for (let index = 0; index < before.pages.length - 1; index += 1) {
      const current = before.pages[index]
      const next = before.pages[index + 1]
      expect(current.entries.length >= MIN_PAGE_ENTRIES).toBe(true)
      expect(current.entries.length === MAX_PAGE_ENTRIES || isPathAnchor(next.entries[0].path)).toBe(true)
    }
  })

  it('differs identical trees and empty-tree edges without allocating changes', () => {
    const before = largeTree()
    const same = diffTrees(before, before)
    expect([same.skipped_pages, same.affected_pages]).toEqual([6, 0])
    expect(same.additions).toEqual([])
    expect(same.replacements).toEqual([])
    expect(same.tombstones).toEqual([])
    expect(same.from_root).toBe(before.tree_root)
    expect(same.to_root).toBe(before.tree_root)

    const empty = buildVersionTree([])
    const basic = buildVersionTree(golden.cases.basic_and_crlf.leaves)
    const added = diffTrees(empty, basic)
    expect([added.skipped_pages, added.affected_pages, added.additions.length]).toEqual([0, 1, 6])
    expect(added.replacements).toEqual([])
    expect(added.tombstones).toEqual([])
    const removed = diffTrees(basic, empty)
    expect([removed.skipped_pages, removed.affected_pages, removed.tombstones.length]).toEqual([0, 1, 6])
    expect(removed.additions).toEqual([])
    expect(removed.replacements).toEqual([])
    expect(removed.tombstones.every(tombstone => tombstone.path === tombstone.old.path && tombstone.leaf_hash === leafHash(tombstone.old))).toBe(true)
  })

  it('rejects every golden invalid case with the exact error prefix', () => {
    const cases = golden.cases.invalid_cases
    expect(cases.map(item => item.name)).toEqual([
      'windows_reserved_device_name',
      'case_fold_collision',
      'parent_escape',
      'git_control_path',
      'leaf_over_64_mib',
    ])
    for (const item of cases) {
      expectCode(() => {
        if (item.kind === 'path') validateCanonicalPath(item.path ?? '')
        else if (item.kind === 'build') buildVersionTree(item.leaves ?? [])
        else validateFileLeaf(item.leaf ?? ({} as FileLeaf))
      }, item.expected_error)
    }
  })

  it('validates canonical paths and Windows reserved/short names', () => {
    for (const valid of [
      'README.md', 'docs/with space.txt', 'dir/文档 说明.md', '.gitignore', '.github/workflows/ci.yml',
      'a/b/c/d', 'COM0', 'LPT10.txt', 'foo~bar.txt', 'longprefix~1.txt', 'notes~final.txt', 'a~1~2.txt',
    ]) validateCanonicalPath(valid)
    const tooLongSegment = `dir/${'a'.repeat(256)}`
    expectCode(() => validateCanonicalPath(tooLongSegment), 'PATH_SEGMENT_TOO_LONG')
    const total1024 = `${'a'.repeat(255)}/${'b'.repeat(255)}/${'c'.repeat(255)}/${'d'.repeat(253)}/ee`
    const total1025 = `${'a'.repeat(255)}/${'b'.repeat(255)}/${'c'.repeat(255)}/${'d'.repeat(254)}/ee`
    expect([total1024.length, total1025.length]).toEqual([1024, 1025])
    validateCanonicalPath(total1024)
    expectCode(() => validateCanonicalPath(total1025), 'PATH_TOO_LONG')
    const groups: Array<[string[], string]> = [
      [[''], 'PATH_EMPTY'],
      [['a\0b', 'a\\b', 'C:file', 'a/\x01b', 'a/\x7fb'], 'PATH_INVALID_CHARACTER'],
      [['/leading', 'trailing/', 'a//b'], 'PATH_NOT_CANONICAL'],
      [['.', '..', '../escape', 'a/../b'], 'PATH_DOT_SEGMENT'],
      [['trailing-space ', 'dir/name.'], 'PATH_SEGMENT_SUFFIX'],
      [['.git/config', 'dir/.GIT', 'git~1/file', 'GIT~1'], 'PATH_GIT_CONTROL'],
      [['PROGRA~1', 'dir/abc~1.txt'], 'PATH_SHORT_NAME'],
      [['dir/COM1', 'dir/con.txt', 'dir/CON.txt', 'dir/NUL.tar.gz', 'dir/LPT9.log'], 'PATH_RESERVED_NAME'],
    ]
    for (const [paths, code] of groups) {
      for (const path of paths) expectCode(() => validateCanonicalPath(path), code)
    }
  })

  it('validates leaf fields and keeps leaf hashes stable', () => {
    const base = golden.cases.basic_and_crlf.leaves.find(leaf => leaf.path === 'docs/文档 说明.md')!
    expect(leafHash(base)).toBe(leafHash({ ...base }))
    expect(leafHash(base)).toMatch(/^[0-9a-f]{64}$/)
    expect(() => leafHash({ ...base, size: MAX_LEAF_SIZE_BYTES })).not.toThrow()
    const rejects: Array<[Record<string, unknown>, string]> = [
      [{ mode: '100664' }, 'INVALID_FILE_MODE'],
      [{ oid_alg: 'sha512' }, 'INVALID_OID_ALG'],
      [{ blob_oid: 'A'.repeat(64) }, 'INVALID_BLOB_OID'],
      [{ oid_alg: 'sha1' }, 'INVALID_BLOB_OID'],
      [{ raw_sha256: '0'.repeat(63) }, 'INVALID_RAW_SHA256'],
      [{ content_sha256: 'G'.repeat(64) }, 'INVALID_CONTENT_SHA256'],
      [{ size: MAX_LEAF_SIZE_BYTES + 1 }, 'LEAF_TOO_LARGE'],
      [{ visibility: 'internal' }, 'INVALID_VISIBILITY'],
    ]
    for (const [patch, code] of rejects) {
      const invalid = { ...base, ...patch } as unknown as FileLeaf
      expectCode(() => leafHash(invalid), code)
    }
    expectCode(() => computePageHash([]), 'PAGE_EMPTY')
    expectCode(() => buildVersionTree([base, { ...base }]), 'DUPLICATE_PATH')
    expectCode(() => buildVersionTree([
      { ...base, path: 'Src/A.rs' },
      { ...base, path: 'src/a.rs' },
    ]), 'PATH_CASE_COLLISION')
  })

  it('matches cursor vectors including a key longer than the 64-byte block and rejects binding failures', () => {
    expect(golden.cursor_vectors).toHaveLength(2)
    expect(keyBytes(golden.cursor_vectors[1].key_utf8).length).toBeGreaterThan(64)
    for (const vector of golden.cursor_vectors) {
      const key = keyBytes(vector.key_utf8)
      const signed = signCursor(vector.cursor, key)
      expect(signed).toEqual(vector.cursor)
      verifyCursor(signed, key, signed.scope_digest, signed.repo_id, signed.tree_root, vector.now_ms_valid)
      expect(() => verifyCursor(signed, key, signed.scope_digest, signed.repo_id, signed.tree_root, vector.now_ms_expired)).toThrow(/^CURSOR_EXPIRED/)
      expect(() => verifyCursor(signed, key, 'other-scope', signed.repo_id, signed.tree_root, vector.now_ms_valid)).toThrow(/^CURSOR_SCOPE_MISMATCH/)
      expect(() => verifyCursor(signed, key, signed.scope_digest, 'other-repo', signed.tree_root, vector.now_ms_valid)).toThrow(/^CURSOR_REPO_MISMATCH/)
      expect(() => verifyCursor(signed, key, signed.scope_digest, signed.repo_id, h64('other-root'), vector.now_ms_valid)).toThrow(/^CURSOR_ROOT_MISMATCH/)
      expect(() => verifyCursor(signed, keyBytes('wrong-key'), signed.scope_digest, signed.repo_id, signed.tree_root, vector.now_ms_valid)).toThrow(/^CURSOR_MAC_INVALID/)
      const verify = (candidate: PageCursor) => verifyCursor(candidate, key, signed.scope_digest, signed.repo_id, signed.tree_root, vector.now_ms_valid)
      expect(() => verify({ ...signed, range_start: `${signed.range_start}x` })).toThrow(/^CURSOR_MAC_INVALID/)
      expect(() => verify({ ...signed, page_index: signed.page_index + 1 })).toThrow(/^CURSOR_MAC_INVALID/)
      expect(() => verify({ ...signed, expires_at_ms: signed.expires_at_ms + 1 })).toThrow(/^CURSOR_MAC_INVALID/)
      expect(() => verify({ ...signed, scope_digest: 'tampered-scope' })).toThrow(/^CURSOR_MAC_INVALID/)
      expect(() => verify({ ...signed, mac: signed.mac.toUpperCase() })).toThrow(/^CURSOR_MAC_INVALID/)
      expect(() => verify({ ...signed, mac: `${signed.mac.slice(1)}${signed.mac.startsWith('0') ? '1' : '0'}` })).toThrow(/^CURSOR_MAC_INVALID/)
      const rotatedKey = keyBytes('rotated-key')
      const rotated = signCursor(vector.cursor, rotatedKey)
      expect(rotated.mac).not.toBe(signed.mac)
      verifyCursor(rotated, rotatedKey, rotated.scope_digest, rotated.repo_id, rotated.tree_root, vector.now_ms_valid)
    }
  })
})

describe('PageStreamAssembler', () => {
  it('accepts an ordered multi-page stream and ignores duplicate retransmissions', () => {
    const tree = largeTree()
    const last = tree.pages.length - 1
    const assembler = new PageStreamAssembler(tree.tree_root)
    for (let index = 0; index < tree.pages.length; index += 1) {
      const page = tree.pages[index]
      expect(assembler.pushPage(index, page, index === last)).toBe(true)
      expect(assembler.pushPage(index, page, index === last)).toBe(false)
      if (index > 0) expect(assembler.pushPage(index - 1, tree.pages[index - 1], false)).toBe(false)
    }
    expect(assembler.pushPage(0, tree.pages[0], true)).toBe(false)
    expect(assembler.finalize()).toEqual(tree)
  })

  it('accepts single-page and empty streams only with the matching root', () => {
    const emptyRoot = computeTreeRoot([])
    expect(new PageStreamAssembler(emptyRoot).finalize()).toEqual({
      tree_root: emptyRoot,
      total_entries: 0,
      total_bytes: 0,
      pages: [],
    })
    expectCode(() => new PageStreamAssembler(h64('wrong-root')).finalize(), 'TREE_ROOT_MISMATCH')

    const basic = buildVersionTree(golden.cases.basic_and_crlf.leaves)
    const assembler = new PageStreamAssembler(basic.tree_root)
    expect(assembler.pushPage(0, basic.pages[0], true)).toBe(true)
    expect(assembler.finalize()).toEqual(basic)
  })

  it('rejects tampered pages, conflicts, empty/unsorted/oversized pages and summary mismatches', () => {
    const tree = largeTree()
    const page0 = tree.pages[0]
    const page1 = tree.pages[1]
    let assembler = new PageStreamAssembler(tree.tree_root)
    expect(assembler.pushPage(0, page0, false)).toBe(true)
    const conflict = clone(page1)
    conflict.summary.page_hash = h64('conflict')
    expectPushError(assembler, 0, conflict, false, 'PAGE_INDEX_CONFLICT')

    const tamperedSummary = clone(page1)
    tamperedSummary.summary.page_hash = h64('tampered')
    assembler = new PageStreamAssembler(tree.tree_root)
    expect(assembler.pushPage(0, page0, false)).toBe(true)
    expectPushError(assembler, 1, tamperedSummary, false, 'PAGE_HASH_MISMATCH')

    const tamperedEntry = clone(page1)
    tamperedEntry.entries[0].size += 1
    assembler = new PageStreamAssembler(tree.tree_root)
    expect(assembler.pushPage(0, page0, false)).toBe(true)
    const tamperedMessage = errorFrom(() => assembler.pushPage(1, tamperedEntry, false))
    expect(tamperedMessage.startsWith('PAGE_HASH_MISMATCH') || tamperedMessage.startsWith('PAGE_SUMMARY_MISMATCH')).toBe(true)

    const empty = clone(page0)
    empty.entries = []
    empty.summary.count = 0
    expectPushError(new PageStreamAssembler(tree.tree_root), 0, empty, false, 'PAGE_EMPTY')

    const unsorted = clone(page0)
    const firstLeaf = unsorted.entries[0]
    unsorted.entries[0] = unsorted.entries[1]
    unsorted.entries[1] = firstLeaf
    expectPushError(new PageStreamAssembler(tree.tree_root), 0, pageFromEntries(unsorted.entries), false, 'PAGE_ENTRIES_UNSORTED')

    const tooMany: FileLeaf[] = Array.from({ length: MAX_PAGE_ENTRIES + 1 }, (_, index) => ({
      ...page0.entries[0],
      path: `bulk/${String(index).padStart(6, '0')}.txt`,
    }))
    const tooManyPage: TreePage = {
      summary: {
        first_path: tooMany[0].path,
        last_path: tooMany[MAX_PAGE_ENTRIES].path,
        count: MAX_PAGE_ENTRIES + 1,
        total_bytes: tooMany.length,
        page_hash: h64('too-many'),
      },
      entries: tooMany,
    }
    expectPushError(new PageStreamAssembler(tree.tree_root), 0, tooManyPage, false, 'PAGE_TOO_MANY_ENTRIES')

    const wrongSummary = clone(page0)
    wrongSummary.summary.count += 1
    expectPushError(new PageStreamAssembler(tree.tree_root), 0, wrongSummary, false, 'PAGE_SUMMARY_MISMATCH')

    const segment = 's'.repeat(250)
    const oversizedEntries: FileLeaf[] = Array.from({ length: 1800 }, (_, index) => ({
      ...page0.entries[0],
      path: `dir/${String(index).padStart(4, '0')}/${segment}/${segment}/${segment}/${segment}`,
    }))
    expect(oversizedEntries.length).toBeLessThanOrEqual(MAX_PAGE_ENTRIES)
    expectCode(() => new PageStreamAssembler(tree.tree_root).pushPage(0, pageFromEntries(oversizedEntries), false), 'PAGE_BYTES_EXCEEDED')
  })

  it('rejects disorder, missing pages, range overlap, cross-page case collisions, truncation and wrong roots', () => {
    const tree = largeTree()
    const [page0, page1, page2] = tree.pages
    let assembler = new PageStreamAssembler(tree.tree_root)
    expectPushError(assembler, 1, page1, true, 'PAGE_MISSING_BEFORE_LAST')
    expectPushError(assembler, 1, page1, false, 'PAGE_OUT_OF_ORDER')
    expect(assembler.pushPage(0, page0, false)).toBe(true)
    expectPushError(assembler, 2, page2, false, 'PAGE_OUT_OF_ORDER')
    expectPushError(assembler, 2, page2, true, 'PAGE_MISSING_BEFORE_LAST')
    expect(assembler.pushPage(1, page1, false)).toBe(true)
    expectCode(() => assembler.finalize(), 'PAGE_STREAM_INCOMPLETE')

    assembler = new PageStreamAssembler(tree.tree_root)
    expect(assembler.pushPage(0, page0, true)).toBe(true)
    expectCode(() => assembler.finalize(), 'TREE_ROOT_MISMATCH')
    expectPushError(assembler, 1, page1, false, 'PAGE_AFTER_LAST')

    const basic = buildVersionTree(golden.cases.basic_and_crlf.leaves)
    assembler = new PageStreamAssembler(basic.tree_root)
    expect(assembler.pushPage(0, basic.pages[0], false)).toBe(true)
    expectCode(() => assembler.finalize(), 'PAGE_STREAM_INCOMPLETE')

    assembler = new PageStreamAssembler(h64('wrong-root'))
    expect(assembler.pushPage(0, basic.pages[0], true)).toBe(true)
    expectCode(() => assembler.finalize(), 'TREE_ROOT_MISMATCH')

    const template = basic.pages[0].entries[0]
    const leaf = (path: string): FileLeaf => ({ ...template, path })
    const leaf0 = leaf('bulk/000000.txt')
    const leaf1 = leaf('bulk/000001.txt')
    const leaf2 = leaf('bulk/000002.txt')
    assembler = new PageStreamAssembler(h64('irrelevant'))
    expect(assembler.pushPage(0, pageFromEntries([leaf1, leaf2]), false)).toBe(true)
    expectPushError(assembler, 1, pageFromEntries([leaf0, leaf1]), false, 'PAGE_RANGE_OVERLAP')
    expectPushError(assembler, 1, pageFromEntries([leaf0]), false, 'PAGE_RANGE_OVERLAP')

    assembler = new PageStreamAssembler(h64('irrelevant'))
    expect(assembler.pushPage(0, pageFromEntries([leaf0]), false)).toBe(true)
    expectPushError(assembler, 1, pageFromEntries([leaf0]), false, 'PAGE_RANGE_OVERLAP')

    const upper = leaf('A/x.txt')
    const lower = leaf('a/x.txt')
    assembler = new PageStreamAssembler(h64('irrelevant'))
    expect(assembler.pushPage(0, pageFromEntries([upper]), false)).toBe(true)
    expectPushError(assembler, 1, pageFromEntries([lower]), false, 'PATH_CASE_COLLISION')
  })
})

describe('collaboration delta tree helpers', () => {
  it('identifies unchanged trees and changed page ranges from tree_root and page_summaries', () => {
    const beforeRecord = treeRecord(largeTree())
    const afterRecord = golden.cases.large_sharded_dir.after.tree
    const before = { tree_root: beforeRecord.tree_root, page_summaries: beforeRecord.page_summaries }
    const after = { tree_root: afterRecord.tree_root, page_summaries: afterRecord.page_summaries }
    expect(sameVersionTree(before, before)).toBe(true)
    expect(sameVersionTree(before, after)).toBe(false)
    expect(samePageSummaries(before.page_summaries, beforeRecord.page_summaries)).toBe(true)
    expect(samePageSummaries(before.page_summaries, after.page_summaries)).toBe(false)
    expect(samePageSummaries(undefined, undefined)).toBe(false)
    expect(sameVersionTree({ tree_root: before.tree_root }, { tree_root: before.tree_root })).toBe(false)
    expect(affectedTreeRanges(before, before)).toEqual([])
    expect(affectedTreeRanges(before, after)).toEqual([{ first_path: 'large/file-0000.dat', last_path: 'large/file-0385.dat' }])
    expect(affectedTreeRanges(before, undefined)).toBeNull()
    const forged = {
      tree_root: before.tree_root,
      page_summaries: before.page_summaries.map((summary, index) => index === 0 ? { ...summary, page_hash: h64('forged') } : summary),
    }
    expect(affectedTreeRanges(forged, before)).toBeNull()
    expect(affectedTreeRanges(before, forged)).toBeNull()
    expect(sameVersionTree({ tree_root: 'not-a-root', page_summaries: [] }, { tree_root: 'not-a-root', page_summaries: [] })).toBe(false)
  })

  it('deltas large manifests by changed pages only and expands back to the full inventory', () => {
    type TestFile = { path: string; sha256: string; content_sha256: string; size: number; mode: string }
    type TestRepository = {
      task_repository_id: string
      repository_id: string
      repo_url: string
      repo_slug: string
      rel_path: string
      branch_name: string
      base_commit_sha: string
      files: TestFile[]
      deleted?: string[]
      tree_root?: string
      page_summaries?: PageSummary[]
    }
    type TestManifest = {
      task_id: string
      snapshot_id: string
      repository_set_digest: string
      repositories: TestRepository[]
      delta?: { base_snapshot_id: string; base_repository_set_digest?: string }
    }
    const toFile = (leaf: FileLeaf): TestFile => ({
      path: leaf.path,
      sha256: leaf.content_sha256,
      content_sha256: leaf.content_sha256,
      size: leaf.size,
      mode: leaf.mode,
    })
    const beforeRecord = treeRecord(largeTree())
    const afterRecord = golden.cases.large_sharded_dir.after.tree
    const repoBase: TestRepository = {
      task_repository_id: 'repo-large',
      repository_id: 'repo-1',
      repo_url: 'https://example.test/repo',
      repo_slug: 'repo',
      rel_path: 'repo',
      branch_name: 'main',
      base_commit_sha: 'abc',
      files: golden.cases.large_sharded_dir.before.leaves.map(toFile),
      tree_root: beforeRecord.tree_root,
      page_summaries: beforeRecord.page_summaries,
    }
    const afterLeaves = applyModifications(golden.cases.large_sharded_dir.before.leaves, golden.cases.large_sharded_dir.modifications)
    const repoAfter: TestRepository = {
      ...repoBase,
      files: afterLeaves.map(toFile),
      tree_root: afterRecord.tree_root,
      page_summaries: afterRecord.page_summaries,
    }
    const base: TestManifest = { task_id: 'task-1', snapshot_id: 'base', repository_set_digest: 'set', repositories: [repoBase] }
    const target: TestManifest = { ...base, snapshot_id: 'target', repositories: [repoAfter] }
    const wire = manifestDelta(base, target)
    expect(wire.delta).toEqual({ base_snapshot_id: 'base' })
    expect(wire.repositories[0].files.map(file => file.path)).toEqual([
      'large/file-0003.dat', 'large/file-0127.dat', 'large/file-0380.dat',
    ])
    expect(wire.repositories[0].deleted).toEqual([])
    expect(expandManifest(base, wire)).toEqual(target)

    const unchangedTarget = {
      ...target,
      snapshot_id: 'unchanged',
      repositories: [{ ...repoBase, files: repoBase.files.map(file => ({ ...file })) }],
    }
    const unchangedWire = manifestDelta(base, unchangedTarget)
    expect(unchangedWire.repositories[0].files).toEqual([])
    expect(unchangedWire.repositories[0].deleted).toEqual([])
    expect(expandManifest(base, unchangedWire)).toEqual(unchangedTarget)

    const removedLeaves = afterLeaves.filter(leaf => leaf.path !== 'large/file-0003.dat')
    const removedTree = buildVersionTree(removedLeaves)
    const removedTarget = {
      ...target,
      snapshot_id: 'removed',
      repositories: [{
        ...repoAfter,
        files: removedLeaves.map(toFile),
        tree_root: removedTree.tree_root,
        page_summaries: removedTree.pages.map(page => page.summary),
      }],
    }
    const removedWire = manifestDelta(base, removedTarget)
    expect(removedWire.repositories[0].files.map(file => file.path)).toEqual(['large/file-0127.dat', 'large/file-0380.dat'])
    expect(removedWire.repositories[0].deleted).toEqual(['large/file-0003.dat'])
    expect(expandManifest(base, removedWire)).toEqual(removedTarget)

    const plainBase = {
      ...base,
      repositories: [{ ...repoBase, tree_root: undefined, page_summaries: undefined }],
    }
    const plainTarget = {
      ...target,
      repositories: [{ ...repoAfter, tree_root: undefined, page_summaries: undefined }],
    }
    const plainWire = manifestDelta(plainBase, plainTarget)
    expect(plainWire.repositories[0].files.map(file => file.path)).toEqual([
      'large/file-0003.dat', 'large/file-0127.dat', 'large/file-0380.dat',
    ])
    expect(expandManifest(plainBase, plainWire)).toEqual(plainTarget)
    expect(() => manifestDelta(
      { ...base, repositories: [{ ...repoBase, page_summaries: undefined }] },
      target,
    )).toThrow('INVALID_TREE_METADATA')
    expect(() => manifestDelta(
      { ...base, repositories: [{ ...repoBase, tree_root: undefined }] },
      target,
    )).toThrow('INVALID_TREE_METADATA')
  })
})

describe('collaborationApi snapshot pages', () => {
  it('reads snapshotTree and snapshotPage with trace headers and content timeout', async () => {
    const tree = golden.cases.basic_and_crlf.tree
    const page = {
      version: 'v1',
      root: tree.tree_root,
      page_index: 0,
      range: { first_path: 'README.md', last_path: 'src/lib.rs' },
      page_hash: tree.page_summaries[0].page_hash,
      entries: golden.cases.basic_and_crlf.leaves,
      next_cursor: null,
      is_last: true,
    }
    vi.mocked(api.get)
      .mockResolvedValueOnce({ data: tree })
      .mockResolvedValueOnce({ data: page })
    const trace = { trace_id: 'web:snapshot:1', operation_id: 'op:1', parent_op_id: 'parent:1' }
    const client = collaborationApi('workspace 1', 'task/2', trace)
    const endpoint = '/workspaces/workspace%201/tasks/task%2F2/collaboration'
    const headers = {
      'X-Tolfane-Trace-Id': 'web:snapshot:1',
      'X-Tolfane-Op-Id': 'op:1',
      'X-Tolfane-Parent-Op-Id': 'parent:1',
    }
    expect(await client.snapshotTree('snap/1')).toBe(tree)
    expect(api.get).toHaveBeenNthCalledWith(1, `${endpoint}/snapshots/snap%2F1/tree`, { timeout: 120_000, headers })
    const params = { task_repository_id: 'repo-1', page_index: 0, cursor: 'opaque-cursor' }
    expect(await client.snapshotPage('snap/1', params)).toBe(page)
    expect(api.get).toHaveBeenNthCalledWith(2, `${endpoint}/snapshots/snap%2F1/pages`, { timeout: 120_000, params, headers })
  })

  it('keeps snapshots paging config unchanged when no trace is supplied', async () => {
    const tree = golden.cases.basic_and_crlf.tree
    vi.mocked(api.get).mockResolvedValue({ data: tree })
    const client = collaborationApi('ws', 'task')
    const endpoint = '/workspaces/ws/tasks/task/collaboration'
    await client.snapshotTree('snap')
    expect(api.get).toHaveBeenLastCalledWith(`${endpoint}/snapshots/snap/tree`, { timeout: 120_000 })
    const params = { task_repository_id: 'repo-2', page_index: 1 }
    await client.snapshotPage('snap', params)
    expect(api.get).toHaveBeenLastCalledWith(`${endpoint}/snapshots/snap/pages`, { timeout: 120_000, params })
  })
})
