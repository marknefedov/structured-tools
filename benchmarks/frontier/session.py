"""Drive one approved, fixed-plan session via a fresh Codex app-server."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import signal
import subprocess as sp
import sys
import time

from plan import HERE, TASKS, schedule

TOOL_BUILD = "e6185f231233c64b1dd15a2b37309f8421637404"
BASE = ("You are a coding agent. Work autonomously on the user's request in /repo. "
        "Use the bash tool to inspect and edit the checkout and run commands. "
        "Respect the requested scope. Report what you changed and what you verified.")
CODEX = ["codex", "app-server", "--listen", "stdio://", "-c", 'web_search="disabled"',
         "-c", 'model_reasoning_effort="medium"', "-c", "mcp_servers={}",
         "-c", "project_doc_max_bytes=0", "-c", 'approval_policy="never"']
for feature in ("apps", "plugins", "remote_plugin", "shell_tool", "unified_exec",
                "shell_snapshot", "multi_agent", "multi_agent_v2", "memories", "skill_search"):
    CODEX.extend(["--disable", feature])
CODEX.extend(["--enable", "skip_host_skill_discovery"])


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def write(path, data):
    with path.open("x") as f:
        json.dump(data, f, indent=2)
        f.write("\n")


class Channel:
    def __init__(self, cmd, cwd, log, env=None):
        self.p = sp.Popen(cmd, stdin=sp.PIPE, stdout=sp.PIPE, stderr=log, cwd=cwd,
                          text=True, bufsize=1, env=env)
        self.n = 0

    def send(self, **data):
        self.p.stdin.write(json.dumps({"jsonrpc": "2.0", **data}) + "\n")
        self.p.stdin.flush()

    def receive(self):
        line = self.p.stdout.readline()
        if not line:
            raise RuntimeError(f"closed channel, exit {self.p.poll()}")
        return json.loads(line)

    def call(self, method, **params):
        self.n += 1
        self.send(id=self.n, method=method, params=params)
        while True:
            result = self.receive()
            if "id" not in result:
                continue
            if result["id"] != self.n or "error" in result or "result" not in result:
                raise RuntimeError(str(result)[:700])
            return result["result"]

    def close(self):
        self.p.stdin.close()
        try:
            self.p.wait(timeout=4)
        except sp.TimeoutExpired:
            self.p.terminate()
            self.p.wait(timeout=8)


def prepare(client, row, space, tool):
    client.call("initialize", clientInfo={"name": "coding_trial", "title": "Coding trial",
                                        "version": "1.0"}, capabilities={"experimentalApi": True})
    client.send(method="initialized")
    account = client.call("account/read", refreshToken=False)
    if (account.get("account") or {}).get("type") != "chatgpt":
        raise RuntimeError("ChatGPT sign-in required, no API fallback")
    thread = client.call("thread/start", model=row["model"], allowProviderModelFallback=False,
                         cwd=str(space), ephemeral=True, approvalPolicy="never", sandbox="read-only",
                         environments=[], selectedCapabilityRoots=[], baseInstructions=BASE,
                         developerInstructions=row["inventory"], dynamicTools=[dict(type="function", **tool)])
    info = {k: thread.get(k) for k in ("model", "modelProvider", "reasoningEffort", "serviceTier")}
    if info["model"] != row["model"] or info["reasoningEffort"] != row["effort"]:
        raise RuntimeError(f"configuration mismatch {info}")
    return thread["thread"]["id"], info


def turn(client, shell, thread_id, row, stats, events):
    client.send(id=20, method="turn/start", params=dict(
        threadId=thread_id, effort=row["effort"], model=row["model"],
        input=[dict(type="text", text=row["prompt"])]))
    while True:
        event = client.receive()
        method, params = event.get("method"), event.get("params", {})
        if method not in ("account/rateLimits/updated", "account/updated"):
            print(json.dumps(dict(t=round(time.monotonic() - stats["start"], 3),
                                  event=event)), file=events, flush=True)
        if "error" in event:
            raise RuntimeError(str(event["error"])[:500])
        if method == "item/tool/call":
            if params["tool"] != "bash":
                raise RuntimeError("unexpected tool")
            stats["bash"] += 1
            reply = shell.call("tools/call", name="bash", arguments=params["arguments"])
            result = {"success": not reply["isError"], "contentItems": [
                {"type": "inputText", "text": reply["content"][0]["text"]}]}
            client.send(id=event["id"], result=result)
        elif method and "id" in event:
            raise RuntimeError("unexpected server request " + method)
        elif method == "thread/tokenUsage/updated":
            stats["usage"] = params["tokenUsage"]["total"]
        elif method == "item/started":
            kind = params["item"]["type"]
            if kind not in ("userMessage", "agentMessage", "reasoning", "dynamicToolCall"):
                stats["other_items"].append(kind)
        elif method == "model/rerouted":
            raise RuntimeError("model rerouted")
        elif method == "turn/completed":
            stats["status"] = params["turn"]["status"]
            stats["error"] = params["turn"].get("error")
            break


def timeout(*_):
    raise TimeoutError("wall limit reached")


def run(row, fixtures, output, setup_only=False):
    key, name = row["task"], row["id"]
    repo = TASKS[key]["repository"]
    dest = output / name
    dest.mkdir(parents=True, exist_ok=False)
    space = output / "empty"
    space.mkdir(exist_ok=True)
    root = dest / "checkout"
    sp.run(["cp", "-a", "--reflink=auto", fixtures / repo, root], check=True)
    if (sp.check_output(["git", "rev-parse", "HEAD"], cwd=root, text=True).strip()
            != row["checkout"]["sha"] or sp.check_output(["git", "status", "--porcelain"], cwd=root)):
        raise RuntimeError("wrong fixture")
    cmd = [sys.executable, "-B", HERE / "runner/shell.py", root, fixtures]
    stats = dict(id=name, status="setup", usage=None, other_items=[], bash=0,
                 cli=sp.check_output(["codex", "--version"], text=True).strip())
    log = dest / "calls.jsonl"
    if row["arm"] == "optional":
        binary = fixtures / "build/release/st"
        stats.update(tool_sha=TOOL_BUILD, binary=digest(binary))
        if stats["binary"] != (fixtures / "binary.sha256").read_text().strip():
            raise RuntimeError("tool changed")
        cmd.extend(["--optional", binary, "--log", log])
    write(dest / "row.json", row)
    signal.signal(signal.SIGALRM, timeout)
    with (dest / "stderr.log").open("x") as err, (dest / "events.jsonl").open("x") as events:
        shell = Channel(cmd, space, err)
        # Isolate state while letting the CLI use its existing ChatGPT sign-in.
        home = dest / "client"
        home.mkdir(mode=0o700)
        auth = Path(os.environ.get("CODEX_HOME", Path.home() / ".codex")) / "auth.json"
        (home / "auth.json").symlink_to(auth.absolute())
        client = Channel(CODEX, space, err, dict(os.environ, CODEX_HOME=str(home)))
        try:
            signal.alarm(90)
            shell.call("initialize", protocolVersion="2025-06-18")
            tool, = shell.call("tools/list")["tools"]
            thread, info = prepare(client, row, space, tool)
            stats.update(info)
            print(name, info, "ready", flush=True)
            if setup_only:
                return
            stats["status"] = "started"
            stats["start"] = time.monotonic()
            write(dest / "started.json", stats)
            signal.alarm(row["seconds"])
            turn(client, shell, thread, row, stats, events)
        except Exception as exc:
            stats.update(status="timeout" if isinstance(exc, TimeoutError) else "error",
                         error=repr(exc))
        finally:
            signal.alarm(0)
            if "start" in stats:
                stats["seconds"] = round(time.monotonic() - stats.pop("start"), 3)
            try:
                client.close()
            finally:
                shell.close()
            stats["invocations"] = len(log.read_text().splitlines()) if log.exists() else 0
            if row["arm"] == "optional" and not log.exists():
                stats["invocations"] = None
            write(dest / "session.json", stats)
            print(json.dumps(stats), flush=True)
    if not stats["usage"] or stats["status"] in ("failed", "error"):
        raise RuntimeError("check session data before proceeding")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("fixtures", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("session", choices=[r["id"] for r in schedule()])
    parser.add_argument("--setup-only", action="store_true", help="stop before turn/start")
    args = parser.parse_args()
    run(next(r for r in schedule() if r["id"] == args.session),
        args.fixtures.resolve(), args.output.resolve(), args.setup_only)
