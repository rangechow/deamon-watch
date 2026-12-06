#!/usr/bin/env python3
"""Example dw-script-v2 adapter for a toy background service (a sleeping python process).

Actions: inspect | start | stop | force_stop | check. Reads DW_REQUEST_FILE, prints exactly
one JSON response on stdout; logs go to stderr.
"""
import json, os, sys, time, signal, subprocess, ctypes, ctypes.util, platform, struct

HERE = os.path.dirname(os.path.abspath(__file__))
STATE = os.environ.get("DEMO_STATE_DIR", os.path.join(HERE, "..", "run"))
PIDFILE = os.path.join(STATE, "db.pid")
os.makedirs(STATE, exist_ok=True)

def log(*a):
    print(*a, file=sys.stderr, flush=True)

def identity(pid):
    """Return (uid, os_identity, zombie) or None."""
    if platform.system() == "Darwin":
        libc = ctypes.CDLL(ctypes.util.find_library("c"), use_errno=True)
        class TV(ctypes.Structure):
            _fields_ = [("sec", ctypes.c_long), ("usec", ctypes.c_int32)]
        tv = TV(); sz = ctypes.c_size_t(ctypes.sizeof(tv))
        mib = (ctypes.c_int * 2)(1, 21)  # CTL_KERN, KERN_BOOTTIME
        libc.sysctl(mib, 2, ctypes.byref(tv), ctypes.byref(sz), None, 0)
        buf = ctypes.create_string_buffer(136)
        n = libc.proc_pidinfo(pid, 3, 0, buf, 136)  # PROC_PIDTBSDINFO
        if n != 136:
            return None
        # proc_bsdinfo: flags,status,xstatus,pid,ppid,uid,gid,ruid,rgid,svuid,svgid (11 x u32)
        f = struct.unpack_from("11I", buf.raw, 0)
        status, uid = f[1], f[5]
        start_sec, start_usec = struct.unpack_from("QQ", buf.raw, 120)
        return uid, {"kind": "macos", "boot_sec": str(tv.sec), "boot_usec": str(tv.usec),
                     "start_sec": str(start_sec), "start_usec": str(start_usec)}, status == 5
    try:
        st = open(f"/proc/{pid}/stat").read()
    except OSError:
        return None
    rest = st[st.rfind(")") + 2:].split()
    boot = open("/proc/sys/kernel/random/boot_id").read().strip()
    uid = int([l for l in open(f"/proc/{pid}/status") if l.startswith("Uid:")][0].split()[2])
    return uid, {"kind": "linux", "boot_id": boot, "start_ticks": rest[19]}, rest[0] == "Z"

def reply(code, message, pid=None):
    print(json.dumps({"ret_code": code, "message": message, "pid": pid}))


def current_pid():
    try:
        with open(PIDFILE) as f:
            pid = int(f.read().strip())
        if pid <= 0:
            raise ValueError("invalid pid file")
        os.kill(pid, 0)
        return pid
    except (FileNotFoundError, ProcessLookupError):
        # This toy service guarantees the PID file exists throughout its lifetime.
        return None


def main():
    with open(os.environ["DW_REQUEST_FILE"]) as f:
        req = json.load(f)
    act = req["action"]
    try:
        pid = current_pid()
    except (OSError, ValueError) as e:
        return reply(2, str(e))
    if act == "inspect":
        return reply(0 if pid else 1, "running" if pid else "stopped", pid)
    if act == "start":
        if pid:
            return reply(1, "already running", pid)
        log("starting toy db")
        with open(os.path.join(STATE, "db.log"), "a") as logf:
            child = subprocess.Popen(
                [sys.executable, "-u", "-c",
                 "import time\nwhile True:\n print('db tick', time.time(), flush=True); time.sleep(1)"],
                stdin=subprocess.DEVNULL, stdout=logf, stderr=logf, start_new_session=True)
        with open(PIDFILE, "w") as f:
            f.write(str(child.pid))
        return reply(0, "started", child.pid)
    if act in ("stop", "force_stop"):
        if pid is None:
            return reply(0, "already stopped")
        expected = req["expected_instance"]
        actual = identity(pid)
        if (not expected or pid != expected["pid"] or not actual
                or actual[0] != expected["uid"] or actual[1] != expected["os_identity"]):
            return reply(1, "instance changed; refusing to stop", pid)
        os.kill(pid, signal.SIGKILL if act == "force_stop" else signal.SIGTERM)
        for _ in range(50):
            if identity(pid) is None:
                break
            time.sleep(0.05)
        else:
            return reply(2, "process has not exited", pid)
        try:
            os.remove(PIDFILE)
        except FileNotFoundError:
            pass
        return reply(0, "stopped")
    if act == "check":
        expected = req["expected_instance"]
        if pid is None or pid != expected["pid"]:
            return reply(2, "expected process unavailable")
        hung = os.path.exists(os.path.join(STATE, "db.hung"))
        return reply(1 if hung else 0, "hang flag file" if hung else "progressing", pid)
    return reply(1, "unsupported action: " + act)


main()
