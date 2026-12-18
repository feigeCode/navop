#!/usr/bin/env python3
"""Minimal protocol peer. Never contacts a database or reads user data."""
import json
import os
import socket
import struct
import sys

assert 'NAVOP_MASTER_KEY_FILE' not in os.environ
print('driver stdout must not leak into MCP', flush=True)
name = os.environ['ONETCLI_EXT_SOCKET']
address = '\0' + name if sys.platform.startswith('linux') else '/tmp/' + name
with socket.socket(socket.AF_UNIX) as conn:
    conn.connect(address)
    reader = conn.makefile('rb')
    while header := reader.read(4):
        length, = struct.unpack('<I', header)
        request = json.loads(reader.read(length))
        method = request['method']
        if method == 'init':
            result = {'extension_version': '1.0.0', 'api_used': {'database': '1.0'},
                      'drivers_ready': ['probe'], 'methods': ['conn/test', 'conn/open', 'conn/close',
                          'query/start', 'cursor/fetch', 'cursor/close', 'shutdown']}
        elif method == 'conn/test':
            result = {'ok': True, 'warnings': []}
        elif method == 'conn/open':
            assert request['params']['driver_id'] == 'probe'
            result = {'conn_id': 17}
        elif method == 'query/start':
            assert request['params']['conn_id'] == 17
            result = {'cursor_id': 'c1', 'columns': [{'name': 'label', 'type': 'TEXT', 'type_kind': 'text'}]}
        elif method == 'cursor/fetch':
            assert request['params']['cursor_id'] == 'c1'
            result = {'rows': [[{'type': 'text', 'value': 'ipc-row-729'}]], 'done': True}
        elif method in ('cursor/close', 'conn/close', 'shutdown'):
            result = {}
        else:
            raise ValueError(method)
        response = json.dumps({'jsonrpc': '2.0', 'id': request['id'], 'result': result}).encode()
        conn.sendall(struct.pack('<I', len(response)) + response)
        if method == 'shutdown':
            break
