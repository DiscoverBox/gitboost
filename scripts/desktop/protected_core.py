"""Produce a protected core on the Mac or verify the pinned library for native builds."""
import argparse
import ctypes
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import struct
import subprocess
import sys
import tempfile
import urllib.request

from package import check_release_strings
import vmprotect as vmp

ROOT = Path(__file__).resolve().parents[2]
MANIFEST = ROOT / 'protected/manifest.json'
STAGE = ROOT / 'target/protected-core'
WINDOWS = 'x86_64-pc-windows-msvc'
FILES = {vmp.TARGET: 'libgitboost_core.dylib', WINDOWS: 'gitboost_core.dll'}
ABI = 2
EXPORTS = {
    'gb_abi_version', 'gb_normalize_repository', 'gb_normalize_proxy', 'gb_health_score',
    'gb_update_health', 'gb_plan_probes', 'gb_rank_nodes', 'gb_next_attempt',
    'gb_recheck_action', 'gb_download_target', 'gb_route_request', 'gb_match_rewrite',
    'gb_classify_probe', 'gb_classify_clone',
}


def source_hash():
    digest = hashlib.sha256()
    for name in ('Cargo.toml', 'src/lib.rs', 'src/logic.rs', 'src/ffi.rs', 'src/wire.rs'):
        data = (ROOT / 'crates/gitboost-core' / name).read_bytes().replace(b'\r\n', b'\n')
        digest.update(name.encode() + b'\0' + data + b'\0')
    return digest.hexdigest()


def check_dll(data, protected):
    if data[:2] != b'MZ':
        raise ValueError('Expected PE')
    pe, = struct.unpack_from('<I', data, 60)
    signature, machine, count, size, flags, magic = struct.unpack_from('<4sHH12xHHH', data, pe)
    if (signature, machine, magic) != (b'PE\0\0', 0x8664, 0x20b) or not flags & 0x2000:
        raise ValueError('Expected a Windows x64 DLL')
    payload = 0
    for i in range(count):
        name, length, offset = struct.unpack_from('<8s8xII', data, pe + 24 + size + 40 * i)
        if name.startswith(b'__vmp'):
            if offset + length > len(data):
                raise ValueError('Truncated VMProtect section')
            payload += length
    if bool(payload) != protected:
        raise ValueError('Unexpected VMProtect section state')
    return payload


def entrypoints(path, target):
    if target == WINDOWS:
        output = subprocess.check_output(['llvm-readobj', '--file-headers', '--coff-exports', path],
                                         text=True)
        base = int(re.search(r'ImageBase: (0x\w+)', output)[1], 16)
        entries = {name: base + int(rva, 16) for name, rva in
                   re.findall(r'Name: (\w+)\s+RVA: (0x\w+)', output)}
    else:
        output = subprocess.check_output(['nm', '-gU', path], text=True)
        entries = {name: int(addr, 16) for addr, name in
                   re.findall(r'^(\w+) T _(\w+)$', output, re.M)}
    if entries.keys() != EXPORTS or len(set(entries.values())) != len(EXPORTS):
        raise ValueError(f'Unexpected exports: {entries}')
    return sorted(entries.values())


def produce(target):
    if sys.platform != 'darwin':
        raise SystemExit('Run on the Mac hosting the licensed Windows VM')
    name = FILES[target]
    build = ROOT / 'target/core-build'
    env = os.environ.copy()
    cargo = ['cargo']
    if target == WINDOWS:
        cargo.append('xwin')
        env.setdefault('XWIN_SDK_VERSION', '10.0.22621')
        flags = ['-Clinker=rust-lld', '-Clink-arg=/DEBUG:NONE']
        inspect = check_dll
    else:
        env.update(MACOSX_DEPLOYMENT_TARGET='12.0',
                   RUSTFLAGS='-Ctarget-feature=-rcpc,-rcpc2 -Cjump-tables=false '
                             '-Cllvm-args=--aarch64-enable-ccmp=false '
                             '-Cllvm-args=--memcmp-num-loads-per-block=1')
        flags = ['-Clink-arg=-Wl,-headerpad,0x10000', '-Clink-arg=-Wl,-no_data_const',
                 '-Clink-arg=-Wl,-platform_version,macos,12.0,12.3',
                 f'-Clink-arg=-Wl,-install_name,@rpath/{name}']
        inspect = vmp.check_image
    # Let Cargo's release trim-paths remap individual dependency roots.
    subprocess.run([*cargo, 'rustc', '--target', target, '--locked', '--release',
                    '-p', 'gitboost-core', '--lib', '--features', 'ffi', '--crate-type', 'cdylib',
                    '--target-dir', build, '--', *flags], cwd=ROOT, env=env, check=True)
    lib = build / target / 'release' / name
    data = lib.read_bytes()
    if os.fsencode(Path.home()) + b'/' in data or b'/registry/src/' in data:
        raise ValueError('Local build path still present in the library')
    check_release_strings(name, data)
    inspect(data, False)
    addresses = entrypoints(lib, target)
    vmp.WORK.mkdir(parents=True, exist_ok=True)
    job = Path(tempfile.mkdtemp(dir=vmp.WORK, prefix='core-'))
    folder = job / 'protect' / name
    folder.mkdir(parents=True)
    shutil.copyfile(lib, folder / 'input')
    digest = hashlib.sha256(data).hexdigest()
    marker = f'GITBOOST_VERIFIED {digest} {len(addresses)}'
    (folder / 'verify.lua').write_text(vmp.selection_script(addresses, marker))
    (folder / 'project.vmp').write_text(vmp.PROJECT)
    (job / f'{name}.json').write_text(json.dumps(dict(addresses=addresses, sha256=digest)))
    vmp.run_vm(job / 'protect', (name,))
    result = job / name
    protected = vmp.verify(job, name, inspect)
    check_release_strings(name, protected)
    result.write_bytes(protected)
    if target == vmp.TARGET:
        subprocess.run(['codesign', '--force', '--sign', '-', result], check=True)
        subprocess.run(['codesign', '--verify', '--strict', result], check=True)
    entrypoints(result, target)
    STAGE.mkdir(parents=True, exist_ok=True)
    result.replace(STAGE / name)
    print(STAGE / name, hashlib.sha256((STAGE / name).read_bytes()).hexdigest(), source_hash())


def prepare(target, download=None):
    manifest = json.loads(MANIFEST.read_bytes())
    if manifest['abi'] != ABI or manifest['source_sha256'] != source_hash():
        raise ValueError('Core source or ABI changed. Rebuild and pin both libraries.')
    name = FILES[target]
    path = STAGE / name
    if download is None:
        download = not path.exists()
    if download:
        url = f"https://github.com/DiscoverBox/gitboost/releases/download/{manifest['tag']}/{name}"
        with urllib.request.urlopen(url, timeout=90) as response:
            data = response.read()
    else:
        data = path.read_bytes()
    if hashlib.sha256(data).hexdigest() != manifest['sha256'][name]:
        raise ValueError(f'{name}: SHA-256 mismatch')
    if target == WINDOWS:
        check_dll(data, True)
    else:
        vmp.check_image(data, True)
    check_release_strings(name, data)
    if download:
        STAGE.mkdir(parents=True, exist_ok=True)
        with tempfile.NamedTemporaryFile(dir=STAGE, delete=False) as tmp:
            tmp.write(data)
        Path(tmp.name).replace(path)
    if target == vmp.TARGET:
        subprocess.run(['codesign', '--verify', '--strict', path], check=True)
        entrypoints(path, target)
    # Only load after checking the pin. The host repeats the ABI check at runtime.
    lib = ctypes.CDLL(str(path))
    if lib.gb_abi_version() != manifest['abi']:
        raise ValueError('Wrong core ABI')
    for export in EXPORTS:
        getattr(lib, export)
    return path


def stage(target, out_dir):
    # The pinned Cargo toolchain uses <profile>/build/gitboost/<hash>/out.
    if out_dir.name != 'out' or out_dir.parents[1].name != 'gitboost' or out_dir.parents[2].name != 'build':
        raise ValueError(f'Unexpected Cargo OUT_DIR: {out_dir}')
    profile = out_dir.parents[3]
    path = prepare(target)
    for source in (MANIFEST, Path(__file__), Path(vmp.__file__), ROOT / 'crates/gitboost-core', path):
        print(f'cargo:rerun-if-changed={source}')
    dest = profile / path.name
    if not dest.exists() or dest.read_bytes() != path.read_bytes():
        shutil.copyfile(path, dest)
    print(f'cargo:rerun-if-changed={dest}')


def test(target):
    subprocess.run(['cargo', 'test', '--locked', '--release', '--target', target], cwd=ROOT, check=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('action', choices=['produce', 'fetch', 'test', 'stage'])
    parser.add_argument('target', choices=FILES)
    args = parser.parse_args()
    if args.action == 'produce':
        produce(args.target)
    elif args.action == 'stage':
        stage(args.target, Path(os.environ['OUT_DIR']))
    elif args.action == 'fetch':
        print(prepare(args.target, download=True))
    else:
        test(args.target)
