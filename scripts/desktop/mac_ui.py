"""Use the real status item and NSWindow in the GUI login session."""
import ctypes
import os
from pathlib import Path
import plistlib
import subprocess
import time

import AppKit
import Foundation
import Quartz as q


class RusageInfoV0(ctypes.Structure):
    # From <sys/resource.h>. ri_resident_size and ri_phys_footprint differ.
    _fields_ = [('uuid', ctypes.c_uint8 * 16)] + [
        (field, ctypes.c_uint64) for field in (
            'user_time', 'system_time', 'pkg_idle_wkups', 'interrupt_wkups',
            'pageins', 'wired_size', 'resident_size', 'phys_footprint',
            'proc_start_abstime', 'proc_exit_abstime')]


def footprint(pid):
    info = RusageInfoV0()
    if ctypes.CDLL(None).proc_pid_rusage(pid, 0, ctypes.byref(info)) == 0:
        return info.phys_footprint
    return None


def windows(pid):
    info = q.CGWindowListCopyWindowInfo(q.kCGWindowListOptionOnScreenOnly, q.kCGNullWindowID)
    return [(int(w['kCGWindowLayer']), dict(w['kCGWindowBounds'])) for w in info
            if w['kCGWindowOwnerPID'] == pid and w.get('kCGWindowAlpha', 1) > 0]


def main_window(layer, bounds):
    return layer == 0 and bounds['Width'] > 800 and bounds['Height'] > 500


def visible(pid):
    return [b for layer, b in windows(pid) if main_window(layer, b)]


def tray(pid):
    return next((b for _, b in windows(pid)
                 if 10 <= b['Width'] < 100 and 10 <= b['Height'] < 60 and b['Y'] < 48), None)


def mouse(x, y, right=False):
    events = (q.kCGEventRightMouseDown, q.kCGEventRightMouseUp) if right else (
        q.kCGEventLeftMouseDown, q.kCGEventLeftMouseUp)
    for event in (q.kCGEventMouseMoved, *events):
        q.CGEventPost(q.kCGHIDEventTap, q.CGEventCreateMouseEvent(None, event, (x, y), int(right)))
        time.sleep(.1)


def tray_click(pid, right=False):
    b = tray(pid)
    mouse(b['X'] + b['Width'] / 2, b['Y'] + b['Height'] / 2, right)


def menu(pid):
    return any(layer > 0 and b['Width'] > 100 and b['Height'] > 75 for layer, b in windows(pid))


def picker(pid):
    # AppKit can host the sheet in a separate Open and Save Panel process.
    info = q.CGWindowListCopyWindowInfo(q.kCGWindowListOptionOnScreenOnly, q.kCGNullWindowID)
    for w in info:
        bounds = w['kCGWindowBounds']
        if bounds['Width'] < 320 or bounds['Height'] < 180 or not w.get('kCGWindowAlpha', 1):
            continue
        if (w['kCGWindowOwnerPID'] == pid and (w['kCGWindowLayer'] > 0 or bounds['Width'] < 900)
                or 'openandsavepanel' in w.get('kCGWindowOwnerName', '').replace(' ', '').lower()):
            return True
    return False


def escape():
    for down in [True, False]:
        q.CGEventPost(q.kCGHIDEventTap, q.CGEventCreateKeyboardEvent(None, 53, down))


def command_key(key):
    # Send to the current keyboard recipient, never directly to the tested PID.
    cmd = q.kCGEventFlagMaskCommand
    for code, down, flags in ((55, True, cmd), (key, True, cmd), (key, False, cmd), (55, False, 0)):
        event = q.CGEventCreateKeyboardEvent(None, code, down)
        q.CGEventSetFlags(event, flags)
        q.CGEventPost(q.kCGHIDEventTap, event)
        time.sleep(.08)


def application(pid):
    # AppKit caches activation and hide notifications until the run loop runs.
    Foundation.NSRunLoop.currentRunLoop().runUntilDate_(
        Foundation.NSDate.dateWithTimeIntervalSinceNow_(.05))
    return AppKit.NSRunningApplication.runningApplicationWithProcessIdentifier_(pid)


def foreground(pid):
    app = application(pid)
    if not app or not app.isActive():
        return False
    # Quartz lists windows front to back. A restored window can be first here
    # while the previous application still owns the keyboard.
    for w in q.CGWindowListCopyWindowInfo(q.kCGWindowListOptionOnScreenOnly, q.kCGNullWindowID):
        if w.get('kCGWindowAlpha', 1) > 0 and main_window(w['kCGWindowLayer'], w['kCGWindowBounds']):
            return w['kCGWindowOwnerPID'] == pid
    return False


def click(pid, x, y):
    # NSRunningApplication.isActive can be stale without an AppKit run loop.
    # Check the actual frontmost window at the target point before posting.
    b = visible(pid)[0]
    px = b['X'] + (b['Width'] + x if x < 0 else x)
    py = b['Y'] + y
    for w in q.CGWindowListCopyWindowInfo(q.kCGWindowListOptionOnScreenOnly, q.kCGNullWindowID):
        r = w['kCGWindowBounds']
        if (r['X'] <= px < r['X'] + r['Width'] and r['Y'] <= py < r['Y'] + r['Height']
                and w.get('kCGWindowAlpha', 1) > 0 and w['kCGWindowLayer'] == 0):
            if w['kCGWindowOwnerPID'] != pid:
                raise RuntimeError(f'click obstructed at {px}, {py} in {b}')
            mouse(px, py)
            return
    raise RuntimeError(f'point outside desktop: {px}, {py} in {b}')


def scroll_settings(pid):
    # A floating window can intercept the wheel even when GitBoost is the
    # frontmost layer-zero window. Hover over an exposed part of the pane.
    b = visible(pid)[0]
    stack = q.CGWindowListCopyWindowInfo(q.kCGWindowListOptionOnScreenOnly, q.kCGNullWindowID)

    def exposed(px, py):
        for w in stack:
            r = w['kCGWindowBounds']
            if (w.get('kCGWindowAlpha', 1) > 0
                    and r['X'] <= px < r['X'] + r['Width'] and r['Y'] <= py < r['Y'] + r['Height']):
                return w['kCGWindowOwnerPID'] == pid and main_window(w['kCGWindowLayer'], r)
        return False

    for x, y in ((.6, .57), (.7, .75), (.4, .3)):
        point = (b['X'] + round(b['Width'] * x), b['Y'] + round(b['Height'] * y))
        if exposed(*point):
            break
    else:
        raise RuntimeError('settings pane is obstructed')
    q.CGEventPost(q.kCGHIDEventTap, q.CGEventCreateMouseEvent(None, q.kCGEventMouseMoved, point, 0))
    time.sleep(.4)
    for _ in range(5):
        event = q.CGEventCreateScrollWheelEvent(None, q.kCGScrollEventUnitPixel, 1, -150)
        q.CGEventSetLocation(event, point)
        q.CGEventPost(q.kCGHIDEventTap, event)
        time.sleep(.12)


def focus(pid):
    # A newly relaunched process can own a Quartz window before AppKit
    # registers its NSRunningApplication. Pump the native run loop until ready.
    deadline = time.monotonic() + 15
    while (app := application(pid)) is None:
        if time.monotonic() >= deadline:
            raise RuntimeError("AppKit did not register the application")
    app.activateWithOptions_(AppKit.NSApplicationActivateIgnoringOtherApps)
    time.sleep(.4)
    click(pid, 380, 89)
    time.sleep(.4)


def close(pid):
    click(pid, 14, 15)


def agent(name):
    return Path.home() / 'Library' / 'LaunchAgents' / f'{name}.plist'


def startup(name):
    try:
        return plistlib.loads(agent(name).read_bytes())
    except FileNotFoundError:
        return None


def verify_startup(name, exe):
    item = startup(name)
    assert item['Label'] == name and item['RunAtLoad'] is True
    assert item['ProgramArguments'] == [str(exe.resolve()), '--background'], item
    return 'LaunchAgent'


def domain():
    return f'gui/{os.getuid()}'


def replay(name, exe):
    verify_startup(name, exe)
    subprocess.run(['launchctl', 'bootstrap', domain(), str(agent(name))], check=True)
    for _ in range(40):
        out = subprocess.check_output(['launchctl', 'print', domain() + '/' + name], text=True)
        for line in out.splitlines():
            if line.strip().startswith('pid = '):
                return int(line.split('=')[1])
        time.sleep(.25)
    raise RuntimeError('RunAtLoad did not start the app')


def cleanup(name, exe):
    if startup(name):
        verify_startup(name, exe)
        agent(name).unlink()
    subprocess.run(['launchctl', 'bootout', domain() + '/' + name], capture_output=True)


def diagnosis(pid):
    return dict(windows=windows(pid), canPostEvents=bool(q.CGPreflightPostEventAccess()),
                foreground=foreground(pid))


def capture(pid, tag):
    for w in q.CGWindowListCopyWindowInfo(q.kCGWindowListOptionOnScreenOnly, q.kCGNullWindowID):
        if w['kCGWindowOwnerPID'] == pid and w['kCGWindowLayer'] == 0 and w['kCGWindowBounds']['Width'] > 800:
            path = Path(__file__).resolve().parents[2] / f'{tag}.png'
            subprocess.run(['screencapture', '-x', '-o', '-l', str(w['kCGWindowNumber']), str(path)], timeout=8)
            break


def logical_width(pid):
    return visible(pid)[0]['Width']


def pinyin_keys(pid, screenshot):
    import tempfile

    def key(code, flags=0):
        if AppKit.NSWorkspace.sharedWorkspace().frontmostApplication().processIdentifier() != pid:
            raise RuntimeError('app is not in the foreground')
        for down in (True, False):
            event = q.CGEventCreateKeyboardEvent(None, code, down)
            q.CGEventSetFlags(event, flags)
            q.CGEventPost(q.kCGHIDEventTap, event)
            time.sleep(.08)

    with tempfile.TemporaryDirectory() as folder:
        switch = Path(folder) / 'pinyin'
        build = subprocess.run(['clang', Path(__file__).with_name('pinyin.c'), '-framework', 'Carbon',
                                '-o', switch], text=True, capture_output=True, timeout=30)
        if build.returncode:
            return dict(status='unverified', error=build.stderr[-1000:])

        diagnostics = []
        def source(*args):
            result = subprocess.run([switch, *args], text=True, capture_output=True, timeout=10)
            diagnostics.append(dict(target=args, result=result.returncode, message=result.stderr[-1000:]))
            return result.stdout.strip()

        original = source()
        if not original:
            return dict(status='unverified', diagnostics=diagnostics)
        desired = 'com.apple.inputmethod.SCIM.ITABC'
        # The trial has restarted the app. Let AppKit catch up and retain the
        # current process before changing the system input source.
        loop = Foundation.NSRunLoop.currentRunLoop()
        loop.runUntilDate_(Foundation.NSDate.dateWithTimeIntervalSinceNow_(2))
        app = AppKit.NSRunningApplication.runningApplicationWithProcessIdentifier_(pid)
        if app is None:
            raise RuntimeError(f'No registered application for test window (pid {pid})')
        try:
            source(desired)
            # An existing NSTextInputContext can retain its original input source.
            app.hide()
            time.sleep(.7)
            app.unhide()
            app.activateWithOptions_(AppKit.NSApplicationActivateIgnoringOtherApps)
            time.sleep(2)
            current = source()
            if current != desired:
                return dict(status='unavailable', source=current, diagnostics=diagnostics)
            key(0, q.kCGEventFlagMaskCommand)
            for code in (6, 4, 31, 45, 5, 13, 14, 45):  # zhongwen
                key(code)
            screenshot('preedit')
            key(49)
            screenshot('committed')
            key(36)
            return dict(source=current)
        finally:
            source(original)
