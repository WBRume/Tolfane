"""Protocol V3 version tree, sharded pages, cursors and page-stream assembly.

This module is the byte-for-byte Python counterpart of
``crates/workspace-core/src/version_tree.rs`` and is pinned by
``contracts/golden/version-tree-v3.json``.
"""

from __future__ import annotations

import hashlib
import hmac
import struct

VERSION_TREE_PROTOCOL = 3
MIN_PAGE_ENTRIES = 256
MAX_PAGE_ENTRIES = 2048
MAX_PAGE_BYTES = 2 * 1024 * 1024
MAX_LEAF_SIZE_BYTES = 64 * 1024 * 1024
PATH_ANCHOR_MASK = 0x03FF

LEAF_HASH_DOMAIN = b"tolfane:leaf:v3\0"
PAGE_HASH_DOMAIN = b"tolfane:page:v3\0"
TREE_HASH_DOMAIN = b"tolfane:tree:v3\0"
CURSOR_HMAC_DOMAIN = b"tolfane:cursor:v3\0"

_U64_MAX = (1 << 64) - 1
_LEAF_FIELDS = (
    "path",
    "mode",
    "blob_oid",
    "oid_alg",
    "raw_sha256",
    "content_sha256",
    "visibility",
)
_HEX = frozenset("0123456789abcdef")


def _fail(code: str, detail: str | None = None) -> None:
    raise ValueError(code if detail is None else f"{code}: {detail}")


def _u32(value: int) -> bytes:
    return struct.pack(">I", value)


def _u64(value: int) -> bytes:
    return struct.pack(">Q", value)


def _i64(value: int) -> bytes:
    return struct.pack(">q", value)


def _len_prefixed(value: str) -> bytes:
    raw = value.encode("utf-8")
    return _u32(len(raw)) + raw


def _is_lower_hex_len(value: object, length: int) -> bool:
    return isinstance(value, str) and len(value) == length and all(ch in _HEX for ch in value)


def _checked_add_u64(total: int, value: int, code: str) -> int:
    result = total + value
    if result > _U64_MAX:
        _fail(code)
    return result


def _is_windows_short_name(segment: str) -> bool:
    if "~" not in segment:
        return False
    prefix, rest = segment.split("~", 1)
    if not prefix or len(prefix.encode("utf-8")) > 6:
        return False
    if not all(ch.isascii() and (ch.isalnum() or ch in "_.-") for ch in prefix):
        return False
    digits = 0
    for ch in rest:
        if "0" <= ch <= "9":
            digits += 1
        else:
            break
    if digits == 0:
        return False
    tail = rest[digits:]
    return tail == "" or tail.startswith(".")


def _is_windows_reserved_name(segment: str) -> bool:
    base = segment.split(".", 1)[0].encode("utf-8").upper()
    if base in {b"CON", b"PRN", b"AUX", b"NUL"}:
        return True
    return len(base) == 4 and base.startswith((b"COM", b"LPT")) and 49 <= base[3] <= 57


def validate_canonical_path(path: str) -> None:
    """Validate a canonical repository-relative path shared by every platform."""
    if not isinstance(path, str) or not path:
        _fail("PATH_EMPTY")
    raw = path.encode("utf-8")
    if len(raw) > 1024:
        _fail("PATH_TOO_LONG")
    if any(byte in (0x5C, 0x3A) or byte < 0x20 or byte == 0x7F for byte in raw):
        _fail("PATH_INVALID_CHARACTER")
    if path.startswith("/") or path.endswith("/") or "//" in path:
        _fail("PATH_NOT_CANONICAL")
    for segment in path.split("/"):
        if not segment:
            _fail("PATH_NOT_CANONICAL")
        encoded = segment.encode("utf-8")
        if len(encoded) > 255:
            _fail("PATH_SEGMENT_TOO_LONG")
        if segment in {".", ".."}:
            _fail("PATH_DOT_SEGMENT")
        if segment.endswith((" ", ".")):
            _fail("PATH_SEGMENT_SUFFIX")
        if encoded.lower() in {b".git", b"git~1"}:
            _fail("PATH_GIT_CONTROL")
        if _is_windows_short_name(segment):
            _fail("PATH_SHORT_NAME")
        if _is_windows_reserved_name(segment):
            _fail("PATH_RESERVED_NAME")


def _validate_leaf(leaf: dict) -> None:
    if not isinstance(leaf, dict):
        _fail("INVALID_LEAF")
    validate_canonical_path(leaf.get("path"))
    mode = leaf.get("mode")
    if mode not in {"100644", "100755", "120000"}:
        _fail("INVALID_FILE_MODE")
    alg = leaf.get("oid_alg")
    if alg == "sha1":
        if not _is_lower_hex_len(leaf.get("blob_oid"), 40):
            _fail("INVALID_BLOB_OID")
    elif alg == "sha256":
        if not _is_lower_hex_len(leaf.get("blob_oid"), 64):
            _fail("INVALID_BLOB_OID")
    else:
        _fail("INVALID_OID_ALG")
    if not _is_lower_hex_len(leaf.get("raw_sha256"), 64):
        _fail("INVALID_RAW_SHA256")
    if not _is_lower_hex_len(leaf.get("content_sha256"), 64):
        _fail("INVALID_CONTENT_SHA256")
    size = leaf.get("size")
    if isinstance(size, bool) or not isinstance(size, int) or not 0 <= size <= MAX_LEAF_SIZE_BYTES:
        _fail("LEAF_TOO_LARGE")
    if leaf.get("visibility") not in {"public", "private"}:
        _fail("INVALID_VISIBILITY")


def _canonical_leaf(leaf: dict) -> dict:
    return {key: leaf[key] for key in (*_LEAF_FIELDS, "size")}


def _encoded_hash(leaf: dict) -> str:
    hasher = hashlib.sha256()
    hasher.update(LEAF_HASH_DOMAIN)
    for key in _LEAF_FIELDS:
        hasher.update(_len_prefixed(leaf[key]))
    hasher.update(_u64(leaf["size"]))
    return hasher.hexdigest()


def leaf_hash(leaf: dict) -> str:
    """SHA-256 of the canonical leaf encoding, as 64 lowercase hex bytes."""
    _validate_leaf(leaf)
    return _encoded_hash(leaf)


def entry_wire_bytes(leaf: dict) -> int:
    return len(leaf["path"].encode("utf-8")) + 220


def is_path_anchor(path: str) -> bool:
    digest = hashlib.sha256(path.encode("utf-8")).digest()
    return ((digest[0] << 8) | digest[1]) & PATH_ANCHOR_MASK == 0


def compute_page_hash(entries: list[dict]) -> str:
    if not entries:
        _fail("PAGE_EMPTY")
    count = len(entries)
    if count > 0xFFFFFFFF:
        _fail("PAGE_TOO_LARGE")
    total_bytes = 0
    hashes = []
    for leaf in entries:
        _validate_leaf(leaf)
        total_bytes = _checked_add_u64(total_bytes, leaf["size"], "PAGE_SIZE_OVERFLOW")
        hashes.append(_encoded_hash(leaf))
    hasher = hashlib.sha256()
    hasher.update(PAGE_HASH_DOMAIN)
    hasher.update(_u32(count))
    hasher.update(_u64(total_bytes))
    for value in hashes:
        hasher.update(value.encode("ascii"))
    return hasher.hexdigest()


def _summarize_page(entries: list[dict], page_hash: str) -> dict:
    if not entries:
        _fail("PAGE_EMPTY")
    count = len(entries)
    if count > 0xFFFFFFFF:
        _fail("PAGE_TOO_LARGE")
    total_bytes = 0
    for leaf in entries:
        total_bytes = _checked_add_u64(total_bytes, leaf["size"], "PAGE_SIZE_OVERFLOW")
    return {
        "first_path": entries[0]["path"],
        "last_path": entries[-1]["path"],
        "count": count,
        "total_bytes": total_bytes,
        "page_hash": page_hash,
    }


def _seal_page(entries: list[dict]) -> dict:
    page_hash = compute_page_hash(entries)
    summary = _summarize_page(entries, page_hash)
    return {"summary": summary, "entries": entries}


def compute_tree_root(summaries: list[dict]) -> str:
    total_entries = 0
    total_bytes = 0
    for page in summaries:
        total_entries = (total_entries + int(page["count"])) & _U64_MAX
        total_bytes = (total_bytes + int(page["total_bytes"])) & _U64_MAX
    hasher = hashlib.sha256()
    hasher.update(TREE_HASH_DOMAIN)
    hasher.update(_u32(len(summaries) & 0xFFFFFFFF))
    hasher.update(_u64(total_entries))
    hasher.update(_u64(total_bytes))
    for page in summaries:
        hasher.update(_len_prefixed(page["first_path"]))
        hasher.update(_len_prefixed(page["last_path"]))
        hasher.update(_u32(page["count"]))
        hasher.update(_u64(page["total_bytes"]))
        hasher.update(page["page_hash"].encode("ascii"))
    return hasher.hexdigest()


def build_version_tree(leaves: list[dict]) -> dict:
    """Build a V3 version tree with content-defined, Prolly-style boundaries."""
    for leaf in leaves:
        _validate_leaf(leaf)
    canonical = [_canonical_leaf(leaf) for leaf in leaves]
    canonical.sort(key=lambda leaf: leaf["path"].encode("utf-8"))

    folded_paths: set[str] = set()
    previous_path: str | None = None
    for leaf in canonical:
        path = leaf["path"]
        if previous_path == path:
            _fail("DUPLICATE_PATH")
        lowered = path.lower()
        if lowered in folded_paths:
            _fail("PATH_CASE_COLLISION")
        folded_paths.add(lowered)
        previous_path = path

    pages: list[dict] = []
    current: list[dict] = []
    page_wire_bytes = 0
    for leaf in canonical:
        wire_bytes = entry_wire_bytes(leaf)
        should_seal = bool(current) and (
            len(current) >= MAX_PAGE_ENTRIES
            or page_wire_bytes + wire_bytes > MAX_PAGE_BYTES
            or (len(current) >= MIN_PAGE_ENTRIES and is_path_anchor(leaf["path"]))
        )
        if should_seal:
            pages.append(_seal_page(current))
            current = []
            page_wire_bytes = 0
        page_wire_bytes += wire_bytes
        current.append(leaf)
    if current:
        pages.append(_seal_page(current))

    summaries = [page["summary"] for page in pages]
    total_entries = sum(summary["count"] for summary in summaries)
    total_bytes = sum(summary["total_bytes"] for summary in summaries)
    tree_root = compute_tree_root(summaries)
    return {
        "protocol_version": VERSION_TREE_PROTOCOL,
        "tree_root": tree_root,
        "total_entries": total_entries,
        "total_bytes": total_bytes,
        "pages": pages,
    }


def _validate_page_summary(summary, page_hashes: set[str], previous_last: str | None) -> tuple[int, int, str]:
    if not isinstance(summary, dict):
        _fail("INVALID_PAGE_SUMMARY")
    count = summary.get("count")
    if not isinstance(count, int) or count <= 0:
        _fail("PAGE_EMPTY")
    if count > MAX_PAGE_ENTRIES:
        _fail("PAGE_TOO_MANY_ENTRIES")
    page_hash = summary.get("page_hash")
    if not _is_lower_hex_len(page_hash, 64):
        _fail("INVALID_PAGE_HASH")
    if page_hash in page_hashes:
        _fail("DUPLICATE_PAGE_HASH")
    page_hashes.add(page_hash)
    first_path = summary.get("first_path")
    last_path = summary.get("last_path")
    try:
        validate_canonical_path(first_path)
        validate_canonical_path(last_path)
    except ValueError as exc:
        _fail("INVALID_PAGE_SUMMARY", str(exc))
    first = first_path.encode("utf-8")
    last = last_path.encode("utf-8")
    if count == 1:
        if first_path != last_path:
            _fail("PAGE_SUMMARY_MISMATCH")
    elif not first < last:
        _fail("PAGE_SUMMARY_MISMATCH")
    if previous_last is not None and not previous_last.encode("utf-8") < first:
        _fail("PAGE_RANGE_OVERLAP")
    page_bytes = summary.get("total_bytes")
    if isinstance(page_bytes, bool) or not isinstance(page_bytes, int) or page_bytes < 0:
        _fail("TREE_SIZE_OVERFLOW")
    return count, page_bytes, last_path


def validate_tree_summary(tree: dict) -> None:
    if tree.get("protocol_version") != VERSION_TREE_PROTOCOL:
        _fail("UNSUPPORTED_PROTOCOL_VERSION")
    if not _is_lower_hex_len(tree.get("tree_root"), 64):
        _fail("INVALID_TREE_ROOT")
    total_entries = 0
    total_bytes = 0
    previous_last: str | None = None
    page_hashes: set[str] = set()
    pages = tree.get("pages") or []
    for page in pages:
        summary = page.get("summary") if isinstance(page, dict) else None
        count, page_bytes, previous_last = _validate_page_summary(summary, page_hashes, previous_last)
        total_entries = _checked_add_u64(total_entries, count, "TREE_SIZE_OVERFLOW")
        total_bytes = _checked_add_u64(total_bytes, page_bytes, "TREE_SIZE_OVERFLOW")
    if tree.get("total_entries") != total_entries:
        _fail("TREE_TOTAL_ENTRIES_MISMATCH")
    if tree.get("total_bytes") != total_bytes:
        _fail("TREE_TOTAL_BYTES_MISMATCH")
    summaries = [page["summary"] for page in pages]
    if tree.get("tree_root") != compute_tree_root(summaries):
        _fail("TREE_ROOT_MISMATCH")


def _check_page(page: dict) -> None:
    if not isinstance(page, dict):
        _fail("PAGE_EMPTY")
    entries = page.get("entries")
    summary = page.get("summary")
    if not isinstance(entries, list) or not entries:
        _fail("PAGE_EMPTY")
    if len(entries) > MAX_PAGE_ENTRIES:
        _fail("PAGE_TOO_MANY_ENTRIES")
    if not isinstance(summary, dict):
        _fail("PAGE_SUMMARY_MISMATCH")
    folded_paths: set[str] = set()
    previous_path: bytes | None = None
    wire_bytes = 0
    total_bytes = 0
    for leaf in entries:
        _validate_leaf(leaf)
        path_bytes = leaf["path"].encode("utf-8")
        if previous_path is not None and not previous_path < path_bytes:
            _fail("PAGE_ENTRIES_UNSORTED")
        lowered = leaf["path"].lower()
        if lowered in folded_paths:
            _fail("PATH_CASE_COLLISION")
        folded_paths.add(lowered)
        wire_bytes = min(wire_bytes + entry_wire_bytes(leaf), _U64_MAX)
        if wire_bytes > MAX_PAGE_BYTES:
            _fail("PAGE_BYTES_EXCEEDED")
        total_bytes = _checked_add_u64(total_bytes, leaf["size"], "PAGE_SIZE_OVERFLOW")
        previous_path = path_bytes
    page_hash = compute_page_hash(entries)
    if summary.get("page_hash") != page_hash:
        _fail("PAGE_HASH_MISMATCH")
    if (
        summary.get("first_path") != entries[0]["path"]
        or summary.get("last_path") != entries[-1]["path"]
        or summary.get("count") != len(entries)
        or summary.get("total_bytes") != total_bytes
    ):
        _fail("PAGE_SUMMARY_MISMATCH")


def _collect_affected_leaves(tree: dict, matched: list[bool]) -> list[dict]:
    leaves: list[dict] = []
    folded_paths: set[str] = set()
    for page, is_matched in zip(tree["pages"], matched, strict=True):
        if is_matched:
            continue
        _check_page(page)
        for leaf in page["entries"]:
            lowered = leaf["path"].lower()
            if lowered in folded_paths:
                _fail("PATH_CASE_COLLISION")
            folded_paths.add(lowered)
        leaves.extend(_canonical_leaf(leaf) for leaf in page["entries"])
    return leaves


def diff_trees(old_tree: dict, new_tree: dict) -> dict:
    """Diff two trees by skipping identical pages and merging affected leaves."""
    validate_tree_summary(old_tree)
    validate_tree_summary(new_tree)
    new_by_hash = {page["summary"]["page_hash"]: index for index, page in enumerate(new_tree["pages"])}
    old_matched = [False] * len(old_tree["pages"])
    new_matched = [False] * len(new_tree["pages"])
    min_new_index = 0
    skipped_pages = 0
    for old_index, page in enumerate(old_tree["pages"]):
        new_index = new_by_hash.get(page["summary"]["page_hash"])
        if new_index is None:
            continue
        if new_index >= min_new_index and new_tree["pages"][new_index]["summary"] == page["summary"]:
            old_matched[old_index] = True
            new_matched[new_index] = True
            min_new_index = new_index + 1
            skipped_pages += 1
    affected_pages = max(len(old_tree["pages"]), len(new_tree["pages"])) - skipped_pages
    old_leaves = _collect_affected_leaves(old_tree, old_matched)
    new_leaves = _collect_affected_leaves(new_tree, new_matched)
    additions: list[dict] = []
    replacements: list[dict] = []
    tombstones: list[dict] = []
    old_index = 0
    new_index = 0
    while old_index < len(old_leaves) and new_index < len(new_leaves):
        old_leaf = old_leaves[old_index]
        new_leaf = new_leaves[new_index]
        old_bytes = old_leaf["path"].encode("utf-8")
        new_bytes = new_leaf["path"].encode("utf-8")
        if old_bytes < new_bytes:
            tombstones.append({"path": old_leaf["path"], "old": old_leaf, "leaf_hash": leaf_hash(old_leaf)})
            old_index += 1
        elif old_bytes > new_bytes:
            additions.append(new_leaf)
            new_index += 1
        else:
            if old_leaf != new_leaf:
                replacements.append({"path": new_leaf["path"], "old": old_leaf, "new": new_leaf})
            old_index += 1
            new_index += 1
    for leaf in old_leaves[old_index:]:
        tombstones.append({"path": leaf["path"], "old": leaf, "leaf_hash": leaf_hash(leaf)})
    for leaf in new_leaves[new_index:]:
        additions.append(leaf)
    return {
        "from_root": old_tree["tree_root"],
        "to_root": new_tree["tree_root"],
        "skipped_pages": skipped_pages,
        "affected_pages": affected_pages,
        "additions": additions,
        "replacements": replacements,
        "tombstones": tombstones,
    }


def _cursor_key_bytes(key) -> bytes:
    return key.encode("utf-8") if isinstance(key, str) else bytes(key)


def _cursor_message(cursor: dict) -> bytes:
    message = bytearray(CURSOR_HMAC_DOMAIN)
    for field in ("scope_digest", "repo_id", "tree_root"):
        value = cursor[field].encode("utf-8")
        message.extend(_u64(len(value)))
        message.extend(value)
    message.extend(_u32(int(cursor["page_index"]) & 0xFFFFFFFF))
    range_start = cursor["range_start"].encode("utf-8")
    message.extend(_u64(len(range_start)))
    message.extend(range_start)
    message.extend(_i64(int(cursor["expires_at_ms"])))
    return bytes(message)


def _cursor_mac(cursor: dict, key) -> str:
    return hmac.new(_cursor_key_bytes(key), _cursor_message(cursor), hashlib.sha256).hexdigest()


def sign_cursor(cursor: dict, key) -> dict:
    """Sign ``cursor`` in place with standard HMAC-SHA256 and return it."""
    cursor["mac"] = _cursor_mac(cursor, key)
    return cursor


def verify_cursor(
    cursor: dict,
    key,
    expected_scope: str,
    expected_repo: str,
    expected_root: str,
    now_ms: int,
) -> None:
    """Verify MAC, capability binding and expiry (``now_ms < expires_at_ms``)."""
    if not isinstance(cursor, dict):
        _fail("CURSOR_MAC_INVALID")
    mac = cursor.get("mac")
    if not _is_lower_hex_len(mac, 64):
        _fail("CURSOR_MAC_INVALID")
    try:
        expected = _cursor_mac(cursor, key)
    except (KeyError, TypeError, ValueError, AttributeError, OverflowError, struct.error):
        _fail("CURSOR_MAC_INVALID")
    if not hmac.compare_digest(mac, expected):
        _fail("CURSOR_MAC_INVALID")
    if cursor.get("scope_digest") != expected_scope:
        _fail("CURSOR_SCOPE_MISMATCH")
    if cursor.get("repo_id") != expected_repo:
        _fail("CURSOR_REPO_MISMATCH")
    if cursor.get("tree_root") != expected_root:
        _fail("CURSOR_ROOT_MISMATCH")
    if not int(now_ms) < int(cursor.get("expires_at_ms")):
        _fail("CURSOR_EXPIRED")


class PageStreamAssembler:
    """Assemble and verify a complete page stream before publishing a tree."""

    def __init__(self, expected_tree_root: str):
        self.expected_tree_root = expected_tree_root
        self.pages: list[dict] = []
        self._seen_folded_paths: set[str] = set()
        self._total_pages: int | None = None

    def _check_new_page(self, page_index: int, page: dict, is_last: bool) -> None:
        if self._total_pages is not None and page_index >= self._total_pages:
            _fail("PAGE_AFTER_LAST")
        expected_index = len(self.pages)
        if page_index != expected_index:
            if is_last and page_index > expected_index:
                _fail("PAGE_MISSING_BEFORE_LAST")
            _fail("PAGE_OUT_OF_ORDER")
        _check_page(page)
        self._check_page_position(page)
        self._check_last(page_index, is_last)

    def _check_page_position(self, page: dict) -> None:
        if not self.pages:
            return
        previous_last = self.pages[-1]["summary"]["last_path"].encode("utf-8")
        if not previous_last < page["summary"]["first_path"].encode("utf-8"):
            _fail("PAGE_RANGE_OVERLAP")
        for leaf in page["entries"]:
            if leaf["path"].lower() in self._seen_folded_paths:
                _fail("PATH_CASE_COLLISION")

    def _check_last(self, page_index: int, is_last: bool) -> None:
        if not is_last:
            return
        total = page_index + 1
        if total > 0xFFFFFFFF:
            _fail("PAGE_SEQUENCE_OVERFLOW")
        if self._total_pages is not None:
            if total != self._total_pages:
                _fail("PAGE_AFTER_LAST")
        else:
            self._total_pages = total

    def push_page(self, page_index: int, page: dict, is_last: bool = False) -> bool:
        if not isinstance(page_index, int) or isinstance(page_index, bool) or page_index < 0:
            _fail("PAGE_OUT_OF_ORDER")
        if page_index < len(self.pages):
            existing = self.pages[page_index]
            if existing["summary"]["page_hash"] != page["summary"]["page_hash"]:
                _fail("PAGE_INDEX_CONFLICT")
            return False
        self._check_new_page(page_index, page, is_last)
        for leaf in page["entries"]:
            self._seen_folded_paths.add(leaf["path"].lower())
        self.pages.append(page)
        return True

    def finalize(self) -> dict:
        if not self.pages:
            tree_root = compute_tree_root([])
            if self.expected_tree_root != tree_root:
                _fail("TREE_ROOT_MISMATCH")
            return {
                "protocol_version": VERSION_TREE_PROTOCOL,
                "tree_root": tree_root,
                "total_entries": 0,
                "total_bytes": 0,
                "pages": [],
            }
        received = len(self.pages)
        if self._total_pages != received:
            _fail("PAGE_STREAM_INCOMPLETE")
        summaries = [page["summary"] for page in self.pages]
        total_entries = 0
        total_bytes = 0
        for summary in summaries:
            total_entries = _checked_add_u64(total_entries, summary["count"], "TREE_SIZE_OVERFLOW")
            total_bytes = _checked_add_u64(total_bytes, summary["total_bytes"], "TREE_SIZE_OVERFLOW")
        tree_root = compute_tree_root(summaries)
        if tree_root != self.expected_tree_root:
            _fail("TREE_ROOT_MISMATCH")
        return {
            "protocol_version": VERSION_TREE_PROTOCOL,
            "tree_root": tree_root,
            "total_entries": total_entries,
            "total_bytes": total_bytes,
            "pages": self.pages,
        }


def leaves_from_repo_files(files: list[dict]) -> list[dict]:
    """Adapt control-plane manifest files into canonical V3 leaves.

    Full real fields are preserved; older entries missing ``blob_oid``,
    ``oid_alg`` or ``visibility`` receive deterministic canonical defaults.
    """
    leaves: list[dict] = []
    for item in files or []:
        if not isinstance(item, dict):
            _fail("INVALID_LEAF")
        sha256 = item.get("sha256")
        content = item.get("content_sha256") or sha256
        raw = item.get("raw_sha256") or sha256 or content
        blob_oid = item.get("blob_oid")
        oid_alg = item.get("oid_alg")
        if blob_oid is None:
            blob_oid = sha256 or content or ""
        if oid_alg is None:
            oid_alg = "sha1" if len(blob_oid) == 40 else "sha256"
        leaves.append(
            {
                "path": item.get("path"),
                "mode": item.get("mode") or "100644",
                "blob_oid": blob_oid,
                "oid_alg": oid_alg,
                "raw_sha256": raw,
                "content_sha256": content,
                "size": item.get("size", 0),
                "visibility": item.get("visibility") or "public",
            }
        )
    return leaves
