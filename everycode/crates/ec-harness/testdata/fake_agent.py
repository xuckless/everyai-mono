"""A scripted agent for the tests, speaking each harness's protocol on stdio.

The arguments a harness is started with say which one to be. What a prompt
does is SCRIPTS, the same for all of them. Flags, before those arguments:
  --no-session  die if a session is ever opened
  --amnesia     (ACP) can't reopen sessions
  --signed-out  refuse to work without a sign-in
"""

import json
import subprocess
import sys

ARGS = sys.argv[1:]

# (step, arguments); each step is a method of Agent or of its protocol.
SCRIPTS = {
    "tools": [("say", "Working"), ("edit",), ("run", "ls", "listing")],
    "ask": [("run", "touch x", "ok", True)],
    "question": [("question",)],
    "wait": [("start", "sleep"), ("wait",)],
    "die": [("start", "sleep"), ("die",)],
    "unknown": [("unknown",)],
    "who": [("who",)],
    "child": [("child",)],
}


def send(msg):
    sys.stdout.write(json.dumps(msg) + "\n")
    sys.stdout.flush()


def noise():
    out = sys.stdout.buffer
    out.write(b"\xff\xfe junk\n\n[]\n{}\n7\n{\"type\":\"nope\"}\n{\"method\":\"nope\",\"params\":null}\n")
    out.write(b"x" * 1_000_000 + b"\n")
    out.flush()


class Interrupted(Exception):
    pass


class Agent:
    def __init__(self):
        self.settings = {"model": "m0", "effort": "low"}
        self.prompts = []
        self.next = 0
        self.origin = "new s1"

    def read(self):
        """The next message that isn't handled on the way."""
        line = sys.stdin.readline()
        if not line:
            sys.exit(0)
        return self.handle(json.loads(line))

    def reply_to(self, id):
        while True:
            msg = self.read()
            if msg and self.is_reply(msg, id):
                return msg

    def fresh(self):
        self.next += 1
        return f"r{self.next}"

    def serve(self):
        noise()
        while True:
            while not self.prompts:
                self.read()
            prompt = self.prompts.pop(0)
            self.begin()
            try:
                for step, *args in SCRIPTS[prompt]:
                    getattr(self, step)(*args)
                self.end()
            except Interrupted:
                self.end(interrupted=True)

    def run(self, command, output, ask=False):
        self.start(command)
        allowed = not ask or self.approve(command)
        self.finish(output if allowed else "refused", allowed)

    def wait(self):
        while True:
            self.read()

    def die(self):
        print("boom", file=sys.stderr)
        sys.exit(7)

    def who(self):
        self.say(self.origin)

    def child(self):
        self.say(str(subprocess.Popen(["sleep", "300"], stdout=subprocess.DEVNULL).pid))

    def opened(self):
        if "--no-session" in ARGS:
            sys.exit(9)


class Claude(Agent):
    def __init__(self):
        super().__init__()
        for flag, origin in [("--resume", "resumed s1"), ("--fork-session", "forked s2")]:
            if flag in ARGS:
                self.origin = origin
        for key in self.settings:
            if f"--{key}" in ARGS:
                self.settings[key] = ARGS[ARGS.index(f"--{key}") + 1]

    def handle(self, msg):
        if msg["type"] == "user":
            self.opened()
            self.prompts.append(msg["message"]["content"][0]["text"])
        elif msg["type"] != "control_request":
            return msg
        else:
            self.control(msg["request_id"], msg["request"])

    def control(self, id, req):
        kind, body = req["subtype"], {}
        if kind == "initialize":
            body = {"models": [{"value": m, "displayName": m, "resolvedModel": m} for m in ("m0", "m1")]}
        elif kind == "get_settings":
            body = {"applied": self.settings, "effective": {}}
        elif kind == "set_model":
            if req["model"] == "bad":
                return self.respond(id, {"subtype": "error", "error": "no such model"})
            self.settings["model"] = req["model"] or "m0"
        elif kind == "apply_flag_settings":
            self.settings["effort"] = req["settings"]["effortLevel"] or "low"
        self.respond(id, {"subtype": "success", "response": body})
        if kind == "interrupt":
            raise Interrupted

    def respond(self, id, body):
        send({"type": "control_response", "response": {"request_id": id, **body}})

    def is_reply(self, msg, id):
        return msg["type"] == "control_response" and msg["response"]["request_id"] == id

    def ask(self, request):
        id = self.fresh()
        send({"type": "control_request", "request_id": id, "request": request})
        return self.reply_to(id)["response"]

    def begin(self):
        send({"type": "system", "subtype": "init", "session_id": self.origin.split()[1]})

    def message(self, kind, **block):
        content = [{"type": kind, **block}]
        role = "user" if kind == "tool_result" else "assistant"
        send({"type": role, "uuid": self.fresh(), "message": {"id": self.fresh(), "content": content}, "parent_tool_use_id": None})

    def say(self, text):
        self.message("text", text=text)

    def edit(self):
        self.message("tool_use", id="t0", name="Edit", input={"file_path": "a.txt", "old_string": "old", "new_string": "new"})
        self.message("tool_result", tool_use_id="t0", content="edited")

    def start(self, command):
        self.message("tool_use", id="t1", name="Bash", input={"command": command})

    def finish(self, output, ok):
        self.message("tool_result", tool_use_id="t1", content=output, is_error=not ok)

    def approve(self, command):
        rule = {"type": "addRules", "rules": [{"toolName": "Bash", "ruleContent": command}]}
        request = {"tool_name": "Bash", "input": {"command": command}, "tool_use_id": "t1", "permission_suggestions": [rule]}
        answer = self.ask({"subtype": "can_use_tool", **request})["response"]
        if "updatedPermissions" in answer:
            assert answer["updatedPermissions"] == [rule], answer
            self.say("remembered")
        return answer["behavior"] == "allow"

    def question(self):
        ask = {"questions": [{"question": "Drink?", "header": "Drink", "options": [{"label": "Tea"}, {"label": "Milk"}], "multiSelect": True}]}
        answer = self.ask({"subtype": "can_use_tool", "tool_name": "AskUserQuestion", "input": ask, "tool_use_id": "q"})
        self.say(answer["response"]["updatedInput"]["answers"]["Drink?"])

    def unknown(self):
        self.say("refused" if self.ask({"subtype": "nope"})["subtype"] == "error" else "taken")

    def end(self, interrupted=False):
        end = {"subtype": "success", "is_error": False, "terminal_reason": "completed"}
        if interrupted:
            end = {"subtype": "error_during_execution", "is_error": True, "terminal_reason": "aborted_tools"}
        if "--signed-out" in ARGS:
            end = {"subtype": "success", "is_error": True, "result": "Not logged in · Please run /login"}
        send({**end, "type": "result", "session_id": "s1"})


class Rpc(Agent):
    def handle(self, msg):
        if "method" not in msg:
            return msg
        if getattr(self, "on_" + msg["method"].replace("/", "_"), None):
            result = getattr(self, "on_" + msg["method"].replace("/", "_"))(msg.get("params"), msg.get("id"))
        else:
            result = {}
        if "id" in msg and result is not None:
            key = "error" if "code" in result else "result"
            send({"jsonrpc": "2.0", "id": msg["id"], key: result})
            self.after(msg["method"])

    def after(self, method):
        pass

    def is_reply(self, msg, id):
        return msg.get("id") == id

    def ask(self, method, params):
        id = self.fresh()
        send({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
        return self.reply_to(id)

    def note(self, method, **params):
        send({"jsonrpc": "2.0", "method": method, "params": params})

    def unknown(self):
        self.say("refused" if self.ask("nope", {}).get("error", {}).get("code") == -32601 else "taken")


class Codex(Rpc):
    on_account_read = lambda self, p, id: {"account": None, "requiresOpenaiAuth": "--signed-out" in ARGS}
    on_config_read = lambda self, p, id: {"config": {"model": "m0", "model_reasoning_effort": "low"}}
    on_model_list = lambda self, p, id: {"data": [{"model": m, "displayName": m} for m in ("m0", "m1")]}
    on_thread_start = lambda self, p, id: self.thread("new s1")
    on_thread_resume = lambda self, p, id: self.thread("resumed s1")
    on_thread_fork = lambda self, p, id: self.thread("forked s2")

    def thread(self, origin):
        self.opened()
        self.origin = origin
        return {"thread": {"id": origin.split()[1]}, **self.settings}

    def on_thread_settings_update(self, p, id):
        if p.get("model") == "bad":
            return {"code": -1, "message": "no such model"}
        self.settings.update({k: p[k] for k in self.settings if k in p})
        self.note("thread/settings/updated", threadSettings=self.settings)
        return {}

    def on_turn_start(self, p, id):
        self.prompts.append(p["input"][-1]["text"])
        return {"turn": {"id": "turn"}}

    def after(self, method):
        if method == "turn/interrupt":
            raise Interrupted

    def begin(self):
        self.note("turn/started", turn={"id": "turn"})

    def end(self, interrupted=False):
        self.note("turn/completed", turn={"status": "interrupted" if interrupted else "completed"})

    def item(self, when, **item):
        self.note("item/" + when, item=item)

    def say(self, text):
        self.item("completed", type="agentMessage", id=self.fresh(), text=text)

    def edit(self):
        change = {"path": "a.txt", "kind": {"type": "update"}, "diff": "@@ -1 +1 @@\n-old\n+new\n"}
        for when, status in [("started", "inProgress"), ("completed", "completed")]:
            self.item(when, type="fileChange", id="t0", changes=[change], status=status)

    def start(self, command):
        self.command = f"/bin/zsh -lc '{command}'"
        self.item("started", type="commandExecution", id="t1", command=self.command, status="inProgress")

    def finish(self, output, ok):
        status = "completed" if ok else "declined"
        self.item("completed", type="commandExecution", id="t1", command=self.command, status=status, aggregatedOutput=output)

    def approve(self, command):
        decision = self.ask("item/commandExecution/requestApproval", {"itemId": "t1", "command": self.command})["result"]["decision"]
        if decision == "acceptForSession":
            self.say("remembered")
        return decision != "decline"

    def question(self):
        ask = {"id": "q1", "header": "Drink", "question": "Drink?", "options": [{"label": "Tea"}, {"label": "Milk"}]}
        answer = self.ask("item/tool/requestUserInput", {"questions": [ask]})
        self.say(", ".join(answer["result"]["answers"]["q1"]["answers"]))


class Acp(Rpc):
    on_session_new = lambda self, p, id: self.open("new s1")
    on_session_load = lambda self, p, id: self.load()
    on_session_fork = lambda self, p, id: self.open("forked s2")

    def on_initialize(self, p, id):
        return {"agentCapabilities": {"loadSession": "--amnesia" not in ARGS, "sessionCapabilities": {"fork": {}}}}

    def load(self):
        self.say("a replayed line")
        self.update("tool_call", toolCallId="old", title="old", status="completed")
        return self.open("resumed s1")

    def open(self, origin):
        self.opened()
        if "--signed-out" in ARGS:
            return {"code": -32000, "message": "Authentication required"}
        self.origin = origin
        return {"sessionId": origin.split()[1], **self.options()}

    def options(self):
        return {
            "configOptions": [
                {"id": key, "category": category, "currentValue": self.settings[key], "options": [{"value": v, "name": v} for v in values]}
                for key, category, values in [("model", "model", ["m0", "m1"]), ("effort", "thought_level", ["low", "high"])]
            ]
        }

    def on_session_set_config_option(self, p, id):
        if p["value"] == "bad":
            return {"code": -1, "message": "no such model"}
        self.settings[p["configId"]] = p["value"]
        return self.options()

    def on_session_prompt(self, p, id):
        self.prompts.append(p["prompt"][0]["text"])
        self.turns = getattr(self, "turns", []) + [id]

    def on_session_cancel(self, p, id):
        raise Interrupted

    def begin(self):
        pass

    def end(self, interrupted=False):
        reason = "cancelled" if interrupted else "end_turn"
        send({"jsonrpc": "2.0", "id": self.turns.pop(0), "result": {"stopReason": reason}})

    def update(self, what, **rest):
        self.note("session/update", sessionId=self.origin.split()[1], update={"sessionUpdate": what, **rest})

    def say(self, text):
        self.update("agent_message_chunk", content={"type": "text", "text": text})

    def edit(self):
        self.update("tool_call", toolCallId="t0", title="edit", kind="edit", status="pending")
        diff = {"type": "diff", "path": "a.txt", "oldText": "old", "newText": "new"}
        self.update("tool_call_update", toolCallId="t0", status="completed", content=[diff])

    def start(self, command):
        self.update("tool_call", toolCallId="t1", title=command, kind="execute", rawInput={"command": command})

    def finish(self, output, ok):
        content = [{"type": "content", "content": {"type": "text", "text": output}}]
        self.update("tool_call_update", toolCallId="t1", status="completed" if ok else "failed", content=content)

    def approve(self, command):
        options = [{"optionId": k, "name": k, "kind": k} for k in ("allow_once", "allow_always", "reject_once")]
        call = {"toolCallId": "t1", "title": command, "kind": "execute", "rawInput": {"command": command}}
        outcome = self.ask("session/request_permission", {"toolCall": call, "options": options})["result"]["outcome"]
        if outcome.get("optionId") == "allow_always":
            self.say("remembered")
        return outcome.get("optionId", "").startswith("allow")


if ARGS[-1:] == ["models"]:
    print("Fetching available models...\nm0\tModel zero\nm1")
else:
    ("-p" in ARGS and Claude or "app-server" in ARGS and Codex or Acp)().serve()
