"""Export a stopped TGdown SQLite database for versions using inline task JSON.

The source is opened read-only. The output is a complete database copy, including
account metadata. Publish the copy only after all download groups are verified.
"""
import argparse
from contextlib import closing
from hashlib import sha256
import json
import os
from pathlib import Path
import sqlite3
from tempfile import TemporaryDirectory


def restore_task(conn, task_id, header):
    task = header['snapshot']
    count = header['record_count']
    if (header['tgdown_sqlite'] != 1 or count <= 32 or task['records'] != []
            or str(task['task']['task_id']) != str(task_id)):
        raise ValueError(f'Task {task_id} has an invalid or unsupported SQLite header')
    digest = sha256()
    rows = conn.execute('SELECT part_num,payload FROM tg_download_task_part '
                        'WHERE task_id=? ORDER BY part_num', (task_id,))
    for index, (part_num, payload) in enumerate(rows):
        group = json.loads(payload)
        remaining = count - len(task['records'])
        if (index != part_num or remaining <= 0 or not isinstance(group, list)
                or len(group) != min(32, remaining)):
            raise ValueError(f'Task {task_id} has an invalid group at {index}')
        digest.update(sha256(payload).digest())
        task['records'].extend(group)
    if len(task['records']) != count or digest.hexdigest() != header['records_sha256']:
        raise ValueError(f'Task {task_id} failed the record count or checksum check')
    return json.dumps(task, ensure_ascii=False, separators=(',', ':'))


def export(source, target):
    if target.exists():
        raise FileExistsError(f'Refusing to overwrite {target}')
    with TemporaryDirectory(dir=target.parent) as directory:
        temp = Path(directory) / 'export.db'
        temp.touch(mode=0o600, exist_ok=False)
        with closing(sqlite3.connect(temp)) as dst:
            with closing(sqlite3.connect(source.resolve().as_uri() + '?mode=ro', uri=True)) as src:
                src.backup(dst)
            dst.execute('PRAGMA journal_mode=DELETE')
            keys = dst.execute('SELECT task_id FROM tg_download_task_state').fetchall()
            converted = 0
            with dst:
                for (key,) in keys:
                    text, = dst.execute('SELECT snapshot_json FROM tg_download_task_state '
                                        'WHERE task_id=?', (key,)).fetchone()
                    row = json.loads(text)
                    if 'tgdown_sqlite' in row:
                        inline = restore_task(dst, key, row)
                        dst.execute('UPDATE tg_download_task_state SET snapshot_json=? '
                                    'WHERE task_id=?', (inline, key))
                        converted += 1
                if dst.execute("SELECT 1 FROM sqlite_master WHERE type='table' "
                               "AND name='tg_download_task_part'").fetchone():
                    parents, = dst.execute('SELECT COUNT(DISTINCT task_id) FROM tg_download_task_part').fetchone()
                    if parents != converted:
                        raise ValueError('Unreferenced task groups found, check the source database')
                    dst.execute('DROP TABLE tg_download_task_part')
            if dst.execute('PRAGMA integrity_check').fetchall() != [('ok',)]:
                raise ValueError('Exported SQLite database failed integrity_check')
        # Both paths are on the same filesystem. Never overwrite an existing file.
        os.link(temp, target)
    return converted


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('source', type=Path)
    parser.add_argument('target', type=Path)
    args = parser.parse_args()
    print(f'Exported {export(args.source, args.target)} segmented tasks to {args.target}')
