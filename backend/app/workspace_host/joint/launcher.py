"""Private systemd unit entry point. Receives a host-created command descriptor."""

import json
import os
import subprocess
import sys
from pathlib import Path


def mount(*args):
    subprocess.run(["/usr/bin/mount", "-i", "-n", *args], check=True)


def main():
    box = Path(sys.argv[1]).resolve(strict=True)
    if not box.name.startswith("joint-box-") or os.readlink("/proc/self/ns/mnt") == os.readlink("/proc/1/ns/mnt"):
        raise SystemExit(130)
    config = json.loads((box / "options").read_text())
    root = box / "root"
    directory = config["directory"]
    for src in ("usr", "dev/null", "dev/urandom"):
        mount("--bind", "/" + src, root / src)
    mount("-o", "remount,bind,ro,nosuid,nodev", root / "usr")
    mount(
        "-t",
        "overlay",
        "overlay",
        "-o",
        f"nodev,nosuid,lowerdir={config['lower']},upperdir={box}/upper,workdir={box}/work",
        root / directory[1:],
    )
    (box / "ready").touch()
    os.chroot(root)
    os.chdir(Path(directory) / config["cwd"])
    os.setgroups([])
    os.setgid(65534)
    os.setuid(65534)
    env = {
        "HOME": "/tmp",
        "TMPDIR": "/tmp",
        "PATH": "/usr/bin:/bin",
        "LANG": "C.UTF-8",
        "PYTHONDONTWRITEBYTECODE": "1",
        "PYTHONPYCACHEPREFIX": "/tmp/pycache",
        "TZ": "UTC",
    }
    command = 'function python() { python3 "$@"; }\n' + config["command"]
    os.execve("/bin/bash", ["bash", "--noprofile", "--norc", "-c", command], env)


if __name__ == "__main__":
    main()
