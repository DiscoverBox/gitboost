"""Build native GitBoost installers. Installation checks use disposable runners only."""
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
import xml.etree.ElementTree as ET

ROOT = Path(__file__).resolve().parents[2]
OUTPUT = ROOT / 'packages'
WIN = sys.platform == 'win32'
APP = 'GitBoost.app'
BINARY = 'GitBoost'
if WIN:
    SHORTCUT = Path(os.environ['APPDATA']) / 'Microsoft/Windows/Start Menu/Programs/GitBoost.lnk'


def run(*args):
    subprocess.run(args, check=True, timeout=1800 if args[0] == 'cargo' else 180)


def build_pkg(source, info, pkg):
    work = source.parent
    identifier = info['CFBundleIdentifier']
    version = info['CFBundleVersion']
    component = work / 'GitBoost-component.pkg'
    settings = work / 'components.plist'
    settings.write_bytes(plistlib.dumps([dict(
        RootRelativeBundlePath=APP, BundleIsRelocatable=False, BundleIsVersionChecked=True,
        BundleHasStrictIdentifier=True, BundleOverwriteAction='upgrade',
    )]))
    run('pkgbuild', '--root', source, '--component-plist', settings,
        '--identifier', identifier + '.pkg', '--version', version,
        '--install-location', '/Applications', component)

    requirements = work / 'requirements.plist'
    requirements.write_bytes(plistlib.dumps(dict(arch=['arm64'], os=[info['LSMinimumSystemVersion']])))
    distribution = work / 'Distribution.xml'
    run('productbuild', '--synthesize', '--product', requirements, '--package', component, distribution)
    root = ET.parse(distribution).getroot()
    ET.SubElement(root, 'title').text = f'GitBoost {version}'
    ET.SubElement(root, 'domains', enable_anywhere='false', enable_currentUserHome='false',
                  enable_localSystem='true')
    must_close = ET.SubElement(root.find('pkg-ref'), 'must-close')
    ET.SubElement(must_close, 'app', id=identifier)
    ET.ElementTree(root).write(distribution, encoding='utf-8', xml_declaration=True)
    run('productbuild', '--distribution', distribution, '--package-path', work, pkg)

    extracted = work / 'extracted'
    run('pkgutil', '--expand-full', pkg, extracted)
    metadata = ET.parse(extracted / component.name / 'PackageInfo').getroot()
    assert metadata.get('install-location') == '/Applications'
    assert metadata.get('version') == version
    payload = extracted / component.name / 'Payload'
    assert list(payload.iterdir()) == [payload / APP]
    binary = Path(APP) / 'Contents/MacOS' / BINARY
    assert filecmp.cmp(payload / binary, source / binary, shallow=False)
    run('codesign', '--verify', '--deep', '--strict', payload / APP)


def build_mac(version):
    dmg = OUTPUT / f'GitBoost_{version}_aarch64.dmg'
    pkg = OUTPUT / f'GitBoost_{version}_aarch64.pkg'
    archive = OUTPUT / f'GitBoost_{version}_aarch64.app.tar.gz'
    with tempfile.TemporaryDirectory() as folder:
        source = Path(folder) / 'source'
        bundle = source / APP

        contents = bundle / 'Contents'
        resources = contents / 'Resources'
        resources.mkdir(parents=True)
        (contents / 'MacOS').mkdir()
        shutil.copy2(ROOT / 'native' / BINARY, contents / 'MacOS' / BINARY)
        shutil.copy2(ROOT / 'icons/icon.icns', resources / 'icon.icns')
        for name in ('LICENSE', 'NOTICE'):
            shutil.copy2(ROOT / name, resources / name)
        info = dict(CFBundleName='GitBoost', CFBundleIdentifier='pro.gitboost.desktop',
                    CFBundleVersion=version, CFBundleShortVersionString=version,
                    CFBundleExecutable=BINARY, CFBundlePackageType='APPL',
                    CFBundleIconFile='icon.icns', NSHighResolutionCapable=True,
                    LSMinimumSystemVersion='12.0')
        (contents / 'Info.plist').write_bytes(plistlib.dumps(info))
        run('codesign', '--force', '--sign', '-', bundle)
        run('codesign', '--verify', '--deep', '--strict', bundle)
        run('tar', '-czf', archive, '-C', source, APP)
        build_pkg(source, info, pkg)
        shutil.copy2(ROOT / 'scripts/open-gitboost.command', source / '无法打开时请双击.command')
        (source / 'Applications').symlink_to('/Applications')
        run('hdiutil', 'create', '-ov', '-fs', 'HFS+', '-volname', 'GitBoost',
            '-srcfolder', source, '-format', 'UDZO', dmg)
        run('hdiutil', 'verify', dmg)
    return dmg


def install_mac(dmg):
    app = Path.home() / 'Applications' / APP
    if app.exists():
        raise RuntimeError(f'Refusing to replace {app}')
    app.parent.mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory() as folder:
        mount = Path(folder) / 'mount'
        mount.mkdir()
        run('hdiutil', 'attach', '-readonly', '-nobrowse', '-mountpoint', mount, dmg)
        try:
            run('ditto', mount / APP, app)
            assert filecmp.cmp(app / 'Contents/MacOS' / BINARY, mount / APP / 'Contents/MacOS' / BINARY,
                               shallow=False)
        finally:
            run('hdiutil', 'detach', mount)
        run('codesign', '--verify', '--deep', '--strict', app)
    return app / 'Contents/MacOS' / BINARY


def build_windows(version):
    tools = Path(os.environ['ProgramFiles(x86)'])
    nsis = shutil.which('makensis') or tools / 'NSIS/makensis.exe'
    wix = Path(os.environ.get('WIX', tools / 'WiX Toolset v3.14')) / 'bin'
    run(nsis, f'/DVERSION={version}', ROOT / 'scripts/desktop/gitboost.nsi')
    msi = OUTPUT / f'GitBoost_{version}_x64_en-US.msi'
    with tempfile.TemporaryDirectory() as tmp:
        obj = Path(tmp) / 'GitBoost.wixobj'
        run(shutil.which('candle') or wix / 'candle.exe', '-arch', 'x64', f'-dVersion={version}',
            '-out', obj, ROOT / 'scripts/desktop/gitboost.wxs')
        run(shutil.which('light') or wix / 'light.exe', '-spdb', '-out', msi, obj)
        extracted = Path(tmp) / 'extracted'
        run('msiexec', '/a', msi, '/qn', f'TARGETDIR={extracted}')
        payload, = extracted.rglob('GitBoost.exe')
        assert filecmp.cmp(payload, ROOT / 'native/GitBoost.exe', shallow=False)
    return OUTPUT / f'GitBoost_{version}_x64-setup.exe'


def build():
    if sys.platform not in ('win32', 'darwin'):
        raise RuntimeError('Build on macOS or Windows')
    os.chdir(ROOT)
    target = 'x86_64-pc-windows-msvc' if WIN else 'aarch64-apple-darwin'
    os.environ.setdefault('MACOSX_DEPLOYMENT_TARGET', '12.0')
    run('cargo', 'build', '--locked', '--release', '--target', target, '--bin', BINARY)
    filename = BINARY + ('.exe' if WIN else '')
    native = ROOT / 'native'
    native.mkdir(exist_ok=True)
    shutil.copy2(ROOT / 'target' / target / 'release' / filename, native / filename)
    OUTPUT.mkdir(exist_ok=True)
    version = tomllib.loads((ROOT / 'Cargo.toml').read_text())['package']['version']
    return build_windows(version) if WIN else build_mac(version)


def install_windows(setup):
    target = Path(os.environ['LOCALAPPDATA']) / 'GitBoost'
    if target.exists():
        raise RuntimeError(f'Refusing to replace {target}')
    run(setup, '/S')
    exe = target / (BINARY + '.exe')
    assert filecmp.cmp(exe, ROOT / 'native' / exe.name, shallow=False)
    assert (target / 'Uninstall.exe').is_file()
    return exe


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
    assert len(procs) == 1, 'expected one installed GitBoost process'
    proc = procs[0]
    try:
        compare.wait_for(lambda: compare.check(proc, True) and ui.tray(proc.pid),
                         'installed app window and tray', 20)
        time.sleep(2)
        compare.screen(proc.pid, 'GitBoost-installed')
        if WIN:
            assert ui.client_fits(proc.pid), 'initial window cropped by display'
        ui.focus(proc.pid)
        ui.click(proc.pid, 60, 290)
        time.sleep(1)
        compare.screen(proc.pid, 'GitBoost-diagnostics')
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
        assert exe.parent == Path(os.environ['LOCALAPPDATA']) / 'GitBoost'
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
    assert (profile / 'pro.gitboost.desktop/settings.json').is_file()
    assert ui.startup('GitBoost') is None


if __name__ == '__main__':
    if sys.argv[1:] == ['build']:
        print(build())
        sys.exit(0)
    if os.getenv('RUNNER_ENVIRONMENT') != 'github-hosted' or os.getenv('GITHUB_ACTIONS') != 'true':
        raise SystemExit('Requires a fresh disposable GitHub-hosted desktop')
    report = ROOT / 'install-check.json'
    if sys.argv[1:] == ['install']:
        package = build()
        exe = install_windows(package) if WIN else install_mac(package)
        (ROOT / 'native/revision.txt').write_text(os.environ['GITHUB_SHA'])
        with open(os.environ['GITHUB_ENV'], 'a', encoding='utf-8') as env:
            print('GITBOOST_EXECUTABLE=' + str(exe), file=env)
        data = dict(file=package.name, sha256=hashlib.sha256(package.read_bytes()).hexdigest(),
                    revision=os.environ['GITHUB_SHA'], installed=True, verified=True)
    elif sys.argv[1:] == ['check']:
        data = json.loads(report.read_bytes())
        check_installed_launch(Path(os.environ['GITBOOST_EXECUTABLE']))
        data.update(launch='Start menu shortcut' if WIN else 'LaunchServices',
                    closedToTray=True, directoryPickerCancelled=True)
    elif sys.argv[1:] == ['uninstall']:
        data = json.loads(report.read_bytes())
        uninstall(Path(os.environ['GITBOOST_EXECUTABLE']))
        data.update(uninstalled=True, settingsPreserved=True)
    else:
        raise SystemExit('Expected build, install, check or uninstall')
    print(data)
    report.write_text(json.dumps(data, indent=2))
