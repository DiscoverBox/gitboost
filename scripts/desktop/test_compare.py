"""Checks that use actual child processes, Git configuration and memory readings."""
import os
from pathlib import Path
from statistics import median
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

import psutil

import compare
import trial

if sys.platform == 'darwin':
    import mac_ui
    compare.ui = mac_ui


class Measurements(unittest.TestCase):
    @unittest.skipUnless(sys.platform == 'darwin', 'requires Quartz')
    def test_compact_and_settings_windows(self):
        for width, height in [(380, 520), (820, 580), (960, 660)]:
            bounds = dict(Width=width, Height=height)
            self.assertTrue(mac_ui.main_window(0, bounds))
            self.assertFalse(mac_ui.main_window(1, bounds))
        self.assertFalse(mac_ui.main_window(0, dict(Width=500, Height=530)))
        windows = [dict(kCGWindowOwnerPID=42, kCGWindowLayer=0,
                        kCGWindowBounds=dict(Width=w, Height=h))
                   for w, h in [(380, 520), (820, 580)]]
        with patch.object(mac_ui.q, 'CGWindowListCopyWindowInfo', return_value=windows):
            self.assertFalse(mac_ui.picker(42))
            windows.append(dict(kCGWindowOwnerPID=43, kCGWindowLayer=0,
                                kCGWindowOwnerName='Open and Save Panel Service',
                                kCGWindowBounds=dict(Width=850, Height=520)))
            self.assertTrue(mac_ui.picker(42))

    def test_manage_requires_both_links_in_first_node_row(self):
        from PIL import Image
        for scale in (1, 2):
            image = Image.new('RGB', (1024 * scale, 681 * scale), 'white')
            def blue(x, y):
                image.paste('#1377cc', ((x - 6) * scale, (y - 5) * scale,
                                        (x + 6) * scale, (y + 6) * scale))
            for x in (918, 962):
                blue(x, 120)  # Save button
                blue(x, 413)  # Refresh link below the node
            y = 171 if trial.WIN else 200
            blue(918, y)
            self.assertIsNone(trial.manage_button(image, 1024))
            blue(962, y)
            self.assertEqual(trial.manage_button(image, 1024), (962, 200))

    @unittest.skipUnless(sys.platform == 'darwin', 'requires Quartz')
    def test_scroll_hovers_and_sends_wheel_at_same_window_relative_point(self):
        bounds = dict(X=10, Y=25, Width=1000, Height=700)
        with patch.object(mac_ui, 'q') as quartz, patch.object(mac_ui.time, 'sleep'), \
                patch.object(mac_ui, 'visible', return_value=[bounds]), \
                patch.object(mac_ui, 'foreground', return_value=True) as foreground:
            mac_ui.scroll_settings(42)
            point = (610, 424)
            quartz.CGEventCreateMouseEvent.assert_called_once_with(None, quartz.kCGEventMouseMoved, point, 0)
            quartz.CGEventCreateScrollWheelEvent.assert_called_with(None, quartz.kCGScrollEventUnitPixel, 1, -150)
            self.assertGreater(quartz.CGEventSetLocation.call_count, 0)
            for event in quartz.CGEventSetLocation.call_args_list:
                self.assertEqual(event.args[1], point)
            foreground.return_value = False
            quartz.CGEventPost.reset_mock()
            with self.assertRaisesRegex(RuntimeError, 'foreground'):
                mac_ui.scroll_settings(42)
            quartz.CGEventPost.assert_not_called()

    def test_live_profile_does_not_inherit_checkout_config(self):
        env = dict(os.environ, GIT_DIR='checkout', GIT_CONFIG_COUNT='2',
                   GIT_CONFIG_KEY_0='credential.helper', GIT_CONFIG_VALUE_0='store',
                   GIT_CONFIG_KEY_1='url.example.insteadOf', GIT_CONFIG_VALUE_1='https://github.com/')
        with tempfile.TemporaryDirectory() as tmp:
            subprocess.run([sys.executable, '-c', '''
from pathlib import Path
import sys
import trial
root = Path(sys.argv[1])
env = trial.environment(root)
assert 'GIT_DIR' not in env and 'GIT_CONFIG_KEY_1' not in env
assert env['GIT_CONFIG_GLOBAL'] == str(root / 'global.gitconfig')
assert env['GIT_CONFIG_NOSYSTEM'] == '1'
assert trial.git_output(root, env, 'config', '--get', 'credential.helper') == ''
url = 'https://github.com/octocat/Hello-World.git'
assert trial.git_output(root, env, 'ls-remote', '--get-url', url) == url
''', tmp], cwd=Path(__file__).parent, env=env, check=True, timeout=30)
        self.assertEqual(trial.order(1), trial.order(0)[::-1])

    def test_measurement_counts_app_and_child_and_uses_medians(self):
        parent = psutil.Process()
        child = psutil.Popen([sys.executable, '-c', 'import time; time.sleep(60)'])
        try:
            report = {'memory': {}}
            compare.measure(parent, report, 'active')
            entry = report['memory']['active']
            for sample in entry['samples']:
                parts = sample['processes']
                self.assertIn(child.pid, parts)
                self.assertEqual(sample['main'], parts[parent.pid]['rss'])
                self.assertEqual(sample['total'], sum(p['rss'] for p in parts.values()))
            rss = [s['total'] for s in entry['samples']]
            self.assertEqual(entry['medianMiB']['total'], round(median(rss) / compare.MIB, 2))
        finally:
            compare.stop(child)
