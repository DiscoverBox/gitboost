import hashlib
import json
import os
from pathlib import Path
import shutil
import struct
import subprocess
import tempfile
import unittest
from unittest.mock import patch

import package
import protected_core as core


class CoreTests(unittest.TestCase):
    def test_abi_and_export_list_match_the_ffi_source(self):
        import re
        source = (core.ROOT / 'crates/gitboost-core/src/ffi.rs').read_text(encoding='utf-8')
        self.assertEqual(core.ABI, 2)
        self.assertEqual(len(core.EXPORTS), 14)
        self.assertEqual(set(re.findall(r'extern "C" fn (gb_\w+)\(', source)), core.EXPORTS)

    def test_native_build_defaults_and_cargo_staging(self):
        import tomllib
        features = tomllib.loads((core.ROOT / 'Cargo.toml').read_text(encoding='utf-8'))['features']
        self.assertIn('protected-core', features['default'])
        self.assertTrue(package.PROTECTED)
        for target, name in core.FILES.items():
            with self.subTest(target=target), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                profile = root / 'custom-target' / target / 'debug'
                library = root / name
                library.write_bytes(b'verified test payload')
                with patch.object(core, 'prepare', return_value=library) as prepare:
                    out_dir = profile / 'build/gitboost/a8fc5bdc567e736f/out'
                    out_dir.mkdir(parents=True)
                    core.stage(target, out_dir)
                    prepare.assert_called_once_with(target)
                self.assertEqual((profile / name).read_bytes(), library.read_bytes())

    @unittest.skipUnless(os.name == 'posix', 'requires Unix file permissions')
    def test_mac_package_rejects_owner_only_core_even_when_bytes_match(self):
        name = core.FILES[core.vmp.TARGET]
        with tempfile.TemporaryDirectory() as tmp, patch.object(package, 'MAC_BINARIES', (name,)), \
                patch.object(package, 'run'):
            source = Path(tmp)
            payload = source / 'payload'
            payload.mkdir()
            (source / name).write_bytes(b'core')
            (source / name).chmod(0o600)
            shutil.copy2(source / name, payload)
            with self.assertRaisesRegex(ValueError, 'not readable by other users'):
                package.compare_mac_apps(source, payload)
            (payload / name).chmod(0o644)
            package.compare_mac_apps(source, payload)

    def test_default_fetch_checks_digest_before_caching_and_never_replaces_bad_cache(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(core, 'STAGE', Path(tmp)), \
                patch.object(core.urllib.request, 'urlopen') as fetch, patch.object(core.ctypes, 'CDLL') as load:
            pin = dict(tag='test', abi=2, source_sha256=core.source_hash(),
                       sha256={core.FILES[core.WINDOWS]: 'wrong'})
            manifest = Path(tmp) / 'manifest.json'
            manifest.write_text(json.dumps(pin))
            with patch.object(core, 'MANIFEST', manifest):
                fetch.return_value.__enter__.return_value.read.return_value = b'invalid'
                with self.assertRaisesRegex(ValueError, 'SHA-256'):
                    core.prepare(core.WINDOWS)
                path = core.STAGE / core.FILES[core.WINDOWS]
                self.assertFalse(path.exists())
                path.write_bytes(b'bad cache')
                with self.assertRaisesRegex(ValueError, 'SHA-256'):
                    core.prepare(core.WINDOWS)
                fetch.assert_called_once()
                load.assert_not_called()

    def test_rejects_release_strings_in_both_encodings(self):
        package.check_release_strings('GitBoost', '恢复 Git 配置'.encode())
        for text in ('https://fastgit.cc/https://github.com/', '系统节点目录解密失败',
                     '地址中不能包含用户名、密码或 Token'):
            for encoding in ('utf-8', 'utf-16le'):
                with self.subTest(text=text, encoding=encoding):
                    with self.assertRaisesRegex(ValueError, 'plaintext release string') as err:
                        package.check_release_strings('test', b'X' + text.encode(encoding) + b'Z')
                    self.assertNotIn(text, str(err.exception))

    def test_requires_pinned_source_and_payload_before_loading(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(core, 'STAGE', Path(tmp)), \
                patch.object(core, 'MANIFEST', Path(tmp) / 'manifest.json'), \
                patch.object(core.ctypes, 'CDLL') as load:
            name = core.FILES[core.WINDOWS]
            (core.STAGE / name).write_bytes(b'bad')
            pin = dict(abi=2, source_sha256='old', sha256={name: 'old'})
            for error in ['source', 'SHA-256', 'Expected PE']:
                core.MANIFEST.write_text(json.dumps(pin))
                with self.assertRaisesRegex(ValueError, error):
                    core.prepare(core.WINDOWS)
                if error == 'source':
                    pin['source_sha256'] = core.source_hash()
                else:
                    pin['sha256'][name] = hashlib.sha256(b'bad').hexdigest()
            load.assert_not_called()

    def test_windows_rejects_exe_wrong_machine_and_truncated_vm_section(self):
        data = bytearray(512)
        data[:2] = b'MZ'
        struct.pack_into('<I', data, 60, 64)
        struct.pack_into('<4sHH12xHHH', data, 64, b'PE\0\0', 0x8664, 1, 240, 0x2000, 0x20b)
        struct.pack_into('<8s8xII', data, 64 + 24 + 240, b'__vmp0', 128, 384)
        self.assertEqual(core.check_dll(data, True), 128)
        with self.assertRaises(ValueError):
            core.check_dll(data, False)
        with self.assertRaises(ValueError):
            core.check_dll(data[:-1], True)
        for offset in [64 + 4, 64 + 22]:
            invalid = data.copy()
            struct.pack_into('<H', invalid, offset, 0)
            with self.assertRaises(ValueError):
                core.check_dll(invalid, True)

    @unittest.skipUnless(os.getenv('PROTECTED_CORE') == 'true' and os.getenv('GITBOOST_TEST_CLI'),
                         'requires an installed protected CLI')
    def test_passthrough_and_loader_errors(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            cli = Path(shutil.copy2(os.environ['GITBOOST_TEST_CLI'], root))
            env = dict(os.environ, GIT_ALLOW_PROTOCOL='file', GIT_CONFIG_NOSYSTEM='1',
                       GIT_CONFIG_GLOBAL=str(root / 'empty'))
            env.pop('GITBOOST_ACTIVE', None)
            self.assertEqual(subprocess.check_output([cli, '--version'], cwd=root, env=env),
                             subprocess.check_output(['git', '--version'], cwd=root, env=env))
            name = core.FILES[core.WINDOWS if os.name == 'nt' else core.vmp.TARGET]
            for version, message in [(None, name), (1, 'ABI 1'), (2, '接口不完整')]:
                if version:
                    src = f'#[no_mangle] pub extern "C" fn gb_abi_version() -> u32 {{ {version} }}'
                    if version == 2:
                        for symbol in core.EXPORTS - {'gb_abi_version', 'gb_classify_clone'}:
                            src += f'#[no_mangle] pub extern "C" fn {symbol}() {{}}'
                    subprocess.run(['rustc', '--crate-type=cdylib', '-', '-o', name],
                                   cwd=root, input=src.encode(), check=True)
                result = subprocess.run([cli, 'clone', 'https://github.com/example/test.git'],
                                        cwd=root, env=env, capture_output=True, timeout=10)
                self.assertEqual(result.returncode, 1)
                self.assertIn(message.encode(), result.stderr)
                self.assertFalse((root / 'test').exists())
