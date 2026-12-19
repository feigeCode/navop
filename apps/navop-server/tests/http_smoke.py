"""Authenticated Streamable HTTP integration test with a temporary SQLite profile."""
import http.client
import json
import os
from pathlib import Path
import secrets
import socket
import subprocess
import sys
import tempfile
import time

from smoke import Client


def request(url, token, method, params, cid=1, sid=None):
    conn = http.client.HTTPConnection(url.hostname, url.port, timeout=10)
    conn.request('POST', '/mcp', json.dumps({'jsonrpc': '2.0', 'id': cid, 'method': method, 'params': params}),
                 {'Content-Type': 'application/json', 'Accept': 'application/json, text/event-stream',
                  'Authorization': f'Bearer {token}', **({'Mcp-Session-Id': sid} if sid else {})})
    response = conn.getresponse()
    return response.status, response.read().decode(), conn, response.getheader('Mcp-Session-Id') or ''


def call(url, token, name, args, sid):
    return request(url, token, 'tools/call', {'name': name, 'arguments': args}, 2, sid)


def check(binary, root):
    import urllib.parse
    key = root / 'key'
    key.write_text(secrets.token_urlsafe(32))
    token = secrets.token_urlsafe(32)
    token_file = root / 'token'
    token_file.write_text(token + '\n')
    env = dict(os.environ, NAVOP_DATA_DIR=str(root), NAVOP_MASTER_KEY_FILE=str(key))
    subprocess.run([binary, 'init'], env=env, check=True)
    db = root / 'db.sqlite'
    import sqlite3
    with sqlite3.connect(db) as conn:
        conn.execute('create table t (x integer)')
        conn.execute('insert into t values (729)')
    (root / 'input.json').write_text(json.dumps({'kind': 'database', 'database_type': 'SQLite', 'values': {'name': 'demo', 'host': str(db)}}))
    subprocess.run([binary, 'connections', 'import', root / 'input.json'], env=env, check=True)
    with socket.socket() as probe:
        probe.bind(('127.0.0.1', 0))
        port = probe.getsockname()[1]
    process = subprocess.Popen([binary, 'mcp-http', '--bind', '127.0.0.1', '--port', str(port), '--token-file', str(token_file)], env=env)
    url = urllib.parse.urlparse(f'http://127.0.0.1:{port}')
    try:
        for _ in range(100):
            try:
                status, body, conn, sid = request(url, token, 'initialize', {'protocolVersion': '2025-06-18', 'capabilities': {}, 'clientInfo': {'name': 'http-test', 'version': '1'}})
                break
            except OSError:
                assert process.poll() is None
                time.sleep(0.05)
        else:
            raise TimeoutError('HTTP startup')
        assert status == 200 and 'serverInfo' in body, (status, body)

        import http.client as hc
        c = hc.HTTPConnection(url.hostname, url.port, timeout=5)
        c.request('POST', '/mcp', json.dumps({'jsonrpc': '2.0', 'method': 'notifications/initialized'}),
                  {'Authorization': f'Bearer {token}', 'Mcp-Session-Id': sid, 'Content-Type': 'application/json', 'Accept': 'application/json, text/event-stream'})
        r = c.getresponse(); r.read()
        status, _, _, _ = request(url, 'wrong-token', 'tools/list', {})
        assert status == 401, status
        status, body, _, _ = call(url, token, 'db_query', {'target': 'demo', 'sql': 'select x from t'}, sid)
        assert status == 200 and '729' in body, (status, body)
        print('HTTP auth and MCP tool call passed')
    finally:
        process.terminate()
        process.wait(timeout=10)
    assert process.returncode == 0


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as directory:
        check(sys.argv[1], Path(directory))
