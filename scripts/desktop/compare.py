"""Exercise the installed GitBoost desktop on a disposable native runner."""
from pathlib import Path
import json
import os
import platform
from statistics import median
import subprocess
import sys
import time

import psutil

WIN = sys.platform == 'win32'
ROOT = Path(__file__).resolve().parents[2]
NATIVE = ROOT / 'native'
RESULT = ROOT / 'desktop.json'
MIB = 1024 ** 2


def wait_for(check, name, timeout=8):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if check():
            return
        time.sleep(.15)
    raise RuntimeError('Timeout waiting for ' + name)


def sample(proc):
    parts = {}
    for p in [proc, *proc.children(recursive=True)]:
        try:
            mem = p.memory_info()
            parts[p.pid] = dict(name=p.name(), rss=mem.rss, private=getattr(mem, 'private', None))
            if sys.platform == 'darwin':
                parts[p.pid]['footprint'] = ui.footprint(p.pid)
        except (psutil.NoSuchProcess, psutil.AccessDenied):
            if p.pid == proc.pid:
                raise
    return dict(main=parts[proc.pid]['rss'],
                total=sum(d['rss'] for d in parts.values()),
                private=sum(d['private'] or 0 for d in parts.values()) if WIN else None,
                footprint=(sum(d['footprint'] for d in parts.values())
                           if all(d.get('footprint') for d in parts.values()) else None),
                processes=parts)


def measure(proc, report, stage):
    samples = []
    for _ in range(7):
        samples.append(sample(proc))
        time.sleep(.4)
    measures = {k: round(median(s[k] for s in samples) / MIB, 2)
                for k in ('main', 'total', 'private', 'footprint')
                if all(s.get(k) is not None for s in samples)}
    print(stage, measures, flush=True)
    report['memory'][stage] = dict(medianMiB=measures, samples=samples)


def executable():
    return Path(os.environ['GITBOOST_EXECUTABLE'])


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


def open_settings(ui, pid):
    ui.focus(pid)
    assert abs(ui.logical_width(pid) - 380) < 2, 'expected the compact window'
    ui.click(pid, 340, 56)
    wait_for(lambda: len(ui.visible(pid)) == 2 and ui.logical_width(pid) >= 800,
             'separate settings window')
    time.sleep(.5)


def toggle(pid, name, expected):
    open_settings(ui, pid)
    screen(pid, name + ('-enable' if expected else '-disable'))
    width = ui.logical_width(pid)
    inset = 22 if width <= 908 else 34 if width <= 1040 else 54
    ui.click(pid, -inset - 22, 279)
    time.sleep(1.5)
    if bool(ui.startup(name)) != expected:
        screen(pid, name + '-unexpected')
    wait_for(lambda: bool(ui.startup(name)) == expected, 'login switch')
    ui.close(pid)
    wait_for(lambda: len(ui.visible(pid)) == 1 and abs(ui.logical_width(pid) - 380) < 2,
             'independent settings close')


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


def mac_tray_focus(proc, report):
    pid = proc.pid
    passed = report['trayFocus'] = []

    def wake(case):
        ui.tray_click(pid)
        wait_for(lambda: check(proc, True) and ui.foreground(pid), 'one tray click from ' + case)
        print('Tray focus:', case, ui.diagnosis(pid), flush=True)
        passed.append(case)

    # Use the existing native NSTextField app as a second keyboard recipient.
    other = psutil.Popen([sys.executable, ROOT / 'scripts/check-macos-ime.py', NATIVE / 'field.txt'])
    try:
        wait_for(lambda: ui.visible(other.pid), 'second Cocoa window', 15)
        ui.focus(other.pid)
        wait_for(lambda: ui.foreground(other.pid), 'covering app')
        assert check(proc, True)
        wake('covered')
        ui.click(pid, 34, 14)  # Native yellow minimize button
        wait_for(lambda: check(proc, False), 'minimize to Dock')
        ui.focus(other.pid)
        wait_for(lambda: ui.foreground(other.pid), 'other app after minimize')
        assert check(proc, False) and not ui.application(pid).isHidden()
        wake('minimized behind another app')
        ui.command_key(4)  # Cmd+H
        wait_for(lambda: check(proc, False) and ui.application(pid).isHidden(), 'GitBoost received Cmd+H')
        wake('hidden')
    finally:
        stop(other)


def check_desktop(report):
    name = 'GitBoost'
    exe = executable()
    data = Path(os.environ['APPDATA']) if WIN else Path.home() / 'Library/Application Support'
    profile = data / 'pro.gitboost.desktop'
    if profile.exists() or ui.startup(name) is not None:
        raise RuntimeError('Refusing to replace existing profile or startup entry')
    profile.mkdir(parents=True)
    settings = dict(schemaVersion=1, accelerationEnabled=False, currentNodeId=None,
                    routeScope='allowlist', healthCheckMinutes=0, launchAtLogin=False,
                    logLevel='info', mcpEnabled=False, usageLoggingEnabled=True,
                    lastAppliedAt=None, consentAcknowledgedAt=None)
    settings_file = profile / 'settings.json'
    settings_file.write_text(json.dumps(settings), encoding='utf-8')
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
        measure(proc, report, 'cold')
        report['desktop'] = ui.diagnosis(pid)
        wait_for(lambda: ui.tray(pid), 'tray icon')
        report['tray'] = True
        if not WIN:
            assert ui.application(pid).activationPolicy() == ui.AppKit.NSApplicationActivationPolicyAccessory
        for cycle in range(1, 11):
            if not WIN and cycle in (1, 2):
                # Finder must still reopen the app when it has no Dock icon.
                subprocess.run(['open', exe.parents[2]], check=True, timeout=10)
                wait_for(lambda: check(proc, True) and ui.foreground(pid), 'Finder reopen')
            else:
                ui.tray_click(pid)
                wait_for(lambda: check(proc, True), 'main window')
            time.sleep(2)
            if not WIN:
                assert ui.application(pid).activationPolicy() == ui.AppKit.NSApplicationActivationPolicyRegular
            if cycle in (1, 10):
                measure(proc, report, f'open{cycle}')
                screen(pid, name + ('-first' if cycle == 1 else '-last'))
            ui.close(pid)
            wait_for(lambda: check(proc, False), 'close to tray')
            time.sleep(1)
            assert ui.tray(pid), 'tray disappeared'
            if not WIN:
                assert ui.application(pid).activationPolicy() == ui.AppKit.NSApplicationActivationPolicyAccessory
            report['cycles'] = cycle
            if cycle in (1, 5, 10):
                measure(proc, report, f'closed{cycle}')
        time.sleep(60)
        assert check(proc, False) and ui.tray(pid)
        measure(proc, report, 'idle60')
        ui.tray_click(pid, right=True)
        time.sleep(.7)
        report['menu'] = ui.menu(pid)
        ui.escape()
        time.sleep(.7)
        ui.tray_click(pid)
        wait_for(lambda: check(proc, True), 'reopen after menu')
        time.sleep(2)
        if not WIN:
            mac_tray_focus(proc, report)
        login_check(proc, name, exe, report)
        assert report['menu'], 'tray context menu was not observed'
    finally:
        stop(proc)
        child.wait(timeout=10)
        ui.cleanup(name, exe)


def soak(result):
    previous = json.loads(RESULT.read_bytes())
    assert previous['revision'] == result['revision'] and previous['unregistered']
    path = ROOT / 'residency.json'
    proc = psutil.Popen([str(executable()), '--background'], cwd=NATIVE)
    result.update(pid=proc.pid, cycles=0, memory={})

    def cycle():
        ui.tray_click(proc.pid)
        wait_for(lambda: check(proc, True), 'open')
        time.sleep(2)
        ui.close(proc.pid)
        wait_for(lambda: check(proc, False), 'close')
        time.sleep(1)
        assert ui.tray(proc.pid)
        result['cycles'] += 1

    try:
        wait_for(lambda: ui.tray(proc.pid), 'tray', 20)
        time.sleep(10)
        assert check(proc, False)
        for _ in range(10):
            cycle()
        start = time.monotonic()
        for minute in range(121):
            time.sleep(max(0, start + minute * 60 - time.monotonic()))
            assert check(proc, False) and ui.tray(proc.pid), 'lost tray'
            result['trayChecks'] = minute + 1
            if minute % 5 == 0 or minute % 30 == 1:
                stage = f'idle{minute}min'
                measure(proc, result, stage)
                cpu = proc.cpu_times()
                result['memory'][stage].update(
                    elapsedSeconds=round(time.monotonic() - start, 2),
                    completedCycles=result['cycles'],
                    cpuSeconds=round(cpu.user + cpu.system, 3),
                    threads=proc.num_threads(),
                    handles=proc.num_handles() if WIN else proc.num_fds())
            if minute in (30, 60, 90):
                for _ in range(5):
                    cycle()
            path.write_text(json.dumps(result, indent=2))
        ui.tray_click(proc.pid)
        wait_for(lambda: check(proc, True), 'reopen after idle')
        time.sleep(2)
        screen(proc.pid, 'GitBoost-after-idle')
        ui.close(proc.pid)
        wait_for(lambda: check(proc, False), 'close after idle')
        assert ui.tray(proc.pid)
        result['reopened'] = True
        assert result['trayChecks'] == 121 and result['cycles'] == 25
        assert result['memory']['idle30min']['completedCycles'] == 10
        assert result['memory']['idle120min']['completedCycles'] == 25
    finally:
        path.write_text(json.dumps(result, indent=2))
        stop(proc)


def run():
    if os.environ.get('RUNNER_ENVIRONMENT') != 'github-hosted' or os.environ.get('GITHUB_ACTIONS') != 'true':
        raise RuntimeError('This test requires a fresh disposable GitHub-hosted GUI runner')
    os.environ.update(GIT_CONFIG_NOSYSTEM='1', GIT_CONFIG_GLOBAL=str(NATIVE / 'global.gitconfig'))
    result = dict(platform=platform.platform(), arch=platform.machine(),
                  revision=(NATIVE / 'revision.txt').read_text().strip())
    if sys.argv[1:] == ['--soak']:
        return soak(result)
    result.update(memory={}, cycles=0)
    try:
        check_desktop(result)
    finally:
        RESULT.write_text(json.dumps(result, indent=2), encoding='utf-8')


if __name__ == '__main__':
    if WIN:
        import windows_ui as ui
    elif sys.platform == 'darwin':
        import mac_ui as ui
    else:
        raise SystemExit('A native Windows or macOS desktop is required')
    run()
