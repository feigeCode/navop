"""Run the packaged binary in a minimal, network-disabled container."""
import os
from pathlib import Path
import secrets
import subprocess
import sys
import tempfile

from smoke import Client


def test(image, root):
    data = root / 'data'
    data.mkdir(mode=0o700)
    key = root / 'key'
    key.write_text(secrets.token_urlsafe(32))
    key.chmod(0o600)
    cmd = ['docker', 'run', '--rm', '-i', '--network=none', '--read-only',
           '--tmpfs', '/tmp', '--user', f'{os.getuid()}:{os.getgid()}',
           '-v', f'{data}:/data', '-v', f'{key}:/run/secrets/navop-master-key:ro', image]
    subprocess.run([*cmd, 'init'], check=True, timeout=30)
    assert (data / 'config/one-hub.db').is_file()
    client = Client(cmd, os.environ)
    try:
        result = client.tool('connections_list')
        assert result['result']['structuredContent']['connections'] == [], result
    finally:
        client.close()
    print('Container init, MCP handshake and empty profile passed')


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as directory:
        test(sys.argv[1], Path(directory))
