"""Exercise the two native tray-icon 0.24 callbacks on a disposable Windows runner."""
import ctypes as c
from ctypes import wintypes as w
import subprocess
import time
import winreg

ui = c.windll.user32
ui.SetProcessDPIAware()
ui.GetForegroundWindow.restype = w.HWND
ui.GetWindowThreadProcessId.argtypes = [w.HWND, c.POINTER(w.DWORD)]
ui.PostMessageW.argtypes = [w.HWND, w.UINT, w.WPARAM, w.LPARAM]
enum_proc = c.WINFUNCTYPE(w.BOOL, w.HWND, w.LPARAM)
run_key = r"Software\Microsoft\Windows\CurrentVersion\Run"


class IconID(c.Structure):
    _fields_ = [("cbSize", w.DWORD), ("hwnd", w.HWND), ("uid", w.UINT), ("guid", c.c_byte * 16)]


def windows(pid):
    result = []

    @enum_proc
    def visit(handle, _):
        owner = w.DWORD()
        ui.GetWindowThreadProcessId(handle, c.byref(owner))
        if owner.value == pid:
            handle = w.HWND(handle)
            name, rect = c.create_unicode_buffer(256), w.RECT()
            ui.GetClassNameW(handle, name, len(name))
            ui.GetClientRect(handle, c.byref(rect))
            result.append((handle, name.value, bool(ui.IsWindowVisible(handle)), rect.right, rect.bottom))
        return True

    ui.EnumWindows(visit, 0)
    return result


def visible(pid):
    return [h for h, cls, shown, width, height in windows(pid)
            if shown and cls not in ('#32770', '#32768') and height >= 500
            and (width >= 800 or 378 <= width * 96 / ui.GetDpiForWindow(h) <= 382)]


def tray(pid):
    for h, name, *_ in windows(pid):
        if name == 'tray_icon_app':
            for uid in range(8):
                icon = IconID(c.sizeof(IconID), h, uid)
                rect = w.RECT()
                if c.windll.shell32.Shell_NotifyIconGetRect(c.byref(icon), c.byref(rect)) == 0:
                    return (h, uid)
    return None


def tray_click(pid, right=False):
    # Send the shell's native mouse notification to this app only. The button
    # can live in Explorer's overflow area, so avoid screen-coordinate clicks.
    handle, uid = tray(pid)
    for msg in ((0x204, 0x205) if right else (0x201, 0x202)):
        if not ui.PostMessageW(handle, 6002, uid, msg):
            raise c.WinError()


def menu(pid):
    return any(name == '#32768' and shown for _, name, shown, *_ in windows(pid))


def picker(pid):
    return any(name == '#32770' and shown for _, name, shown, *_ in windows(pid))


def client_fits(pid):
    handle = visible(pid)[0]
    rect, origin = w.RECT(), w.POINT()
    if not ui.GetClientRect(handle, c.byref(rect)) or not ui.ClientToScreen(handle, c.byref(origin)):
        raise c.WinError()
    return (0 <= origin.x <= ui.GetSystemMetrics(0) - rect.right
            and 0 <= origin.y <= ui.GetSystemMetrics(1) - rect.bottom)


def escape():
    ui.keybd_event(0x1b, 0, 0, 0)
    ui.keybd_event(0x1b, 0, 2, 0)


def close(pid):
    ui.PostMessageW(visible(pid)[0], 0x10, 0, 0)  # WM_CLOSE


def click(pid, x, y):
    handle = visible(pid)[0]
    ui.SetForegroundWindow(handle)
    time.sleep(.3)
    if ui.GetForegroundWindow() != handle.value:
        raise RuntimeError('app is not in the foreground')
    scale = ui.GetDpiForWindow(handle) / 96
    r = w.RECT()
    ui.GetClientRect(handle, c.byref(r))
    pt = w.POINT((r.right if x < 0 else 0) + round(x * scale), round((y - 29) * scale))
    if not ui.ClientToScreen(handle, c.byref(pt)):
        raise c.WinError()
    ui.SetCursorPos(pt.x, pt.y)
    time.sleep(.15)
    ui.mouse_event(2, 0, 0, 0, 0)
    time.sleep(.08)
    ui.mouse_event(4, 0, 0, 0, 0)


def scroll_settings(pid):
    click(pid, 400, 205)
    ui.mouse_event(0x0800, 0, 0, -120 * 20, 0)  # MOUSEEVENTF_WHEEL


def startup(name):
    try:
        with winreg.OpenKey(winreg.HKEY_CURRENT_USER, run_key) as key:
            return winreg.QueryValueEx(key, name)[0]
    except FileNotFoundError:
        return None


def verify_startup(name, exe):
    entry = startup(name)
    assert entry in (f'"{exe}" --background', f'{exe} --background'), repr(entry)
    assert '"' in entry or ' ' not in str(exe), 'ambiguous path in startup entry'
    return 'HKCU Run'


def replay(name, exe):
    verify_startup(name, exe)
    # Execute the verified command line, without rebooting the runner.
    return subprocess.Popen(startup(name), executable=str(exe)).pid


def cleanup(name, exe):
    if startup(name):
        verify_startup(name, exe)
        with winreg.OpenKey(winreg.HKEY_CURRENT_USER, run_key, 0, winreg.KEY_SET_VALUE) as key:
            winreg.DeleteValue(key, name)


def diagnosis(pid):
    return [row[1:] for row in windows(pid)]

def focus(pid):
    ui.SetForegroundWindow(visible(pid)[0])
    time.sleep(.4)


def capture(pid, tag):
    from PIL import ImageGrab
    from pathlib import Path
    ImageGrab.grab(window=visible(pid)[0].value).save(Path(__file__).resolve().parents[2] / f'{tag}.png')


def logical_width(pid):
    handle = visible(pid)[0]
    r = w.RECT()
    ui.GetClientRect(handle, c.byref(r))
    return r.right * 96 / ui.GetDpiForWindow(handle)


def pinyin_keys(pid, screenshot):
    def languages(script):
        return subprocess.check_output(['powershell', '-NoProfile', '-NonInteractive',
                                        '-Command', "$ErrorActionPreference='Stop'; " + script],
                                       text=True, timeout=45).strip()

    def key(code, ctrl=False):
        if ui.GetForegroundWindow() != window.value:
            raise RuntimeError('app is not in the foreground')
        if ctrl:
            ui.keybd_event(0x11, 0, 0, 0)
        ui.keybd_event(code, 0, 0, 0)
        time.sleep(.08)
        ui.keybd_event(code, 0, 2, 0)
        if ctrl:
            ui.keybd_event(0x11, 0, 2, 0)
        time.sleep(.08)

    window = visible(pid)[0]
    thread = ui.GetWindowThreadProcessId(window, None)
    ui.GetKeyboardLayout.restype = w.HANDLE
    ui.LoadKeyboardLayoutW.restype = w.HANDLE
    original = ui.GetKeyboardLayout(thread)
    added = 'zh-CN' not in languages('(Get-WinUserLanguageList).LanguageTag').splitlines()
    try:
        if added:
            languages("$list=Get-WinUserLanguageList; $list.Add('zh-CN'); "
                      "Set-WinUserLanguageList $list -Force")
            time.sleep(3)
        focus(pid)
        layout = ui.LoadKeyboardLayoutW('00000804', 0)
        if layout:
            ui.PostMessageW(window, 0x0050, 0, layout)  # WM_INPUTLANGCHANGEREQUEST
            time.sleep(1.5)
        current = ui.GetKeyboardLayout(thread)
        if not current or (current & 0xffff) != 0x0804:
            return dict(status='unavailable', source=hex(current or 0))
        key(0x41, ctrl=True)
        for letter in 'ZHONGWEN':
            key(ord(letter))
        screenshot('preedit')
        key(0x20)
        screenshot('committed')
        key(0x0d)
        return dict(source=hex(current))
    finally:
        ui.PostMessageW(window, 0x0050, 0, original)
        if added:
            languages("$list=Get-WinUserLanguageList; "
                      "$list.Remove(($list | Where-Object LanguageTag -eq 'zh-CN')); "
                      "Set-WinUserLanguageList $list -Force")
