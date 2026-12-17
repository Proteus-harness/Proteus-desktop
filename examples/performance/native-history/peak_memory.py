"""Inspect whole-tree memory at a sampled native-history peak, not per-process maxima."""
import argparse
import json
import re
import sys
from pathlib import Path

import native_memory


PHASES = ('startup', 'settle', 'idle')
WORKLOAD = ('text_repeats', 'append_chunk_rows', 'readiness', 'settle', 'idle', 'interval')
FIELDS = ('pss_kib', 'private_kib', 'pss_anon_kib', 'pss_file_kib', 'pss_shmem_kib', 'swap_pss_kib')


def memory(row):
    # Kernels need not expose all three PSS categories. Missing is not zero.
    return {key: row.get(key) for key in FIELDS}


def attribution(row):
    # Do not keep processes, argv or counters alive between scans.
    groups = {name: {**memory(group), 'process_count': group['process_count']}
              for name, group in row['groups'].items()}
    return dict(sequence=row['sequence'], phase=row['phase'], peak=memory(row), groups_at_peak=groups)


def delta(before, after):
    return {key: after[key] - before[key] if before[key] is not None and after[key] is not None else None
            for key in FIELDS}


def sample_stream(stream, case, counters):
    # Recorder.close() persists Tree.totals() in JSONL; run_case saves the
    # same counters in report.json. Do not trust the global peak alone:
    # dropping a lower sample can change a phase peak without changing it.
    tracked = counters is not None
    seen = 0
    after_idle = False
    final_census = False
    closed = False
    for line in stream:
        row = json.loads(line)
        if closed:
            raise ValueError(f'{case}: event after sampler summary')
        if tracked and row['type'] == 'summary':
            if any(k not in row or row[k] != v for k, v in counters.items()):
                raise ValueError(f'{case}: sampler summary does not match report counters')
            closed = True
            continue
        # run_case marks teardown after the last idle sample. terminate()
        # then calls Tree.sample directly for descendant ownership, not
        # Recorder.sample. Only that exact ending has one unlogged census.
        final_census = after_idle and row['type'] == 'phase' and row.get('phase') == 'teardown'
        after_idle = row['type'] == 'sample' and row.get('phase') == 'idle'
        if row['type'] != 'sample':
            continue
        if tracked and (type(row['sequence']) is not int or row['sequence'] != seen):
            raise ValueError(f'{case}: broken sample sequence at {seen}')
        seen += 1
        yield row
    if tracked and (not closed or type(counters['samples']) is not int
                    or seen + int(final_census) != counters['samples']):
        raise ValueError(f'{case}: incomplete sampler stream')


def verify_idle_median(case, recorded, idle):
    if not idle:
        raise ValueError(f'{case}: no samples for recorded idle median')
    # A reduced receipt may contain only total PSS. Never infer unreported fields.
    keys = ['pss_kib'] + [key for key in ('private_kib', 'swap_pss_kib') if key in recorded]
    for row in idle:
        for key, value in row.items():
            if value is None and key not in keys:
                continue
            if type(value) is not int or value < 0:
                raise ValueError(f'{case}: invalid idle sample: {key}')
    for key, value in native_memory.idle_medians(idle, keys).items():
        if key in keys or key in recorded:
            if type(recorded.get(key)) is bool or recorded.get(key) != value:
                raise ValueError(f'{case}: recorded idle median does not match samples: {key}')


def inspect(case, *, diagnostics=None):
    report = json.loads((case / 'report.json').read_text())
    if report['status'] != 'passed':
        raise ValueError(f'{case}: expected a completed standalone case')
    counters = report.get('counters', {})
    if 'samples' not in counters:
        counters = None
    idle = []
    peak = None
    peaks = dict.fromkeys(PHASES)
    counts = dict.fromkeys(PHASES, 0)
    with (case / 'samples.jsonl').open() as stream:
        for row in sample_stream(stream, case, counters):
            if row['phase'] not in peaks:
                continue
            if row['memory_incomplete_pids']:
                raise ValueError(f'{case}: incomplete process memory at sample {row["sequence"]}')
            phase = row['phase']
            counts[phase] += 1
            if counters is not None and phase == 'idle':
                idle.append(memory(row))
            # A new whole-tree peak must also be a new peak within this phase.
            if peaks[phase] is None or row['pss_kib'] > peaks[phase]['peak']['pss_kib']:
                peaks[phase] = attribution(row)
                if peak is None or row['pss_kib'] > peak['peak']['pss_kib']:
                    peak = peaks[phase]
    if peak is None or peak['peak']['pss_kib'] != report['measured_peak_kib']['pss_kib']:
        raise ValueError(f'{case}: samples and recorded whole-tree PSS peak do not match')
    if 'startup_peak_kib' in report:
        startup = peaks['startup']
        observed = startup['peak']['pss_kib'] if startup is not None else None
        if observed != report['startup_peak_kib']['pss_kib']:
            raise ValueError(f'{case}: samples and recorded startup PSS peak do not match')
    for phase, sample in peaks.items():
        if sample is None:
            continue
        total = sum(group['pss_kib'] for group in sample['groups_at_peak'].values())
        if total != sample['peak']['pss_kib']:
            raise ValueError(f'{case}: group PSS does not account for the {phase} peak')
    if counters is not None:
        verify_idle_median(case, report['median'], idle)
    elif diagnostics is not None:
        diagnostics.append(f'{case}: idle median not verified (no counters.samples)')
    return {
        'messages': report['messages'], 'cache': report['cache'],
        'model_history_rows': report.get('model_history_rows'), 'repeat': report['repeat'],
        **peak, 'idle_median': memory(report['median']),
        'phase_samples': counts, 'phase_peaks': peaks,
    }


def checked_hash(value):
    if not isinstance(value, str) or not re.fullmatch('[0-9a-f]{64}', value):
        raise ValueError('missing or invalid SHA-256 in benchmark manifest')
    return value


def harness_hashes(manifest):
    raw = manifest['harness_sources']
    if not isinstance(raw, dict):
        raise ValueError('incomplete harness_sources')
    by_name = {Path(path).name: checked_hash(digest) for path, digest in raw.items()}
    required = {'run.py', 'proc_sampler.py', 'verify.py', 'journal.py'}
    if 'idle_memory_version' in manifest:
        version = manifest['idle_memory_version']
        if type(version) is not int or version != native_memory.IDLE_MEMORY_VERSION:
            raise ValueError('unsupported idle_memory_version in harness_sources')
        required.add('native_memory.py')
    elif 'native_memory.py' in by_name:
        raise ValueError('missing idle_memory_version in harness_sources')
    if len(by_name) != len(raw) or not required <= by_name.keys():
        raise ValueError('incomplete or ambiguous harness_sources')
    return by_name


def compare_manifests(before, after, *, allow_extension_change=False, unverified_idle=False):
    manifests = [json.loads((case.resolve().parent.parent / 'manifest.json').read_text())
                 for case in (before, after)]
    left, right = manifests
    mismatches = [name for name in WORKLOAD
                  if left['parameters'][name] != right['parameters'][name]]
    for name in ('os_cache', 'scope'):
        if left[name] != right[name]:
            mismatches.append(name)
    if harness_hashes(left) != harness_hashes(right):
        mismatches.append('harness_sources')
    if left['binaries']['seeder']['sha256'] != right['binaries']['seeder']['sha256']:
        mismatches.append('seeder')
    sides = dict(zip(('before', 'after'), manifests))
    trees = {side: checked_hash(m['extension_tree_sha256']) if 'extension_tree_sha256' in m else None
             for side, m in sides.items()}
    if trees['before'] != trees['after'] and (not allow_extension_change or None in trees.values()):
        mismatches.append('extension_tree_sha256')
    if mismatches:
        raise ValueError('different benchmark workload: ' + ', '.join(mismatches))
    if unverified_idle and 'idle_memory_version' in left:
        raise ValueError('versioned idle comparison requires counters.samples on both sides')
    binaries = {side: {name: checked_hash(manifest['binaries'][name]['sha256'])
                       for name in ('native', 'core', 'module', 'storage', 'seeder')}
                for side, manifest in sides.items()}
    return binaries, trees


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('case', type=Path, help='completed rows-N-repeat-R/{first,restart} directory')
    parser.add_argument('after', type=Path, nargs='?', help='optional case with the same history and cache mode')
    parser.add_argument('--allow-extension-change', action='store_true',
                        help='compare two fingerprinted bundles with intentionally different extensions')
    args = parser.parse_args()
    try:
        diagnostics = []
        before = inspect(args.case, diagnostics=diagnostics)
        result = {'case': before}
        if args.after is not None:
            after = inspect(args.after, diagnostics=diagnostics)
            if any(before[k] != after[k] for k in ('messages', 'cache', 'model_history_rows')):
                raise ValueError('different history size, active history or cache mode')
            result['binary_sha256'], result['extension_tree_sha256'] = compare_manifests(
                args.case, args.after, allow_extension_change=args.allow_extension_change,
                unverified_idle=bool(diagnostics))
            result['after'] = after
            for scope in ('peak', 'idle_median'):
                result[scope + '_delta_kib'] = delta(before[scope], after[scope])
            result['phase_peak_delta_kib'] = {}
            for phase in PHASES:
                left, right = before['phase_peaks'][phase], after['phase_peaks'][phase]
                result['phase_peak_delta_kib'][phase] = (
                    delta(left['peak'], right['peak']) if left and right else None)
    except (OSError, ValueError, KeyError, TypeError) as error:
        parser.error(str(error))
    for warning in diagnostics:
        print(warning, file=sys.stderr)
    print(json.dumps(result, indent=2, allow_nan=False))


if __name__ == '__main__':
    main()
