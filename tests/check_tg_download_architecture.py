"""Check the download service's source-level boundaries. No database or network."""
from pathlib import Path
import re
import sys

ROOT = Path(__file__).resolve().parents[1]
TG = ROOT / 'src/service/tg'
SERVICE = TG / 'stg_download'


def production(path):
    # Inline test modules follow production code. External test modules are
    # intentionally outside this check and can exercise the public HTTP handlers.
    source = path.read_text(encoding='utf-8')
    body = re.split(r'(?m)^#\[cfg\(test\)\]\s*mod \w+\s*\{', source, maxsplit=1)[0]
    return re.sub(r'(?m)//.*$', '', body)


def check():
    writes = {'save_state': [], 'delete_state': []}
    for path in [SERVICE.with_suffix('.rs'), *SERVICE.glob('*.rs')]:
        code = production(path)
        for method, sites in writes.items():
            sites.extend([path.name] * len(re.findall(rf'\b{method}\s*\(', code)))
        if path.stem in {'state', 'records'} and re.search(r'\basync\b|\.await\b|\bstd::fs\b', code):
            yield f'{path.name}: move I/O out of task and record transitions'
        if path.stem == 'scanning' and re.search(r'\b(registry|checkpoint|TgDownloadPersistence)\b', code):
            yield 'scanning.rs: return a ScanPage to the runner without accessing task storage'
    for method, sites in writes.items():
        if sites != ['checkpoint.rs']:
            yield f'{method} must have a single adapter in checkpoint.rs, found {sites}'

    for path in [TG / 'media_files.rs', TG / 'media_pipeline.rs', *(TG / 'media_pipeline').glob('*.rs')]:
        if path.name != 'delivery_cases.rs' and re.search(r'\bstg_download\b', production(path)):
            yield f'{path.name}: shared file rules and the media pipeline cannot depend on stg_download'

    router = production(ROOT / 'src/api/tg.rs')
    routes = re.findall(r'\.route\(\s*"([^"]+)"(?:(?!\.route\()[\s\S])*?\b(get|post|delete)\(stg_download::(\w+)\)', router)
    expected = {
        ('/scan', 'post', 'scan'), ('/download', 'post', 'download'),
        ('/tasks', 'get', 'task_list'), ('/tasks/detail', 'get', 'task_detail'),
        ('/tasks/resources', 'get', 'task_resources'), ('/tasks/create', 'post', 'create_task'),
        ('/tasks/delete', 'delete', 'delete_task'), ('/tasks/pause', 'post', 'pause_task'),
        ('/tasks/resume', 'post', 'resume_task'),
    }
    for route in sorted(expected.difference(routes)):
        yield f'missing download route {route}'
    if 'stg_download::restore_tasks(' not in production(ROOT / 'src/app.rs'):
        yield 'application startup must restore download tasks'


if __name__ == '__main__':
    errors = list(check())
    if errors:
        sys.exit('\n'.join(errors))
    print('TG download module boundaries, nine routes and startup entry verified')
