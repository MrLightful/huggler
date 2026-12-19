#!/usr/bin/env python3
"""Script the Codex 0.177.4 manual compaction protocol over app-server stdio."""
import json
from pathlib import Path
import sys
import time

assert sys.argv[1:] == ["app-server"]
thread = "native-conversation"
stage = Path("stage")
resumed = False


def send(frame):
    print(json.dumps(frame), flush=True)


def notify(method, thread_id=thread, **params):
    send({"method": method, "params": {"threadId": thread_id, **params}})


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
            assert not stage.exists()
            result = {"thread": {"id": thread}}
        case "thread/resume":
            assert params["threadId"] == thread and stage.exists()
            resumed = True
            result = {"thread": {"id": thread}}
        case "thread/compact/start":
            assert resumed and stage.read_text() == "seeded"
            assert params == {"threadId": thread}
            turn = "compact-turn"
            item = {"type": "contextCompaction", "id": "compaction-item"}
            # Lifecycle notifications can arrive before the empty acknowledgement.
            notify("turn/started", thread_id="other-thread", turn={"id": "foreign-turn"})
            notify("turn/started", turn={"id": turn, "status": "inProgress"})
            notify("item/started", turnId=turn, item=item)
            send({"id": request["id"], "result": {}})
            notify("turn/completed", turn={"id": "unrelated-turn", "status": "completed"})
            notify("item/completed", turnId=turn, item=item)
            deadline = time.monotonic() + 10
            while not Path("finish-compaction").exists():
                assert time.monotonic() < deadline
                time.sleep(0.01)
            stage.write_text("compacted")
            notify("turn/completed", turn={"id": turn, "status": "completed"})
            continue
        case "turn/start":
            assert params["threadId"] == thread
            if not stage.exists():
                assert not resumed and params["input"] == [{"type": "text", "text": "Seed"}]
                stage.write_text("seeded")
                turn, reply = "seed-turn", "Seed reply"
            else:
                assert resumed and stage.read_text() == "compacted"
                assert params["input"] == [{"type": "text", "text": "Follow up"}]
                stage.write_text("continued")
                turn, reply = "follow-up-turn", "Reply after compaction"
            result = {"turn": {"id": turn}}
            notify("item/completed", turnId=turn, item={"type": "agentMessage", "text": reply})
            terminal = {"id": turn, "status": "completed"}
        case method:
            raise AssertionError(method)
    send({"id": request["id"], "result": result})
    if terminal is not None:
        notify("turn/completed", turn=terminal)
