import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import MagicMock, patch

import compare
import trial


class Measurements(unittest.TestCase):
    def test_live_profile_does_not_inherit_checkout_config(self):
        with patch.dict(compare.os.environ, GIT_DIR='checkout', GIT_CONFIG_COUNT='2',
                        GIT_CONFIG_KEY_1='url.example.insteadOf', GIT_CONFIG_VALUE_1='github'):
            profile = Path('tmp')
            env = trial.environment(profile)
            self.assertNotIn('GIT_DIR', env)
            self.assertNotIn('GIT_CONFIG_KEY_1', env)
            self.assertEqual(env['GIT_CONFIG_GLOBAL'], str(profile / 'global.gitconfig'))
            self.assertEqual(env['GIT_CONFIG_NOSYSTEM'], '1')
            self.assertEqual(env['GIT_CONFIG_KEY_0'], 'credential.helper')
            self.assertEqual(env['GIT_CONFIG_VALUE_0'], '')
        self.assertEqual(trial.order(1), trial.order(0)[::-1])

    def test_ime_requires_committed_chinese_on_disk(self):
        with patch.object(compare, 'ui', create=True) as ui, patch.object(compare, 'screen'), \
             patch.object(trial.time, 'sleep'):
            ui.logical_width.return_value = 992
            nodes = MagicMock()
            for saved, expected in [('Trial', 'failed'), ('zhongwen', 'failed'), ('中文', 'passed')]:
                nodes.read_bytes.return_value = json.dumps([dict(name=saved)]).encode()
                ui.pinyin_keys.return_value = dict(source='test')
                self.assertEqual(trial.pinyin(42, nodes)['status'], expected)

    def test_only_iced_uses_the_installed_executable(self):
        path = 'Programs/GitBoost Iced/gitboost-iced.exe'
        with patch.dict(compare.os.environ, ICED_EXECUTABLE=path):
            self.assertEqual(compare.executable(True), Path(path))
            self.assertEqual(compare.executable(False).parent, compare.NATIVE)

    def test_idle_checks_use_the_same_two_processes_and_reopen_both(self):
        with tempfile.TemporaryDirectory() as tmp, \
             patch.object(compare, 'ROOT', Path(tmp)), \
             patch.object(compare, 'RESULT', Path(tmp) / 'comparison.json'), \
             patch.object(compare, 'ui', create=True) as ui, \
             patch.object(compare, 'webkit', return_value=set()), \
             patch.object(compare, 'screen'), patch.object(compare, 'check', return_value=True), \
             patch.object(compare, 'stop') as stop, patch.object(compare, 'time') as clock, \
             patch.object(compare, 'measure') as measure, patch.object(compare.psutil, 'Popen') as popen:
            compare.RESULT.write_text(json.dumps(dict(revision='test', Iced=dict(unregistered=True),
                                                      Tauri=dict(unregistered=True))))
            clock.monotonic.return_value = 0
            measure.side_effect = lambda proc, baseline, row, stage: row['memory'].update({stage: {}})
            procs = [MagicMock(pid=i) for i in (10, 11)]
            for proc in procs:
                proc.num_threads.return_value = proc.num_handles.return_value = proc.num_fds.return_value = 3
                proc.cpu_times.return_value = MagicMock(user=1, system=2)
            popen.side_effect = procs
            result = dict(revision='test')
            compare.soak(result)
            for name in ('Iced', 'Tauri'):
                self.assertEqual(result[name]['trayChecks'], 121)
                self.assertEqual(result[name]['cycles'], 25)
                self.assertTrue(result[name]['reopened'])
                self.assertEqual(result[name]['memory']['idle30min']['cpuSeconds'], 3)
                self.assertEqual(result[name]['memory']['idle30min']['completedCycles'], 10)
                self.assertEqual(result[name]['memory']['idle120min']['completedCycles'], 25)
            self.assertEqual(popen.call_count, 2)
            self.assertEqual(ui.tray_click.call_count, 52)
            self.assertEqual(stop.call_count, 2)
            clock.sleep.assert_any_call(7200)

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
