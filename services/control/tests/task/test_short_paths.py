import os
import subprocess
from pathlib import Path

import pytest

from app.core.filesystem import long_path, path_key
from app.domains.task.services.task_session_snapshot_service import TaskSessionSnapshotError, _candidate_repo_paths


@pytest.mark.skipif(os.name != "nt", reason="Windows path aliases")
def test_windows_short_parent_and_junction_are_distinct(tmp_path):
    import ctypes

    work = tmp_path / "workspace-with-long-directory-name"
    work.mkdir()
    buf = ctypes.create_unicode_buffer(32768)
    assert 0 < ctypes.windll.kernel32.GetShortPathNameW(str(work), buf, len(buf)) < len(buf)
    alias = Path(buf.value)
    assert path_key(alias / "future" / "index") == path_key(work / "future" / "index")
    assert long_path(alias) == str(work)
    outside = tmp_path / "outside"
    outside.mkdir()
    trap = work / "link"
    subprocess.run(["cmd.exe", "/d", "/c", "mklink", "/J", str(trap), str(outside)], check=True)
    try:
        assert path_key(trap) != path_key(outside)
        with pytest.raises(TaskSessionSnapshotError, match="link"):
            _candidate_repo_paths(str(alias), ["link"])
    finally:
        trap.rmdir()
