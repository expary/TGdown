"""Check the download service's source-level boundaries. No database or network."""
from pathlib import Path
import re
import sys

ROOT = Path(__file__).resolve().parents[1]
TG = ROOT / 'src/service/tg'
# These files are included inside media_pipeline's cfg(test) module only.
TEST_INCLUDES = {'media_pipeline/' + name + '_cases.rs' for name in ('delivery', 'bot_upload', 'caption')}


def production(path):
    # Top-level Rust modules here use rustfmt indentation. Strip only the
    # test block, so a production function below it is still checked.
    source = path.read_text(encoding='utf-8')
    body = re.sub(
        r'(?ms)^#\[cfg\(test\)\]\s*(?:pub(?:\([^)]*\))?\s+)?mod \w+\s*\{'
        r'(?:[^\n]*\}[ \t]*$|.*?^\})', '', source)
    return re.sub(r'(?m)//.*$', '', body)


def modules(root):
    yield root.with_suffix('.rs')
    for path in sorted(root.rglob('*.rs')):
        relative = path.relative_to(root)
        if path.name == 'tests.rs' or 'tests' in relative.parts[:-1]:
            continue
        if path.relative_to(root.parent).as_posix() not in TEST_INCLUDES:
            yield path


def check(tg=TG):
    service = tg / 'stg_download'
    writes = {'save_state': [], 'delete_state': []}
    for path in modules(service):
        location = path.relative_to(tg).as_posix()
        code = production(path)
        for method, sites in writes.items():
            sites.extend([location] * len(re.findall(rf'\b{method}\s*\(', code)))
        module = path.relative_to(service).parts[0].removesuffix('.rs') if path.parent != tg else ''
        if module in {'state', 'records'} and re.search(r'\basync\b|\.await\b|\bstd::fs\b', code):
            yield f'{location}: move I/O out of task and record transitions'
        if module == 'scanning' and re.search(r'\b(registry|checkpoint|TgDownloadPersistence)\b', code):
            yield f'{location}: return a ScanPage to the runner without accessing task storage'
    for method, sites in writes.items():
        if sites != ['stg_download/checkpoint.rs']:
            yield f'{method} must have a single adapter in checkpoint.rs, found {sites}'

    for root in [tg / 'media_files', tg / 'media_pipeline']:
        for path in modules(root):
            if re.search(r'\bstg_download\b', production(path)):
                yield f'{path.relative_to(tg)}: shared file rules and the media pipeline cannot depend on stg_download'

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
