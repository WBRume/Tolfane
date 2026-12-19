"""Private systemd unit entry point. Receives a host-created command descriptor."""

import json
import os
import resource
import subprocess
import sys
from pathlib import Path


def mount(*args):
    subprocess.run(["/usr/bin/mount", "-i", "-n", *args], check=True)


def main():
    box = Path(sys.argv[1]).resolve(strict=True)
    delegated = len(sys.argv) == 4
    previous = sys.argv[3] if delegated else os.readlink("/proc/1/ns/mnt")
    if (
        not box.name.startswith("joint-box-")
        or os.readlink("/proc/self/ns/mnt") == previous
        or (delegated and os.getpid() != 1)
    ):
        raise SystemExit(130)
    if delegated:
        (Path(sys.argv[2]) / "cgroup.procs").write_text("0")
        resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
        resource.setrlimit(resource.RLIMIT_FSIZE, (8388608, 8388608))
        os.umask(0o022)
    config = json.loads((box / "options").read_text())
    root = box / "root"
    directory = config["directory"]
    for src in ("usr", "dev/null", "dev/urandom"):
        mount("--bind", "/" + src, root / src)
    mount("-o", "remount,bind,ro,nosuid,nodev", root / "usr")
    if tools := config.get("toolchain"):
        mount("--bind", tools, root / "tools")
        mount("-o", "remount,bind,ro,nosuid,nodev", root / "tools")
    # A multi-layer mount repeats the box prefix. Keep the option string
    # short even when a checkout is nested under a long release directory.
    os.chdir(box)
    lower = os.path.relpath(config["lower"], box)
    if "anchor" in config:
        lower += ":" + os.path.relpath(config["anchor"], box)
    mount(
        "-t",
        "overlay",
        "overlay",
        "-o",
        ("userxattr," if delegated else "") + f"nodev,nosuid,lowerdir={lower},upperdir=upper,workdir=work",
        root / directory[1:],
    )
    (box / "ready").touch()
    os.chroot(root)
    os.chdir(Path(directory) / config["cwd"])
    if not delegated:
        os.setgroups([])
        os.setgid(65534)
        os.setuid(65534)
    env = {
        "HOME": "/tmp",
        "TMPDIR": "/tmp",
        "PATH": "/tools/bin:/usr/bin:/bin",
        "LANG": "C.UTF-8",
        "PYTHONDONTWRITEBYTECODE": "1",
        "PYTHONPYCACHEPREFIX": "/tmp/pycache",
        "TZ": "UTC",
    }
    command = 'function python() { python3 "$@"; }\n' + config["command"]
    args = ["/bin/bash", "--noprofile", "--norc", "-c", command]
    if delegated:
        args = [
            "/usr/bin/setpriv",
            "--no-new-privs",
            "--bounding-set=-all",
            "--inh-caps=-all",
            "--ambient-caps=-all",
            "--securebits=+noroot,+noroot_locked",
            *args,
        ]
    os.execve(args[0], args, env)


if __name__ == "__main__":
    main()
