"""Immutable author trees, reproducible patches and recoverable owner-only installation."""

import hashlib
import json
import os
import shutil
import stat
import tempfile
from pathlib import Path
from uuid import uuid4

from app.core.subprocess_runner import run_git

from ..layout import inside, read_json, relative, write_json
from ..reflink import clone_tree


def digest(value):
    return hashlib.sha256(json.dumps(value, sort_keys=True, separators=(",", ":")).encode()).hexdigest()


def check_name(name):
    parts = Path(relative(name)).parts
    if not parts or any(p in {".opencode", ".git", ".sdd", "opencode.json", "opencode.jsonc"} for p in parts):
        raise ValueError("Reserved workspace path")
    return name


def files(root: Path):
    result = {}
    for parent, dirs, names in os.walk(root):
        for name in dirs + names:
            path = Path(parent, name)
            st = path.lstat()
            key = check_name(path.relative_to(root).as_posix())
            if stat.S_ISDIR(st.st_mode):
                continue
            if not stat.S_ISREG(st.st_mode) or st.st_nlink != 1:
                raise ValueError("Unsafe workspace entry")
            with path.open("rb") as source:
                result[key] = [hashlib.file_digest(source, "sha256").hexdigest(), bool(st.st_mode & 0o111)]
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
    p = inside(root, root / check_name(key))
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
    return not any(p in {".opencode", ".sdd", "opencode.json", "opencode.jsonc"} for p in Path(name).parts)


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


def checkout(task, repo, base, target):
    root = inside(task, task / relative(repo["rel_path"]), equal=True)
    commit = repo["base_commit_sha"]
    raw = git(root, "ls-tree", "-r", "-z", commit)
    prefix = Path(repo["rel_path"])
    blobs = []
    for entry in raw.split(b"\0"):
        if not entry:
            continue
        header, path = entry.split(b"\t", 1)
        key = (prefix / path.decode()).as_posix()
        if not _scope(key):
            continue
        mode, kind, oid = header.split()
        if mode not in (b"100644", b"100755") or kind != b"blob":
            raise ValueError("Linked repositories or symbolic links require review")
        blobs.append((oid, key, mode == b"100755"))
    # Read the pinned Git blobs in one process. No checkout filters or archive attributes.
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
            output = base / check_name(key)
            output.parent.mkdir(parents=True, exist_ok=True)
            with output.open("xb") as fp:
                fp.write(data)
            output.chmod(0o755 if executable else 0o644)
    for path in set(git(root, "ls-files", "--cached", "--others", "--exclude-standard", "-z").split(b"\0")) - {b""}:
        key = (prefix / path.decode()).as_posix()
        if _scope(key):
            _copy_input(task, target, key)


def editable(root, uid):
    for parent, _dirs, names in os.walk(root):
        directory = Path(parent)
        os.chown(directory, uid, -1)
        directory.chmod(0o755)
        for name in names:
            path = directory / name
            os.chown(path, uid, -1)
            path.chmod(0o755 if path.stat().st_mode & 0o111 else 0o644)


def seal(store, tree, parent, author, origin, inventory=None):
    if inventory is None:
        inventory = files(tree)
    record = {"author": author, "parent": parent, "origin": origin, "tree": digest(inventory)}
    rev = digest(record)
    dst = store / "versions" / rev
    if not dst.exists():
        tmp = tree
        if tree.parent != store:
            tmp = store / ("stage-" + uuid4().hex)
            clone_tree(tree, tmp)
            if files(tmp) != inventory:
                shutil.rmtree(tmp)
                raise ValueError("Workspace changed during publication")
        write_json(store / "records" / (rev + ".json"), {**record, "files": inventory})
        tmp.rename(dst)
    return rev


def version(store, rev):
    record = read_json(store / "records" / (rev + ".json"))
    entries = record.pop("files")
    if digest(record) != rev or digest(entries) != record["tree"]:
        raise ValueError("Corrupt owner revision")
    return store / "versions" / rev, entries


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


def reset_view(tree, work, uid):
    temp = work.parent / ("new-" + uuid4().hex)
    clone_tree(tree, temp)
    editable(temp, uid)
    if work.exists():
        shutil.rmtree(work)
    temp.rename(work)
