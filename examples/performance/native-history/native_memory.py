"""Memory aggregation shared by the native-history recorder and offline analyzer."""
import statistics


IDLE_MEMORY_VERSION = 1


def idle_medians(rows, keys):
    result = {key: statistics.median(row[key] for row in rows) for key in keys}
    for key in ('pss_anon_kib', 'pss_file_kib', 'pss_shmem_kib'):
        values = [row.get(key) for row in rows]
        result[key] = statistics.median(values) if all(v is not None for v in values) else None
    return result
