#!/usr/bin/env python3
"""Minimal dw-script-v1 `check` adapter: always reports pass for the expected instance."""
import json, os, sys, time

req = json.load(open(os.environ["DW_REQUEST_FILE"]))
time.sleep(float(os.environ.get("CHECK_DELAY", "0.15")))
inst = req["expected_instance"]
out = {
    "protocol": "dw-script-v1",
    "invocation_id": req["invocation_id"],
    "project_id": req["project_id"],
    "service_id": req["service_id"],
    "service_uid": req["service_uid"],
    "action": "check",
    "action_result": "success",
    "data": {
        "verdict": "pass",
        "instance_id": inst["instance_id"],
        "os_identity": inst["os_identity"],
        "reason_code": "ok",
        "reason": "fixture always passes",
        "evidence": {"source": "fixture", "reference": "check_pass.py"},
    },
    "error": None,
}
print(json.dumps(out))
