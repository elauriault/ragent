# /// script
# requires-python = ">=3.11"
# dependencies = ["mcp==2.4.1"]
# ///
"""Starts the real server on a small source tree and calls its tools over HTTP."""

import json
import socket
import subprocess
import sys
import tempfile
import time
import unittest
import urllib.error
import urllib.request
from pathlib import Path

SERVER = Path(__file__).with_name("server.py")
VERSION = "2026-07-28"


class ServerTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        folder = tempfile.TemporaryDirectory()
        cls.addClassCleanup(folder.cleanup)
        tree = Path(folder.name) / "tree"
        tree.mkdir()
        (tree / "a.c").write_text("int answer(void)\n{\n\treturn 42;\n}\n")
        program = [sys.executable, SERVER, "--database", Path(folder.name) / "index.db"]
        subprocess.run([*program, "index", tree], check=True, capture_output=True)
        with socket.create_server(("127.0.0.1", 0)) as free:
            cls.port = free.getsockname()[1]
        process = subprocess.Popen(
            [*program, "serve", "--port", str(cls.port)], stderr=subprocess.DEVNULL
        )
        cls.addClassCleanup(process.wait)
        cls.addClassCleanup(process.terminate)
        for _ in range(100):
            try:
                socket.create_connection(("127.0.0.1", cls.port), 1).close()
                return
            except OSError:
                time.sleep(0.1)
        raise RuntimeError("the server did not start")

    def ask(self, method, host=None, **params):
        params["_meta"] = {
            "io.modelcontextprotocol/clientCapabilities": {},
            "io.modelcontextprotocol/clientInfo": {"name": "test", "version": "1"},
            "io.modelcontextprotocol/protocolVersion": VERSION,
        }
        headers = {
            "accept": "application/json, text/event-stream",
            "content-type": "application/json",
            "mcp-protocol-version": VERSION,
            "mcp-method": method,
        }
        if "name" in params:
            headers["mcp-name"] = params["name"]
        if host:
            headers["host"] = host
        body = {"jsonrpc": "2.0", "id": 1, "method": method, "params": params}
        request = urllib.request.Request(
            f"http://127.0.0.1:{self.port}/mcp", json.dumps(body).encode(), headers
        )
        opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
        with opener.open(request, timeout=10) as reply:
            return json.load(reply)["result"]

    def call(self, tool, /, **arguments):
        result = self.ask("tools/call", name=tool, arguments=arguments)
        self.assertFalse(result["isError"], result)
        return result["content"][0]["text"]

    def test_describes_its_tools(self):
        tools = {tool["name"]: tool for tool in self.ask("tools/list")["tools"]}
        self.assertEqual(set(tools), {"search_code", "find_definition", "read_file"})
        self.assertIn("tree", tools["search_code"]["description"])
        self.assertEqual(tools["search_code"]["inputSchema"]["required"], ["query"])

    def test_answers_with_each_tool(self):
        self.assertIn("return 42", self.call("search_code", query="answer"))
        self.assertIn("a.c:1", self.call("find_definition", name="answer"))
        self.assertIn("42", self.call("read_file", path="a.c", first_line=3))

    def test_refuses_requests_that_a_website_could_send(self):
        with self.assertRaises(urllib.error.HTTPError) as refused:
            self.ask("tools/list", host="attacker.example")
        self.assertIn(refused.exception.code, (400, 403, 421))

    def test_listens_on_this_machine_only(self):
        # Linux treats all of 127.0.0.0/8 as this machine, so this tells 127.0.0.1 from 0.0.0.0.
        with self.assertRaises(ConnectionRefusedError):
            socket.create_connection(("127.0.0.2", self.port), 1)


if __name__ == "__main__":
    unittest.main()
