"""Shared setup for source and portable test fixtures."""
from contextlib import contextmanager, nullcontext
from functools import cache
from importlib.machinery import SourceFileLoader
import importlib.util
import json
import os
from pathlib import Path
import sys
import tempfile
from types import ModuleType
from unittest.mock import patch


def write_text_fixture(path, text="inert fixture", *, executable=False):
    """Materialize a fixture without overriding ordinary file modes."""
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text)
    if executable:
        path.chmod(0o755)


def fixture_git_env(root=None):
    """Do not inherit a developer's worktree, signing policy or hash format."""
    env = {key: value for key, value in os.environ.items() if not key.startswith("GIT_")}
    env.update(GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull)
    if root is not None:
        env["GIT_CEILING_DIRECTORIES"] = str(root)
    return env


def isolated_git_root(test, prefix):
    """Isolate both fixture commands and the installers' own Git calls."""
    root = Path(test.enterContext(tempfile.TemporaryDirectory(prefix=prefix))).resolve()
    test.enterContext(patch.dict(os.environ, fixture_git_env(root), clear=True))
    return root


@cache
def fixture_code(path):
    loader = SourceFileLoader("_fixture", str(path))
    return loader.get_code(loader.name)


def load_file(name, path, *, register=False):
    """Reuse only code. Register the fresh module during exec only when requested."""
    spec = importlib.util.spec_from_file_location(name, path)
    value = importlib.util.module_from_spec(spec)
    with patch.dict(sys.modules, {name: value}) if register else nullcontext():
        exec(fixture_code(path), vars(value))
    return value


def stub_module(name, **attributes):
    value = ModuleType(name)
    vars(value).update(attributes)
    return value


def portable_fixture(scripts, prefix, forbidden, *, require_node, check_origin=False, **extra_metadata):
    """Scope the synthetic build boundary to portable.py, never to the surrounding tests."""
    def load(suffix, filename):
        path = scripts / filename
        value = load_file(f"{prefix}_{suffix}", path, register=True)
        if check_origin and Path(value.__file__).resolve() != path:
            raise AssertionError("Wrong source module")
        return value

    state = load("state", "portable_state.py")
    replacements = {
        "sources": stub_module("sources", source_resolver=forbidden, copy_tracked=forbidden, run_logged=forbidden),
        "limits": stub_module("limits", limit=forbidden),
        "cargo_binary": stub_module("cargo_binary", build_binary=forbidden),
        "desktop_toolchain": stub_module("desktop_toolchain", prepare_desktop=forbidden),
        "portable_modules": stub_module("portable_modules", assemble=forbidden, require_node=require_node),
        "portable_state": state,
        "release_metadata": stub_module("release_metadata", **extra_metadata,
            compiler_environment=lambda _root, *, partial: {},
            install_component_notices=forbidden, source_record=forbidden,
            version=forbidden, write_manifest=forbidden),
    }
    with patch.dict(sys.modules, replacements):
        portable = load("portable", "portable.py")
    return portable, state, replacements


@contextmanager
def recorded_text_reads(matches, *, relative_to=None):
    """Observe actual Path.read_text calls without replacing their results."""
    reads = []
    read_text = Path.read_text

    def observe(path, *args, **kwargs):
        if matches(path):
            reads.append(path if relative_to is None else path.relative_to(relative_to).as_posix())
        return read_text(path, *args, **kwargs)

    with patch.object(Path, "read_text", observe):
        yield reads


def write_advertised_protocol(root, protocol, features=(), *, newline=True, exist_ok=False):
    """Write the plain Rust declarations used by compatibility fixtures."""
    advertised = root / "src/declarative/protocol/advertised.rs"
    advertised.parent.mkdir(parents=True, exist_ok=exist_ok)
    advertised.write_text(f"pub const PROTOCOL: u32 = {protocol};\n"
                          f"pub const FEATURES: &[&str] = &{json.dumps(list(features))};"
                          + ("\n" if newline else ""))
    return advertised
