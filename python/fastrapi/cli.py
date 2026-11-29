import argparse
import importlib
import sys
from pathlib import Path

from .fastrapi import FastrAPI, __version__


DEFAULT_PATHS = ("main.py", "app.py", "api.py", "app/main.py", "app/app.py", "app/api.py")


def load_app(target, name=None):
    module_name, attribute = target, name
    if ":" in target and not Path(target).exists():
        module_name, attribute = target.rsplit(":", 1)
    file = Path(module_name)
    if file.suffix == ".py" or file.is_file():
        sys.path.insert(0, str(file.resolve().parent))
        module_name = file.stem
    module = importlib.import_module(module_name)
    if attribute:
        return getattr(module, attribute)
    candidates = [getattr(module, "app", None), getattr(module, "api", None), *vars(module).values()]
    app = next((value for value in candidates if isinstance(value, FastrAPI)), None)
    if app is None:
        raise SystemExit(f"Could not find a FastrAPI app in {target}")
    return app


def pyproject_entrypoint():
    """The `[tool.fastapi] entrypoint` setting of `pyproject.toml`, as the fastapi CLI reads it."""
    file = Path("pyproject.toml")
    if not file.is_file():
        return None
    import tomllib

    with file.open("rb") as stream:
        return tomllib.load(stream).get("tool", {}).get("fastapi", {}).get("entrypoint")


def load_entrypoint(entrypoint):
    """Imports the app of an import string such as `some.module:app`."""
    module_name, separator, attribute = entrypoint.partition(":")
    if not separator or not attribute:
        raise SystemExit(f"Import string {entrypoint!r} must be in format 'some.importable_module:app_name'")
    sys.path.insert(0, str(Path.cwd()))
    return getattr(importlib.import_module(module_name), attribute)


def find_app(args):
    """The app of the command line: like the fastapi CLI, `--entrypoint` comes first, then the
    path argument, then `[tool.fastapi] entrypoint` and then the default files."""
    entrypoint = args.entrypoint or (None if args.path else pyproject_entrypoint())
    if entrypoint:
        return load_entrypoint(entrypoint)
    path = args.path or next((path for path in DEFAULT_PATHS if Path(path).is_file()), None)
    if path is None:
        raise SystemExit("Could not find a default file to run, please provide an explicit path")
    return load_app(path, args.app)


def main():
    parser = argparse.ArgumentParser(prog="fastrapi")
    parser.add_argument("--version", action="version", version=f"fastrapi {__version__}")
    commands = parser.add_subparsers(dest="command", required=True)
    for command, host, reload in (("run", "0.0.0.0", False), ("dev", "127.0.0.1", True)):
        sub = commands.add_parser(command)
        sub.add_argument("path", nargs="?")
        sub.add_argument("--app")
        sub.add_argument("--host", default=host)
        sub.add_argument("--port", type=int, default=8000)
        sub.add_argument("--reload-dir", action="append")
        sub.add_argument("--reload", action=argparse.BooleanOptionalAction, default=reload)
        sub.add_argument("--root-path", default="")
        sub.add_argument("-e", "--entrypoint")
    args = parser.parse_args()
    app = find_app(args)
    if args.root_path:
        app.root_path = args.root_path
    reload_dirs = (args.reload_dir or [str(Path.cwd())]) if args.reload else None
    app.serve(args.host, args.port, reload=args.reload, reload_dirs=reload_dirs)
