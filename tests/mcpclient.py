"""x86Sim tests: the client of x86sim mcp (JSON-RPC over stdio, as an agent drives it) that tests/ax, tests/dev and
tests/corpus share. Every call goes to the check's log: the tool, its arguments, the seconds it took and the answer's
text (and the size of each image in it)."""
import base64
import json
import os
import select
import subprocess
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
X86SIM = os.path.join(ROOT, "tools/launcher/target/release/x86sim")


class Mcp:
    """x86sim mcp at PATH. phone: the phone every call names unless it names its own (None: each call names its own,
    and the tools in .unscoped never get it); env: the server's environment; timeout: the seconds an answer may take,
    past which the server is killed and the call raises TimeoutError (None: no limit)"""
    unscoped = ()

    def __init__(self, path, phone, log, env=None, timeout=None):
        self.p = subprocess.Popen([path, "mcp"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, bufsize=1, env=env)
        self.phone, self.log, self.n, self.timeout = phone, log, 0, timeout
        self.last, self.images = {}, []
        self.init = self.rpc("initialize", {"protocolVersion": "2025-06-18", "capabilities": {},
                                            "clientInfo": {"name": "x86sim-tests", "version": "1"}}).get("result", {})

    def rpc(self, method, params):
        self.n += 1
        self.p.stdin.write(json.dumps({"jsonrpc": "2.0", "id": self.n, "method": method, "params": params}) + "\n")
        end = self.timeout and time.monotonic() + self.timeout
        while True:
            if end:
                left = end - time.monotonic()
                if left <= 0 or not select.select([self.p.stdout], [], [], left)[0]:
                    self.p.kill()
                    raise TimeoutError("%s: no answer in %d s" % (params.get("name", method), self.timeout))
            line = self.p.stdout.readline()
            if not line:
                raise RuntimeError("x86sim mcp exited")
            m = json.loads(line)
            if m.get("id") == self.n:
                return m

    def tool(self, tool, args):
        """(the tools/call result, its text, seconds); the result is kept in .last, its images (decoded) in .images"""
        if self.phone is not None and tool not in self.unscoped:
            args.setdefault("phone", self.phone)
        t0 = time.monotonic()
        r = self.rpc("tools/call", {"name": tool, "arguments": args})["result"]
        dt = time.monotonic() - t0
        text = "\n".join(c.get("text", "") for c in r.get("content", []) if c.get("type") == "text")
        self.last, self.images = r, [base64.b64decode(c["data"]) for c in r.get("content", []) if c.get("type") == "image"]
        self.log.write("### %s %s (%.2f s)\n%s%s\n\n" % (tool, json.dumps(args), dt, text, "".join(" [image %d bytes]" % len(i) for i in self.images)))
        self.log.flush()
        return r, text, dt

    def call(self, tool, **args):
        """(text, structured, error, seconds)"""
        r, text, dt = self.tool(tool, args)
        return text, r.get("structuredContent"), bool(r.get("isError")), dt

    def ok(self, tool, **args):
        """(text, structured) of an answer that is not an error (else RuntimeError)"""
        text, st, err, _ = self.call(tool, **args)
        if err:
            raise RuntimeError("%s: %s" % (tool, text))
        return text, st

    def snap(self, **kw):
        """the snapshot as JSON, and the seconds it took"""
        text, st, err, dt = self.call("snapshot", json=True, **kw)
        if err:
            raise RuntimeError("snapshot: " + text)
        return st, dt

    def close(self):
        self.p.stdin.close()
        self.p.wait(10)
