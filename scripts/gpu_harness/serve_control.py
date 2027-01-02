"""Reusable controller for `d2-server serve-control --d2r` and native fixture generation."""
from __future__ import annotations

import json
import queue
import subprocess
import threading
import time
from pathlib import Path
from typing import Any

from .common import base_env, run_logged

FIXTURE_TEST_SELECTOR = "open_game::native_fixture_tests::installed_native_harness_fixtures_roundtrip"


def generate_native_fixtures(test_exe: Path, out_dir: Path, *, timeout_s: float = 120.0) -> dict[str, Path]:
    """Invoke the installed native fixture test to generate `MosaicSin.d2s` and `SummitHero.d2s`."""
    out_dir.mkdir(parents=True, exist_ok=True)
    env = base_env({"D2R_NATIVE_FIXTURE_OUT": str(out_dir.resolve())})
    argv = [
        str(test_exe.resolve()),
        "--ignored",
        "--exact",
        "--test-threads=1",
        "--nocapture",
        FIXTURE_TEST_SELECTOR,
    ]
    log_path = out_dir / "fixture_gen.log"
    rc = run_logged(argv, log_path, cwd=test_exe.resolve().parent, env=env, timeout_s=timeout_s)
    mosaic = out_dir / "MosaicSin.d2s"
    summit = out_dir / "SummitHero.d2s"
    if rc != 0 or not mosaic.is_file() or not summit.is_file():
        raise RuntimeError(f"native fixture generation failed (exit={rc}); see {log_path}")
    return {"mosaic": mosaic, "summit": summit}


class ServeControl:
    """Line-delimited JSON supervisor for `d2-server serve-control --d2r`."""

    def __init__(
        self,
        server_exe: Path,
        data_dir: Path,
        out_dir: Path,
        *,
        shared_stash: bool = False,
        mods_dir: Path | None = None,
        env: dict[str, str] | None = None,
    ) -> None:
        self.out_dir = out_dir
        self.out_dir.mkdir(parents=True, exist_ok=True)
        self.events_path = self.out_dir / "server_events.jsonl"
        self.stderr_path = self.out_dir / "server.log"
        self._events: queue.Queue[dict[str, Any] | None] = queue.Queue()
        self.history: list[dict[str, Any]] = []
        self._seq = 0

        argv = [
            str(server_exe.resolve()),
            "serve-control",
            "--d2r",
            "--data-dir",
            str(data_dir.resolve()),
            "--data",
            "d2r",
        ]
        if mods_dir is not None:
            argv.extend(["--mods-dir", str(mods_dir.resolve())])
        if shared_stash:
            argv.append("--shared-stash")

        self._stderr_file = self.stderr_path.open("wb")
        self._events_file = self.events_path.open("w", encoding="utf-8")
        self.proc = subprocess.Popen(
            argv,
            cwd=str(self.out_dir),
            env=env if env is not None else base_env(),
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=self._stderr_file,
        )
        self._reader = threading.Thread(target=self._read_loop, name="serve-control-reader", daemon=True)
        self._reader.start()

    def _read_loop(self) -> None:
        assert self.proc.stdout is not None
        try:
            for raw in self.proc.stdout:
                line = raw.decode("utf-8", errors="replace").strip()
                if not line:
                    continue
                self._events_file.write(line + "\n")
                self._events_file.flush()
                try:
                    ev = json.loads(line)
                except json.JSONDecodeError:
                    ev = {"event": "raw", "line": line}
                self.history.append(ev)
                self._events.put(ev)
        finally:
            self._events.put(None)

    def send(self, payload: dict[str, Any]) -> None:
        assert self.proc.stdin is not None
        encoded = (json.dumps(payload, separators=(",", ":")) + "\n").encode("utf-8")
        self.proc.stdin.write(encoded)
        self.proc.stdin.flush()

    def _next_id(self, prefix: str) -> str:
        self._seq += 1
        return f"{prefix}-{self._seq}"

    def wait_event(self, predicate, *, timeout_s: float, label: str) -> dict[str, Any]:
        deadline = time.monotonic() + timeout_s
        while True:
            rem = deadline - time.monotonic()
            if rem <= 0:
                raise TimeoutError(f"serve-control timed out waiting for {label}")
            try:
                ev = self._events.get(timeout=min(rem, 0.5))
            except queue.Empty:
                continue
            if ev is None:
                raise RuntimeError(f"serve-control exited before {label} (rc={self.proc.poll()})")
            if predicate(ev):
                return ev

    def wait_ready(self, timeout_s: float = 90.0) -> dict[str, Any]:
        ev = self.wait_event(lambda e: e.get("event") in ("ready", "error"), timeout_s=timeout_s, label="ready")
        if ev.get("event") == "error":
            raise RuntimeError(f"serve-control preload error: {ev}")
        return ev

    def host(
        self,
        port: int,
        *,
        game_name: str = "Harness",
        difficulty: str = "hell",
        hardcore: bool = False,
        classic: bool = False,
        seats: int = 2,
        game_seed: int | None = None,
        timeout_s: float = 60.0,
    ) -> dict[str, Any]:
        req_id = self._next_id("host")
        cmd: dict[str, Any] = {
            "cmd": "host",
            "id": req_id,
            "listen": f"127.0.0.1:{port}",
            "seats": seats,
            "game": {
                "name": game_name,
                "difficulty": difficulty,
                "hardcore": hardcore,
                "classic": classic,
            },
        }
        if game_seed is not None:
            cmd["game_seed"] = game_seed
        self.send(cmd)
        ev = self.wait_event(
            lambda e: e.get("id") == req_id and e.get("event") in ("listening", "error"),
            timeout_s=timeout_s,
            label=f"listening on {port}",
        )
        if ev.get("event") == "error":
            raise RuntimeError(f"serve-control host error: {ev}")
        return ev

    def wait_player_joined(self, name: str, *, timeout_s: float = 120.0) -> dict[str, Any]:
        target = name.lower()
        return self.wait_event(
            lambda e: e.get("event") == "player"
            and e.get("kind") == "joined"
            and str(e.get("name", "")).lower() == target,
            timeout_s=timeout_s,
            label=f"player {name} joined",
        )

    def shutdown(self, timeout_s: float = 20.0) -> int:
        try:
            if self.proc.poll() is None and self.proc.stdin is not None:
                self.send({"cmd": "shutdown"})
                try:
                    self.wait_event(lambda e: e.get("event") == "bye", timeout_s=timeout_s, label="bye")
                except (TimeoutError, RuntimeError):
                    pass
                self.proc.stdin.close()
        except OSError:
            pass
        try:
            rc = self.proc.wait(timeout=timeout_s)
        except subprocess.TimeoutExpired:
            self.proc.kill()
            rc = self.proc.wait(timeout=5)
        self._reader.join(timeout=2)
        self._events_file.close()
        self._stderr_file.close()
        return rc
