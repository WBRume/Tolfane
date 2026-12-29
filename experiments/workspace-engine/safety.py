"""Fail-closed checks against tiny disposable NTFS repositories."""

import _winapi
import concurrent.futures
import json
import os
import subprocess as sp
import tempfile
from pathlib import Path

BIN = Path("target/release/workspace-engine-lab.exe").resolve()


def git(p, *args):
    return (
        sp.check_output(
            [
                "git",
                "-C",
                p,
                "-c",
                "core.hooksPath=NUL",
                "-c",
                "commit.gpgSign=false",
                *args,
            ],
            stderr=sp.PIPE,
        )
        .decode()
        .strip()
    )


def main(root):
    source = root / "source"
    source.mkdir()
    git(source, "init", "-b", "main")
    git(source, "config", "user.name", "lab")
    git(source, "config", "user.email", "lab@example.invalid")
    git(source, "config", "core.autocrlf", "true")
    (source / "x.ts").write_bytes(b"111\n")
    (source / ".gitignore").write_bytes(b"*.hidden\n")
    git(source, "add", ".")
    git(source, "commit", "-m", "fixture")
    head = git(source, "rev-parse", "HEAD")

    def run(action, key, pin):
        return sp.run(
            [BIN, action, root, key, head, pin], capture_output=True, check=False
        )

    seed = run("git", "seed", "seed")
    seed.check_returncode()
    pin = json.loads(seed.stdout)["tree_sha256"]

    def create(slot):
        run("gix", slot, pin).check_returncode()
        return root / ("slot-" + slot)

    report = {}

    def reject(slot, token=pin):
        result = run("claim", slot, token)
        if not result.returncode:
            raise RuntimeError("failed to reject " + slot)
        report[slot] = "blocked"

    tree = create("sameSize")
    file = tree / "x.ts"
    before = file.stat()
    file.write_bytes(file.read_bytes().replace(b"111", b"222"))
    os.utime(file, ns=(before.st_atime_ns, before.st_mtime_ns))
    reject("sameSize")
    assert file.read_bytes().startswith(b"222")
    git(tree, "add", "x.ts")
    assert run("remove", "sameSize", pin).returncode and file.exists()
    report["preserveStaged"] = "blocked"
    for name, flag in (("skip", "--skip-worktree"), ("assume", "--assume-unchanged")):
        git(create(name), "update-index", flag, "x.ts")
        reject(name)
    (create("ignored") / "extra.hidden").write_text("not tracked")
    reject("ignored")
    git(create("moved"), "commit", "--allow-empty", "-m", "local")
    reject("moved")
    git(create("branch"), "switch", "-c", "user")
    reject("branch")
    junction = create("junction") / "external"
    _winapi.CreateJunction(str(source), str(junction))
    try:
        reject("junction")
    finally:
        junction.rmdir()
    create("wrongProof")
    reject("wrongProof", "0" * 64)
    create("race")
    with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
        codes = list(pool.map(lambda _: run("claim", "race", pin).returncode, range(2)))
    assert min(codes) == 0 and sorted(codes)[1] != 0
    report["singleWinner"] = True
    reject("race")
    assert run("claim", "../escape", pin).returncode
    report["traversal"] = "blocked"
    print(json.dumps(report))


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="engine-check-") as tmp:
        main(Path(tmp))
