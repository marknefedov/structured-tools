"""Minimal stdio MCP transport for one Bash tool. Runs inside the sandbox."""
import json
import os
import signal
import subprocess
import sys
import tempfile

TOOL = {
    "name": "bash",
    "description": ("Run a Bash command in /repo. You can read, edit and test files. "
                    "Files persist between calls. Use shell commands for edits. "
                    "Each command has 120 seconds and 24000 characters of output."),
    "inputSchema": {"type": "object", "properties": {"command": {"type": "string"}},
                    "required": ["command"], "additionalProperties": False},
}


def execute(command):
    with tempfile.TemporaryFile() as output:
        p = subprocess.Popen(["/bin/bash", "--noprofile", "--norc", "-c", command],
                             stdin=subprocess.DEVNULL, stdout=output, stderr=subprocess.STDOUT,
                             start_new_session=True)
        try:
            code = p.wait(timeout=120)
        except subprocess.TimeoutExpired:
            os.killpg(p.pid, signal.SIGKILL)
            p.wait()
            code = 124
        output.seek(0)
        value = output.read(24001).decode(errors="replace")
        if len(value) > 24000:
            value = value[:24000] + "\n[truncated]"
        return {"content": [{"type": "text", "text": f"exit {code}\n{value}"}],
                "isError": code != 0}


def respond(request):
    method = request["method"]
    params = request.get("params", {})
    if method == "initialize":
        return {"protocolVersion": params["protocolVersion"], "capabilities": {"tools": {}},
                "serverInfo": {"name": "workspace", "version": "1"}}
    if method == "ping":
        return {}
    if method == "tools/list":
        return {"tools": [TOOL]}
    if method == "tools/call" and params["name"] == "bash":
        return execute(params["arguments"]["command"])
    raise ValueError(f"Unknown method {method}")


if __name__ == "__main__":
    for line in sys.stdin:
        request = json.loads(line)
        if "id" not in request:
            continue
        response = {"jsonrpc": "2.0", "id": request["id"]}
        try:
            response["result"] = respond(request)
        except (ValueError, KeyError, TypeError, OSError) as exc:
            response["error"] = {"code": -32602, "message": str(exc)}
        print(json.dumps(response), flush=True)
