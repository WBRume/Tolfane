"""One Linux command, one private mount namespace and a disposable OverlayFS upper."""

import json
import os
import stat
import subprocess
import tempfile
from pathlib import Path
from uuid import uuid4

from ..layout import relative

MAX_FILE = 8 * 1024**2


def toolchain():
    """Only an operator-installed, read-only tool directory may enter the jail."""
    raw = os.environ.get("WORKSPACE_JOINT_TOOLCHAIN")
    if not raw:
        return None
    path = Path(raw)
    if not path.is_absolute() or path.resolve(strict=True) != path or not (path / "bin").is_dir():
        raise ValueError("Invalid joint toolchain")
    for item in (path, path / "bin"):
        if item.stat().st_uid != 0 or item.stat().st_mode & 0o022:
            raise ValueError("Untrusted joint toolchain")
    return path


def outputs(upper, lower):
    changes = {}
    size = 0
    for path in upper.rglob("*"):
        name = relative(path.relative_to(upper).as_posix())
        st = path.lstat()
        attrs = {x.replace("user.overlay.", "trusted.overlay.") for x in os.listxattr(path, follow_symlinks=False)}
        # A newly created directory may be marked opaque even with no lower
        # entry. Only a shadowed lower path could hide an unrecorded deletion.
        if "trusted.overlay.opaque" in attrs and (lower / name).exists():
            raise ValueError("Opaque directory shadows the lower tree")
        if any(x in attrs for x in ("trusted.overlay.redirect", "trusted.overlay.metacopy")):
            raise ValueError("Unsupported overlay directory or redirect")
        if stat.S_ISDIR(st.st_mode):
            continue
        if stat.S_ISCHR(st.st_mode) and st.st_rdev == 0:
            changes[name] = None
        elif stat.S_ISREG(st.st_mode) and st.st_nlink == 1 and st.st_size <= MAX_FILE:
            size += st.st_size
            if size > 32 * 1024**2:
                raise ValueError("Command output exceeds transaction limit")
            changes[name] = (path.read_bytes(), bool(st.st_mode & 0o111))
        else:
            raise ValueError("Unsupported link, device or file size")
    return changes


def _mounts(root, opts, anchor, collect):
    if anchor:
        if collect or not anchor.is_absolute() or anchor.resolve(strict=True) != anchor:
            raise ValueError("Verification requires an immutable anchor")
        opts["anchor"] = str(anchor)
    if tools := toolchain():
        (root / "tools").mkdir()
        (root / "tools").chmod(0o755)
        opts["toolchain"] = str(tools)


def run(lower: Path, command: str, *, directory=None, cwd=".", timeout=35, collect=False, anchor=None):
    """Only the launcher sees host paths. No user code runs before privilege drop."""
    if any(c in str(lower) + str(anchor) for c in ",:\n "):
        raise ValueError("Overlay execution needs a safe mount path")
    directory = Path(directory or "/work")
    if (
        not directory.is_absolute()
        or ".." in directory.parts
        or len(directory.parts) < 2
        or directory.parts[1] in {"dev", "usr", "proc", "tmp", "bin", "lib", "lib64", "tools"}
    ):
        raise ValueError("Invalid execution directory")
    with tempfile.TemporaryDirectory(prefix="joint-box-", dir=lower.parent) as temp:
        box = Path(temp)
        root = box / "root"
        upper = box / "upper"
        for path in (upper, box / "work", root / "usr", root / "dev", root / "tmp", root / directory.relative_to("/")):
            path.mkdir(parents=True, exist_ok=True)
        root.chmod(0o755)
        for path in root.rglob("*"):
            path.chmod(0o755)
        for name in ("null", "urandom"):
            (root / "dev" / name).touch()
        for name in ("bin", "lib", "lib64", "sbin"):
            (root / name).symlink_to("usr/" + name)
        (root / "tmp").chmod(0o1777)
        if not os.geteuid():
            os.chown(upper, 65534, 65534)
            # Overlay checks DAC on the lower inode even for copy-up. Never chown a sealed tree.
            from ..reflink import clone_tree
            from .trees import editable

            clone_tree(lower, box / "lower")
            lower = box / "lower"
            editable(lower, 65534)
            if anchor:
                clone_tree(anchor, box / "anchor")
                anchor = box / "anchor"
                editable(anchor, 65534)
        opts = {"lower": str(lower), "command": command, "directory": str(directory), "cwd": relative(cwd)}
        _mounts(root, opts, anchor, collect)
        (box / "options").write_text(json.dumps(opts))
        unit = "joint-" + uuid4().hex
        with tempfile.TemporaryFile(dir=box) as output:
            if os.geteuid():
                from . import userns

                result = userns.run(box, unit, timeout, output)
            else:
                args = ["systemd-run", "--quiet", "--wait", "--collect", "--pipe", "--unit=" + unit]
                for option in (
                    "PrivateMounts=yes",
                    "PrivateNetwork=yes",
                    "PrivateDevices=yes",
                    "NoNewPrivileges=yes",
                    "ProtectSystem=strict",
                    "ProtectControlGroups=yes",
                    "ProtectKernelTunables=yes",
                    "ProtectKernelModules=yes",
                    "ReadWritePaths=" + str(box),
                    "MemoryMax=256M",
                    "TasksMax=24",
                    "CPUQuota=100%",
                    "LimitCORE=0",
                    "LimitFSIZE=8388608",
                    "TimeoutStopSec=2",
                    "KillMode=control-group",
                    "RestrictSUIDSGID=yes",
                    "RuntimeMaxSec=" + str(timeout),
                    "UMask=0022",
                ):
                    args += ["-p", option]
                args += ["/usr/bin/python3", "-IB", str(Path(__file__).with_name("launcher.py")), str(box)]

                try:
                    result = subprocess.run(
                        args, stdin=subprocess.DEVNULL, stdout=output, stderr=subprocess.STDOUT, timeout=timeout + 10
                    )
                except subprocess.TimeoutExpired as exc:
                    subprocess.run(["systemctl", "stop", unit], timeout=8, check=False)
                    raise ValueError("Sandbox timed out") from exc
                events = Path("/sys/fs/cgroup/system.slice") / (unit + ".service") / "cgroup.events"
                if events.exists() and "populated 1" in events.read_text():
                    raise ValueError("Command descendants still running")

            if not (box / "ready").is_file() or result.returncode < 0 or result.returncode >= 128:
                raise ValueError("Sandbox did not exit normally")
            output.seek(max(0, output.tell() - 48000))
            message = output.read().decode(errors="replace")
        return result.returncode, message, outputs(upper, lower) if collect else {}
