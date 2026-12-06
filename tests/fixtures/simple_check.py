#!/usr/bin/env python3
"""Controllable three-field check; checker errors must never become business fail."""
import json
import os
import sys

with open(os.environ["DW_REQUEST_FILE"]) as f:
    request = json.load(f)
assert request["protocol"] == os.environ["DW_PROTOCOL"] == "dw-script-v2"
try:
    with open(os.environ["CHECK_STATE"]) as f:
        mode = f.read().strip()
except FileNotFoundError:
    mode = "pass"
if mode == "exit":
    sys.exit(1)
if mode == "invalid":
    print("not JSON")
    sys.exit(0)
pid = request["expected_instance"]["pid"]
print(json.dumps({
    "ret_code": {"pass": 0, "fail": 1}.get(mode, 2),
    "message": mode,
    "pid": pid + 1 if mode == "wrong_pid" else pid,
}))
