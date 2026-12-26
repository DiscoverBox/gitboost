import json
import unittest
from unittest.mock import patch

import compare


class Measurements(unittest.TestCase):
    def test_background_launch_starts_with_a_hidden_window_on_both_platforms(self):
        # Tauri replaces the full window array with the Windows override.
        for config in ('tauri.conf.json', 'tauri.windows.conf.json'):
            window = json.loads((compare.ROOT / 'src-tauri' / config).read_text(
                encoding='utf-8'))['app']['windows'][0]
            self.assertIs(window.get('visible'), False)

    def test_samples_distinguish_root_children_and_possible_webkit_helpers(self):
        class Process:
            def __init__(self, pid):
                self.pid = pid
            def children(self, recursive):
                self.assert_recursive = recursive
                return [Process(2)]
            def create_time(self):
                return self.pid
            def name(self):
                return 'Worker'
            def memory_info(self):
                return type('Memory', (), dict(rss=self.pid * compare.MIB))

        with patch.object(compare.sys, 'platform', 'darwin'), \
             patch.object(compare, 'ui', create=True) as ui, \
             patch.object(compare, 'webkit', return_value={2, 3, 4}), \
             patch.object(compare.psutil, 'Process', Process):
            ui.footprint.return_value = compare.MIB
            value = compare.sample(Process(1), {4})
        self.assertEqual(value['footprint'], 3 * compare.MIB)
        self.assertEqual(value['main'], compare.MIB)
        self.assertEqual(value['tree'], 3 * compare.MIB)
        self.assertEqual(value['total'], 6 * compare.MIB)
        self.assertTrue(value['processes'][3]['xpc'])

    def test_one_outlier_does_not_change_the_median(self):
        samples = [dict(main=n * compare.MIB, tree=None, total=None, private=None) for n in (6, 2, 5, 1, 500, 4, 3)]
        with patch.object(compare.time, 'sleep'), patch.object(compare, 'sample', side_effect=samples):
            data = {'memory': {}}
            compare.measure(None, set(), data, 'cold')
        self.assertEqual(data['memory']['cold']['medianMiB'], {'main': 4.0})


if __name__ == '__main__':
    unittest.main()
