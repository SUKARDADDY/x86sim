"""x86Sim dev checks (tests/dev/*): the MCP client and the phone session they share.

A check drives x86sim mcp over stdio JSON-RPC, as an agent does. The phone is the check's own (created when missing),
booted while this process holds one of the two phone slot locks (~/scratch/phone-slot-{1,2}.lock, or $X86SIM_PHONE_SLOTS,
colon separated) and stopped before the lock is let go.
"""
import contextlib
import fcntl
import json
import os
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
import mcpclient  # noqa: E402

ROOT = mcpclient.ROOT


class Mcp(mcpclient.Mcp):
    """tests/mcpclient.py's client with the dev checks' answers: call() gives (text, error); sim_add_device and
    phones_list are not given the session's phone"""
    unscoped = ("sim_add_device", "phones_list")

    def call(self, tool, **args):
        """(text, error)"""
        r, text, _ = self.tool(tool, args)
        return text, bool(r.get("isError"))

    def data(self):
        """The last call's JSON answer: its structuredContent (a JSON tool's text may be followed by another text part, a
        note such as "x86sim: 1 waiting for a device, and this session holds ...": the joined text is not JSON)"""
        r = self.last
        if "structuredContent" in r:
            return r["structuredContent"]
        return json.loads(next(c["text"] for c in r.get("content", []) if c.get("type") == "text"))

    def must_json(self, tool, **args):
        self.must(tool, **args)
        return self.data()

    def must(self, tool, **args):
        text, err = self.call(tool, **args)
        if err:
            raise RuntimeError("%s: %s" % (tool, text.strip()[-800:]))
        return text

    def screenshot(self, path):
        """The screen as PNG into PATH (the screenshot tool's image)"""
        self.tool("screenshot", {})
        if not self.images:
            return None
        with open(path, "wb") as f:
            f.write(self.images[0])
        return path


def default_mcp():
    return mcpclient.X86SIM


@contextlib.contextmanager
def phone_slot():
    """One of the shared phone slots, held by this process (flock), waited for when both are taken"""
    slots = os.environ.get("X86SIM_PHONE_SLOTS") or ":".join(os.path.expanduser("~/scratch/phone-slot-%d.lock" % i) for i in (1, 2))
    files = [open(p, "w") for p in slots.split(":")]
    held = None
    try:
        while held is None:
            for f in files:
                try:
                    fcntl.flock(f, fcntl.LOCK_EX | fcntl.LOCK_NB)
                    held = f
                    break
                except BlockingIOError:
                    pass
            if held is None:
                time.sleep(5)
        yield held.name
    finally:
        if held is not None:
            fcntl.flock(held, fcntl.LOCK_UN)
        for f in files:
            f.close()


def phone(m, name):
    """The phones_list entry of NAME, or None"""
    return next((p for p in m.must_json("phones_list")["phones"] if p["name"] == name), None)


def ensure_phone(m, name, model):
    if phone(m, name) is None:
        m.must("sim_add_device", model=model, name=name)


def wait_home(m, timeout=1200):
    t0 = time.monotonic()
    while time.monotonic() - t0 < timeout:
        p = phone(m, m.phone) or {}
        if p.get("state") == "running" and p.get("home"):
            return time.monotonic() - t0
        time.sleep(5)
    raise RuntimeError("%s not on its home screen after %d s" % (m.phone, timeout))
