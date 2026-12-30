//! Protocol V3 unified version tree: canonical leaves, stable sharded pages,
//! page-stream assembly and capability-bound pagination cursors.
//!
//! All hashes are SHA-256 over the exact byte layout documented on each
//! function. Variable-length strings are prefixed with their big-endian byte
//! length unless explicitly noted.

use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use subtle::ConstantTimeEq;

pub const VERSION_TREE_PROTOCOL: u32 = 3;
pub const MIN_PAGE_ENTRIES: usize = 256;
pub const MAX_PAGE_ENTRIES: usize = 2048;
pub const MAX_PAGE_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_LEAF_SIZE_BYTES: u64 = 64 * 1024 * 1024;
/// Low 10 bits of the first two SHA-256 bytes select a stable page boundary.
pub const PATH_ANCHOR_MASK: u16 = 0x03FF;

const LEAF_HASH_DOMAIN: &[u8] = b"tolfane:leaf:v3\0";
const PAGE_HASH_DOMAIN: &[u8] = b"tolfane:page:v3\0";
const TREE_HASH_DOMAIN: &[u8] = b"tolfane:tree:v3\0";
const CURSOR_HMAC_DOMAIN: &[u8] = b"tolfane:cursor:v3\0";

#[cfg(test)]
fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn is_lower_hex_len(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn update_len_prefixed(hasher: &mut Sha256, value: &str) {
    hasher.update((value.len() as u32).to_be_bytes());
    hasher.update(value.as_bytes());
}

fn is_windows_short_name(segment: &str) -> bool {
    let Some((prefix, rest)) = segment.split_once('~') else {
        return false;
    };
    if prefix.is_empty()
        || prefix.len() > 6
        || !prefix
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
    {
        return false;
    }
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        return false;
    }
    let tail = &rest[digits..];
    tail.is_empty() || tail.starts_with('.')
}

fn is_windows_reserved_name(segment: &str) -> bool {
    let base = segment
        .split('.')
        .next()
        .unwrap_or(segment)
        .to_ascii_uppercase();
    if matches!(base.as_str(), "CON" | "PRN" | "AUX" | "NUL") {
        return true;
    }
    base.len() == 4
        && (base.starts_with("COM") || base.starts_with("LPT"))
        && matches!(base.as_bytes()[3], b'1'..=b'9')
}

/// Validate a canonical repository-relative path shared by every platform.
pub fn validate_canonical_path(path: &str) -> Result<()> {
    ensure!(!path.is_empty(), "PATH_EMPTY");
    ensure!(path.len() <= 1024, "PATH_TOO_LONG");
    ensure!(
        !path
            .bytes()
            .any(|b| b == b'\\' || b == b':' || b < 0x20 || b == 0x7F),
        "PATH_INVALID_CHARACTER"
    );
    ensure!(
        !path.starts_with('/') && !path.ends_with('/') && !path.contains("//"),
        "PATH_NOT_CANONICAL"
    );
    for segment in path.split('/') {
        ensure!(!segment.is_empty(), "PATH_NOT_CANONICAL");
        ensure!(segment.len() <= 255, "PATH_SEGMENT_TOO_LONG");
        ensure!(segment != "." && segment != "..", "PATH_DOT_SEGMENT");
        ensure!(
            !segment.ends_with(' ') && !segment.ends_with('.'),
            "PATH_SEGMENT_SUFFIX"
        );
        ensure!(
            !segment.eq_ignore_ascii_case(".git") && !segment.eq_ignore_ascii_case("git~1"),
            "PATH_GIT_CONTROL"
        );
        ensure!(!is_windows_short_name(segment), "PATH_SHORT_NAME");
        ensure!(!is_windows_reserved_name(segment), "PATH_RESERVED_NAME");
    }
    Ok(())
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct FileLeaf {
    pub path: String,
    pub mode: String,
    pub blob_oid: String,
    pub oid_alg: String,
    pub raw_sha256: String,
    pub content_sha256: String,
    pub size: u64,
    pub visibility: String,
}

impl FileLeaf {
    pub fn validate(&self) -> Result<()> {
        validate_canonical_path(&self.path)?;
        ensure!(
            matches!(self.mode.as_str(), "100644" | "100755" | "120000"),
            "INVALID_FILE_MODE"
        );
        match self.oid_alg.as_str() {
            "sha1" => ensure!(is_lower_hex_len(&self.blob_oid, 40), "INVALID_BLOB_OID"),
            "sha256" => ensure!(is_lower_hex_len(&self.blob_oid, 64), "INVALID_BLOB_OID"),
            _ => bail!("INVALID_OID_ALG"),
        }
        ensure!(is_lower_hex_len(&self.raw_sha256, 64), "INVALID_RAW_SHA256");
        ensure!(
            is_lower_hex_len(&self.content_sha256, 64),
            "INVALID_CONTENT_SHA256"
        );
        ensure!(self.size <= MAX_LEAF_SIZE_BYTES, "LEAF_TOO_LARGE");
        ensure!(
            matches!(self.visibility.as_str(), "public" | "private"),
            "INVALID_VISIBILITY"
        );
        Ok(())
    }

    fn encoded_hash(&self) -> String {
        let mut hasher = Sha256::new();
        hasher.update(LEAF_HASH_DOMAIN);
        update_len_prefixed(&mut hasher, &self.path);
        update_len_prefixed(&mut hasher, &self.mode);
        update_len_prefixed(&mut hasher, &self.blob_oid);
        update_len_prefixed(&mut hasher, &self.oid_alg);
        update_len_prefixed(&mut hasher, &self.raw_sha256);
        update_len_prefixed(&mut hasher, &self.content_sha256);
        update_len_prefixed(&mut hasher, &self.visibility);
        hasher.update(self.size.to_be_bytes());
        hex::encode(hasher.finalize())
    }

    /// SHA-256 of the canonical leaf encoding, as 64 lowercase hex bytes.
    pub fn leaf_hash(&self) -> Result<String> {
        self.validate()?;
        Ok(self.encoded_hash())
    }
}

/// Conservative wire-size estimate used for page byte accounting.
pub fn entry_wire_bytes(leaf: &FileLeaf) -> usize {
    leaf.path.len() + 220
}

/// Whether `path` is a stable content-defined page boundary.
pub fn is_path_anchor(path: &str) -> bool {
    let digest = Sha256::digest(path.as_bytes());
    u16::from_be_bytes([digest[0], digest[1]]) & PATH_ANCHOR_MASK == 0
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct PageSummary {
    pub first_path: String,
    pub last_path: String,
    pub count: u32,
    pub total_bytes: u64,
    pub page_hash: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct TreePage {
    pub summary: PageSummary,
    pub entries: Vec<FileLeaf>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct VersionTree {
    pub protocol_version: u32,
    pub tree_root: String,
    pub total_entries: u64,
    pub total_bytes: u64,
    pub pages: Vec<TreePage>,
}

/// `SHA256("tolfane:page:v3\0" || u32be(count) || u64be(sum_size) || leaf_hash_0(64B) || ...)`.
pub fn compute_page_hash(entries: &[FileLeaf]) -> Result<String> {
    ensure!(!entries.is_empty(), "PAGE_EMPTY");
    let count = u32::try_from(entries.len()).context("PAGE_TOO_LARGE")?;
    let mut leaf_hashes = Vec::with_capacity(entries.len());
    let mut total_bytes = 0u64;
    for leaf in entries {
        leaf.validate()?;
        total_bytes = total_bytes
            .checked_add(leaf.size)
            .context("PAGE_SIZE_OVERFLOW")?;
        leaf_hashes.push(leaf.encoded_hash());
    }
    let mut hasher = Sha256::new();
    hasher.update(PAGE_HASH_DOMAIN);
    hasher.update(count.to_be_bytes());
    hasher.update(total_bytes.to_be_bytes());
    for leaf_hash in &leaf_hashes {
        hasher.update(leaf_hash.as_bytes());
    }
    Ok(hex::encode(hasher.finalize()))
}

fn summarize_page(entries: &[FileLeaf], page_hash: String) -> Result<PageSummary> {
    let first = entries.first().context("PAGE_EMPTY")?;
    let last = entries.last().context("PAGE_EMPTY")?;
    let count = u32::try_from(entries.len()).context("PAGE_TOO_LARGE")?;
    let total_bytes = entries.iter().try_fold(0u64, |total, leaf| {
        total.checked_add(leaf.size).context("PAGE_SIZE_OVERFLOW")
    })?;
    Ok(PageSummary {
        first_path: first.path.clone(),
        last_path: last.path.clone(),
        count,
        total_bytes,
        page_hash,
    })
}

fn seal_page(entries: Vec<FileLeaf>) -> Result<TreePage> {
    let page_hash = compute_page_hash(&entries)?;
    let summary = summarize_page(&entries, page_hash)?;
    Ok(TreePage { summary, entries })
}

/// `SHA256("tolfane:tree:v3\0" || u32be(pages.len()) || u64be(total_entries) ||
/// u64be(total_bytes) || per-page first/last/count/bytes/page_hash)`.
pub fn compute_tree_root(pages: &[PageSummary]) -> String {
    let total_entries = pages.iter().fold(0u64, |total, page| {
        total.wrapping_add(u64::from(page.count))
    });
    let total_bytes = pages
        .iter()
        .fold(0u64, |total, page| total.wrapping_add(page.total_bytes));
    let mut hasher = Sha256::new();
    hasher.update(TREE_HASH_DOMAIN);
    hasher.update((pages.len() as u32).to_be_bytes());
    hasher.update(total_entries.to_be_bytes());
    hasher.update(total_bytes.to_be_bytes());
    for page in pages {
        update_len_prefixed(&mut hasher, &page.first_path);
        update_len_prefixed(&mut hasher, &page.last_path);
        hasher.update(page.count.to_be_bytes());
        hasher.update(page.total_bytes.to_be_bytes());
        hasher.update(page.page_hash.as_bytes());
    }
    hex::encode(hasher.finalize())
}

/// Build a V3 version tree with content-defined, Prolly-style page boundaries.
pub fn build_version_tree(mut leaves: Vec<FileLeaf>) -> Result<VersionTree> {
    for leaf in &leaves {
        leaf.validate()?;
    }
    leaves.sort_by(|left, right| left.path.as_bytes().cmp(right.path.as_bytes()));

    let mut folded_paths = HashSet::with_capacity(leaves.len());
    let mut previous_path: Option<&str> = None;
    for leaf in &leaves {
        if previous_path == Some(leaf.path.as_str()) {
            bail!("DUPLICATE_PATH");
        }
        ensure!(
            folded_paths.insert(leaf.path.to_lowercase()),
            "PATH_CASE_COLLISION"
        );
        previous_path = Some(&leaf.path);
    }
    drop(folded_paths);

    let mut pages = Vec::new();
    let mut current = Vec::new();
    let mut page_wire_bytes = 0usize;
    for leaf in leaves {
        let wire_bytes = entry_wire_bytes(&leaf);
        let should_seal = !current.is_empty()
            && (current.len() >= MAX_PAGE_ENTRIES
                || page_wire_bytes.saturating_add(wire_bytes) > MAX_PAGE_BYTES
                || (current.len() >= MIN_PAGE_ENTRIES && is_path_anchor(&leaf.path)));
        if should_seal {
            pages.push(seal_page(std::mem::take(&mut current))?);
            page_wire_bytes = 0;
        }
        page_wire_bytes += wire_bytes;
        current.push(leaf);
    }
    if !current.is_empty() {
        pages.push(seal_page(current)?);
    }

    let summaries: Vec<PageSummary> = pages.iter().map(|page| page.summary.clone()).collect();
    let total_entries = summaries
        .iter()
        .fold(0u64, |total, page| total + u64::from(page.count));
    let total_bytes = summaries
        .iter()
        .fold(0u64, |total, page| total + page.total_bytes);
    let tree_root = compute_tree_root(&summaries);
    Ok(VersionTree {
        protocol_version: VERSION_TREE_PROTOCOL,
        tree_root,
        total_entries,
        total_bytes,
        pages,
    })
}

fn validate_tree_summary(tree: &VersionTree) -> Result<()> {
    ensure!(
        tree.protocol_version == VERSION_TREE_PROTOCOL,
        "UNSUPPORTED_PROTOCOL_VERSION"
    );
    ensure!(is_lower_hex_len(&tree.tree_root, 64), "INVALID_TREE_ROOT");

    let mut total_entries = 0u64;
    let mut total_bytes = 0u64;
    let mut previous_last: Option<&str> = None;
    let mut page_hashes = HashSet::with_capacity(tree.pages.len());
    for page in &tree.pages {
        let summary = &page.summary;
        ensure!(summary.count > 0, "PAGE_EMPTY");
        ensure!(
            summary.count as usize <= MAX_PAGE_ENTRIES,
            "PAGE_TOO_MANY_ENTRIES"
        );
        ensure!(
            is_lower_hex_len(&summary.page_hash, 64),
            "INVALID_PAGE_HASH"
        );
        ensure!(
            page_hashes.insert(summary.page_hash.as_str()),
            "DUPLICATE_PAGE_HASH"
        );
        validate_canonical_path(&summary.first_path).context("INVALID_PAGE_SUMMARY")?;
        validate_canonical_path(&summary.last_path).context("INVALID_PAGE_SUMMARY")?;
        if summary.count == 1 {
            ensure!(
                summary.first_path == summary.last_path,
                "PAGE_SUMMARY_MISMATCH"
            );
        } else {
            ensure!(
                summary.first_path.as_bytes() < summary.last_path.as_bytes(),
                "PAGE_SUMMARY_MISMATCH"
            );
        }
        if let Some(previous) = previous_last {
            ensure!(
                previous.as_bytes() < summary.first_path.as_bytes(),
                "PAGE_RANGE_OVERLAP"
            );
        }
        previous_last = Some(&summary.last_path);
        total_entries = total_entries
            .checked_add(u64::from(summary.count))
            .context("TREE_SIZE_OVERFLOW")?;
        total_bytes = total_bytes
            .checked_add(summary.total_bytes)
            .context("TREE_SIZE_OVERFLOW")?;
    }
    ensure!(
        tree.total_entries == total_entries,
        "TREE_TOTAL_ENTRIES_MISMATCH"
    );
    ensure!(tree.total_bytes == total_bytes, "TREE_TOTAL_BYTES_MISMATCH");
    let summaries: Vec<PageSummary> = tree.pages.iter().map(|page| page.summary.clone()).collect();
    ensure!(
        tree.tree_root == compute_tree_root(&summaries),
        "TREE_ROOT_MISMATCH"
    );
    Ok(())
}

fn check_page(page: &TreePage) -> Result<()> {
    let entries = &page.entries;
    ensure!(!entries.is_empty(), "PAGE_EMPTY");
    ensure!(entries.len() <= MAX_PAGE_ENTRIES, "PAGE_TOO_MANY_ENTRIES");
    let mut folded_paths = HashSet::with_capacity(entries.len());
    let mut previous_path: Option<&str> = None;
    let mut wire_bytes = 0usize;
    let mut total_bytes = 0u64;
    for leaf in entries {
        leaf.validate()?;
        if let Some(previous) = previous_path {
            ensure!(
                previous.as_bytes() < leaf.path.as_bytes(),
                "PAGE_ENTRIES_UNSORTED"
            );
        }
        ensure!(
            folded_paths.insert(leaf.path.to_lowercase()),
            "PATH_CASE_COLLISION"
        );
        wire_bytes = wire_bytes.saturating_add(entry_wire_bytes(leaf));
        ensure!(wire_bytes <= MAX_PAGE_BYTES, "PAGE_BYTES_EXCEEDED");
        total_bytes = total_bytes
            .checked_add(leaf.size)
            .context("PAGE_SIZE_OVERFLOW")?;
        previous_path = Some(&leaf.path);
    }

    let page_hash = compute_page_hash(entries)?;
    let summary = &page.summary;
    ensure!(summary.page_hash == page_hash, "PAGE_HASH_MISMATCH");
    let first = entries.first().context("PAGE_EMPTY")?;
    let last = entries.last().context("PAGE_EMPTY")?;
    let count = u32::try_from(entries.len()).context("PAGE_TOO_LARGE")?;
    ensure!(
        summary.first_path == first.path
            && summary.last_path == last.path
            && summary.count == count
            && summary.total_bytes == total_bytes,
        "PAGE_SUMMARY_MISMATCH"
    );
    Ok(())
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct LeafReplacement {
    pub path: String,
    pub old: FileLeaf,
    pub new: FileLeaf,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct LeafTombstone {
    pub path: String,
    pub old: FileLeaf,
    pub leaf_hash: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct ChangeSet {
    pub from_root: String,
    pub to_root: String,
    pub skipped_pages: usize,
    pub affected_pages: usize,
    pub additions: Vec<FileLeaf>,
    pub replacements: Vec<LeafReplacement>,
    pub tombstones: Vec<LeafTombstone>,
}

fn collect_affected_leaves<'a>(
    tree: &'a VersionTree,
    matched: &[bool],
) -> Result<Vec<&'a FileLeaf>> {
    let mut leaves = Vec::new();
    let mut folded_paths = HashSet::new();
    for (page, is_matched) in tree.pages.iter().zip(matched) {
        if *is_matched {
            continue;
        }
        check_page(page)?;
        for leaf in &page.entries {
            ensure!(
                folded_paths.insert(leaf.path.to_lowercase()),
                "PATH_CASE_COLLISION"
            );
        }
        leaves.extend(page.entries.iter());
    }
    Ok(leaves)
}

/// Diff two trees by skipping identical pages and merging only leaves from
/// affected pages. `affected_pages` is the number of changed page positions:
/// `max(old.pages.len(), new.pages.len()) - skipped_pages`.
pub fn diff_trees(old: &VersionTree, new: &VersionTree) -> Result<ChangeSet> {
    validate_tree_summary(old)?;
    validate_tree_summary(new)?;

    let new_by_hash: HashMap<&str, usize> = new
        .pages
        .iter()
        .enumerate()
        .map(|(index, page)| (page.summary.page_hash.as_str(), index))
        .collect();
    let mut old_matched = vec![false; old.pages.len()];
    let mut new_matched = vec![false; new.pages.len()];
    let mut min_new_index = 0usize;
    let mut skipped_pages = 0usize;
    for (old_index, page) in old.pages.iter().enumerate() {
        let Some(&new_index) = new_by_hash.get(page.summary.page_hash.as_str()) else {
            continue;
        };
        if new_index >= min_new_index && new.pages[new_index].summary == page.summary {
            old_matched[old_index] = true;
            new_matched[new_index] = true;
            min_new_index = new_index + 1;
            skipped_pages += 1;
        }
    }
    let affected_pages = old.pages.len().max(new.pages.len()) - skipped_pages;

    let old_leaves = collect_affected_leaves(old, &old_matched)?;
    let new_leaves = collect_affected_leaves(new, &new_matched)?;
    let mut additions = Vec::new();
    let mut replacements = Vec::new();
    let mut tombstones = Vec::new();
    let (mut old_index, mut new_index) = (0usize, 0usize);
    while old_index < old_leaves.len() && new_index < new_leaves.len() {
        let old_leaf = old_leaves[old_index];
        let new_leaf = new_leaves[new_index];
        match old_leaf.path.as_bytes().cmp(new_leaf.path.as_bytes()) {
            std::cmp::Ordering::Less => {
                tombstones.push(LeafTombstone {
                    path: old_leaf.path.clone(),
                    old: old_leaf.clone(),
                    leaf_hash: old_leaf.leaf_hash()?,
                });
                old_index += 1;
            }
            std::cmp::Ordering::Greater => {
                additions.push(new_leaf.clone());
                new_index += 1;
            }
            std::cmp::Ordering::Equal => {
                if old_leaf != new_leaf {
                    replacements.push(LeafReplacement {
                        path: new_leaf.path.clone(),
                        old: old_leaf.clone(),
                        new: new_leaf.clone(),
                    });
                }
                old_index += 1;
                new_index += 1;
            }
        }
    }
    for leaf in &old_leaves[old_index..] {
        tombstones.push(LeafTombstone {
            path: leaf.path.clone(),
            old: (*leaf).clone(),
            leaf_hash: leaf.leaf_hash()?,
        });
    }
    for leaf in &new_leaves[new_index..] {
        additions.push((*leaf).clone());
    }

    Ok(ChangeSet {
        from_root: old.tree_root.clone(),
        to_root: new.tree_root.clone(),
        skipped_pages,
        affected_pages,
        additions,
        replacements,
        tombstones,
    })
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct PageCursor {
    pub scope_digest: String,
    pub repo_id: String,
    pub tree_root: String,
    pub page_index: u32,
    pub range_start: String,
    pub expires_at_ms: i64,
    pub mac: String,
}

fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    const BLOCK_SIZE: usize = 64;
    let mut normalized_key = [0u8; BLOCK_SIZE];
    if key.len() > BLOCK_SIZE {
        let digest = Sha256::digest(key);
        normalized_key[..digest.len()].copy_from_slice(&digest);
    } else {
        normalized_key[..key.len()].copy_from_slice(key);
    }
    let mut inner_pad = [0x36u8; BLOCK_SIZE];
    let mut outer_pad = [0x5cu8; BLOCK_SIZE];
    for ((inner, outer), key_byte) in inner_pad
        .iter_mut()
        .zip(outer_pad.iter_mut())
        .zip(normalized_key)
    {
        *inner ^= key_byte;
        *outer ^= key_byte;
    }
    let mut inner = Sha256::new();
    inner.update(inner_pad);
    inner.update(message);
    let inner_digest = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(outer_pad);
    outer.update(inner_digest);
    let digest = outer.finalize();
    let mut mac = [0u8; 32];
    mac.copy_from_slice(&digest);
    mac
}

/// Canonical cursor MAC input:
/// `"tolfane:cursor:v3\0" || u64be(len(scope_digest)) || scope_digest ||
/// u64be(len(repo_id)) || repo_id || u64be(len(tree_root)) || tree_root ||
/// u32be(page_index) || u64be(len(range_start)) || range_start ||
/// i64be(expires_at_ms)`.
fn cursor_signing_message(cursor: &PageCursor) -> Vec<u8> {
    let mut message = Vec::with_capacity(
        CURSOR_HMAC_DOMAIN.len()
            + cursor.scope_digest.len()
            + cursor.repo_id.len()
            + cursor.tree_root.len()
            + cursor.range_start.len()
            + 36,
    );
    message.extend_from_slice(CURSOR_HMAC_DOMAIN);
    for field in [&cursor.scope_digest, &cursor.repo_id, &cursor.tree_root] {
        message.extend_from_slice(&(field.len() as u64).to_be_bytes());
        message.extend_from_slice(field.as_bytes());
    }
    message.extend_from_slice(&cursor.page_index.to_be_bytes());
    message.extend_from_slice(&(cursor.range_start.len() as u64).to_be_bytes());
    message.extend_from_slice(cursor.range_start.as_bytes());
    message.extend_from_slice(&cursor.expires_at_ms.to_be_bytes());
    message
}

impl PageCursor {
    /// Sign this cursor with standard HMAC-SHA256 and store lowercase hex.
    pub fn sign_cursor(&mut self, key: &[u8]) {
        let message = cursor_signing_message(self);
        self.mac = hex::encode(hmac_sha256(key, &message));
    }

    /// Verify MAC, capability binding and expiry (`now_ms < expires_at_ms`).
    pub fn verify_cursor(
        &self,
        key: &[u8],
        expected_scope: &str,
        expected_repo: &str,
        expected_root: &str,
        now_ms: i64,
    ) -> Result<()> {
        ensure!(is_lower_hex_len(&self.mac, 64), "CURSOR_MAC_INVALID");
        let actual_mac = hex::decode(&self.mac).context("CURSOR_MAC_INVALID")?;
        let expected_mac = hmac_sha256(key, &cursor_signing_message(self));
        ensure!(
            bool::from(actual_mac.as_slice().ct_eq(expected_mac.as_slice())),
            "CURSOR_MAC_INVALID"
        );
        ensure!(self.scope_digest == expected_scope, "CURSOR_SCOPE_MISMATCH");
        ensure!(self.repo_id == expected_repo, "CURSOR_REPO_MISMATCH");
        ensure!(self.tree_root == expected_root, "CURSOR_ROOT_MISMATCH");
        ensure!(now_ms < self.expires_at_ms, "CURSOR_EXPIRED");
        Ok(())
    }
}

/// Assemble and verify a complete page stream before publishing a tree.
#[derive(Debug)]
pub struct PageStreamAssembler {
    expected_tree_root: String,
    pages: Vec<TreePage>,
    seen_folded_paths: HashSet<String>,
    total_pages: Option<u32>,
}

impl PageStreamAssembler {
    pub fn new(expected_tree_root: impl AsRef<str>) -> Self {
        Self {
            expected_tree_root: expected_tree_root.as_ref().to_owned(),
            pages: Vec::new(),
            seen_folded_paths: HashSet::new(),
            total_pages: None,
        }
    }

    /// Accept the next sequential page. An exact `(page_index, page_hash)`
    /// retransmission is ignored and returns `Ok(false)`.
    pub fn push_page(&mut self, page_index: u32, page: TreePage, is_last: bool) -> Result<bool> {
        if let Some(existing) = self.pages.get(page_index as usize) {
            ensure!(
                existing.summary.page_hash == page.summary.page_hash,
                "PAGE_INDEX_CONFLICT"
            );
            return Ok(false);
        }
        if let Some(total_pages) = self.total_pages {
            ensure!(page_index < total_pages, "PAGE_AFTER_LAST");
        }
        let expected_index = u32::try_from(self.pages.len()).context("PAGE_SEQUENCE_OVERFLOW")?;
        if page_index != expected_index {
            if is_last && page_index > expected_index {
                bail!("PAGE_MISSING_BEFORE_LAST");
            }
            bail!("PAGE_OUT_OF_ORDER");
        }

        check_page(&page)?;
        if let Some(previous) = self.pages.last() {
            ensure!(
                previous.summary.last_path.as_bytes() < page.summary.first_path.as_bytes(),
                "PAGE_RANGE_OVERLAP"
            );
            for leaf in &page.entries {
                ensure!(
                    !self.seen_folded_paths.contains(&leaf.path.to_lowercase()),
                    "PATH_CASE_COLLISION"
                );
            }
        }

        if is_last {
            let total = page_index
                .checked_add(1)
                .context("PAGE_SEQUENCE_OVERFLOW")?;
            if let Some(declared) = self.total_pages {
                ensure!(total == declared, "PAGE_AFTER_LAST");
            } else {
                self.total_pages = Some(total);
            }
        }
        for leaf in &page.entries {
            self.seen_folded_paths.insert(leaf.path.to_lowercase());
        }
        self.pages.push(page);
        Ok(true)
    }

    /// Publish only after every page is contiguous, verified and matches the
    /// expected tree root. An empty stream is accepted only for the empty root.
    pub fn finalize(self) -> Result<VersionTree> {
        if self.pages.is_empty() {
            let tree_root = compute_tree_root(&[]);
            ensure!(self.expected_tree_root == tree_root, "TREE_ROOT_MISMATCH");
            return Ok(VersionTree {
                protocol_version: VERSION_TREE_PROTOCOL,
                tree_root,
                total_entries: 0,
                total_bytes: 0,
                pages: Vec::new(),
            });
        }
        let received_pages = u32::try_from(self.pages.len()).context("PAGE_SEQUENCE_OVERFLOW")?;
        ensure!(
            self.total_pages == Some(received_pages),
            "PAGE_STREAM_INCOMPLETE"
        );
        let summaries: Vec<PageSummary> =
            self.pages.iter().map(|page| page.summary.clone()).collect();
        let total_entries = summaries.iter().try_fold(0u64, |total, page| {
            total
                .checked_add(u64::from(page.count))
                .context("TREE_SIZE_OVERFLOW")
        })?;
        let total_bytes = summaries.iter().try_fold(0u64, |total, page| {
            total
                .checked_add(page.total_bytes)
                .context("TREE_SIZE_OVERFLOW")
        })?;
        let tree_root = compute_tree_root(&summaries);
        ensure!(tree_root == self.expected_tree_root, "TREE_ROOT_MISMATCH");
        Ok(VersionTree {
            protocol_version: VERSION_TREE_PROTOCOL,
            tree_root,
            total_entries,
            total_bytes,
            pages: self.pages,
        })
    }
}

// --- Protocol DTOs (phase-1 section 3) -------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct VersionRef {
    pub task: String,
    pub generation: u64,
    pub version: String,
    pub repository_set: Value,
    pub target_vector: Value,
    pub roots: Value,
    pub policy: Value,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct PageRequest {
    pub version: String,
    pub repo: String,
    pub root: String,
    pub subtree: Option<String>,
    pub opaque_cursor: Option<String>,
    pub byte_budget: u64,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct PageRange {
    pub first_path: String,
    pub last_path: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct PageResponse {
    pub version: String,
    pub root: String,
    pub page_index: u32,
    pub range: PageRange,
    pub page_hash: String,
    pub entries: Vec<FileLeaf>,
    pub next_cursor: Option<String>,
    pub is_last: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Proof {
    pub version: String,
    pub base_oid: String,
    pub owner_tree_oid: String,
    pub patch_digest: String,
    pub manifest_root: String,
    pub policy: Value,
}

#[cfg(test)]
#[rustfmt::skip]
mod tests {
    use super::*;
    use serde::de::DeserializeOwned;
    use serde_json::json;
    use std::fs;
    use std::path::Path;

    const GOLDEN_NOTES: [&str; 8] = [
        "Each leaves array is input order; build_version_tree sorts by UTF-8 path bytes.",
        "tree.page_summaries are the expected PageSummary list; page entries are the sorted leaves partitioned by those summaries.",
        "large_sharded_dir.after replaces matching paths in before.leaves with modifications.",
        "diff_trees.affected_pages = max(old.pages.len(), new.pages.len()) - skipped_pages.",
        "Leaf = domain || len32(path)||path || len32(mode)||mode || len32(blob_oid)||blob_oid || len32(oid_alg)||oid_alg || len32(raw_sha256)||raw_sha256 || len32(content_sha256)||content_sha256 || len32(visibility)||visibility || u64be(size); len32 is the UTF-8 byte length.",
        "Page = domain || u32be(count) || u64be(sum_size) || 64-byte lowercase hex leaf_hash values in order.",
        "Tree = domain || u32be(pages.len()) || u64be(total_entries) || u64be(total_bytes) || per page (len32(first_path)||first_path || len32(last_path)||last_path || u32be(count) || u64be(total_bytes) || 64-byte page_hash).",
        "PageCursor MAC = HMAC-SHA256(key, 'tolfane:cursor:v3\\0' || len64(scope_digest)||scope_digest || len64(repo_id)||repo_id || len64(tree_root)||tree_root || u32be(page_index) || len64(range_start)||range_start || i64be(expires_at_ms)), lowercase hex; valid iff now_ms < expires_at_ms.",
    ];

    fn h64(seed: &str) -> String { sha256_hex(seed.as_bytes()) }
    fn from_value<T: DeserializeOwned>(value: &Value) -> Result<T> { Ok(serde_json::from_value(value.clone())?) }

    fn leaf(path: &str, mode: &str, alg: &str, seed: &str, raw: &[u8], norm: &[u8], vis: &str) -> FileLeaf {
        let oid = h64(seed);
        FileLeaf { path: path.into(), mode: mode.into(), blob_oid: if alg == "sha1" { oid[..40].into() } else { oid }, oid_alg: alg.into(), raw_sha256: sha256_hex(raw), content_sha256: sha256_hex(norm), size: raw.len() as u64, visibility: vis.into() }
    }
    fn plain(path: &str, seed: &str, content: &[u8]) -> FileLeaf { leaf(path, "100644", "sha1", seed, content, content, "public") }
    fn bulk_leaf(i: usize) -> FileLeaf { let path = format!("bulk/{i:06}.txt"); plain(&path, &path, b"x") }

    fn large_leaf(i: usize, modified: bool) -> FileLeaf {
        let (blob, raw, content, size) = if modified { (0x100_0000 + i, 0x200_0000 + i, 0x300_0000 + i, 4096 + i) } else { (i + 1, 0x10_0000 + i, 0x20_0000 + i, 1024 + i) };
        FileLeaf { path: format!("large/file-{i:04}.dat"), mode: "100644".into(), blob_oid: format!("{:064x}", blob), oid_alg: "sha256".into(), raw_sha256: format!("{:064x}", raw), content_sha256: format!("{:064x}", content), size: size as u64, visibility: "public".into() }
    }
    fn large_base_leaves(count: usize) -> Vec<FileLeaf> { (0..count).map(|i| large_leaf(i, false)).collect() }
    fn apply_modifications(leaves: &mut [FileLeaf], modifications: &[FileLeaf]) {
        for modified in modifications { *leaves.iter_mut().find(|leaf| leaf.path == modified.path).expect("modified path exists") = modified.clone(); }
    }

    fn basic_leaves() -> Vec<FileLeaf> {
        vec![
            plain("src/lib.rs", "b:lib", b""),
            leaf("docs/文档 说明.md", "100644", "sha256", "b:doc", "中文内容\r\n".as_bytes(), "中文内容\n".as_bytes(), "public"),
            leaf("README.md", "100644", "sha1", "b:readme", b"# Tolfine\r\n\r\nv3\r\n", b"# Tolfine\n\nv3\n", "public"),
            leaf("private/secret.key", "100755", "sha1", "b:key", b"secret\n", b"secret\n", "private"),
            leaf("docs/with space.txt", "100644", "sha256", "b:space", b"space\n", b"space\n", "public"),
            leaf("docs/latest", "120000", "sha1", "b:link", b"../README.md", b"../README.md", "public"),
        ]
    }
    fn delete_before_leaves() -> Vec<FileLeaf> {
        vec![plain("src/keep.rs", "b:keep", b"keep\n"), plain("src/rebuild.rs", "b:rebuild-v1", b"v1\n"), plain("src/gone.rs", "b:gone", b"gone\n"), leaf("docs/guide.md", "100644", "sha256", "b:guide", b"guide\n", b"guide\n", "public")]
    }
    fn delete_after_leaves() -> Vec<FileLeaf> {
        vec![plain("src/added.rs", "b:added", b"added\n"), plain("src/rebuild.rs", "b:rebuild-v2", b"rebuilt content v2\n"), plain("src/keep.rs", "b:keep", b"keep\n"), leaf("docs/guide.md", "100644", "sha256", "b:guide", b"guide\n", b"guide\n", "public")]
    }
    fn page_from_entries(entries: Vec<FileLeaf>) -> TreePage {
        let page_hash = compute_page_hash(&entries).expect("valid page entries");
        TreePage { summary: summarize_page(&entries, page_hash).expect("non-empty page"), entries }
    }
    fn expect_push_err(assembler: &mut PageStreamAssembler, index: u32, page: TreePage, is_last: bool, code: &str) {
        let error = assembler.push_page(index, page, is_last).expect_err("page must be rejected");
        assert!(error.to_string().starts_with(code), "expected {code}, got {error}");
    }

    fn tree_record(leaves: &[FileLeaf]) -> Result<(VersionTree, Value)> {
        let tree = build_version_tree(leaves.to_vec())?;
        let record = json!({"protocol_version": tree.protocol_version, "tree_root": tree.tree_root, "total_entries": tree.total_entries, "total_bytes": tree.total_bytes, "page_summaries": tree.pages.iter().map(|p| p.summary.clone()).collect::<Vec<_>>()});
        Ok((tree, record))
    }
    fn invalid_cases_golden() -> Value {
        let mut oversized = plain("too/large.bin", "b:too-large", b"x"); oversized.size = MAX_LEAF_SIZE_BYTES + 1;
        let colliding = vec![plain("Src/A.rs", "b:upper", b"a\n"), plain("src/a.rs", "b:lower", b"a\n")];
        json!([
            {"name": "windows_reserved_device_name", "kind": "path", "path": "dir/CON.txt", "expected_error": "PATH_RESERVED_NAME"},
            {"name": "case_fold_collision", "kind": "build", "leaves": colliding, "expected_error": "PATH_CASE_COLLISION"},
            {"name": "parent_escape", "kind": "path", "path": "../escape", "expected_error": "PATH_DOT_SEGMENT"},
            {"name": "git_control_path", "kind": "path", "path": ".git/config", "expected_error": "PATH_GIT_CONTROL"},
            {"name": "leaf_over_64_mib", "kind": "leaf", "leaf": oversized, "expected_error": "LEAF_TOO_LARGE"}
        ])
    }
    fn signed_cursor(scope: &str, repo: &str, root: &str, page_index: u32, range_start: &str, expires_at_ms: i64, key: &str) -> PageCursor {
        let mut cursor = PageCursor { scope_digest: h64(scope), repo_id: repo.into(), tree_root: root.into(), page_index, range_start: range_start.into(), expires_at_ms, mac: String::new() };
        cursor.sign_cursor(key.as_bytes());
        cursor
    }
    fn cursor_vectors_golden(basic_root: &str, large_root: &str) -> Value {
        let first_key = "tolfine-version-tree-v3-golden-key";
        let first = signed_cursor("scope:task-1:generation:7", "repo-a", basic_root, 0, "README.md", 1_800_000_000_000, first_key);
        let second_key = "tolfine-version-tree-v3-golden-key-that-is-longer-than-the-64-byte-hmac-block"; assert!(second_key.len() > 64);
        let second = signed_cursor("scope:task-2:generation:99", "仓库/二", large_root, 5, "large/file-0123.dat", 1_900_000_000_000, second_key);
        json!([
            {"key_utf8": first_key, "cursor": first, "now_ms_valid": 1_700_000_000_000i64, "now_ms_expired": 1_800_000_000_000i64},
            {"key_utf8": second_key, "cursor": second, "now_ms_valid": 1_899_999_999_999i64, "now_ms_expired": 1_900_000_000_000i64}
        ])
    }
    fn build_golden() -> Result<Value> {
        let empty_leaves: Vec<FileLeaf> = Vec::new(); let (empty_tree, empty_json) = tree_record(&empty_leaves)?; assert!(empty_tree.pages.is_empty());
        let basic = basic_leaves(); let (basic_tree, basic_json) = tree_record(&basic)?;
        let (delete_before, delete_after) = (delete_before_leaves(), delete_after_leaves());
        let (delete_old, old_json) = tree_record(&delete_before)?; let (delete_new, new_json) = tree_record(&delete_after)?;
        let delete_diff = diff_trees(&delete_old, &delete_new)?;
        let large = large_base_leaves(2600); let (large_old, large_old_json) = tree_record(&large)?;
        let modifications: Vec<FileLeaf> = [3usize, 127, 380].into_iter().map(|i| large_leaf(i, true)).collect();
        let mut large_after = large.clone(); apply_modifications(&mut large_after, &modifications);
        let (large_new, large_new_json) = tree_record(&large_after)?; let large_diff = diff_trees(&large_old, &large_new)?;
        Ok(json!({
            "protocol_version": VERSION_TREE_PROTOCOL,
            "constants": {"version_tree_protocol": VERSION_TREE_PROTOCOL, "min_page_entries": MIN_PAGE_ENTRIES, "max_page_entries": MAX_PAGE_ENTRIES, "max_page_bytes": MAX_PAGE_BYTES, "max_leaf_size_bytes": MAX_LEAF_SIZE_BYTES, "path_anchor_mask": PATH_ANCHOR_MASK},
            "hash_domains": {"leaf": "tolfane:leaf:v3\0", "page": "tolfane:page:v3\0", "tree": "tolfane:tree:v3\0", "cursor_hmac": "tolfane:cursor:v3\0"},
            "notes": GOLDEN_NOTES,
            "cases": {
                "empty_tree": {"leaves": empty_leaves, "tree": empty_json},
                "basic_and_crlf": {"leaves": basic, "tree": basic_json},
                "delete_and_recreate": {"before": {"leaves": delete_before, "tree": old_json}, "after": {"leaves": delete_after, "tree": new_json}, "diff": delete_diff},
                "large_sharded_dir": {"before": {"leaves": large, "tree": large_old_json}, "modifications": modifications, "after": {"tree": large_new_json}, "diff": large_diff},
                "invalid_cases": invalid_cases_golden()
            },
            "cursor_vectors": cursor_vectors_golden(&basic_tree.tree_root, &large_new.tree_root)
        }))
    }
    fn canonical_golden_bytes(value: &Value) -> Result<Vec<u8>> { let mut bytes = serde_json::to_vec_pretty(value)?; bytes.push(b'\n'); Ok(bytes) }
    fn verify_invalid_case(case: &Value) {
        let expected = case["expected_error"].as_str().expect("expected_error");
        let error = match case["kind"].as_str().expect("kind") {
            "path" => validate_canonical_path(case["path"].as_str().expect("path")),
            "build" => build_version_tree(from_value(&case["leaves"]).expect("leaves")).map(|_| ()),
            "leaf" => from_value::<FileLeaf>(&case["leaf"]).expect("leaf").validate(),
            kind => panic!("unknown invalid case kind {kind}"),
        }.expect_err("invalid case must be rejected");
        assert!(error.to_string().starts_with(expected), "{}: expected {expected}, got {error}", case["name"]);
    }

    #[test]
    fn golden_version_tree_v3_file_matches_implementation() -> Result<()> {
        let expected = canonical_golden_bytes(&build_golden()?)?;
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../contracts/golden/version-tree-v3.json");
        let disk = fs::read(&path).with_context(|| format!("missing {}", path.display()))?;
        assert_eq!(disk, expected, "{} is out of sync", path.display());
        let g: Value = serde_json::from_slice(&disk)?; let c = &g["cases"];
        assert_eq!(g["protocol_version"], json!(VERSION_TREE_PROTOCOL));
        assert_eq!(g["constants"]["path_anchor_mask"], json!(PATH_ANCHOR_MASK));
        assert_eq!(c["empty_tree"]["tree"]["tree_root"], json!(compute_tree_root(&[])));
        let basic: Vec<FileLeaf> = from_value(&c["basic_and_crlf"]["leaves"])?;
        assert_eq!(c["basic_and_crlf"]["tree"]["tree_root"], json!(build_version_tree(basic.clone())?.tree_root));
        assert_eq!(c["basic_and_crlf"]["tree"]["page_summaries"].as_array().unwrap().len(), 1);
        assert!(basic.iter().any(|l| l.raw_sha256 != l.content_sha256) && basic.iter().any(|l| l.mode == "120000"));
        assert!(basic.iter().any(|l| l.oid_alg == "sha1") && basic.iter().any(|l| l.oid_alg == "sha256"));
        assert!(basic.iter().any(|l| l.path.contains(' ')) && basic.iter().any(|l| l.path.contains('文')));
        let d = &c["delete_and_recreate"];
        let (b, a): (Vec<FileLeaf>, Vec<FileLeaf>) = (from_value(&d["before"]["leaves"])?, from_value(&d["after"]["leaves"])?);
        let (bt, at) = (build_version_tree(b)?, build_version_tree(a)?); let diff: ChangeSet = from_value(&d["diff"])?;
        assert_eq!(diff, diff_trees(&bt, &at)?); assert_ne!(bt.tree_root, at.tree_root);
        assert_eq!((diff.additions.len(), diff.replacements.len(), diff.tombstones.len()), (1, 1, 1));
        assert_eq!((diff.replacements[0].path.as_str(), diff.tombstones[0].path.as_str()), ("src/rebuild.rs", "src/gone.rs"));
        let l = &c["large_sharded_dir"]; let lb: Vec<FileLeaf> = from_value(&l["before"]["leaves"])?; assert_eq!(lb.len(), 2600);
        let old = build_version_tree(lb.clone())?; let mods: Vec<FileLeaf> = from_value(&l["modifications"])?;
        let mut la = lb; apply_modifications(&mut la, &mods); let new = build_version_tree(la)?;
        let ld: ChangeSet = from_value(&l["diff"])?; assert_eq!(ld, diff_trees(&old, &new)?);
        let counts: Vec<u64> = l["before"]["tree"]["page_summaries"].as_array().unwrap().iter().map(|s| s["count"].as_u64().unwrap()).collect();
        assert_eq!(counts, [386, 493, 328, 621, 317, 455]);
        assert_eq!((ld.skipped_pages, ld.affected_pages, ld.replacements.len()), (5, 1, 3));
        assert!(ld.additions.is_empty() && ld.tombstones.is_empty());
        let unchanged = old.pages.iter().zip(&new.pages).filter(|(a, b)| a.summary.page_hash == b.summary.page_hash).count(); assert_eq!(unchanged, 5);
        let invalid = c["invalid_cases"].as_array().unwrap(); for case in invalid { verify_invalid_case(case); }
        let names: Vec<&str> = invalid.iter().map(|case| case["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["windows_reserved_device_name", "case_fold_collision", "parent_escape", "git_control_path", "leaf_over_64_mib"]);
        for v in g["cursor_vectors"].as_array().unwrap() {
            let key = v["key_utf8"].as_str().unwrap(); let mut cursor: PageCursor = from_value(&v["cursor"])?; let stored = cursor.mac.clone();
            cursor.sign_cursor(key.as_bytes()); assert_eq!(cursor.mac, stored);
            cursor.verify_cursor(key.as_bytes(), &cursor.scope_digest, &cursor.repo_id, &cursor.tree_root, v["now_ms_valid"].as_i64().unwrap())?;
            let err = cursor.verify_cursor(key.as_bytes(), &cursor.scope_digest, &cursor.repo_id, &cursor.tree_root, v["now_ms_expired"].as_i64().unwrap()).unwrap_err();
            assert!(err.to_string().starts_with("CURSOR_EXPIRED"));
        }
        Ok(())
    }

    #[test]
    fn canonical_path_rules_accept_safe_paths_and_reject_escapes() {
        for valid in ["README.md", "docs/with space.txt", "dir/文档 说明.md", ".gitignore", ".github/workflows/ci.yml", "a/b/c/d", "COM0", "LPT10.txt", "foo~bar.txt", "longprefix~1.txt", "notes~final.txt", "a~1~2.txt"] {
            validate_canonical_path(valid).unwrap_or_else(|e| panic!("{valid}: {e}"));
        }
        let too_long_segment = format!("dir/{}", "a".repeat(256));
        let total_1024 = format!("{}/{}/{}/{}/{}", "a".repeat(255), "b".repeat(255), "c".repeat(255), "d".repeat(253), "ee");
        let total_1025 = format!("{}/{}/{}/{}/{}", "a".repeat(255), "b".repeat(255), "c".repeat(255), "d".repeat(254), "ee");
        assert_eq!((total_1024.len(), total_1025.len()), (1024, 1025));
        validate_canonical_path(&total_1024).expect("1024-byte path is allowed");
        for (path, code) in [(too_long_segment.as_str(), "PATH_SEGMENT_TOO_LONG"), (total_1025.as_str(), "PATH_TOO_LONG")] {
            assert!(validate_canonical_path(path).unwrap_err().to_string().starts_with(code));
        }
        let groups: [(&[&str], &str); 8] = [
            (&[""], "PATH_EMPTY"),
            (&["a\0b", "a\\b", "C:file", "a/\x01b", "a/\x7fb"], "PATH_INVALID_CHARACTER"),
            (&["/leading", "trailing/", "a//b"], "PATH_NOT_CANONICAL"),
            (&[".", "..", "../escape", "a/../b"], "PATH_DOT_SEGMENT"),
            (&["trailing-space ", "dir/name."], "PATH_SEGMENT_SUFFIX"),
            (&[".git/config", "dir/.GIT", "git~1/file", "GIT~1"], "PATH_GIT_CONTROL"),
            (&["PROGRA~1", "dir/abc~1.txt"], "PATH_SHORT_NAME"),
            (&["dir/COM1", "dir/con.txt", "dir/CON.txt", "dir/NUL.tar.gz", "dir/LPT9.log"], "PATH_RESERVED_NAME"),
        ];
        for (paths, code) in groups {
            for path in paths { let error = validate_canonical_path(path).unwrap_err(); assert!(error.to_string().starts_with(code), "{path:?}: expected {code}, got {error}"); }
        }
    }

    #[test]
    fn leaf_validation_covers_fields_and_hash_is_stable() {
        let base = leaf("docs/file.txt", "100644", "sha1", "b:leaf", b"hello\r\n", b"hello\n", "public");
        let hash = base.leaf_hash().expect("leaf hash");
        let mut hasher = Sha256::new(); hasher.update(b"tolfane:leaf:v3\0");
        for field in [&base.path, &base.mode, &base.blob_oid, &base.oid_alg, &base.raw_sha256, &base.content_sha256, &base.visibility] {
            hasher.update((field.len() as u32).to_be_bytes()); hasher.update(field.as_bytes());
        }
        hasher.update(base.size.to_be_bytes()); assert_eq!(hash, hex::encode(hasher.finalize()));
        let mut max_size = base.clone(); max_size.size = MAX_LEAF_SIZE_BYTES; max_size.leaf_hash().expect("exactly 64 MiB is allowed");
        let reject = |mutate: fn(&mut FileLeaf), code: &str| {
            let mut invalid = base.clone(); mutate(&mut invalid); let error = invalid.leaf_hash().unwrap_err();
            assert!(error.to_string().starts_with(code), "expected {code}, got {error}");
        };
        reject(|l| l.mode = "100664".into(), "INVALID_FILE_MODE");
        reject(|l| l.oid_alg = "sha512".into(), "INVALID_OID_ALG");
        reject(|l| l.blob_oid = "A".repeat(40), "INVALID_BLOB_OID");
        reject(|l| l.oid_alg = "sha256".into(), "INVALID_BLOB_OID");
        reject(|l| { l.blob_oid.pop(); }, "INVALID_BLOB_OID");
        reject(|l| l.raw_sha256 = "0".repeat(63), "INVALID_RAW_SHA256");
        reject(|l| l.content_sha256 = "G".repeat(64), "INVALID_CONTENT_SHA256");
        reject(|l| l.size = MAX_LEAF_SIZE_BYTES + 1, "LEAF_TOO_LARGE");
        reject(|l| l.visibility = "internal".into(), "INVALID_VISIBILITY");
        let sha256_leaf = leaf("docs/sha256.txt", "100755", "sha256", "b:leaf-256", b"x", b"x", "private");
        assert_eq!(sha256_leaf.blob_oid.len(), 64); sha256_leaf.validate().expect("sha256 blob leaf");
    }

    #[test]
    fn builder_sorts_leaves_and_rejects_duplicates_and_case_folding() -> Result<()> {
        let empty = build_version_tree(Vec::new())?;
        assert!(empty.pages.is_empty()); assert_eq!((empty.total_entries, empty.total_bytes), (0, 0)); assert_eq!(empty.tree_root, compute_tree_root(&[]));
        let mut leaves = basic_leaves(); leaves.reverse(); let tree = build_version_tree(leaves)?; let entries = &tree.pages[0].entries;
        assert_eq!(entries.len(), 6); assert_eq!((entries[0].path.as_str(), entries[5].path.as_str()), ("README.md", "src/lib.rs"));
        assert!(entries.windows(2).all(|pair| pair[0].path.as_bytes() < pair[1].path.as_bytes()));
        assert_eq!(tree.total_bytes, entries.iter().map(|leaf| leaf.size).sum::<u64>()); assert_eq!(tree.pages[0].summary.page_hash.len(), 64);
        let duplicate = build_version_tree(vec![plain("src/a.rs", "a", b"x"), plain("src/a.rs", "a", b"x")]).unwrap_err();
        assert!(duplicate.to_string().starts_with("DUPLICATE_PATH"));
        for paths in [vec!["Src/A.rs", "src/a.rs"], vec!["Src/A.rs", "Src/M.rs", "src/a.rs"], vec!["Ä.txt", "ä.txt"]] {
            let leaves = paths.into_iter().map(|p| plain(p, p, b"x")).collect();
            assert!(build_version_tree(leaves).unwrap_err().to_string().starts_with("PATH_CASE_COLLISION"));
        }
        Ok(())
    }

    #[test]
    fn supports_one_hundred_thousand_and_two_hundred_thousand_paths() -> Result<()> {
        for count in [99_999usize, 100_000, 100_001, 200_000] {
            let leaves: Vec<FileLeaf> = (0..count).map(bulk_leaf).collect(); let expected_bytes: u64 = leaves.iter().map(|leaf| leaf.size).sum();
            let tree = build_version_tree(leaves)?;
            assert_eq!((tree.protocol_version, tree.total_entries, tree.total_bytes), (VERSION_TREE_PROTOCOL, count as u64, expected_bytes));
            assert!(is_lower_hex_len(&tree.tree_root, 64) && tree.pages.len() > 1);
            assert!(tree.pages.iter().all(|page| !page.entries.is_empty() && page.entries.len() <= MAX_PAGE_ENTRIES));
            assert_eq!(tree.pages.iter().map(|page| page.entries.len()).sum::<usize>(), count);
            assert_eq!(tree.pages[0].entries[0].path, "bulk/000000.txt");
            assert_eq!(tree.pages.last().unwrap().entries.last().unwrap().path, format!("bulk/{:06}.txt", count - 1));
            let summaries: Vec<PageSummary> = tree.pages.iter().map(|page| page.summary.clone()).collect();
            assert_eq!(tree.tree_root, compute_tree_root(&summaries));
        }
        Ok(())
    }

    #[test]
    fn page_boundaries_follow_caps_and_anchors() -> Result<()> {
        let leaves = large_base_leaves(2600); let tree = build_version_tree(leaves.clone())?;
        assert_eq!(tree.pages.iter().map(|page| page.entries.len()).collect::<Vec<_>>(), [386, 493, 328, 621, 317, 455]);
        let mut flattened = Vec::new();
        for (index, page) in tree.pages.iter().enumerate() {
            assert!(!page.entries.is_empty() && page.entries.len() <= MAX_PAGE_ENTRIES);
            assert!(page.entries.iter().map(entry_wire_bytes).sum::<usize>() <= MAX_PAGE_BYTES);
            assert_eq!(page.summary.count as usize, page.entries.len());
            assert_eq!(page.summary.first_path, page.entries.first().unwrap().path); assert_eq!(page.summary.last_path, page.entries.last().unwrap().path);
            if let Some(next) = tree.pages.get(index + 1) {
                assert!(page.entries.len() >= MIN_PAGE_ENTRIES);
                assert!(page.entries.len() == MAX_PAGE_ENTRIES || is_path_anchor(&next.entries[0].path));
            }
            flattened.extend(page.entries.iter().cloned());
        }
        let mut sorted = leaves; sorted.sort_by(|left, right| left.path.as_bytes().cmp(right.path.as_bytes())); assert_eq!(flattened, sorted);
        Ok(())
    }

    #[test]
    fn page_hash_encoding_matches_spec_and_rejects_empty_or_invalid_input() -> Result<()> {
        let mut second = bulk_leaf(1); second.size = 77; let entries = vec![bulk_leaf(0), second];
        let total_bytes: u64 = entries.iter().map(|leaf| leaf.size).sum();
        let mut hasher = Sha256::new(); hasher.update(b"tolfane:page:v3\0"); hasher.update((entries.len() as u32).to_be_bytes()); hasher.update(total_bytes.to_be_bytes());
        for leaf in &entries { hasher.update(leaf.leaf_hash()?.as_bytes()); }
        assert_eq!(compute_page_hash(&entries)?, hex::encode(hasher.finalize()));
        assert!(compute_page_hash(&[]).unwrap_err().to_string().starts_with("PAGE_EMPTY"));
        let mut invalid = entries; invalid[0].size = MAX_LEAF_SIZE_BYTES + 1; assert!(compute_page_hash(&invalid).is_err());
        Ok(())
    }

    #[test]
    fn thirty_path_incremental_diff_skips_most_pages() -> Result<()> {
        let base = large_base_leaves(2600); let old_tree = build_version_tree(base.clone())?; assert_eq!(old_tree.pages.len(), 6);
        let modifications: Vec<FileLeaf> = (0..30).map(|i| large_leaf(i, true)).collect();
        let mut new_leaves = base; apply_modifications(&mut new_leaves, &modifications); let new_tree = build_version_tree(new_leaves)?;
        let diff = diff_trees(&old_tree, &new_tree)?;
        assert_eq!((diff.skipped_pages, diff.affected_pages), (5, 1));
        assert!(diff.skipped_pages > diff.affected_pages && diff.skipped_pages * 4 >= old_tree.pages.len() * 3);
        assert_eq!((diff.replacements.len(), diff.additions.len(), diff.tombstones.len()), (30, 0, 0));
        assert!(diff.replacements.windows(2).all(|pair| pair[0].path.as_bytes() < pair[1].path.as_bytes()));
        assert!(diff.replacements.iter().all(|r| r.old != r.new));
        assert_eq!((diff.from_root.as_str(), diff.to_root.as_str()), (old_tree.tree_root.as_str(), new_tree.tree_root.as_str()));
        let unchanged = old_tree.pages.iter().zip(&new_tree.pages).filter(|(old, new)| old.summary.page_hash == new.summary.page_hash).count();
        assert_eq!(unchanged, 5); assert_ne!(old_tree.pages[0].summary.page_hash, new_tree.pages[0].summary.page_hash);
        Ok(())
    }

    #[test]
    fn diff_handles_empty_trees_additions_tombstones_and_identical_roots() -> Result<()> {
        let empty = build_version_tree(Vec::new())?; let basic = build_version_tree(basic_leaves())?;
        let same = diff_trees(&basic, &basic)?; assert_eq!((same.skipped_pages, same.affected_pages), (1, 0));
        assert!(same.additions.is_empty() && same.replacements.is_empty() && same.tombstones.is_empty());
        let added = diff_trees(&empty, &basic)?; assert_eq!((added.skipped_pages, added.affected_pages, added.additions.len()), (0, 1, 6));
        assert!(added.replacements.is_empty() && added.tombstones.is_empty());
        assert!(added.additions.windows(2).all(|pair| pair[0].path.as_bytes() < pair[1].path.as_bytes()));
        let removed = diff_trees(&basic, &empty)?; assert_eq!((removed.skipped_pages, removed.affected_pages, removed.tombstones.len()), (0, 1, 6));
        assert!(removed.additions.is_empty() && removed.replacements.is_empty());
        assert!(removed.tombstones.iter().all(|t| t.path == t.old.path && t.leaf_hash == t.old.leaf_hash().unwrap()));
        Ok(())
    }

    #[test]
    fn hmac_sha256_matches_rfc_4231_vectors() {
        let cases: [(&[u8], &[u8], &str); 3] = [
            (&[0x0b; 20], b"Hi There", "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"),
            (b"Jefe", b"what do ya want for nothing?", "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"),
            (&[0xaa; 131], b"Test Using Larger Than Block-Size Key - Hash Key First", "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"),
        ];
        for (key, message, expected) in cases { assert_eq!(hex::encode(hmac_sha256(key, message)), expected); }
    }

    #[test]
    fn cursor_verification_rejects_tamper_expiry_scope_repo_and_root_changes() -> Result<()> {
        let key = b"cursor-test-key";
        let mut cursor = signed_cursor("scope", "repo-1", &h64("tree-root"), 2, "src/main.rs", 2_000, "cursor-test-key");
        let expect = |c: &PageCursor, key: &[u8], scope: &str, repo: &str, root: &str, now: i64, code: &str| {
            let error = c.verify_cursor(key, scope, repo, root, now).unwrap_err();
            assert!(error.to_string().starts_with(code), "expected {code}, got {error}");
        };
        cursor.verify_cursor(key, &cursor.scope_digest, "repo-1", &cursor.tree_root, 1_999)?;
        expect(&cursor, key, &cursor.scope_digest, "repo-1", &cursor.tree_root, 2_000, "CURSOR_EXPIRED");
        expect(&cursor, key, "other", "repo-1", &cursor.tree_root, 1_000, "CURSOR_SCOPE_MISMATCH");
        expect(&cursor, key, &cursor.scope_digest, "repo-2", &cursor.tree_root, 1_000, "CURSOR_REPO_MISMATCH");
        expect(&cursor, key, &cursor.scope_digest, "repo-1", &h64("other-root"), 1_000, "CURSOR_ROOT_MISMATCH");
        expect(&cursor, b"wrong-key", &cursor.scope_digest, "repo-1", &cursor.tree_root, 1_000, "CURSOR_MAC_INVALID");
        let mut tampered = cursor.clone(); let replacement = if tampered.mac.starts_with('0') { "1" } else { "0" }; tampered.mac.replace_range(..1, replacement);
        expect(&tampered, key, &cursor.scope_digest, "repo-1", &cursor.tree_root, 1_000, "CURSOR_MAC_INVALID");
        let mut changed = cursor.clone(); changed.range_start = "src/other.rs".into();
        expect(&changed, key, &cursor.scope_digest, "repo-1", &cursor.tree_root, 1_000, "CURSOR_MAC_INVALID");
        let mut changed = cursor.clone(); changed.page_index += 1;
        expect(&changed, key, &cursor.scope_digest, "repo-1", &cursor.tree_root, 1_000, "CURSOR_MAC_INVALID");
        let mut changed = cursor.clone(); changed.mac = changed.mac.to_uppercase();
        expect(&changed, key, &cursor.scope_digest, "repo-1", &cursor.tree_root, 1_000, "CURSOR_MAC_INVALID");
        let mut changed = cursor.clone(); changed.expires_at_ms += 1;
        expect(&changed, key, &cursor.scope_digest, "repo-1", &cursor.tree_root, 1_000, "CURSOR_MAC_INVALID");
        cursor.sign_cursor(b"rotated-key"); cursor.verify_cursor(b"rotated-key", &cursor.scope_digest, "repo-1", &cursor.tree_root, 1_000)?;
        Ok(())
    }

    #[test]
    fn page_stream_assembler_accepts_ordered_stream_and_is_idempotent() -> Result<()> {
        let tree = build_version_tree(large_base_leaves(2600))?; let last = tree.pages.len() as u32 - 1;
        let mut assembler = PageStreamAssembler::new(tree.tree_root.clone());
        for (index, page) in tree.pages.iter().enumerate() {
            let page_index = index as u32;
            assert!(assembler.push_page(page_index, page.clone(), page_index == last)?);
            assert!(!assembler.push_page(page_index, page.clone(), page_index == last)?);
            if index > 0 { assert!(!assembler.push_page(page_index - 1, tree.pages[index - 1].clone(), false)?); }
        }
        assert!(!assembler.push_page(0, tree.pages[0].clone(), true)?); assert_eq!(assembler.finalize()?, tree);
        Ok(())
    }

    #[test]
    fn page_stream_assembler_rejects_tampering_conflicts_and_page_shape_errors() -> Result<()> {
        let tree = build_version_tree(large_base_leaves(2600))?; let (page0, page1) = (tree.pages[0].clone(), tree.pages[1].clone());
        let mut assembler = PageStreamAssembler::new(tree.tree_root.clone()); assert!(assembler.push_page(0, page0.clone(), false)?);
        let mut conflict = page1.clone(); conflict.summary.page_hash = "0".repeat(64); expect_push_err(&mut assembler, 0, conflict, false, "PAGE_INDEX_CONFLICT");
        let mut tampered = page1.clone(); tampered.summary.page_hash = h64("tampered");
        let mut fresh = PageStreamAssembler::new(tree.tree_root.clone()); assert!(fresh.push_page(0, page0.clone(), false)?); expect_push_err(&mut fresh, 1, tampered, false, "PAGE_HASH_MISMATCH");
        let mut tampered_entry = page1.clone(); tampered_entry.entries[0].size += 1;
        let mut fresh = PageStreamAssembler::new(tree.tree_root.clone()); assert!(fresh.push_page(0, page0.clone(), false)?);
        let error = fresh.push_page(1, tampered_entry, false).unwrap_err().to_string(); assert!(error.starts_with("PAGE_HASH_MISMATCH") || error.starts_with("PAGE_SUMMARY_MISMATCH"));
        let mut empty = page0.clone(); empty.entries.clear(); empty.summary.count = 0;
        expect_push_err(&mut PageStreamAssembler::new(tree.tree_root.clone()), 0, empty, false, "PAGE_EMPTY");
        let mut unsorted_entries = page0.entries.clone(); unsorted_entries.swap(0, 1);
        expect_push_err(&mut PageStreamAssembler::new(tree.tree_root.clone()), 0, page_from_entries(unsorted_entries), false, "PAGE_ENTRIES_UNSORTED");
        let too_many: Vec<FileLeaf> = (0..=MAX_PAGE_ENTRIES).map(bulk_leaf).collect();
        let too_many_page = TreePage { summary: PageSummary { first_path: too_many[0].path.clone(), last_path: too_many[MAX_PAGE_ENTRIES].path.clone(), count: MAX_PAGE_ENTRIES as u32 + 1, total_bytes: too_many.len() as u64, page_hash: h64("too-many") }, entries: too_many };
        expect_push_err(&mut PageStreamAssembler::new(tree.tree_root.clone()), 0, too_many_page, false, "PAGE_TOO_MANY_ENTRIES");
        let segment = "s".repeat(250);
        let oversized_entries: Vec<FileLeaf> = (0..1800).map(|i| plain(&format!("dir/{i:04}/{segment}/{segment}/{segment}/{segment}"), &format!("seed:{i}"), b"x")).collect();
        assert!(oversized_entries.len() <= MAX_PAGE_ENTRIES);
        expect_push_err(&mut PageStreamAssembler::new(tree.tree_root.clone()), 0, page_from_entries(oversized_entries), false, "PAGE_BYTES_EXCEEDED");
        let mut wrong_summary = page0.clone(); wrong_summary.summary.count += 1;
        expect_push_err(&mut PageStreamAssembler::new(tree.tree_root.clone()), 0, wrong_summary, false, "PAGE_SUMMARY_MISMATCH");
        Ok(())
    }

    #[test]
    fn page_stream_assembler_rejects_disorder_ranges_missing_and_truncation() -> Result<()> {
        let tree = build_version_tree(large_base_leaves(2600))?; let (page0, page1, page2) = (tree.pages[0].clone(), tree.pages[1].clone(), tree.pages[2].clone());
        let mut assembler = PageStreamAssembler::new(tree.tree_root.clone());
        expect_push_err(&mut assembler, 1, page1.clone(), true, "PAGE_MISSING_BEFORE_LAST"); expect_push_err(&mut assembler, 1, page1.clone(), false, "PAGE_OUT_OF_ORDER");
        assert!(assembler.push_page(0, page0.clone(), false)?);
        expect_push_err(&mut assembler, 2, page2.clone(), false, "PAGE_OUT_OF_ORDER"); expect_push_err(&mut assembler, 2, page2.clone(), true, "PAGE_MISSING_BEFORE_LAST");
        assert!(assembler.push_page(1, page1.clone(), false)?); assert!(assembler.finalize().unwrap_err().to_string().starts_with("PAGE_STREAM_INCOMPLETE"));
        let mut assembler = PageStreamAssembler::new(tree.tree_root.clone()); assert!(assembler.push_page(0, page0.clone(), true)?);
        assert!(assembler.finalize().unwrap_err().to_string().starts_with("TREE_ROOT_MISMATCH"));
        let mut assembler = PageStreamAssembler::new(tree.tree_root.clone()); assert!(assembler.push_page(0, page0.clone(), true)?);
        expect_push_err(&mut assembler, 1, page1.clone(), false, "PAGE_AFTER_LAST");
        let (leaf0, leaf1, leaf2) = (bulk_leaf(0), bulk_leaf(1), bulk_leaf(2));
        let mut assembler = PageStreamAssembler::new(h64("irrelevant")); assert!(assembler.push_page(0, page_from_entries(vec![leaf1.clone(), leaf2]), false)?);
        expect_push_err(&mut assembler, 1, page_from_entries(vec![leaf0.clone(), leaf1]), false, "PAGE_RANGE_OVERLAP");
        expect_push_err(&mut assembler, 1, page_from_entries(vec![leaf0]), false, "PAGE_RANGE_OVERLAP");
        let mut assembler = PageStreamAssembler::new(h64("irrelevant")); assert!(assembler.push_page(0, page_from_entries(vec![bulk_leaf(0)]), false)?);
        expect_push_err(&mut assembler, 1, page_from_entries(vec![bulk_leaf(0)]), false, "PAGE_RANGE_OVERLAP");
        let upper = page_from_entries(vec![plain("A/x.txt", "a", b"x")]); let lower = page_from_entries(vec![plain("a/x.txt", "a", b"x")]);
        let mut assembler = PageStreamAssembler::new(h64("irrelevant")); assert!(assembler.push_page(0, upper, false)?); expect_push_err(&mut assembler, 1, lower, false, "PATH_CASE_COLLISION");
        let empty_root = compute_tree_root(&[]); let empty = PageStreamAssembler::new(empty_root.clone()).finalize()?;
        assert!(empty.pages.is_empty() && empty.tree_root == empty_root);
        assert!(PageStreamAssembler::new(h64("wrong-root")).finalize().unwrap_err().to_string().starts_with("TREE_ROOT_MISMATCH"));
        let basic = build_version_tree(basic_leaves())?; let mut assembler = PageStreamAssembler::new(basic.tree_root.clone());
        assert!(assembler.push_page(0, basic.pages[0].clone(), false)?); assert!(assembler.finalize().unwrap_err().to_string().starts_with("PAGE_STREAM_INCOMPLETE"));
        let mut assembler = PageStreamAssembler::new(h64("wrong-root")); assert!(assembler.push_page(0, basic.pages[0].clone(), true)?);
        assert!(assembler.finalize().unwrap_err().to_string().starts_with("TREE_ROOT_MISMATCH"));
        Ok(())
    }

    #[test]
    fn protocol_dtos_round_trip_with_phase_one_fields() -> Result<()> {
        let leaf = bulk_leaf(0);
        let version_ref = VersionRef { task: "task-1".into(), generation: 3, version: "v-1".into(), repository_set: json!(["repo-a"]), target_vector: json!({"repo-a": "main"}), roots: json!({"repo-a": h64("root")}), policy: json!({"visibility": "private"}) };
        let request = PageRequest { version: "v-1".into(), repo: "repo-a".into(), root: h64("root"), subtree: Some("src".into()), opaque_cursor: Some("cursor".into()), byte_budget: MAX_PAGE_BYTES as u64 };
        let response = PageResponse { version: "v-1".into(), root: h64("root"), page_index: 0, range: PageRange { first_path: leaf.path.clone(), last_path: leaf.path.clone() }, page_hash: compute_page_hash(std::slice::from_ref(&leaf))?, entries: vec![leaf], next_cursor: None, is_last: true };
        let proof = Proof { version: "v-1".into(), base_oid: "a".repeat(40), owner_tree_oid: "b".repeat(40), patch_digest: h64("patch"), manifest_root: h64("manifest"), policy: json!({"mode": "ordinary"}) };
        let ref_value = serde_json::to_value(&version_ref)?; let request_value = serde_json::to_value(&request)?;
        let response_value = serde_json::to_value(&response)?; let proof_value = serde_json::to_value(&proof)?;
        for (value, fields) in [(&ref_value, &["task", "generation", "version", "repository_set", "target_vector", "roots", "policy"][..]), (&request_value, &["version", "repo", "root", "subtree", "opaque_cursor", "byte_budget"][..]), (&response_value, &["version", "root", "range", "page_hash", "entries", "next_cursor"][..]), (&proof_value, &["version", "base_oid", "owner_tree_oid", "patch_digest", "manifest_root", "policy"][..])] {
            for field in fields { assert!(value.get(*field).is_some(), "missing {field}"); }
        }
        assert_eq!(from_value::<VersionRef>(&ref_value)?, version_ref); assert_eq!(from_value::<PageRequest>(&request_value)?, request);
        assert_eq!(from_value::<PageResponse>(&response_value)?, response); assert_eq!(from_value::<Proof>(&proof_value)?, proof);
        Ok(())
    }
}
