"""Run a benchmark and save Argus CPU and disk snapshots to target/."""

import csv
import json
import subprocess
import sys
import time
from datetime import datetime
from itertools import count
from pathlib import Path

ARGUS = r"C:\Program Files\Argus\argus.exe"
DISK_FIELDS = ("index", "activePercent", "readKiBps", "writeKiBps", "responseMs")


def monitor(server, csv_file, command):
    ids = count(1)

    def call(method, **params):
        request = {"jsonrpc": "2.0", "method": method, "params": params}
        if method != "notifications/initialized":
            request["id"] = next(ids)
        server.stdin.write(json.dumps(request).encode() + b"\n")
        server.stdin.flush()
        if "id" in request:
            for line in server.stdout:
                response = json.loads(line)
                if response.get("id") == request["id"]:
                    return response["result"]
            raise RuntimeError("Argus MCP disconnected")

    call("initialize", protocolVersion="2025-03-26", capabilities={},
         clientInfo={"name": "primocche-monitor", "version": "1.0"})
    call("notifications/initialized")
    writer = csv.writer(csv_file)
    writer.writerow(["phase", "sampledAt", "cpuPercent", "kernelPercent", "volumes", *DISK_FIELDS])
    last = None

    def sample(phase):
        nonlocal last
        result = call("tools/call", name="get_overview", arguments={})
        if result.get("isError"):
            raise RuntimeError("Argus get_overview failed")
        data = json.loads(result["content"][0]["text"])
        if data["sampledAt"] == last:
            return False
        last = data["sampledAt"]
        cpu = data["cpu"]
        for disk in data["disks"]:
            writer.writerow([phase, last, cpu["usagePercent"], cpu["kernelPercent"],
                             " ".join(disk["volumes"]), *(disk[k] for k in DISK_FIELDS)])
        csv_file.flush()
        return True

    sample("before")
    with subprocess.Popen(command) as child:
        while child.poll() is None:
            try:
                child.wait(timeout=1)
            except subprocess.TimeoutExpired:
                sample("running")
        # Argus refreshes approximately every five seconds on this host.
        for _ in range(7):
            if sample("after"):
                break
            time.sleep(1)
        return child.returncode


if __name__ == "__main__":
    if len(sys.argv) < 2:
        sys.exit("usage: python tools/monitor.py PROGRAM [ARGS...]")
    path = Path(__file__).resolve().parents[1] / "target" / f"argus-{datetime.now():%Y%m%d-%H%M%S-%f}.csv"
    path.parent.mkdir(exist_ok=True)
    print(path, file=sys.stderr)
    with path.open("x", newline="", encoding="utf-8") as output, subprocess.Popen(
        [ARGUS, "--mcp"], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
        creationflags=subprocess.CREATE_NO_WINDOW,
    ) as server:
        try:
            sys.exit(monitor(server, output, sys.argv[1:]))
        finally:
            server.stdin.close()
            try:
                server.wait(timeout=2)
            except subprocess.TimeoutExpired:
                server.kill()
