#!/usr/bin/env python3
"""Scripted ACP agent for the end-to-end tests.

Flags select capabilities and faults, prompts select what a turn does:

  --load --fork --list --close   advertise the capability
  --auth                         require `authenticate` before a session can be opened
  --fork-fails                   answer `session/fork` with an error
  --reject-mode                  answer `session/set_mode` with an error
  --slow-mode                    answer `session/set_mode` after 200 ms
  --steering                     accept `_session/steering`, but refuse it when a "slow" turn ends
  --exit-on-start                exit with a message on stderr before `initialize`

  "burst N"   N message chunks written together with the response
  "slow"      runs until it is cancelled
  "log"       replies with the methods the agent received so far
  "fail"      the prompt fails with an error whose cause is in `data`
  "crash"     a tool starts, then the process exits
  otherwise   plan, permission, terminal and an echo of the prompt
"""

import json
import os
import sys
import threading
import time

flags = set(sys.argv[1:])
lock = threading.Lock()
pending = {}
next_id = [1000]
sessions = [0]
cancelled = threading.Event()
authenticated = threading.Event()
log = []  # methods in the order they arrived
steers = []  # ids of unanswered steering requests
models = {}  # by session


def send(*messages):
    with lock:
        sys.stdout.write("".join(json.dumps(m) + "\n" for m in messages))
        sys.stdout.flush()


def request(method, params):
    next_id[0] += 1
    rid = next_id[0]
    ev = threading.Event()
    pending[rid] = {"event": ev}
    send({"jsonrpc": "2.0", "id": rid, "method": method, "params": params})
    ev.wait(10)
    return pending.pop(rid).get("response")


def update_msg(sid, upd):
    return {"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": sid, "update": upd}}


def update(sid, upd):
    send(update_msg(sid, upd))


def chunk(text, kind="agent_message_chunk", mid="m1"):
    c = {"sessionUpdate": kind, "content": {"type": "text", "text": text}}
    if mid:
        c["messageId"] = mid
    return c


def result(rid, value):
    return {"jsonrpc": "2.0", "id": rid, "result": value}


def error(rid, code, message, data=None):
    err = {"code": code, "message": message}
    if data is not None:
        err["data"] = data
    return {"jsonrpc": "2.0", "id": rid, "error": err}


def full_turn(rid, sid, text):
    update(sid, chunk("Planning.", "agent_thought_chunk", None))
    update(sid, {"sessionUpdate": "plan", "entries": [
        {"content": "Read file", "priority": "high", "status": "completed"},
        {"content": "Run command", "priority": "medium", "status": "in_progress"},
    ]})
    read = request("fs/read_text_file", {"sessionId": sid, "path": "Cargo.toml", "line": 1, "limit": 2})
    first_line = (read or {}).get("result", {}).get("content", "").splitlines()[:1]
    update(sid, {"sessionUpdate": "tool_call", "toolCallId": "t1", "title": "Edit a.txt", "kind": "edit",
                 "status": "pending", "content": [{"type": "diff", "path": "/tmp/a.txt", "oldText": "a\nb\n", "newText": "a\nc\n"}]})
    perm = request("session/request_permission", {"sessionId": sid, "toolCall": {"toolCallId": "t1", "title": "Edit a.txt"},
                   "options": [{"optionId": "always", "name": "Always", "kind": "allow_always"},
                               {"optionId": "yes", "name": "Allow", "kind": "allow_once"},
                               {"optionId": "no", "name": "Reject", "kind": "reject_once"}]})
    outcome = (perm or {}).get("result", {}).get("outcome", {})
    update(sid, {"sessionUpdate": "tool_call_update", "toolCallId": "t1",
                 "status": "completed" if outcome.get("optionId") == "yes" else "failed"})
    term = request("terminal/create", {"sessionId": sid, "command": "echo", "args": ["from-terminal"]})
    tid = term["result"]["terminalId"]
    update(sid, {"sessionUpdate": "tool_call", "toolCallId": "t2", "title": "echo", "kind": "execute",
                 "status": "in_progress", "content": [{"type": "terminal", "terminalId": tid}]})
    request("terminal/wait_for_exit", {"sessionId": sid, "terminalId": tid})
    out = request("terminal/output", {"sessionId": sid, "terminalId": tid})
    request("terminal/release", {"sessionId": sid, "terminalId": tid})
    update(sid, {"sessionUpdate": "tool_call_update", "toolCallId": "t2", "status": "completed"})
    for part in ["Echo: ", text, " | ", (first_line or [""])[0], " | ", out["result"]["output"].strip()]:
        update(sid, chunk(part))
    update(sid, {"sessionUpdate": "usage_update", "used": 1000, "size": 200000})
    send(result(rid, {"stopReason": "end_turn",
                      "usage": {"totalTokens": 30, "inputTokens": 20, "outputTokens": 10}}))


def run_prompt(rid, params):
    sid = params["sessionId"]
    text = "".join(b.get("text", "") for b in params["prompt"] if b.get("type") == "text")
    word = text.split()[0] if text.split() else ""
    if word == "burst":
        n = int(text.split()[1])
        send(*[update_msg(sid, chunk(f"w{i} ", mid=f"r{rid}")) for i in range(n)],
             result(rid, {"stopReason": "end_turn"}))
    elif word == "log":
        send(update_msg(sid, chunk(",".join(log), mid=f"r{rid}")), result(rid, {"stopReason": "end_turn"}))
    elif word == "slow":
        update(sid, chunk("working", mid=f"r{rid}"))
        cancelled.wait(10)
        send(result(rid, {"stopReason": "cancelled"}))
        while steers:
            send(result(steers.pop(0), {"outcome": "promptRequired"}))
    elif word == "fail":
        send(error(rid, -32603, "Internal error", {"details": "rate limited"}))
    elif word == "crash":
        update(sid, {"sessionUpdate": "tool_call", "toolCallId": "c1", "title": "boom", "status": "in_progress"})
        sys.stderr.write("fatal: mock crash\n")
        sys.stderr.flush()
        os._exit(3)
    else:
        full_turn(rid, sid, text)


def config_options(sid):
    options = [{"id": "model", "name": "Model", "category": "model", "type": "select",
                "currentValue": models.get(sid, "m1"), "options": [{"value": "m1", "name": "Model One"},
                                                                   {"value": "m2", "name": "Model Two"}]}]
    if models.get(sid) == "m2":
        options.append({"id": "effort", "name": "Effort", "category": "thought_level", "type": "select",
                        "currentValue": "low", "options": [{"value": "low", "name": "Low"},
                                                           {"value": "high", "name": "High"}]})
    return options


def setup_result(sid):
    return {
        "sessionId": sid,
        "modes": {"currentModeId": "code", "availableModes": [
            {"id": "code", "name": "Code"}, {"id": "plan", "name": "Plan"}, {"id": "yolo", "name": "Yolo"}]},
        "configOptions": config_options(sid)}


if "--exit-on-start" in flags:
    sys.stderr.write("mock: missing API key\n")
    sys.exit(3)

caps = {"loadSession": "--load" in flags, "promptCapabilities": {"embeddedContext": True},
        "sessionCapabilities": {name: {} for name in ("fork", "list", "close") if f"--{name}" in flags}}

for line in sys.stdin:
    msg = json.loads(line)
    if "method" not in msg:
        entry = pending.get(msg.get("id"))
        if entry is not None:
            entry["response"] = msg
            entry["event"].set()
        continue
    method, rid, params = msg["method"], msg.get("id"), msg.get("params") or {}
    log.append(method)
    if method == "initialize":
        send(result(rid, {
            "protocolVersion": 1,
            "agentInfo": {"name": "mock", "title": "Mock Agent", "version": "1.0"},
            "agentCapabilities": caps,
            "_meta": {"steering": {"supported": "--steering" in flags}},
            "authMethods": [{"id": "key", "name": "API key"}] if "--auth" in flags else []}))
    elif method == "authenticate":
        authenticated.set()
        send(result(rid, {}))
    elif method in ("session/new", "session/fork"):
        if "--auth" in flags and not authenticated.is_set():
            send(error(rid, -32000, "Authentication required"))
            continue
        if method == "session/fork" and "--fork-fails" in flags:
            send(error(rid, -32603, "Internal error", "fork exploded"))
            continue
        sessions[0] += 1
        sid = f"s{sessions[0]}"
        send(result(rid, setup_result(sid)),
             update_msg(sid, {"sessionUpdate": "available_commands_update",
                              "availableCommands": [{"name": "review", "description": "Review code"}]}))
    elif method == "session/load":
        sid = params["sessionId"]
        replay = []
        for i in range(40):
            replay.append(update_msg(sid, chunk(f"question {i} ", "user_message_chunk", None)))
            replay.append(update_msg(sid, chunk("(more)", "user_message_chunk", None)))
            replay.append(update_msg(sid, chunk(f"answer {i}", mid=None)))
        setup = setup_result(sid)
        del setup["sessionId"]
        send(*replay, result(rid, setup))
    elif method == "session/list":
        send(result(rid, {"sessions": [
            {"sessionId": "old", "cwd": params.get("cwd", ""), "title": "Old", "updatedAt": "2026-01-01T00:00:00Z"},
            {"sessionId": "recent", "cwd": params.get("cwd", ""), "title": "Recent", "updatedAt": "2026-02-01T00:00:00Z"}]}))
    elif method == "session/prompt":
        cancelled.clear()
        threading.Thread(target=run_prompt, args=(rid, params), daemon=True).start()
    elif method == "session/set_mode":
        if "--slow-mode" in flags:
            time.sleep(0.2)
        if "--reject-mode" in flags:
            send(error(rid, -32602, "Mode not allowed"))
        else:
            send(result(rid, {}))
    elif method == "session/set_config_option":
        if params["configId"] == "model":
            models[params["sessionId"]] = params["value"]
        send(result(rid, {"configOptions": config_options(params["sessionId"])}))
    elif method == "_session/steering" and "--steering" in flags:
        steers.append(rid)
    elif method == "session/close":
        send(result(rid, {}))
    elif method == "session/cancel":
        cancelled.set()
    elif rid is not None:
        send(error(rid, -32601, "Method not found"))
