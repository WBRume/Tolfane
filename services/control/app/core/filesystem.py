"""Filesystem helpers for application-owned directories."""

import os
import shutil
import stat
from pathlib import Path


def remove_owned_directory(path: Path) -> None:
    if path.is_symlink() or path.resolve() != path:
        raise ValueError(f"Cleanup path resolves outside its expected location: {path}")

    def remove_readonly_file(remove, filename, exc_info):
        error = exc_info[1]
        if os.name != "nt" or not isinstance(error, PermissionError) or remove != os.unlink:
            raise error
        info = os.stat(filename, follow_symlinks=False)
        if getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT:
            raise error
        os.chmod(filename, info.st_mode | stat.S_IWRITE)
        os.unlink(filename)

    try:
        shutil.rmtree(path, onerror=remove_readonly_file)
    except FileNotFoundError:
        if path.exists():
            raise


def long_path(path: str | os.PathLike) -> str:
    """Expand existing Windows 8.3 prefixes without following a link to its target."""
    current = os.path.abspath(os.fspath(path))
    if os.name != "nt" or "~" not in current:
        return current
    import ctypes
    from ctypes import wintypes

    expand = ctypes.WinDLL("kernel32", use_last_error=True).GetLongPathNameW
    expand.argtypes = [wintypes.LPCWSTR, wintypes.LPWSTR, wintypes.DWORD]
    expand.restype = wintypes.DWORD
    buf = ctypes.create_unicode_buffer(32768)
    parts = []
    while True:
        length = expand(current, buf, len(buf))
        if length:
            if length >= len(buf):
                raise ValueError("Path exceeds the Windows limit")
            return os.path.join(buf.value, *reversed(parts))
        error = ctypes.get_last_error()
        parent, name = os.path.split(current)
        if error not in {2, 3} or not name or parent == current:
            raise ctypes.WinError(error)
        parts.append(name)
        current = parent


def path_key(path: str | os.PathLike) -> str:
    """Identity comparison only. Callers must separately reject redirects."""
    return os.path.normcase(long_path(path))
