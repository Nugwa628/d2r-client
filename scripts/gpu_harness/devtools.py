"""Commands for testing in a harness game, sent through the client's DevTools mod.

The client sends them on the mod's own channel and the mod's Wasm module runs in the server. `install` prepares a mods
directory for both programs, and `DevToolsClient` starts the client and talks to it on its standard input.
"""
from __future__ import annotations

import json
import queue
import shutil
import subprocess
import threading
import time
from pathlib import Path
from typing import Any, Sequence

MOD_SOURCE = Path(__file__).resolve().parents[2] / "mods" / "devtools"
PREFIX = "devtools: "


def install(mods_dir: Path) -> Path:
    """Put the DevTools mod, switched on, into `mods_dir`."""
    target = mods_dir / "devtools"
    target.mkdir(parents=True, exist_ok=True)
    shutil.copy2(MOD_SOURCE / "server.wasm", target / "server.wasm")
    manifest = (MOD_SOURCE / "mod.toml").read_text(encoding="utf-8")
    enabled = manifest.replace("enabled = false", "enabled = true")
    if enabled == manifest:
        raise RuntimeError("the DevTools manifest has no `enabled = false` line to switch on")
    (target / "mod.toml").write_text(enabled, encoding="utf-8", newline="\n")
    return mods_dir


def client_env(mods_dir: Path) -> dict[str, str]:
    """The variables that switch the mod and its command input on in the client."""
    return {"D2R_MODS_DIR": str(mods_dir.resolve()), "D2R_DEVTOOLS_STDIN": "1"}


class DevToolsClient:
    """A running client that takes DevTools commands. Its output goes to `log_path`."""

    def __init__(self, argv: Sequence[str], log_path: Path, *, cwd: Path, env: dict[str, str]) -> None:
        self._answers: queue.Queue[dict[str, Any] | None] = queue.Queue()
        self._seq = 0
        self._log = log_path.open("wb")
        try:
            self.proc = subprocess.Popen(
                list(argv), cwd=str(cwd), env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT
            )
        except OSError:
            self._log.close()
            raise
        self._reader = threading.Thread(target=self._read_loop, name="devtools-reader", daemon=True)
        self._reader.start()

    def _read_loop(self) -> None:
        assert self.proc.stdout is not None
        try:
            for raw in self.proc.stdout:
                self._log.write(raw)
                self._log.flush()
                line = raw.decode("utf-8", errors="replace").strip()
                if line.startswith(PREFIX):
                    try:
                        self._answers.put(json.loads(line[len(PREFIX) :]))
                    except json.JSONDecodeError:
                        pass  # Another thread of the client wrote into the line. The command then times out.
        finally:
            self._answers.put(None)

    def _ask(self, op: str, timeout_s: float, arguments: dict[str, Any]) -> dict[str, Any]:
        self._seq += 1
        number = self._seq
        assert self.proc.stdin is not None
        line = json.dumps({**arguments, "id": number, "op": op}, separators=(",", ":"))
        self.proc.stdin.write((line + "\n").encode("utf-8"))
        self.proc.stdin.flush()
        deadline = time.monotonic() + timeout_s
        while True:
            try:
                answer = self._answers.get(timeout=max(0.0, deadline - time.monotonic()))
            except queue.Empty:
                raise TimeoutError(f"DevTools {op} timed out after {timeout_s:.0f} s") from None
            if answer is None:
                self._answers.put(None)
                raise RuntimeError(f"the client ended before DevTools {op} (rc={self.proc.poll()})")
            if answer.get("id") == number:
                return answer

    def wait_ready(self, timeout_s: float = 60.0) -> list[str]:
        """Wait until the server has told the client its commands, and return them."""
        deadline = time.monotonic() + timeout_s
        while time.monotonic() < deadline:
            commands = self._ask("ready", 10.0, {}).get("commands")
            if commands:
                return commands
            time.sleep(0.25)
        raise TimeoutError("the server offers no DevTools commands")

    def run(self, op: str, *, timeout_s: float = 30.0, **arguments: Any) -> dict[str, Any]:
        """Run one command for the hero of this client."""
        answer = self._ask(op, timeout_s, arguments)
        if not answer.get("ok"):
            raise RuntimeError(f"DevTools {op} failed: {answer}")
        return answer

    def poll(self) -> int | None:
        return self.proc.poll()

    def kill(self) -> None:
        self.proc.kill()

    def wait(self, timeout: float | None = None) -> int:
        rc = self.proc.wait(timeout=timeout)
        self._reader.join(timeout=5)
        if not self._reader.is_alive():
            self._log.close()
        return rc
