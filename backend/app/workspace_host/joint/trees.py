"""Immutable author trees, reproducible patches and recoverable owner-only installation."""

import hashlib
import json
import os
import shutil
import stat
import tempfile
from functools import lru_cache
from pathlib import Path
from uuid import uuid4

from app.core.subprocess_runner import run_git
from app.core.workspace_paths import METADATA_DIRS

from ..layout import inside, read_json, relative, write_json
from ..reflink import clone_tree


def digest(value):
    return hashlib.sha256(json.dumps(value, sort_keys=True, separators=(",", ":")).encode()).hexdigest()


def check_name(name):
    parts = Path(relative(name)).parts
    if not parts or any(p in {".opencode", ".git", *METADATA_DIRS, "opencode.json", "opencode.jsonc"} for p in parts):
        raise ValueError("Reserved workspace path")
    return name


@lru_cache(maxsize=160000)
def _fingerprint(path, stamp):
    with path.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


def files(root: Path):
    result = {}
    todo = [(root, "")]
    while todo:
        parent, prefix = todo.pop()
        with os.scandir(parent) as entries:
            for item in entries:
                name = item.name
                if name in {".opencode", ".git", *METADATA_DIRS, "opencode.json", "opencode.jsonc"}:
                    raise ValueError("Reserved workspace path")
                key = prefix + name
                st = os.stat(item.path, follow_symlinks=False)
                if stat.S_ISDIR(st.st_mode):
                    todo.append((item.path, key + "/"))
                    continue
                if not stat.S_ISREG(st.st_mode) or st.st_nlink != 1:
                    raise ValueError("Unsafe workspace entry")
                stamp = (st.st_dev, st.st_ino, st.st_size, st.st_mtime_ns, st.st_ctime_ns)
                result[key] = [_fingerprint(Path(item.path), stamp), bool(st.st_mode & 0o111)]
    return result


def changes(before, after):
    return sorted(k for k in before.keys() | after.keys() if before.get(k) != after.get(k))


def replace(root, name, value):
    path = inside(root, root / check_name(name))
    if value is None:
        path.unlink(missing_ok=True)
        return
    raw, executable = value
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_name(".joint-" + uuid4().hex)
    try:
        with tmp.open("xb") as dest:
            dest.write(raw)
            dest.flush()
            os.fsync(dest.fileno())
        tmp.chmod(0o755 if executable else 0o644)
        os.replace(tmp, path)
    finally:
        tmp.unlink(missing_ok=True)


def value(root, key):
    p = root / check_name(key) if isinstance(root, Snapshot) else inside(root, root / check_name(key))
    if not p.exists():
        return None
    if not p.is_file() or p.stat().st_nlink != 1:
        raise ValueError("Unsafe output")
    return p.read_bytes(), bool(p.stat().st_mode & 0o111)


def git(root, *args):
    r = run_git(list(args), cwd=str(root), decode_text=False, timeout_seconds=60)
    if r.returncode:
        raise ValueError("Cannot read the pinned repository")
    return r.stdout


def _scope(name):
    return not any(p in {".opencode", *METADATA_DIRS, "opencode.json", "opencode.jsonc"} for p in Path(name).parts)


def _copy_input(task, target, key):
    import fcntl

    from ..reflink import FICLONE

    source = task / check_name(key)
    if source.resolve() != source:
        raise ValueError("Input links are not supported")
    if not source.exists():
        return
    dest = target / key
    dest.parent.mkdir(parents=True, exist_ok=True)
    with open(
        source, "rb", opener=lambda path, flags: os.open(path, flags | os.O_NOFOLLOW | os.O_NONBLOCK)
    ) as existing:
        st = os.fstat(existing.fileno())
        if not stat.S_ISREG(st.st_mode) or st.st_nlink != 1:
            raise ValueError("Unsafe owner input")
        with dest.open("xb") as copy:
            fcntl.ioctl(copy.fileno(), FICLONE, existing.fileno())
            os.fchmod(copy.fileno(), 0o755 if st.st_mode & 0o111 else 0o644)


def installed(task, repositories, links):
    """Read the authorized checkout once. Only its delta will be copied into a snapshot."""
    actual = {}
    for repo in repositories:
        prefix = relative(repo["rel_path"])
        root = inside(task, task / prefix, equal=True)
        if git(root, "rev-parse", "HEAD").decode().strip() != repo["base_commit_sha"]:
            raise ValueError("Reviewed Git baseline changed")
        for path in git(root, "ls-files", "--cached", "--others", "--exclude-standard", "-z").split(b"\0"):
            if not path:
                continue
            key = (Path(prefix) / path.decode()).as_posix()
            if not _scope(key):
                continue
            file = task / check_name(key)
            if key in links:
                if not file.is_symlink() or file.parent.resolve() != file.parent:
                    raise ValueError("Reviewed link changed")
                actual[key] = [hashlib.sha256(os.fsencode(os.readlink(file))).hexdigest(), False]
                continue
            if file.resolve() != file:
                raise ValueError("Untrusted continuation input")
            if not file.exists():
                continue
            st = file.stat()
            if not stat.S_ISREG(st.st_mode) or st.st_nlink != 1:
                raise ValueError("Unsafe continuation input")
            stamp = (st.st_dev, st.st_ino, st.st_size, st.st_mtime_ns, st.st_ctime_ns)
            actual[key] = [_fingerprint(file, stamp), bool(st.st_mode & 0o111)]
    return actual


def _clone_blob(task, base, key, oid, executable):
    # Match the clone against the pinned Git object, never the mutable index.
    # Avoid staging the whole repository in a cat-file temporary file.
    output = base / check_name(key)
    _copy_input(task, base, key)
    if not output.exists():
        return None
    raw = output.read_bytes()
    digest = hashlib.new({40: "sha1", 64: "sha256"}[len(oid)], usedforsecurity=False)
    digest.update(b"blob %d\0" % len(raw))
    digest.update(raw)
    if digest.hexdigest().encode() != oid:
        return None
    output.chmod(0o755 if executable else 0o644)
    return [hashlib.sha256(raw).hexdigest(), executable]


def checkout(task, repo, base, inventory):
    root = inside(task, task / relative(repo["rel_path"]), equal=True)
    commit = repo["base_commit_sha"]
    raw = git(root, "ls-tree", "-r", "-z", commit)
    prefix = Path(repo["rel_path"])
    links = set()
    blobs = []
    for entry in raw.split(b"\0"):
        if not entry:
            continue
        header, path = entry.split(b"\t", 1)
        key = (prefix / path.decode()).as_posix()
        if not _scope(key):
            continue
        mode, kind, oid = header.split()
        if mode == b"120000":
            links.add(key)
        if mode not in (b"100644", b"100755", b"120000") or kind != b"blob":
            raise ValueError("Linked repositories or symbolic links require review")
        # This is a private, freshly allocated tree. Hash the exact bytes checked
        # against the pinned Git OID, before they leave the page cache.
        if key in inventory:
            raise ValueError("Overlapping repository entries")
        executable = mode == b"100755"
        proof = None if key in links else _clone_blob(task, base, key, oid, executable)
        if proof is None:
            blobs.append((oid, key, executable))
        else:
            inventory[key] = proof
    if not blobs:
        return links
    # Only dirty, missing, filtered or symbolic entries need the Git bytes.
    with tempfile.TemporaryFile() as stream:
        result = run_git(
            ["cat-file", "--batch"],
            cwd=str(root),
            input_data=b"".join(o + b"\n" for o, _, _ in blobs),
            stdout_file=stream,
            decode_text=False,
            timeout_seconds=120,
        )
        if result.returncode:
            raise ValueError("Missing pinned objects")
        stream.seek(0)
        for oid, key, executable in blobs:
            got, kind, size = stream.readline().split()
            if got != oid or kind != b"blob":
                raise ValueError("Invalid baseline")
            data = stream.read(int(size))
            if stream.read(1) != b"\n":
                raise ValueError("Incomplete baseline")
            if key in links:
                source = task / key
                if (
                    not source.is_symlink()
                    or source.parent.resolve() != source.parent
                    or os.fsencode(os.readlink(source)) != data
                ):
                    raise ValueError("Changed link requires review")
            replace(base, key, (data, executable))
            inventory[key] = [hashlib.sha256(data).hexdigest(), executable]
    return links


def editable(root, uid):
    for parent, _dirs, names in os.walk(root):
        directory = Path(parent)
        os.chown(directory, uid, -1)
        directory.chmod(0o755)
        for name in names:
            path = directory / name
            os.chown(path, uid, -1)
            path.chmod(0o755 if path.stat().st_mode & 0o111 else 0o644)


class Snapshot:
    """A flat delta over the immutable Git anchor. No replay chain on reads."""

    def __init__(self, base, directory, delta, anchor):
        self.base, self.directory, self.delta, self.anchor = base, directory, delta, anchor

    def __truediv__(self, key):
        return (self.directory if str(key) in self.delta else self.base) / key


def materialize(source, destination):
    if isinstance(source, Snapshot):
        clone_tree(source.base, destination)
        for name in source.delta:
            replace(destination, name, value(source, name))
    else:
        clone_tree(source, destination)


def _record(store, parent, author, origin, anchor, delta, tree):
    record = {"author": author, "parent": parent, "origin": origin, "anchor": anchor, "tree": digest(delta)}
    rev = digest(record)
    dst = store / "versions" / rev
    if not dst.exists():
        write_json(store / "records" / (rev + ".json"), dict(record, files=delta))
        tree.rename(dst)
    return rev


def seal(store, tree, parent, author, origin, inventory=None):
    entries = files(tree) if inventory is None else inventory
    if parent is None:
        return _record(store, None, author, origin, None, entries, tree)
    _, before = version(store, parent)
    touched = changes(before, entries)
    return derive(store, parent, author, origin, {key: value(tree, key) for key in touched}, entries)


def derive(store, parent, author, origin, edits, expected=None):
    previous, _ = version(store, parent)
    anchor = previous.anchor if isinstance(previous, Snapshot) else parent
    _, baseline = version(store, anchor)
    delta = previous.delta.copy() if isinstance(previous, Snapshot) else {}
    for name, item in edits.items():
        entry = [hashlib.sha256(item[0]).hexdigest(), item[1]] if item else None
        if expected is not None and expected.get(name) != entry:
            raise ValueError("Workspace changed during publication")
        if entry == baseline.get(name):
            delta.pop(name, None)
        else:
            delta[name] = entry
    with tempfile.TemporaryDirectory(dir=store) as tmp:
        target = Path(tmp) / "delta"
        target.mkdir()
        for name, entry in delta.items():
            if entry:
                replace(target, name, edits[name] if name in edits else value(previous, name))
        return _record(store, parent, author, origin, anchor, delta, target)


@lru_cache(maxsize=48)
def _read_record(path, rev, stamp):
    record = read_json(path)
    entries = record.pop("files")
    if digest(record) != rev or digest(entries) != record["tree"]:
        raise ValueError("Corrupt owner revision")
    return record["anchor"], entries


def version(store, rev):
    path = store / "records" / (rev + ".json")
    st = path.stat()
    anchor, delta = _read_record(path, rev, (st.st_ino, st.st_ctime_ns))
    directory = store / "versions" / rev
    if not anchor:
        return directory, delta
    base, baseline = version(store, anchor)
    entries = baseline.copy()
    for name, item in delta.items():
        if item is not None:
            entries[name] = item
        else:
            entries.pop(name, None)
    return Snapshot(base, directory, delta, anchor), entries


def install(store, task, previous, current):
    old, old_files = version(store, previous)
    new, new_files = version(store, current)
    paths = changes(old_files, new_files)
    # Always preflight the whole write set before changing the first file.
    for key in paths:
        if value(task, key) not in (value(old, key), value(new, key)):
            raise ValueError("Task files changed outside the active owner")
    journal = store / "install.json"
    write_json(journal, {"previous": previous, "current": current})
    for key in paths:
        before, after = value(old, key), value(new, key)
        now = value(task, key)
        if now == after:
            continue
        if now != before:
            raise ValueError("Concurrent task write")
        replace(task, key, after)
        if value(task, key) != after:
            raise ValueError("Installation verification failed")
    return paths


def restore_view(tree, inventory, work, uid):
    """Revert a failed tool without recloning thousands of unchanged files."""
    try:
        current = files(work)
        touched = changes(current, inventory)
        if not touched:
            return
        for name in touched:
            replace(work, name, value(tree, name))
            if name in inventory:
                os.chown(work / name, uid, -1, follow_symlinks=False)
        if files(work) == inventory:
            return
    except (OSError, ValueError):
        pass
    reset_view(tree, work, uid)


def reset_view(tree, work, uid):
    temp = work.parent / ("new-" + uuid4().hex)
    materialize(tree, temp)
    editable(temp, uid)
    if work.exists():
        shutil.rmtree(work)
    temp.rename(work)
