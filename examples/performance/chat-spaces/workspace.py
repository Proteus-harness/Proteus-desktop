"""Read-only synthetic workspace DTOs matching app_server/http/workspace.rs."""
import os
from pathlib import Path


def addressed_path(state, relative):
    root = Path(state.workspace).resolve()
    path = (root / relative).resolve(strict=True)
    if not path.is_relative_to(root):
        raise ValueError("Path must belong to the synthetic session workspace")
    return path


def listing(state, relative):
    root = Path(state.workspace)
    path = addressed_path(state, relative)
    entries = []
    with os.scandir(path) as children:
        for entry in children:
            child = Path(entry.path)
            # Preserve Path's broken/looping symlink behavior. For ordinary
            # entries scandir can already know the type without a new stat.
            is_dir = child.is_dir() if entry.is_symlink() else entry.is_dir()
            entries.append({"name": entry.name, "path": str(child.relative_to(root)),
                            "kind": "directory" if is_dir else "file"})
    entries.sort(key=lambda entry: (entry["kind"] != "directory", entry["name"].lower()))
    return {"path": relative, "entries": entries, "truncated": False}


def read(state, relative):
    path = addressed_path(state, relative)
    if not path.is_file():
        raise ValueError("Expected a regular synthetic file")
    size = path.stat().st_size
    result = {"path": relative, "size": size, "kind": "too_large", "text": None}
    if size <= 512 * 1024:
        data = path.read_bytes()
        try:
            text = data.decode("utf-8") if b"\0" not in data else None
        except UnicodeDecodeError:
            text = None
        result.update(kind="text" if text is not None else "binary", text=text)
    return result


def changes(summary=False):
    if summary:
        return {"repository": False, "branch": None, "detached_head": None, "upstream": None,
                "ahead": 0, "behind": 0, "count": 0, "truncated": False}
    return {"repository": False, "branch": None, "head": None, "upstream": None,
            "ahead": 0, "behind": 0, "added": 0, "deleted": 0,
            "entries": [], "truncated": False}
