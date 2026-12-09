#!/usr/bin/env python3
"""dw-script-v1 daemon fixture with a declared member alongside the main process.

When $DEMO_STATE/bogus-member exists, the adapter reports a deliberately altered
birth identity; dw must detect the conflict without signaling that member.
"""
import json
import os
import signal
import subprocess
import sys

sys.dont_write_bytecode = True
from process_identity import InstanceMismatch, corrupt_birth, identity, instance, process_entry, read_pid, stop_process

ST = os.environ["DEMO_STATE"]
MAIN = os.path.join(ST, "main.pid")
MEMBER = os.path.join(ST, "member.pid")


def observe(path):
    pid = read_pid(path)
    return pid, identity(pid) if pid is not None else None


def reply(req, result, data=None, err=None):
    out = {"protocol": "dw-script-v1"}
    for k in ("invocation_id", "project_id", "service_id", "service_uid", "action"):
        out[k] = req[k]
    out["action_result"] = result
    out["data"] = data
    out["error"] = None if result == "success" else {"code": err[0], "message": err[1]}
    print(json.dumps(out))


def start_processes():
    children = []
    try:
        with open(os.path.join(ST, "d.log"), "a") as log:
            for _ in range(2):
                children.append(subprocess.Popen(
                    [sys.executable, "-u", "-c", "import time\nwhile True: time.sleep(0.5)"],
                    stdin=subprocess.DEVNULL, stdout=log, stderr=subprocess.STDOUT, start_new_session=True))
        main, member = children
        observed = [identity(child.pid) for child in children]
        if any(item is None or item[2] for item in observed):
            raise OSError("new processes are not running")
        for path, child in ((MEMBER, member), (MAIN, main)):
            with open(path, "w", encoding="ascii") as f:
                f.write(str(child.pid))
        return instance("m", main.pid, observed[0], [process_entry(member.pid, observed[1])])
    except (OSError, ValueError):
        for child in children:
            child.kill()
        for child in children:
            child.wait()
        raise


def handle(req):
    act = req["action"]
    mpid, main = observe(MAIN)
    cpid, member = observe(MEMBER)
    if act == "inspect":
        data = {"liveness": "absent", "instance": None, "reason_code": "none",
                "reason": "no main process", "evidence": {"source": "pidfiles", "reference": ST}}
        if main is not None:
            members = []
            if member is not None:
                entry = process_entry(cpid, member)
                if os.path.exists(os.path.join(ST, "bogus-member")):
                    entry["os_identity"] = corrupt_birth(entry["os_identity"])
                members.append(entry)
            data.update(liveness="zombie" if main[2] or (member is not None and member[2]) else "alive",
                        instance=instance("m", mpid, main, members), reason_code="ok", reason="main and members reported")
        elif member is not None:
            data.update(liveness="unknown", reason_code="member_remains", reason="member remains without main process")
        reply(req, "success", data)
    elif act == "start":
        if main is not None or member is not None:
            raise InstanceMismatch("existing instance or member has not been reaped")
        reply(req, "success", {"effect": "changed", "instance": start_processes()})
    elif act in ("stop", "force_stop"):
        expected = req["expected_instance"]
        if expected is None or len(expected["members"]) > 1:
            raise InstanceMismatch("unexpected target scope")
        expected_member = expected["members"][0] if expected["members"] else None
        targets = [(MEMBER, cpid, member, expected_member), (MAIN, mpid, main, expected)]
        # Preflight the entire recorded scope before mutating any of it.
        for _, pid, observed, target in targets:
            if pid is not None and (target is None or pid != target["pid"]):
                raise InstanceMismatch("recorded pid does not match the request")
            if target is not None and pid is None and identity(target["pid"]) is not None:
                raise InstanceMismatch("target is not recorded in the pid file")
            if observed is not None and (observed[0] != target["uid"] or observed[1] != target["os_identity"]):
                raise InstanceMismatch("birth identity or uid does not match the request")
        for path, pid, _, target in targets:
            if pid is not None:
                stop_process(pid, target, signal.SIGKILL)
                if read_pid(path) == pid:
                    os.remove(path)
        reply(req, "success", {"effect": "changed", "instance": None})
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
