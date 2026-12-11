"""Inspect whole-tree memory at a sampled native-history peak, not per-process maxima."""
import argparse
import json
import re
from pathlib import Path


WORKLOAD = ('text_repeats', 'append_chunk_rows', 'readiness', 'settle', 'idle', 'interval')
FIELDS = ('pss_kib', 'private_kib', 'pss_anon_kib', 'pss_file_kib', 'pss_shmem_kib', 'swap_pss_kib')


def memory(row):
    # Kernels need not expose all three PSS categories. Missing is not zero.
    return {key: row.get(key) for key in FIELDS}


def inspect(case):
    report = json.loads((case / 'report.json').read_text())
    if report['status'] != 'passed':
        raise ValueError(f'{case}: expected a completed standalone case')
    peak = None
    with (case / 'samples.jsonl').open() as stream:
        for line in stream:
            row = json.loads(line)
            if row['type'] != 'sample' or row['phase'] not in ('startup', 'settle', 'idle'):
                continue
            if row['memory_incomplete_pids']:
                raise ValueError(f'{case}: incomplete process memory at sample {row["sequence"]}')
            # Keep the first observed maximum and only report values from that same scan.
            if peak is None or row['pss_kib'] > peak['pss_kib']:
                peak = row
    if peak is None or peak['pss_kib'] != report['measured_peak_kib']['pss_kib']:
        raise ValueError(f'{case}: samples and recorded whole-tree PSS peak do not match')
    groups = {name: {**memory(group), 'process_count': group['process_count']}
              for name, group in peak['groups'].items()}
    if sum(group['pss_kib'] for group in groups.values()) != peak['pss_kib']:
        raise ValueError(f'{case}: group PSS does not account for the measured peak')
    return {
        'messages': report['messages'], 'cache': report['cache'],
        'model_history_rows': report.get('model_history_rows'), 'repeat': report['repeat'],
        'sequence': peak['sequence'], 'phase': peak['phase'],
        'peak': memory(peak), 'groups_at_peak': groups, 'idle_median': memory(report['median']),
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
    if len(by_name) != len(raw) or not required <= by_name.keys():
        raise ValueError('incomplete or ambiguous harness_sources')
    return by_name


def compare_manifests(before, after):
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
    if mismatches:
        raise ValueError('different benchmark workload: ' + ', '.join(mismatches))
    return {side: {name: checked_hash(manifest['binaries'][name]['sha256'])
                   for name in ('native', 'core', 'module', 'storage', 'seeder')}
            for side, manifest in zip(('before', 'after'), manifests)}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('case', type=Path, help='completed rows-N-repeat-R/{first,restart} directory')
    parser.add_argument('after', type=Path, nargs='?', help='optional case with the same history and cache mode')
    args = parser.parse_args()
    try:
        before = inspect(args.case)
        result = {'case': before}
        if args.after is not None:
            after = inspect(args.after)
            if any(before[k] != after[k] for k in ('messages', 'cache', 'model_history_rows')):
                raise ValueError('different history size, active history or cache mode')
            result['binary_sha256'] = compare_manifests(args.case, args.after)
            result['after'] = after
            for scope in ('peak', 'idle_median'):
                result[scope + '_delta_kib'] = {
                    k: after[scope][k] - before[scope][k]
                    if before[scope][k] is not None and after[scope][k] is not None else None
                    for k in FIELDS
                }
    except (OSError, ValueError, KeyError, TypeError) as error:
        parser.error(str(error))
    print(json.dumps(result, indent=2, allow_nan=False))


if __name__ == '__main__':
    main()
