"""Checks that use actual child processes, Git configuration and memory readings."""
import os
from pathlib import Path
from statistics import median
import subprocess
import sys
import tempfile
import unittest

import psutil

import compare
import trial

if sys.platform == 'darwin':
    import mac_ui
    compare.ui = mac_ui


class Measurements(unittest.TestCase):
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
