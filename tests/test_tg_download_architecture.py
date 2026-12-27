"""Mutation checks for the service boundary guard. No edits to the checkout."""
import shutil
import tempfile
import unittest
from pathlib import Path

from check_tg_download_architecture import TG, check


class DownloadBoundaries(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.tg = Path(directory.name) / 'tg'
        shutil.copytree(TG, self.tg)

    def append(self, relative, body):
        path = self.tg / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        with path.open('a', encoding='utf-8') as file:
            file.write('\n' + body + '\n')

    def test_clean_service_and_test_only_writes(self):
        self.append('stg_download/checkpoint/tests/fixture.rs', 'db.save_state(s).await;')
        self.append('stg_download/queries/tests.rs', 'db.delete_state(id).await;')
        self.append('stg_download/queries/detail_page.rs',
                    '#[cfg(test)]\nmod fixture {\n    fn setup() { db.save_state(s); }\n}')
        self.assertEqual(list(check(self.tg)), [])

    def test_each_production_write_including_nested_pages_is_reported(self):
        for name, method in [('queries.rs', 'save_state'), ('queries/detail_page.rs', 'save_state'),
                             ('queries/download_page.rs', 'delete_state'),
                             ('another/level/future.rs', 'delete_state')]:
            with self.subTest(name=name):
                path = 'stg_download/' + name
                self.append(path, f'fn bypass() {{ db.{method}(value); }}')
                self.assertTrue(any(method in e and path in e for e in check(self.tg)))

    def test_adapter_cannot_be_moved_to_another_checkpoint_file(self):
        service = self.tg / 'stg_download'
        (service / 'queries').mkdir(exist_ok=True)
        (service / 'checkpoint.rs').rename(service / 'queries/checkpoint.rs')
        errors = list(check(self.tg))
        self.assertEqual(len(errors), 2)
        self.assertTrue(all('queries/checkpoint.rs' in e for e in errors))

    def test_one_line_fixture_does_not_hide_the_following_function(self):
        self.append('stg_download/queries/extra.rs',
                    '#[cfg(test)] mod fixture { fn setup() { db.save_state(s); } }\n'
                    'fn bypass() {\n    db.delete_state(id);\n}')
        errors = list(check(self.tg))
        self.assertEqual(len(errors), 1)
        self.assertIn('delete_state', errors[0])
        self.assertIn('queries/extra.rs', errors[0])

    def test_shared_modules_and_code_after_inline_tests_are_checked(self):
        self.append('media_files/checks/extra.rs', 'use super::stg_download;')
        self.append('media_pipeline/other/delivery_cases.rs', 'use super::stg_download;')
        self.append('stg_download/registry.rs', 'fn bypass() { db.save_state(s); }')
        self.append('stg_download/state/cycle.rs', 'async fn fetch() {}')
        errors = '\n'.join(check(self.tg))
        for name in ['checks/extra.rs', 'other/delivery_cases.rs', 'registry.rs', 'state/cycle.rs']:
            self.assertIn(name, errors)


if __name__ == '__main__':
    unittest.main()
