"""Check first use and normal exit on an installed, disposable desktop."""
import json
import os
from pathlib import Path
import tempfile
import time

from PIL import Image
import psutil

import compare
from trial import environment, git_output

if compare.WIN:
    import windows_ui as ui
else:
    import mac_ui as ui


def consent_button(pid):
    # Locate the primary action in the real dialog at the runner's display scale.
    ui.capture(pid, 'GitBoost-consent')
    screen = Image.open(compare.ROOT / 'GitBoost-consent.png').convert('RGB')
    scale = screen.width / ui.logical_width(pid)
    pixels = []
    for y in range(screen.height // 2, screen.height * 9 // 10):
        for x in range(screen.width * 2 // 3, screen.width * 9 // 10):
            r, g, b = screen.getpixel((x, y))
            if r < 40 and 107 <= g <= 128 and 190 <= b < 218:
                pixels.append((x, y))
    assert len(pixels) > 300, 'consent action not visible'
    x, y = (round(sum(axis) / len(pixels) / scale) for axis in zip(*pixels))
    return x, y + (29 if compare.WIN else 0)


def check_columns(path):
    # Find the two full-width rules enclosing the three diagnostics columns.
    # In a narrow window the path used to paint across the second divider.
    screen = Image.open(path).convert('RGB')
    rules = []
    for y in range(screen.height // 2):
        ink = [x for x in range(screen.width // 4, screen.width - 12)
               if screen.getpixel((x, y))[0] < 250]
        if len(ink) > screen.width // 2 and (not rules or y > rules[-1] + 5):
            rules.append(y)
            if len(rules) == 2:
                break
    assert len(rules) == 2, 'diagnostics columns missing'
    divider = ink[0] + (ink[-1] - ink[0]) * 2 // 3
    gutter = screen.crop((divider - 6, rules[0], divider + 6, rules[1]))
    assert gutter.getextrema()[0][0] > 180, 'configuration path crosses the divider'


def quit_app(proc):
    if compare.WIN:
        ui.tray_click(proc.pid, right=True)
        compare.wait_for(lambda: ui.menu(proc.pid), 'tray menu')
        time.sleep(.5)
        for code in (0x26, 13):  # Up, Enter selects the final item.
            ui.ui.keybd_event(code, 0, 0, 0)
            time.sleep(.1)
            ui.ui.keybd_event(code, 0, 2, 0)
            time.sleep(.3)
    else:
        assert ui.foreground(proc.pid), 'Cmd+Q must reach GitBoost'
        ui.command_key(12)
    assert proc.wait(15) == 0


def exercise(profile, work, hold):
    env = environment(work)
    url = 'https://github.com/octocat/Hello-World.git'

    def state(name):
        return json.loads((profile / (name + '.json')).read_bytes())

    def resolve():
        return git_output(work, env, 'ls-remote', '--get-url', url)

    proc = psutil.Popen([str(compare.executable())], cwd=work, env=env)
    pid = proc.pid
    try:
        compare.wait_for(lambda: ui.visible(pid) and ui.tray(pid), 'installed app', 30)
        time.sleep(4)
        ui.focus(pid)
        assert abs(ui.logical_width(pid) - 380) < 2
        ui.click(pid, 190, 200)
        time.sleep(1.5)
        button = consent_button(pid)
        assert not state('health') and not state('settings')['consentAcknowledgedAt']
        if hold:
            time.sleep(70)
            assert not state('health'), 'a check started with the consent dialog open'
            ui.escape()
            compare.wait_for(lambda: state('health'), 'deferred startup check', 240)
            assert not state('settings')['consentAcknowledgedAt'] and resolve() == url
            print('Startup check ran after dismissal without enabling routing')
        else:
            ui.click(pid, *button)
            compare.wait_for(lambda: state('settings')['consentAcknowledgedAt'], 'consent', 20)
            # The settings write precedes Git include registration. Wait for
            # the effective route as well, within the same activation deadline.
            compare.wait_for(lambda: state('settings')['accelerationEnabled'] and state('health')
                             and resolve().startswith('http://127.0.0.1:'), 'first activation', 240)
            print('Cold activation completed with', len(state('health')), 'real probes')
            time.sleep(2)
            compare.open_settings(ui, pid)
            width = ui.logical_width(pid)
            inset = 22 if width <= 908 else 34 if width <= 1040 else 54
            ui.click(pid, 60, 134 + 39 * 3)
            time.sleep(1)
            ui.click(pid, -inset - 36, 121)
            time.sleep(3)
            ui.capture(pid, 'GitBoost-diagnostics')
            check_columns(compare.ROOT / 'GitBoost-diagnostics.png')
        quit_app(proc)
        assert resolve() == url, 'normal exit left a stale discovery route'
        assert git_output(work, env, 'ls-remote', url, 'HEAD').endswith('\tHEAD')
        print('Normal exit restored direct Git access')
    finally:
        if ui.visible(pid):
            compare.screen(pid, 'GitBoost-startup-error')
        compare.stop(proc)


if __name__ == '__main__':
    if os.getenv('RUNNER_ENVIRONMENT') != 'github-hosted' or os.getenv('GITHUB_ACTIONS') != 'true':
        raise RuntimeError('Disposable desktop only')
    compare.ui = ui
    data = Path(os.environ['APPDATA']) if compare.WIN else Path.home() / 'Library/Application Support'
    profile = data / 'pro.gitboost.desktop'
    for hold in (False, True):
        with tempfile.TemporaryDirectory(dir=data) as tmp:
            if profile.exists():
                raise RuntimeError('Refusing to replace an existing profile')
            try:
                exercise(profile, Path(tmp), hold)
            finally:
                if profile.exists():
                    profile.rename(Path(tmp) / 'used')
