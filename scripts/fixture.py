#!/usr/bin/env python3
"""Run the bundled Pinch UI against disposable, interactive fixture data."""

import argparse
from copy import deepcopy
import json
import os
from pathlib import Path
import socketserver
import subprocess
import tempfile
import threading
import time

ROOT = Path(__file__).resolve().parent.parent
SCENARIOS = ("process-list", "empty", "notifications-disabled", "updates-available", "busy")


class Fixture:
    def __init__(self, scenario="process-list"):
        data = json.loads((ROOT / "scripts/fixtures/process-list.json").read_text())
        self.protocol_version = data["protocol_version"]
        self.snapshot = data["snapshot"]
        self.logs = data["logs"]
        self.epoch_ms = data["epoch_ms"]
        self.disk = data["disk"]
        self.process_rules = {p["id"] for p in self.snapshot["processes"]
                              if p["recognized"] and not p["app"]}
        if scenario == "empty":
            self.snapshot.update(processes=[], decisions=[])
            self.disk.update(leftovers=[])
            self.process_rules.clear()
        elif scenario == "notifications-disabled":
            self.snapshot["notifications"] = "disabled"
        elif scenario == "busy":
            self.snapshot["system"].update(cpu_percent=91, memory_used_bytes=16_500_000_000,
                                           memory_available_bytes=680_000_000,
                                           swap_used_bytes=3_200_000_000,
                                           memory_pressure="critical")
            self.snapshot["strain"] = {"since_ms": self.epoch_ms - 90_000, "cause": "memory",
                                       "critical": True}
        elif scenario == "updates-available":
            self.snapshot["updates"].update(enabled=True, can_check=True,
                                           automatic_checks=True, available_version="0.3.0")

    def rebase(self, value):
        shift = int(time.time() * 1000) - self.epoch_ms
        if isinstance(value, dict):
            return {key: (item + shift if key in (
                "started_at_ms", "last_output_ms", "quiet_since_ms",
                "created_at_ms", "sampled_at_ms", "since_ms", "stopped_at_ms", "scanned_at_ms",
                "modified_ms"
            ) and item is not None else self.rebase(item)) for key, item in value.items()}
        if isinstance(value, list):
            return [self.rebase(item) for item in value]
        return value

    def disk_summary(self):
        deletable = [l for l in self.disk["leftovers"] if l["deletable"]]
        return {"scanned_at_ms": self.disk["scanned_at_ms"], "scanning": False,
                "deletable_count": len(deletable),
                "deletable_bytes": sum(l["freeable_bytes"] or 0 for l in deletable)}

    def current(self):
        result = deepcopy(self.snapshot)
        result["disk"] = self.disk_summary()
        for process in result["processes"]:
            process["recognized"] = bool(process["app"]) or process["id"] in self.process_rules
        return self.rebase(result)

    def process(self, target):
        return next((p for p in self.snapshot["processes"]
                     if p["id"] == target or p["name"] == target), None)

    def stop(self, process):
        process.update(status={"state": "exited", "code": None}, metrics=None, ports=[])
        self.snapshot["decisions"] = [d for d in self.snapshot["decisions"]
                                      if d["process"] != process["id"]]
        return {"type": "process", "process": deepcopy(process)}

    def dispatch(self, request):
        kind = request["type"]
        if kind == "snapshot":
            return self.current()
        if kind == "disk":
            return {"type": "disk", "report": self.rebase(deepcopy(self.disk))}
        if kind == "delete_leftovers":
            results = []
            for leftover_id in request["ids"]:
                leftover = next((l for l in self.disk["leftovers"] if l["id"] == leftover_id), None)
                if leftover and leftover["deletable"]:
                    self.disk["leftovers"].remove(leftover)
                    results.append({"id": leftover_id, "result": {"Ok": "Removed"}})
                else:
                    results.append({"id": leftover_id, "result": {"Err": "Not safe to remove"}})
            return {"type": "leftovers_deleted", "results": results}
        if kind == "hello":
            return {"type": "hello", "version": self.protocol_version}
        if kind == "logs":
            process = self.process(request["name"])
            return {"type": "logs", "text": self.logs.get(process["name"], "") if process else ""}
        if kind in ("recognize", "unrecognize", "stop_discovered"):
            process = self.process(request["process"]["id"])
            if not process or process["origin"] != "unmanaged" or process["status"]["state"] == "exited":
                return {"type": "error", "message": "Fixture process is no longer running."}
            if kind == "stop_discovered":
                return self.stop(process)
            if kind == "recognize":
                self.process_rules.add(process["id"])
            else:
                self.process_rules.discard(process["id"])
        elif kind == "answer":
            decision = next((d for d in self.snapshot["decisions"] if d["id"] == request["decision"]), None)
            if not decision:
                return {"type": "error", "message": "Fixture decision is already resolved."}
            process = self.process(decision["process"])
            if request["answer"] == "kill":
                self.stop(process)
            else:
                process["status"] = {"state": "running"}
                self.snapshot["decisions"].remove(decision)
        elif kind in ("stop", "restart", "clear"):
            process = self.process(request["name"])
            if not process or process["origin"] != "managed":
                return {"type": "error", "message": "No matching managed fixture process."}
            if kind == "stop":
                return self.stop(process)
            if kind == "clear":
                self.snapshot["processes"].remove(process)
            else:
                process.update(status={"state": "running"}, started_at_ms=self.epoch_ms,
                               metrics={"cpu_percent": 0, "memory_bytes": 80 * 1024**2})
                self.snapshot["decisions"] = [d for d in self.snapshot["decisions"]
                                              if d["process"] != process["id"]]
                return {"type": "process", "process": deepcopy(process)}
        elif kind == "terminate_app":
            apps = self.snapshot["apps"]
            match = [a for a in apps if (a.get("close") or {}).get("pid") == request["pid"]]
            if not match:
                return {"type": "error", "message": "Fixture app is no longer listed."}
            apps.remove(match[0])
        elif kind == "stop_workload":
            workload = next((w for w in self.snapshot["workloads"] if w["id"] == request["id"]), None)
            if not workload:
                return {"type": "error", "message": "Fixture workload is no longer listed."}
            self.snapshot["workloads"].remove(workload)
            process = workload["process"] and self.process(workload["process"])
            if process:
                self.stop(process)
            self.snapshot["stopped_workloads"].insert(0, {
                "workload": workload, "stopped_at_ms": self.epoch_ms,
                "strain": (self.snapshot["strain"] or {}).get("cause")})
        elif kind == "set_automatic_update_checks":
            self.snapshot["updates"]["automatic_checks"] = request["enabled"]
        elif kind == "set_settings":
            self.snapshot["settings"] = request["settings"]
        elif kind not in ("shutdown", "check_for_updates"):
            return {"type": "error", "message": f"Fixture engine does not implement {kind}."}
        return {"type": "ok"}


class FixtureServer(socketserver.UnixStreamServer):
    def __init__(self, path, fixture, verbose=False):
        self.fixture = fixture
        self.verbose = verbose
        super().__init__(str(path), FixtureHandler)


class FixtureHandler(socketserver.StreamRequestHandler):
    def handle(self):
        self.connection.settimeout(2)
        try:
            request = json.loads(self.rfile.readline(65536))
            if self.server.verbose:
                print(f"Fixture request: {request.get('type', 'invalid')}", flush=True)
            response = self.server.fixture.dispatch(request)
        except (ValueError, KeyError, TypeError) as error:
            response = {"type": "error", "message": f"Invalid fixture request: {error}"}
        self.wfile.write((json.dumps(response) + "\n").encode())


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--scenario", choices=SCENARIOS, default="process-list")
    parser.add_argument("--app", type=Path, default=Path.home() / "Applications/Pinch.app")
    parser.add_argument("--serve-only", action="store_true", help="Print the isolated socket directory without launching the UI")
    parser.add_argument("--verbose", action="store_true", help="Print received request types")
    args = parser.parse_args()
    binary = args.app.expanduser().resolve() / "Contents/MacOS/pinch-ui"
    if not args.serve_only and not binary.is_file():
        parser.error(f"No bundled UI at {binary}; build/install Pinch or pass --app dist/Pinch.app")
    with tempfile.TemporaryDirectory(prefix="pinch-fixture-") as directory:
        home = Path(directory)
        (home / "onboarded").touch()
        with FixtureServer(home / "pinchd.sock", Fixture(args.scenario), args.verbose) as server:
            thread = threading.Thread(target=server.serve_forever, daemon=True)
            thread.start()
            ui = None
            print(f"Fixture: {args.scenario}\nPINCH_HOME={directory}\nCtrl-C closes this fixture session.", flush=True)
            try:
                if args.serve_only:
                    thread.join()
                else:
                    ui = subprocess.Popen([str(binary), "--dev"], env=dict(os.environ, PINCH_HOME=directory), start_new_session=True)
                    ui.wait()
            except KeyboardInterrupt:
                pass
            finally:
                if ui is not None and ui.poll() is None:
                    ui.terminate()
                    try:
                        ui.wait(timeout=5)
                    except subprocess.TimeoutExpired:
                        ui.kill()
                        ui.wait(timeout=5)
                server.shutdown()
                thread.join()


if __name__ == "__main__":
    main()
