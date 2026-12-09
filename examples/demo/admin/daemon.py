#!/usr/bin/env python3
"""Example dw-script-v2 adapter for a toy background service.

Reads DW_REQUEST_FILE and prints one JSON response to stdout. The demo owns its
private state directory; do not share it with other services or other dw roots.
"""
import ctypes
import ctypes.util
import json
import os
import signal
import struct
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
STATE = os.environ.get("DEMO_STATE_DIR", os.path.join(HERE, "..", "run"))
PIDFILE = os.path.join(STATE, "db.pid")
IDENTITYFILE = os.path.join(STATE, "db.identity.json")


class InstanceMismatch(ValueError):
    pass


def missing_process(pid, error):
    # procfs may return ENOENT for a PID hidden by its mount policy. Probe only
    # to distinguish absence (ESRCH); kill(0) is never proof of identity or liveness.
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return None
    raise OSError("cannot read identity for pid {}: {}".format(pid, error))


def linux_stat(pid):
    with open("/proc/{}/stat".format(pid), "rb") as f:
        _, sep, fields = f.read().rpartition(b") ")
    fields = fields.split()
    if not sep or len(fields) < 20 or not fields[19].isdigit():
        raise ValueError("invalid process stat for pid {}".format(pid))
    return fields[19].decode("ascii"), fields[0] in (b"Z", b"X", b"x")


def macos_bsd_info(libc, pid):
    """Use KERN_PROC_PID when libproc omits an unreaped zombie (64-bit Darwin ABI)."""
    buf = ctypes.create_string_buffer(136)
    ctypes.set_errno(0)
    if libc.proc_pidinfo(pid, 3, 0, buf, len(buf)) == len(buf):
        return buf
    if ctypes.sizeof(ctypes.c_void_p) != 8:
        raise OSError("unsupported Darwin process ABI")
    raw = ctypes.create_string_buffer(648)
    size = ctypes.c_size_t(len(raw))
    mib = (ctypes.c_int * 4)(1, 14, 1, pid)  # CTL_KERN, KERN_PROC, KERN_PROC_PID
    if libc.sysctl(mib, 4, raw, ctypes.byref(size), None, 0) != 0:
        raise OSError("KERN_PROC_PID failed: errno {}".format(ctypes.get_errno()))
    if size.value == 0:
        return None
    if size.value != 648 or struct.unpack_from("i", raw.raw, 40)[0] != pid:
        raise ValueError("unexpected Darwin process record")
    # Offsets of kinfo_proc fields from the macOS SDK; never infer identity from kill(0).
    sec, usec = struct.unpack_from("qi", raw.raw, 0)
    status = raw.raw[36]
    uid = struct.unpack_from("I", raw.raw, 420)[0]
    struct.pack_into("6I", buf, 0, 0, status, 0, pid, 0, uid)
    struct.pack_into("QQ", buf, 120, sec, usec)
    return buf


def identity(pid):
    """Return (effective UID, OS birth identity, zombie), or None if gone."""
    if sys.platform == "darwin":
        libc = ctypes.CDLL(ctypes.util.find_library("c"), use_errno=True)
        libc.proc_pidinfo.argtypes = [ctypes.c_int, ctypes.c_int, ctypes.c_uint64, ctypes.c_void_p, ctypes.c_int]
        libc.proc_pidinfo.restype = ctypes.c_int
        buf = macos_bsd_info(libc, pid)
        if buf is None:
            return None
        info = struct.unpack_from("6I", buf.raw)
        if info[3] != pid:
            raise ValueError("wrong pid returned by proc_pidinfo")

        class Timeval(ctypes.Structure):
            _fields_ = [("sec", ctypes.c_long), ("usec", ctypes.c_int32)]

        tv = Timeval()
        size = ctypes.c_size_t(ctypes.sizeof(tv))
        mib = (ctypes.c_int * 2)(1, 21)  # CTL_KERN, KERN_BOOTTIME
        if libc.sysctl(mib, 2, ctypes.byref(tv), ctypes.byref(size), None, 0) != 0:
            raise OSError("cannot read boot time: errno {}".format(ctypes.get_errno()))
        sec, usec = struct.unpack_from("QQ", buf.raw, 120)
        return info[5], {"kind": "macos", "boot_sec": str(tv.sec), "boot_usec": str(tv.usec),
                         "start_sec": str(sec), "start_usec": str(usec)}, info[1] == 5
    if not sys.platform.startswith("linux"):
        raise OSError("unsupported platform: {}".format(sys.platform))
    try:
        start, _ = linux_stat(pid)
        with open("/proc/{}/status".format(pid), "rb") as f:
            uid = next((line.split()[2] for line in f if line.startswith(b"Uid:") and len(line.split()) >= 3), None)
        after_start, zombie = linux_stat(pid)
    except FileNotFoundError as e:
        return missing_process(pid, e)
    if start != after_start or uid is None:
        raise ValueError("process changed or uid is unavailable for pid {}".format(pid))
    with open("/proc/sys/kernel/random/boot_id", encoding="ascii") as f:
        boot = f.read().strip()
    if not boot:
        raise ValueError("boot identity is unavailable")
    return int(uid), {"kind": "linux", "boot_id": boot, "start_ticks": start}, zombie


def reply(code, message, pid=None):
    print(json.dumps({"ret_code": code, "message": message, "pid": pid}))


def validate_pid(pid):
    if type(pid) is not int or not 0 < pid <= 2147483647:
        raise ValueError("invalid pid record")
    return pid


def read_pid():
    try:
        with open(PIDFILE, encoding="ascii") as f:
            return validate_pid(int(f.read().strip()))
    except FileNotFoundError:
        return None


def read_record():
    try:
        with open(IDENTITYFILE, encoding="ascii") as f:
            record = json.load(f)
    except FileNotFoundError:
        return None
    if not isinstance(record, dict) or set(record) != {"pid", "uid", "os_identity"}:
        raise ValueError("invalid birth identity record")
    validate_pid(record["pid"])
    if type(record["uid"]) is not int or record["uid"] < 0:
        raise ValueError("invalid uid in birth identity record")
    birth = record["os_identity"]
    if not isinstance(birth, dict):
        raise ValueError("invalid OS birth identity record")
    fields = ("kind", "boot_id", "start_ticks") if birth.get("kind") == "linux" else (
        "kind", "boot_sec", "boot_usec", "start_sec", "start_usec")
    if birth.get("kind") not in ("linux", "macos") or set(birth) != set(fields) or not all(
            isinstance(value, str) and value for value in birth.values()):
        raise ValueError("invalid OS birth identity record")
    numbers = fields[2:] if birth["kind"] == "linux" else fields[1:]
    if not all(birth[field].isdigit() for field in numbers):
        raise ValueError("invalid clock values in birth identity record")
    return record


def current():
    record = read_record()
    pid = read_pid()
    if record is None:
        # A PID left by an older demo is not enough to claim ownership or send
        # a signal. An operator can stop that instance with the old adapter.
        if pid is not None and identity(pid) is not None:
            raise ValueError("PID exists without a recorded birth identity; verify it before migrating the demo")
        return None, None
    if pid is not None and pid != record["pid"]:
        raise ValueError("PID and birth identity records disagree")
    actual = identity(record["pid"])
    if actual is None or actual[1] != record["os_identity"]:
        # The recorded instance is gone, even if its numeric PID was reused.
        return record, None
    if actual[0] != record["uid"]:
        raise ValueError("recorded instance UID changed")
    return record, actual


def atomic_text(path, text):
    tmp = None
    try:
        with tempfile.NamedTemporaryFile(mode="w", encoding="ascii", dir=STATE, delete=False) as f:
            tmp = f.name
            f.write(text)
        os.replace(tmp, path)
    finally:
        if tmp is not None and os.path.exists(tmp):
            os.unlink(tmp)


def stop(record, actual, expected, force):
    if expected is None or (record is not None and any(record[k] != expected[k] for k in record)):
        raise InstanceMismatch("instance changed; refusing to stop")
    if record is None:
        target = identity(expected["pid"])
        if target is not None and target[1] == expected["os_identity"]:
            raise ValueError("expected instance still exists without a birth identity record")
        return reply(0, "already stopped")
    pid = record["pid"]
    if actual is not None and not actual[2]:
        # Re-read immediately before signaling as the earlier observation may be stale.
        if current() != (record, actual):
            raise InstanceMismatch("instance changed before signaling; refusing to stop")
        try:
            os.kill(pid, signal.SIGKILL if force else signal.SIGTERM)
        except ProcessLookupError:
            pass  # verify the postcondition below
    deadline = time.monotonic() + 2.5
    while True:
        actual = identity(pid)
        if actual is None or actual[1] != record["os_identity"]:
            break
        if actual[0] != record["uid"]:
            raise InstanceMismatch("instance UID changed while waiting for exit")
        if time.monotonic() >= deadline:
            return reply(2, "process exited but remains unreaped (zombie)" if actual[2] else "process has not exited", pid)
        time.sleep(0.05)
    # Do not erase another instance's registry entry after a replacement.
    if current() != (record, None):
        raise InstanceMismatch("recorded instance changed while waiting for exit")
    if read_pid() == pid:
        os.unlink(PIDFILE)
    os.unlink(IDENTITYFILE)
    reply(0, "stopped")


def handle(req):
    act = req["action"]
    record, actual = current()
    pid = record["pid"] if record is not None else None
    if act == "inspect":
        if actual is None:
            return reply(1, "stopped")
        return reply(0, "zombie: awaiting reaping" if actual[2] else "running", pid)
    if act == "start":
        if actual is not None:
            return reply(1, "already present; a zombie must be reaped before restarting", pid)
        print("starting toy db", file=sys.stderr, flush=True)
        os.makedirs(STATE, exist_ok=True)
        with open(os.path.join(STATE, "db.log"), "a") as log:
            child = subprocess.Popen(
                [sys.executable, "-u", "-c",
                 "import time\nwhile True:\n print('db tick', time.time(), flush=True); time.sleep(1)"],
                stdin=subprocess.DEVNULL, stdout=log, stderr=log, start_new_session=True)
        try:
            launched = identity(child.pid)
            if launched is None or launched[2]:
                raise OSError("new process is not running")
            new_record = {"pid": child.pid, "uid": launched[0], "os_identity": launched[1]}
            # Publish the authoritative record first so a crash cannot leave a
            # live process represented only by a numeric PID.
            if read_pid() is not None:
                os.unlink(PIDFILE)
            atomic_text(IDENTITYFILE, json.dumps(new_record) + "\n")
            atomic_text(PIDFILE, str(child.pid) + "\n")
        except (OSError, ValueError):
            child.kill()
            child.wait()
            raise
        return reply(0, "started", child.pid)
    if act in ("stop", "force_stop"):
        return stop(record, actual, req["expected_instance"], act == "force_stop")
    if act == "check":
        expected = req["expected_instance"]
        if expected is None or actual is None or actual[2] or any(record[k] != expected[k] for k in record):
            return reply(2, "expected process unavailable")
        hung = os.path.exists(os.path.join(STATE, "db.hung"))
        return reply(1 if hung else 0, "hang flag file" if hung else "progressing", pid)
    return reply(1, "unsupported action: " + act)


def main():
    with open(os.environ["DW_REQUEST_FILE"], encoding="utf-8") as f:
        req = json.load(f)
    try:
        handle(req)
    except InstanceMismatch as e:
        reply(1, str(e))
    except (OSError, ValueError) as e:
        reply(2, str(e))


if __name__ == "__main__":
    main()
