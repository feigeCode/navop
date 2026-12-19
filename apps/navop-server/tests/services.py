"""End-to-end tests with disposable loopback Redis and SSH/SFTP services."""
import asyncio
import base64
from contextlib import contextmanager
import json
import os
from pathlib import Path
import secrets
import socket
import subprocess
import sys
import tempfile
import time

import asyncssh
from smoke import Client

HOST = '127.0.0.1'
USER = 'fixture'
PASSWORD = secrets.token_urlsafe(24)


class LocalSSH(asyncssh.SSHServer):
    def password_auth_supported(self):
        return True

    def validate_password(self, username, password):
        return username == USER and password == PASSWORD


async def respond(process):
    # No shell: only a fixed test operation is handled.
    if process.command == 'wait':
        process.stdout.write('ready')
        await process.wait_closed()
    elif process.command == 'fixture' and await process.stdin.read() == '':
        process.stdout.write('stdout-729')
        process.stderr.write('stderr-729')
        process.exit(7)
    else:
        process.exit(1)


@contextmanager
def redis(root):
    with socket.socket() as sock:
        sock.bind((HOST, 0))
        port = sock.getsockname()[1]
    config = root / 'redis.conf'
    config.write_text(f'bind {HOST}\nport {port}\nrequirepass {PASSWORD}\nsave ""\nappendonly no\n')
    server = subprocess.Popen(['redis-server', str(config)], cwd=root, stdout=subprocess.DEVNULL)
    try:
        for _ in range(100):
            assert server.poll() is None, 'redis-server exited during startup'
            try:
                with socket.create_connection((HOST, port), timeout=1):
                    break
            except OSError:
                time.sleep(0.05)
        else:
            raise TimeoutError('Redis startup')
        yield port
    finally:
        server.terminate()
        server.wait(timeout=10)


def call(client, tool, target, **args):
    response = client.tool(tool, target=target, **args)
    assert 'error' not in response and not response['result'].get('isError'), (tool, response)
    return response['result']['structuredContent']


def check_redis(client):
    assert call(client, 'connections_test', 'cache')['ok']
    assert call(client, 'redis_command', 'cache', command='PING')['result']['value'] == 'PONG'
    call(client, 'redis_set', 'cache', db=1, key='test:729', value='value with spaces')
    assert call(client, 'redis_get', 'cache', db=1, key='test:729')['display'] == 'value with spaces'
    assert call(client, 'redis_get', 'cache', db=0, key='test:729')['result']['type'] == 'nil'
    assert 'test:729' in str(call(client, 'redis_keys', 'cache', db=1, pattern='test:*'))


def job(client, op, cid, **args):
    response = client.tool('ssh_command_' + op, command_id=cid, **args)
    assert 'error' not in response and not response['result'].get('isError'), response
    return response['result']['structuredContent']


def wait_status(client, cid, status):
    for _ in range(150):
        result = job(client, 'poll', cid)
        if result['status'] == status:
            return result
        time.sleep(0.03)
    raise AssertionError(result)


def check_background(client):
    def launch(command, timeout_ms=5000):
        return call(client, 'ssh_exec', 'remote', command=command, mode='background',
                    timeout_ms=timeout_ms)['command_id']
    cid = launch('fixture')
    assert wait_status(client, cid, 'exited')['exit_code'] == 7
    page = job(client, 'output', cid, limit_bytes=3)
    assert page['stdout'] == 'std' and page['truncated']
    rest = job(client, 'output', cid, stdout_offset=page['next_stdout_offset'])
    assert rest['stdout'] == 'out-729' and rest['stderr'] == 'stderr-729'
    cid = launch('wait')
    for _ in range(100):
        if job(client, 'output', cid)['stdout'] == 'ready':
            break
        time.sleep(0.03)
    else:
        raise AssertionError('no live output')
    job(client, 'cancel', cid)
    wait_status(client, cid, 'cancelled')
    wait_status(client, launch('wait', 300), 'timed_out')
    assert 'error' in client.tool('ssh_command_poll', command_id='unknown')


def check_ssh(client, staging):
    assert call(client, 'connections_test', 'remote')['ok']
    result = call(client, 'ssh_exec', 'remote', command='fixture', timeout_ms=5000)
    assert result['exit_code'] == 7 and result['stdout'] == 'stdout-729' and result['stderr'] == 'stderr-729', result
    data = base64.b64encode(b'file-729').decode()
    call(client, 'sftp_write', 'remote', path='/sample', content_base64=data)
    assert call(client, 'sftp_stat', 'remote', path='/sample')['metadata']['size'] == 8
    assert call(client, 'sftp_read', 'remote', path='/sample')['content_base64'] == data
    assert 'sample' in str(call(client, 'sftp_list', 'remote', path='/'))
    source = staging / 'source.bin'
    source.write_bytes(bytes(range(256)))
    call(client, 'sftp_upload', 'remote', local_path=str(source), remote_path='/copy')
    dest = staging / 'dest.bin'
    call(client, 'sftp_download', 'remote', local_path=str(dest), remote_path='/copy')
    assert dest.read_bytes() == source.read_bytes()
    denied = client.tool('sftp_upload', target='remote', local_path=str(staging.parent / 'key'), remote_path='/denied')
    assert 'error' in denied or denied['result']['isError']


def exercise(binary, root, ssh_port):
    key = root / 'key'
    key.write_text(secrets.token_urlsafe(32))
    env = dict(os.environ, HOME=str(root), NAVOP_DATA_DIR=str(root), NAVOP_MASTER_KEY_FILE=str(key))
    subprocess.run([binary, 'init'], env=env, check=True)
    staging = root / 'staging'
    staging.mkdir()
    (root / 'config/server.toml').write_text(
        f'transfer_dir={json.dumps(str(staging))}\n[tools]\nssh=true\n[permissions]\nmode="full"\n')
    with redis(root) as redis_port:
        for kind, name, port in [('redis', 'cache', redis_port), ('ssh_sftp', 'remote', ssh_port)]:
            values = dict(name=name, host=HOST, port=port, password=PASSWORD)
            if kind == 'ssh_sftp':
                values['username'] = USER
            path = root / 'input.json'
            path.write_text(json.dumps(dict(kind=kind, values=values)))
            subprocess.run([binary, 'connections', 'import', path], env=env, check=True)
        client = Client(binary, env)
        try:
            assert PASSWORD not in str(call(client, 'connections_show', 'remote'))
            check_redis(client)
            check_ssh(client, staging)
            check_background(client)
        finally:
            client.close()


async def main(binary, root):
    remote = root / 'remote'
    remote.mkdir()
    key = asyncssh.generate_private_key('ssh-ed25519')
    async with asyncssh.listen(HOST, 0, server_factory=LocalSSH, server_host_keys=[key],
            process_factory=respond, sftp_factory=lambda chan: asyncssh.SFTPServer(chan, chroot=str(remote))) as ssh:
        (root / '.ssh').mkdir()
        (root / '.ssh/known_hosts').write_text(f'[{HOST}]:{ssh.get_port()} {key.export_public_key().decode()}')
        await asyncio.to_thread(exercise, binary, root, ssh.get_port())
    print('Loopback Redis, SSH and SFTP MCP tests passed')


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as directory:
        asyncio.run(main(sys.argv[1], Path(directory).resolve()))
