#!/usr/bin/env python3
"""Pi 实机短时验收：临时启动真实采集，结束后发送 Ctrl-C 信号并检查释放。"""

import argparse
import hashlib
import http.client
import json
import os
from pathlib import Path
import signal
import socket
import subprocess
import tempfile
import time
import tomllib

from smoke import eventually, frame, get, status


PROJECT = Path(__file__).resolve().parents[1]


def run(config_path, seconds):
    config = tomllib.loads(config_path.read_text(encoding="utf-8"))
    assert config["capture"]["source"] == "rpicam", "实机验收需要 rpicam 输入"
    address, port_text = config["server"]["listen"].rsplit(":", 1)
    port = int(port_text)
    base = f"http://{address}:{port}"
    binary = PROJECT / "target/release/catfriend-video"
    report = {}
    with tempfile.TemporaryFile() as log:
        child = subprocess.Popen(
            [str(binary), "--config", str(config_path)],
            stdout=log, stderr=subprocess.STDOUT,
        )
        camera_pids = []
        connection = None
        response = None
        try:
            def ready():
                if child.poll() is not None:
                    raise AssertionError(f"服务提前退出：{child.returncode}")
                current = status(base)
                return current if current["healthy"] else None

            initial = eventually(ready, timeout=20)
            assert initial["source"] == "rpicam"
            assert get(base, "/")[0] == 200
            snapshot = get(base, "/snapshot.jpg")
            assert snapshot[1]["Content-Type"] == "image/jpeg"
            assert snapshot[2][:2] == b"\xff\xd8" and snapshot[2][-2:] == b"\xff\xd9"
            camera_pids = [
                int(pid) for pid in subprocess.check_output(
                    ["pgrep", "-P", str(child.pid), "-x", "rpicam-vid"], text=True
                ).split()
            ]
            assert len(camera_pids) == 1, "没有检测到唯一的 rpicam 子进程"
            print(f"真实采集已启动：{base}，将验证 {seconds:g} 秒", flush=True)
            connection = http.client.HTTPConnection(address, port, timeout=5)
            connection.request("GET", "/stream.mjpg")
            response = connection.getresponse()
            assert response.status == 200
            count = 0
            total_bytes = 0
            hashes = set()
            previous = 0
            start = time.monotonic()
            while time.monotonic() - start < seconds:
                sequence, digest, length = frame(response)
                assert sequence > previous
                previous = sequence
                count += 1
                total_bytes += length
                hashes.add(digest)
            elapsed = time.monotonic() - start
            current = ready()
            assert current and current["frame_sequence"] > initial["frame_sequence"]
            report = {
                "source": current["source"],
                "resolution": [current["width"], current["height"]],
                "configured_fps": current["configured_fps"],
                "received_frames": count,
                "elapsed_seconds": round(elapsed, 2),
                "received_fps": round((count - 1) / elapsed, 2),
                "jpeg_mbps": round(total_bytes * 8 / elapsed / 1_000_000, 3),
                "distinct_jpegs": len(hashes),
                "source_measured_fps": round(current["measured_fps"], 2),
                "healthy": current["healthy"],
                "camera_process_count": len(camera_pids),
                "snapshot_sha256": hashlib.sha256(snapshot[2]).hexdigest(),
            }
        finally:
            if response:
                response.close()
            if connection:
                connection.close()
            if child.poll() is None:
                child.send_signal(signal.SIGINT)
                try:
                    child.wait(timeout=8)
                except subprocess.TimeoutExpired:
                    child.kill()
                    child.wait(timeout=3)
                    raise AssertionError("Ctrl-C 后主程序未退出")
            log.seek(0)
            diagnostics = log.read().decode(errors="replace")
            if child.returncode != 0:
                print(diagnostics)
                raise AssertionError(f"视频程序退出失败：{child.returncode}")
            for pid in camera_pids:
                try:
                    os.kill(pid, 0)
                except ProcessLookupError:
                    continue
                raise AssertionError(f"采集子进程未释放：{pid}")
            with socket.socket() as probe:
                probe.settimeout(2)
                assert probe.connect_ex((address, port)) != 0, "停止后视频端口仍在监听"
            report["stopped_cleanly"] = True
    print(json.dumps(report, ensure_ascii=False), flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--config", type=Path, default=PROJECT / "config/pi.toml")
    parser.add_argument("--seconds", type=float, default=20)
    args = parser.parse_args()
    if not 1 <= args.seconds <= 60:
        parser.error("--seconds 必须在 1..=60")
    run(args.config.resolve(), args.seconds)
