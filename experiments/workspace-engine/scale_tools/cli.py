"""Unified CLI for the workspace-engine scale tools.

Commands: ``seed``, ``advance``, ``observe``, ``replay``, ``audit``,
``summarize``.  ``seed`` and ``advance`` are imported lazily only when that
subcommand is actually invoked, so either module can evolve independently
without import-time coupling.  Run as ``python -m scale_tools.cli ...`` or
``python cli.py ...`` from this directory.
"""

from __future__ import annotations

import argparse
import importlib
import sys
from pathlib import Path
from typing import Any, Sequence

__version__ = "0.1.0"

STATIC_COMMANDS: tuple[str, ...] = ("observe", "replay", "audit", "summarize")
DYNAMIC_COMMANDS: tuple[str, ...] = ("seed", "advance")
ALL_COMMANDS: tuple[str, ...] = ("seed", "advance", "observe", "replay", "audit", "summarize")

_HELP: dict[str, str] = {
    "seed": "Generate a deterministic bare-mirror M0 commit (module scale_tools.seed)",
    "advance": "Advance M0 to an exact M1 commit from changes (module scale_tools.advance)",
    "observe": "Sample host, mount, unit and container resources over time",
    "replay": "Replay patches on isolated Git indexes",
    "audit": "Compare a bare commit against an actual directory offline",
    "summarize": "Aggregate run evidence into matrix.csv and summary.json",
}


def _import_command(name: str) -> Any:
    """Import a sibling command module, package-relative first then top-level."""
    package = __package__
    if package:
        module_name = f"{package}.{name}"
        try:
            return importlib.import_module(module_name)
        except ModuleNotFoundError as exc:
            # Only fall back when the module file itself is missing; do not
            # hide a missing dependency inside an existing module.
            if exc.name not in (module_name, package):
                raise
            return importlib.import_module(name)
    # Direct script execution (``python cli.py ...``): import through the
    # containing package so sibling modules may use relative imports.
    package_dir = Path(__file__).resolve().parent
    if (package_dir / "__init__.py").is_file():
        parent = str(package_dir.parent)
        if parent not in sys.path:
            sys.path.insert(0, parent)
        module_name = f"{package_dir.name}.{name}"
        try:
            return importlib.import_module(module_name)
        except ModuleNotFoundError as exc:
            if exc.name not in (module_name, package_dir.name):
                raise
    return importlib.import_module(name)


def _has_func_default(parser: argparse.ArgumentParser | None) -> bool:
    if parser is None:
        return False
    defaults = getattr(parser, "_defaults", {})
    return callable(defaults.get("func"))


def _register_dynamic(name: str, subparsers: argparse._SubParsersAction) -> None:
    module = _import_command(name)
    register = getattr(module, "register_parser", None)
    if callable(register):
        parser = register(subparsers)
        if parser is not None and not _has_func_default(parser):
            _attach_fallback_func(parser, module, name)
        return
    # Fallback for a module exposing only main(argv) -> int.
    parser = subparsers.add_parser(name, help=_HELP.get(name, name))
    parser.add_argument("rest", nargs=argparse.REMAINDER)
    _attach_fallback_func(parser, module, name, rest_mode=True)


def _attach_fallback_func(parser: argparse.ArgumentParser, module: Any, name: str, rest_mode: bool = False) -> None:
    def _run(args: argparse.Namespace) -> int:
        if rest_mode:
            fn = getattr(module, "main", None)
            if not callable(fn):
                print(f"scale_tools: {name} module provides no register_parser or main()", file=sys.stderr)
                return 2
            result = fn(getattr(args, "rest", []))
            return 2 if result is None else int(result)
        fn = getattr(module, "main", None)
        if callable(fn):
            result = fn(args)
            return 2 if result is None else int(result)
        print(f"scale_tools: {name} parser has no func", file=sys.stderr)
        return 2

    parser.set_defaults(func=_run)


def _placeholder(name: str) -> Any:
    def _run(args: argparse.Namespace) -> int:
        print(
            f"scale_tools: '{name}' is loaded on demand; run 'scale_tools {name} --help'",
            file=sys.stderr,
        )
        return 2

    return _run


def _extract_command(argv: Sequence[str]) -> str | None:
    for token in argv:
        if token in ("-h", "--help"):
            return None
        if token.startswith("-"):
            continue
        if token in ALL_COMMANDS:
            return token
        return None
    return None


def build_parser(dynamic_command: str | None = None) -> argparse.ArgumentParser:
    """Build the CLI parser.

    ``dynamic_command`` is the seed/advance command selected on the command
    line; its real module is imported and its parser registered immediately.
    When None (for example plain ``--help``), dynamic commands stay as
    placeholders and their modules are not imported.
    """
    parser = argparse.ArgumentParser(
        prog="scale_tools",
        description=(
            "Deterministic scale-fixture tools: seed, advance, observe, replay, "
            "audit, summarize."
        ),
        epilog=(
            "Commands: seed, advance, observe, replay, audit, summarize. "
            "seed and advance are imported lazily when invoked."
        ),
    )
    parser.add_argument("--version", action="version", version=f"scale_tools {__version__}")
    subparsers = parser.add_subparsers(dest="command", metavar="COMMAND")

    for name in ALL_COMMANDS:
        if name in DYNAMIC_COMMANDS:
            if dynamic_command == name:
                _register_dynamic(name, subparsers)
            else:
                placeholder = subparsers.add_parser(name, help=_HELP[name])
                placeholder.set_defaults(func=_placeholder(name), _lazy=name)
            continue
        module = _import_command(name)
        register = getattr(module, "register_parser", None)
        if not callable(register):
            raise RuntimeError(f"command module {name!r} does not define register_parser(subparsers)")
        module_parser = register(subparsers)
        if module_parser is not None and not _has_func_default(module_parser):
            _attach_fallback_func(module_parser, module, name)
    return parser


def main(argv: Sequence[str] | None = None) -> int:
    arguments = list(sys.argv[1:] if argv is None else argv)
    command = _extract_command(arguments)
    parser = build_parser(dynamic_command=command if command in DYNAMIC_COMMANDS else None)
    args = parser.parse_args(arguments)
    func = getattr(args, "func", None)
    if func is None:
        parser.print_help()
        return 2
    result = func(args)
    return int(result) if result is not None else 0


if __name__ == "__main__":
    raise SystemExit(main())
