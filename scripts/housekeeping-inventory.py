#!/usr/bin/env python3
"""Collect repository names for Clio's preview. Run on the MacBook Pro.

Coverage refers to the development roots below and repositories visible to
the current GitHub account. A missing name never proves a repository was retired.
Only the inventory goes to stdout. Never log remote URLs or subprocess errors.
"""
import json
import os
import re
import subprocess
import sys
from pathlib import Path

ROOTS = ("Development/Code", "Herd", "Projects", "Code", "dev", "src",
         ".codex/worktrees", ".t3/worktrees", ".supacode/worktrees")
SKIP = {"node_modules", "vendor", "target", "dist", "build", "venv", "__pycache__"}


def slug(name):
    # Match clio_core::context::slugify, including underscores.
    return re.sub("[^a-zA-Z0-9_-]", "-", name).lower().strip("-")


def run(command, *, timeout=60, source=None):
    return subprocess.run(command, input=source, text=True, capture_output=True,
                          check=True, timeout=timeout).stdout


def metadata(path):
    with path.open("rb") as source:
        data = source.read(4097)
    if len(data) > 4096:
        raise ValueError("Oversized checkout metadata")
    return data.decode("utf-8")


def aliases(path):
    yield path.name
    marker = path / ".clio-namespace"
    if marker.is_file() and not marker.is_symlink():
        name = metadata(marker).strip()
        if re.fullmatch(r"(?:project:)?[\w .-]{1,120}", name):
            yield name.split(":")[-1]

    common = path / ".git"
    if common.is_file():
        prefix, _, target = metadata(common).partition(":")
        if prefix != "gitdir" or not target.strip():
            raise ValueError("Invalid worktree pointer")
        common = path / target.strip()
        pointer = common / "commondir"
        if pointer.is_file():
            common = (common / metadata(pointer).strip()).resolve(strict=True)
        elif (common.parent.name == "worktrees" and common.parent.parent.name.endswith(".git")
              and (common.parent.parent / "config").is_file()):
            # Git may have pruned the worktree entry but kept its repository.
            common = common.parent.parent
        elif not common.is_dir():
            raise ValueError("Missing git directory")
        if pointer.is_file() or common.name.endswith(".git"):
            yield common.parent.name if common.name == ".git" else common.name.removesuffix(".git")

    config = common / "config"
    if config.is_file() and not config.is_symlink():
        if config.stat().st_size > 1024 * 1024:
            raise ValueError("Oversized repository configuration")
        try:
            url = run(["git", "config", "--no-includes", "--file", str(config),
                       "--get", "remote.origin.url"], timeout=5)
        except subprocess.CalledProcessError as error:
            if error.returncode == 1:  # A local repository can have no origin.
                return
            raise
        # Never expose a username, token, query string or fragment.
        origin = re.split(r"[?#]", url.strip())[0].rstrip("/")
        if "/" not in origin and re.fullmatch(r"(?:[^@:]+@)?[\w.-]+:[\w.-]+", origin):
            origin = origin.replace(":", "/", 1)
        name = origin.rsplit("/", 1)
        if len(name) == 2 and re.fullmatch(r"[a-zA-Z0-9_.-]+", name[1]):
            yield name[1].removesuffix(".git")


def local(home):
    projects = set()
    visited = set()
    complete = True

    def unreadable(_):
        nonlocal complete
        complete = False

    for name in ROOTS:
        root = home / name
        if not root.is_dir():
            if name in ("Development/Code", "Herd"):
                complete = False
            continue
        for path, dirs, files in os.walk(root, onerror=unreadable, followlinks=True):
            path = Path(path)
            try:
                info = path.stat()
                identity = (info.st_dev, info.st_ino)
            except OSError:
                complete = False
                dirs.clear()
                continue
            markers = set(dirs + files)
            checkout = markers.intersection({".git", ".clio-namespace", "Cargo.toml", "package.json"})
            if checkout:
                try:
                    projects.update(slug(alias) for alias in aliases(path))
                    projects.add(slug(path.resolve(strict=True).name))
                except (OSError, ValueError, subprocess.SubprocessError):
                    complete = False
            if identity in visited:
                dirs.clear()
                continue
            # A link to a folder outside the inventory may reach the whole
            # home directory. Only descend into linked checkouts.
            if path != root and path.is_symlink() and not checkout:
                complete = False
                dirs.clear()
                continue
            visited.add(identity)
            for name in files:
                candidate = path / name
                if candidate.is_symlink() and not candidate.exists():
                    complete = False
            # A checkout can contain independent repositories and linked worktrees.
            # A checkout named like a generated folder ("build") is still a checkout.
            for child in list(dirs):
                if child == ".git":
                    dirs.remove(child)
                elif child in SKIP:
                    try:
                        (path / child / ".git").stat()
                    except FileNotFoundError:
                        dirs.remove(child)
                    except OSError:
                        complete = False
                        dirs.remove(child)
    projects.discard("")
    return {"complete": complete and bool(projects), "projects": sorted(projects)}


def mini():
    try:
        reply = run(["ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=8", "mini",
                     "python3 - --local"], source=Path(__file__).read_text(), timeout=120)
        data = json.loads(reply)
        names = data["projects"]
        if isinstance(names, list) and names and all(
                isinstance(n, str) and n and n == slug(n) for n in names):
            return {"complete": data["complete"] is True, "projects": names}
    except (OSError, ValueError, TypeError, KeyError, subprocess.SubprocessError):
        pass
    return {"complete": False, "projects": []}


def github():
    active, archived = set(), set()
    try:
        rows = run(["gh", "api", "--hostname", "github.com", "--method", "GET",
                    "--paginate", "user/repos?per_page=100", "--jq", ".[] | [.name,.archived] | @tsv"])
        for row in rows.splitlines():
            name, flag = row.split("\t")
            if flag not in ("true", "false") or not slug(name):
                raise ValueError("Invalid repository metadata")
            (archived if flag == "true" else active).add(slug(name))
    except (OSError, ValueError, subprocess.SubprocessError):
        return {"complete": False, "active": [], "archived": []}
    return {"complete": bool(active or archived), "active": sorted(active), "archived": sorted(archived)}


if __name__ == "__main__":
    if sys.argv[1:] == ["--local"]:
        print(json.dumps(local(Path.home())))
    elif not sys.argv[1:]:
        print(json.dumps({"hosts": [{"name": "mbpro", **local(Path.home())},
                                    {"name": "mini", **mini()}], "github": github()}))
    else:
        sys.exit("Usage: housekeeping-inventory.py [--local]")
