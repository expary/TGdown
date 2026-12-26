"""Sample only the local smoke server process in a disposable SQLite workspace."""
from contextlib import closing
from pathlib import Path
from statistics import median
from tempfile import TemporaryDirectory
from unittest.mock import patch
import argparse
import json
import sqlite3
import subprocess
import time
import tg_sqlite_restart as smoke

spawn_process = subprocess.Popen


def completed(task_id, count=5000):
    snap = smoke.frozen_task(task_id)
    snap.update(last_scanned_message_id=count, pending_scan_through=None)
    snap['task'].update(status='completed', target_count=count,
                        deduplicated_count=count, limit=count)
    base = snap['records'][0]
    snap['records'] = [dict(base, record_id=n, message_id=n,
                            local_path=base['local_path'].replace('/21-', f'/{n}-'))
                       for n in range(1, count + 1)]
    return json.dumps(snap, ensure_ascii=False, separators=(',', ':'))


def sample(binary, work, db):
    processes = []

    def spawn(*args, **kwargs):
        proc = spawn_process(*args, **kwargs)
        processes.append(proc)
        return proc

    with patch.object(smoke.subprocess, 'Popen', spawn):
        start = time.monotonic()
        with smoke.server(binary, work, db):
            ready = (time.monotonic() - start) * 1000
            assert len(processes) == 1
            status = Path('/proc') / str(processes[0].pid) / 'status'
            time.sleep(1.5)
            fields = {s.split(':')[0]: int(s.split()[1]) / 1024
                      for s in status.read_text().splitlines()
                      if s.startswith(('VmRSS:', 'VmHWM:'))}
            return (fields['VmRSS'], fields['VmHWM'], ready)


def profile(binary, web, runs_per_size):
    with TemporaryDirectory(prefix='tg-start-') as tmp:
        work = Path(tmp)
        db = smoke.initialize(work, web)
        with smoke.server(binary, work, db):
            pass
        with closing(sqlite3.connect(db)) as conn:
            previous = 0
            for tasks in (0, 1, 5, 20):
                with conn:
                    for key in range(previous + 1, tasks + 1):
                        conn.execute('INSERT INTO tg_download_task_state(task_id,snapshot_json) '
                                     'VALUES (?,?)', (key, completed(key)))
                previous = tasks
                count, payload = conn.execute('SELECT count(*),coalesce(sum(length(snapshot_json)),0) '
                                              'FROM tg_download_task_state').fetchone()
                assert count == tasks
                runs = [sample(binary, work, db) for _ in range(runs_per_size)]
                rss, peak, elapsed = map(median, zip(*runs))
                print(f'completed={tasks} records={tasks*5000} payload={payload} '
                      f'rss_MiB={rss:.1f} peak_MiB={peak:.1f} ready_ms={elapsed:.0f}', flush=True)
            assert conn.execute('PRAGMA integrity_check').fetchone() == ('ok',)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('binary', type=Path)
    parser.add_argument('web', type=Path)
    parser.add_argument('--runs', type=int, default=3)
    args = parser.parse_args()
    if args.runs < 1 or not Path('/proc/self/status').exists() or not __debug__:
        parser.error('Run on Linux with assertions enabled and --runs >= 1')
    profile(args.binary.resolve(strict=True), args.web.resolve(strict=True), args.runs)
