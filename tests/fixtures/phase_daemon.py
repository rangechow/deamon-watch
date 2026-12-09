#!/usr/bin/env python3
"""A `dw-script-v2` daemon adapter for the phase-ordering end-to-end tests.

Every invocation appends `<service> <event> <epoch_ms>` to $PHASE_LOG so a test can prove
ordering and concurrency from the timestamps alone.

* `start`   : `begin`, sleep $START_DELAY_MS, then either fail ($FAIL_SVC matches) or spawn a
              detached sleeper, record its pid and write `end`.
* `inspect` : ret_code 0 with the pid while the recorded process is alive, 1 when it is gone.
* `stop`    : `begin`, signal the instance, wait, remove the pid file, `end`.
"""
import json
import os
import signal
import subprocess
import sys
import time

sys.dont_write_bytecode = True
from process_identity import identity

ACTION = sys.argv[1]
SVC = sys.argv[2]
LOG = os.environ["PHASE_LOG"]
STATE = os.environ["PHASE_STATE"]
PIDF = os.path.join(STATE, SVC + ".pid")
DELAY = int(os.environ.get("START_DELAY_MS", "0")) / 1000.0
FAIL = os.environ.get("FAIL_SVC", "")


def mark(event):
    with open(LOG, "a", encoding="utf-8") as f:
        f.write("%s %s %d\n" % (SVC, event, int(time.time() * 1000)))
        f.flush()


def reply(ret_code, message, pid=None):
    print(json.dumps({"ret_code": ret_code, "message": message, "pid": pid}))


def live_pid():
    try:
        with open(PIDF, encoding="ascii") as f:
            pid = int(f.read().strip())
    except (OSError, ValueError):
        return None
    try:
        with open(PIDF + ".identity", encoding="ascii") as f:
            birth = json.load(f)
        actual = identity(pid)
        if actual is None or actual[1] != birth:
            return None
    except (OSError, ValueError):
        return None
    return pid


if ACTION == "inspect":
    pid = live_pid()
    if pid is None:
        reply(1, "not running", None)
    else:
        reply(0, "running", pid)

elif ACTION == "start":
    if live_pid() is not None:
        reply(1, "already running")
        sys.exit(0)
    mark("begin")
    time.sleep(DELAY)
    if FAIL == SVC:
        mark("end")
        reply(1, "configured to fail")
        sys.exit(0)
    with open(os.path.join(STATE, SVC + ".out"), "a") as out:
        child = subprocess.Popen(
            [sys.executable, "-u", "-c", "import time\nwhile True: time.sleep(3600)  # phase-sleeper"],
            stdin=subprocess.DEVNULL, stdout=out, stderr=subprocess.STDOUT, start_new_session=True)
    actual = identity(child.pid)
    if actual is None:
        raise RuntimeError("spawned process disappeared")
    with open(PIDF + ".identity", "w", encoding="ascii") as f:
        json.dump(actual[1], f)
    with open(PIDF, "w", encoding="ascii") as f:
        f.write(str(child.pid))
    mark("end")
    reply(0, "started", child.pid)

elif ACTION == "stop":
    mark("begin")
    pid = live_pid()
    if pid is not None:
        try:
            os.kill(pid, signal.SIGTERM)
        except OSError:
            pass
        for _ in range(100):
            if live_pid() is None:
                break
            time.sleep(0.02)
        if live_pid() is not None:
            try:
                os.kill(pid, signal.SIGKILL)
            except OSError:
                pass
    try:
        os.remove(PIDF)
    except OSError:
        pass
    mark("end")
    reply(0, "stopped", None)

else:
    reply(2, "unknown action")
