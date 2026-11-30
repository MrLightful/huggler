#!/usr/bin/env python3
"""Script Codex app-server prompt admission and interruption over stdio."""
import json
from pathlib import Path
import sys
import time

assert sys.argv[1:] == ["app-server"]
scenario = Path("scenario").read_text()
thread = "native-conversation"
log = Path("prompts.ndjson")


def send(frame):
    print(json.dumps(frame), flush=True)


def notify(method, **params):
    send({"method": method, "params": {"threadId": thread, **params}})


for line in sys.stdin:
    request = json.loads(line)
    params = request.get("params", {})
    result = {}
    terminal = None
    match request["method"]:
        case "initialize" | "config/read" | "thread/name/set":
            pass
        case "initialized":
            continue
        case "thread/start":
            assert not log.exists()
            result = {"thread": {"id": thread}}
        case "thread/resume":
            assert params["threadId"] == thread and log.exists()
            result = {"thread": {"id": thread}}
        case "turn/start":
            first = not log.exists()
            with log.open("a") as writer:
                writer.write(json.dumps(params["input"][0]["text"]) + "\n")
            turn = f"turn-{len(log.read_text().splitlines())}"
            result = {"turn": {"id": turn, "status": "inProgress", "items": []}}
            if not first:
                notify("item/completed", turnId=turn, item={
                    "type": "agentMessage", "text": "Completed after resume",
                })
                terminal = {"id": turn, "status": "completed"}
        case "turn/interrupt":
            assert first and params == {"threadId": thread, "turnId": turn}
            if scenario == "unresponsive":
                continue
            if scenario == "resume-during-stop":
                Path("interrupt-received").touch()
                deadline = time.monotonic() + 5
                while not Path("release-interrupt").exists():
                    assert time.monotonic() < deadline
                    time.sleep(0.01)
            if scenario == "observed":
                notify("item/completed", turnId=turn, item={"type": "userMessage"})
            terminal = {"id": turn, "status": "interrupted"}
            if scenario != "unknown":
                terminal["items"] = [{"type": "userMessage"}] if scenario == "admitted" else []
        case method:
            raise AssertionError(method)
    send({"id": request["id"], "result": result})
    if terminal is not None:
        notify("turn/completed", turn=terminal)
