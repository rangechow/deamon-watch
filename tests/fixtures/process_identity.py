"""OS process identity helpers for the dw-script-v1 fixtures (Python 3.6+)."""
import ctypes
import ctypes.util
import os
import struct
import sys
import time


class InstanceMismatch(ValueError):
    pass


def _missing(pid, error):
    # procfs can hide existing processes as ENOENT. Only ESRCH from the kernel's
    # existence check confirms absence; EPERM or an existing PID is not absence.
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return None
    raise OSError("cannot read identity for pid {}: {}".format(pid, error))


def _linux_stat(pid):
    with open("/proc/{}/stat".format(pid), "rb") as f:
        stat = f.read()
    _, sep, fields = stat.rpartition(b") ")
    fields = fields.split()
    if not sep or len(fields) < 20 or not fields[19].isdigit():
        raise ValueError("invalid process stat for pid {}".format(pid))
    return fields[0] in (b"Z", b"X", b"x"), fields[19].decode("ascii")


def _linux_identity(pid):
    try:
        _, start = _linux_stat(pid)
        with open("/proc/{}/status".format(pid), "rb") as f:
            uid = next((line.split()[2] for line in f if line.startswith(b"Uid:") and len(line.split()) >= 3), None)
        zombie, after_start = _linux_stat(pid)
    except FileNotFoundError as e:
        return _missing(pid, e)
    if uid is None or start != after_start:
        raise ValueError("process changed or uid is unavailable for pid {}".format(pid))
    with open("/proc/sys/kernel/random/boot_id", encoding="ascii") as f:
        boot = f.read().strip()
    if not boot:
        raise ValueError("boot identity is unavailable")
    return int(uid), {"kind": "linux", "boot_id": boot, "start_ticks": start}, zombie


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


def _macos_identity(pid):
    libc = ctypes.CDLL(ctypes.util.find_library("c"), use_errno=True)
    libc.proc_pidinfo.argtypes = [ctypes.c_int, ctypes.c_int, ctypes.c_uint64, ctypes.c_void_p, ctypes.c_int]
    libc.proc_pidinfo.restype = ctypes.c_int
    buf = macos_bsd_info(libc, pid)
    if buf is None:
        return None
    flags, status, xstatus, actual_pid, ppid, uid = struct.unpack_from("6I", buf.raw)
    if actual_pid != pid:
        raise ValueError("wrong pid returned by proc_pidinfo")

    class Timeval(ctypes.Structure):
        _fields_ = [("sec", ctypes.c_long), ("usec", ctypes.c_int32)]

    tv = Timeval()
    size = ctypes.c_size_t(ctypes.sizeof(tv))
    mib = (ctypes.c_int * 2)(1, 21)  # CTL_KERN, KERN_BOOTTIME
    if libc.sysctl(mib, 2, ctypes.byref(tv), ctypes.byref(size), None, 0) != 0:
        raise OSError("cannot read boot time: errno {}".format(ctypes.get_errno()))
    sec, usec = struct.unpack_from("QQ", buf.raw, 120)
    return uid, {"kind": "macos", "boot_sec": str(tv.sec), "boot_usec": str(tv.usec),
                 "start_sec": str(sec), "start_usec": str(usec)}, status == 5


def identity(pid):
    if not 0 < pid <= 2147483647:
        raise ValueError("invalid pid: {}".format(pid))
    if sys.platform.startswith("linux"):
        return _linux_identity(pid)
    if sys.platform == "darwin":
        return _macos_identity(pid)
    raise OSError("unsupported platform: {}".format(sys.platform))


def read_pid(path):
    try:
        with open(path, encoding="ascii") as f:
            pid = int(f.read().strip())
    except FileNotFoundError:
        return None
    if not 0 < pid <= 2147483647:
        raise ValueError("invalid pid in {}".format(path))
    return pid


def process_entry(pid, observed):
    uid, birth, _ = observed
    return {"pid": pid, "uid": uid, "os_identity": birth}


def instance(prefix, pid, observed, members):
    birth = observed[1]
    start = birth["start_ticks"] if birth["kind"] == "linux" else "{}-{}".format(birth["start_sec"], birth["start_usec"])
    result = process_entry(pid, observed)
    result.update(instance_id="{}-{}-{}".format(prefix, pid, start), members=members)
    return result


def corrupt_birth(birth):
    wrong = birth.copy()
    field = "start_ticks" if birth["kind"] == "linux" else "start_usec"
    wrong[field] = str(int(birth[field]) ^ 1)
    return wrong


def stop_process(pid, expected, sig, timeout=2.5):
    if expected is None or pid != expected["pid"]:
        raise InstanceMismatch("pid does not match the request")
    current = identity(pid)
    if current is None:
        return
    uid, birth, zombie = current
    if uid != expected["uid"] or birth != expected["os_identity"]:
        raise InstanceMismatch("birth identity or uid does not match the request")
    if not zombie:
        try:
            os.kill(pid, sig)
        except ProcessLookupError:
            return
    deadline = time.monotonic() + timeout
    while True:
        current = identity(pid)
        if current is None or current[1] != birth:
            # PID reuse after the attempt also proves that the original exited.
            return
        if current[0] != uid:
            raise InstanceMismatch("uid changed while waiting for process exit")
        if time.monotonic() >= deadline:
            raise OSError("process exited but remains unreaped (zombie)" if current[2] else "process has not exited")
        time.sleep(0.05)
