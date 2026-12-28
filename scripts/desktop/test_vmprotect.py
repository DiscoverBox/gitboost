import base64
import hashlib
import json
from pathlib import Path
import struct
import tempfile
import unittest
from subprocess import CompletedProcess
from unittest.mock import patch

import vmprotect as vmp


def image(protected):
    buf = bytearray(144)
    struct.pack_into('<IIIIII', buf, 0, 0xfeedfacf, 0x100000c, 0, 2, 2, 96)
    struct.pack_into('<IIIII', buf, 32, 0x32, 24, 1, 0xc0000, 0xc0300)
    struct.pack_into('<II16s', buf, 56, 0x19, 72, b'__vmp0' if protected else b'__TEXT')
    struct.pack_into('<QQ', buf, 96, 128, 16)
    return bytes(buf)


class Vmprotect(unittest.TestCase):
    def assert_native_invocation(self, args):
        self.assertEqual(args[-2], '-Command')
        self.assertIn('VMProtect_Con.exe', args[-1])
        self.assertIn('Start-Process -FilePath $exe -WorkingDirectory $work', args[-1])
        self.assertIn("@('project.vmp', 'output', '-sf', 'verify.lua', '-we')", args[-1])
        self.assertNotIn('.ps1', args[-1].lower())
        self.assertNotIn('executionpolicy', ' '.join(args).lower())

    def test_visible_share_runs_native_console_without_script_file(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(vmp.subprocess, 'run') as run:
            share = Path(tmp) / "project's files" / 'protect'
            share.mkdir(parents=True)
            run.side_effect = [CompletedProcess([], 0, b'SHARE 0\r\n'),
                               CompletedProcess([], 0, b''), CompletedProcess([], 0, b'')]
            vmp.run_vm(share)
            probe, *calls = [call.args[0] for call in run.call_args_list]
            self.assertIn('Test-Path -LiteralPath', probe[-1])
            for name, args in zip(vmp.BINARIES, calls, strict=True):
                self.assert_native_invocation(args)
                self.assertIn(r"$share = '\\Mac\project''s files\protect" + '\\' + name + "'", args[-1])
            self.assertEqual(list(share.iterdir()), [])

    def test_no_home_share_transfers_only_selected_build_files(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(vmp.subprocess, 'run') as run:
            share = Path(tmp)
            # A previous batch may contain the legacy, policy-blocked driver.
            (share / 'compile.ps1').write_text('legacy script')
            responses = [CompletedProcess([], 0, b'STDIN\r\n')]
            for name in vmp.BINARIES:
                folder = share / name
                folder.mkdir()
                for file in ('input', 'project.vmp', 'verify.lua'):
                    (folder / file).write_bytes(f'{name}-{file}'.encode() + b'\0\xff')
                (folder / 'local.log').write_bytes(b'private')
                responses.append(CompletedProcess([], 0, b'GBFILE output ' +
                                                   base64.b64encode(name.encode()) + b'\r\n'))
            run.side_effect = responses
            vmp.run_vm(share)
            for name, call in zip(vmp.BINARIES, run.call_args_list[1:], strict=True):
                self.assert_native_invocation(call.args[0])
                self.assertIn('$share = $null', call.args[0][-1])
                self.assertEqual([base64.b64decode(x) for x in call.kwargs['input'].splitlines()],
                                 [(share / name / f).read_bytes() for f in ('input', 'project.vmp', 'verify.lua')])
                self.assertEqual((share / name / 'output').read_bytes(), name.encode())

    def test_native_error_keeps_log_and_decodes_chinese(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(vmp.subprocess, 'run') as run:
            share = Path(tmp)
            folder = share / 'GitBoost'
            folder.mkdir()
            for file in ('input', 'project.vmp', 'verify.lua'):
                (folder / file).write_bytes(b'test')
            run.side_effect = [CompletedProcess([], 0, b'STDIN\r\n'),
                               CompletedProcess([], 1, b'GBFILE compile.stdout dGVzdA==\r\n',
                                                '构建失败'.encode('gbk'))]
            with self.assertRaisesRegex(SystemExit, r'(?s)GitBoost.*\n构建失败\n'):
                vmp.run_vm(share)
            self.assertEqual((folder / 'compile.stdout').read_bytes(), b'test')
            self.assertEqual(run.call_count, 2)

    def test_console_error_replaces_wrapper_trace_without_license_banner(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(vmp.subprocess, 'run') as run:
            share = Path(tmp)
            message = 'Functions for protection not selected'
            log = f'Licensed to Private User\r\n[错误] {message}\r\n'.encode('gbk')
            run.side_effect = [CompletedProcess([], 0, b'SHARE 0\r\n'),
                               CompletedProcess([], 1, b'GBFILE compile.stdout ' + base64.b64encode(log),
                                                b'VMProtect_Con exit 1')]
            (share / 'GitBoost').mkdir()
            with self.assertRaises(SystemExit) as failure:
                vmp.run_vm(share)
            self.assertIn(message, str(failure.exception))
            self.assertNotIn('Private User', str(failure.exception))
            self.assertEqual(run.call_count, 2)

    def test_no_transport_does_not_start_vmprotect(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(vmp.subprocess, 'run') as run:
            share = Path(tmp)
            run.return_value = CompletedProcess([], 0, b'')
            with self.assertRaisesRegex(SystemExit, '未转发标准输入'):
                vmp.run_vm(share)
            run.assert_called_once()

    def test_ultra_uses_full_mach_o_addresses(self):
        script = vmp.selection_script([0x100010000, 0x100010040], 'confirmed')
        self.assertIn('4295032832,', script)
        self.assertIn('4295032896', script)
        self.assertIn('local functions = core:outputArchitecture():functions()', script)
        self.assertNotIn('inputArchitecture()', script)
        self.assertIn('functions:addByAddress(address, CompilationType.Ultra, true)', script)
        self.assertIn('assert(f:compilationType() == CompilationType.Ultra,', script)
        self.assertIn('assert(next(expected) == nil', script)

    def test_rejects_double_protection_missing_payload_and_truncation(self):
        for flag in (True, False):
            vmp.check_image(image(flag), flag)
            with self.assertRaises(ValueError):
                vmp.check_image(image(flag), not flag)
            with self.assertRaises(ValueError):
                vmp.check_image(image(flag)[:60], flag)
        with self.assertRaises(ValueError):
            vmp.check_image(image(True)[:-1], True)

    def test_changed_inputs_stop_packaging(self):
        with tempfile.TemporaryDirectory() as tmp:
            job = Path(tmp)
            name = 'GitBoost'
            folder = job / 'protect' / name
            folder.mkdir(parents=True)
            addresses = [0x100010000, 0x100010040]
            digest = hashlib.sha256(image(False)).hexdigest()
            (job / f'{name}.json').write_text(json.dumps(dict(sha256=digest, addresses=addresses)))
            marker = f'GITBOOST_VERIFIED {digest} 2'
            (folder / 'input').write_bytes(image(False))
            (folder / 'project.vmp').write_text(vmp.PROJECT)
            (folder / 'verify.lua').write_text(vmp.selection_script(addresses, marker))
            (folder / 'output').write_bytes(image(True))
            (folder / 'output.sha256').write_text(hashlib.sha256(image(True)).hexdigest())
            (folder / 'compile.stdout').write_text('GITBOOST_VERIFIED old 2')
            with self.assertRaisesRegex(ValueError, 'confirmation'):
                vmp.verify(job, name)
            (folder / 'compile.stdout').write_text(marker)
            self.assertEqual(vmp.verify(job, name), image(True))
            previous = vmp.selection_script(addresses, marker).replace('Ultra', 'Virtualization')
            (folder / 'verify.lua').write_text(previous)
            with self.assertRaisesRegex(ValueError, 'selection changed'):
                vmp.verify(job, name)
            (folder / 'verify.lua').write_text(vmp.selection_script(addresses, marker))
            (folder / 'output').write_bytes(image(True) + b'changed')
            with self.assertRaisesRegex(ValueError, 'hash mismatch'):
                vmp.verify(job, name)
            (folder / 'verify.lua').write_text(vmp.selection_script(addresses[:1], marker))
            with self.assertRaisesRegex(ValueError, 'selection changed'):
                vmp.verify(job, name)
