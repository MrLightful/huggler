#!/usr/bin/env python3
"""ACP harness using the HTTP MCP transport on both session/new and session/load."""
import json
import sys
import time
import uuid
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from urllib.error import HTTPError
from urllib.request import Request, urlopen


def emit(**frame):
    print(json.dumps({"jsonrpc": "2.0", **frame}), flush=True)


def mcp(method, params, headers=None):
    frame = {"jsonrpc": "2.0", "id": 1, "method": method, "params": params}
    req = Request(server["url"], json.dumps(frame).encode(), headers={
        "Content-Type": "application/json", "Accept": "application/json, text/event-stream",
        **(auth if headers is None else headers),
    })
    with urlopen(req, timeout=5) as response:
        return json.load(response)


def call(name, **arguments):
    result = mcp("tools/call", {"name": name, "arguments": arguments})
    assert "error" not in result, result
    return result["result"]["structuredContent"]


def deliver(thread, key, text, **extra):
    return call("thread_send", threadId=thread, clientRequestId=key, message=text, **extra)


def interrupt(thread, run, key="stop-first"):
    return call("thread_interrupt", threadId=thread, runId=run, clientRequestId=key,
                reason="Continue with the second review")


def delegate(task, key):
    args = dict(task=task, title="Reviewer", mode="async", isolation="shared",
                target={"providerInstanceId": "claudeAgent"}, clientRequestId=key)
    created = call("delegate_task", **args)
    assert call("delegate_task", **args)["taskId"] == created["taskId"]
    assert call("delegate_task", **{**args, "task": "different"})["code"] == "conflict"
    return created


def hold():
    emit(id="permission", method="session/request_permission", params={
        "sessionId": session, "toolCall": {"toolCallId": "hold", "title": "Hold this turn"},
        "options": [{"optionId": "done", "name": "Continue", "kind": "allow_once"}],
    })


def approve_mcp(name):
    tool_name = "mcp__huggler__" + name
    emit(id="approve-mcp", method="session/request_permission", params={
        "sessionId": session, "toolCall": {"toolCallId": str(uuid.uuid4()), "title": tool_name,
            "_meta": {"claudeCode": {"toolName": tool_name, "mcpServer": {"name": "huggler"}}}},
        "options": [{"optionId": "allow-once", "name": "Yes", "kind": "allow_once"}],
    })
    decision = json.loads(next(sys.stdin))
    assert decision["id"] == "approve-mcp"
    assert decision["result"]["outcome"] == {"outcome": "selected", "optionId": "allow-once"}


def finish(answer):
    emit(method="session/update", params={"sessionId": session, "update": {
        "sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": answer}
    }})
    emit(id=prompt_id, result={"stopReason": "end_turn"})


for line in sys.stdin:
    frame = json.loads(line)
    method = frame.get("method")
    params = frame.get("params", {})
    if method == "initialize":
        client = params["clientInfo"]
        assert client["name"] in ("huggler", "atlas")
        emit(id=frame["id"], result={"protocolVersion": 1, "agentCapabilities": {
            "loadSession": True, "mcpCapabilities": {"http": True}}})
    elif method in ("session/new", "session/load"):
        assert Path(params["cwd"]).resolve() == Path.cwd()
        session = params.get("sessionId", str(uuid.uuid4()))
        server, = params["mcpServers"]
        assert server["name"] == client["name"] and server["type"] == "http"
        auth = {h["name"]: h["value"] for h in server["headers"]}
        init = mcp("initialize", {"protocolVersion": "2025-03-26", "capabilities": {},
                                  "clientInfo": {"name": "peer-fixture", "version": "1"}})
        info = init["result"]["serverInfo"]
        assert info["name"] == client["name"]
        if client["name"] == "atlas":
            assert info["version"] == client["version"] == "7"
            assert info["title"] == client["title"] == "Atlas Studio"
            assert init["result"]["instructions"] == "Use the directory to find collaborators."
        emit(id=frame["id"], result={"sessionId": session, "modes": {"currentModeId": "default"}})
    elif method == "session/prompt":
        prompt_id = frame["id"]
        text = params["prompt"][0]["text"]
        tools = mcp("tools/list", {})["result"]["tools"]
        if client["name"] == "atlas":
            if text in {"exercise catalog", "exercise repository catalog"}:
                assert {t["name"] for t in tools} == {"find", "capabilities"}
                available = call("capabilities")
                names = {"find", "capabilities", "start_peer", "deliver", "read_conversation"}
                if text == "exercise repository catalog":
                    names.add("repositories")
                    assert call("repositories") == {"failure": "denied"}
                    assert call("find", query="repositories")["tools"][0]["name"] == "repositories"
                    assert call("repositories")["repositories"] == []
                    assert call("find", query="pull_request_read")["tools"] == []
                assert available["deferred"] and set(available["tools"]) == names
                assert call("read_conversation") == {"failure": "denied"}
                assert call("thread_search", query="author") == {"failure": "denied"}
                assert call("find", query="read_conversation")["tools"][0]["name"] == "read_conversation"
                assert call("read_conversation")["threadId"] == "author"
                assert call("deliver") == {"failure": "denied"}
                assert call("find", query="task_cancel")["tools"] == []
                entry, = call("find", query="deliver")["tools"]
                assert (entry["name"], entry["title"], entry["description"]) == (
                    "deliver", "Send a note", "Send the original Huggler wording.")
                assert entry["inputSchema"]["properties"]["clientRequestId"]["description"] == "Retry key"
                assert call("thread_send") == {"failure": "denied"}
                call("find", query="start_peer")
                peer, = call("start_peer", clientRequestId="make", threads=[{}])["threads"]
                receipt = call("deliver", threadId=peer["threadId"], clientRequestId="note",
                               message="Keep Huggler in this message.")
                finish(json.dumps(receipt))
            else:
                finish(text)
            continue
        if text == "direct notice":
            assert {t["name"] for t in tools} == {"orchestrator_capabilities", "send_to_user"}
            assert call("orchestrator_capabilities")["deferred"] is False
            assert call("tool_search", query="request_secret")["code"] == "forbidden"
            assert call("send_to_user", clientRequestId="notice", text=text)["delivered"]
            finish(text)
            continue
        if text.startswith("managed secret "):
            assert call("orchestrator_capabilities")["deferred"] is True
            names = {t["name"] for t in tools}
            assert names == {"tool_search", "orchestrator_capabilities"}, names
            case = text.split()[-1]
            def secret():
                return call("request_secret", clientRequestId=case, label="Build credential")
            assert secret()["code"] == "forbidden"
            assert call("tool_search", query="thread_send")["tools"] == []
            assert deliver("sibling", "key", "no")["code"] == "forbidden"
            for name in ("request_secret", "send_to_user"):
                assert call("tool_search", query=name)["tools"][0]["name"] == name
            assert "request_secret" in {t["name"] for t in mcp("tools/list", {})["result"]["tools"]}
            for _ in range(2):
                assert call("send_to_user", clientRequestId="notice", text=case)["delivered"]
            request = secret()
            while request["state"] == "requested":
                time.sleep(.03)
                request = secret()
            finish(request["reference"] or request["state"])
            continue
        assert {"thread_list", "thread_send"} <= {t["name"] for t in tools}
        if text.startswith("Use the huggler"):
            peers = call("thread_list")["threads"]
            assert [t["id"] for t in peers] == ["reviewer"]
            assert deliver("outside", "review-1", "unreachable")["code"] == "forbidden"
            bad = mcp("tools/call", {"name": "thread_send", "arguments": {
                "threadId": "reviewer", "message": "bad", "clientRequestId": "review-1", "mode": "admin"}})
            assert "error" in bad or bad["result"]["isError"]
            review = text.split('quoted text: "', 1)[1].split('". After sending', 1)[0]
            deliver(peers[0]["id"], "review-1", review)
            finish("Review requested")
        elif text.startswith("checkout task "):
            args = json.loads(text.removeprefix("checkout task "))
            result = call("delegate_task", mode="wait", timeoutMs=4000, **args)
            finish(json.dumps(result))
        elif text.startswith("edit tracked "):
            tracked = Path("tracked.txt")
            original = tracked.read_text()
            tracked.write_text(text.removeprefix("edit tracked "))
            finish(original)
        elif text.startswith("attachment display fixture"):
            assert "raw attachment fixture contents" in text
            finish("Attachment received")
        elif text in ("report checkout", "report checkout after setup"):
            if text.endswith("after setup"):
                assert Path("setup-marker").is_file()
            finish(json.dumps({"cwd": str(Path.cwd()), "status": call("worktree_status")}))
        elif text.startswith("workspace setup rejection "):
            linked = json.loads(text.removeprefix("workspace setup rejection "))
            result = call("thread_launch", title="Linked checkout", clientRequestId="linked",
                workspaceStrategy={"type": "existing_worktree", "worktreePath": linked},
                prompt="report checkout")
            assert result["code"] == "invalid" and "setup must succeed" in result["detail"], result
            finish("Setup blocked the launch")
        elif text == "revoke workspace launch":
            result = call("thread_launch", title="Revoked worktree", clientRequestId="revoked",
                workspaceStrategy={"type": "worktree", "baseRef": "main", "branch": "revoked-worktree"},
                prompt="report checkout")
            assert result["code"] == "forbidden", result
            finish("Launch revoked before acceptance")
        elif text.startswith("cross-project launch "):
            args = json.loads(text.removeprefix("cross-project launch "))
            dest = args["destination"]
            root = {"type": "root"}
            def start(key, strategy, **extra):
                return call("thread_launch", projectId=dest, title=key,
                            clientRequestId=key, workspaceStrategy=strategy, **extra)
            assert start("before-grant", root)["code"] == "forbidden"
            Path(args["ready"]).touch()
            deadline = time.monotonic() + 5
            while not Path(args["granted"]).exists() and time.monotonic() < deadline:
                time.sleep(0.02)
            page = call("project_list", limit=1)
            rest = call("project_list", cursor=page["nextCursor"])
            projects = page["projects"] + rest["projects"]
            bindings = call("repository_list", projectId=args["destination"])["repositories"]
            assert [binding["bindingId"] for binding in bindings] == [args["currentBinding"]]
            assert call("issue_read", projectId=args["destination"], number=12,
                        bindingId=args["previousBinding"])["code"] == "forbidden"
            assert {p["projectId"] for p in projects} == {args["source"], dest, args["visible"]}
            assert call("project_read", projectId=dest)["root"] == args["root"]
            assert call("project_read", projectId=args["hidden"])["code"] == "forbidden"
            assert call("project_refs", projectId=dest)["refs"]
            assert any(w["path"] == args["linked"] for w in
                       call("worktree_list", projectId=dest)["worktrees"])
            assert call("thread_launch", projectId=args["visible"], title="Denied",
                        workspaceStrategy=root, clientRequestId="denied")["code"] == "forbidden"
            assert call("thread_read", threadId=args["unrelated"])["code"] == "forbidden"
            assert start("wrong checkout", {"type": "existing_worktree",
                         "worktreePath": args["origin"]})["code"] == "forbidden"
            receipt = None
            for key, strategy in [
                ("destination root", root),
                ("destination linked", {"type": "existing_worktree", "worktreePath": args["linked"]}),
                ("destination managed", {"type": "worktree", "branch": "cross-project-fixture"}),
            ]:
                prompt = "report checkout"
                if strategy["type"] == "worktree":
                    prompt = "report checkout after setup"
                    failed = start(key, strategy, prompt=prompt)
                    assert failed["code"] == "invalid" and "setup failed" in failed["detail"], failed
                    Path(args["allowSetup"]).touch()
                receipt = start(key, strategy, prompt=prompt)
                assert receipt == start(key, strategy, prompt=prompt), receipt
                assert receipt["projectId"] == dest, receipt
                assert call("thread_wait", threadId=receipt["threadId"],
                            runId=receipt["runId"], timeoutMs=4000)["status"] == "completed"
                report = json.loads(call("thread_read", threadId=receipt["threadId"])
                                    ["messages"][0]["message"]["text"])
                assert report["cwd"] == receipt["checkoutPath"] and report["status"]["projectId"] == dest
            assert call("thread_launch", title="destination root", clientRequestId="destination root",
                        workspaceStrategy=root, prompt="report checkout")["code"] == "conflict"
            assert deliver(receipt["threadId"], "no-send", "hello")["code"] == "forbidden"
            finish(json.dumps(receipt))
        elif text.startswith("cross-project follow "):
            args = json.loads(text.removeprefix("cross-project follow "))
            read = call("thread_read", threadId=args["thread"])
            wait = call("thread_wait", threadId=args["thread"])
            if args["allowed"]:
                assert read["threadId"] == args["thread"] and wait["status"] == "completed"
            else:
                assert read["code"] == wait["code"] == "forbidden"
            finish("Checked cross-project follow access")
        elif text.startswith("workspace tools "):
            args = json.loads(text.removeprefix("workspace tools "))
            assert {"project_read", "worktree_status", "worktree_list", "project_refs", "thread_launch"} <= {
                tool["name"] for tool in tools}
            project = call("project_read")
            assert project["root"] == str(Path.cwd())
            assert project["repositoryKind"] == "git"
            assert project["defaultBranch"] == "main"
            status = call("worktree_status")
            assert status["checkoutKind"] == "root" and status["state"] == "available"
            page = call("worktree_list", limit=1)
            assert page["nextCursor"]
            second = call("worktree_list", cursor=page["nextCursor"])
            checkouts = page["worktrees"] + second["worktrees"]
            assert len(checkouts) == 3 and any(entry["isCurrent"] for entry in checkouts)
            stale, = [entry for entry in checkouts if entry["path"] == args["stale"]]
            assert stale["prunable"] and stale["path"] != args["foreign"]
            stale_ref, = call("project_refs", kind="local", query="stale-checkout")["refs"]
            assert stale_ref["checkoutPath"] is None
            linked, = [entry for entry in checkouts if not entry["isRoot"] and not entry["prunable"]]
            assert linked["path"] == args["linked"] and linked["branch"] is None
            assert call("worktree_list", cursor=page["nextCursor"], query="different")["code"] == "invalid"
            refs = call("project_refs", kind="local", query="launch-base")["refs"]
            assert [ref["name"] for ref in refs] == ["refs/heads/launch-base"]
            remote_refs = call("project_refs", kind="remote")["refs"]
            assert [ref["name"] for ref in remote_refs] == ["refs/remotes/origin/main"]
            assert project["defaultRemote"] == "origin"
            assert status["startFromOrigin"]
            def start(key, title, strategy, **kw):
                return call("thread_launch", title=title, workspaceStrategy=strategy,
                            clientRequestId=key, **kw)
            root = start("root", "Workspace root", {"type": "root"})
            assert root["checkoutPath"] == str(Path.cwd()) and root["runId"] is None
            assert root["sharedCheckout"]
            linked = start("linked", "Linked checkout", {
                "type": "existing_worktree", "worktreePath": args["linked"]}, prompt="report checkout")
            assert "checkoutPath" in linked, linked
            assert linked["checkoutPath"] == args["linked"] and linked["branch"] is None
            for path in (args["foreign"], args["stale"]):
                assert start("outside", "Outside", {"type": "existing_worktree",
                             "worktreePath": path})["code"] == "forbidden"
            assert start("bad", "Unsupported expression", {"type": "worktree",
                         "baseRef": "main~1"})["code"] == "invalid"
            assert start("wrong-instance", "Wrong instance", {"type": "root"},
                         target={"providerInstanceId": "codex"})["code"] == "forbidden"
            assert start("taken", "Existing branch", {
                "type": "worktree", "baseRef": "launch-base",
                "branch": "main"},
                prompt="report checkout")["code"] == "invalid"
            strategy = {"type": "worktree", "branch": "agent-checkout"}
            def new_worktree():
                return start("managed", "Managed checkout", strategy, prompt="report checkout")
            with ThreadPoolExecutor(max_workers=2) as pool:
                calls = [pool.submit(new_worktree) for _ in range(2)]
                managed, retry = [request.result() for request in calls]
            assert managed == retry and managed["baseCommit"] == remote_refs[0]["commit"]
            assert managed["branch"] == "agent-checkout" and managed["projectId"] == project["projectId"]
            assert start("managed", "Different", strategy)["code"] == "conflict"
            for launched in [linked, managed]:
                target = {"threadId": launched["threadId"]}
                assert call("thread_wait", **target, runId=launched["runId"], timeoutMs=4000)["status"] == "completed"
                reply = json.loads(call("thread_read", **target)["messages"][0]["message"]["text"])
                assert reply["cwd"] == launched["checkoutPath"]
                assert reply["status"]["projectId"] == project["projectId"]
            assert call("worktree_status")["checkoutPath"] == str(Path.cwd())
            finish(json.dumps(managed))
        elif text == "retry workspace tools":
            finish(json.dumps(call("thread_launch", title="Managed checkout", clientRequestId="managed",
                workspaceStrategy={"type": "worktree", "branch": "agent-checkout"},
                prompt="report checkout")))
        elif text.startswith("git hosting tools "):
            args = json.loads(text.removeprefix("git hosting tools "))
            base = {"bindingId": args["base"]}
            assert call("repository_list")["repositories"] == [
                {"bindingId": args["base"], "driver": "GitHub", "repository": "acme/sdk"},
                {"bindingId": args["fork"], "driver": "GitHub", "repository": "fork/sdk"}]
            assert call("pull_request_read", number=7)["code"] == "invalid"
            assert call("pull_request_read", number=7, bindingId=args["outside"])["code"] == "forbidden"
            assert call("pull_request_read", number=7, bindingId="made-up")["code"] == "forbidden"
            pr = call("pull_request_read", number=7, **base)["pullRequest"]
            assert pr["state"] == "merged" and pr["headRepository"] == "fork/sdk"
            assert pr["bodyTruncated"] and len(pr["body"].encode()) <= 8192
            assert call("pull_request_read", number=8, **base)["code"] == "not_found"
            assert call("pull_request_read", number=13, **base)["code"] == "not_found"
            closed = call("pull_request_read", number=9, **base)["pullRequest"]
            assert closed["state"] == "closed" and closed["reviewDecision"] is None
            prs = call("pull_request_list", headBranch="topic", **base)["pullRequests"]
            assert [item["headRepository"] for item in prs] == ["fork/sdk", "other/sdk"]
            owned = call("pull_request_list", headOwner="fork", **base)["pullRequests"]
            assert [item["headRepository"] for item in owned] == ["fork/sdk"]
            assert [pr["number"] for pr in call("pull_request_list", state="merged", **base)["pullRequests"]] == [7]
            assert [pr["number"] for pr in call("pull_request_list", state="closed", **base)["pullRequests"]] == [9]
            checks = call("pull_request_checks", number=7, expectedHeadCommit=pr["headCommit"], limit=1, **base)
            assert checks["availability"] == "available" and checks["checks"][0]["state"] == "successful", checks
            tail = call("pull_request_checks", number=7, cursor=checks["nextCursor"], **base)
            assert tail["checks"][0]["state"] == "pending"
            assert call("pull_request_checks", number=7, expectedHeadCommit="b" * 40, **base)["code"] == "conflict"
            assert call("pull_request_checks", number=9, **base)["reason"] == "fork_binding_required"
            empty = call("pull_request_checks", number=10, **base)
            assert empty["availability"] == "available" and empty["checks"] == []
            assert call("issue_read", number=7, **base)["code"] == "not_found"
            assert call("issue_read", number=12, **base)["issue"]["labels"] == ["bug"]
            page = call("issue_list", limit=1, **base)
            assert page["issues"] == [] and page["nextCursor"]
            assert call("issue_list", cursor=page["nextCursor"], state="closed", **base)["code"] == "invalid"
            assert call("issue_list", cursor=page["nextCursor"], **base)["issues"][0]["number"] == 12
            assert call("issue_read", number=20, **base)["code"] == "repository_rate_limited"
            assert call("issue_read", number=23, **base)["code"] == "repository_rate_limited"
            assert call("issue_read", number=21, **base)["code"] == "integration"
            finish("Verified Git hosting tools")
        elif text == "git hosting login required":
            assert call("pull_request_read", number=7)["code"] == "login_required"
            finish("Repository login required")
        elif text.startswith("revoke git hosting "):
            binding = text.removeprefix("revoke git hosting ")
            assert call("issue_read", number=22, bindingId=binding)["code"] == "forbidden"
            finish("Repository access revoked")
        elif text.startswith("manage conversations "):
            outside = text.removeprefix("manage conversations ")
            assert {"thread_read", "thread_search", "thread_wait", "thread_update"} <= {
                t["name"] for t in tools}
            assert call("thread_read", threadId=outside)["code"] == "forbidden"
            assert call("thread_wait", threadId=outside)["code"] == "forbidden"
            assert all(hit["threadId"] != outside
                       for hit in call("thread_search", query="private project marker")["matches"])
            assert call("thread_search", query=" ")["code"] == "invalid"
            initial = call("thread_read")
            own = initial["threadId"]
            attached, = [item for item in initial["messages"] if "files" in item]
            assert attached["files"]["names"] == ["inventory.txt"]
            assert attached["message"]["text"] == "attachment display fixture"
            assert call("thread_read", messageId=attached["message"]["id"])["text"] == "attachment display fixture"
            assert call("thread_search", query="raw attachment fixture contents")["matches"] == []
            assert call("thread_wait", threadId=own)["code"] == "invalid"
            rename = dict(action="rename", title="Conversation manager",
                          expectedRevision=initial["titleRevision"], clientRequestId="rename-1")
            renamed = call("thread_update", **rename)
            assert renamed["titleRevision"] > initial["titleRevision"]
            assert call("thread_update", **rename) == renamed
            assert call("thread_update", **{**rename, "title": "Other title"})["code"] == "conflict"
            assert call("thread_update", **{**rename, "clientRequestId": "stale"})["code"] == "conflict"
            peers = call("create_threads", clientRequestId="management-peers", threads=[
                {"title": "Inventory review", "prompt": "conversation payload"},
                {"title": "Idle review"},
                {"title": "Held review", "prompt": "held review"},
            ])["threads"]
            peer, idle, held = peers
            target = {"threadId": peer["threadId"]}
            assert call("thread_wait", threadId=idle["threadId"])["outcome"] == "idle"
            held_target = {"threadId": held["threadId"]}
            assert call("thread_wait", **held_target, timeoutMs=4000)["outcome"] == "needs_input"
            queued = deliver(held["threadId"], "queue-behind-held", "queued follow-up")
            assert call("thread_wait", **held_target, runId=queued["runId"], timeoutMs=0)["outcome"] == "timed_out"
            assert call("thread_wait", **held_target, runId=held["runId"])["outcome"] == "needs_input"
            assert call("thread_update", threadId=idle["threadId"], **rename)["code"] == "forbidden"
            assert call("thread_wait", **target, runId=peer["runId"], timeoutMs=4000)["status"] == "completed"
            hit, = call("thread_search", query="INVENTORY")["matches"]
            assert hit == {**target, "title": "Inventory review", "source": "title"}
            assert call("thread_search", query=" INVENTORY ")["matches"] == []
            assert call("thread_search", query="review")["matches"][0]["threadId"] == held["threadId"]
            assert any(hit["threadId"] == peer["threadId"] and hit["source"] != "title"
                       for hit in call("thread_search", query="conversation payload")["matches"])
            latest = call("thread_read", **target, limit=1)
            message = latest["messages"][0]["message"]
            assert message["role"] == "assistant"
            assert call("thread_read", **target, messageId=message["id"])["text"] == "Received conversation payload"
            assert call("thread_read", messageId=message["id"])["code"] == "not_found"
            assert call("thread_read", **target, cursor=latest["nextCursor"], view="activity")["code"] == "invalid"
            older = call("thread_read", **target, cursor=latest["nextCursor"])
            assert older["messages"][0]["message"]["role"] == "user"
            assert call("thread_read", **target, view="activity")["activity"][0]["run_id"] == peer["runId"]
            long_text = "🧪" * 2300
            new = deliver(peer["threadId"], "long-payload", long_text)
            assert call("thread_wait", **target, runId=new["runId"], timeoutMs=4000)["outcome"] == "terminal"
            assert call("thread_read", **target, cursor=latest["nextCursor"])["code"] == "history_changed"
            item = call("thread_read", **target, limit=1)["messages"][0]
            assert item["truncated"]
            message_id = item["message"]["id"]
            body = call("thread_read", **target, messageId=message_id)
            assert body["nextTextOffset"] <= 8192
            tail = call("thread_read", **target, messageId=message_id, textOffset=body["nextTextOffset"])
            assert body["text"] + tail["text"] == "Received " + long_text
            assert call("thread_read", **target, messageId=message_id, textOffset=10)["code"] == "invalid"
            seen = []
            cursor = None
            for _ in range(10):
                result = mcp("tools/call", {"name": "thread_read", "arguments": {
                    **target, "view": "activity", "limit": 1, "cursor": cursor}})
                assert len(json.dumps(result, ensure_ascii=False, separators=(",", ":")).encode()) <= 65536
                page = result["result"]["structuredContent"]
                seen.extend(item["id"] for run in page["activity"] for item in run["items"])
                cursor = page["nextCursor"]
                if cursor is None:
                    break
            assert seen == [f"big-{i}" for i in reversed(range(64))] + ["inventory"], seen
            child = delegate("immediate review", "management-child")
            child_target = {"threadId": child["childThreadId"]}
            assert call("thread_wait", **child_target, timeoutMs=4000)["outcome"] == "terminal"
            assert call("thread_read", **child_target)["messages"]
            assert all(hit["threadId"] != child["childThreadId"]
                       for hit in call("thread_search", query="Reviewer")["matches"])
            finish("Managed conversations")
        elif text.startswith("create peers "):
            assert "create_threads" in {t["name"] for t in tools}
            args = json.loads(text.removeprefix("create peers "))
            with ThreadPoolExecutor(max_workers=2) as pool:
                calls = [pool.submit(call, "create_threads", **args) for _ in range(2)]
                first, retry = [c.result() for c in calls]
            assert first == retry, (first, retry)
            finish(json.dumps(first))
        elif text.startswith("check question "):
            case = json.loads(text.removeprefix("check question "))
            target = {"threadId": "planner"}
            question = {**target, "requestId": case["id"]}
            answers = {"schema_preference": "Strict schemas (Recommended)"}
            def pending(action, **args):
                return call("pending_request", action=action, **args)
            assert pending("list") == {"requestIds": []}
            if case["outside"]:
                assert pending("list", **target)["code"] == "forbidden"
                assert pending("read", **question)["code"] == "forbidden"
                assert pending("respond", answers=answers, **question)["code"] == "forbidden"
            else:
                assert pending("list", **target) == {"requestIds": [case["id"]]}
                data = pending("read", **question)
                assert data == {"requestId": case["id"], "questions": case["questions"]}
                permission = {"threadId": "held", "requestId": case["permission"]}
                assert pending("list", threadId="held") == {"requestIds": []}
                assert pending("read", **permission)["code"] == "not_found"
                assert pending("respond", answers={"decision": "done"}, **permission)["code"] == "not_found"
                assert pending("respond", answers={"wrong": "value"}, **question)["code"] == "invalid"
                def respond():
                    return pending("respond", answers=answers, **question)
                with ThreadPoolExecutor(max_workers=2) as pool:
                    replies = [future.result() for future in [pool.submit(respond), pool.submit(respond)]]
                assert {"requestId": case["id"]} in replies and {"code": "already_answered"} in replies, replies
                assert respond()["code"] == "already_answered"
                assert pending("list", **target) == {"requestIds": []}
            finish("Checked question")
        elif text == "start branch review":
            delegate("branch review", "branch")
            finish("Delegated for review")
        elif text.startswith("delegate "):
            action = text.removeprefix("delegate ")
            child = {"nested": "delegate leaf", "subtree": "branch review",
                     "settled": "immediate review", "rounds": "immediate review"}.get(action, "held review")
            task = delegate(child, "review")
            task_id = task["taskId"]
            if action == "siblings":
                delegate("held review", "review-again")
            if action == "followup":
                followup = deliver(task["childThreadId"], "revise", "revised finding")
                assert followup["delivery"] == "queued"
            if action in ("ack", "cancel", "recover", "siblings", "subtree", "settled", "rounds"):
                hold()
            else:
                finish("Delegated for review")
        elif text.startswith("nested followups "):
            target = text.split()[-1]
            for label, delivery in [("alpha", "started"), ("beta", "queued")]:
                assert deliver(target, label, "nested " + label)["delivery"] == delivery
            hold()
        elif text.startswith("report "):
            hold()
        elif text.startswith("outside interrupt "):
            target, run = text.split()[-2:]
            assert interrupt(target, run)["code"] == "forbidden"
            finish("Access denied")
        elif text.startswith("retry interrupt "):
            target, first, second = text.split()[-3:]
            assert interrupt(target, first)["status"] == "interrupted"
            assert interrupt(target, second)["code"] == "conflict"
            finish("Interrupt retried")
        elif text.startswith(("followups ", "retry followups ", "interrupt followups ")):
            target = text.split()[-1]
            running = deliver(target, "review", "interrupt this review")
            queued = deliver(target, "next", "second review")
            assert running["delivery"] == "started" and queued["delivery"] == "queued"
            assert running["taskId"] != queued["taskId"]
            assert running == deliver(target, "review", "interrupt this review")
            assert queued == deliver(target, "next", "second review")
            assert deliver(target, "next", "different")["code"] == "conflict"
            if text.startswith("retry "):
                finish("Retried both follow-ups")
            else:
                hold()
        elif text == "branch review":
            leaf = delegate("held review", "leaf")
            assert deliver(leaf["childThreadId"], "revise", "revised finding")["delivery"] == "queued"
            hold()
        elif text.startswith("First call the huggler thread_list"):
            approve_mcp("thread_list")
            call("thread_list")
            finish("2+2=4")
        elif text == "held review":
            hold()
        elif text.startswith("wait "):
            case = text.removeprefix("wait ")
            review = {"ready": "immediate review", "approval": "held review",
                      "timeout": "gated review", "revoke": "gated review"}[case]
            args = dict(clientRequestId="wait-review", task=review)
            status = call("delegate_task", mode="wait", timeoutMs=20 if case == "timeout" else 4000, **args)
            if case == "revoke":
                assert status["code"] == "forbidden", status
            else:
                assert status["timedOut"] == (case == "timeout"), status
                assert status["awaitingApproval"] == (case == "approval"), status
                assert status["delivery"] == ("acknowledged" if case == "ready" else "pending"), status
                assert call("delegate_task", mode="async", **args)["taskId"] == status["taskId"]
            finish("wait returned " + case)
        elif text in ("gated review", "immediate review"):
            if text == "gated review":
                while not Path("release-review").exists():
                    time.sleep(0.02)
            finish("2+2=4")
        elif text.startswith("inspect "):
            task_id = text.removeprefix("inspect ")
            assert call("task_status", taskId=task_id)["code"] == "forbidden"
            assert call("task_cancel", taskId=task_id)["code"] == "forbidden"
            finish("Access denied")
        elif text.startswith("retry stop "):
            task_id = text.removeprefix("retry stop ")
            assert call("task_cancel", taskId=task_id, clientRequestId="stop-review")["delivery"] == "disposed"
            finish("Stop retried")
        elif text.startswith("Huggler delegated task results\n"):
            results = json.loads(text.split("\n", 1)[1])
            finish("Received: " + ", ".join(r["result"] for r in results))
        elif text.startswith("echo "):
            with Path("delivery-log").open("a") as log:
                print(text, file=log)
            finish(text)
        elif text == "hold":
            hold()
        elif text == "queue-two":
            for key in ("first", "second"):
                assert deliver("author", key, key)["delivery"] == "queued"
            hold()
        elif text.startswith("Peer message from Huggler "):
            attribution, message = text.split("\n\n", 1)
            sender = json.loads(attribution.removeprefix("Peer message from Huggler "))["thread_id"]
            if message == "conversation payload":
                emit(method="session/update", params={"sessionId": session, "update": {
                    "sessionUpdate": "tool_call", "toolCallId": "inventory",
                    "title": "Read inventory", "kind": "read", "status": "completed"
                }})
                finish("Received " + message)
            elif message.startswith("🧪"):
                for i in range(64):
                    emit(method="session/update", params={"sessionId": session, "update": {
                        "sessionUpdate": "tool_call", "toolCallId": f"big-{i}",
                        "title": '"' * 512, "kind": "read", "status": "completed"
                    }})
                finish("Received " + message)
            elif message == "read batch marker":
                finish(Path("batch-marker").read_text())
            elif message.startswith("nested "):
                label = message.split()[-1]
                delegate("report " + label, label)
                hold()
            elif message in ("interrupt this review", "second review", "held review"):
                hold()
            elif message.startswith("Review 2+2."):
                approve_mcp("thread_send")
                first = deliver(sender, "reply-1", "2+2=4")
                approve_mcp("thread_send")
                retry = deliver(sender, "reply-1", "2+2=4")
                assert first == retry
                assert deliver(sender, "reply-1", "different")["code"] == "conflict"
                finish(first["messageId"] + " " + retry["messageId"])
            else:
                finish("Received " + message)
        else:
            raise AssertionError("unknown fixture prompt")
    elif frame["id"] == "permission":
        if text == "queue-two":
            try:
                deliver("author", "revoked", "unreachable")
            except HTTPError as e:
                assert e.code == 401
            else:
                raise AssertionError("revoked caller retained access")
        if text.startswith("Peer message from Huggler "):
            if message == "interrupt this review":
                emit(id=prompt_id, result={"stopReason": "cancelled"})
            elif message in ("second review", "held review"):
                finish("Second finding")
            elif message.startswith("nested "):
                finish("Waiting for nested review")
            else:
                raise AssertionError("unexpected held message")
            continue
        if text in ("delegate ack", "delegate rounds"):
            status = call("task_status", taskId=task_id)
            assert status["result"] == "2+2=4" and status["delivery"] == "acknowledged"
        elif text == "delegate cancel":
            assert call("task_cancel", taskId=task_id)["delivery"] == "disposed"
        elif text in ("delegate subtree", "delegate settled"):
            assert call("task_cancel", taskId=task_id, clientRequestId="stop-review")["delivery"] == "disposed"
        elif text.startswith("interrupt followups "):
            first, second = running["runId"], queued["runId"]
            assert interrupt(target, second, "queued")["code"] == "invalid"
            assert interrupt("author", first)["code"] == "not_found"
            assert interrupt(target, first) == {"threadId": target, "runId": first,
                                                "status": "interrupt_requested"}
            while call("task_status", taskId=queued["taskId"])["status"] == "queued":
                time.sleep(0.01)
            assert interrupt(target, first)["status"] == "interrupted"
            assert interrupt(target, second)["code"] == "conflict"
        if text.startswith("report "):
            finish(text.split()[-1])
        else:
            finish("2+2=4" if text == "held review" else "released")
