#!/usr/bin/env python3
"""From Mac: own one foreground Pi service, verify real browser decoding, then stop it."""
import argparse
import json
import os
from pathlib import Path
import shlex
import signal
import subprocess
import threading
import time
import urllib.request

parser = argparse.ArgumentParser()
parser.add_argument("--ssh", default="cat-pi")
parser.add_argument("--url", default="http://10.0.0.3:8090")
parser.add_argument("--project", default="/home/cat/cat_friend/设备端服务/catfriend-video")
parser.add_argument("--seconds", type=int, default=20)
parser.add_argument("--log", default="/tmp/catfriend-webrtc-pi-service.log")
args = parser.parse_args()
project = Path(__file__).resolve().parents[1]
ssh = ["ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=8", args.ssh]
command = (
    f"cd {shlex.quote(args.project)} && "
    "printf '%s\\n' \"$$\" && "
    "exec env RUST_LOG=debug ./target/release/catfriend-video "
    "--config config/pi.webrtc.local.toml"
)
service = subprocess.Popen(ssh + [command], stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
pid = None
drain = None

def remote(command):
    return subprocess.run(ssh + [command], capture_output=True, text=True, timeout=15, check=True).stdout

try:
    first = service.stdout.readline().strip()
    if not first.isdecimal():
        raise RuntimeError(f"SSH did not start a service: {first}")
    pid = int(first)
    def copy_output():
        with open(args.log, "w", encoding="utf-8") as log:
            for line in service.stdout:
                log.write(line)
                log.flush()
    drain = threading.Thread(target=copy_output, daemon=True)
    drain.start()
    deadline = time.monotonic() + 25
    while time.monotonic() < deadline:
        if service.poll() is not None:
            raise RuntimeError(f"Pi service exited: inspect {args.log}")
        try:
            with urllib.request.urlopen(args.url + "/api/status", timeout=2) as response:
                status = json.load(response)
            if status["mode"] == "webrtc" and status["healthy"]:
                print(json.dumps({"pi_status": status}, ensure_ascii=False), flush=True)
                break
        except OSError:
            pass
        time.sleep(0.2)
    else:
        raise RuntimeError(f"Pi media did not become healthy: inspect {args.log}")
    print(remote(
        f"ps -o pid,ppid,pcpu,rss,args --ppid {pid}; "
        f"camera_pid=$(pgrep -P {pid} rpicam-vid); "
        'if test -n "$camera_pid"; then ls -l "/proc/$camera_pid/fd"; fi; '
        "ss -lntup | grep -E ':(8090|8554|8889|9997|8189)\\b'"
    ), flush=True)
    subprocess.run(
        ["node", str(project / "tests/webrtc_smoke.cjs"), args.url],
        env={**os.environ, "CATFRIEND_SMOKE_SECONDS": str(args.seconds)},
        timeout=args.seconds + 60, check=True,
    )
finally:
    if pid is not None and service.poll() is None:
        remote(f"kill -{signal.SIGINT.value} {pid}")
    try:
        service.wait(timeout=15)
    except subprocess.TimeoutExpired:
        service.terminate()
        service.wait(timeout=5)
    if drain is not None:
        drain.join(timeout=3)
    if pid is not None:
        remote(
            "python3 -c "
            + shlex.quote(
                "import socket; "
                "ports=[8090,8554,8889,9997]; "
                "assert all(socket.socket().connect_ex(('10.0.0.3' if p==8090 else '127.0.0.1',p)) != 0 for p in ports); "
                "s=socket.socket(socket.AF_INET,socket.SOCK_DGRAM); s.bind(('10.0.0.3',8189)); "
                "print('Pi TCP/UDP ports released')"
            )
        )
        print("Pi foreground service stopped; camera/media ports released", flush=True)