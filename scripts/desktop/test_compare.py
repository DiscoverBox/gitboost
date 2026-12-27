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

    def test_idle_checks_keep_one_process_and_reopen_it(self):
        with tempfile.TemporaryDirectory() as tmp, \
             patch.object(compare, 'ROOT', Path(tmp)), \
             patch.object(compare, 'RESULT', Path(tmp) / 'desktop.json'), \
             patch.object(compare, 'ui', create=True) as ui, \
             patch.object(compare, 'executable', return_value='GitBoost'), \
             patch.object(compare, 'screen'), patch.object(compare, 'check', return_value=True), \
             patch.object(compare, 'stop') as stop, patch.object(compare, 'time') as clock, \
             patch.object(compare, 'measure') as measure, patch.object(compare.psutil, 'Popen') as popen:
            compare.RESULT.write_text(json.dumps(dict(revision='test', unregistered=True)))
            clock.monotonic.return_value = 0
            measure.side_effect = lambda proc, row, stage: row['memory'].update({stage: {}})
            proc = popen.return_value
            proc.pid = 10
            proc.num_threads.return_value = proc.num_handles.return_value = proc.num_fds.return_value = 3
            proc.cpu_times.return_value = MagicMock(user=1, system=2)
            result = dict(revision='test')
            compare.soak(result)
            self.assertEqual(result['trayChecks'], 121)
            self.assertEqual(result['cycles'], 25)
            self.assertTrue(result['reopened'])
            self.assertEqual(result['memory']['idle30min']['completedCycles'], 10)
            self.assertEqual(result['memory']['idle120min']['completedCycles'], 25)
            self.assertEqual(popen.call_count, 1)
            self.assertEqual(ui.tray_click.call_count, 26)
            stop.assert_called_once_with(proc)
            clock.sleep.assert_any_call(7200)

    def test_measurement_only_counts_app_and_its_children(self):
        proc, child = MagicMock(pid=1), MagicMock(pid=2)
        proc.children.return_value = [child]
        proc.memory_info.return_value.rss = compare.MIB
        child.memory_info.return_value.rss = 2 * compare.MIB
        with patch.object(compare.sys, 'platform', 'darwin'), patch.object(compare, 'ui', create=True) as ui:
            ui.footprint.return_value = compare.MIB
            value = compare.sample(proc)
        self.assertEqual(value['main'], compare.MIB)
        self.assertEqual(value['total'], 3 * compare.MIB)
        self.assertEqual(value['footprint'], 2 * compare.MIB)

    def test_one_outlier_does_not_change_the_median(self):
        samples = [dict(main=n * compare.MIB, tree=None, total=None, private=None) for n in (6, 2, 5, 1, 500, 4, 3)]
        with patch.object(compare.time, 'sleep'), patch.object(compare, 'sample', side_effect=samples):
            data = {'memory': {}}
            compare.measure(None, data, 'cold')
        self.assertEqual(data['memory']['cold']['medianMiB'], {'main': 4.0})


if __name__ == '__main__':
    unittest.main()
