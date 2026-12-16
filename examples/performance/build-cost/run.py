#!/usr/bin/env python3
"""Measure ordinary portable release builds without deleting incremental caches."""
import argparse
from contextlib import chdir
import hashlib
import importlib.util
import json
import math
import os
from pathlib import Path
import re
import signal
import stat
import subprocess
import sys
import tempfile
import time


ROOT = Path(__file__).resolve().parents[3]


def save(path, value):
    # A failed later run must not truncate an earlier, complete checkpoint.
    with tempfile.TemporaryDirectory(dir=path.parent) as work:
        staged = Path(work) / path.name
        with staged.open('w') as output:
            json.dump(value, output, ensure_ascii=False, indent=2)
            output.write('\n')
        try:
            mode = path.stat().st_mode
        except FileNotFoundError:  # First checkpoint in this new output directory.
            pass
        else:
            staged.chmod(mode & 0o777)
        staged.replace(path)


def capture(command, cwd, env=None):
    return subprocess.run(command, cwd=cwd, env=env, check=True, capture_output=True, text=True).stdout


def revision(path):
    return {
        'root': str(path), 'head': capture(['git', 'rev-parse', 'HEAD'], path).strip(),
        'changes': capture(['git', 'status', '--porcelain'], path).splitlines(),
    }


def complexity(path, env=None):
    metadata = json.loads(capture(['cargo', 'metadata', '--locked', '--offline', '--format-version', '1',
                                  '--filter-platform', 'x86_64-unknown-linux-gnu'], path, env))
    nodes = metadata['resolve']['nodes']
    members = set(metadata['workspace_members'])
    return {
        'workspace_packages': len(members), 'resolved_packages': len(nodes),
        'dependency_edges': sum(len(node['deps']) for node in nodes),
        'scope': 'Cargo resolve for x86_64 Linux, including dev/build dependencies; not a count of freshly compiled crates',
        'workspace_targets': {
            package['name']: [target['name'] for target in package['targets'] if 'bin' in target['kind']]
            for package in metadata['packages'] if package['id'] in members
        },
    }


def artifact(path):
    files = size = 0
    bin_dir = path / 'bin'
    regular_bins = {}
    for item in path.rglob('*'):
        try:
            entry = item.lstat()  # Count regular file entries, not symlink targets.
        except (FileNotFoundError, NotADirectoryError):
            continue
        if stat.S_ISREG(entry.st_mode):
            files += 1
            size += entry.st_size
            if item.parent == bin_dir:
                regular_bins[item.name] = entry.st_size
    # Keep bin's directory order and follow aliases not counted above.
    binaries = {}
    for item in bin_dir.iterdir():
        if item.name in regular_bins:
            binaries[item.name] = regular_bins[item.name]
        elif item.is_file():
            binaries[item.name] = item.stat().st_size
    return {'files': files, 'bytes': size, 'binaries': binaries}


def source_checks(manifest, components, inputs):
    """Compare declared revisions only for inputs used by this build, not reused binaries."""
    from component_names import SOURCE_NAMES, built_sources

    def compare(name, output):
        source = inputs[name]
        if not isinstance(output, dict) or not output.get('commit'):
            return 'unknown'
        if source['head'] != output['commit']:
            return 'different_head'
        if source['changes'] or output.get('dirty') is True:
            return 'dirty'
        return 'same_clean_head' if output.get('dirty') is False else 'unknown'

    sources = manifest['sources']
    checks = {name: compare(name, sources[SOURCE_NAMES[name]]) for name in components}
    if 'tui' in built_sources(components):
        checks['tui'] = compare('tui', sources.get(SOURCE_NAMES['tui']))
    if 'modules' in components:
        # A full build takes the SDK from Core. An old partial manifest without
        # this field says nothing about which SDK was actually copied.
        sdk = manifest.get('module_sdk_source')
        if 'module_sdk_source' not in manifest and 'build_mode' not in manifest:
            sdk = sources[SOURCE_NAMES['core']]
        checks['module_sdk'] = compare('core', sdk)
    return checks


def sampler_record(core_source):
    expected = core_source / 'examples/performance/common/proc_sampler.py'
    spec = importlib.util.find_spec('proc_sampler')
    if not expected.is_file() or spec is None or not spec.origin or Path(spec.origin).resolve() != expected.resolve():
        raise SystemExit(f'Missing or shadowed process sampler at {expected}; check --core-source')
    with expected.open('rb') as source:
        return {'path': str(expected), 'source_sha256': hashlib.file_digest(source, 'sha256').hexdigest()}


def build_log_summary(lines):
    summary = {'cargo_finished': [], 'compiled_packages': [], 'commands': []}
    for raw in lines:
        # Keep splitlines() semantics for progress output without holding the whole log.
        for line in raw.splitlines():
            if re.search(r'Finished `.*profile', line):
                summary['cargo_finished'].append(line.strip())
            if line.lstrip().startswith('Compiling '):
                summary['compiled_packages'].append(line.strip())
            if line.startswith('+ '):
                summary['commands'].append(line)
    return summary


def sample_build(process, recorder, interval):
    while process.poll() is None:
        recorder.sample()
        try:
            process.wait(timeout=interval)
        except subprocess.TimeoutExpired:
            continue
        break
    recorder.sample()


def measure(args, index, environment):
    from proc_sampler import Tree, Recorder
    target = args.output / f'run-{index:02}'
    target.mkdir()
    timing = target / 'time.json'
    command = ['/usr/bin/time', '-q', '-o', str(timing), '-f',
               '{"wall_seconds":%e,"user_seconds":%U,"system_seconds":%S,"max_process_rss_kib":%M,"major_faults":%F,"minor_faults":%R}',
               sys.executable, str(ROOT / 'scripts/portable.py'), '--no-archive', *args.portable_flags]
    started = time.monotonic()
    with (target / 'build.log').open('w') as log:
        process = subprocess.Popen(command, cwd=ROOT, env=environment, stdout=log, stderr=subprocess.STDOUT,
                                   start_new_session=True)
        try:
            tree = Tree(process.pid, root_group='other', classifier=lambda _: 'other')
            with Recorder(tree, target / 'samples.jsonl') as recorder:
                recorder.mark('portable-release', jobs=args.jobs)
                sample_build(process, recorder, args.interval)
        except BaseException:
            try:
                os.killpg(process.pid, signal.SIGTERM)
                process.wait(timeout=10)
            except (ProcessLookupError, subprocess.TimeoutExpired):
                try:
                    os.killpg(process.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                process.wait()  # Reap the launcher after SIGKILL or an already-exited group.
            raise
    wall_seconds = time.monotonic() - started
    with (target / 'build.log').open(errors='replace') as log:
        summary = build_log_summary(log)
    result = {
        'exit_code': process.returncode, 'observed_wall_seconds': wall_seconds,
        'time': json.loads(timing.read_text()) if timing.exists() else None,
        'sampled_tree': tree.totals(),
        **summary,
    }
    if process.returncode == 0:
        import package_record
        from package_publication import update_lock
        from runtime_paths import portable_destination
        bundle = portable_destination(ROOT / 'build/Proteus', forge=bool(environment.get('PROTEUS_FORGE_BINARY')))
        # Observe one published tree after timing, not the input --base. Another
        # updater can win the lock before us, but not halfway through inventory.
        with update_lock(bundle):
            manifest = package_record.read(bundle)
            result['portable'] = {
                'root': str(bundle), **artifact(bundle), 'source_manifest': manifest,
                'source_checks': source_checks(manifest, args.components, args.source_revisions),
            }
    save(target / 'report.json', result)
    return result


def main():
    sys.path.insert(0, str(ROOT / 'scripts'))
    from component_names import COMPONENTS, source_keys

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--core-source', type=Path, default=ROOT.parent / 'Proteus-core')
    parser.add_argument('--jobs', type=int, default=2)
    parser.add_argument('--runs', type=int, default=2)
    parser.add_argument('--interval', type=float, default=.25)
    scope = parser.add_mutually_exclusive_group()
    scope.add_argument('--components', nargs='+', choices=COMPONENTS)
    scope.add_argument('--full', action='store_true')
    parser.add_argument('--base', type=Path, help='ready portable runtime for partial builds')
    args = parser.parse_args()
    args.components = list(COMPONENTS) if args.full else (args.components or ['desktop'])
    args.portable_flags = ['--full'] if args.full else ['--components', *args.components]
    if args.base is not None:
        args.portable_flags += ['--base', str(args.base.resolve())]
    if args.jobs < 1 or args.runs < 1 or not math.isfinite(args.interval) or args.interval <= 0:
        parser.error('jobs/runs must be positive; interval must be finite and positive')
    args.output = args.output.resolve()
    args.core_source = args.core_source.resolve()
    sys.path.insert(1, str(args.core_source / 'examples/performance/common'))
    sampler = sampler_record(args.core_source)
    args.output.mkdir(parents=True, exist_ok=False)
    environment = os.environ.copy()
    environment['CARGO_BUILD_JOBS'] = str(args.jobs)
    sources = {}
    tui = None
    if keys := source_keys(args.components):
        from portable_tui import tui_workspace
        from sources import source_resolver
        # Relative source and target overrides belong to the measured child's cwd.
        with chdir(ROOT):
            resolve = source_resolver()
            sources = {name: resolve(key) for name, key in keys.items()}
            if 'tui' in sources:
                tui = tui_workspace(ROOT, sources['tui'], environment)
    if 'desktop' in args.components:
        sources['desktop'] = ROOT
    source_revisions = {key: revision(path) for key, path in sources.items()}
    args.source_revisions = source_revisions
    record = {
        'process_sampler': sampler,
        'runner_sha256': hashlib.sha256(Path(__file__).read_bytes()).hexdigest(),
        'profile': 'ordinary release per selected workspace Cargo configuration; no archive',
        'components': args.components, 'portable_flags': args.portable_flags,
        'cache': 'existing Cargo/OS caches preserved; later runs have no intentional source changes',
        'jobs': args.jobs, 'interval_seconds': args.interval,
        'cargo_target_dir': environment.get('CARGO_TARGET_DIR'),
        'sources': source_revisions, 'runs': [],
        'measurement_scope': 'wall/CPU from GNU time; max_process_rss is one process, sampled PSS/RSS peaks sum the owned tree',
    }
    save(args.output / 'report.json', record)
    for index in range(1, args.runs + 1):
        result = measure(args, index, environment)
        record['runs'].append(result)
        save(args.output / 'report.json', record)
        if result['exit_code']:
            raise SystemExit(result['exit_code'])
        print(f"Run {index}: {result['time']['wall_seconds']} s, tree peak PSS {result['sampled_tree']['sampled_simultaneous_peaks_kib']['pss_kib']} KiB", flush=True)
    record['complexity'] = {key: complexity(sources[key]) for key in args.components}
    if tui is not None:
        record['complexity']['tui'] = complexity(*tui)
    save(args.output / 'report.json', record)


if __name__ == '__main__':
    main()
