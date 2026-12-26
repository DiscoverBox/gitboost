"""Compare a native NSTextField and Iced in a fresh macOS login session."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time

import AppKit
import Foundation
import Quartz as q
import psutil

sys.path.insert(0, str(Path(__file__).parent / 'desktop'))
import compare
import mac_ui as ui
import trial

ROOT = compare.ROOT
PINYIN = 'com.apple.inputmethod.SCIM.ITABC'
OUTPUT = ROOT / 'pinyin.json'


def reference(path):
    app = AppKit.NSApplication.sharedApplication()
    app.setActivationPolicy_(AppKit.NSApplicationActivationPolicyRegular)
    win = AppKit.NSWindow.alloc().initWithContentRect_styleMask_backing_defer_(
        ((0, 0), (850, 520)), AppKit.NSWindowStyleMaskTitled, AppKit.NSBackingStoreBuffered, False)
    field = AppKit.NSTextField.alloc().initWithFrame_(((80, 235), (690, 38)))
    field.setStringValue_('Trial')
    win.contentView().addSubview_(field)
    win.setTitle_('GitBoost · NSTextField')
    win.center()
    win.makeKeyAndOrderFront_(None)
    win.makeFirstResponder_(field)
    app.activateIgnoringOtherApps_(True)
    app.finishLaunching()
    while True:
        event = app.nextEventMatchingMask_untilDate_inMode_dequeue_(
            AppKit.NSEventMaskAny, Foundation.NSDate.dateWithTimeIntervalSinceNow_(.1),
            Foundation.NSDefaultRunLoopMode, True)
        if event:
            app.sendEvent_(event)
        app.updateWindows()
        editor = field.currentEditor()
        tmp = path.with_suffix('.tmp')
        tmp.write_text(editor.string() if editor else field.stringValue(), encoding='utf-8')
        tmp.replace(path)


def key(pid, code, flags=0):
    front = next(w for w in q.CGWindowListCopyWindowInfo(q.kCGWindowListOptionOnScreenOnly, 0)
                 if w['kCGWindowLayer'] == 0 and w['kCGWindowBounds']['Width'] >= 800
                 and w['kCGWindowBounds']['Height'] >= 500)
    if front['kCGWindowOwnerPID'] != pid:
        raise RuntimeError('app not in foreground')
    def post(keycode, down, mask):
        event = q.CGEventCreateKeyboardEvent(None, keycode, down)
        q.CGEventSetFlags(event, mask)
        q.CGEventPost(q.kCGHIDEventTap, event)
        time.sleep(.09)

    # macOS handles input-source shortcuts globally. A space event carrying
    # a Control flag alone does not send the modifier press and release.
    modifier = 59 if flags == q.kCGEventFlagMaskControl else 55
    if flags:
        post(modifier, True, flags)
    try:
        post(code, True, flags)
        post(code, False, flags)
    finally:
        if flags:
            post(modifier, False, 0)


def run(tmp):
    helper = tmp / 'source'
    subprocess.run(['clang', ROOT / 'scripts/desktop/pinyin.c', '-framework', 'Carbon',
                    '-o', helper], check=True)

    def source(*args):
        return subprocess.check_output([helper, *args], text=True, timeout=10).strip()

    original = source()
    profile = Path.home() / 'Library/Application Support/pro.gitboost.iced'
    profile.mkdir(parents=True, exist_ok=False)
    nodes = profile / 'nodes.json'
    ref = tmp / 'reference.txt'
    results = []
    try:
        # Register the input method before either process starts.
        source(PINYIN)
        time.sleep(3)
        for mode in ('selected', 'switch'):
            for app in ('Iced', 'Cocoa'):
                tag = f'Input-{mode}-{app}'
                source(PINYIN if mode == 'selected' else original)
                time.sleep(1)
                if app == 'Cocoa':
                    args = [sys.executable, __file__, str(ref)]
                else:
                    nodes.write_text(json.dumps([dict(id='trial', name='Trial', enabled=False,
                        builtIn=False, rewriteBase='https://example.org/https://github.com/')]))
                    args = [compare.executable(), '--isolated']
                proc = psutil.Popen(args, env=trial.environment(profile))
                pid = proc.pid
                try:
                    compare.wait_for(lambda: ui.visible(pid), 'test window', 20)
                    # Refresh AppKit's process list between launches and retain
                    # the target across the input-source change.
                    loop = Foundation.NSRunLoop.currentRunLoop()
                    loop.runUntilDate_(Foundation.NSDate.dateWithTimeIntervalSinceNow_(2))
                    target = AppKit.NSRunningApplication.runningApplicationWithProcessIdentifier_(pid)
                    if target is None:
                        raise RuntimeError(f'{app} window has no registered application (pid {pid})')
                    if app == 'Iced':
                        ui.focus(pid)
                        ui.click(pid, 60, 329)
                        time.sleep(1)
                        width = ui.logical_width(pid)
                        inset = 22 if width <= 948 else 34 if width <= 1080 else 54
                        ui.click(pid, -inset - 28, 590)
                        time.sleep(1)
                    initial = source()
                    method = 'preselected'
                    if mode == 'switch':
                        assert initial == original
                        method = 'Control+Space'
                        key(pid, 49, q.kCGEventFlagMaskControl)
                        time.sleep(2)
                        if source() != PINYIN:
                            # Some runner images disable the global shortcut.
                            method = 'TIS + reactivate window'
                            source(PINYIN)
                            if proc.poll() is not None:
                                raise RuntimeError(f'{app} exited while switching input: {proc.returncode}')
                            target.hide()
                            time.sleep(.7)
                            target.unhide()
                            target.activateWithOptions_(AppKit.NSApplicationActivateIgnoringOtherApps)
                            time.sleep(2)
                    current = source()
                    key(pid, 0, q.kCGEventFlagMaskCommand)
                    for code in (6, 4, 31, 45, 5, 13, 14, 45):
                        key(pid, code)
                    time.sleep(1)
                    ui.capture(pid, tag+'-preedit')
                    key(pid, 49)
                    time.sleep(1)
                    ui.capture(pid, tag+'-commit')
                    if app == 'Cocoa':
                        # The reference has no save action. Read the active field after selection.
                        value = ref.read_text()
                    else:
                        assert json.loads(nodes.read_bytes())[0]['name'] == 'Trial'
                        key(pid, 36)
                        time.sleep(2)
                        ui.capture(pid, tag+'-saved')
                        value = json.loads(nodes.read_bytes())[0]['name']
                    result = dict(mode=mode, app=app, method=method, initial=initial, source=current, value=value,
                                  passed=current == PINYIN and value == '中文')
                    print(result, flush=True)
                    results.append(result)
                    OUTPUT.write_text(json.dumps(results, indent=2))
                finally:
                    compare.stop(proc)
                    time.sleep(.8)
    finally:
        source(original)
    assert len(results) == 4 and all(r['passed'] for r in results)


if __name__ == '__main__':
    if os.getenv('RUNNER_ENVIRONMENT') != 'github-hosted' or os.getenv('GITHUB_ACTIONS') != 'true':
        raise RuntimeError('Disposable macOS desktop only')
    if len(sys.argv) == 2:
        reference(Path(sys.argv[1]))
    else:
        with tempfile.TemporaryDirectory() as folder:
            run(Path(folder))
