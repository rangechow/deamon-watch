#!/usr/bin/env python3
"""dw-script-v1 daemon adapter that reports a *member* process alongside the main one.

State in $DEMO_STATE: `main.pid`, `member.pid`, and `member.identity` (JSON). When
$DEMO_STATE/bogus-member exists the reported member identity is deliberately wrong, which dw
must detect (the instance becomes unknown instead of trusted).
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
MAIN = os.path.join(ST, "main.pid")
MEMBER = os.path.join(ST, "member.pid")
MIDENT = os.path.join(ST, "member.identity")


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


def read_pid(path):
    try:
        return int(open(path).read().strip())
    except Exception:
        return None


def member_entry():
    pid = read_pid(MEMBER)
    if pid is None:
        return None
    if os.path.exists(os.path.join(ST, "bogus-member")):
        # a wrong birth identity: dw must refuse to trust it
        return {"pid": pid, "uid": os.getuid(),
                "os_identity": {"kind": "macos", "boot_sec": "0", "boot_usec": "0", "start_sec": "1", "start_usec": "1"}}
    i = ident(pid)
    if not i:
        return None
    uid, osid, _ = i
    return {"pid": pid, "uid": uid, "os_identity": osid}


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
    mpid = read_pid(MAIN)
    mains = ident(mpid) if mpid else None
    inst = None
    if mains:
        uid, osid, zombie = mains
        members = [m for m in [member_entry()] if m is not None]
        inst = {"instance_id": "m-%s-%s" % (mpid, osid["start_sec"]), "pid": mpid, "uid": uid,
                "os_identity": osid, "members": members}
    if act == "inspect":
        if inst is None:
            reply(req, "success", {"liveness": "absent", "instance": None, "reason_code": "none",
                                   "reason": "no main process", "evidence": {"source": "pidfiles", "reference": ST}})
        else:
            reply(req, "success", {"liveness": "zombie" if mains[2] else "alive", "instance": inst,
                                   "reason_code": "ok", "reason": "main and members reported",
                                   "evidence": {"source": "pidfiles", "reference": ST}})
    elif act == "start":
        log = open(os.path.join(ST, "d.log"), "a")
        p = subprocess.Popen([sys.executable, "-u", "-c", "import time\nwhile True: time.sleep(0.5)"],
                             stdin=subprocess.DEVNULL, stdout=log, stderr=subprocess.STDOUT, start_new_session=True)
        open(MAIN, "w").write(str(p.pid))
        # a member that belongs to the same management scope (child of the main process)
        member = subprocess.Popen([sys.executable, "-c", "import time\nwhile True: time.sleep(0.5)"],
                                  stdin=subprocess.DEVNULL, stdout=log, stderr=subprocess.STDOUT, start_new_session=True)
        open(MEMBER, "w").write(str(member.pid))
        time.sleep(0.3)
        reply(req, "success", {"effect": "changed", "instance": inst})
    elif act in ("stop", "force_stop"):
        for path in (MEMBER, MAIN):
            pid = read_pid(path)
            if pid:
                try:
                    os.kill(pid, signal.SIGKILL)
                except OSError:
                    pass
                for _ in range(50):
                    if ident(pid) is None:
                        break
                    time.sleep(0.05)
                try:
                    os.remove(path)
                except OSError:
                    pass
        reply(req, "success", {"effect": "changed", "instance": None})
    else:
        reply(req, "unsupported", err=("unsupported", act))


main()
