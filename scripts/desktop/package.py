"""Build, install and check the Iced prototype on a fresh native desktop."""
import filecmp
import hashlib
import json
import os
from pathlib import Path
import plistlib
import shutil
import subprocess
import sys
import tempfile
import time
import tomllib

ROOT = Path(__file__).resolve().parents[2]
OUTPUT = ROOT / 'packages'
WIN = sys.platform == 'win32'
APP = 'GitBoost Iced.app'
BINARY = 'gitboost-iced'
if WIN:
    SHORTCUT = Path(os.environ['APPDATA']) / 'Microsoft/Windows/Start Menu/Programs/GitBoost Iced.lnk'


def run(*args):
    subprocess.run(args, check=True, timeout=180)


def install_mac(version):
    dmg = OUTPUT / 'GitBoost-Iced-macos-arm64.dmg'
    app = Path.home() / 'Applications' / APP
    if app.exists():
        raise RuntimeError(f'Refusing to replace {app}')
    app.parent.mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory() as folder:
        source = Path(folder) / 'source'
        bundle = source / APP
        contents = bundle / 'Contents'
        resources = contents / 'Resources'
        resources.mkdir(parents=True)
        (contents / 'MacOS').mkdir()
        shutil.copy2(ROOT / 'native' / BINARY, contents / 'MacOS' / BINARY)
        shutil.copy2(ROOT / 'src-tauri/icons/icon.icns', resources / 'icon.icns')
        shutil.copy2(ROOT / 'LICENSE', resources / 'LICENSE')
        info = dict(CFBundleName='GitBoost Iced', CFBundleIdentifier='pro.gitboost.iced',
                    CFBundleVersion=version, CFBundleShortVersionString=version,
                    CFBundleExecutable=BINARY, CFBundlePackageType='APPL',
                    CFBundleIconFile='icon.icns', NSHighResolutionCapable=True,
                    LSMinimumSystemVersion='12.0')
        (contents / 'Info.plist').write_bytes(plistlib.dumps(info))
        run('codesign', '--force', '--sign', '-', bundle)
        (source / 'Applications').symlink_to('/Applications')
        run('hdiutil', 'create', '-fs', 'HFS+', '-volname', 'GitBoost Iced',
            '-srcfolder', source, '-format', 'UDZO', dmg)
        run('hdiutil', 'verify', dmg)
        mount = Path(folder) / 'mount'
        mount.mkdir()
        run('hdiutil', 'attach', '-readonly', '-nobrowse', '-mountpoint', mount, dmg)
        try:
            run('ditto', mount / APP, app)
        finally:
            run('hdiutil', 'detach', mount)
        run('codesign', '--verify', '--deep', '--strict', app)
        exe = app / 'Contents/MacOS' / BINARY
        # Bundle signing changes the Mach-O signature after the cargo build.
        assert filecmp.cmp(exe, contents / 'MacOS' / BINARY, shallow=False)
    return dmg, exe


def install_windows():
    setup = OUTPUT / 'GitBoost-Iced-windows-x64-setup.exe'
    target = Path(os.environ['LOCALAPPDATA']) / 'Programs/GitBoost Iced'
    if target.exists():
        raise RuntimeError(f'Refusing to replace {target}')
    nsis = Path(os.environ['ProgramFiles(x86)']) / 'NSIS/makensis.exe'
    run(nsis, ROOT / 'scripts/desktop/iced.nsi')
    run(setup, '/S')
    exe = target / (BINARY + '.exe')
    assert filecmp.cmp(exe, ROOT / 'native' / exe.name, shallow=False)
    assert (target / 'Uninstall.exe').is_file()
    return setup, exe


def check_installed_launch(exe):
    import psutil
    import compare
    if WIN:
        import windows_ui as ui
        os.startfile(SHORTCUT)
    else:
        import mac_ui as ui
        run('open', '-n', exe.parents[2])
    compare.ui = ui
    procs = []
    for _ in range(80):
        procs = [p for p in psutil.process_iter(['exe'])
                 if p.info['exe'] and Path(p.info['exe']) == exe]
        if procs:
            break
        time.sleep(.25)
    assert len(procs) == 1, 'expected one installed GitBoost Iced process'
    proc = procs[0]
    try:
        compare.wait_for(lambda: compare.check(proc, True) and ui.tray(proc.pid),
                         'installed app window and tray', 20)
        time.sleep(2)
        compare.screen(proc.pid, 'GitBoostIced-installed')
        if WIN:
            assert ui.client_fits(proc.pid), 'initial window cropped by display'
        ui.focus(proc.pid)
        ui.click(proc.pid, 60, 290)
        time.sleep(1)
        compare.screen(proc.pid, 'GitBoostIced-diagnostics')
        width = ui.logical_width(proc.pid)
        inset = 22 if width <= 948 else 34 if width <= 1080 else 54
        ui.click(proc.pid, -inset - 100, 409)
        compare.wait_for(lambda: ui.picker(proc.pid), 'native directory picker', 15)
        time.sleep(.8)
        ui.escape()
        compare.wait_for(lambda: not ui.picker(proc.pid), 'directory picker cancellation')
        time.sleep(.7)
        ui.close(proc.pid)
        compare.wait_for(lambda: compare.check(proc, False), 'installed close to tray')
        assert ui.tray(proc.pid)
    finally:
        compare.stop(proc)


def uninstall(exe):
    import compare
    if WIN:
        import windows_ui as ui
        assert exe.parent == Path(os.environ['LOCALAPPDATA']) / 'Programs/GitBoost Iced'
        run(exe.parent / 'Uninstall.exe', '/S')
        compare.wait_for(lambda: not exe.parent.exists() and not SHORTCUT.exists(),
                         'complete uninstall', 30)
    else:
        import mac_ui as ui
        # Only the temporary runner copy installed by install_mac.
        assert exe.parents[2] == Path.home() / 'Applications' / APP
        shutil.rmtree(exe.parents[2])
    assert not exe.exists()
    profile = Path(os.environ['APPDATA']) if WIN else Path.home() / 'Library/Application Support'
    assert (profile / 'pro.gitboost.iced/settings.json').is_file()
    assert ui.startup('GitBoostIced') is None


if __name__ == '__main__':
    if os.getenv('RUNNER_ENVIRONMENT') != 'github-hosted' or os.getenv('GITHUB_ACTIONS') != 'true':
        raise SystemExit('Requires a fresh disposable GitHub-hosted desktop')
    report = ROOT / 'install-check.json'
    if sys.argv[1:] == ['install']:
        version = tomllib.loads((ROOT / 'src-iced/Cargo.toml').read_text())['package']['version']
        OUTPUT.mkdir()
        package, exe = install_windows() if WIN else install_mac(version)
        with open(os.environ['GITHUB_ENV'], 'a', encoding='utf-8') as env:
            print('ICED_EXECUTABLE=' + str(exe), file=env)
        data = dict(file=package.name, sha256=hashlib.sha256(package.read_bytes()).hexdigest(),
                    revision=os.environ['GITHUB_SHA'], installed=True, verified=True)
    elif sys.argv[1:] == ['check']:
        data = json.loads(report.read_bytes())
        check_installed_launch(Path(os.environ['ICED_EXECUTABLE']))
        data.update(launch='Start menu shortcut' if WIN else 'LaunchServices',
                    closedToTray=True, directoryPickerCancelled=True)
    elif sys.argv[1:] == ['uninstall']:
        data = json.loads(report.read_bytes())
        uninstall(Path(os.environ['ICED_EXECUTABLE']))
        data.update(uninstalled=True, settingsPreserved=True)
    else:
        raise SystemExit('Expected install, check or uninstall')
    print(data)
    report.write_text(json.dumps(data, indent=2))
