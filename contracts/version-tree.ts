// Protocol V3 unified version tree: canonical leaves, stable sharded pages,
// page-stream assembly and capability-bound pagination cursors.
//
// Pure TypeScript implementation (no Node or DOM-specific crypto APIs) so the
// same byte-exact hashing works in Node/Vitest and the browser WebView2.
// All hashes are SHA-256 over the exact byte layout documented per function.

export const VERSION_TREE_PROTOCOL = 3
export const MIN_PAGE_ENTRIES = 256
export const MAX_PAGE_ENTRIES = 2048
export const MAX_PAGE_BYTES = 2 * 1024 * 1024
export const MAX_LEAF_SIZE_BYTES = 64 * 1024 * 1024
/** Low 10 bits of the first two SHA-256 bytes select a stable page boundary. */
export const PATH_ANCHOR_MASK = 0x03ff

export type FileLeaf = {
  path: string
  mode: '100644' | '100755' | '120000'
  blob_oid: string
  oid_alg: 'sha1' | 'sha256'
  raw_sha256: string
  content_sha256: string
  size: number
  visibility: 'public' | 'private'
}

export type PageSummary = {
  first_path: string
  last_path: string
  count: number
  total_bytes: number
  page_hash: string
}

export type PageRange = {
  first_path: string
  last_path: string
}

export type TreePage = {
  summary: PageSummary
  entries: FileLeaf[]
}

export type VersionTree = {
  protocol_version: number
  tree_root: string
  total_entries: number
  total_bytes: number
  pages: TreePage[]
}

export type LeafReplacement = {
  path: string
  old: FileLeaf
  new: FileLeaf
}

export type LeafTombstone = {
  path: string
  old: FileLeaf
  leaf_hash: string
}

export type ChangeSet = {
  from_root: string
  to_root: string
  skipped_pages: number
  affected_pages: number
  additions: FileLeaf[]
  replacements: LeafReplacement[]
  tombstones: LeafTombstone[]
}

export type PageCursor = {
  scope_digest: string
  repo_id: string
  tree_root: string
  page_index: number
  range_start: string
  expires_at_ms: number
  mac: string
}

export type VersionRef = {
  task: string
  generation: number
  version: string
  repository_set: unknown
  target_vector: unknown
  roots: unknown
  policy: unknown
}

export type PageRequest = {
  version: string
  repo: string
  root: string
  subtree: string | null
  opaque_cursor: string | null
  byte_budget: number
}

export type PageResponse = {
  version: string
  root: string
  page_index: number
  range: PageRange
  page_hash: string
  entries: FileLeaf[]
  next_cursor: string | null
  is_last: boolean
}

export type Proof = {
  version: string
  base_oid: string
  owner_tree_oid: string
  patch_digest: string
  manifest_root: string
  policy: unknown
}

const encoder = new TextEncoder()
const LEAF_HASH_DOMAIN = encoder.encode('tolfane:leaf:v3\0')
const PAGE_HASH_DOMAIN = encoder.encode('tolfane:page:v3\0')
const TREE_HASH_DOMAIN = encoder.encode('tolfane:tree:v3\0')
const CURSOR_HMAC_DOMAIN = encoder.encode('tolfane:cursor:v3\0')
const U64_MASK = 0xffffffffffffffffn

function utf8(value: string): Uint8Array {
  return encoder.encode(value)
}

/** UTF-8 byte length without allocating the encoded bytes. */
function byteLength(value: string): number {
  let bytes = 0
  for (let index = 0; index < value.length; index += 1) {
    const code = value.charCodeAt(index)
    if (code < 0x80) bytes += 1
    else if (code < 0x800) bytes += 2
    else if (code >= 0xd800 && code <= 0xdbff && index + 1 < value.length) {
      const next = value.charCodeAt(index + 1)
      if (next >= 0xdc00 && next <= 0xdfff) {
        bytes += 4
        index += 1
      } else bytes += 3
    } else bytes += 3
  }
  return bytes
}

function concatChunks(chunks: Uint8Array[]): Uint8Array {
  let total = 0
  for (const chunk of chunks) total += chunk.length
  const output = new Uint8Array(total)
  let offset = 0
  for (const chunk of chunks) {
    output.set(chunk, offset)
    offset += chunk.length
  }
  return output
}

function u32be(value: number): Uint8Array {
  const output = new Uint8Array(4)
  new DataView(output.buffer).setUint32(0, value >>> 0)
  return output
}

function u64be(value: number | bigint): Uint8Array {
  const output = new Uint8Array(8)
  new DataView(output.buffer).setBigUint64(0, BigInt.asUintN(64, typeof value === 'bigint' ? value : BigInt(value)))
  return output
}

function i64be(value: number | bigint): Uint8Array {
  const output = new Uint8Array(8)
  new DataView(output.buffer).setBigInt64(0, BigInt.asIntN(64, typeof value === 'bigint' ? value : BigInt(value)))
  return output
}

function toHex(bytes: Uint8Array): string {
  let output = ''
  for (const byte of bytes) output += byte.toString(16).padStart(2, '0')
  return output
}

// --- Pure synchronous SHA-256 / HMAC-SHA256 --------------------------------

const SHA256_K = new Uint32Array([
  0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
  0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
  0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
  0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
  0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
  0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
  0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
  0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
])

function rotateRight(value: number, bits: number): number {
  return (value >>> bits) | (value << (32 - bits))
}

function sha256(chunks: Uint8Array[]): Uint8Array {
  let total = 0
  for (const chunk of chunks) total += chunk.length
  const paddedLength = Math.ceil((total + 9) / 64) * 64
  const data = new Uint8Array(paddedLength)
  let offset = 0
  for (const chunk of chunks) {
    data.set(chunk, offset)
    offset += chunk.length
  }
  data[total] = 0x80
  const view = new DataView(data.buffer)
  const bitLength = total * 8
  view.setUint32(paddedLength - 8, Math.floor(bitLength / 0x100000000))
  view.setUint32(paddedLength - 4, bitLength >>> 0)

  let h0 = 0x6a09e667
  let h1 = 0xbb67ae85
  let h2 = 0x3c6ef372
  let h3 = 0xa54ff53a
  let h4 = 0x510e527f
  let h5 = 0x9b05688c
  let h6 = 0x1f83d9ab
  let h7 = 0x5be0cd19
  const words = new Uint32Array(64)
  for (let block = 0; block < paddedLength; block += 64) {
    for (let index = 0; index < 16; index += 1) words[index] = view.getUint32(block + index * 4)
    for (let index = 16; index < 64; index += 1) {
      const s0 = rotateRight(words[index - 15], 7) ^ rotateRight(words[index - 15], 18) ^ (words[index - 15] >>> 3)
      const s1 = rotateRight(words[index - 2], 17) ^ rotateRight(words[index - 2], 19) ^ (words[index - 2] >>> 10)
      words[index] = (words[index - 16] + s0 + words[index - 7] + s1) >>> 0
    }
    let a = h0
    let b = h1
    let c = h2
    let d = h3
    let e = h4
    let f = h5
    let g = h6
    let h = h7
    for (let index = 0; index < 64; index += 1) {
      const s1 = rotateRight(e, 6) ^ rotateRight(e, 11) ^ rotateRight(e, 25)
      const ch = (e & f) ^ (~e & g)
      const temp1 = (h + s1 + ch + SHA256_K[index] + words[index]) >>> 0
      const s0 = rotateRight(a, 2) ^ rotateRight(a, 13) ^ rotateRight(a, 22)
      const maj = (a & b) ^ (a & c) ^ (b & c)
      const temp2 = (s0 + maj) >>> 0
      h = g
      g = f
      f = e
      e = (d + temp1) >>> 0
      d = c
      c = b
      b = a
      a = (temp1 + temp2) >>> 0
    }
    h0 = (h0 + a) >>> 0
    h1 = (h1 + b) >>> 0
    h2 = (h2 + c) >>> 0
    h3 = (h3 + d) >>> 0
    h4 = (h4 + e) >>> 0
    h5 = (h5 + f) >>> 0
    h6 = (h6 + g) >>> 0
    h7 = (h7 + h) >>> 0
  }
  const output = new Uint8Array(32)
  const outView = new DataView(output.buffer)
  for (const [index, value] of [h0, h1, h2, h3, h4, h5, h6, h7].entries()) outView.setUint32(index * 4, value)
  return output
}

function hmacSha256(key: Uint8Array, message: Uint8Array): Uint8Array {
  const block = new Uint8Array(64)
  if (key.length > 64) block.set(sha256([key]))
  else block.set(key)
  const innerPad = new Uint8Array(64)
  const outerPad = new Uint8Array(64)
  for (let index = 0; index < 64; index += 1) {
    innerPad[index] = block[index] ^ 0x36
    outerPad[index] = block[index] ^ 0x5c
  }
  const innerDigest = sha256([innerPad, message])
  return sha256([outerPad, innerDigest])
}

// --- Canonical path and leaf validation ------------------------------------

function isLowerHexLen(value: unknown, length: number): value is string {
  if (typeof value !== 'string' || value.length !== length) return false
  for (let index = 0; index < length; index += 1) {
    const code = value.charCodeAt(index)
    if (!((code >= 48 && code <= 57) || (code >= 97 && code <= 102))) return false
  }
  return true
}

function asciiLower(value: string): string {
  let output = ''
  for (let index = 0; index < value.length; index += 1) {
    const code = value.charCodeAt(index)
    output += code >= 65 && code <= 90 ? String.fromCharCode(code + 32) : value[index]
  }
  return output
}

function equalsAsciiIgnoreCase(left: string, right: string): boolean {
  return left.length === right.length && asciiLower(left) === asciiLower(right)
}

function isWindowsShortName(segment: string): boolean {
  const tilde = segment.indexOf('~')
  if (tilde < 0) return false
  const prefix = segment.slice(0, tilde)
  const rest = segment.slice(tilde + 1)
  if (prefix.length === 0 || prefix.length > 6) return false
  for (let index = 0; index < prefix.length; index += 1) {
    const code = prefix.charCodeAt(index)
    const digit = code >= 48 && code <= 57
    const upper = code >= 65 && code <= 90
    const lower = code >= 97 && code <= 122
    if (!digit && !upper && !lower && code !== 0x5f && code !== 0x2e && code !== 0x2d) return false
  }
  let digits = 0
  while (digits < rest.length) {
    const code = rest.charCodeAt(digits)
    if (code < 48 || code > 57) break
    digits += 1
  }
  if (digits === 0) return false
  const tail = rest.slice(digits)
  return tail.length === 0 || tail.startsWith('.')
}

function isWindowsReservedName(segment: string): boolean {
  const dot = segment.indexOf('.')
  const base = asciiLower(dot < 0 ? segment : segment.slice(0, dot))
  if (base === 'con' || base === 'prn' || base === 'aux' || base === 'nul') return true
  if (base.length !== 4 || (!base.startsWith('com') && !base.startsWith('lpt'))) return false
  const last = base.charCodeAt(3)
  return last >= 49 && last <= 57
}

/** Validate a canonical repository-relative path shared by every platform. */
export function validateCanonicalPath(path: string): void {
  if (typeof path !== 'string' || path.length === 0) throw new Error('PATH_EMPTY')
  if (byteLength(path) > 1024) throw new Error('PATH_TOO_LONG')
  for (let index = 0; index < path.length; index += 1) {
    const code = path.charCodeAt(index)
    if (code === 0x5c || code === 0x3a || code < 0x20 || code === 0x7f) throw new Error('PATH_INVALID_CHARACTER')
  }
  if (path.startsWith('/') || path.endsWith('/') || path.includes('//')) throw new Error('PATH_NOT_CANONICAL')
  for (const segment of path.split('/')) {
    if (segment.length === 0) throw new Error('PATH_NOT_CANONICAL')
    if (byteLength(segment) > 255) throw new Error('PATH_SEGMENT_TOO_LONG')
    if (segment === '.' || segment === '..') throw new Error('PATH_DOT_SEGMENT')
    if (segment.endsWith(' ') || segment.endsWith('.')) throw new Error('PATH_SEGMENT_SUFFIX')
    if (equalsAsciiIgnoreCase(segment, '.git') || equalsAsciiIgnoreCase(segment, 'git~1')) throw new Error('PATH_GIT_CONTROL')
    if (isWindowsShortName(segment)) throw new Error('PATH_SHORT_NAME')
    if (isWindowsReservedName(segment)) throw new Error('PATH_RESERVED_NAME')
  }
}

export function validateFileLeaf(leaf: FileLeaf): void {
  validateCanonicalPath(leaf.path)
  if (leaf.mode !== '100644' && leaf.mode !== '100755' && leaf.mode !== '120000') throw new Error('INVALID_FILE_MODE')
  if (leaf.oid_alg === 'sha1') {
    if (!isLowerHexLen(leaf.blob_oid, 40)) throw new Error('INVALID_BLOB_OID')
  } else if (leaf.oid_alg === 'sha256') {
    if (!isLowerHexLen(leaf.blob_oid, 64)) throw new Error('INVALID_BLOB_OID')
  } else throw new Error('INVALID_OID_ALG')
  if (!isLowerHexLen(leaf.raw_sha256, 64)) throw new Error('INVALID_RAW_SHA256')
  if (!isLowerHexLen(leaf.content_sha256, 64)) throw new Error('INVALID_CONTENT_SHA256')
  if (!Number.isSafeInteger(leaf.size) || leaf.size < 0 || leaf.size > MAX_LEAF_SIZE_BYTES) throw new Error('LEAF_TOO_LARGE')
  if (leaf.visibility !== 'public' && leaf.visibility !== 'private') throw new Error('INVALID_VISIBILITY')
}

function updateLen32Prefixed(chunks: Uint8Array[], value: string): void {
  const bytes = utf8(value)
  chunks.push(u32be(bytes.length), bytes)
}

function encodeLeafHash(leaf: FileLeaf): string {
  const chunks: Uint8Array[] = [LEAF_HASH_DOMAIN]
  for (const field of [leaf.path, leaf.mode, leaf.blob_oid, leaf.oid_alg, leaf.raw_sha256, leaf.content_sha256, leaf.visibility]) {
    updateLen32Prefixed(chunks, field)
  }
  chunks.push(u64be(leaf.size))
  return toHex(sha256(chunks))
}

/** SHA-256 of the canonical leaf encoding, as 64 lowercase hex bytes. */
export function leafHash(leaf: FileLeaf): string {
  validateFileLeaf(leaf)
  return encodeLeafHash(leaf)
}

function compareBytes(left: Uint8Array, right: Uint8Array): number {
  const length = Math.min(left.length, right.length)
  for (let index = 0; index < length; index += 1) {
    if (left[index] !== right[index]) return left[index] < right[index] ? -1 : 1
  }
  return left.length === right.length ? 0 : left.length < right.length ? -1 : 1
}

function compareUtf8(left: string, right: string): number {
  return compareBytes(utf8(left), utf8(right))
}

/** Conservative wire-size estimate used for page byte accounting. */
function entryWireBytes(leaf: FileLeaf): number {
  return byteLength(leaf.path) + 220
}

/** Whether `path` is a stable content-defined page boundary. */
export function isPathAnchor(path: string): boolean {
  const digest = sha256([utf8(path)])
  return (((digest[0] << 8) | digest[1]) & PATH_ANCHOR_MASK) === 0
}

/** `SHA256("tolfane:page:v3\0" || u32be(count) || u64be(sum_size) || leaf_hash_0(64B) || ...)`. */
export function computePageHash(entries: FileLeaf[]): string {
  if (!Array.isArray(entries) || entries.length === 0) throw new Error('PAGE_EMPTY')
  if (entries.length > 0xffffffff) throw new Error('PAGE_TOO_LARGE')
  const leafHashes: string[] = []
  let totalBytes = 0
  for (const leaf of entries) {
    validateFileLeaf(leaf)
    totalBytes += leaf.size
    if (!Number.isSafeInteger(totalBytes)) throw new Error('PAGE_SIZE_OVERFLOW')
    leafHashes.push(encodeLeafHash(leaf))
  }
  const chunks: Uint8Array[] = [PAGE_HASH_DOMAIN, u32be(entries.length), u64be(totalBytes)]
  for (const hash of leafHashes) chunks.push(utf8(hash))
  return toHex(sha256(chunks))
}

function summarizePage(entries: FileLeaf[], pageHash: string): PageSummary {
  if (entries.length === 0) throw new Error('PAGE_EMPTY')
  if (entries.length > 0xffffffff) throw new Error('PAGE_TOO_LARGE')
  let totalBytes = 0
  for (const leaf of entries) {
    totalBytes += leaf.size
    if (!Number.isSafeInteger(totalBytes)) throw new Error('PAGE_SIZE_OVERFLOW')
  }
  return {
    first_path: entries[0].path,
    last_path: entries[entries.length - 1].path,
    count: entries.length,
    total_bytes: totalBytes,
    page_hash: pageHash,
  }
}

function sealPage(entries: FileLeaf[]): TreePage {
  const pageHash = computePageHash(entries)
  return { summary: summarizePage(entries, pageHash), entries }
}

/**
 * `SHA256("tolfane:tree:v3\0" || u32be(pages.len()) || u64be(total_entries) ||
 * u64be(total_bytes) || per-page first/last/count/bytes/page_hash)`.
 */
export function computeTreeRoot(pages: PageSummary[]): string {
  let totalEntries = 0n
  let totalBytes = 0n
  for (const page of pages) {
    totalEntries = (totalEntries + BigInt(page.count)) & U64_MASK
    totalBytes = (totalBytes + BigInt(page.total_bytes)) & U64_MASK
  }
  const chunks: Uint8Array[] = [TREE_HASH_DOMAIN, u32be(pages.length), u64be(totalEntries), u64be(totalBytes)]
  for (const page of pages) {
    updateLen32Prefixed(chunks, page.first_path)
    updateLen32Prefixed(chunks, page.last_path)
    chunks.push(u32be(page.count), u64be(page.total_bytes), utf8(page.page_hash))
  }
  return toHex(sha256(chunks))
}

/** Build a V3 version tree with content-defined, Prolly-style page boundaries. */
export function buildVersionTree(leaves: FileLeaf[]): VersionTree {
  for (const leaf of leaves) validateFileLeaf(leaf)
  const keyed = leaves.map(leaf => ({ leaf, key: utf8(leaf.path) }))
  keyed.sort((left, right) => compareBytes(left.key, right.key))
  const sorted = keyed.map(item => item.leaf)
  const foldedPaths = new Set<string>()
  let previousPath: string | undefined
  for (const leaf of sorted) {
    if (previousPath === leaf.path) throw new Error('DUPLICATE_PATH')
    const folded = leaf.path.toLowerCase()
    if (foldedPaths.has(folded)) throw new Error('PATH_CASE_COLLISION')
    foldedPaths.add(folded)
    previousPath = leaf.path
  }

  const pages: TreePage[] = []
  let current: FileLeaf[] = []
  let pageWireBytes = 0
  for (const leaf of sorted) {
    const wireBytes = entryWireBytes(leaf)
    const shouldSeal = current.length > 0
      && (current.length >= MAX_PAGE_ENTRIES
        || pageWireBytes + wireBytes > MAX_PAGE_BYTES
        || (current.length >= MIN_PAGE_ENTRIES && isPathAnchor(leaf.path)))
    if (shouldSeal) {
      pages.push(sealPage(current))
      current = []
      pageWireBytes = 0
    }
    pageWireBytes += wireBytes
    current.push(leaf)
  }
  if (current.length > 0) pages.push(sealPage(current))

  const summaries = pages.map(page => page.summary)
  let totalEntries = 0
  let totalBytes = 0
  for (const summary of summaries) {
    totalEntries += summary.count
    totalBytes += summary.total_bytes
    if (!Number.isSafeInteger(totalEntries) || !Number.isSafeInteger(totalBytes)) throw new Error('TREE_SIZE_OVERFLOW')
  }
  return {
    protocol_version: VERSION_TREE_PROTOCOL,
    tree_root: computeTreeRoot(summaries),
    total_entries: totalEntries,
    total_bytes: totalBytes,
    pages,
  }
}

function sameSummary(left: PageSummary, right: PageSummary): boolean {
  return left.first_path === right.first_path
    && left.last_path === right.last_path
    && left.count === right.count
    && left.total_bytes === right.total_bytes
    && left.page_hash === right.page_hash
}

function validateTreeSummary(tree: VersionTree): void {
  if (tree.protocol_version !== VERSION_TREE_PROTOCOL) throw new Error('UNSUPPORTED_PROTOCOL_VERSION')
  if (!isLowerHexLen(tree.tree_root, 64)) throw new Error('INVALID_TREE_ROOT')
  let totalEntries = 0
  let totalBytes = 0
  let previousLast: string | undefined
  const pageHashes = new Set<string>()
  for (const page of tree.pages) {
    const summary = page.summary
    if (!summary || !Number.isInteger(summary.count) || summary.count <= 0) throw new Error('PAGE_EMPTY')
    if (summary.count > MAX_PAGE_ENTRIES) throw new Error('PAGE_TOO_MANY_ENTRIES')
    if (!isLowerHexLen(summary.page_hash, 64)) throw new Error('INVALID_PAGE_HASH')
    if (pageHashes.has(summary.page_hash)) throw new Error('DUPLICATE_PAGE_HASH')
    pageHashes.add(summary.page_hash)
    try {
      validateCanonicalPath(summary.first_path)
      validateCanonicalPath(summary.last_path)
    } catch (error) {
      throw new Error(`INVALID_PAGE_SUMMARY: ${(error as Error).message}`)
    }
    if (summary.count === 1) {
      if (summary.first_path !== summary.last_path) throw new Error('PAGE_SUMMARY_MISMATCH')
    } else if (compareUtf8(summary.first_path, summary.last_path) >= 0) throw new Error('PAGE_SUMMARY_MISMATCH')
    if (previousLast !== undefined && compareUtf8(previousLast, summary.first_path) >= 0) throw new Error('PAGE_RANGE_OVERLAP')
    previousLast = summary.last_path
    if (!Number.isSafeInteger(summary.total_bytes) || summary.total_bytes < 0) throw new Error('TREE_SIZE_OVERFLOW')
    totalEntries += summary.count
    totalBytes += summary.total_bytes
    if (!Number.isSafeInteger(totalEntries) || !Number.isSafeInteger(totalBytes)) throw new Error('TREE_SIZE_OVERFLOW')
  }
  if (tree.total_entries !== totalEntries) throw new Error('TREE_TOTAL_ENTRIES_MISMATCH')
  if (tree.total_bytes !== totalBytes) throw new Error('TREE_TOTAL_BYTES_MISMATCH')
  if (tree.tree_root !== computeTreeRoot(tree.pages.map(page => page.summary))) throw new Error('TREE_ROOT_MISMATCH')
}

function checkPage(page: TreePage): void {
  const entries = page.entries
  if (!Array.isArray(entries) || entries.length === 0) throw new Error('PAGE_EMPTY')
  if (entries.length > MAX_PAGE_ENTRIES) throw new Error('PAGE_TOO_MANY_ENTRIES')
  const foldedPaths = new Set<string>()
  let previousPath: string | undefined
  let wireBytes = 0
  let totalBytes = 0
  for (const leaf of entries) {
    validateFileLeaf(leaf)
    if (previousPath !== undefined && compareUtf8(previousPath, leaf.path) >= 0) throw new Error('PAGE_ENTRIES_UNSORTED')
    const folded = leaf.path.toLowerCase()
    if (foldedPaths.has(folded)) throw new Error('PATH_CASE_COLLISION')
    foldedPaths.add(folded)
    wireBytes += entryWireBytes(leaf)
    if (wireBytes > MAX_PAGE_BYTES) throw new Error('PAGE_BYTES_EXCEEDED')
    totalBytes += leaf.size
    if (!Number.isSafeInteger(totalBytes)) throw new Error('PAGE_SIZE_OVERFLOW')
    previousPath = leaf.path
  }
  const pageHash = computePageHash(entries)
  const summary = page.summary
  if (!summary || summary.page_hash !== pageHash) throw new Error('PAGE_HASH_MISMATCH')
  const first = entries[0]
  const last = entries[entries.length - 1]
  if (!(summary.first_path === first.path
    && summary.last_path === last.path
    && summary.count === entries.length
    && summary.total_bytes === totalBytes)) throw new Error('PAGE_SUMMARY_MISMATCH')
}

function cloneLeaf(leaf: FileLeaf): FileLeaf {
  return {
    path: leaf.path,
    mode: leaf.mode,
    blob_oid: leaf.blob_oid,
    oid_alg: leaf.oid_alg,
    raw_sha256: leaf.raw_sha256,
    content_sha256: leaf.content_sha256,
    size: leaf.size,
    visibility: leaf.visibility,
  }
}

function sameLeaf(left: FileLeaf, right: FileLeaf): boolean {
  return left.path === right.path
    && left.mode === right.mode
    && left.blob_oid === right.blob_oid
    && left.oid_alg === right.oid_alg
    && left.raw_sha256 === right.raw_sha256
    && left.content_sha256 === right.content_sha256
    && left.size === right.size
    && left.visibility === right.visibility
}

function collectAffectedLeaves(tree: VersionTree, matched: boolean[]): FileLeaf[] {
  const leaves: FileLeaf[] = []
  const foldedPaths = new Set<string>()
  for (let index = 0; index < tree.pages.length; index += 1) {
    if (matched[index]) continue
    const page = tree.pages[index]
    checkPage(page)
    for (const leaf of page.entries) {
      const folded = leaf.path.toLowerCase()
      if (foldedPaths.has(folded)) throw new Error('PATH_CASE_COLLISION')
      foldedPaths.add(folded)
      leaves.push(leaf)
    }
  }
  return leaves
}

/**
 * Diff two trees by skipping identical pages and merging only leaves from
 * affected pages. `affected_pages` is `max(old.pages.len(), new.pages.len()) - skipped_pages`.
 */
export function diffTrees(oldTree: VersionTree, newTree: VersionTree): ChangeSet {
  validateTreeSummary(oldTree)
  validateTreeSummary(newTree)

  const newByHash = new Map<string, number>()
  newTree.pages.forEach((page, index) => newByHash.set(page.summary.page_hash, index))
  const oldMatched = new Array<boolean>(oldTree.pages.length).fill(false)
  const newMatched = new Array<boolean>(newTree.pages.length).fill(false)
  let minNewIndex = 0
  let skippedPages = 0
  for (let oldIndex = 0; oldIndex < oldTree.pages.length; oldIndex += 1) {
    const summary = oldTree.pages[oldIndex].summary
    const newIndex = newByHash.get(summary.page_hash)
    if (newIndex === undefined) continue
    if (newIndex >= minNewIndex && sameSummary(summary, newTree.pages[newIndex].summary)) {
      oldMatched[oldIndex] = true
      newMatched[newIndex] = true
      minNewIndex = newIndex + 1
      skippedPages += 1
    }
  }
  const affectedPages = Math.max(oldTree.pages.length, newTree.pages.length) - skippedPages
  const oldLeaves = collectAffectedLeaves(oldTree, oldMatched)
  const newLeaves = collectAffectedLeaves(newTree, newMatched)
  const additions: FileLeaf[] = []
  const replacements: LeafReplacement[] = []
  const tombstones: LeafTombstone[] = []
  let oldIndex = 0
  let newIndex = 0
  while (oldIndex < oldLeaves.length && newIndex < newLeaves.length) {
    const oldLeaf = oldLeaves[oldIndex]
    const newLeaf = newLeaves[newIndex]
    const order = compareUtf8(oldLeaf.path, newLeaf.path)
    if (order < 0) {
      tombstones.push({ path: oldLeaf.path, old: cloneLeaf(oldLeaf), leaf_hash: leafHash(oldLeaf) })
      oldIndex += 1
    } else if (order > 0) {
      additions.push(cloneLeaf(newLeaf))
      newIndex += 1
    } else {
      if (!sameLeaf(oldLeaf, newLeaf)) {
        replacements.push({ path: newLeaf.path, old: cloneLeaf(oldLeaf), new: cloneLeaf(newLeaf) })
      }
      oldIndex += 1
      newIndex += 1
    }
  }
  for (; oldIndex < oldLeaves.length; oldIndex += 1) {
    const leaf = oldLeaves[oldIndex]
    tombstones.push({ path: leaf.path, old: cloneLeaf(leaf), leaf_hash: leafHash(leaf) })
  }
  for (; newIndex < newLeaves.length; newIndex += 1) additions.push(cloneLeaf(newLeaves[newIndex]))
  return {
    from_root: oldTree.tree_root,
    to_root: newTree.tree_root,
    skipped_pages: skippedPages,
    affected_pages: affectedPages,
    additions,
    replacements,
    tombstones,
  }
}

type CursorPayload = Pick<PageCursor, 'scope_digest' | 'repo_id' | 'tree_root' | 'page_index' | 'range_start' | 'expires_at_ms'>

/**
 * Canonical cursor MAC input:
 * `"tolfane:cursor:v3\0" || u64be(len(scope_digest)) || scope_digest ||
 * u64be(len(repo_id)) || repo_id || u64be(len(tree_root)) || tree_root ||
 * u32be(page_index) || u64be(len(range_start)) || range_start ||
 * i64be(expires_at_ms)`.
 */
function cursorSigningMessage(cursor: CursorPayload): Uint8Array {
  const chunks: Uint8Array[] = [CURSOR_HMAC_DOMAIN]
  const append = (value: string) => {
    const bytes = utf8(value)
    chunks.push(u64be(bytes.length), bytes)
  }
  append(cursor.scope_digest)
  append(cursor.repo_id)
  append(cursor.tree_root)
  chunks.push(u32be(cursor.page_index))
  append(cursor.range_start)
  chunks.push(i64be(cursor.expires_at_ms))
  return concatChunks(chunks)
}

/** Sign a cursor with standard HMAC-SHA256 and return lowercase hex `mac`. */
export function signCursor(cursor: Omit<PageCursor, 'mac'> & { mac?: string }, key: Uint8Array): PageCursor {
  const mac = toHex(hmacSha256(key, cursorSigningMessage(cursor)))
  return {
    scope_digest: cursor.scope_digest,
    repo_id: cursor.repo_id,
    tree_root: cursor.tree_root,
    page_index: cursor.page_index,
    range_start: cursor.range_start,
    expires_at_ms: cursor.expires_at_ms,
    mac,
  }
}

/** Verify MAC, capability binding and expiry (`nowMs < expires_at_ms`). */
export function verifyCursor(
  cursor: PageCursor,
  key: Uint8Array,
  expectedScope: string,
  expectedRepo: string,
  expectedRoot: string,
  nowMs: number,
): void {
  if (!isLowerHexLen(cursor.mac, 64)) throw new Error('CURSOR_MAC_INVALID')
  const expectedMac = toHex(hmacSha256(key, cursorSigningMessage(cursor)))
  let difference = 0
  for (let index = 0; index < 64; index += 1) difference |= cursor.mac.charCodeAt(index) ^ expectedMac.charCodeAt(index)
  if (difference !== 0) throw new Error('CURSOR_MAC_INVALID')
  if (cursor.scope_digest !== expectedScope) throw new Error('CURSOR_SCOPE_MISMATCH')
  if (cursor.repo_id !== expectedRepo) throw new Error('CURSOR_REPO_MISMATCH')
  if (cursor.tree_root !== expectedRoot) throw new Error('CURSOR_ROOT_MISMATCH')
  if (!(nowMs < cursor.expires_at_ms)) throw new Error('CURSOR_EXPIRED')
}

/** Assemble and verify a complete page stream before publishing a tree. */
export class PageStreamAssembler {
  private readonly expectedTreeRoot: string
  private readonly pages: TreePage[] = []
  private readonly seenFoldedPaths = new Set<string>()
  private totalPages: number | undefined

  constructor(expectedTreeRoot: string) {
    this.expectedTreeRoot = expectedTreeRoot
  }

  /**
   * Accept the next sequential page. An exact `(pageIndex, pageHash)`
   * retransmission is ignored and returns `false`.
   */
  pushPage(pageIndex: number, page: TreePage, isLast: boolean): boolean {
    if (!Number.isInteger(pageIndex) || pageIndex < 0) throw new Error('PAGE_OUT_OF_ORDER')
    if (pageIndex > 0xffffffff) throw new Error('PAGE_SEQUENCE_OVERFLOW')
    if (pageIndex < this.pages.length) {
      if (this.pages[pageIndex].summary.page_hash !== page.summary.page_hash) throw new Error('PAGE_INDEX_CONFLICT')
      return false
    }
    if (this.totalPages !== undefined && pageIndex >= this.totalPages) throw new Error('PAGE_AFTER_LAST')
    const expectedIndex = this.pages.length
    if (pageIndex !== expectedIndex) {
      if (isLast && pageIndex > expectedIndex) throw new Error('PAGE_MISSING_BEFORE_LAST')
      throw new Error('PAGE_OUT_OF_ORDER')
    }
    checkPage(page)
    if (this.pages.length > 0) {
      const previous = this.pages[this.pages.length - 1]
      if (compareUtf8(previous.summary.last_path, page.summary.first_path) >= 0) throw new Error('PAGE_RANGE_OVERLAP')
      for (const leaf of page.entries) {
        if (this.seenFoldedPaths.has(leaf.path.toLowerCase())) throw new Error('PATH_CASE_COLLISION')
      }
    }
    if (isLast) {
      const total = pageIndex + 1
      if (total > 0xffffffff) throw new Error('PAGE_SEQUENCE_OVERFLOW')
      if (this.totalPages !== undefined) {
        if (total !== this.totalPages) throw new Error('PAGE_AFTER_LAST')
      } else this.totalPages = total
    }
    for (const leaf of page.entries) this.seenFoldedPaths.add(leaf.path.toLowerCase())
    this.pages.push(page)
    return true
  }

  /**
   * Publish only after every page is contiguous, verified and matches the
   * expected tree root. An empty stream is accepted only for the empty root.
   */
  finalize(): VersionTree {
    if (this.pages.length === 0) {
      const treeRoot = computeTreeRoot([])
      if (this.expectedTreeRoot !== treeRoot) throw new Error('TREE_ROOT_MISMATCH')
      return {
        protocol_version: VERSION_TREE_PROTOCOL,
        tree_root: treeRoot,
        total_entries: 0,
        total_bytes: 0,
        pages: [],
      }
    }
    const receivedPages = this.pages.length
    if (receivedPages > 0xffffffff) throw new Error('PAGE_SEQUENCE_OVERFLOW')
    if (this.totalPages !== receivedPages) throw new Error('PAGE_STREAM_INCOMPLETE')
    const summaries = this.pages.map(page => page.summary)
    let totalEntries = 0
    let totalBytes = 0
    for (const summary of summaries) {
      totalEntries += summary.count
      totalBytes += summary.total_bytes
      if (!Number.isSafeInteger(totalEntries) || !Number.isSafeInteger(totalBytes)) throw new Error('TREE_SIZE_OVERFLOW')
    }
    const treeRoot = computeTreeRoot(summaries)
    if (treeRoot !== this.expectedTreeRoot) throw new Error('TREE_ROOT_MISMATCH')
    return {
      protocol_version: VERSION_TREE_PROTOCOL,
      tree_root: treeRoot,
      total_entries: totalEntries,
      total_bytes: totalBytes,
      pages: this.pages,
    }
  }
}
