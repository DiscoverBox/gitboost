"""Exercise actual Git Smart HTTP without any connection to GitHub or user config."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import signal
import socket
import ssl
import struct
import subprocess
import tempfile
import threading
import time
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

CLI = os.environ.get('GITBOOST_TEST_CLI')
REPO = 'https://github.com/org/project.git'


def native_git(path):
    # The TLS test shim must not call an installed GitBoost wrapper back into itself.
    for directory in path.split(os.pathsep):
        git = shutil.which('git', path=directory)
        if git and Path(git).resolve().name != 'gitboost-cli':
            return os.path.abspath(git)
    raise FileNotFoundError('Git Smart HTTP tests require a native git on PATH')


@unittest.skipUnless(os.name == 'posix', 'requires POSIX symlinks')
class GitPath(unittest.TestCase):
    def test_skips_installed_wrapper_before_native_git(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            wrapper = root / 'wrapper'
            wrapper.mkdir()
            helper = root / 'gitboost-cli'
            helper.touch(mode=0o755)
            (wrapper / 'git').symlink_to(helper)
            (root / 'git').touch(mode=0o755)
            self.assertEqual(native_git(os.pathsep.join([str(wrapper), tmp])), str(root / 'git'))
            with self.assertRaises(FileNotFoundError):
                native_git(str(wrapper))


@unittest.skipUnless(CLI and os.name == 'posix', 'set GITBOOST_TEST_CLI to a built console binary')
class SmartHttp(unittest.TestCase):
    def setUp(self):
        # Keep the macOS sockaddr_un path below its 104-byte limit.
        temp = tempfile.TemporaryDirectory(dir='/tmp' if os.uname().sysname == 'Darwin' else None)
        self.addCleanup(temp.cleanup)
        home = self.home = Path(temp.name)
        self.env = dict(PATH=os.environ['PATH'], HOME=str(home), XDG_DATA_HOME=str(home),
                        GIT_CONFIG_NOSYSTEM='1', GIT_TERMINAL_PROMPT='0', LC_ALL='C')
        self.git = native_git(self.env['PATH'])
        (home / 'git').symlink_to(Path(CLI).resolve())
        self.env['PATH'] = str(home) + ':' + self.env['PATH']
        self.calls = []
        self.reports = []
        self.routes = ['good']
        self.drop_plan = False
        self.drop_report = False
        self.allow = True
        self.started = threading.Event()
        self.resume = threading.Event()
        self.direct = False
        self.discovered = False
        self.conf = (home / ('Library/Application Support' if os.uname().sysname == 'Darwin' else '')
                     / 'pro.gitboost.desktop')
        self.conf.mkdir(parents=True)
        control = self.control = socket.socket(socket.AF_UNIX)
        control.bind(str(self.conf / 'control.sock'))
        control.listen()
        self.addCleanup(control.close)
        threading.Thread(target=self.planner, daemon=True).start()
        self.run_git('init', '-q', '-b', 'main', 'project.git')
        for version in ('one', 'two'):
            (home / 'project.git/file').write_text(version)
            self.run_git('-C', 'project.git', 'add', 'file')
            self.run_git('-C', 'project.git', '-c', 'user.name=test', '-c', 'user.email=test@example.org',
                         'commit', '-qm', version)
        self.run_git('-C', 'project.git', 'tag', 'v1')
        self.run_git('-C', 'project.git', 'branch', 'release')
        (home / 'openssl.cnf').write_text('[req]\ndistinguished_name=dn\nx509_extensions=v3\n[dn]\n'
                                          '[v3]\nsubjectAltName=IP:127.0.0.1,DNS:github.com\n')
        subprocess.run(['openssl', 'req', '-x509', '-newkey', 'rsa:2048', '-nodes', '-days', '1',
                        '-keyout', 'key', '-out', 'cert', '-subj', '/CN=localhost',
                        '-config', 'openssl.cnf'],
                       cwd=home, env=self.env, check=True, capture_output=True)
        outer = self

        class Server(BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def handle(self):
                try:
                    super().handle()
                except (BrokenPipeError, ConnectionResetError, ssl.SSLEOFError):
                    pass  # The cancellation test deliberately closes the connection.

            def do_CONNECT(self):
                # Stand in for github.com only inside this temporary test environment.
                if self.path != 'github.com:443':
                    self.send_error(403)
                    return
                self.send_response(200)
                self.end_headers()
                with ctx.wrap_socket(self.connection, server_side=True) as tls:
                    Server(tls, self.client_address, self.server)

            def do_GET(self):
                route = self.path.split('/')[1]
                outer.calls.append((route, self.command, dict(self.headers)))
                if route == 'pause':
                    outer.started.set()
                    outer.resume.wait(8)
                if route.isdigit():
                    self.send_error(int(route))
                    return
                if route == 'redirect':
                    self.send_response(302)
                    self.send_header('Location', 'http://127.0.0.1:1/leak')
                    self.end_headers()
                    return
                path, _, query = self.path.partition('?')
                result = subprocess.run([outer.git, 'http-backend'], cwd=home, env=dict(
                    outer.env, GIT_PROJECT_ROOT=str(home), GIT_HTTP_EXPORT_ALL='1',
                    PATH_INFO=path[path.index('/project.git'):], QUERY_STRING=query,
                    REQUEST_METHOD=self.command, CONTENT_TYPE=self.headers.get('Content-Type', ''),
                    CONTENT_LENGTH=self.headers.get('Content-Length', '0')),
                    input=self.rfile.read(int(self.headers.get('Content-Length', '0'))),
                    capture_output=True, check=True)
                headers, data = result.stdout.split(b'\r\n\r\n', 1)
                self.send_response(200)
                for line in headers.splitlines():
                    k, v = line.decode().split(': ', 1)
                    self.send_header(k, v)
                self.send_header('Content-Length', str(len(data)))
                self.end_headers()
                if self.command == 'POST' and b'PACK' in data and route == 'slow':
                    self.wfile.write(data[:1])
                    time.sleep(34)
                    return
                self.wfile.write(data)

            do_POST = do_GET

        server = ThreadingHTTPServer(('127.0.0.1', 0), Server)
        ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        ctx.load_cert_chain(home / 'cert', home / 'key')
        server.socket = ctx.wrap_socket(server.socket, server_side=True)
        self.port = server.server_port
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        # Supply only the local CA and point direct traffic at the test server.
        # An explicit local proxy fails closed for any unexpected outbound request.
        proxy = ThreadingHTTPServer(('127.0.0.1', 0), Server)
        self.addCleanup(proxy.server_close)
        self.addCleanup(proxy.shutdown)
        threading.Thread(target=proxy.serve_forever, daemon=True).start()
        self.env.update(https_proxy=f'http://127.0.0.1:{proxy.server_port}', no_proxy='127.0.0.1')
        shim = home / 'tools/git'
        shim.parent.mkdir()
        shim.write_text(f'''#!/bin/sh
case "$*" in
    *"url.https://github.com/"*"lowSpeed"*|*"lowSpeed"*"url.https://github.com/"*) exit 96;;
esac
exec "{self.git}" -c http.sslCAInfo="{home}/cert" "$@"
''')
        shim.chmod(0o755)
        self.env['PATH'] = str(home) + ':' + str(shim.parent) + ':' + self.env['PATH']
        (home / '.gitconfig').write_text(f'''[http]
    extraHeader = X-Test: secret
[http "https://127.0.0.1:{self.port}/"]
    extraHeader = X-Scoped: secret
[credential]
    helper = !touch {home}/credential-called
[include]
    path = {self.conf}/gitboost.gitconfig
''')
        (self.conf / 'gitboost.gitconfig').write_text(
            '[url "http://127.0.0.1:1/"]\n insteadOf = https://github.com/\n'
            '[url "https://github.com/"]\n pushInsteadOf = https://github.com/\n')

    def run_git(self, *args):
        return subprocess.check_output([self.git, *args], cwd=self.home, env=self.env).decode().strip()

    def planner(self):
        def recv(f):
            length = f.read(4)
            return json.loads(f.read(struct.unpack('!I', length)[0])) if length else None

        def send(f, value):
            payload = json.dumps(value).encode()
            f.write(struct.pack('!I', len(payload)) + payload)
            f.flush()

        while True:
            try:
                sock, _ = self.control.accept()
            except OSError:
                return
            with sock, sock.makefile('rwb') as f:
                request = recv(f)
                if self.drop_plan or request != dict(request='planClone', repository=REPO):
                    continue
                nodes = [dict(id=r, name=r, enabled=True, builtIn=False,
                              rewriteBase=f'https://127.0.0.1:{self.port}/{r}/https://github.com/')
                         for r in self.routes]
                if self.direct:
                    send(f, dict(decision='direct', task='test'))
                else:
                    send(f, dict(decision='accelerated', task='test', nodes=nodes,
                                 discovered=self.discovered, allowDirect=True))
                while report := recv(f):
                    self.reports.append(report)
                    if self.drop_report:
                        break
                    send(f, self.allow and not report['finished'])

    def clone(self, *args, timeout=15):
        return subprocess.run([self.home / 'git', *args], env=self.env, cwd=self.home, timeout=timeout,
                              capture_output=True, text=True)

    def test_interrupted_plan_never_falls_back_to_native_git(self):
        self.drop_plan = True
        result = self.clone('clone', REPO)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('未收到有效的克隆计划', result.stderr)
        self.assertFalse(self.reports)
        self.assertFalse(self.calls)

    def test_retry(self):
        self.routes = ['503', '429', 'good']
        dest = self.home / '中文 目录'
        dest.mkdir()
        result = self.clone('-C', dest, '-C', '..', 'clone', '--depth=1', '-b', 'release',
                            '--no-tags', '--', REPO[:-4] + '/', '中文 目录/target')
        self.assertEqual(result.returncode, 0, result.stderr)
        target = dest / 'target'
        self.assertEqual((target / 'file').read_text(), 'two')
        self.assertEqual(self.run_git('-C', target, 'branch', '--show-current'), 'release')
        self.assertEqual(self.run_git('-C', target, 'rev-parse', '--is-shallow-repository'), 'true')
        self.assertEqual(self.run_git('-C', target, 'config', '--local', 'remote.origin.url'), REPO[:-4] + '/')
        self.assertEqual(self.run_git('-C', target, 'rev-parse', 'HEAD'),
                         self.run_git('-C', 'project.git', 'rev-parse', 'HEAD'))
        self.assertEqual([a['outcome'] for a in self.reports], ['transport', 'limited', 'success'])
        self.assertNotIn('secret', str(self.calls))
        self.assertFalse((self.home / 'credential-called').exists())
        self.assertFalse(list(dest.glob('.gitboost-*')))

    def test_slow(self):
        self.routes = ['slow', 'good']
        result = self.clone('clone', '--depth', '1', REPO, timeout=55)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual([a['outcome'] for a in self.reports], ['slow', 'success'], result.stderr)
        self.assertGreaterEqual(self.reports[0]['durationMs'], 29500)
        self.assertEqual((self.home / 'project/file').read_text(), 'two')
        self.assertFalse(list(self.home.glob('.gitboost-*')))

    def test_no_checkout(self):
        result = self.clone('clone', '-q', '--branch=v1', '--no-checkout', REPO)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stderr, '')
        self.assertFalse((self.home / 'project/file').exists())

    def test_verified_direct_and_denial(self):
        self.routes = ['502', '503', '504']
        result = self.clone('clone', REPO, 'all')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual([a['nodeId'] for a in self.reports], ['502', '503', '504', None])
        self.assertTrue(any(r == 'org' and h.get('X-Test') == 'secret' for r, _, h in self.calls))
        self.assertTrue(all('secret' not in str(h) for r, _, h in self.calls if r != 'org'))
        self.discovered = True
        self.routes = ['404', 'good']
        result = self.clone('clone', REPO, 'discovery')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual([a['nodeId'] for a in self.reports[4:]], ['404', None])
        self.direct = True
        result = self.clone('clone', REPO[:-4], 'direct')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.run_git('-C', 'direct', 'config', 'remote.origin.url'), REPO[:-4])
        self.run_git('config', '--global', 'url.https://other.example/.insteadOf', REPO)
        count = len(self.calls)
        result = self.clone('clone', REPO, 'conflict')
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(len(self.calls), count)

    @unittest.skipUnless(shutil.which('git-lfs'), 'requires git-lfs')
    def test_checkout_uses_the_users_lfs_store(self):
        repo = self.home / 'project.git'
        payload = b'local test content\n'
        oid = hashlib.sha256(payload).hexdigest()
        (repo / '.gitattributes').write_text('asset filter=lfs -text\n')
        (repo / 'asset').write_text(f'version https://git-lfs.github.com/spec/v1\noid sha256:{oid}\nsize {len(payload)}\n')
        self.run_git('-C', repo, 'add', '.gitattributes', 'asset')
        self.run_git('-C', repo, '-c', 'user.name=test', '-c', 'user.email=test@example.org',
                     'commit', '-qm', 'LFS pointer')
        store = self.home / 'lfs'
        obj = store / 'objects' / oid[:2] / oid[2:4] / oid
        obj.parent.mkdir(parents=True)
        obj.write_bytes(payload)
        self.run_git('config', '--global', 'lfs.storage', store)
        self.run_git('config', '--global', 'filter.lfs.process', 'git-lfs filter-process')
        self.run_git('config', '--global', 'filter.lfs.required', 'true')
        result = self.clone('clone', REPO)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual((self.home / 'project/asset').read_bytes(), payload)
        self.assertEqual(len(self.reports), 1)

    def test_filter_failure_preserves_repo(self):
        self.run_git('config', '--global', 'filter.broken.smudge', 'false')
        self.run_git('config', '--global', 'filter.broken.required', 'true')
        self.run_git('config', '--global', 'core.attributesFile', str(self.home / 'attrs'))
        (self.home / 'attrs').write_text('file filter=broken\n')
        self.routes = ['good', 'unused']
        result = self.clone('clone', REPO)
        self.assertNotEqual(result.returncode, 0, result.stderr)
        self.assertEqual(len(self.reports), 1)
        self.assertEqual(self.reports[0]['outcome'], 'local')
        self.assertTrue((self.home / 'project/.git/HEAD').exists())

    def test_race_and_cancel(self):
        self.routes = ['pause', 'unused']
        for cancel in (False, True):
            self.started.clear()
            self.resume.clear()
            target = self.home / ('cancelled' if cancel else 'race')
            proc = subprocess.Popen([self.home / 'git', 'clone', REPO, target], cwd=self.home,
                                    env=self.env, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
            try:
                for _ in range(160):
                    if self.started.wait(.05):
                        break
                    if proc.poll() is not None:
                        self.fail(f'Git exited before the transfer: {proc.communicate()[1]!r}')
                else:
                    self.fail('Timed out waiting for the local Git server')
                if cancel:
                    proc.send_signal(signal.SIGINT)
                else:
                    target.mkdir()
                    self.resume.set()
                _, err = proc.communicate(timeout=8)
                self.assertNotEqual(proc.returncode, 0, err)
                if cancel:
                    self.assertEqual(proc.returncode, 130)
                    self.assertFalse(target.exists())
                else:
                    self.assertEqual(list(target.iterdir()), [])
                self.assertFalse(list(self.home.glob('.gitboost-*')))
            finally:
                self.resume.set()
                if proc.poll() is None:
                    proc.kill()
                proc.communicate()
        self.assertEqual([r['outcome'] for r in self.reports], ['local', 'cancelled'])

    def test_passthrough_and_no_redirect(self):
        self.routes = ['redirect', 'unused']
        result = self.clone('clone', REPO)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual([h[0] for h in self.calls], ['redirect'])
        self.run_git('config', '--global', 'core.hooksPath', str(self.home / 'hooks'))
        result = self.clone('clone', REPO)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(len(self.reports), 1)
        self.assertEqual(self.clone('-C', 'project.git', 'rev-parse', 'HEAD').stdout.strip(),
                         self.run_git('-C', 'project.git', 'rev-parse', 'HEAD'))

    def test_disconnect_never_restarts_a_completed_download(self):
        self.drop_report = True
        self.routes = ['503', 'good']
        result = self.clone('clone', REPO)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(len(self.reports), 1)
        self.routes = ['good', 'unused']
        result = self.clone('clone', REPO)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(len(self.reports), 2)
        self.assertEqual((self.home / 'project/file').read_text(), 'two')

    def test_offline_explicit_and_transparent_entry(self):
        self.env['GITBOOST_ISOLATED'] = '1'
        explicit = subprocess.run([CLI, 'clone', REPO], env=self.env, cwd=self.home,
                                  capture_output=True, timeout=5)
        self.assertNotEqual(explicit.returncode, 0)
        self.assertIn(b'[GitBoost]', explicit.stderr)
        native = subprocess.run([self.git, 'clone', REPO], env=self.env, cwd=self.home,
                                capture_output=True, timeout=5)
        wrapped = self.clone('clone', REPO)
        self.assertEqual(native.returncode, wrapped.returncode)
        self.assertNotIn('[GitBoost]', wrapped.stderr)
        self.assertFalse(self.reports)
        self.env['PATH'] = str(self.home)
        no_git = self.clone('status')
        self.assertNotEqual(no_git.returncode, 0)
        self.assertIn('[GitBoost]', no_git.stderr)

    def test_stop(self):
        self.routes = ['403', 'good']
        self.assertNotEqual(self.clone('clone', REPO).returncode, 0)
        self.assertEqual([a['outcome'] for a in self.reports], ['denied'])
        self.assertFalse((self.home / 'credential-called').exists())
        self.routes = ['503', 'good']
        self.allow = False
        self.assertNotEqual(self.clone('clone', REPO).returncode, 0)
        self.assertEqual(len(self.reports), 2)
        self.assertFalse((self.home / 'project').exists())


if __name__ == '__main__':
    unittest.main()
