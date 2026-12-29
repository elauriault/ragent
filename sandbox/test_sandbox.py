"""Runs programs through the real server and Docker, to check that the sandbox holds."""

import json
import os
import subprocess
import tempfile
import unittest
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SERVER = ROOT / "target" / "debug" / "python_sandbox"


def run_python(code, *arguments):
    """Starts a server, calls its tool once, and returns the text of the result."""
    client = {"name": "test", "version": "0"}
    start = {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": client}
    call = {"name": "run_python", "arguments": {"code": code}}
    with subprocess.Popen(
        [SERVER, *arguments],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        text=True,
    ) as server:

        def send(**message):
            server.stdin.write(json.dumps({"jsonrpc": "2.0", **message}) + "\n")
            server.stdin.flush()

        send(id=1, method="initialize", params=start)
        server.stdout.readline()
        send(method="notifications/initialized")
        send(id=2, method="tools/call", params=call)
        reply = json.loads(server.stdout.readline())
        server.stdin.close()
    return reply["result"]["content"][0]["text"]


class SandboxTest(unittest.TestCase):
    def test_has_the_promised_libraries(self):
        code = "import docx, openpyxl, pandas, PIL, pptx, pypdf, sympy; print(2**10)"
        self.assertEqual(run_python(code), "1024\n")

    def test_shows_the_error_of_a_failed_program(self):
        output = run_python("print('before')\n1/0")
        self.assertTrue(output.startswith("before\n"), output)
        self.assertIn("ZeroDivisionError", output)
        self.assertIn("exit status: 1", output)

    def test_has_no_network(self):
        code = "import socket; print(socket.if_nameindex())\nsocket.create_connection(('1.1.1.1', 53), 5)"
        output = run_python(code)
        self.assertIn("[(1, 'lo')]", output)
        self.assertIn("Network is unreachable", output)

    def test_can_only_write_temporary_files(self):
        code = """
import os
print(os.getuid())
open('/tmp/a', 'w').write('x')
for path in ('/a', '/usr/a', '/dev/shm/../a'):
    try:
        open(path, 'w')
        print('wrote', path)
    except OSError:
        pass
"""
        self.assertEqual(run_python(code), "65534\n")

    def test_can_read_but_not_change_the_given_folder(self):
        code = """
import os, pandas
print(os.listdir())
print(pandas.read_excel('sales.xlsx')['amount'].sum())
open('new', 'w')
"""
        make = "import pandas, sys; pandas.DataFrame({'amount': [2, 3]}).to_excel('/tmp/a.xlsx'); print(open('/tmp/a.xlsx', 'rb').read().hex())"
        workbook = bytes.fromhex(run_python(make))
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder, "sales.xlsx")
            path.write_bytes(workbook)
            path.chmod(0o600)
            output = run_python(code, folder)
            self.assertEqual(os.listdir(folder), ["sales.xlsx"])
        self.assertTrue(output.startswith("['sales.xlsx']\n5\n"), output)
        self.assertIn("Read-only file system", output)

    def test_keeps_nothing_between_runs(self):
        run_python("open('/tmp/kept', 'w')")
        code = "import os; print(os.listdir('/tmp'))"
        self.assertEqual(run_python(code), "[]\n")

    def test_limits_memory_and_processes(self):
        codes = [
            "x = bytearray(2 * 1024**3)",
            "import os\nwhile True: os.fork()",
        ]
        with ThreadPoolExecutor() as pool:
            greedy, forking = pool.map(run_python, codes)
        self.assertIn("too much memory", greedy)
        self.assertRegex(forking, "Resource temporarily unavailable|more than")

    def test_stops_programs_that_resist(self):
        codes = [
            "import signal, time\nsignal.signal(signal.SIGTERM, signal.SIG_IGN)\nprint('on')\ntime.sleep(300)",
            # Leaves a process behind that holds the output open.
            "import os, time\nif os.fork() == 0:\n    os.setsid()\n    time.sleep(300)",
        ]
        with ThreadPoolExecutor() as pool:
            stubborn, orphan = pool.map(run_python, codes)
        self.assertTrue(stubborn.startswith("on\n"), stubborn)
        self.assertIn("more than 60 seconds", stubborn)
        self.assertEqual(orphan, "[the program printed nothing]")

    @classmethod
    def tearDownClass(cls):
        names = ["docker", "ps", "--all", "--quiet", "--filter", "name=ragent-python-"]
        left = subprocess.run(names, capture_output=True, text=True).stdout
        assert not left, f"containers left behind: {left}"


if __name__ == "__main__":
    unittest.main()
