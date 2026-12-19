#!/usr/bin/env python3
"""Minimal protocol peer. Never contacts a database or reads user data."""
import base64
import json
import os
import socket
import struct
import sys

assert 'NAVOP_MASTER_KEY_FILE' not in os.environ
with open('driver.json') as manifest:
    driver = json.load(manifest)


def bson_number(value):
    # BSON document {n: int32}
    raw = struct.pack('<i3siB', 12, b'\x10n\0', value, 0)
    return {'bson': {'encoding': 'base64', 'value': base64.b64encode(raw).decode()}}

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
            result = {'extension_version': '1.0.0', 'api_used': {driver.get('api', 'database'): '1.0'},
                      'drivers_ready': [driver['id']], 'methods': driver['methods']}
        elif method == 'conn/test':
            result = {'ok': True, 'warnings': []}
        elif method == 'conn/open':
            assert request['params']['driver_id'] == driver['id']
            result = {'conn_id': 17}
        elif method == 'mongodb/find':
            assert request['params']['collection'] == 'items'
            result = {'documents': [bson_number(729)]}
        elif method == 'mongodb/command':
            result = bson_number(3)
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
