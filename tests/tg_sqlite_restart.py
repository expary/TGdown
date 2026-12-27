"""Exercise TG download recovery with a SQLite server and a built Vue directory."""

import argparse
from contextlib import closing, contextmanager
from hashlib import sha256
from http.client import HTTPConnection, HTTPSConnection
import json
import os
from pathlib import Path
import re
import secrets
import shutil
import socket
import sqlite3
import ssl
import subprocess
import sys
from tempfile import TemporaryDirectory
import time

ROOT = Path(__file__).resolve().parents[1]
TABLES = {
    'tg_account', 'tg_app_config', 'tg_bot_chat', 'tg_proxy_config',
    'tg_account_profile', 'tg_group_cache', 'tg_group_avatar',
    'tg_download_task_state', 'tg_download_task_part', 'tg_download_template', 'tg_download_keyword_library',
}
MENUS = {'TgAccountSettings', 'TgDownload', 'TgDownloadMedia', 'TgDownloadTemplates'}


def initialize(work, web):
    (work / 'config').mkdir()
    for name in ('static', 'upload', 'log'):
        (work / 'data' / name).mkdir(parents=True)
    (work / 'data/web').symlink_to(web, target_is_directory=True)
    schema = (ROOT / 'qiluo_sqlite.sql').read_text(encoding='utf-8')
    # Load empty system tables only. Never import users.
    db = work / 'data/smoke.db'
    with closing(sqlite3.connect(db)) as conn:
        for table in ('sys_menu', 'sys_role_menu'):
            ddl = re.search(rf'(?ms)^CREATE TABLE \x60{table}\x60 .*?^\);', schema)
            if not ddl:
                raise RuntimeError(f'Missing DDL for {table}')
            conn.execute(ddl.group())
    return db


def fetch(port, path, tls=None):
    connection = (HTTPSConnection('127.0.0.1', port, timeout=5, context=tls) if tls
                  else HTTPConnection('127.0.0.1', port, timeout=5))
    with closing(connection) as conn:
        conn.request('GET', path)
        response = conn.getresponse()
        if response.status != 200:
            raise RuntimeError(f'HTTP {response.status} for {path.split("?")[0]}')
        if path.split('?')[0] in ('/', '/index.html'):
            assert response.getheader('Cache-Control') == 'no-cache', 'stale entry document'
        return response.read()


def server_env(work, db, port, https=False):
    config = (ROOT / 'config/lowmem.yaml').read_text(encoding='utf-8')
    if not all(field in config for field in (
        '  binding: 127.0.0.1\n', '  port: 5001\n', 'TGDOWN_DATABASE_URL', 'TGDOWN_JWT_SECRET',
    )):
        raise RuntimeError('Review the lowmem configuration before using this isolated test')
    if https:
        original = "ssl: { enable: false, key: '', cert: '' }"
        assert original in config
        config = config.replace(original, "ssl: { enable: true, key: 'key.pem', cert: 'cert.pem' }")
    config = config.replace(':5001', f':{port}').replace('  port: 5001\n', f'  port: {port}\n')
    (work / 'config/smoke.yaml').write_text(config, encoding='utf-8')
    return dict(PATH=os.environ['PATH'], HOME=str(work), environment='smoke',
               TGDOWN_DATABASE_URL=f'sqlite://{db}', TGDOWN_JWT_SECRET=secrets.token_hex(32),
               TOKIO_WORKER_THREADS='1')


def check_failed_startup(binary, work, db, conn):
    def fails(port, https, message):
        attempt = subprocess.run([binary], cwd=work, env=server_env(work, db, port, https),
                                 capture_output=True, timeout=15, text=True)
        output = attempt.stdout + attempt.stderr
        assert attempt.returncode > 0 and message in output and f'127.0.0.1:{port}' in output, output
        assert 'Starting HTTP' not in output
        assert not conn.execute("SELECT name FROM sqlite_master WHERE name LIKE 'tg_%'").fetchall()
        assert not conn.execute('SELECT id FROM sys_menu').fetchall()

    with socket.socket() as sock:
        sock.bind(('127.0.0.1', 0))
        sock.listen()
        port = sock.getsockname()[1]
        for https in (False, True):
            fails(port, https, 'Failed to bind to address')
    fails(port, True, 'Failed to load TLS config')
    print('PASS  HTTP/HTTPS port conflicts and missing TLS files exit nonzero before database setup')


@contextmanager
def server(binary, work, db, tls=None):
    with socket.socket() as sock:
        sock.bind(('127.0.0.1', 0))
        port = sock.getsockname()[1]
    env = server_env(work, db, port, tls is not None)
    proc = subprocess.Popen([binary], cwd=work, env=env, stdout=subprocess.DEVNULL)
    try:
        deadline = time.monotonic() + 20
        while proc.poll() is None:
            try:
                page = fetch(port, '/', tls)
                break
            except ConnectionRefusedError:
                if time.monotonic() >= deadline:
                    raise TimeoutError('Local server did not start')
                time.sleep(0.1)
        else:
            raise RuntimeError(f'Server exited during startup with code {proc.returncode}')
        assert page == (work / 'data/web/index.html').read_bytes()
        assert fetch(port, '/index.html?refresh=1', tls) == page
        captcha = json.loads(fetch(port, '/api/sys/auth/get_captcha?client_id=tg-smoke', tls))['data']
        assert captcha['captcha_on_off'] is True and captcha['img'] and captcha['uuid']
        yield port
        assert proc.poll() is None, 'Server exited during the test'
    finally:
        if proc.poll() is None:
            proc.terminate()
            try:
                proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()
                raise
    assert proc.returncode == 0, 'Unexpected server shutdown'


def check_schema(conn):
    tables = {row[0] for row in conn.execute("SELECT name FROM sqlite_master WHERE type='table'")}
    assert TABLES <= tables, TABLES - tables
    menus = conn.execute("SELECT name,id,pid FROM sys_menu WHERE name LIKE 'Tg%' ORDER BY name").fetchall()
    ids = {name: menu_id for name, menu_id, _ in menus}
    assert len(menus) == len(MENUS) and ids.keys() == MENUS, menus
    assert all(pid == ids['TgDownload'] for name, _, pid in menus if name != 'TgDownload')
    links = conn.execute('SELECT menu_id FROM sys_role_menu WHERE role_id=1 ORDER BY menu_id').fetchall()
    assert links == sorted((menu_id,) for menu_id in ids.values())
    return menus


def frozen_task(task_id):
    path = f'data/tg_downloads/2/-123/media/document-{task_id}/21-sample.bin'
    task = dict(task_id=str(task_id), account_id='2', peer_id='-123', chat_type='group',
                limit=1, order='asc', monitor=False, template_id=None, bot_id=None,
                rules={'download_mode': 'history'}, media_types=[], caption_keywords=[],
                target_count=1, downloaded_count=0, deduplicated_count=1, status='running',
                created_at='2026-01-01T00:00:00Z')
    record = dict(record_id=1, message_id=21, source_media={'document': str(task_id)},
                  file_name='sample.bin', original_file_name='sample.bin', local_path=path,
                  published_message_ids=[], media_type='file', caption='', size=4, grouped_id=None,
                  date=task['created_at'], status='skipped', deduplicated=True, created_at=task['created_at'])
    return dict(task=task, records=[record], last_scanned_message_id=15,
                pending_scan_through=25, pause_requested=False)


def snapshots(conn):
    return {key: json.loads(value) for key, value in conn.execute(
        'SELECT task_id,snapshot_json FROM tg_download_task_state')}


def check_copy_recovery(binary, work, db, conn):
    def cycle(seeds):
        with conn:
            conn.executemany('INSERT OR REPLACE INTO tg_download_task_state(task_id,snapshot_json) VALUES (?,?)',
                             [(key, json.dumps(snapshot)) for key, snapshot in seeds.items()])
        with server(binary, work, db):
            deadline = time.monotonic() + 90
            while True:
                rows = snapshots(conn)
                if all(rows[key]['task']['status'] in ('completed', 'error') for key in seeds):
                    return rows
                if time.monotonic() >= deadline:
                    raise TimeoutError('Template recovery did not finish')
                time.sleep(0.1)

    seeds = {key: frozen_task(key) for key in range(11, 20)}
    outputs = {}
    for key, snapshot in seeds.items():
        snapshot['task']['rules'].update(filename_mode='template', filename_template='copy-{original_filename}')
        if key == 18:
            snapshot['task']['rules']['checksum_mode'] = 'sha256'
        source = work / snapshot['records'][0]['local_path']
        source.parent.mkdir(parents=True)
        source.write_bytes(b'test')
        outputs[key] = source.parent / f'processed/{key}/21/copy-sample.bin'

    # Simulate interruption after the journal write but before the cursor commit.
    initial = cycle(seeds)
    for key, snapshot in seeds.items():
        assert initial[key]['task']['status'] == 'completed'
        snapshot['records'] = initial[key]['records']
        assert work / snapshot['records'][0]['processed_path'] == outputs[key]
        assert outputs[key].read_bytes() == b'test'
    untouched = outputs[11].stat().st_mtime_ns
    outputs[12].unlink()
    outputs[13].unlink()
    seeds[13]['records'][0]['processed_path'] = None
    (work / seeds[14]['records'][0]['local_path']).unlink()
    outputs[15].write_bytes(b'')
    outputs[16].write_bytes(b'te')
    outputs[17].unlink()
    outputs[17].mkdir()  # Block atomic replacement. Do not remove existing directories.
    outputs[18].write_bytes(b'xxxx')
    outputs[19].unlink()
    seeds[19]['records'][0]['processed_path'] = seeds[19]['records'][0]['local_path']
    recovered = cycle(seeds)
    for key in seeds:
        row = recovered[key]
        if key in (14, 17):
            assert row['task']['status'] == 'error' and '消息 21' in row['task']['error']
            assert row['last_scanned_message_id'] == 15 and row['pending_scan_through'] == 25
            continue
        assert row['task']['status'] == 'completed', row['task'].get('error')
        assert row['last_scanned_message_id'] == 25 and row.get('pending_scan_through') is None
        assert work / row['records'][0]['processed_path'] == outputs[key]
        assert outputs[key].read_bytes() == (work / row['records'][0]['local_path']).read_bytes() == b'test'
    assert outputs[11].stat().st_mtime_ns == untouched
    assert outputs[14].read_bytes() == b'test'
    assert recovered[18]['records'][0]['checksum'] == sha256(b'test').hexdigest()
    assert list(outputs[17].parent.iterdir()) == [outputs[17]]
    outputs[17].rmdir()
    retry = recovered[17]
    retry['task']['status'] = 'running'
    finished = cycle({17: retry})
    assert finished[17]['task']['status'] == 'completed' and outputs[17].read_bytes() == b'test'
    assert finished[17]['last_scanned_message_id'] == 25 and finished[17].get('pending_scan_through') is None
    outputs[12].unlink()
    with server(binary, work, db):
        assert snapshots(conn) == finished and not outputs[12].exists()
    print('PASS  Template outputs validated, failed rebuild retried, completed history left alone')

    check_transformed_outputs(work, cycle)


def check_transformed_outputs(work, cycle):
    fixtures = {}
    for kind, ext, codec in [('image', 'jpg', 'mjpeg'), ('video', 'mp4', 'libx264')]:
        fixture = work / f'fixture.{ext}'
        subprocess.run(['ffmpeg', '-v', 'error', '-nostdin', '-f', 'lavfi', '-i',
                        'color=blue:s=96x64:r=6:d=1', '-c:v', codec, '-threads', '1',
                        *(['-frames:v', '1'] if kind == 'image' else []), fixture], check=True)
        fixtures[kind] = fixture.read_bytes()
    seeds, control = {}, {}
    cases = ['intact', 'empty', 'short', 'digest', 'legacy', 'blocked']
    for kind in fixtures:
        for case in cases:
            key = 101 + len(seeds)
            snap = seeds[key] = frozen_task(key)
            rule = snap['task']['rules']
            rule.update(filename_mode='template', filename_template='out-{index}',
                        checksum_mode='sha256' if case == 'digest' else 'none')
            rule.update({'image_format': 'png'} if kind == 'image' else {'video_mode': 'transcode'})
            row = snap['records'][0]
            row.update(media_type=kind, size=len(fixtures[kind]))
            path = work / row['local_path']
            path.parent.mkdir(parents=True)
            path.write_bytes(fixtures[kind])
            control[key] = (case, kind, path)
    initial = cycle(seeds)
    outputs = {}
    for key, seed in seeds.items():
        case, kind, source = control[key]
        assert initial[key]['task']['status'] == 'completed', initial[key]['task'].get('error')
        seed['records'] = initial[key]['records']
        record = seed['records'][0]
        output = work / record['processed_path']
        assert record['processed_size'] == output.stat().st_size > 1
        outputs[key] = (output, output.stat().st_mtime_ns)
        if case == 'legacy':
            record.pop('processed_size')
        if case == 'blocked':
            output.unlink()
            output.mkdir()
        elif case != 'intact':
            output.write_bytes(b'' if case == 'empty' else b'x')
    result = cycle(seeds)
    for key, (case, kind, source) in control.items():
        output, modified = outputs[key]
        row = result[key]
        assert source.read_bytes() == fixtures[kind]
        if case == 'blocked':
            assert row['task']['status'] == 'error' and output.is_dir()
            assert row['last_scanned_message_id'] == 15 and row['pending_scan_through'] == 25
            continue
        assert row['task']['status'] == 'completed', row['task'].get('error')
        assert row['last_scanned_message_id'] == 25 and row.get('pending_scan_through') is None
        assert output.stat().st_size == row['records'][0]['processed_size'] > 1
        if case == 'intact':
            assert output.stat().st_mtime_ns == modified
        subprocess.run(['ffmpeg', '-v', 'error', '-xerror', '-threads', '1', '-i', output,
                        '-frames:v', '1', '-f', 'null', '-'], check=True)
    print('PASS  PNG and H.264 sizes survive restart, truncated outputs rebuilt, blocked cursors retained')


def pending_long_name(work):
    # Reuse a complete local file without a Telegram login. Include the message
    # prefix in the length check and retain the full original name in the task.
    snapshot = frozen_task(3)
    task, record = snapshot['task'], snapshot['records'][0]
    task['deduplicated_count'] = 0
    task['rules'].update(filename_mode='template', filename_template='电影🎬-{original_filename}')
    name = '影' * 84 + '.bin'
    record.update(file_name=name, original_file_name=name, local_path=None,
                  status='pending', deduplicated=False)
    tag = sha256(f'21-{name}'.encode()).hexdigest()[:16]
    source = work / 'data/tg_downloads/2/-123/media/document-3' / f'21-{"影" * 77}-{tag}.bin'
    assert len(source.name.encode()) == 255
    source.parent.mkdir(parents=True)
    source.write_bytes(b'long')
    return snapshot, source


def check_segmented_recovery(binary, work, db, conn):
    # Start with an old single-column snapshot. A complete task should migrate
    # only when the worker commits it. No Telegram account or network is needed.
    task_id = 501
    state = frozen_task(task_id)
    base = state['records'][0]
    state['records'] = []
    for i in range(65):
        message = 21 + i
        relative = base['local_path'].replace('/21-', f'/{message}-')
        file = work / relative
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_bytes(b'test')
        state['records'].append(dict(base, message_id=message, record_id=i + 1, local_path=relative))
    state['pending_scan_through'] = 85
    state['task'].update(target_count=65, deduplicated_count=65, limit=65)
    with conn:
        conn.execute('INSERT INTO tg_download_task_state(task_id,snapshot_json) VALUES (?,?)',
                     (task_id, json.dumps(state)))
    with server(binary, work, db):
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline:
            head = snapshots(conn)[task_id]
            if 'tgdown_sqlite' in head and head['snapshot']['task']['status'] in ('completed', 'error'):
                break
            time.sleep(0.1)
        assert head.get('tgdown_sqlite') == 1, head.keys()
        assert head['snapshot']['task']['status'] == 'completed', head['snapshot']['task'].get('error')
        assert head['snapshot']['last_scanned_message_id'] == 85 and head['record_count'] == 65
    with server(binary, work, db):
        assert snapshots(conn)[task_id] == head
        assert conn.execute('SELECT COUNT(*) FROM tg_download_task_part WHERE task_id=?',
                            (task_id,)).fetchone() == (3,)
    target = work / 'inline.db'
    command = [sys.executable, str(ROOT / 'scripts/export_sqlite_tasks.py'), str(db), str(target)]
    subprocess.run(command, check=True, capture_output=True)
    assert subprocess.run(command, capture_output=True).returncode != 0
    with closing(sqlite3.connect(target)) as old:
        inline = snapshots(old)[task_id]
        assert inline['last_scanned_message_id'] == 85 and inline['task']['status'] == 'completed'
        assert [r['message_id'] for r in inline['records']] == list(range(21, 86))
        assert old.execute('SELECT COUNT(*) FROM sys_menu').fetchone() == conn.execute(
            'SELECT COUNT(*) FROM sys_menu').fetchone()
    assert snapshots(conn)[task_id] == head
    part = conn.execute('SELECT payload,digest FROM tg_download_task_part '
                        'WHERE task_id=? AND part_num=1', (task_id,)).fetchone()
    with conn:
        conn.execute('DELETE FROM tg_download_task_part WHERE task_id=? AND part_num=1', (task_id,))
    broken = work / 'broken.db'
    assert subprocess.run([*command[:-1], str(broken)], capture_output=True).returncode != 0
    assert not broken.exists()
    with conn:
        conn.execute('INSERT INTO tg_download_task_part(task_id,part_num,payload,digest) '
                     'VALUES (?,1,?,?)', (task_id, *part))
    print('PASS  Legacy 65-record task split, restarted and exported intact, broken export rejected')


def run(binary, web, work):
    db = initialize(work, web)
    with closing(sqlite3.connect(db)) as conn:
        check_failed_startup(binary, work, db, conn)
        with server(binary, work, db):
            menus = check_schema(conn)
            assert snapshots(conn) == {}
        print('PASS 1  Empty SQLite startup, TG tables, menus, web index and captcha')
        if shutil.which('openssl'):
            subprocess.run(['openssl', 'req', '-x509', '-newkey', 'rsa:2048', '-nodes', '-days', '1',
                            '-subj', '/CN=localhost', '-addext', 'subjectAltName=IP:127.0.0.1',
                            '-out', 'cert.pem', '-keyout', 'key.pem'],
                           cwd=work, check=True, capture_output=True, timeout=15)
            with server(binary, work, db, ssl.create_default_context(cafile=work / 'cert.pem')):
                assert menus == check_schema(conn) and snapshots(conn) == {}
            print('PASS  HTTPS startup, trusted local certificate and graceful shutdown')
        good, missing = frozen_task(1), frozen_task(2)
        long_name, long_source = pending_long_name(work)
        source = work / good['records'][0]['local_path']
        source.parent.mkdir(parents=True)
        source.write_bytes(b'test')
        groups = [(41, '[]'), (42, json.dumps([dict(peer_id='-1000000000042', chat_type='channel',
                   title='测试频道', username='', joined=True, photo_id='9007199254740993')]))]
        with conn:
            conn.executemany('INSERT INTO tg_group_cache(account_id, snapshot) VALUES (?, ?)', groups)
            conn.execute('INSERT INTO tg_group_avatar(account_id,peer_id,photo_id,data_url) VALUES (?, ?, ?, ?)',
                         (42, -1000000000042, 9007199254740993, 'fixture-image'))
            conn.executemany('INSERT INTO tg_download_task_state(task_id,snapshot_json) VALUES (?,?)',
                             [(1, json.dumps(good)), (2, json.dumps(missing)), (3, json.dumps(long_name))])
        with server(binary, work, db):
            assert menus == check_schema(conn)
            deadline = time.monotonic() + 15
            while True:
                rows = snapshots(conn)
                if all(rows[key]['task']['status'] in ('completed', 'error') for key in (1, 2, 3)):
                    break
                if time.monotonic() >= deadline:
                    raise TimeoutError('Frozen tasks did not finish')
                time.sleep(0.1)
            assert rows[1]['task']['status'] == 'completed'
            assert rows[1]['last_scanned_message_id'] == 25 and rows[1].get('pending_scan_through') is None
            assert rows[2]['task']['status'] == 'error' and '原件缺失' in rows[2]['task']['error']
            assert rows[2]['last_scanned_message_id'] == 15 and rows[2]['pending_scan_through'] == 25
            assert rows[3]['task']['status'] == 'completed', rows[3]['task'].get('error')
            assert rows[3]['last_scanned_message_id'] == 25 and rows[3].get('pending_scan_through') is None
            saved = rows[3]['records'][0]
            assert saved['original_file_name'] == long_name['records'][0]['original_file_name']
            assert saved['deduplicated'] and work / saved['local_path'] == long_source
            processed = work / saved['processed_path']
            assert processed.parent == long_source.parent / 'processed/3/21'
            assert processed.name.startswith('电影🎬-') and processed.suffix == '.bin'
            assert len(processed.name.encode()) <= 255
            assert processed.read_bytes() == long_source.read_bytes() == b'long'
            for row in rows.values():
                assert row['task']['deduplicated_count'] == 1 and len(row['records']) == 1
            assert source.read_bytes() == b'test'
        print('PASS 2  Complete and long-name files committed 15 -> 25, missing file stayed at 15')
        with server(binary, work, db):
            assert menus == check_schema(conn)
            assert snapshots(conn) == rows
            assert conn.execute('SELECT account_id,snapshot FROM tg_group_cache ORDER BY account_id').fetchall() == groups
            assert conn.execute('SELECT photo_id,data_url FROM tg_group_avatar WHERE account_id=42').fetchone() == (
                9007199254740993, 'fixture-image')
        print('PASS  Group snapshots (empty and populated) and avatar survived restarts')
        assert snapshots(conn) == rows and source.read_bytes() == b'test'
        assert long_source.read_bytes() == processed.read_bytes() == b'long'
        check_copy_recovery(binary, work, db, conn)
        check_segmented_recovery(binary, work, db, conn)
        assert conn.execute('PRAGMA integrity_check').fetchone() == ('ok',)
        print('PASS 3  Stable snapshots, file bytes, deduplication counts, menus and SQLite integrity')


if __name__ == '__main__':
    if not __debug__:
        raise RuntimeError('Assertions must be enabled for this test')
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('binary', type=Path)
    parser.add_argument('web', type=Path)
    args = parser.parse_args()
    with TemporaryDirectory(prefix='tgdown-restart-') as temp:
        run(args.binary.resolve(strict=True), args.web.resolve(strict=True), Path(temp))
