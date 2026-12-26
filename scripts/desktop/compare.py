"""Compare unchanged release executables on fresh GitHub-hosted desktop runners."""
from pathlib import Path
import json
import os
import platform
from statistics import median
import subprocess
import sys
import time
import traceback

import psutil

WIN = sys.platform == 'win32'
ROOT = Path(__file__).resolve().parents[2]
NATIVE = ROOT / 'native'
RESULT = ROOT / 'comparison.json'
MIB = 1024 ** 2


def wait_for(check, name, timeout=8):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if check():
            return
        time.sleep(.15)
    raise RuntimeError('Timeout waiting for ' + name)


def webkit():
    if WIN:
        return set()
    # macOS may assign WebKit XPC services to launchd instead of the app.
    return {p.pid for p in psutil.process_iter(['name'])
            if (p.info.get('name') or '').startswith('com.apple.WebKit.')}


def sample(proc, baseline):
    descendants = {p.pid for p in proc.children(recursive=True)}
    extras = webkit() - baseline - descendants
    parts = {}
    for pid in [proc.pid, *sorted(descendants | extras)]:
        try:
            p = psutil.Process(pid)
            # Only count the cohort of WebKit helpers started with this app.
            if pid in extras and p.create_time() - proc.create_time() > 8:
                continue
            mem = p.memory_info()
            parts[pid] = dict(name=p.name(), rss=mem.rss,
                              private=getattr(mem, 'private', None), xpc=pid in extras)
            if sys.platform == 'darwin':
                parts[pid]['footprint'] = ui.footprint(pid)
        except (psutil.NoSuchProcess, psutil.AccessDenied):
            if pid == proc.pid:
                raise
    return dict(main=parts[proc.pid]['rss'],
                tree=sum(d['rss'] for d in parts.values() if not d['xpc']),
                total=sum(d['rss'] for d in parts.values()),
                private=sum(d['private'] or 0 for d in parts.values()) if WIN else None,
                footprint=(sum(d['footprint'] for d in parts.values())
                           if all(d.get('footprint') for d in parts.values()) else None),
                processes=parts)


def measure(proc, baseline, report, stage):
    samples = []
    for _ in range(7):
        samples.append(sample(proc, baseline))
        time.sleep(.4)
    measures = {k: round(median(s[k] for s in samples) / MIB, 2)
                for k in ('main', 'tree', 'total', 'private', 'footprint')
                if all(s.get(k) is not None for s in samples)}
    print(stage, measures, flush=True)
    report['memory'][stage] = dict(medianMiB=measures, samples=samples)


def executable(iced):
    if iced and os.getenv('ICED_EXECUTABLE'):
        return Path(os.environ['ICED_EXECUTABLE'])
    return NATIVE / (('gitboost-iced' if iced else 'GitBoost') + ('.exe' if WIN else ''))


def check(proc, shown):
    assert proc.is_running() and proc.status() != psutil.STATUS_ZOMBIE, 'unexpected process exit'
    n = len(ui.visible(proc.pid))
    assert n <= 1, 'duplicate main windows'
    return n == int(shown)


def stop(proc):
    if proc and proc.is_running():
        proc.terminate()
        try:
            proc.wait(8)
        except psutil.TimeoutExpired:
            proc.kill()
            proc.wait(5)


def screen(pid, tag):
    print(tag, ui.diagnosis(pid), flush=True)
    try:
        ui.capture(pid, tag)
    except Exception as error:
        print("Screenshot unavailable:", error)


def toggle(pid, name, expected):
    ui.focus(pid)
    ui.click(pid, 60, 329)
    time.sleep(1)
    screen(pid, name + ('-enable' if expected else '-disable'))
    width = ui.logical_width(pid)
    inset = 34 if width <= 1080 else 54
    if name == 'GitBoostIced' and width <= 948:
        inset = 22
    ui.click(pid, -inset - 22, 279)
    time.sleep(1.5)
    if bool(ui.startup(name)) != expected:
        screen(pid, name + '-unexpected')
    wait_for(lambda: bool(ui.startup(name)) == expected, 'login switch')


def login_check(proc, name, exe, result):
    """Use the settings switch, verify the OS entry and actually run its command."""
    pid = proc.pid
    toggle(pid, name, True)
    result['registered'] = ui.verify_startup(name, exe)
    stop(proc)
    time.sleep(1)
    restarted = psutil.Process(ui.replay(name, exe))
    try:
        wait_for(lambda: ui.tray(restarted.pid), 'startup tray', 20)
        time.sleep(4)
        assert check(restarted, False), 'startup unexpectedly opened a window'
        result['replay'] = 'HKCU Run command' if WIN else 'launchctl bootstrap RunAtLoad'
        ui.tray_click(restarted.pid)
        wait_for(lambda: check(restarted, True), 'startup tray click')
        time.sleep(2)
        toggle(restarted.pid, name, False)
        result['unregistered'] = True
    finally:
        stop(restarted)


def compare(iced, report):
    name = 'GitBoostIced' if iced else 'GitBoost'
    exe = executable(iced)
    data = Path(os.environ['APPDATA']) if WIN else Path.home() / 'Library/Application Support'
    profile = data / ('pro.gitboost.iced' if iced else 'pro.gitboost.desktop')
    if profile.exists() or ui.startup(name) is not None:
        raise RuntimeError('Refusing to replace existing profile or startup entry')
    profile.mkdir(parents=True)
    settings = dict(schemaVersion=1, accelerationEnabled=False, currentNodeId=None,
                    routeScope='allowlist', healthCheckMinutes=0, launchAtLogin=False,
                    logLevel='info', mcpEnabled=False, usageLoggingEnabled=True,
                    lastAppliedAt=None, consentAcknowledgedAt=None)
    settings_file = profile / 'settings.json'
    settings_file.write_text(json.dumps(settings), encoding='utf-8')
    baseline = webkit()
    child = subprocess.Popen([str(exe), '--background'], cwd=NATIVE)
    proc = psutil.Process(child.pid)
    pid = proc.pid
    try:
        time.sleep(20)
        assert child.poll() is None, f'exited with {child.returncode}'
        assert check(proc, False), 'cold start unexpectedly opened a window'
        actual = json.loads(settings_file.read_text(encoding='utf-8'))
        for k in ['healthCheckMinutes', 'mcpEnabled', 'accelerationEnabled']:
            assert actual[k] == settings[k], f'unexpected {k}'
        report['coldHidden'] = True
        measure(proc, baseline, report, 'cold')
        report['desktop'] = ui.diagnosis(pid)
        wait_for(lambda: ui.tray(pid), 'tray icon')
        report['tray'] = True
        for cycle in range(1, 11):
            ui.tray_click(pid)
            wait_for(lambda: check(proc, True), 'main window')
            time.sleep(2)
            if cycle in (1, 10):
                measure(proc, baseline, report, f'open{cycle}')
                screen(pid, name + ('-first' if cycle == 1 else '-last'))
            ui.close(pid)
            wait_for(lambda: check(proc, False), 'close to tray')
            time.sleep(1)
            assert ui.tray(pid), 'tray disappeared'
            report['cycles'] = cycle
            if cycle in (1, 5, 10):
                measure(proc, baseline, report, f'closed{cycle}')
        time.sleep(60)
        assert check(proc, False) and ui.tray(pid)
        measure(proc, baseline, report, 'idle60')
        ui.tray_click(pid, right=True)
        time.sleep(.7)
        report['menu'] = ui.menu(pid)
        ui.escape()
        time.sleep(.7)
        ui.tray_click(pid)
        wait_for(lambda: check(proc, True), 'reopen after menu')
        time.sleep(2)
        login_check(proc, name, exe, report)
        assert report['menu'], 'tray context menu was not observed'
    finally:
        stop(proc)
        child.wait(timeout=10)
        ui.cleanup(name, exe)


def soak(result):
    # Reuse only the isolated profiles created by this same job. Each half
    # hour contains an idle period, followed by a burst of window activity.
    previous = json.loads(RESULT.read_bytes())
    assert previous['revision'] == result['revision']
    processes = {}
    path = ROOT / 'residency.json'

    def cycle(name, proc):
        ui.tray_click(proc.pid)
        wait_for(lambda: check(proc, True), name + ' open')
        time.sleep(2)
        ui.close(proc.pid)
        wait_for(lambda: check(proc, False), name + ' close')
        time.sleep(1)
        assert ui.tray(proc.pid)
        result[name]['cycles'] += 1

    try:
        for name in ('Iced', 'Tauri'):
            assert previous[name]['unregistered']
            baseline = webkit()
            proc = psutil.Popen([str(executable(name == 'Iced')), '--background'], cwd=NATIVE)
            processes[name] = proc, baseline
            result[name] = dict(memory={}, pid=proc.pid, cycles=0)
            wait_for(lambda: ui.tray(proc.pid), name + ' tray', 20)
            time.sleep(10)
            assert check(proc, False)
            for _ in range(10):
                cycle(name, proc)
        start = time.monotonic()
        for minute in range(121):
            time.sleep(max(0, start + minute * 60 - time.monotonic()))
            for name, (proc, baseline) in processes.items():
                assert check(proc, False) and ui.tray(proc.pid), name + ' lost its tray'
                row = result[name]
                row['trayChecks'] = minute + 1
                if minute % 5 == 0 or minute % 30 == 1:
                    stage = f'idle{minute}min'
                    print(name, flush=True)
                    measure(proc, baseline, row, stage)
                    cpu = proc.cpu_times()
                    row['memory'][stage].update(
                        elapsedSeconds=round(time.monotonic() - start, 2),
                        completedCycles=row['cycles'],
                        cpuSeconds=round(cpu.user + cpu.system, 3),
                        threads=proc.num_threads(),
                        handles=proc.num_handles() if WIN else proc.num_fds())
            if minute in (30, 60, 90):
                for name, (proc, _) in processes.items():
                    for _ in range(5):
                        cycle(name, proc)
            path.write_text(json.dumps(result, indent=2))
        for name, (proc, _) in processes.items():
            ui.tray_click(proc.pid)
            wait_for(lambda: check(proc, True), name + ' reopen after idle')
            time.sleep(2)
            screen(proc.pid, 'GitBoost' + name + '-after-idle')
            ui.close(proc.pid)
            wait_for(lambda: check(proc, False), name + ' close after idle')
            assert ui.tray(proc.pid)
            result[name]['reopened'] = True
    finally:
        path.write_text(json.dumps(result, indent=2))
        for proc, _ in processes.values():
            stop(proc)


def run():
    if os.environ.get('RUNNER_ENVIRONMENT') != 'github-hosted' or os.environ.get('GITHUB_ACTIONS') != 'true':
        raise RuntimeError('This test requires a fresh disposable GitHub-hosted GUI runner')
    os.environ.update(GIT_CONFIG_NOSYSTEM='1', GIT_CONFIG_GLOBAL=str(NATIVE / 'global.gitconfig'))
    result = dict(platform=platform.platform(), arch=platform.machine(),
                  revision=(NATIVE / 'revision.txt').read_text().strip())
    if sys.argv[1:] == ['--soak']:
        return soak(result)
    for name in ['Iced', 'Tauri']:
        print(name, flush=True)
        row = result[name] = dict(memory={}, cycles=0)
        try:
            compare(name == 'Iced', row)
        except Exception as e:
            row['error'] = repr(e)
            traceback.print_exc()
        RESULT.write_text(json.dumps(result, indent=2), encoding='utf-8')
        time.sleep(3)
    if any('error' in result[name] for name in ('Iced', 'Tauri')):
        raise SystemExit(1)


if __name__ == '__main__':
    if WIN:
        import windows_ui as ui
    elif sys.platform == 'darwin':
        import mac_ui as ui
    else:
        raise SystemExit('A native Windows or macOS desktop is required')
    run()
