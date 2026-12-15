"""Time documentSymbol on an open module using a built Unica and a Designer workspace.

Usage: python document_symbols.py UNICA WORKSPACE MODULE_BSL DOCUMENT_URI
"""

import json
import os
from pathlib import Path
from statistics import median
import subprocess
import sys
import tempfile
from time import perf_counter, sleep


def send(process, method, params, request_id=None):
    message = {"jsonrpc": "2.0", "method": method, "params": params}
    if request_id is not None:
        message["id"] = request_id
    body = json.dumps(message, ensure_ascii=False).encode("utf-8")
    process.stdin.write(f"Content-Length: {len(body)}\r\n\r\n".encode("ascii") + body)
    process.stdin.flush()


def request(process, request_id, method, params):
    send(process, method, params, request_id)
    while True:
        headers = {}
        while (line := process.stdout.readline()) != b"\r\n":
            if not line:
                raise EOFError("LSP closed before replying")
            key, value = line.split(b":", 1)
            headers[key.lower()] = value.strip()
        message = json.loads(process.stdout.read(int(headers[b"content-length"])))
        if message.get("id") == request_id:
            if "error" in message:
                raise ValueError(message["error"])
            return message["result"]


def measure(binary, workspace, module, uri, state):
    text = Path(module).read_bytes().decode("utf-8-sig")
    folder = Path(workspace).resolve()
    env = dict(os.environ, UNICA_PROVIDER_STATE_DIR=state, UNICA_DAEMON_IDLE_GRACE_MS="1000")
    with subprocess.Popen([Path(binary).resolve(), "lsp"], cwd=folder, env=env,
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE) as process:
        try:
            opening = request(process, 1, "initialize", {
                "capabilities": {}, "workspaceFolders": [{"uri": folder.as_uri(), "name": "work"}]
            })
            assert opening["capabilities"]["documentSymbolProvider"]
            send(process, "initialized", {})
            send(process, "textDocument/didOpen", {"textDocument": {
                "uri": uri, "languageId": "bsl", "version": 1, "text": text
            }})
            times = []
            for request_id in range(2, 7):
                start = perf_counter()
                tree = request(process, request_id, "textDocument/documentSymbol",
                               {"textDocument": {"uri": uri}})
                times.append(1000 * (perf_counter() - start))
                assert tree and tree[0]["selectionRange"]
            request(process, 7, "shutdown", None)
            send(process, "exit", None)
            if process.wait(timeout=15) != 0:
                raise RuntimeError("LSP exited unsuccessfully")
            return median(times)
        finally:
            if process.poll() is None:
                process.kill()


if __name__ == "__main__":
    state = tempfile.TemporaryDirectory()
    try:
        elapsed = measure(*sys.argv[1:], state.name)
    finally:
        # On Windows the daemon releases its state shortly after the LSP frontend exits.
        deadline = perf_counter() + 30
        while True:
            try:
                state.cleanup()
                break
            except PermissionError:
                if perf_counter() >= deadline:
                    raise
                sleep(0.2)
    print(f"documentSymbol, five requests, median {elapsed:.1f} ms")
