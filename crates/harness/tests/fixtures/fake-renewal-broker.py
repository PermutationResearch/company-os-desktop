#!/usr/bin/env python3
"""Synthetic Company OS broker: observe authority at each ACP prompt."""
import base64
import json
import os
import signal
import sys
from pathlib import Path

MODEL = "claude-fable-5"
if "--readiness" in sys.argv:
    print(json.dumps({"schema": "hsm.company_os.provider_readiness.v1", "harness": "claude-code", "model": sys.argv[sys.argv.index("--model") + 1], "status": "ready", "message": "Synthetic readiness", "retryAt": None}))
    sys.exit(0)
if "--readiness-batch" in sys.argv:
    print(json.dumps({"schema": "hsm.company_os.provider_readiness_batch.v1", "harness": "claude-code", "reports": [{"model": model, "status": "ready", "message": "Synthetic readiness", "retryAt": None} for model in sys.argv[sys.argv.index("--models") + 1].split(",")]}))
    sys.exit(0)
if "--version" in sys.argv:
    print("company-os-provider-broker 0.0.0-test")
    sys.exit(0)

root = Path(__file__).parent
log = root / "provider.jsonl"

def record(data):
    with log.open("a") as output:
        output.write(json.dumps(data) + "\n")


def shutdown(_signal, _frame):
    record({"event": "shutdown", "pid": os.getpid()})
    sys.exit(0)


signal.signal(signal.SIGTERM, shutdown)
record({"event": "start", "pid": os.getpid()})
count = 0
for line in sys.stdin:
    request = json.loads(line)
    method = request.get("method")
    result = {}
    if method == "initialize":
        result = {"protocolVersion": 1, "agentCapabilities": {"loadSession": True}}
    elif method in ("session/new", "session/load"):
        record({"event": "session", "session": "renewal-session"})
        result = {"sessionId": "renewal-session", "models": {"currentModelId": MODEL, "availableModels": [{"modelId": MODEL, "name": MODEL}]}}
    elif method == "session/prompt":
        count += 1
        path = os.environ.get("COMPANY_OS_BROKER_RUN_GRANT_FILE")
        if not path:
            record({"event": "missing-authority"})
            sys.exit(91)
        document = json.loads(Path(path).read_text())
        payload = document["payload"]
        claims = json.loads(base64.urlsafe_b64decode(payload + "=" * (-len(payload) % 4)))
        record({"event": "prompt", "count": count, "pid": os.getpid(), "session": request["params"]["sessionId"], "model": claims["model"], "run_id": claims["run_id"], "grant_id": claims["grant_id"], "grant_path": path})
        print(json.dumps({"method": "session/update", "params": {"sessionId": "renewal-session", "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "renewal-output-" + str(count)}}}}), flush=True)
        result = {"stopReason": "end_turn"}
    if "id" in request:
        print(json.dumps({"id": request["id"], "result": result}), flush=True)
record({"event": "shutdown", "pid": os.getpid()})
