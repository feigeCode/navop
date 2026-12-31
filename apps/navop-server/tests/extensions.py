"""Extension MCP hot-reload notifications over stdio and Streamable HTTP."""
import http.client
import json
import os
from pathlib import Path
import queue
import secrets
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.parse

from smoke import command


MANIFEST = {
    "schema_version": 1,
    "id": "com.navop.docker",
    "name": "Docker",
    "version": "0.1.0",
    "engines": {"onetcli": ">=0.16.1", "nsh": "0.3.0"},
    "permissions": ["shell:exec", "spawn:./provider"],
    "runtime": {
        "ipc": [{
            "id": "main",
            "entry": {"command": "./provider"},
            "transport": {"kind": "local_socket"},
        }]
    },
    "contributes": {
        "shellApp": {
            "entry": "./app/index.html",
            "backends": {"main": "main"},
            "modules": ["resource"],
        },
        "tools": [{
            "id": "containers.list",
            "title": "Container list",
            "description": "initial description",
            "backend": "main",
            "method": "containers/list",
            "risk": "read",
            "annotations": {"readOnly": True},
        }, {
            "id": "containers.stop",
            "title": "Stop container",
            "description": "stop one container",
            "backend": "main",
            "method": "containers/stop",
            "risk": "high",
            "annotations": {"destructive": True},
        }, {
            "id": "containers.mislabeled",
            "title": "Mislabeled write",
            "description": "high risk cannot be read only",
            "backend": "main",
            "method": "containers/stop",
            "risk": "high",
            "annotations": {"readOnly": True},
        }],
    },
}
TOOL_NAME = "ext_docker_containers_list"
PROVIDER = r'''#!/usr/bin/env python3
import json
import os
import socket
import struct
import sys

name = os.environ["ONETCLI_EXT_SOCKET"]
address = "\0" + name if sys.platform.startswith("linux") else "/tmp/" + name
with socket.socket(socket.AF_UNIX) as connection:
    connection.connect(address)
    reader = connection.makefile("rb")
    while header := reader.read(4):
        length, = struct.unpack("<I", header)
        request = json.loads(reader.read(length))
        method = request["method"]
        if method == "init":
            result = {
                "extension_version": "1.0.0",
                "api_used": {"extension": "1.0"},
                "methods": ["resource/open", "resource/invoke", "resource/close"],
            }
        elif method == "resource/open":
            result = {"resource_id": "resource-1", "capabilities": []}
        elif method == "resource/invoke":
            result = {"result": {"kind": "inline", "value": {"message": "extension-call-ok"}}}
        else:
            result = None
        response = json.dumps({"jsonrpc": "2.0", "id": request["id"], "result": result}).encode()
        connection.sendall(struct.pack("<I", len(response)) + response)
        if method == "shutdown":
            break
'''


def extension_dir(root):
    return root / "config/extensions/composite/com.navop.docker"


def install_extension(root, description, provider_response="extension-call-ok"):
    directory = extension_dir(root)
    (directory / "app").mkdir(parents=True, exist_ok=True)
    (directory / "app/index.html").write_text("<!doctype html>")
    (directory / "provider").write_text(PROVIDER.replace("extension-call-ok", provider_response))
    if os.name != "nt":
        (directory / "provider").chmod(0o700)
    manifest = dict(MANIFEST)
    tools = [dict(tool) for tool in MANIFEST["contributes"]["tools"]]
    tools[0]["description"] = description
    manifest["contributes"] = {**MANIFEST["contributes"], "tools": tools}
    (directory / "extension.json").write_text(json.dumps(manifest))


def next_notification(notifications, timeout=15):
    deadline = time.monotonic() + timeout
    while True:
        remaining = deadline - time.monotonic()
        assert remaining > 0, "timed out waiting for notifications/tools/list_changed"
        message = notifications.get(timeout=remaining)
        if message.get("method") == "notifications/tools/list_changed":
            assert "id" not in message
            return


def assert_tool(tools, description=None, present=True):
    tool = next((item for item in tools if item["name"] == TOOL_NAME), None)
    assert (tool is not None) == present, tools
    if description is not None:
        assert description in tool["description"], tool


def decode_response(payload, request_id):
    if payload.lstrip().startswith("{"):
        return json.loads(payload)
    messages = [json.loads(line[5:].strip()) for line in payload.splitlines()
                if line.startswith("data:") and line[5:].strip()]
    assert messages, repr(payload)
    return next(message for message in messages if message.get("id") == request_id)


class StdioClient:
    def __init__(self, binary, env):
        self.process = subprocess.Popen(
            command(binary, "mcp", "--stdio"),
            env=env,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            text=True,
        )
        self.notifications = queue.Queue()
        self.responses = queue.Queue()
        self.reader = threading.Thread(target=self.read_messages, daemon=True)
        self.reader.start()
        self.sequence = 0
        initialized = self.request("initialize", {
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": {"name": "extension-stdio-test", "version": "1"},
        })
        assert initialized["result"]["capabilities"]["tools"]["listChanged"] is True, initialized
        self.send({"method": "notifications/initialized"})

    def read_messages(self):
        for line in self.process.stdout:
            message = json.loads(line)
            (self.responses if "id" in message else self.notifications).put(message)

    def send(self, data):
        self.process.stdin.write(json.dumps({"jsonrpc": "2.0", **data}) + "\n")
        self.process.stdin.flush()

    def request(self, method, params=None):
        self.sequence += 1
        self.send({"method": method, "id": self.sequence, "params": params or {}})
        message = self.responses.get(timeout=10)
        assert message["id"] == self.sequence, message
        return message

    def close(self):
        self.process.stdin.close()
        assert self.process.wait(timeout=10) == 0


class HttpClient:
    def __init__(self, binary, env, root):
        token = secrets.token_urlsafe(32)
        token_file = root / "http-token"
        token_file.write_text(token + "\n")
        with socket.socket() as probe:
            probe.bind(("127.0.0.1", 0))
            port = probe.getsockname()[1]
        self.url = urllib.parse.urlparse(f"http://127.0.0.1:{port}")
        self.token = token
        self.session = ""
        self.sequence = 0
        self.notifications = queue.Queue()
        self.process = subprocess.Popen(
            command(binary, "mcp-http", "--bind", "127.0.0.1", "--port", str(port),
                    "--token-file", str(token_file)),
            env=env,
        )
        for _ in range(200):
            try:
                response = self.request("initialize", {
                    "protocolVersion": "2025-06-18",
                    "capabilities": {},
                    "clientInfo": {"name": "extension-http-test", "version": "1"},
                })
                break
            except OSError:
                assert self.process.poll() is None
                time.sleep(0.05)
        else:
            raise TimeoutError("HTTP startup")
        assert response["result"]["capabilities"]["tools"]["listChanged"] is True, response
        self.send_initialized()
        self.open_notification_stream()

    def headers(self, accept="application/json, text/event-stream"):
        return {
            "Authorization": f"Bearer {self.token}",
            "Content-Type": "application/json",
            "Accept": accept,
            **({"Mcp-Session-Id": self.session} if self.session else {}),
        }

    def request(self, method, params=None):
        self.sequence += 1
        connection = http.client.HTTPConnection(self.url.hostname, self.url.port, timeout=10)
        body = {"jsonrpc": "2.0", "id": self.sequence, "method": method, "params": params or {}}
        connection.request("POST", "/mcp", json.dumps(body), self.headers())
        response = connection.getresponse()
        payload = response.read().decode()
        assert response.status == 200, (response.status, payload)
        self.session = response.getheader("Mcp-Session-Id") or self.session
        return decode_response(payload, self.sequence)

    def send_initialized(self):
        connection = http.client.HTTPConnection(self.url.hostname, self.url.port, timeout=10)
        connection.request("POST", "/mcp", json.dumps({
            "jsonrpc": "2.0", "method": "notifications/initialized",
        }), self.headers())
        response = connection.getresponse()
        response.read()
        assert response.status in (200, 202), response.status

    def open_notification_stream(self):
        connection = http.client.HTTPConnection(self.url.hostname, self.url.port, timeout=30)
        connection.request("GET", "/mcp", headers=self.headers("text/event-stream"))
        response = connection.getresponse()
        assert response.status == 200, response.status

        def read_events():
            for raw in response:
                line = raw.decode().strip()
                if line.startswith("data:") and line[5:].strip():
                    self.notifications.put(json.loads(line[5:].strip()))

        threading.Thread(target=read_events, daemon=True).start()

    def tools(self):
        return self.request("tools/list")["result"]["tools"]

    def close(self):
        self.process.terminate()
        assert self.process.wait(timeout=10) == 0


def check(binary, root, transport):
    key = root / "key"
    key.write_text(secrets.token_urlsafe(32))
    env = dict(os.environ, NAVOP_DATA_DIR=str(root), NAVOP_MASTER_KEY_FILE=str(key))
    subprocess.run(command(binary, "init"), env=env, check=True)
    client = StdioClient(binary, env) if transport == "stdio" else HttpClient(binary, env, root)
    try:
        if transport == "stdio":
            initialized = client.request("tools/list")
            assert not initialized["result"]["tools"] or all(
                tool["name"] != TOOL_NAME for tool in initialized["result"]["tools"]
            )
        install_extension(root, "initial description")
        next_notification(client.notifications)
        tools = client.tools() if transport == "http" else client.request("tools/list")["result"]["tools"]
        assert_tool(tools, "initial description")
        assert any(tool["name"] == "ext_docker_containers_stop" for tool in tools), tools
        if os.name != "nt":
            called = client.request("tools/call", {"name": TOOL_NAME, "arguments": {}})
            assert "extension-call-ok" in str(called), called
        for denied_tool in ("ext_docker_containers_stop", "ext_docker_containers_mislabeled"):
            denied = client.request("tools/call", {"name": denied_tool, "arguments": {}})
            message = str(denied).lower()
            assert "unknown" not in message and ("permission" in message or "denied" in message), denied

        install_extension(root, "reloaded description", "extension-reloaded-ok")
        next_notification(client.notifications)
        tools = client.tools() if transport == "http" else client.request("tools/list")["result"]["tools"]
        assert_tool(tools, "reloaded description")
        if os.name != "nt":
            called = client.request("tools/call", {"name": TOOL_NAME, "arguments": {}})
            assert "extension-reloaded-ok" in str(called), called

        shutil.rmtree(extension_dir(root))
        next_notification(client.notifications)
        tools = client.tools() if transport == "http" else client.request("tools/list")["result"]["tools"]
        assert_tool(tools, present=False)
    finally:
        client.close()


if __name__ == "__main__":
    binary = sys.argv[1]
    for transport in ("stdio", "http"):
        with tempfile.TemporaryDirectory() as directory:
            check(binary, Path(directory), transport)
        print(f"extension hot reload and {transport} notifications passed")
