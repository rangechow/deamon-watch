#!/usr/bin/env python3
"""A dw-script-v1 daemon adapter used by the end-to-end tests.

The toy service appends "tick" to d.log. State lives in $DEMO_STATE (pid file + optional
"hung" flag that makes the check verdict fail).
"""
import json
import os
import signal
import subprocess
import sys

sys.dont_write_bytecode = True
from process_identity import InstanceMismatch, identity, instance, read_pid, stop_process

ST = os.environ["DEMO_STATE"]
PIDF = os.path.join(ST, "d.pid")


def reply(req, result, data=None, err=None):
    out = {"protocol": "dw-script-v1"}
    for k in ("invocation_id", "project_id", "service_id", "service_uid", "action"):
        out[k] = req[k]
    out["action_result"] = result
    out["data"] = data
    out["error"] = None if result == "success" else {"code": err[0], "message": err[1]}
    print(json.dumps(out))


def handle(req):
    act = req["action"]
    pid = read_pid(PIDF)
    observed = identity(pid) if pid is not None else None
    live = instance("d", pid, observed, []) if observed is not None else None
    expected = req["expected_instance"]
    if act == "inspect":
        data = {"liveness": "absent", "instance": None, "reason_code": "none",
                "reason": "pid file missing or process gone", "evidence": {"source": "pidfile", "reference": PIDF}}
        if observed is not None:
            data.update(liveness="zombie" if observed[2] else "alive", instance=live,
                        reason_code="ok", reason="pid file process verified")
        reply(req, "success", data)
    elif act == "start":
        if observed is not None:
            raise InstanceMismatch("existing instance has not been reaped")
        with open(os.path.join(ST, "d.log"), "a") as log:
            child = subprocess.Popen(
                [sys.executable, "-u", "-c", "import time\nwhile True:\n  print('tick', flush=True); time.sleep(0.5)"],
                stdin=subprocess.DEVNULL, stdout=log, stderr=subprocess.STDOUT, start_new_session=True)
        try:
            current = identity(child.pid)
            if current is None or current[2]:
                raise OSError("new process is not running")
            with open(PIDF, "w", encoding="ascii") as f:
                f.write(str(child.pid))
        except (OSError, ValueError):
            child.kill()
            child.wait()
            raise
        reply(req, "success", {"effect": "changed", "instance": instance("d", child.pid, current, [])})
    elif act in ("stop", "force_stop"):
        if expected is None or (pid is None and identity(expected["pid"]) is not None):
            raise InstanceMismatch("target is not recorded in the pid file")
        if pid is not None:
            stop_process(pid, expected, signal.SIGKILL)
            if read_pid(PIDF) == pid:
                os.remove(PIDF)
        reply(req, "success", {"effect": "changed", "instance": None})
    elif act == "check":
        if expected is None or observed is None or observed[2] or any(live[k] != expected[k] for k in ("pid", "uid", "os_identity")):
            raise InstanceMismatch("expected process unavailable")
        verdict = "fail" if os.path.exists(os.path.join(ST, "hung")) else "pass"
        reply(req, "success", {"verdict": verdict, "instance_id": expected["instance_id"],
                               "os_identity": expected["os_identity"], "reason_code": "flag",
                               "reason": "hung flag file" if verdict == "fail" else "progressing",
                               "evidence": {"source": "flag", "reference": "hung"}})
    else:
        reply(req, "unsupported", err=("unsupported", act))


def main():
    with open(os.environ["DW_REQUEST_FILE"], encoding="utf-8") as f:
        req = json.load(f)
    try:
        handle(req)
    except InstanceMismatch as e:
        reply(req, "precondition_failed", err=("instance_mismatch", str(e)))
    except (OSError, ValueError) as e:
        reply(req, "unknown", err=("observation_failed", str(e)))


if __name__ == "__main__":
    main()
