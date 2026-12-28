"""Exercise the installed Iced app with a fresh, disposable profile."""
from pathlib import Path
import json
import os
import platform
import subprocess
import sys
import tempfile
import time
from urllib.parse import urlsplit

import psutil
import compare

ROOT = compare.ROOT
WIN = compare.WIN
REPOS = ('octocat/Hello-World', 'rust-lang/regex', 'DiscoverBox/gitboost', 'git/git')
OUT = ROOT / 'trial.json'


def environment(profile):
    # Public URLs only. Never inherit a runner checkout, auth helper or rewrite.
    env = {k: v for k, v in os.environ.items() if not k.startswith('GIT_')}
    env.update(GIT_CONFIG_GLOBAL=str(profile / 'global.gitconfig'), GIT_CONFIG_NOSYSTEM='1',
               GIT_TERMINAL_PROMPT='0', GITBOOST_TRIAL_PROFILE=str(profile),
               GIT_CONFIG_COUNT='1', GIT_CONFIG_KEY_0='credential.helper', GIT_CONFIG_VALUE_0='')
    return env


def prepare(profile, target):
    command = ['cargo', 'test', '--release', '--locked', '--manifest-path',
               str(ROOT / 'Cargo.toml'), '--test', 'live_profile']
    if target:
        command.extend(['--target', target])
    if os.getenv('PROTECTED_CORE') == 'false':
        command.append('--no-default-features')
    return subprocess.run(command + ['--', '--ignored', '--nocapture'], cwd=ROOT,
                          env=environment(profile), timeout=600).returncode == 0


def git_output(cwd, env, *args):
    return subprocess.check_output(['git', *args], env=env, cwd=cwd,
                                   text=True, timeout=30, stderr=subprocess.PIPE).strip()


def order(index):
    return ('direct', 'iced') if index % 2 == 0 else ('iced', 'direct')


def benchmark(profile, output, repeats=3):
    env = environment(profile)
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        other = 'https://github.com/rust-lang/cargo.git'
        output['outsideAllowlistDirect'] = git_output(root, env, 'ls-remote', '--get-url', other) == other
        assert output['outsideAllowlistDirect']
        rows = output['clones'] = []
        for repo in REPOS:
            url = f'https://github.com/{repo}.git'
            for i in range(repeats):
                for mode in order(i):
                    which = env if mode == 'iced' else environment(root)
                    resolved = git_output(root, which, 'ls-remote', '--get-url', url)
                    if mode == 'direct':
                        assert resolved == url
                    actual = urlsplit(resolved)
                    assert actual.scheme == 'https' and not actual.username and not actual.query
                    row = dict(repo=repo, round=i + 1, mode=mode, host=actual.hostname,
                               routed=resolved != url, success=False)
                    rows.append(row)
                    if mode == 'iced' and resolved == url:
                        row['error'] = 'no active route'
                        continue
                    dest = root / str(len(rows))
                    started = time.monotonic()
                    try:
                        proc = subprocess.run(['git', '-c', 'fetch.fsckObjects=true',
                                               '-c', 'http.lowSpeedLimit=100', '-c', 'http.lowSpeedTime=15',
                                               'clone', '-q', '--depth=1', '--no-tags', '--no-checkout',
                                               '--single-branch', url, str(dest)],
                                              env=which, cwd=root, capture_output=True, timeout=75)
                        row['ms'] = round((time.monotonic() - started) * 1000)
                        if proc.returncode:
                            error = proc.stderr.decode(errors='replace').lower()
                            row['error'] = next((s for s in ['403', '404', '502', '503', '504',
                                'timed out', 'early eof', 'could not resolve', 'rpc failed',
                                'not found', 'authentication', 'not supported'] if s in error),
                                f'git exit {proc.returncode}')
                            continue
                        def git(*args):
                            return git_output(dest, which, *args)
                        git('fsck', '--no-reflogs', '--no-dangling')
                        row.update(head=git('rev-parse', 'HEAD'), tree=git('rev-parse', 'HEAD^{tree}'),
                                   original=git('config', '--local', 'remote.origin.url') == url,
                                   pushDirect=git('remote', 'get-url', '--push', 'origin') == url,
                                   success=True)
                        assert row['original'] and row['pushDirect']
                    except subprocess.TimeoutExpired:
                        row['error'] = 'timeout'
                    except subprocess.CalledProcessError:
                        row['error'] = 'post-clone validation failed'
                    finally:
                        print(row, flush=True)
                a, b = rows[-2:]
                if a['success'] and b['success']:
                    a['sameContent'] = b['sameContent'] = (a['head'], a['tree']) == (b['head'], b['tree'])
        time.sleep(2)
        log = profile / 'logs/usage.jsonl'
        output['trace'] = []
        if log.exists():
            for line in log.read_bytes().splitlines():
                event = json.loads(line)
                if event.get('command') in ('clone', 'fetch', 'ls-remote'):
                    output['trace'].append({k: event.get(k) for k in ('command', 'connectionHost', 'exitCode')})


def launch(profile):
    proc = psutil.Popen([str(compare.executable()), '--isolated', '--background'],
                        env=environment(profile), cwd=profile)
    try:
        compare.wait_for(lambda: compare.ui.tray(proc.pid), 'fresh tray', 25)
        time.sleep(2)
        assert compare.check(proc, False)
        return proc
    except BaseException:
        compare.stop(proc)
        raise


def manage_button(screen, width):
    # The trial profile contains one custom node. Look for the blue Manage
    # link next to Test below the settings switches, not the Save button.
    inset = 22 if width <= 948 else 34 if width <= 1080 else 54
    scale = screen.width / width
    x = width - inset - 28

    def link_at(center, y):
        span = range(round((center - 12) * scale), round((center + 12) * scale))
        pixels = (screen.getpixel((column, y)) for column in span)
        return sum(r < 125 and b > 170 and b - g > 50 and g - r > 30 for r, g, b in pixels) >= 2

    rows = [y for y in range(screen.height // 3, screen.height - round(290 * scale))
            if link_at(x, y) and link_at(x - 44, y)]
    if len(rows) >= 5:
        return x, round((rows[0] + rows[-1]) / (2 * scale)) + (29 if WIN else 0)
    return None


def open_node_editor(ui, pid):
    from PIL import Image
    ui.focus(pid)
    ui.click(pid, 60, 329)
    time.sleep(1)
    tag = 'GitBoost-settings' if os.getenv('PROTECTED_CORE') else 'Input-settings'
    for _ in range(3):
        ui.scroll_settings(pid)
        time.sleep(1)
        ui.capture(pid, tag)
        with Image.open(ROOT / (tag + '.png')) as image:
            button = manage_button(image.convert('RGB'), ui.logical_width(pid))
        if button:
            ui.click(pid, *button)
            return
    raise TimeoutError('Manage link not visible after scrolling settings')


def pinyin(pid, nodes):
    ui = compare.ui
    open_node_editor(ui, pid)

    def capture(stage):
        time.sleep(1)
        compare.screen(pid, 'GitBoost-' + stage)

    capture('edit')
    ime = ui.pinyin_keys(pid, capture)
    if 'status' not in ime:
        capture('saved')
        saved = json.loads(nodes.read_bytes())[0]['name']
        ime.update(saved=saved, status='passed' if saved == '中文' else 'failed')
    return ime


def preferences(settings):
    state = json.loads(settings.read_bytes())
    # Failover and startup can legitimately rewrite currentNodeId and lastAppliedAt.
    return {k: state[k] for k in ('accelerationEnabled', 'routeScope', 'healthCheckMinutes',
            'launchAtLogin', 'logLevel', 'mcpEnabled', 'usageLoggingEnabled', 'consentAcknowledgedAt')}


def exercise(profile, result):
    ui = compare.ui
    settings = profile / 'settings.json'
    node = dict(id='trial', name='Trial', rewriteBase='https://example.org/https://github.com/',
                enabled=False, builtIn=False)
    nodes = profile / 'nodes.json'
    nodes.write_text(json.dumps([node]), encoding='utf-8')
    proc = launch(profile)
    try:
        benchmark(profile, result)
        # A competing process must fail before changing the existing profile.
        before = preferences(settings)
        duplicate = subprocess.run([str(compare.executable()), '--isolated', '--background'],
                                   env=environment(profile), cwd=profile, timeout=12, capture_output=True)
        assert duplicate.returncode and compare.check(proc, False) and preferences(settings) == before
        result['excludedDuplicate'] = True
        proc.kill()
        proc.wait(10)
    finally:
        compare.stop(proc)
    time.sleep(1)
    proc = launch(profile)
    try:
        result['restartAfterKill'] = preferences(settings) == before and ui.tray(proc.pid) is not None
        assert result['restartAfterKill']
        if before['accelerationEnabled']:
            url = f'https://github.com/{REPOS[0]}.git'
            result['routeSurvived'] = git_output(profile, environment(profile), 'ls-remote', '--get-url', url) != url
            try:
                head = git_output(profile, environment(profile), 'ls-remote', url, 'HEAD')
                result['readAfterKill'] = head.endswith('\tHEAD')
            except subprocess.SubprocessError:
                result['readAfterKill'] = False
        ui.tray_click(proc.pid)
        compare.wait_for(lambda: compare.check(proc, True), 'recovered main window')
        time.sleep(2)
        try:
            try:
                result['ime'] = pinyin(proc.pid, nodes)
            except TimeoutError as error:
                if WIN:
                    raise
                # Separate a missed scroll in the recovered status-item window
                # from IME support. Keep the evidence and reuse the same profile.
                result['recoveredEditorError'] = str(error)
                print('Recovered window:', error, 'Retrying IME on foreground launch.', flush=True)
                compare.screen(proc.pid, 'GitBoost-recovered-settings')
                compare.stop(proc)
                proc = psutil.Popen([str(compare.executable()), '--isolated'],
                                    env=environment(profile), cwd=profile)
                compare.wait_for(lambda: compare.check(proc, True), 'foreground relaunch', 25)
                time.sleep(2)
                assert preferences(settings) == before
                result['ime'] = pinyin(proc.pid, nodes)
        except Exception as error:
            result['ime'] = dict(status='unverified', error=type(error).__name__)
            print('IME trial could not finish:', error)
    finally:
        compare.stop(proc)
    # Damage the node catalog while Git is still registered. A healthy user
    # list must survive, and a rebuilt catalog must not silently switch hosts.
    catalog = profile / 'system-nodes.json'
    original_nodes = nodes.read_bytes()
    catalog.write_bytes(b'[]')
    proc = launch(profile)
    try:
        url = f'https://github.com/{REPOS[0]}.git'
        assert json.loads(catalog.read_bytes()) and nodes.read_bytes() == original_nodes
        assert any(p.read_bytes() == b'[]' for p in (profile / 'backups').glob('*-corrupt-system-nodes.json'))
        assert not preferences(settings)['accelerationEnabled']
        assert git_output(profile, environment(profile), 'ls-remote', '--get-url', url) == url
        result['catalogRecovery'] = True
    finally:
        compare.stop(proc)
    broken = b'{"partial":'
    damaged = ['settings.json', 'health.json', 'routes.json', 'nodes.json']
    for name in damaged:
        (profile / name).write_bytes(broken)
    proc = launch(profile)
    try:
        result['quarantined'] = [name for name in damaged if any(
            p.read_bytes() == broken for p in (profile / 'backups').glob('*-corrupt-' + name))]
        state = json.loads(settings.read_bytes())
        url = f'https://github.com/{REPOS[0]}.git'
        assert not state['accelerationEnabled'] and not state['mcpEnabled']
        assert json.loads((profile / 'routes.json').read_bytes()) == []
        assert json.loads((profile / 'health.json').read_bytes()) == {}
        assert json.loads(nodes.read_bytes()) == []
        assert git_output(profile, environment(profile), 'ls-remote', '--get-url', url) == url
        assert len(result['quarantined']) == len(damaged)
        ui.tray_click(proc.pid)
        compare.wait_for(lambda: compare.check(proc, True), 'safe startup')
        time.sleep(2)
        compare.screen(proc.pid, 'GitBoost-recovered')
        result['safeRecovery'] = True
    finally:
        compare.stop(proc)


def verify(result):
    assert result['prepared'] and result['routeSurvived'] and result['readAfterKill'], 'restart/read failed'
    expected = [(repo, i + 1, mode) for repo in REPOS for i in range(3) for mode in order(i)]
    rows = result['clones']
    assert [(r['repo'], r['round'], r['mode']) for r in rows] == expected, 'incomplete clone matrix'
    for row in rows:
        assert row['success'] and row.get('sameContent') and row['original'] and row['pushDirect'], row
        assert row['routed'] == (row['mode'] == 'iced'), row
    ime = result['ime']
    assert ime['status'] == 'passed' and ime.get('saved') == '中文', ime


def run(target):
    if os.getenv('RUNNER_ENVIRONMENT') != 'github-hosted' or os.getenv('GITHUB_ACTIONS') != 'true':
        raise RuntimeError('Disposable desktop only')
    previous = json.loads(compare.RESULT.read_bytes())
    assert previous['revision'] == os.environ['GITHUB_SHA'] and previous['unregistered']
    data = Path(os.environ['APPDATA']) if WIN else Path.home() / 'Library/Application Support'
    profile = data / 'pro.gitboost.iced'
    result = dict(platform=platform.platform(), revision=previous['revision'])
    with tempfile.TemporaryDirectory(dir=data) as tmp:
        if profile.exists():
            raise RuntimeError('Refusing to replace an existing isolated profile')
        try:
            result['prepared'] = prepare(profile, target)
            if not profile.is_dir():
                raise RuntimeError('Failed to initialize disposable profile')
            exercise(profile, result)
            print('Chinese input:', json.dumps(result['ime']), flush=True)
            verify(result)
        finally:
            OUT.write_text(json.dumps(result, indent=2, ensure_ascii=False), encoding='utf-8')
            if profile.exists():
                profile.rename(Path(tmp) / 'trial')


if __name__ == '__main__':
    if WIN:
        import windows_ui as ui
    else:
        import mac_ui as ui
    compare.ui = ui
    run(sys.argv[1])
