"""Harbor agent that runs a headless `xgen run` inside the task container.

Usage (from the repository root):

    PYTHONPATH=bench/harbor harbor run -d terminal-bench/terminal-bench-2-1 \
        --agent-import-path xgen_agent:XgenAgent -m gemini-3.8-flash-low -n 1 -y

Environment (host side, read when the agent is constructed):
    XGEN_BENCH_BINARY    static xgen binary (default /tmp/hb/musl-target/release/xgen)
    XGEN_BENCH_FORWARD   static loopback forwarder (default /tmp/hb/fwd2/release/xgen-bench-forward)
    XGEN_BENCH_PORT      host bridge port (default 18765)
    XGEN_BENCH_TURNS     --max-model-turns (default 96)
    XGEN_BENCH_SHELL     "1" adds bash/sh to the executable catalog (default 1)
    XGEN_BENCH_RESUMES   `xgen resume` attempts after a recovery stop (exit 30, default 5)
    XGEN_BENCH_PROMPT_LIMIT  XGEN_OPENAI_MAX_PROMPT_BYTES inside the container (ADR-0097 builds)

The model endpoint is the host agy bridge (agy_bridge.py). xgen accepts plain HTTP
only for loopback, so the forwarder relays 127.0.0.1:<port> to the container's
default gateway, which is the Docker host.
"""

import os
import shlex
import time
from pathlib import Path

from harbor.agents.base import BaseAgent
from harbor.environments.base import BaseEnvironment
from harbor.models.agent.context import AgentContext

BIN_DIR = "/opt/xgen-bench"


class XgenAgent(BaseAgent):
    def __init__(self, *args, **kwargs):
        super().__init__(*args, **kwargs)
        self.binary = os.environ.get("XGEN_BENCH_BINARY", "/tmp/hb/musl-target/release/xgen")
        self.forward = os.environ.get(
            "XGEN_BENCH_FORWARD", "/tmp/hb/fwd2/release/xgen-bench-forward")
        self.port = int(os.environ.get("XGEN_BENCH_PORT", "18765"))
        self.turns = int(os.environ.get("XGEN_BENCH_TURNS", "96"))
        self.shell = os.environ.get("XGEN_BENCH_SHELL", "1") == "1"
        self.resumes = int(os.environ.get("XGEN_BENCH_RESUMES", "5"))
        self.prompt_limit = os.environ.get("XGEN_BENCH_PROMPT_LIMIT", "")

    @staticmethod
    def name() -> str:
        return "xgen"

    def version(self) -> str | None:
        return "bench"

    async def setup(self, environment: BaseEnvironment) -> None:
        await environment.exec(f"mkdir -p {BIN_DIR}", user="root")
        await environment.upload_file(self.binary, f"{BIN_DIR}/xgen")
        await environment.upload_file(self.forward, f"{BIN_DIR}/forward")
        await environment.exec(f"chmod 755 {BIN_DIR}/xgen {BIN_DIR}/forward", user="root")

    async def run(self, instruction: str, environment: BaseEnvironment,
                  context: AgentContext) -> None:
        logs = str(self.environment_logs_dir)
        goal = f"{logs}/goal.txt"
        local_goal = Path(self.logs_dir) / "goal.txt"
        local_goal.write_text(instruction)
        await environment.upload_file(local_goal, goal)
        model = self.model_name.split("/")[-1] if self.model_name else "gemini-3.8-flash-low"
        await environment.upload_file(Path(__file__).with_name("xgen_run.sh"), f"{logs}/xgen_run.sh")
        script = " ".join(shlex.quote(str(a)) for a in (
            "bash", f"{logs}/xgen_run.sh", BIN_DIR, logs, self.port, model, self.turns,
            int(self.shell), self.resumes, self.prompt_limit))
        started = time.time()
        result = await environment.exec(script)
        (Path(self.logs_dir) / "timing.txt").write_text(
            f"started={started}\nended={time.time()}\nexec_rc={result.return_code}\n")
