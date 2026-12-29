"""QA-only independent oracle: check a proposed resolution against all three real SDK suites."""
from pathlib import Path
from tempfile import TemporaryDirectory
from uuid import UUID
import os
import sys
import hashlib
import subprocess

sources = [Path("/data/traceforge/tasks") / str(UUID(task)) / "deepseek-harness-1226/python/sdk"
           for task in sys.argv[2:]]
assert len(sources) == 3 and sys.argv[1] in {"before", "after"}
for source in sources:
    assert source.is_dir() and not any(f.is_symlink() for f in source.rglob("*"))
with TemporaryDirectory(prefix="review-", dir="/data/traceforge") as temp:
    root = Path(temp) / "sdk"
    subprocess.run(["cp", "-a", "--reflink=auto", sources[0], root], check=True)
    client = "src/deepseek_harness/client.py"
    chosen = (root / client).read_text().splitlines()
    for i, source in enumerate(sources[1:], 2):
        candidate = (source / client).read_text().splitlines()
        assert len(chosen) == len(candidate)
        delta = [n for n, (a,b) in enumerate(zip(chosen, candidate)) if a != b]
        assert all(chosen[n-1].startswith("def _int_or_none(") for n in delta), delta
        if sys.argv[1] == "before":
            assert len(delta) == 1
        print("E", i, "different lines", [n+1 for n in delta], flush=True)
        for name in (f"docs/e{i}.md", f"tests/test_e{i}_contract.py", f"src/deepseek_harness/e{i}_policy.py"):
            with (root / name).open("xb") as out:
                out.write((source / name).read_bytes())
    print("client.py sha256",hashlib.sha256((root / client).read_bytes()).hexdigest(), flush=True)
    env = dict(os.environ, PYTHONPATH=f"{Path(__file__).parent}/deps:{root}/src", PYTHONDONTWRITEBYTECODE="1",
               PYTEST_DISABLE_PLUGIN_AUTOLOAD="1", TMPDIR=temp)
    def check(*args):
        return subprocess.run([sys.executable, "-m", *args], cwd=root, env=env, timeout=90).returncode
    assert check("hatchling", "build", "-t", "wheel", "-d", str(Path(temp)/"dist")) == 0
    rc = check("pytest", "-p", "no:cacheprovider", "--tb=short", "tests/test_client.py",
               *(f"tests/test_{key}_contract.py" for key in ("s1","e1","e2","e3")))
    sys.exit(rc)
