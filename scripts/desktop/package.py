"""Build native GitBoost installers. Installation checks use disposable runners only."""
import filecmp
import hashlib
import json
import os
from pathlib import Path
import plistlib
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
import tomllib
import xml.etree.ElementTree as ET

ROOT = Path(__file__).resolve().parents[2]
OUTPUT = ROOT / 'packages'
WIN = sys.platform == 'win32'
PROTECTED = True
APP = 'GitBoost.app'
BINARY = 'GitBoost'
CLI = 'gitboost-cli'
MAC_BINARIES = ('Contents/MacOS/GitBoost', 'Contents/Helpers/gitboost-cli')
WIN_BINARIES = ('GitBoost.exe', 'bin/gitboost.exe', 'wrapper/git.exe')
if WIN:
    SHORTCUT = Path(os.environ['APPDATA']) / 'Microsoft/Windows/Start Menu/Programs/GitBoost.lnk'


def run(*args):
    subprocess.run(args, check=True, timeout=1800 if args[0] == 'cargo' else 180)


# Independent of the Rust call sites so removing a macro cannot weaken the check.
RELEASE_STRINGS = (
    'https://cdn.jsdelivr.net/gh/DiscoverBox/gitboost@main/nodes.enc.json',
    'https://cdn.bili33.top/gh/DiscoverBox/gitboost@main/nodes.enc.json',
    'https://cdn.jsdmirror.com/gh/DiscoverBox/gitboost@main/nodes.enc.json',
    'https://fastgit.cc/https://github.com/',
    'https://github.com/octocat/Hello-World.git',
    '系统节点目录不能为空',
    '系统节点目录没有有效地址',
    '系统节点目录 nonce 无效',
    '系统节点目录 nonce 长度无效',
    '系统节点目录密文无效',
    '系统节点目录密钥无效',
    '系统节点目录解密失败',
    '地址为空',
    '不接受占位符或通配符',
    '不是有效 URL',
    '仅接受 HTTPS',
    '地址中不能包含用户名、密码或 Token',
    '地址中不能包含查询参数或片段',
    '地址缺少主机名',
    '无法规范化端口',
    '仓库地址为空',
    '请输入 owner/repository 或完整的 GitHub HTTPS 地址',
    '仅接受 https://github.com/ 下的仓库',
    'GitHub 仓库地址不能指定自定义端口',
    '仓库地址不能包含凭据、查询参数或片段',
    '仓库地址必须是 github.com/owner/repository',
    '仓库 owner 和名称不能为空',
    '仓库简写必须是 owner/repository 格式',
)


def check_release_strings(name, data):
    for index, text in enumerate(RELEASE_STRINGS, 1):
        for encoding in ('utf-8', 'utf-16le'):
            if text.encode(encoding) in data:
                raise ValueError(f'{name}: plaintext release string #{index} ({encoding})')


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
    compare_mac_apps(source / APP, payload / APP)


def compare_mac_apps(source, other):
    for filename in MAC_BINARIES:
        assert filecmp.cmp(source / filename, other / filename, shallow=False), filename
        # A system-wide PKG installs as root, unlike the user running these checks.
        if not (other / filename).stat().st_mode & 0o004:
            raise ValueError(f'{filename}: not readable by other users')
    run('codesign', '--verify', '--deep', '--strict', other)


def compare_windows_install(target):
    for filename in WIN_BINARIES:
        native = 'gitboost-cli.exe' if '/' in filename else filename
        assert filecmp.cmp(target / filename, ROOT / 'native' / native, shallow=False), filename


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
        (contents / 'Helpers').mkdir()
        if PROTECTED:
            (contents / 'Frameworks').mkdir()
            core = contents / 'Frameworks/libgitboost_core.dylib'
            shutil.copy2(ROOT / 'native' / core.name, core)
            core.chmod(0o644)
        helper = contents / 'Helpers' / CLI
        shutil.copy2(ROOT / 'native' / CLI, helper)
        run('codesign', '--force', '--sign', '-', helper)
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
        extracted = Path(folder) / 'tar'
        extracted.mkdir()
        run('tar', '-xzf', archive, '-C', extracted)
        compare_mac_apps(bundle, extracted / APP)
        build_pkg(source, info, pkg)
        shutil.copy2(ROOT / 'scripts/open-gitboost.command', source / '无法打开时请双击.command')
        (source / 'Applications').symlink_to('/Applications')
        run('hdiutil', 'create', '-ov', '-fs', 'HFS+', '-volname', 'GitBoost',
            '-srcfolder', source, '-format', 'UDZO', dmg)
        run('hdiutil', 'verify', dmg)
        mount = Path(folder) / 'mount'
        mount.mkdir()
        run('hdiutil', 'attach', '-readonly', '-nobrowse', '-mountpoint', mount, dmg)
        try:
            compare_mac_apps(bundle, mount / APP)
        finally:
            run('hdiutil', 'detach', mount)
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
            compare_mac_apps(mount / APP, app)
        finally:
            run('hdiutil', 'detach', mount)
        run('codesign', '--verify', '--deep', '--strict', app)
    return app / 'Contents/MacOS' / BINARY


def build_windows(version):
    tools = Path(os.environ['ProgramFiles(x86)'])
    nsis = shutil.which('makensis') or tools / 'NSIS/makensis.exe'
    wix = Path(os.environ.get('WIX', tools / 'WiX Toolset v3.14')) / 'bin'
    run(nsis, f'/DVERSION={version}', *(['/DPROTECTED_CORE'] if PROTECTED else []),
        ROOT / 'scripts/desktop/gitboost.nsi')
    msi = OUTPUT / f'GitBoost_{version}_x64_en-US.msi'
    with tempfile.TemporaryDirectory() as tmp:
        obj = Path(tmp) / 'GitBoost.wixobj'
        run(shutil.which('candle') or wix / 'candle.exe', '-arch', 'x64', f'-dVersion={version}',
            *(['-dProtectedCore=1'] if PROTECTED else []), '-out', obj, ROOT / 'scripts/desktop/gitboost.wxs')
        run(shutil.which('light') or wix / 'light.exe', '-spdb', '-out', msi, obj)
        extracted = Path(tmp) / 'extracted'
        run('msiexec', '/a', msi, '/qn', f'TARGETDIR={extracted}')
        wrapper, = extracted.rglob('wrapper/git.exe')
        compare_windows_install(wrapper.parents[1])
    return OUTPUT / f'GitBoost_{version}_x64-setup.exe'


def build():
    if sys.platform not in ('win32', 'darwin'):
        raise RuntimeError('Build on macOS or Windows')
    os.chdir(ROOT)
    target = 'x86_64-pc-windows-msvc' if WIN else 'aarch64-apple-darwin'
    os.environ.setdefault('MACOSX_DEPLOYMENT_TARGET', '12.0')
    features = [] if PROTECTED else ['--no-default-features']
    if PROTECTED:
        import protected_core
        library = protected_core.prepare(target)
    run('cargo', 'build', '--locked', '--release', '--target', target, '--bins', *features)
    native = ROOT / 'native'
    native.mkdir(exist_ok=True)
    if PROTECTED:
        shutil.copy2(library, native)
    for name in (BINARY, CLI):
        filename = name + ('.exe' if WIN else '')
        source = ROOT / 'target' / target / 'release' / filename
        check_release_strings(filename, source.read_bytes())
        shutil.copy2(source, native / filename)
    OUTPUT.mkdir(exist_ok=True)
    version = tomllib.loads((ROOT / 'Cargo.toml').read_text(encoding='utf-8'))['package']['version']
    return build_windows(version) if WIN else build_mac(version)


def check_console(helper):
    git = shutil.which('git')
    with tempfile.TemporaryDirectory() as folder:
        base = Path(folder)
        if WIN:
            wrapper = helper.parents[1] / 'wrapper/git.exe'
        else:
            wrapper = base / 'git'
            wrapper.symlink_to(helper)
        env = dict(os.environ, GIT_CONFIG_GLOBAL=str(base / 'config'), GIT_CONFIG_NOSYSTEM='1',
                   PATH=str(wrapper.parent) + os.pathsep + os.environ['PATH'])
        subprocess.run([git, 'init', '-q'], check=True, cwd=base, env=env)
        report = dict(bytes=helper.stat().st_size)
        for op, arg in [('status', '--porcelain'), ('rev-parse', '--git-dir')]:
            samples = []
            for exe in (git, wrapper):
                times = []
                for _ in range(11):
                    start = time.perf_counter()
                    result = subprocess.run([exe, op, arg], cwd=base, env=env, capture_output=True,
                                            timeout=10, check=True)
                    times.append((time.perf_counter() - start) * 1000)
                samples.append(statistics.median(times))
                if exe == git:
                    expected = result.stdout
                else:
                    assert result.stdout == expected
            report[op] = dict(gitMs=samples[0], wrapperMs=samples[1], ratio=samples[1] / samples[0])
        return report


def install_windows(setup):
    target = Path(os.environ['LOCALAPPDATA']) / 'GitBoost'
    if target.exists():
        raise RuntimeError(f'Refusing to replace {target}')
    msi = setup.with_name(setup.name.replace('-setup.exe', '_en-US.msi'))
    machine = Path(os.environ['ProgramFiles']) / 'GitBoost'
    if machine.exists():
        raise RuntimeError(f'Refusing to replace {machine}')
    run('msiexec', '/i', msi, '/qn', '/norestart')
    try:
        compare_windows_install(machine)
    finally:
        run('msiexec', '/x', msi, '/qn', '/norestart')
    assert all(not (machine / name).exists() for name in WIN_BINARIES)
    run(setup, '/S')
    compare_windows_install(target)
    run(setup, '/S')  # In-place reinstall must update both commands.
    exe = target / (BINARY + '.exe')
    compare_windows_install(target)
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
        compare.open_settings(ui, proc.pid)
        ui.click(proc.pid, 60, 251)
        time.sleep(1)
        ui.capture(proc.pid, 'GitBoost-diagnostics')
        # The Git version and configuration path above the picker can wrap.
        from PIL import Image
        with Image.open(ROOT / 'GitBoost-diagnostics.png') as image:
            width = ui.logical_width(proc.pid)
            scale = image.width / width
            inset = 22 if width <= 908 else 34 if width <= 1040 else 54
            x = width - inset - 95
            offset = 29 if WIN else 0
            rows = [y for y in range(round((360 - offset) * scale), round((450 - offset) * scale))
                    if any(image.getpixel((col, y))[0] < 100
                           for col in range(round((x - 20) * scale), round((x + 20) * scale)))]
            assert rows, 'directory picker button missing'
            ui.click(proc.pid, round(x), round(statistics.median(rows) / scale) + offset)
        compare.wait_for(lambda: ui.picker(proc.pid), 'native directory picker', 15)
        time.sleep(.8)
        ui.escape()
        compare.wait_for(lambda: not ui.picker(proc.pid), 'directory picker cancellation')
        time.sleep(.7)
        ui.close(proc.pid)
        compare.wait_for(lambda: len(ui.visible(proc.pid)) == 1 and abs(ui.logical_width(proc.pid) - 380) < 2,
                         'close settings while keeping main window')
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
    if len(sys.argv) == 3 and sys.argv[1] in ('build', 'install') and sys.argv[2] in (
            '--protected-core', '--source-core'):
        PROTECTED = sys.argv.pop() == '--protected-core'
    if PROTECTED:
        MAC_BINARIES += ('Contents/Frameworks/libgitboost_core.dylib',)
        WIN_BINARIES += ('gitboost_core.dll',)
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
            helper = exe.parent / 'bin/gitboost.exe' if WIN else exe.parents[1] / 'Helpers' / CLI
            print('GITBOOST_TEST_CLI=' + str(helper), file=env)
        data = dict(file=package.name, sha256=hashlib.sha256(package.read_bytes()).hexdigest(),
                    revision=os.environ['GITHUB_SHA'], installed=True, verified=True, console=check_console(helper))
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
