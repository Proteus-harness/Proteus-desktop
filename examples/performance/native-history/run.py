#!/usr/bin/env python3
"""Repeatable synthetic native startup/RAM measurements inside a background display."""
import argparse
from contextlib import ExitStack
import hashlib
import json
import math
import os
from pathlib import Path
import signal
import stat
import statistics
import subprocess
import sys
import time
from urllib.parse import quote
from urllib.request import ProxyHandler, Request, build_opener


# Snapshot validation addresses this process's authenticated loopback backend.
DIRECT = build_opener(ProxyHandler({}))


def sha(path):
    with Path(path).open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


def generation(path):
    info = path.stat()
    return info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns, info.st_ctime_ns


def extension_tree_sha256(root, generations):
    """Fingerprint the ready bundle once; watch its files AND directories between cases."""
    digest = hashlib.sha256()
    pending = [root]
    while pending:
        directory = pending.pop()
        generations[directory] = generation(directory)
        for path in sorted(directory.iterdir()):
            mode = path.lstat().st_mode
            if stat.S_ISDIR(mode):
                pending.append(path)
                content = None
            elif stat.S_ISREG(mode):
                generations[path] = generation(path)
                content = sha(path)
            else:
                raise ValueError(f'expected a self-contained extension bundle, not a link or special file: {path}')
            entry = [path.relative_to(root).as_posix(), mode & 0o111, content]
            digest.update(json.dumps(entry, separators=(',', ':')).encode('ascii') + b'\n')
    return digest.hexdigest()


def verify_inputs(generations):
    # Republishing a portable can replace its mapped files even with identical
    # bytes. Check identity outside each measurement, not SHA-256 in the loop.
    for path, expected in generations.items():
        if generation(path) != expected:
            raise RuntimeError(f'native-history input changed during benchmark: {path}')


def require_single_journal(config, journal):
    sessions = config / 'sessions'
    if (sessions.resolve() != sessions or journal.resolve() != journal
            or not journal.is_file() or list(sessions.rglob('journal.jsonl')) != [journal]):
        raise ValueError('expected only the declared journal in this benchmark case')


def seeded_journal(config, seed, rows):
    if type(seed['rows']) is not int or seed['rows'] != rows:
        raise ValueError('typed seeder returned an unexpected history row count')
    session = Path(seed['session_dir']).resolve()
    sessions = config / 'sessions'
    if session == sessions or not session.is_relative_to(sessions):
        raise ValueError('typed seeder returned a session outside this benchmark case')
    journal = session / 'journal.jsonl'
    require_single_journal(config, journal)
    return journal


def canonical_files(root):
    """Re-enumerate the complete durable set, including new/deleted blobs."""
    root = Path(root)
    root_depth = len(root.parts)
    return {str(path.relative_to(root)): sha(path) for path in root.rglob('*')
            if (path.name == 'journal.jsonl' or 'blobs' in path.parts[root_depth:]) and path.is_file()}


def validate_canonical(root, expected):
    actual = canonical_files(root)
    if actual != expected:
        added = sorted(actual.keys() - expected.keys())
        deleted = sorted(expected.keys() - actual.keys())
        changed = sorted(key for key in actual.keys() & expected.keys() if actual[key] != expected[key])
        raise AssertionError(f'read-only startup mutated canonical data: added={added}, deleted={deleted}, changed={changed}')


def pressure_snapshot(root=Path('/proc/pressure')):
    # PSI is optional host metadata, not a source of process CPU or memory samples.
    pressure = {}
    for name in ('cpu', 'memory', 'io'):
        try:
            pressure[name] = (root / name).read_text()
        except FileNotFoundError:
            pressure[name] = None
    return pressure


def save(path, value):
    path.write_text(json.dumps(value, ensure_ascii=False, indent=2) + '\n')


def save_case_report(output, target, result, results, *, messages, repeat, model_history_rows=None):
    # Finalize the case once before publishing either view of it.
    result.update(messages=messages, repeat=repeat)
    if model_history_rows is not None:
        result['model_history_rows'] = model_history_rows
    save(target / 'report.json', result)
    results.append(result)
    save(output / 'report.json', dict(status='running', results=results))


def storage_binary(core, storage=None):
    return (storage or core.with_name('proteus-session-storage-module')).resolve()


def profile(module, storage):
    return f'''active_provider = "fake"
[providers.fake]
provider = "fake"
model = "fake-tool-model"
stream = true
[modules]
workflow = "coding.single_loop"
context = "simple"
policy = "allow_all"
session_storage = "jsonl"
hooks = []
[components.session-storage]
command = {json.dumps(str(storage))}
transport.max_frame_bytes = 134217728
[components.session-storage.exports.session_storage.jsonl]
[components.model]
command = {json.dumps(str(module))}
[components.model.exports.model.fake]
[components.workflow]
command = {json.dumps(str(module))}
[components.workflow.exports.workflow."coding.single_loop"]
[components.context]
command = {json.dumps(str(module))}
[components.context.exports.context.simple]
[components.capabilities]
command = {json.dumps(str(module))}
[components.capabilities.exports.policy.allow_all]
[components.capabilities.exports.tool."reference.tools"]
[module_config.model.fake]
implementation = "fake"
[tools]
enabled = ["read_file"]
[agent_control]
surface = "none"
roles = []
'''


def startup_record(line):
    prefix = 'PROTEUS_STARTUP '
    if prefix in line:
        try:
            value = json.loads(line.split(prefix, 1)[1])
            return value['stage'], value
        except (ValueError, KeyError):
            pass
    return None


def observe_readiness(log, stage):
    """Scan only complete new records; the writer may still be appending."""
    while line := log.readline():
        if not line.endswith(b'\n'):
            log.seek(-len(line), os.SEEK_CUR)
            break
        record = startup_record(line.decode(errors='replace'))
        if record is not None and record[0] == stage:
            return True
    return False


def traces(path):
    result = {}
    windows = []
    prefix = 'PROTEUS_HISTORY '
    with path.open(errors='replace') as log:
        # Preserve splitlines' extra separators without materializing the file.
        for line in (part for raw in log for part in raw.splitlines()):
            record = startup_record(line)
            if record is not None:
                result.setdefault(*record)
            if prefix in line:
                try:
                    windows.append(json.loads(line.split(prefix, 1)[1]))
                except ValueError:
                    pass
    return result, windows


def process_group(row, extensions, *, core, module, storage):
    exe = row.get('exe') or ''
    if exe == str(core):
        return 'backend'
    if exe in (str(module), str(storage)):
        return 'modules'
    path = Path(exe)
    executable = path.name
    if path.is_relative_to(extensions) or executable.startswith('python') or executable == 'node' or row.get('name') == 'node':
        return 'extensions'
    return 'other'


def validate_snapshot(sample, session, expected):
    """Inspect the already-running backend after idle; never warm it before timing."""
    backend, = [row for row in sample['processes'] if row['group'] == 'backend']
    args = backend['argv']
    token = args[args.index('--token') + 1]
    proc = Path('/proc') / str(backend['pid'])
    sockets = set()
    for file in (proc / 'fd').iterdir():
        try:
            link = os.readlink(file)
            if link.startswith('socket:['):
                sockets.add(link[8:-1])
        except OSError:
            pass
    listeners = []
    for line in (proc / 'net/tcp').read_text().splitlines()[1:]:
        fields = line.split()
        if fields[3] == '0A' and fields[9] in sockets and fields[1].startswith('0100007F:'):
            listeners.append(int(fields[1].split(':')[1], 16))
    port, = listeners
    request = Request(f'http://127.0.0.1:{port}/events?session_dir='+quote(str(session), safe=''),
                      headers={'Authorization':'Bearer '+token})
    with DIRECT.open(request, timeout=30) as response:
        for line in response:
            if not line.startswith(b'data: '):
                continue
            event = json.loads(line[6:]).get('event', {})
            if event.get('type') != 'session_snapshot':
                continue
            return check_snapshot(event['snapshot'], expected)
    raise RuntimeError('missing validation snapshot')


def check_snapshot(snapshot, expected):
    if snapshot['session_id'] != expected['session_id']:
        raise AssertionError('wrong resumed session')
    transcript = snapshot['transcript']
    before = (snapshot.get('history') or {}).get('before', 0)
    compacted = expected.get('seed_compaction') is not None
    total = before + len(transcript)
    if total != expected['rows'] + int(compacted):
        raise AssertionError('wrong actual message count')
    tail = transcript[-50:]
    seeded = expected['tail']
    if compacted:
        if (not tail or tail[-1].get('role') != 'system' or tail[-1].get('message_id') is not None
                or tail[-1].get('text') != 'Контекст автоматически сжат'):
            raise AssertionError('missing or invalid seeded compaction notice')
        tail, seeded = tail[:-1], seeded[-49:]
    actual = [dict(message_id=row['message_id'], text=row['text']) for row in tail]
    if actual != seeded:
        raise AssertionError('wrong message IDs/text in resumed tail')
    return dict(session_id=snapshot['session_id'], messages=total,
                visible_messages=len(transcript), history_before=before, tail_matched=True)


def terminate(process, tree):
    """Reap only the launched process identities, including escaped descendants."""
    from proc_sampler import table
    tree.sample('teardown')
    for force in (False, True):
        current = table()
        alive = [pid for pid, start in tree.owned.items()
                 if pid in current and current[pid]['start_ticks'] == start
                 and current[pid]['state'] != 'Z']
        for pid in reversed(alive):
            try:
                os.kill(pid, signal.SIGKILL if force else signal.SIGTERM)
            except ProcessLookupError:
                pass
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            pass
        time.sleep(.15)
    current = table()
    if any(pid in current and current[pid]['start_ticks'] == start
           and current[pid]['state'] != 'Z' for pid, start in tree.owned.items()):
        raise RuntimeError('surviving descendants')


def idle_cpu(samples, clock_ticks, *, prior_interval_flags=False):
    """Use the same wholly idle intervals for both CPU summaries."""
    intervals = []
    previous_idle = False
    legacy = not prior_interval_flags and not any('phase_interval_eligible' in row for row in samples)
    for row in samples:
        idle = row['phase'] == 'idle'
        # Older Core samplers label only the interval's end sample. Since the
        # runner marks idle once, two successive idle samples bound an idle interval.
        # Do not use the fallback for a missing flag in a modern stream.
        if idle and row.get('phase_interval_eligible', legacy and previous_idle) is True:
            elapsed = row.get('interval_seconds')
            ticks = (row.get('interval_counters') or {}).get('cpu_ticks')
            if (type(elapsed) in (int, float) and math.isfinite(elapsed) and elapsed > 0
                    and type(ticks) is int and ticks >= 0):
                intervals.append((ticks, elapsed))
        previous_idle = idle
    if not intervals:
        return None, None, 0
    median = statistics.median(100 * ticks / clock_ticks / elapsed
                               for ticks, elapsed in intervals)
    weighted = (100 * sum(ticks for ticks, _ in intervals) / clock_ticks
                / math.fsum(elapsed for _, elapsed in intervals))
    return median, weighted, len(intervals)


def idle_medians(rows, keys):
    result = {key: statistics.median(row[key] for row in rows) for key in keys}
    for key in ('pss_anon_kib', 'pss_file_kib', 'pss_shmem_kib'):
        values = [row.get(key) for row in rows]
        result[key] = statistics.median(values) if all(v is not None for v in values) else None
    return result


def run_case(args, case, workspace, config, restart, expected, journal):
    from proc_sampler import Tree, Recorder
    target = case / ('restart' if restart else 'first')
    target.mkdir()
    log = target / 'native.log'
    canonical = canonical_files(journal.parent)
    before = canonical['journal.jsonl']
    environment = os.environ.copy()
    environment.update(PROTEUS_BIN=str(args.core), PROTEUS_STARTUP_TRACE='1',
                       PROTEUS_EXTENSIONS_DIR=str(args.extensions),
                       PROTEUS_CONFIG_HOME=str(case / 'config'),
                       PROTEUS_HOME=str(case / 'data'), XDG_CONFIG_HOME=str(case / 'xdg-config'),
                       XDG_DATA_HOME=str(case / 'xdg-data'), XDG_CACHE_HOME=str(case / 'xdg-cache'))

    def classify(row):
        return process_group(row, args.extensions, core=args.core, module=args.module, storage=args.storage)

    measured_peak = dict.fromkeys(('rss_kib', 'pss_kib', 'pss_swap_kib'))
    idle = []
    row = None
    prior_interval_flags = False
    started = time.monotonic()
    ready_at = None
    with log.open('w') as error, log.open('rb') as startup:
        process = subprocess.Popen([str(args.native), str(workspace), '--config', str(config)],
                                   env=environment, stdout=error, stderr=error, start_new_session=True)
        try:
            tree = Tree(process.pid, classifier=classify, root_group='gui')
            save(args.output / 'active.json', dict(pid=process.pid, case=str(target), native_log=str(log)))
        except BaseException:
            if process.poll() is None:
                os.killpg(process.pid, signal.SIGTERM)
                try:
                    process.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    os.killpg(process.pid, signal.SIGKILL)
                    process.wait()
            raise
        # Arm cleanup before opening samples.jsonl. Even a failed phase
        # write must reap the tree, and the final census belongs in summary.
        with ExitStack() as output:
            with ExitStack() as teardown:
                teardown.callback(terminate, process, tree)
                recorder = output.enter_context(Recorder(tree, target / 'samples.jsonl'))
                teardown.callback(recorder.mark, 'teardown')
                recorder.mark('startup', external_spawn_monotonic=started)
                while True:
                    if process.poll() is not None:
                        raise RuntimeError('native exited before validation: ' + log.read_text(errors='replace')[-4000:])
                    if ready_at is None and observe_readiness(startup, f'chat.transcript.{args.readiness}'):
                        ready_at = time.monotonic()
                        startup_peak = measured_peak.copy()
                        recorder.mark('settle', external_readiness_observed_s=ready_at-started)
                    if ready_at is not None and time.monotonic()-ready_at >= args.settle:
                        if recorder.phase != 'idle':
                            recorder.mark('idle')
                    # Recorder has flushed the full rows. Before idle we only need
                    # three running maxima and whether the sampler has interval flags.
                    if row is not None:
                        row.pop('processes', None)
                    row = recorder.sample()
                    if row['memory_incomplete_pids']:
                        raise RuntimeError(f"incomplete process memory: {row['memory_incomplete_pids']}")
                    if row['pss_swap_kib'] > args.max_pss_mib * 1024:
                        raise MemoryError('PSS+SwapPss safety threshold exceeded')
                    for key, high in measured_peak.items():
                        if high is None or row[key] > high:
                            measured_peak[key] = row[key]
                    if row['phase'] == 'idle':
                        idle.append(row)
                    elif 'phase_interval_eligible' in row:
                        prior_interval_flags = True
                    elapsed = time.monotonic()-started
                    if ready_at is not None and time.monotonic()-ready_at >= args.settle+args.idle:
                        break
                    if elapsed > args.timeout:
                        raise TimeoutError('native history readiness deadline')
                    time.sleep(args.interval)
                # Window inventory/capture are outside measured idle samples.
                validation = validate_snapshot(row, journal.parent, expected)
                save(target / 'snapshot-validation.json', validation)
                if args.bgui_session:
                    helper = [sys.executable, str(args.bgui)]
                    windows = subprocess.run(helper+['windows', args.bgui_session], capture_output=True, text=True, check=True)
                    (target / 'windows.json').write_text(windows.stdout)
                    subprocess.run(helper+['screenshot', args.bgui_session, '--path', str(target / 'window.png')],
                                   capture_output=True, check=True)
                    subprocess.run(helper+['key', args.bgui_session, 'alt+F4'], capture_output=True, check=True)
                    try:
                        process.wait(timeout=8)
                    except subprocess.TimeoutExpired:
                        pass
    require_single_journal(case / 'config', journal)
    validate_canonical(journal.parent, canonical)
    if len(idle) < 2:
        raise RuntimeError('insufficient steady samples')
    median_cpu, weighted_cpu, cpu_intervals = idle_cpu(
        idle, tree.clock_ticks, prior_interval_flags=prior_interval_flags)
    median = idle_medians(idle, ('rss_kib', 'pss_kib', 'swap_pss_kib', 'pss_swap_kib', 'private_kib'))
    median['interval_cpu_percent_one_core'] = median_cpu
    stages, history = traces(log)
    result = dict(status='passed', cache='restart' if restart else 'first-app-cache',
                  stages=stages, external_readiness_observed_s=ready_at-started,
                  median=median,
                  groups={group: idle_medians([row['groups'][group] for row in idle],
                                              ('rss_kib', 'pss_kib', 'pss_swap_kib', 'process_count'))
                          for group in idle[-1]['groups']},
                  counters=tree.totals(), journal=dict(bytes=journal.stat().st_size, sha256=before, unchanged=True),
                  measured_peak_kib=measured_peak,
                  idle_cpu_percent_one_core=weighted_cpu,
                  idle_cpu_interval_count=cpu_intervals,
                  startup_peak_kib=startup_peak,
                  history_windows=history, snapshot_validation=validation, canonical_files=canonical,
                  derived_cache_bytes=sum(p.stat().st_size for p in (case/'config').rglob('*')
                                          if p.is_file() and p.name != 'journal.jsonl'
                                          and 'blobs' not in p.relative_to(case/'config').parts))
    return target, result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for flag in ('native', 'core', 'module', 'seeder', 'extensions', 'core-source', 'output'):
        parser.add_argument('--'+flag, type=Path, required=True)
    parser.add_argument('--storage', type=Path,
                        help='session storage module; defaults to proteus-session-storage-module beside --core')
    parser.add_argument('--messages', type=int, nargs='+', default=[5000, 50000])
    parser.add_argument('--repeats', type=int, default=3)
    parser.add_argument('--text-repeats', type=int, default=4)
    parser.add_argument('--append-chunk-rows', type=int,
                        help='maximum messages per initial Append; default is one Append')
    parser.add_argument('--model-history-rows', type=int, default=argparse.SUPPRESS,
                        help='retain this many active model messages without truncating display history')
    parser.add_argument('--settle', type=float, default=5)
    parser.add_argument('--idle', type=float, default=5)
    parser.add_argument('--interval', type=float, default=.2)
    parser.add_argument('--readiness', choices=('layout', 'render'), default='layout',
                        help='require a positive visible row layout; render supports older baseline binaries')
    parser.add_argument('--timeout', type=float, default=180)
    parser.add_argument('--max-pss-mib', type=int, default=4096)
    parser.add_argument('--bgui-session', required=True)
    parser.add_argument('--bgui', type=Path, required=True)
    args = parser.parse_args()
    if args.append_chunk_rows is not None and args.append_chunk_rows <= 0:
        parser.error('--append-chunk-rows must be positive')
    model_rows = getattr(args, 'model_history_rows', None)
    if model_rows is not None and not 1 <= model_rows <= min(args.messages):
        parser.error('--model-history-rows must be between 1 and every --messages count')
    for name in ('native', 'core', 'module', 'seeder', 'extensions', 'core_source', 'output', 'bgui'):
        setattr(args, name, getattr(args, name).resolve())
    args.storage = storage_binary(args.core, args.storage)
    if args.core in (args.module, args.storage):
        parser.error('--core must resolve to a different executable path than --module and --storage')
    if args.repeats < 1 or min(args.messages) < 1:
        parser.error('--repeats and every --messages count must be positive')
    if not all(map(math.isfinite, (args.interval, args.idle, args.settle, args.timeout))):
        parser.error('--interval, --idle, --settle and --timeout must be finite')
    if args.interval < .05 or args.idle < 1 or args.settle < 0 or args.timeout <= 0:
        parser.error('expected --interval >= .05, --idle >= 1, --settle >= 0 and --timeout > 0')
    if not os.environ.get('WAYLAND_DISPLAY'):
        parser.error('launch through background-gui exec/run')
    sys.path.insert(0, str(args.core_source / 'examples/performance/common'))
    args.output.mkdir(parents=True, exist_ok=False)
    binaries = {name: getattr(args, name) for name in ('native', 'core', 'module', 'storage', 'seeder')}
    sources = (Path(__file__).resolve(), args.core_source/'examples/performance/common/proc_sampler.py',
               args.core_source/'examples/performance/history-scale/verify.py',
               args.core_source/'examples/performance/history-scale/journal.py')
    generations = {path: generation(path) for path in (*binaries.values(), *sources)}
    digests = {path: sha(path) for path in generations}
    extensions_sha = extension_tree_sha256(args.extensions, generations)
    save(args.output / 'manifest.json', dict(
        extension_tree_sha256=extensions_sha,
        binaries={name: dict(path=str(path), sha256=digests[path]) for name, path in binaries.items()},
        harness_sources={str(path): digests[path] for path in sources},
        parameters={k:str(v) if isinstance(v,Path) else v for k,v in vars(args).items()},
        os_cache='warm/uncontrolled; no global cache dropping',
        clock='native stage elapsed from process.start; external observed readiness is polling upper bound',
        scope='native GUI and descendants; observer/compositor/sampler excluded; no model turns',
        pressure=pressure_snapshot(),
        meminfo=Path('/proc/meminfo').read_text()))
    workspace = args.output / 'workspace'
    workspace.mkdir()
    (workspace / 'AGENTS.md').write_text('Synthetic memory/startup benchmark. No model calls.\n')
    seed_env = os.environ.copy()
    seed_env['PROTEUS_TEST_SESSION_STORAGE_MODULE'] = str(args.storage)
    results = []
    for count in args.messages:
        for repeat in range(args.repeats):
            case = args.output / f'rows-{count}-repeat-{repeat}'
            configs = case / 'config/configs'
            configs.mkdir(parents=True)
            config = configs / 'bench.toml'
            config.write_text(profile(args.module, args.storage))
            seed_command = [str(args.seeder), str(case/'config'), str(workspace),
                            str(count), str(args.text_repeats)]
            if model_rows is not None:
                seed_command.append(str(model_rows))
            if args.append_chunk_rows is not None:
                seed_command.extend(('--append-chunk-rows', str(args.append_chunk_rows)))
            verify_inputs(generations)
            seed = subprocess.run(seed_command, env=seed_env, capture_output=True, text=True, check=True)
            seed_info = json.loads(seed.stdout)
            save(case / 'seed.json', seed_info)
            journal = seeded_journal(case / 'config', seed_info, count)
            verify_command = [sys.executable, str(args.core_source/'examples/performance/history-scale/verify.py'),
                              'seed', str(journal.parent), str(count), str(args.text_repeats),
                              str(case/'seed-verified.json')]
            if model_rows is not None:
                verify_command.extend(('--model-history-rows', str(model_rows)))
            subprocess.run(verify_command, capture_output=True, check=True)
            expected = json.loads((case/'seed-verified.json').read_text())
            if args.append_chunk_rows is not None:
                appends = (count + args.append_chunk_rows - 1) // args.append_chunk_rows
                if expected['history_mutations'] != appends + int(model_rows is not None):
                    raise ValueError('unexpected number of seeded history mutations')
            if model_rows is not None and expected.get('model_history_rows') != model_rows:
                raise ValueError('seed verifier returned a different model history count')
            # Snapshot checks only need the verified display tail, not either full ID index.
            expected.pop('ids')
            expected.pop('model_ids', None)
            history_rows = expected['model_history_rows'] if model_rows is not None else None
            for restart in (False, True):
                verify_inputs(generations)
                target, result = run_case(args, case, workspace, config, restart, expected, journal)
                verify_inputs(generations)
                save_case_report(args.output, target, result, results, messages=count,
                                 repeat=repeat, model_history_rows=history_rows)
                print(json.dumps(dict(messages=count, repeat=repeat, cache=result['cache'],
                                      median=result['median'], stages=result['stages'])), flush=True)
    save(args.output / 'report.json', dict(status='passed', results=results))


if __name__ == '__main__':
    main()
