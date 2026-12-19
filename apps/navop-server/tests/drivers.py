"""Install a disposable IPC package and exercise the real driver host on Unix."""
import hashlib
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
from smoke import Client


MANIFEST = {'id': 'probe', 'name': 'IPC probe', 'version': '1.0.0',
            'entry': {'command': './probe'}, 'transport': {'name': 'probe.sock'},
            'methods': ['conn/test', 'conn/open', 'conn/close', 'query/start',
                        'cursor/fetch', 'cursor/close', 'shutdown']}


def package(path, manifest, entry='probe/probe', link=False):
    with tarfile.open(path, 'w:gz') as archive:
        for name, data in [('probe/driver.json', json.dumps(manifest).encode()),
                           (entry, Path(__file__).with_name('ipc_probe.py').read_bytes())]:
            info = tarfile.TarInfo(name)
            info.size = len(data)
            info.mode = 0o755
            if link and name == entry:
                info.type = tarfile.SYMTYPE
                info.linkname = '/tmp'
                info.size = 0
            archive.addfile(info, io.BytesIO(data))
    return hashlib.sha256(path.read_bytes()).hexdigest()


def check(binary, root):
    key = root / 'password'
    key.write_text('temporary-password')
    env = dict(os.environ, NAVOP_DATA_DIR=str(root), NAVOP_MASTER_KEY_FILE=str(key))

    def run(*args, success=True):
        result = subprocess.run([binary, *args], env=env, text=True, capture_output=True, timeout=25)
        assert (result.returncode == 0) == success, (args, result.stdout, result.stderr)
        return result.stdout

    run('init')
    archive = root / 'probe.tar.gz'
    for bad in [dict(entry='../escaped'), dict(link=True)]:
        package(archive, MANIFEST, **bad)
        run('driver', 'install', archive, success=False)
    for bad in [dict(id='../escape'), dict(entry={'command': '/bin/sh'}),
                dict(methods=['unknown/rpc']), dict(entry={'command': './missing'})]:
        package(archive, {**MANIFEST, **bad})
        run('driver', 'install', archive, success=False)
    assert not run('driver', 'list').strip()
    run('driver', 'doctor', '--probe', 'missing', success=False)
    digest = package(archive, MANIFEST)
    run('driver', 'install', archive, '--sha256', '0' * 64, success=False)
    run('driver', 'install', archive, '--sha256', digest)
    run('driver', 'install', archive, success=False)
    assert run('driver', 'list').strip() == 'probe'
    assert 'probe' in run('driver', 'doctor')
    assert 'probe' in run('driver', 'doctor', '--probe', 'probe')
    source = root / 'driver-connection.json'
    source.write_text(json.dumps({'kind': 'database', 'database_type': 'External:probe',
        'values': {'name': 'external', 'host': 'localhost', 'username': 'test'}}))
    run('connections', 'import', source)
    (root / 'config/server.toml').write_text('[permissions]\nmode="allowlist"\nallow=["connections.test"]\n')
    client = Client(binary, env)
    try:
        result = client.tool('connections_test', target='external')
        assert result['result']['structuredContent']['ok'], result
        result = client.tool('db_query', target='external', sql='select 1')
        assert 'ipc-row-729' in str(result), result
    finally:
        client.close()
    check_mongo(run, archive, root, source, binary, env)
    (root / 'config/extensions/database_drivers/probe/probe').chmod(0o600)
    run('driver', 'doctor', success=False)
    print('Driver archive, validation, IPC handshake, MCP connection and cursor query passed')


def check_mongo(run, archive, root, source, binary, env):
    package(archive, {**MANIFEST, 'id': 'mongodb-modern', 'api': 'mongodb', 'capabilities': [],
                     'methods': ['conn/open', 'conn/close', 'mongodb/find', 'mongodb/command', 'shutdown']})
    run('driver', 'install', archive)
    assert 'mongodb-modern' in run('driver', 'doctor', '--probe', 'mongodb-modern')
    source.write_text(json.dumps({'kind': 'mongodb', 'values': {'name': 'docs', 'host': 'localhost'}}))
    run('connections', 'import', source)
    (root / 'config/server.toml').write_text('[tools]\nmongo=true\n[permissions]\nmode="allowlist"\nallow=["connections.test"]\n')
    client = Client(binary, env)
    try:
        names = [t['name'] for t in client.call('tools/list', {})['result']['tools']]
        assert len([n for n in names if n.startswith('mongo_')]) == 18
        args = {'target': 'docs', 'database': 'example', 'collection': 'items'}
        assert client.tool('connections_test', target='docs')['result']['structuredContent']['ok']
        result = client.tool('mongo_find', **args)['result']['structuredContent']
        assert result['documents'] == [{'n': 729}], result
        assert client.tool('mongo_count', **args)['result']['structuredContent']['count'] == 3
        for name, payload in [('mongo_insert', {'document': {}}), ('mongo_aggregate', {'pipeline': [{'$out': 'other'}]})]:
            response = client.tool(name, **args, **payload)
            assert 'error' in response or response['result']['isError'], response
    finally:
        client.close()


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as directory:
        check(sys.argv[1], Path(directory))
