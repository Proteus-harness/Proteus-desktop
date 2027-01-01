#!/usr/bin/env python3
"""Export Proteus settings and restore them on another machine (Python 3.11+)."""
import argparse
from contextlib import contextmanager
from datetime import datetime, timezone
from functools import lru_cache
from hashlib import sha256
import json
import os
from pathlib import Path, PurePosixPath
import re
import stat
import sys
import tomllib

SCHEMA = 1
# File formats are independent of the transfer archive's manifest version.
PROFILE_SCHEMA_VERSION = 1
PREFERENCES_SCHEMA_VERSION = 1
MAX_FILE = 16 * 1024 * 1024
MAX_TOTAL = 128 * 1024 * 1024
SECTIONS = {
    'agent': ('configs', 'opencode-go/configs'),
    'desktop': ('desktop', 'preferences.json', 'extension-preferences'),
}
SECRET_FIELDS = {'api_key', 'access_token', 'refresh_token', 'password', 'client_secret', 'authorization', 'token'}
EXCLUDED = {'secrets', 'sessions', '.proteus', '.env', 'environment', '__pycache__', 'cache'}
WINDOW_STATE = {'tabs', 'tabs_workspace', 'sessions', 'pinned_projects', 'collapsed_projects', 'recent'}
TOML_STRING = re.compile(r'# [^\n]*|#[^\n]*|"""[\s\S]*?"""|\x27\x27\x27[\s\S]*?\x27\x27\x27|"(?:\\.|[^"\\])*"|\x27[^\x27\n]*\x27')
STORAGE_COMPONENT = '''
[components.session-storage]
command = "proteus-session-storage-module"
transport.max_frame_bytes = 134217728

[components.session-storage.exports.session_storage.conversation]
'''


def roots(args):
    # Match the launcher and installer: empty overrides mean unset, not cwd.
    # An explicit --home keeps both transfer roots and backups in that home.
    env = {} if args.home else os.environ
    home = args.home.expanduser().absolute() if args.home else Path.home()
    config = Path(env.get('XDG_CONFIG_HOME') or home / '.config')
    agent = Path(env.get('PROTEUS_CONFIG_HOME') or config / 'Proteus-harness')
    state = Path(env.get('XDG_STATE_HOME') or home / '.local/state')
    return home, {
        'agent': (args.agent_config or agent).expanduser().absolute(),
        'desktop': (args.desktop_config or config / 'dev.proteus.native').expanduser().absolute(),
    }, state


def regular_path(path):
    """Refuse linked ancestors as well as linked files at either end."""
    for part in [path, *path.parents]:
        if part.is_symlink():
            raise ValueError(f'Symlink is not supported: {part}')
    if path.exists() and not path.is_file():
        raise ValueError(f'Expected a regular file: {path}')


def allowed(name):
    path = PurePosixPath(name)
    if path.is_absolute() or '..' in path.parts or str(path) != name or len(path.parts) < 3:
        return False
    if path.parts[0] != 'files' or path.parts[1] not in SECTIONS:
        return False
    if EXCLUDED.intersection(path.parts[2:]):
        return False
    relative = '/'.join(path.parts[2:])
    return any(relative == item or relative.startswith(item + '/') for item in SECTIONS[path.parts[1]])


def structured(data, suffix):
    text = data.decode('utf-8')
    return json.loads(text) if suffix == '.json' else tomllib.loads(text)


def check_schema(document, path, supported):
    if isinstance(document, dict) and 'schema_version' in document:
        version = document['schema_version']
        # Python treats True and 1.0 as equal to 1; neither is a format revision.
        if type(version) is not int or version != supported:
            raise ValueError(f'{path}: unsupported schema_version (expected integer {supported})')


def reject_credentials(value, location):
    if isinstance(value, dict):
        for key, child in value.items():
            normalized = key.casefold().replace('-', '_')
            secret = normalized in SECRET_FIELDS or normalized.endswith(('_api_key', '_access_token', '_refresh_token', '_password', '_client_secret'))
            if secret and child not in (None, '', False):
                raise ValueError(f'Inline credential field in {location}; use a credential file or environment reference')
            reject_credentials(child, location)
    elif isinstance(value, list):
        for child in value:
            reject_credentials(child, location)


def read_settings(path):
    regular_path(path)
    with path.open('rb') as source:
        if os.fstat(source.fileno()).st_size > MAX_FILE:
            raise ValueError(f'Settings file is too large: {path}')
        # Keep the read bounded even if an ordinary writer grows this file.
        data = source.read(MAX_FILE + 1)
    if len(data) > MAX_FILE:
        raise ValueError(f'Settings file is too large: {path}')
    return data


def _settings_json(value):
    # Pretty printing can produce many short fragments. Encode directly into
    # the payload rather than keeping all fragments and a joined Unicode copy.
    import io

    output = io.BytesIO()
    encoder = json.JSONEncoder(ensure_ascii=False, indent=2)
    try:
        for part in encoder.iterencode(value):
            if len(part) <= 65536:
                output.write(part.encode())
            else:
                # One large text value can itself be a single fragment.
                for start in range(0, len(part), 65536):
                    output.write(part[start:start + 65536].encode())
    except UnicodeEncodeError:
        # Preserve the full-document position for an invalid escaped surrogate.
        output.close()
        return (encoder.encode(value) + '\n').encode()
    output.write(b'\n')
    return output.getvalue()


def _preferences_json(preferences, *, destination=None):
    """Export no window state; on restore only the destination supplies it."""
    current = None
    if destination is not None:
        try:
            current = json.loads(read_settings(destination)) if destination.exists() else {}
        except (json.JSONDecodeError, UnicodeDecodeError) as error:
            raise ValueError(f'Cannot preserve window state from {destination}: invalid JSON') from error
        if not isinstance(preferences, dict) or not isinstance(current, dict):
            raise ValueError(f'Expected a JSON object for Desktop preferences: {destination}')
        check_schema(current, destination, PREFERENCES_SCHEMA_VERSION)
    for key in WINDOW_STATE:
        preferences.pop(key, None)
    if current:
        # Keep local paths as written, in stable file order.
        preferences.update((key, value) for key, value in current.items() if key in WINDOW_STATE)
    return _settings_json(preferences)


def _export_data(path, preferences_source, *, agent):
    data = read_settings(path)
    suffix = path.suffix
    if suffix in ('.json', '.toml'):
        decoded = structured(data, suffix)
        if agent:
            check_schema(decoded, path, PROFILE_SCHEMA_VERSION)
        reject_credentials(decoded, path)
        if suffix == '.json' and path == preferences_source:
            check_schema(decoded, path, PREFERENCES_SCHEMA_VERSION)
            return _preferences_json(decoded)
        del decoded
    # If preferences.json is a directory, retain the old bytes decoder for its files.
    if preferences_source is not None:
        return _preferences_json(json.loads(data))
    return data


@contextmanager
def staged_settings_file(destination, publish):
    import tempfile

    draft = tempfile.NamedTemporaryFile('wb', prefix='.settings-', dir=destination.parent, delete=False)
    try:
        with draft:
            yield draft
        publish(draft.name, destination)
    except BaseException as failure:
        try:
            Path(draft.name).unlink(missing_ok=True)
        except OSError as error:
            failure.add_note(f'Could not remove {draft.name}: {error}')
        raise
    else:
        Path(draft.name).unlink(missing_ok=True)


def checked_archive_total(total, name, size):
    """Bound the bytes actually stored, including the manifest itself."""
    if size > MAX_FILE:
        raise ValueError(f'Invalid archive member: {name}')
    total += size
    if total > MAX_TOTAL:
        raise ValueError('Archive exceeds the settings size limit')
    return total


def settings_tree(root, *, excluded=frozenset(), suffix=None):
    # A partial scan must not produce an incomplete backup or a permanent
    # policy marker. Only exports allow inaccessible excluded subtrees.
    def failed(error):
        if excluded and error.filename and excluded.intersection(Path(error.filename).relative_to(root).parts):
            return
        raise error

    for directory, folders, files in os.walk(root, onerror=failed):
        parent = Path(directory)
        entries = (*folders, *files)
        if excluded:
            # Keep direct entries for validation, but never scan excluded descendants.
            folders[:] = [name for name in folders if name not in excluded]
        for name in entries:
            if suffix is None or os.path.normcase(name).endswith(suffix):
                yield parent / name


def publish_new_archive(staged, destination):
    """Claim an absent export path without requiring hard links on Linux."""
    import errno

    try:
        os.link(staged, destination)
        return
    except OSError as error:
        if sys.platform != 'linux' or error.errno not in (errno.EPERM, errno.EOPNOTSUPP, errno.EMLINK, errno.ENOSYS):
            raise
        # Match the installer's no-replace fallback on filesystems without
        # hard links. The closed draft already lives beside its destination.
        try:
            import ctypes
            rename = ctypes.CDLL(None, use_errno=True).renameat2
        except (ImportError, AttributeError):
            raise error from None
        at_fdcwd, no_replace = -100, 1
        rename.argtypes = (ctypes.c_int, ctypes.c_char_p, ctypes.c_int, ctypes.c_char_p, ctypes.c_uint)
        rename.restype = ctypes.c_int
        if rename(at_fdcwd, os.fsencode(staged), at_fdcwd, os.fsencode(destination), no_replace):
            code = ctypes.get_errno()
            raise OSError(code, os.strerror(code), staged, None, destination) from error


def export_archive(args):
    import hashlib
    import io
    import tarfile

    home, locations, _ = roots(args)
    files = {}
    total = 0
    for kind, items in SECTIONS.items():
        for item in items:
            source = locations[kind] / item
            try:
                mode = source.lstat().st_mode
            except (FileNotFoundError, NotADirectoryError):
                continue  # This optional settings section does not exist.
            if stat.S_ISLNK(mode):
                raise ValueError(f'Symlink is not supported: {source}')
            candidates = sorted(settings_tree(source, excluded=EXCLUDED)) if stat.S_ISDIR(mode) else [source]
            preferences_source = source if kind == 'desktop' and item == 'preferences.json' else None
            for path in candidates:
                if path.is_symlink():
                    raise ValueError(f'Symlink is not supported: {path}')
                relative = path.relative_to(locations[kind])
                if path.is_dir() or EXCLUDED.intersection(relative.parts):
                    continue
                name = f'files/{kind}/{relative.as_posix()}'
                data = _export_data(path, preferences_source, agent=kind == 'agent')
                total = checked_archive_total(total, name, len(data))
                files[name] = data
    if not files:
        raise ValueError('No Proteus settings found')
    manifest = {
        'schema': SCHEMA,
        'home': str(home),
        'roots': {key: str(value) for key, value in locations.items()},
        'files': {name: hashlib.sha256(data).hexdigest() for name, data in files.items()},
    }
    manifest_data = (json.dumps(manifest, indent=2) + '\n').encode()
    checked_archive_total(total, 'manifest.json', len(manifest_data))
    destination = args.archive.expanduser().absolute()
    regular_path(destination)
    if destination.exists():
        raise ValueError(f'Archive already exists: {destination}')
    destination.parent.mkdir(parents=True, exist_ok=True)
    # Keep exclusive publication, but write the archive through the original descriptor.
    with (staged_settings_file(destination, publish_new_archive) as draft,
          tarfile.open(draft.name, 'w:gz', fileobj=draft) as archive):
        for name, data in [('manifest.json', manifest_data), *files.items()]:
            entry = tarfile.TarInfo(name)
            entry.mode = 0o600
            entry.size = len(data)
            archive.addfile(entry, io.BytesIO(data))
    print(f'Exported {len(files)} settings files to {destination}')


def read_archive(path):
    import hashlib
    import tarfile

    files = {}
    total = 0
    # We already track member paths in files and extract regular members by TarInfo.
    options = {'stream': True} if sys.version_info >= (3, 13) else {}
    with tarfile.open(path, 'r:gz', **options) as archive:
        for member in archive:
            if not member.isfile() or member.name in files:
                raise ValueError(f'Invalid archive member: {member.name}')
            if member.name != 'manifest.json' and not allowed(member.name):
                raise ValueError(f'Unexpected archive path: {member.name}')
            total = checked_archive_total(total, member.name, member.size)
            files[member.name] = archive.extractfile(member).read()
    manifest = json.loads(files.pop('manifest.json'))
    if manifest['schema'] != SCHEMA or set(manifest['roots']) != set(SECTIONS):
        raise ValueError('Unsupported settings manifest')
    if set(files) != set(manifest['files']):
        raise ValueError('Archive and manifest file lists differ')
    for name, data in files.items():
        if hashlib.sha256(data).hexdigest() != manifest['files'][name]:
            raise ValueError(f'Checksum mismatch: {name}')
    return manifest, files


def relocate(data, suffix, mappings, *, preferences_at=None, profile_at=None):
    needs_round_trip = False

    def path_value(value):
        nonlocal needs_round_trip
        for source, destination in mappings:
            if value == source or value.startswith(source + '/'):
                moved = destination + value[len(source):]
                needs_round_trip |= moved != value
                return moved
        return value

    def visit(value):
        nonlocal needs_round_trip
        if isinstance(value, dict):
            moved = {}
            for key, child in value.items():
                target = path_value(key)
                if target in moved:
                    raise ValueError(f'Cannot relocate settings: multiple keys map to the same path {target!r}')
                moved[target] = visit(child)
            return moved
        if isinstance(value, list):
            # The decoder owns this list. Replace each row as we go so earlier
            # source subtrees need not survive the whole relocation.
            for index, child in enumerate(value):
                value[index] = visit(child)
            return value
        if isinstance(value, str):
            return path_value(value)
        # Preserve the comparison of separately decoded NaNs.
        needs_round_trip |= isinstance(value, float) and value != value
        return value

    if suffix not in ('.json', '.toml'):
        return data
    value = structured(data, suffix)
    if preferences_at is not None:
        check_schema(value, 'archive preferences.json', PREFERENCES_SCHEMA_VERSION)
    if profile_at is not None:
        check_schema(value, f'archive profile for {profile_at}', PROFILE_SCHEMA_VERSION)
        if profile_at.exists():
            current = structured(read_settings(profile_at), suffix)
            check_schema(current, profile_at, PROFILE_SCHEMA_VERSION)
    reject_credentials(value, 'archive')
    if suffix == '.json':
        value = visit(value)
        if preferences_at is not None:
            return _preferences_json(value, destination=preferences_at)
        return _settings_json(value)

    def literal(match):
        token = match.group()
        if token.startswith('#'):
            return token
        # Simple printable ASCII strings need no TOML escape decoding.
        if (not token.startswith(('"""', "'''"))
                and token.isascii() and token.isprintable() and '\\' not in token):
            original = token[1:-1]
        else:
            original = tomllib.loads('value = ' + token)['value']
        moved = path_value(original)
        return json.dumps(moved, ensure_ascii=False) if moved != original else token

    text = TOML_STRING.sub(literal, data.decode('utf-8'))
    # Parse an edited spelling before inspecting the semantic rewrite, as before.
    parsed = tomllib.loads(text) if needs_round_trip else None
    expected = visit(value)
    if not needs_round_trip:
        return data
    if (tomllib.loads(text) if parsed is None else parsed) != expected:
        raise ValueError('Cannot safely relocate this TOML representation')
    return text.encode()


def profile_directories(agent):
    return agent / 'configs', agent / 'opencode-go/configs'


def is_profile_filename(name):
    return name == 'config.toml' or name.endswith('.config.toml')


def profile_storage(path, data_by_path, home, *, doc, profiles, memo=None):
    # A single ordered path → remaining includes stack is also the cycle guard.
    # Cache only facts parsed from the immutable input bytes, never a branch
    # result or a live include. Still resolve and visit every edge in order.
    pending = {}
    selected = declared = False
    shadow = None
    while True:
        if path in pending:
            raise ValueError(f'Circular config include: {path}')
        immutable = path in data_by_path
        facts = memo.get(path) if memo is not None and immutable and doc is None else None
        if facts is None:
            if doc is None:
                data = data_by_path[path] if immutable else read_settings(path)
                doc = structured(data, path.suffix)
            check_schema(doc, path, PROFILE_SCHEMA_VERSION)
            local = 'session_storage' in doc.get('modules', {})
            components = doc.get('components', {})
            declares = 'session-storage' in components or any(
                'session_storage' in component.get('exports', {}) for component in components.values()
            )
            entries = () if local else doc.get('include', ())
            if isinstance(entries, str):
                entries = (entries,)
            facts = local, declares, entries
            if memo is not None and immutable and isinstance(entries, (tuple, list)):
                if all(isinstance(entry, str) for entry in entries):
                    facts = memo[path] = local, declares, tuple(entries)
        local_selection, declares, entries = facts
        declared |= declares
        if local_selection:
            selected = True  # Skip this file's includes, not its siblings.
            shadow = None
        else:
            # Core merges siblings left to right. A later profile without its
            # own selection will acquire a default, unless it inherits one too.
            if selected and path in profiles:
                shadow = path
            pending[path] = iter(entries)

        while pending:
            parent = next(reversed(pending))
            try:
                entry = next(pending[parent])
            except StopIteration:
                pending.popitem()
                continue
            # Match Core's home aliases, without general environment expansion.
            prefix, _, relative = entry.partition('/')
            include = home / relative if prefix in ('~', '$HOME', '${HOME}') else parent.parent / entry
            path, doc = include.resolve(), None
            break
        else:
            return selected, declared, shadow


def with_session_storage(path, data_by_path, home, *, profiles=(), memo=None):
    data = data_by_path[path]
    expected = structured(data, path.suffix)
    selected, declared, shadow = profile_storage(path, data_by_path, home, doc=expected, profiles=profiles, memo=memo)
    if shadow is not None:
        raise ValueError(f'{path}: upgrading {shadow} would override inherited storage; '
                         'choose modules.session_storage explicitly')
    if selected:
        return data
    if declared:
        raise ValueError(f'{path}: choose an existing storage export in modules.session_storage')
    text = data.decode('utf-8')
    has_modules = 'modules' in expected
    modules = expected.setdefault('modules', {})
    had_modules = bool(modules)
    modules['session_storage'] = 'conversation'
    component = tomllib.loads(STORAGE_COMPONENT)['components']
    expected.setdefault('components', {}).update(component)
    first_ending = re.search(r'\r?\n', text)
    newline = first_ending[0] if first_ending else '\n'

    def attempt(key, *, dotted=False):
        header = re.search(rf'(?m)^[ \t]*\[[ \t]*{key}[ \t]*\][ \t]*(?:#[^\r\n]*)?(?=(\r?\n|$))', text)
        inline = re.search(rf'(?m)^[ \t]*{key}[ \t]*=[ \t]*\{{', text)
        ending = (header[1] if header else None) or newline
        field = 'session_storage = "conversation"'
        if dotted:
            updated = 'modules.' + field + ending + text
        elif header:
            updated = text[:header.end()] + ending + field + text[header.end():]
        elif inline:
            updated = text[:inline.end()] + field + (', ' if had_modules else '') + text[inline.end():]
        else:
            updated = text.rstrip() + ending * 2 + '[modules]' + ending + field
        updated = updated.rstrip() + ending * 2 + STORAGE_COMPONENT.lstrip().replace('\n', ending)
        try:
            return updated.encode() if tomllib.loads(updated) == expected else None
        except tomllib.TOMLDecodeError:
            return None

    updated = attempt('modules')
    if updated is None and has_modules:
        # Try other legal spellings only if the existing writer failed.
        updated = attempt(r"""(?:"modules"|'modules')""") or attempt('modules', dotted=True)
    if updated is None:
        raise ValueError(f'{path}: add session storage to this TOML profile manually')
    return updated


def storage_updates(original, home, *, profiles=None):
    # Resolve every include against the same input, never an earlier rewrite.
    # Resolve ".." in lookup keys like the include walker, not in write paths.
    def key(path):
        return path.resolve() if '..' in path.parts else path

    targets = {key(path): path for path in (original if profiles is None else profiles)}
    if any(identity != path for identity, path in targets.items()):
        source = {key(path): data for path, data in original.items()}
        if len(source) != len(original):
            raise ValueError('Multiple settings files resolve to the same destination')
    else:
        source = original
    memo = {}
    return {path: with_session_storage(identity, source, home, profiles=targets, memo=memo)
            for identity, path in targets.items()}


def restore_archive(args):
    manifest, files = read_archive(args.archive)
    home, locations, state = roots(args)
    mappings = sorted([(source, str(locations[kind])) for kind, source in manifest['roots'].items()]
                      + [(manifest['home'], str(home))], key=lambda pair: len(pair[0]), reverse=True)
    if any(not Path(source).is_absolute() or source == '/' for source, _ in mappings):
        raise ValueError('Invalid source roots')
    data_by_path = {}
    for name in files:
        parts = PurePosixPath(name).parts
        destination = locations[parts[1]].joinpath(*parts[2:])
        regular_path(destination)
        preferences_at = destination if name == 'files/desktop/preferences.json' else None
        data_by_path[destination] = relocate(
            files[name], destination.suffix, mappings, preferences_at=preferences_at,
            profile_at=destination if parts[1] == 'agent' else None,
        )
        # Drop the validated source payload without changing member order.
        files[name] = None
    profile_dirs = profile_directories(locations['agent'])
    profiles = (path for path in data_by_path
                if path.parent in profile_dirs and is_profile_filename(path.name))
    data_by_path.update(storage_updates(data_by_path, home, profiles=profiles))
    destinations = len(data_by_path)
    # Preserve member validation order, but never write one member over another.
    # Archive names are canonical; aliases with '..' can only come from the roots.
    if (destinations != len(files)
            or (any('..' in location.parts for location in locations.values())
                and len({os.path.normpath(path) for path in data_by_path}) != destinations)):
        raise ValueError('Multiple settings files resolve to the same destination')
    apply_settings(state, data_by_path, args.dry_run)


def with_native_go(data):
    if b'proteus-opencode-module' not in data:
        return data
    text = data.decode('utf-8')
    expected = tomllib.loads(text)
    if expected.get('include'):
        return data
    component = expected.get('components', {}).get('opencode-model', {})
    config = expected.get('module_config', {}).get('model', {}).get('opencode', {})
    if (component.get('command') != 'proteus-opencode-module'
            or component.get('exports') != {'model': {'opencode': {}}}
            or config.get('provider') != 'opencode-go'
            or config.keys() - {'provider', 'api_key', 'database_path'}):
        return data
    # Rewrite only the stock spelling and preserve each section's line ending.
    text = re.sub(r'(?m)^([ \t]*\[components\.opencode-model\]\r?\ncommand = )"proteus-opencode-module"',
                  r'\1"proteus-model-pack-module"', text, count=1)
    text = re.sub(r'(?m)^([ \t]*\[module_config\.model\.opencode\])(\r?\n)',
                  r'\1\2implementation = "opencode_go"\2', text, count=1)
    config['implementation'] = 'opencode_go'
    component['command'] = 'proteus-model-pack-module'
    return text.encode('utf-8') if tomllib.loads(text) == expected else data


def mark_stock_workers(components, stock, option):
    """Mark only launches matching the bundled option and export definitions."""
    updated = set()
    for name, component in components.items():
        reference = stock.get(name, {})
        if reference.get(option) is not True:
            continue
        if {k: v for k, v in reference.items() if k not in (option, 'exports')} != {
            k: v for k, v in component.items() if k != 'exports'
        }:
            continue
        exports = component.get('exports', {})
        if exports and all(
            entries and all(reference['exports'].get(slot, {}).get(key) == value
                            for key, value in entries.items())
            for slot, entries in exports.items()
        ):
            component[option] = True
            updated.add(name)
    return updated


def matches_stock_hook_component(component, stock):
    def without_transport_tuning(binding):
        binding = dict(binding)
        binding.pop('release_when_idle', None)
        if isinstance(binding.get('transport'), dict):
            transport = dict(binding.pop('transport'))
            transport.pop('max_frame_bytes', None)
            if transport:
                binding['transport'] = transport
        return binding

    component = without_transport_tuning(component)
    stock = without_transport_tuning(stock)
    if component == stock:
        return True
    # Older stock profiles may expose only the first hook from the same worker.
    exports = component.get('exports', {})
    stock_exports = stock.get('exports', {})
    if exports.keys() != {'hook'} or stock_exports.keys() != {'hook'}:
        return False
    hooks = exports['hook']
    return (component == {**stock, 'exports': exports} and bool(hooks)
            and all(name in stock_exports['hook'] and stock_exports['hook'][name] == spec
                    for name, spec in hooks.items()))


def with_stock_policies(data, stock_path, *, load_stock=tomllib.loads):
    """Apply lifecycle settings, then match hooks against the accepted profile."""
    profile = None
    unwritten = set()
    for option in ('release_when_idle', 'release_after_discovery'):
        if re.search(rb'(?m)^\[components\.[\w-]+\]\r?\n' + option.encode() + rb'\s*=', data):
            continue
        if not stock_path.is_file():
            continue
        if profile is None:
            text = data.decode('utf-8')
            profile = tomllib.loads(text)
        components = profile.get('components', {})
        if profile.get('include') or any(option in c for c in components.values()):
            continue
        stock = load_stock(stock_path.read_text(encoding='utf-8')).get('components', {})
        updated = mark_stock_workers(components, stock, option)
        if not updated:
            continue
        result = re.sub(r'(?m)^\[components\.([\w-]+)\](\r?\n)',
                        lambda m: m[0] + (option + ' = true' + m[2] if m[1] in updated else ''), text)
        try:
            checked = tomllib.loads(result)
        except tomllib.TOMLDecodeError:
            checked = None
        # Never pass tentative flags on to the next option or hook check.
        if checked != profile:
            unwritten.update(updated)
            profile = None
        else:
            data, text, profile = result.encode('utf-8'), result, checked

    return with_stock_hook_events(data, stock_path, profile=profile, load_stock=load_stock,
                                  unwritten=unwritten)


def stock_hook_events(profile, stock, unwritten=()):
    modules = profile.get('modules', {})
    if profile.get('include') or not modules.get('hooks') or 'hook_events' in modules:
        return {}
    stock_events = stock.get('modules', {}).get('hook_events', {})
    events = {}
    for name, component in profile.get('components', {}).items():
        reference = stock.get('components', {}).get(name, {})
        if name in unwritten or not matches_stock_hook_component(component, reference):
            continue
        for hook in component.get('exports', {}).get('hook', {}):
            if hook in modules['hooks'] and hook in stock_events:
                events[hook] = stock_events[hook]
    if events:
        modules['hook_events'] = events
    return events


def with_stock_hook_events(data, stock_path, *, profile=None, load_stock=tomllib.loads, unwritten=()):
    """Add missing stock subscriptions without changing worker lifecycle settings."""
    if b'hooks' not in data or not stock_path.is_file():
        return data
    text = data.decode('utf-8')
    if profile is None:
        profile = tomllib.loads(text)
    check_schema(profile, stock_path, PROFILE_SCHEMA_VERSION)
    if profile.get('include'):
        return data
    stock = load_stock(stock_path.read_text(encoding='utf-8'))
    check_schema(stock, stock_path, PROFILE_SCHEMA_VERSION)

    def insert(section, header, events):
        if not events:
            return section
        return re.sub(rf'(?m)^\[{re.escape(header)}\](\r?\n)',
                      lambda match: match[0] + ''.join(
                          f'hook_events.{json.dumps(hook)} = {json.dumps(kinds)}{match[1]}'
                          for hook, kinds in events.items()), section, count=1)

    roles = profile.get('agent_control', {}).get('roles', [])
    if roles:
        sections = re.split(r'(?m)(?=^\[\[agent_control\.roles\]\]\r?$)', text)
        if len(sections) != len(roles) + 1:
            return data
        stock_roles = {role['name']: role['config'] for role in stock.get('agent_control', {}).get('roles', [])
                       if isinstance(role.get('config'), dict) and 'name' in role}
        for index, role in enumerate(roles, start=1):
            config = role.get('config')
            if isinstance(config, dict):
                reference = stock_roles.get(role.get('name'), stock)
                sections[index] = insert(sections[index], 'agent_control.roles.config.modules',
                                         stock_hook_events(config, reference))
        text = ''.join(sections)
    result = insert(text, 'modules', stock_hook_events(profile, stock, unwritten)).encode('utf-8')
    if result == data:
        return data
    return result if tomllib.loads(result.decode('utf-8')) == profile else data


STOCK_TOOL_POLICY_LINE = re.compile(
    rb'(?m)^(?:(?P<discovery>release_after_discovery = true)'
    rb'|(?P<hooks>hook_events\.(?:working_context|codex_compact|codex_base_instructions'
    rb'|opencode_prompt|opencode_compact) = \[[^\n]*\]))\n'
)
STOCK_MODEL_IDLE_LINE = re.compile(rb'(?m)^http_model_idle_ms = [1-9][0-9]*\r?\n')
STOCK_MODEL_WARM_LINE = re.compile(rb'(?m)^http_model_warm_limit = [1-9][0-9]*\r?\n')


def stock_model_policies(template):
    """Validate both generations. Text inside prompts must not count as policy."""
    no_limit = STOCK_MODEL_WARM_LINE.sub(b'', template)
    before = STOCK_MODEL_IDLE_LINE.sub(b'', no_limit)
    if before == no_limit:
        return False, False
    expected = structured(template, '.toml')
    for component in expected.get('components', {}).values():
        if 'http_model_warm_limit' in component:
            limit = component.pop('http_model_warm_limit')
            if (type(limit) is not int or not 0 < limit <= 0xffff
                    or 'http_model_idle_ms' not in component):
                return False, False
    if structured(no_limit, '.toml') != expected:
        return False, False
    for component in expected.get('components', {}).values():
        if 'http_model_idle_ms' in component:
            delay = component.pop('http_model_idle_ms')
            if (type(delay) is not int or not 0 < delay <= 0xffff_ffff
                    or component.get('release_when_idle')
                    or component.get('exports', {}).keys() != {'model'}):
                return False, False
    if structured(before, '.toml') != expected:
        return False, False
    return True, no_limit != template


def stock_tool_policy_updates(installed, bundled, *, recover_partial=False, tools=True,
                              model_idle=False, model_warm=False):
    """Refresh only byte-identical copies of earlier bundled profiles."""
    updates = {}
    for source in settings_tree(bundled, suffix='.toml'):
        model_profile = ((model_idle or model_warm) and source.parent == bundled
                         and is_profile_filename(source.name))
        if not tools and not model_profile:
            continue
        template = source.read_bytes()
        previous = set()
        if tools:
            previous.add(STOCK_TOOL_POLICY_LINE.sub(b'', template))
        if tools and recover_partial:
            # The original launcher could install one policy and mark both done.
            for policy in ('discovery', 'hooks'):
                previous.add(STOCK_TOOL_POLICY_LINE.sub(
                    lambda line: b'' if line.lastgroup == policy else line[0], template,
                ))
        if model_profile:
            idle, warm = stock_model_policies(template)
            # Walk back through shipped versions, never a limit without a timeout.
            variants = [template, *previous]
            if warm and model_warm:
                variants = [STOCK_MODEL_WARM_LINE.sub(b'', data) for data in variants]
                previous.update(variants)
            if idle and model_idle and (not warm or model_warm):
                previous.update(STOCK_MODEL_IDLE_LINE.sub(b'', data) for data in variants)
        previous.discard(template)
        if not previous:
            continue
        target = installed / source.relative_to(bundled)
        if (target.is_file() and target.stat().st_size in {len(data) for data in previous}
                and target.read_bytes() in previous):
            # Only policy lines differ. Source and target have the same revision.
            check_schema(structured(template, source.suffix), target, PROFILE_SCHEMA_VERSION)
            updates[target] = template
    return updates


def upgrade_stock_tool_policies(args):
    _, locations, state = roots(args)
    installed = locations['agent'] / 'configs'
    bundled = Path(__file__).parent / 'configs'
    if installed.resolve() == bundled.resolve():
        return
    # A previous launcher could create v1 before the bundle supplied the policies.
    marker = installed / '.stock-tool-policies-v3'
    idle_marker = installed / '.stock-model-idle-v1'
    warm_marker = installed / '.stock-model-warm-v1'
    if marker.exists() and idle_marker.exists() and warm_marker.exists():
        return
    # Desktop and the bundled Core profiles can be updated independently.
    # An older or partial bundle must not consume the one-time migration.
    try:
        default = (bundled / 'config.toml').read_bytes()
    except FileNotFoundError:
        return
    tools = (not marker.exists()
             and {line.lastgroup for line in STOCK_TOOL_POLICY_LINE.finditer(default)} == {'discovery', 'hooks'})
    idle, warm = stock_model_policies(default)
    model_idle = not idle_marker.exists() and idle
    model_warm = not warm_marker.exists() and warm
    if not tools and not model_idle and not model_warm:
        return
    updates = stock_tool_policy_updates(
        installed, bundled, recover_partial=(installed / '.stock-tool-policies-v1').is_file(),
        tools=tools, model_idle=model_idle, model_warm=model_warm,
    )
    incomplete = False
    hook_profiles = installed.glob('*.toml') if tools else ()
    for target in hook_profiles:
        stock = bundled / target.name
        if not is_profile_filename(target.name) or not stock.is_file():
            continue
        try:
            source = updates[target] if target in updates else read_settings(target)
            migrated = with_stock_hook_events(source, stock)
        except (tomllib.TOMLDecodeError, UnicodeDecodeError):
            # An editor may still be writing this profile. Keep the sweep
            # retryable without blocking migration of the other valid profiles.
            incomplete = True
            continue
        except ValueError:
            continue
        if migrated != source:
            updates[target] = migrated
    apply_settings(state, updates, args.dry_run, action='update')
    if not args.dry_run:
        if tools and not incomplete:
            marker.touch()
        if model_idle:
            idle_marker.touch()
        if model_warm:
            warm_marker.touch()


# Exact decoded System text shipped before and at Core 1da62ee8. Match
# independently of the TOML writer; even one user edit opts the prompt out.
PREVIOUS_CONTEXT_PROMPTS = {
    'e5a8dbdd4054667530b60178b828132d16fb2f359d6ca2127136a3bd08d1737f',
    'a729b9286d0b72d0df984ca40b2dd3fb16bb3c74f1ed7a8de7a4877cb55f4ff4',
}


def with_stock_context_prompt(data, stock_path, *, load_stock=tomllib.loads):
    if not (b'context warnings are automatic' in data or b'You manage your working context.' in data):
        return data
    if not stock_path.is_file():
        return data
    text = data.decode('utf-8')
    profile = tomllib.loads(text)
    if profile.get('include'):
        return data
    stock = load_stock(stock_path.read_text(encoding='utf-8'))

    def prompt(config):
        if not isinstance(config, dict) or 'working_context' not in config.get('modules', {}).get('hooks', []):
            return None
        items = config.get('instructions', [])
        if not isinstance(items, list) or not items or not isinstance(items[0], dict):
            return None
        item = items[0]
        if isinstance(item.get('text'), str) and item == {'kind': 'System', 'priority': 100, 'text': item['text']}:
            return item
        return None

    roles = profile.get('agent_control', {}).get('roles', [])
    sections = re.split(r'(?m)(?=^\[\[agent_control\.roles\]\]\r?$)', text)
    if len(sections) != len(roles) + 1:
        return data
    editor = next((role.get('config') for role in stock.get('agent_control', {}).get('roles', [])
                   if role.get('name') == 'editor'), None)
    pairs = [(0, profile, stock)] + [(i, role.get('config'), editor) for i, role in enumerate(roles, 1)
                                     if role.get('name') == 'editor']
    for i, config, reference in pairs:
        item, target = prompt(config), prompt(reference)
        if not item or not target or sha256(item['text'].encode()).hexdigest() not in PREVIOUS_CONTEXT_PROMPTS:
            continue
        old, new = item['text'], target['text']
        if old == new or '$PROTEUS_MEMORY' not in new:
            continue
        item['text'] = new
        # Desktop writes basic strings; the shipped profile also uses multiline.
        replacements = {json.dumps(old): json.dumps(new)}
        for nl in ('\n', '\r\n'):
            literal = '"""' + nl + old.replace('\n', nl) + '"""'
            replacements[literal] = '"""' + nl + new.replace('\n', nl) + '"""'
        sections[i] = TOML_STRING.sub(lambda m: replacements.get(m[0], m[0]), sections[i])
    result = ''.join(sections)
    if result == text:
        return data
    # Fail closed on ambiguous spellings or a match in another setting.
    try:
        return result.encode() if tomllib.loads(result) == profile else data
    except tomllib.TOMLDecodeError:
        return data


def upgrade_storage(args):
    home, locations, state = roots(args)
    agent = locations['agent']
    if args.archive:
        profiles = [args.archive.expanduser().absolute()]
        if profiles[0].suffix != '.toml':
            raise ValueError(f'{args.operation} expects a TOML profile')
    else:
        profiles = sorted(
            path for directory in profile_directories(agent)
            for path in directory.glob('*.toml') if is_profile_filename(path.name)
        )
    if not profiles:
        raise ValueError('No Proteus TOML profiles found')
    original = {path: read_settings(path.resolve(strict=True)) for path in profiles}
    updated = storage_updates(original, home)
    del original
    if args.operation == 'upgrade-startup':
        stock = Path(__file__).parent / 'configs/config.toml'
        # Keep a fresh read at each use, but don't reparse unchanged stock text.
        load_stock = lru_cache(maxsize=1)(tomllib.loads)
        for path, data in updated.items():
            data = with_stock_policies(with_native_go(data), stock, load_stock=load_stock)
            if path == agent / 'configs/config.toml':
                data = with_stock_context_prompt(data, stock, load_stock=load_stock)
            updated[path] = data
    apply_settings(state, updated, args.dry_run, action='update')


def _changed_settings(data_by_path):
    buffer = None
    prepared = []
    for path, data in data_by_path.items():
        if path.exists():
            with path.open('rb') as stream:
                if buffer is None:
                    buffer = memoryview(bytearray(64 * 1024))
                offset = 0
                matches = True
                # A late read error must abort the batch even after a mismatch.
                while count := stream.readinto(buffer):
                    matches = matches and data.startswith(buffer[:count], offset)
                    offset += count
            if matches and offset == len(data):
                continue
        prepared.append((path, data))
    return prepared


def _restore_setting(destination, saved, installed):
    try:
        current = destination.lstat()
    except FileNotFoundError:
        if saved is None:
            return
        raise
    # Best effort: don't undo a newer atomic save, in-place edit or file removal.
    if (not os.path.samestat(current, installed)
            or (current.st_mode, current.st_size, current.st_mtime_ns)
            != (installed.st_mode, installed.st_size, installed.st_mtime_ns)):
        raise OSError('Settings changed after publication; keeping the current path')
    if saved is None:
        destination.unlink(missing_ok=True)
        return
    import errno
    import shutil

    try:
        os.replace(saved, destination)
    except OSError as error:
        if error.errno != errno.EXDEV:
            raise
        # Publish on the config mount; keep the state-side backup for recovery.
        with staged_settings_file(destination, os.replace) as draft:
            draft.close()
            shutil.copy2(saved, draft.name)


def apply_settings(state_dir, data_by_path, dry_run, action='restore'):
    prepared = _changed_settings(data_by_path)
    for path, _ in prepared:
        regular_path(path)
    if dry_run:
        print(f'Would {action} {len(prepared)} settings files')
        return
    past = 'Restored' if action == 'restore' else 'Updated'
    if not prepared:
        print(f'{past} 0 settings files')
        return

    # The startup migration usually finds no files to write.
    import shutil

    backup = state_dir / 'Proteus-settings-backups' / datetime.now(timezone.utc).strftime('%Y%m%dT%H%M%S.%fZ')
    backup.mkdir(parents=True, mode=0o700)
    written = []

    def write(path, data, previous=None):
        def publish(draft, destination):
            # Include an interrupted rename if it consumed the temporary file.
            written.append((destination, previous, os.lstat(draft)))
            try:
                os.replace(draft, destination)
            except BaseException:
                if os.path.lexists(draft):
                    written.pop()
                raise

        with staged_settings_file(path, publish) as draft:
            draft.write(data)

    try:
        for index, (destination, data) in enumerate(prepared):
            saved = backup / str(index) if destination.exists() else None
            if saved is not None:
                shutil.copy2(destination, saved)
                saved.chmod(0o600)
            destination.parent.mkdir(parents=True, exist_ok=True)
            write(destination, data, saved)
        manifest = {str(saved): str(path) for path, saved, _ in written if saved}
        write(backup / 'manifest.json', (json.dumps(manifest, indent=2) + '\n').encode())
    except BaseException as failure:
        for destination, saved, installed in reversed(written):
            try:
                _restore_setting(destination, saved, installed)
            except OSError as error:
                if saved is None:
                    recovery = 'check whether the new file remains'
                elif os.path.lexists(saved):
                    recovery = f'previous file retained at {saved}'
                else:
                    recovery = 'backup no longer present; verify the destination'
                failure.add_note(f'Rollback failed for {destination}: {error}; {recovery}')
        raise
    print(f'{past} {len(prepared)} settings files')
    print(f'Previous files backed up at {backup}')


def main(argv=None):
    operations = {
        'export': export_archive,
        'restore': restore_archive,
        'upgrade-storage': upgrade_storage,
        'upgrade-startup': upgrade_storage,
        'upgrade-stock-tool-policies': upgrade_stock_tool_policies,
    }
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('operation', choices=operations)
    parser.add_argument('archive', type=Path, nargs='?', metavar='ARCHIVE_OR_PROFILE')
    parser.add_argument('--home', type=Path, help='home for a staged or alternate user')
    parser.add_argument('--agent-config', type=Path)
    parser.add_argument('--desktop-config', type=Path)
    parser.add_argument('--dry-run', action='store_true', help='show changes without writing')
    args = parser.parse_args(argv)
    uses_archive = args.operation in ('export', 'restore')
    if uses_archive and args.archive is None:
        parser.error('export and restore require an archive path')
    if args.operation == 'upgrade-stock-tool-policies' and args.archive is not None:
        parser.error('upgrade-stock-tool-policies updates the config root and does not accept a profile; use --agent-config DIR')
    if args.dry_run and args.operation == 'export':
        parser.error('--dry-run does not apply to export')
    errors = (OSError, ValueError, KeyError)
    if uses_archive:
        from tarfile import TarError

        errors += (TarError,)
    try:
        operations[args.operation](args)
    except errors as error:
        parser.exit(1, '\n'.join([str(error), *getattr(error, '__notes__', ())]) + '\n')


if __name__ == '__main__':
    main()
