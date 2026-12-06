#!/usr/bin/env python3
"""A complete dw-script-v1 daemon adapter used by the end-to-end tests.

The toy service appends "tick" to d.log. State lives in $DEMO_STATE (pid file + optional
"hung" flag that makes the check verdict fail).
"""
import ctypes
import ctypes.util
import json
import os
import signal
import struct
import subprocess
import sys
import time

ST = os.environ["DEMO_STATE"]
PIDF = os.path.join(ST, "d.pid")


def ident(pid):
    pid = int(pid)
    libc = ctypes.CDLL(ctypes.util.find_library("c"), use_errno=True)
    class TV(ctypes.Structure):
        _fields_ = [("sec", ctypes.c_long), ("usec", ctypes.c_int32)]
    tv = TV()
    sz = ctypes.c_size_t(ctypes.sizeof(tv))
    libc.sysctl.restype = ctypes.c_int
    libc.sysctl((ctypes.c_int * 2)(1, 21), 2, ctypes.byref(tv), ctypes.byref(sz), None, 0)
    libc.proc_pidinfo.restype = ctypes.c_int
    libc.proc_pidinfo.argtypes = [ctypes.c_int, ctypes.c_int, ctypes.c_uint64, ctypes.c_void_p, ctypes.c_int]
    buf = ctypes.create_string_buffer(136)
    if libc.proc_pidinfo(pid, 3, 0, buf, 136) != 136:
        return None
    f = struct.unpack_from("11I", buf.raw, 0)
    s = struct.unpack_from("QQ", buf.raw, 120)
    return f[5], {"kind": "macos", "boot_sec": str(tv.sec), "boot_usec": str(tv.usec),
                  "start_sec": str(s[0]), "start_usec": str(s[1])}, f[1] == 5


def inst(pid):
    i = ident(pid)
    if not i:
        return None, False
    uid, osid, zombie = i
    return {"instance_id": "d-%d-%s" % (pid, osid["start_sec"]), "pid": pid, "uid": uid,
            "os_identity": osid, "members": []}, zombie


def current():
    try:
        pid = int(open(PIDF).read().strip())
    except Exception:
        return None, False
    return inst(pid)


def reply(req, result, data=None, err=None):
    out = {"protocol": "dw-script-v1"}
    for k in ("invocation_id", "project_id", "service_id", "service_uid", "action"):
        out[k] = req[k]
    out["action_result"] = result
    out["data"] = data
    out["error"] = None if result == "success" else {"code": err[0], "message": err[1]}
    print(json.dumps(out))


def main():
    req = json.load(open(os.environ["DW_REQUEST_FILE"]))
    act = req["action"]
    cur = current()  # (instance | None, zombie)
    # `start` must not treat the pre-start state as a precondition
    live, zombie = (None, False) if act == "start" and cur[0] is None else cur
    if act == "inspect":
        if live is None:
            reply(req, "success", {"liveness": "absent", "instance": None, "reason_code": "none",
                                   "reason": "pid file missing or process gone",
                                   "evidence": {"source": "pidfile", "reference": PIDF}})
        else:
            reply(req, "success", {"liveness": "zombie" if zombie else "alive", "instance": live,
                                   "reason_code": "ok", "reason": "pid file process verified",
                                   "evidence": {"source": "pidfile", "reference": PIDF}})
    elif act == "start":
        if cur[0] is not None:
            return reply(req, "precondition_failed", err=("instance_mismatch", "already running"))
        log = open(os.path.join(ST, "d.log"), "a")
        p = subprocess.Popen(
            [sys.executable, "-u", "-c", "import time\nwhile True:\n  print('tick', flush=True); time.sleep(0.5)"],
            stdin=subprocess.DEVNULL, stdout=log, stderr=subprocess.STDOUT, start_new_session=True)
        open(PIDF, "w").write(str(p.pid))
        time.sleep(0.2)
        reply(req, "success", {"effect": "changed", "instance": inst(p.pid)[0]})
    elif act in ("stop", "force_stop"):
        pid = int(open(PIDF).read().strip())
        os.kill(pid, signal.SIGKILL)
        for _ in range(50):
            if ident(pid) is None:
                break
            time.sleep(0.05)
        try:
            os.remove(PIDF)
        except OSError:
            pass
        reply(req, "success", {"effect": "changed", "instance": None})
    elif act == "check":
        exp = req["expected_instance"]
        verdict = "fail" if os.path.exists(os.path.join(ST, "hung")) else "pass"
        reply(req, "success", {"verdict": verdict, "instance_id": exp["instance_id"],
                               "os_identity": exp["os_identity"], "reason_code": "flag",
                               "reason": "hung flag file" if verdict == "fail" else "progressing",
                               "evidence": {"source": "flag", "reference": "hung"}})
    else:
        reply(req, "unsupported", err=("unsupported", act))


main()
