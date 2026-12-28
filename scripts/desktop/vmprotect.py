"""Prepare and verify GitBoost libraries with VMProtect Ultimate."""
import base64
import hashlib
import json
import os
from pathlib import Path
import re
import struct
import subprocess
import tempfile

import package

WORK = package.ROOT / 'target/vmprotect'
TARGET = 'aarch64-apple-darwin'
BINARIES = (package.BINARY, package.CLI)
PROJECT = ('<?xml version="1.0" encoding="UTF-8"?><Document Version="2">'
           '<Protection InputFileName="input" OutputFileName="output" Options="4096" '
           'VMCodeSectionName="__vmp" /></Document>')

# Both transports invoke the native console in a private Windows working
# directory. Only the three build inputs are data sent through stdin.
COMPILE = r"""$ErrorActionPreference = 'Stop'
$exe = Join-Path $env:ProgramFiles 'VMProtect Ultimate\VMProtect_Con.exe'
if (!(Test-Path -LiteralPath $exe -PathType Leaf)) { throw ('Missing ' + $exe) }
$work = Join-Path $env:TEMP ('gitboost-vmp-' + [guid]::NewGuid())
New-Item -ItemType Directory $work | Out-Null
try {
    foreach ($file in @('input', 'project.vmp', 'verify.lua')) {
        if ($share) {
            Copy-Item -LiteralPath (Join-Path $share $file) -Destination $work
        } else {
            $line = [Console]::ReadLine()
            if (!$line) { throw 'Incomplete VMProtect input' }
            [IO.File]::WriteAllBytes((Join-Path $work $file), [Convert]::FromBase64String($line))
        }
    }
    $argsList = @('project.vmp', 'output', '-sf', 'verify.lua', '-we')
    $p = Start-Process -FilePath $exe -WorkingDirectory $work -ArgumentList $argsList -Wait -PassThru -NoNewWindow -RedirectStandardOutput (Join-Path $work 'compile.stdout') -RedirectStandardError (Join-Path $work 'compile.stderr')
    $results = @('compile.stdout', 'compile.stderr')
    if ($p.ExitCode -eq 0) {
        $hash = (Get-FileHash -LiteralPath (Join-Path $work 'output') -Algorithm SHA256).Hash
        Set-Content -LiteralPath (Join-Path $work 'output.sha256') -Value $hash -Encoding ASCII
        $results += @('output', 'output.sha256')
    }
    foreach ($file in $results) {
        $path = Join-Path $work $file
        if ($share) {
            Copy-Item -LiteralPath $path -Destination $share
        } else {
            [Console]::WriteLine('GBFILE ' + $file + ' ' + [Convert]::ToBase64String([IO.File]::ReadAllBytes($path)))
        }
    }
    if ($p.ExitCode -ne 0) { throw ('VMProtect_Con exit ' + $p.ExitCode) }
} finally {
    Remove-Item -LiteralPath $work -Recurse -Force
}
"""

def decode_log(data):
    try:
        return data.decode('utf-8-sig')
    except UnicodeDecodeError:
        return data.decode('gb18030', errors='replace')


def run_vm(share, names=None):
    vm = os.environ.get('GITBOOST_VMP_VM', 'Windows 11')
    command = ['/usr/local/bin/prlctl', 'exec', vm, '--current-user', 'powershell.exe',
               '-NoProfile', '-NonInteractive', '-Command']
    # Probe an actual file in this job. Different Parallels setups may expose
    # the user home, all Mac files, or just the project as a named share.
    paths = []
    for parent in share.parents:
        if parent.name == 'Users':
            continue
        name = 'Home' if parent == Path.home() else parent.name or 'AllFiles'
        paths.append('\\\\Mac\\' + name + '\\' + '\\'.join(share.relative_to(parent).parts))
    candidates = ','.join("'" + path.replace("'", "''") + "'" for path in paths)
    with tempfile.NamedTemporaryFile(dir=share) as probe:
        check = ("$dirs = @(" + candidates + "); "
                 "for ($i=0; $i -lt $dirs.Count; $i++) { "
                 "if (Test-Path -LiteralPath ($dirs[$i] + '\\" + Path(probe.name).name + "') "
                 "-PathType Leaf -ErrorAction SilentlyContinue) { "
                 "[Console]::WriteLine('SHARE ' + $i); exit 0 } }; "
                 "if ([Console]::ReadLine() -eq 'gitboost') { [Console]::WriteLine('STDIN') }")
        result = subprocess.run([*command, check], input=b'gitboost\r\n',
                                stdout=subprocess.PIPE, check=True, timeout=30)
    match = re.search(rb'(?m)^SHARE (\d+)\s*$', result.stdout)
    if match:
        path = paths[int(match[1])].replace("'", "''")
    elif b'STDIN' in result.stdout.splitlines():
        path = None
    else:
        raise SystemExit('Windows 无法访问构建目录，prlctl 也未转发标准输入。'
                         f'请将 {share} 复制到 Windows 手动构建。')

    for name in names or BINARIES:
        folder = share / name
        if path:
            source = f"$share = '{path}\\{name}'\n"
            payload = None
        else:
            source = "$share = $null\n"
            payload = b''.join(base64.b64encode((folder / file).read_bytes()) + b'\r\n'
                               for file in ('input', 'project.vmp', 'verify.lua'))
        print(f'{name} VMProtect_Con.exe via {"share" if path else "stdin"}', flush=True)
        result = subprocess.run([*command, source + COMPILE], input=payload, capture_output=True)
        for line in result.stdout.splitlines():
            if not line.startswith(b'GBFILE '):
                continue
            _, filename, data = line.split(b' ', 2)
            if filename not in (b'compile.stdout', b'compile.stderr', b'output', b'output.sha256'):
                raise ValueError('Unexpected VMProtect output file')
            (folder / filename.decode()).write_bytes(base64.b64decode(data, validate=True))
        if result.returncode:
            error = decode_log(result.stderr)
            if 'VMProtect_Con exit ' in error:
                # The console banner can include the license holder's identity.
                for file in ('compile.stdout', 'compile.stderr'):
                    log = folder / file
                    if not log.is_file():
                        continue
                    messages = re.findall(r'^\[(?:错误|Error|警告|Warning)\][ \t]*(.+)$',
                                          decode_log(log.read_bytes()), re.M | re.I)
                    if messages:
                        error = 'VMProtect_Con: ' + messages[-1].strip()[:500]
                        break
            raise SystemExit(f'{name} 构建失败（prlctl {result.returncode}）\n{error.strip()}\n'
                             f'本批次日志目录 {folder}')


def check_image(data, protected):
    if len(data) < 32 or struct.unpack_from('<II', data) != (0xfeedfacf, 0x100000c):
        raise ValueError('Expected a thin ARM64 Mach-O')
    count, size = struct.unpack_from('<II', data, 16)
    pos, end = 32, 32 + size
    version, payload = None, 0
    for _ in range(count):
        if pos + 8 > end or end > len(data):
            raise ValueError('Truncated load commands')
        cmd, n = struct.unpack_from('<II', data, pos)
        if n < 8 or pos + n > end:
            raise ValueError('Invalid load command')
        if cmd == 0x32 and n >= 24:
            version = struct.unpack_from('<III', data, pos + 8)
        if cmd == 0x19 and n >= 72 and data[pos + 8:pos + 24].startswith(b'__vmp'):
            offset, length = struct.unpack_from('<QQ', data, pos + 40)
            if not length or offset < end or offset + length > len(data):
                raise ValueError('Invalid VMProtect segment')
            payload += length
        pos += n
    if pos != end or version != (1, 0xc0000, 0xc0300):
        raise ValueError('Expected macOS 12.0 and the VMProtect SDK 12.3 ABI')
    if bool(payload) != protected:
        raise ValueError('Unexpected VMProtect segment state')
    return payload


def selection_script(addresses, marker):
    # A Lua build with 32-bit integers may silently wrap hex literals above 4 GiB.
    entries = ',\n'.join(f'  {addr}' for addr in addresses)
    return f"""local targets = {{
{entries}
}}
function OnBeforeCompilation()
  local core = vmprotect.core()
  assert(core:options() == ProjectOption.MemoryProtection, 'Expected MemoryProtection')
  -- At this point VMProtect has already copied the input for compilation.
  local functions = core:outputArchitecture():functions()
  for _, address in ipairs(targets) do
    assert(address >= {4294967296 if min(addresses) >= 4294967296 else 1}, 'Truncated address')
    local f = functions:addByAddress(address, CompilationType.Virtualization, true)
    assert(f, 'Cannot select ' .. tostring(address))
  end
  local expected = {{}}
  for _, address in ipairs(targets) do expected[address] = true end
  for i=1,functions:count() do
    local f = functions:item(i)
    if f:needCompile() then
      local value = tostring(f:address())
      local addr = tonumber(value)
      if not expected[addr] then addr = tonumber(value, 16) end
      assert(expected[addr], 'Unexpected or duplicate address ' .. tostring(f:address()))
      assert(f:compilationType() == CompilationType.Virtualization, 'Expected Virtualization')
      expected[addr] = nil
    end
  end
  assert(next(expected) == nil, 'Missing protected functions')
  print('{marker}')
end
"""


def verify(job, name, inspect=check_image):
    folder = job / 'protect' / name
    expected = json.loads((job / f'{name}.json').read_text())
    addresses = expected['addresses']
    digest = hashlib.sha256((folder / 'input').read_bytes()).hexdigest()
    marker = f'GITBOOST_VERIFIED {digest} {len(addresses)}'
    if not addresses or digest != expected['sha256'] or (folder / 'project.vmp').read_text() != PROJECT:
        raise ValueError(f'{name}: VMProtect input or project changed')
    if (folder / 'verify.lua').read_text() != selection_script(addresses, marker):
        raise ValueError(f'{name}: VMProtect selection changed')
    if marker.encode() not in (folder / 'compile.stdout').read_bytes():
        raise ValueError(f'{name}: missing confirmation of full Virtualization selection')
    data = (folder / 'output').read_bytes()
    result = hashlib.sha256(data).hexdigest()
    if digest == result or result != (folder / 'output.sha256').read_text().strip().lower():
        raise ValueError(f'{name}: VMProtect output hash mismatch')
    payload = inspect(data, True)
    print(f'{name}: {len(addresses)} selected, {payload} VMProtect bytes, SHA-256 {result}')
    return data
