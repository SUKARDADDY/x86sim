#!/usr/bin/env python3
"""x86Sim: an install or uninstall that has answered is on disk, so a phone stopped or killed right after it comes up
with it (host/openurl saveApps). lsd saves its database a second after a change and keeps a marker beside it until then:
the marker must be gone when `x86sim install` / `uninstall` return. A phone that lost an uninstall listed the app on, and
the next install of it failed ("Failed to install parallel placeholder for staged update").
  --crash (restarts the phone): the state a phone killed in that second was left in, an app's folders gone, lsd's old
  database and its marker: the next boot must drop the app from its list and take it again (core boot
  drop_unsaved_apps_db).
On a booted phone of yours; APP is a simulator .app that is not installed on it (it is uninstalled in the end).
    tests/cli/apps-saved.py --phone NAME [--crash] APP"""
import argparse, os, plistlib, shutil, subprocess, sys, time

ROOT = os.environ.get("X86SIM_ROOT") or os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
a = argparse.ArgumentParser()
a.add_argument("--phone", required=True)
a.add_argument("--crash", action="store_true")
a.add_argument("app")
a = a.parse_args()
DATA = os.path.join(ROOT, "var", "device-a64-" + a.phone, "data")
MARKER = os.path.join(DATA, "var/db/lsd/com.apple.LaunchServices.dirty")
BID = plistlib.load(open(os.path.join(a.app, "Info.plist"), "rb"))["CFBundleIdentifier"]
failed = 0


def x86sim(*args):
    return subprocess.run([os.path.join(ROOT, "cli/x86sim"), "--phone", a.phone, *args], stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=180)


def check(ok, what):
    global failed
    failed += not ok
    print("ok  " if ok else "FAIL", what)


def listed():
    return x86sim("get_app_container", BID).returncode == 0


def command(*args):
    r = x86sim(*args)
    unsaved = os.path.exists(MARKER)
    check(r.returncode == 0, "%s: exit %d %s" % (args[0], r.returncode, "" if r.returncode == 0 else (r.stdout + r.stderr).strip()[:300]))
    check(not unsaved, "%s: saved when it answers" % args[0])


command("install", a.app)
if a.crash:
    bundle = x86sim("get_app_container", BID).stdout.strip()
    x86sim("stop")
    container = os.path.dirname(bundle[bundle.index("/data/Containers/") + 6:])
    shutil.rmtree(os.path.join(DATA, container))
    open(MARKER, "w").close()
    x86sim("start")
    check(x86sim("wait", "home", "120").returncode == 0, "the phone starts again")
    end = time.time() + 30
    while listed() and time.time() < end:
        time.sleep(0.5)
    check(not listed(), "an app that is gone is not listed %.0f s after home" % (30 - (end - time.time())))
    command("install", a.app)
command("uninstall", BID)
check(not listed(), "not listed after the uninstall")
sys.exit(failed != 0)
