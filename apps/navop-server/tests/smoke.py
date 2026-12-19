"""Black-box MCP regression test. Uses only temporary profiles and SQLite."""
import json
import os
from pathlib import Path
import sqlite3
import socket
import time
import subprocess
import sys
import tempfile


class Client:
    def __init__(self, binary, env):
        command = binary if isinstance(binary, list) else [binary]
        self.process = subprocess.Popen([*command, 'mcp', '--stdio'], env=env,
                                        stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
        self.seq = 0
        self.call('initialize', {'protocolVersion': '2025-06-18', 'capabilities': {},
                                 'clientInfo': {'name': 'smoke', 'version': '1'}})
        self.send({'method': 'notifications/initialized'})

    def send(self, data):
        self.process.stdin.write(json.dumps({'jsonrpc': '2.0', **data}) + '\n')
        self.process.stdin.flush()

    def call(self, method, params):
        self.seq += 1
        self.send({'method': method, 'id': self.seq, 'params': params})
        message = json.loads(self.process.stdout.readline())
        assert message['id'] == self.seq, message
        return message

    def tool(self, name, **args):
        return self.call('tools/call', {'name': name, 'arguments': args})

    def close(self):
        self.process.stdin.close()
        assert self.process.wait(timeout=10) == 0


def test(binary, root):
    key = root / 'key'
    key.write_text('temporary-test-password\n')
    db = root / 'sample.db'
    with sqlite3.connect(db) as conn:
        conn.execute('create table sample (id integer)')
        conn.execute('insert into sample values (729)')
    env = dict(os.environ, NAVOP_DATA_DIR=str(root), NAVOP_MASTER_KEY_FILE=str(key))
    subprocess.run([binary, 'init'], env=env, check=True)
    source = root / 'input.json'
    source.write_text(json.dumps({'kind': 'database', 'database_type': 'SQLite',
                                  'values': {'name': 'demo', 'host': str(db)}}))
    subprocess.run([binary, 'connections', 'import', source], env=env, check=True)
    cli = subprocess.run([binary, 'db', 'query', '--target', 'demo', '--sql', 'select id from sample'],
                         env=env, capture_output=True, text=True, check=True)
    assert '729' in str(json.loads(cli.stdout)['structuredContent'])
    denied_cli = subprocess.run([binary, 'db', 'exec', '--target', 'demo', '--sql', 'delete from sample'],
                                env=env, capture_output=True, text=True)
    assert denied_cli.returncode and json.loads(denied_cli.stdout)['isError']
    stored_key = root / 'state/key_storage'
    stored_key.write_bytes(b'keep-desktop-key')
    driver = root / 'config/extensions/database_drivers/demo'
    driver.mkdir(parents=True)
    (driver / 'driver.json').write_text(json.dumps({'id': 'demo', 'name': 'Demo',
        'entry': {'command': './driver'}, 'transport': {'name': 'demo.sock'}}))
    assert 'demo' in subprocess.check_output([binary, 'driver', 'list'], env=env, text=True)
    client = Client(binary, env)
    tools = {tool['name'] for tool in client.call('tools/list', {})['result']['tools']}
    assert {'db_query', 'redis_get', 'sftp_read', 'connections_list'} <= tools, tools
    assert not {'connections_save', 'connections_delete', 'connections_open_session', 'ssh_exec'} & tools
    assert 'demo' in str(client.tool('connections_list'))
    denied = client.tool('db_exec', target='demo', sql='delete from sample')
    assert denied['result']['isError'], denied
    result = client.tool('db_query', target='demo', sql='select id from sample')
    assert '729' in str(result['result']['structuredContent']), result
    client.close()
    assert not list(root.rglob('public-mcp.json'))
    check_permissions(binary, env, root)
    check_tcp(binary, env, root)
    key.write_text('incorrect')
    invalid = subprocess.run([binary, 'mcp', '--stdio'], env=env, input=b'', capture_output=True)
    assert invalid.returncode != 0 and not invalid.stdout and b'incorrect' not in invalid.stderr
    assert stored_key.read_bytes() == b'keep-desktop-key'


def check_permissions(binary, env, root):
    (root / 'config/server.toml').write_text(
        '[tools]\nssh=true\n[permissions]\nmode="allowlist"\nallow=["db.exec", "connections.test"]\n')
    client = Client(binary, env)
    assert 'ssh_exec' in str(client.call('tools/list', {}))
    assert client.tool('connections_test', target='demo')['result']['structuredContent']['ok']
    allowed = client.tool('db_exec', target='demo', sql='insert into sample values (42)')
    assert not allowed['result'].get('isError'), allowed
    profile = root / 'config/one-hub.db'
    with sqlite3.connect(profile) as conn:
        conn.execute("update connections set ai_access_level='read_only'")
    denied = client.tool('db_exec', target='demo', sql='delete from sample')
    assert 'error' in denied or denied['result']['isError'], denied
    assert '42' in str(client.tool('db_query', target='demo', sql='select id from sample'))
    with sqlite3.connect(profile) as conn:
        conn.execute("update connections set ai_access_level='denied'")
    assert 'demo' not in str(client.tool('connections_list'))
    assert 'demo' not in str(client.tool('connections_list_sessions'))
    assert 'error' in client.tool('db_query', target='1', sql='select id from sample')
    client.close()


def check_tcp(binary, env, root):
    discovery = root / 'state/public-mcp.json'
    server = subprocess.Popen([binary, 'serve'], env=env)
    try:
        for _ in range(200):
            if discovery.exists() or server.poll() is not None:
                break
            time.sleep(0.05)
        info = json.loads(discovery.read_text())
        assert info['host'] == '127.0.0.1' and info['pid'] == server.pid
        assert discovery.stat().st_mode & 0o077 == 0
        with socket.create_connection((info['host'], info['port']), timeout=5) as conn:
            request = {'jsonrpc': '2.0', 'id': 1, 'method': 'initialize', 'params': {
                'protocolVersion': '2025-06-18', 'capabilities': {}, 'clientInfo': {'name': 'smoke', 'version': '1'}}}
            conn.sendall((info['token'] + '\n' + json.dumps(request) + '\n').encode())
            assert 'serverInfo' in json.loads(conn.makefile().readline())['result']
    finally:
        server.terminate()
        server.wait(timeout=10)
    assert server.returncode == 0 and not discovery.exists()


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as directory:
        test(sys.argv[1], Path(directory))
