#!/usr/bin/env python3
"""OpenAI-compatible host bridge to the local agy CLI, for benchmark containers.

Serves `GET /v1/models` and non-streaming `POST /v1/chat/completions` by running agy
the same way xgen's experimental agy transport does (planner-only agent, strict
settings that deny agy's own tools, isolated environment, auto-update disabled).

There is no API key: xgen sends plain HTTP only to loopback, and containers reach
this bridge through a loopback forwarder. Connections are accepted only from
loopback and from Docker network subnets on this host.

Each request is recorded under --log-dir (request, response, latency, usage) for
failure analysis. Requests are serialized: one agy process at a time.
"""

import argparse
import ipaddress
import json
import os
import subprocess
import sys
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
AGENT_FILE = REPO / "crates/xgen-cli/src/agy-agent.md"
CLOSING = (
    "Return exactly one JSON object as instructed. No Markdown fences or commentary. "
    "Never call your own tools or access the environment."
)
# Same bound as xgen's agy transport (prompt_limit on Unix), which rejects larger prompts
# as request_too_large; agy's -p argument cannot exceed the 128 KiB per-argument OS limit.
PROMPT_LIMIT = 100_000


class TooLarge(Exception):
    pass


class Quota(Exception):
    pass


def listing_only(event):
    step = event["step_update"]
    info = step.get("tool_info") or {}
    name = step.get("tool_name") or info.get("name")
    return (name == "manage_task" and set(info.get("parameters") or {}) == {"Action"}
            and info["parameters"]["Action"] == "list" and not step.get("subagent_info"))


KEEP_ENV = (
    "PATH", "HOME", "LANG", "LC_ALL", "XDG_CONFIG_HOME", "XDG_CACHE_HOME",
    "XDG_DATA_HOME", "XDG_RUNTIME_DIR", "DBUS_SESSION_BUS_ADDRESS",
)


def docker_subnets():
    try:
        ids = subprocess.run(["docker", "network", "ls", "-q"], capture_output=True,
                             text=True, timeout=20).stdout.split()
        out = subprocess.run(
            ["docker", "network", "inspect", *ids, "--format",
             "{{range .IPAM.Config}}{{.Subnet}} {{end}}"],
            capture_output=True, text=True, timeout=20).stdout.split()
        return [ipaddress.ip_network(s) for s in out if ":" not in s]
    except Exception:
        return []


class Agy:
    def __init__(self, executable, model, timeout):
        self.executable = executable
        self.model = model
        self.timeout = timeout
        self.lock = threading.Lock()
        self.root = Path(tempfile.mkdtemp(prefix="xgen-bench-agy-"))
        self.workspace = self.root / "workspace"
        agents = self.workspace / ".agents/agents"
        agents.mkdir(parents=True)
        (agents / "xgen-planner-only.md").write_bytes(AGENT_FILE.read_bytes())
        self.settings = self.root / "settings.json"
        self.settings.write_text(json.dumps({
            "trustedWorkspaces": [str(self.workspace)], "agentMode": "",
            "toolPermission": "strict", "allowNonWorkspaceAccess": False,
            "disableSlashCommands": True, "useG1Credits": False, "notifications": False,
            "permissions": {"deny": ["command(*)", "read_file(*)", "write_file(*)",
                                     "read_url(*)", "execute_url(*)", "mcp(*)"]},
        }))

    def env(self):
        env = {k: os.environ[k] for k in KEEP_ENV if k in os.environ}
        env["AGY_CLI_DISABLE_AUTO_UPDATE"] = "true"
        return env

    def complete(self, messages):
        system = "\n".join(m["content"] for m in messages if m.get("role") == "system")
        rest = "\n".join(m["content"] for m in messages if m.get("role") != "system")
        prompt = (f"HOST SYSTEM INSTRUCTIONS:\n{system}\n"
                  f"HOST REQUEST AND OBSERVATIONS:\n{rest}\n{CLOSING}")
        if len(prompt.encode()) > PROMPT_LIMIT:
            raise TooLarge(len(prompt.encode()))
        command = [self.executable, "--settings", str(self.settings),
                   "--agent", "xgen-planner-only", "--model", self.model,
                   "--disable-slash-commands", "--output-format", "stream-json",
                   "--print-timeout", f"{self.timeout}s", "-p", prompt]
        with self.lock:
            done = subprocess.run(command, cwd=self.workspace, env=self.env(),
                                  capture_output=True, timeout=self.timeout + 30)
        events = [json.loads(line) for line in done.stdout.splitlines() if line.strip()]
        tools = [e for e in events
                 if (e.get("step_update") or {}).get("step_type") == "tool"
                 or (e.get("step_update") or {}).get("tool_info")]
        # Same rule as xgen's agy transport (ADR-0096): agy runs its built-in manage_task
        # despite the planner-only agent and deny list. Only Action=list is tolerated; with
        # every other tool denied there is no background task to list, kill or feed.
        tolerated = bool(tools) and all(listing_only(e) for e in tools)
        if tolerated:
            tools = []
        finals = [e for e in events if e.get("event") == "result"]
        errors = done.stderr.decode(errors="replace")
        if "RESOURCE_EXHAUSTED" in errors:
            raise Quota(errors[-400:])
        if done.returncode != 0 or len(finals) != 1 or tools \
                or finals[0]["result"].get("status") != "SUCCESS":
            raise RuntimeError(json.dumps({
                "exit": done.returncode, "finals": len(finals), "tools": len(tools),
                "status": finals[0]["result"].get("status") if finals else None,
                "stderr": done.stderr.decode(errors="replace")[-600:],
                "tool_events": [json.dumps(e)[:2000] for e in tools[:4]],
                "final_response": (finals[0]["result"].get("response") or "")[:4000]
                if finals else None}))
        result = finals[0]["result"]
        return prompt, result["response"], usage(result.get("usage") or {}), \
            ["manage_task:list"] if tolerated else []


def usage(raw):
    try:
        cache = raw["cache_read_tokens"]
        prompt = raw["input_tokens"] + cache
        out = {"prompt_tokens": prompt, "completion_tokens": raw["output_tokens"],
               "total_tokens": prompt + raw["output_tokens"],
               "prompt_tokens_details": {"cached_tokens": cache}}
        if isinstance(raw.get("thinking_tokens"), int):
            out["completion_tokens_details"] = {"reasoning_tokens": raw["thinking_tokens"]}
        return out
    except (KeyError, TypeError):
        return None


class Handler(BaseHTTPRequestHandler):
    agy: Agy
    log_dir: Path
    subnets: list = []
    counter = 0
    counter_lock = threading.Lock()

    def log_message(self, *_):
        pass

    def allowed(self):
        address = ipaddress.ip_address(self.client_address[0])
        if address.is_loopback:
            return True
        if not any(address in net for net in Handler.subnets):
            Handler.subnets = docker_subnets()
        return any(address in net for net in Handler.subnets)

    def reply(self, code, body):
        data = json.dumps(body).encode()
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        if not self.allowed():
            return self.reply(403, {"error": {"message": "forbidden"}})
        if self.path.rstrip("/") == "/v1/models":
            return self.reply(200, {"object": "list", "data": [
                {"id": self.agy.model, "object": "model", "owned_by": "agy"}]})
        self.reply(404, {"error": {"message": "not found"}})

    def do_POST(self):
        if not self.allowed():
            return self.reply(403, {"error": {"message": "forbidden"}})
        if self.path.rstrip("/") != "/v1/chat/completions":
            return self.reply(404, {"error": {"message": "not found"}})
        body = json.loads(self.rfile.read(int(self.headers.get("Content-Length", 0))))
        with Handler.counter_lock:
            Handler.counter += 1
            number = Handler.counter
        started = time.time()
        record = {"n": number, "started": started, "client": self.client_address[0],
                  "request": body}
        if body.get("model") != self.agy.model:
            record["error"] = "model_mismatch"
            self.write(record)
            return self.reply(400, {"error": {"message": "unknown model",
                                              "type": "invalid_request_error"}})
        try:
            prompt, content, used, tolerated = self.agy.complete(body.get("messages") or [])
        except TooLarge as error:
            record.update(error=f"request_too_large {error}", seconds=0)
            self.write(record)
            return self.reply(413, {"error": {"message": "prompt too large",
                                              "type": "request_too_large"}})
        except Quota as error:
            record.update(error=f"quota {error}", seconds=round(time.time() - started, 2))
            self.write(record)
            return self.reply(429, {"error": {"message": "agy quota exhausted",
                                              "type": "rate_limited"}})
        except Exception as error:  # noqa: BLE001 - recorded, surfaced as 502
            record.update(error=str(error), seconds=round(time.time() - started, 2))
            self.write(record)
            return self.reply(502, {"error": {"message": "agy failed",
                                              "type": "upstream_error"}})
        envelope = {"id": f"bench-{number}", "object": "chat.completion",
                    "created": int(started), "model": self.agy.model,
                    "choices": [{"index": 0, "finish_reason": "stop",
                                 "message": {"role": "assistant", "content": content}}]}
        if used:
            envelope["usage"] = used
        record.update(prompt_chars=len(prompt), response=content, usage=used,
                      tolerated_tools=tolerated,
                      seconds=round(time.time() - started, 2))
        self.write(record)
        self.reply(200, envelope)

    def write(self, record):
        path = self.log_dir / f"{int(record['started'])}-{record['n']:06d}.json"
        path.write_text(json.dumps(record, ensure_ascii=False))
        summary = {k: record.get(k)
                   for k in ("n", "client", "seconds", "usage", "tolerated_tools", "error")}
        print(json.dumps(summary), flush=True)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--port", type=int, default=18765)
    parser.add_argument("--model", default="gemini-3.8-flash-low")
    parser.add_argument("--agy", default=str(Path.home() / ".local/bin/agy"))
    parser.add_argument("--timeout", type=int, default=300)
    parser.add_argument("--log-dir", default="/tmp/hb/bridge")
    args = parser.parse_args()
    Handler.agy = Agy(args.agy, args.model, args.timeout)
    Handler.log_dir = Path(args.log_dir)
    Handler.log_dir.mkdir(parents=True, exist_ok=True)
    Handler.subnets = docker_subnets()
    server = ThreadingHTTPServer(("0.0.0.0", args.port), Handler)
    print(f"agy bridge on :{args.port} model={args.model}", file=sys.stderr, flush=True)
    server.serve_forever()


if __name__ == "__main__":
    main()
