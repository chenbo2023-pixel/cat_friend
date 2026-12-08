from __future__ import annotations

from datetime import datetime
import logging
import os
from pathlib import Path
import re
import threading
import time
from typing import Iterator

import cv2

from .config import SourceConfig
from .models import Frame

logger = logging.getLogger(__name__)

_RECORDING_TS_RE = re.compile(
    r"(\d{4})-(\d{2})-(\d{2})_(\d{2})-(\d{2})-(\d{2})(?:-(\d{1,6}))?"
)


def parse_recording_start_ms(path: Path) -> int:
    """Parse MediaMTX recording filename timestamp (local time) into epoch ms."""
    match = _RECORDING_TS_RE.search(path.stem)
    if match:
        year, month, day, hour, minute, second = (int(match.group(i)) for i in range(1, 7))
        frac = match.group(7) or "0"
        microsecond = int(frac.ljust(6, "0")[:6])
        dt = datetime(year, month, day, hour, minute, second, microsecond)
        return int(dt.timestamp() * 1000)
    try:
        return int(path.stat().st_mtime * 1000)
    except OSError:
        return int(time.time() * 1000)


class Mp4Source:
    """Offline frame source reading a single MP4 file or a directory of MP4 files."""

    def __init__(self, path: str | Path, target_fps: float) -> None:
        self._path = Path(path)
        self._target_fps = target_fps

    def _resolve_files(self) -> list[Path]:
        if self._path.is_dir():
            files = sorted(p for p in self._path.iterdir() if p.suffix.lower() == ".mp4")
            if not files:
                raise FileNotFoundError(f"no .mp4 files found in {self._path}")
            return files
        if not self._path.exists():
            raise FileNotFoundError(f"mp4 file not found: {self._path}")
        return [self._path]

    def frames(self, stop_event: threading.Event) -> Iterator[Frame]:
        for vp in self._resolve_files():
            if stop_event.is_set():
                return
            cap = cv2.VideoCapture(str(vp))
            if not cap.isOpened():
                logger.warning("无法打开录像文件，跳过: %s", vp)
                continue
            try:
                native_fps = cap.get(cv2.CAP_PROP_FPS) or 15.0
                if native_fps <= 0 or native_fps > 120:
                    native_fps = 15.0
                step = max(1, int(round(native_fps / self._target_fps)))
                base_ms = parse_recording_start_ms(vp)
                logger.info(
                    "读取录像 %s (native_fps=%.1f, step=%d, base_ms=%d)",
                    vp.name,
                    native_fps,
                    step,
                    base_ms,
                )
                idx = 0
                while not stop_event.is_set():
                    ok, img = cap.read()
                    if not ok:
                        break
                    if idx % step == 0:
                        ts_ms = base_ms + int(round((idx / native_fps) * 1000.0))
                        yield Frame(ts_ms=ts_ms, image=img, source_name=vp.name)
                    idx += 1
            finally:
                cap.release()


class RtspSource:
    """Realtime RTSP source with a dedicated grabber thread keeping only the latest frame."""

    def __init__(self, rtsp_url: str, target_fps: float, reconnect_secs: float = 2.0) -> None:
        self._rtsp_url = rtsp_url
        self._target_fps = target_fps
        self._reconnect_secs = reconnect_secs
        self._lock = threading.Lock()
        self._latest_frame: Frame | None = None
        self._latest_seq: int = 0

    def _grab_loop(self, stop_event: threading.Event) -> None:
        # Prefer TCP transport and a 5s socket timeout so broken streams reconnect promptly.
        os.environ.setdefault("OPENCV_FFMPEG_CAPTURE_OPTIONS", "rtsp_transport;tcp|stimeout;5000000")
        while not stop_event.is_set():
            logger.info("连接 RTSP 流: %s", self._rtsp_url)
            cap = cv2.VideoCapture(self._rtsp_url, cv2.CAP_FFMPEG)
            cap.set(cv2.CAP_PROP_BUFFERSIZE, 1)
            if not cap.isOpened():
                cap.release()
                logger.warning("RTSP 打开失败，%.1f 秒后重试", self._reconnect_secs)
                stop_event.wait(self._reconnect_secs)
                continue
            logger.info("RTSP 已连接: %s", self._rtsp_url)
            try:
                while not stop_event.is_set():
                    ok, img = cap.read()
                    if not ok or img is None:
                        logger.warning("RTSP 读帧中断，准备重连")
                        break
                    now_ms = int(time.time() * 1000)
                    with self._lock:
                        self._latest_frame = Frame(ts_ms=now_ms, image=img, source_name="rtsp")
                        self._latest_seq += 1
            finally:
                cap.release()
            if not stop_event.is_set():
                stop_event.wait(self._reconnect_secs)

    def frames(self, stop_event: threading.Event) -> Iterator[Frame]:
        thread = threading.Thread(target=self._grab_loop, args=(stop_event,), daemon=True)
        thread.start()
        interval = 1.0 / self._target_fps
        last_seq = 0
        next_tick = time.monotonic()
        try:
            while not stop_event.is_set():
                now = time.monotonic()
                if now < next_tick:
                    stop_event.wait(min(next_tick - now, 0.2))
                    continue

                frame: Frame | None = None
                with self._lock:
                    if self._latest_seq != last_seq and self._latest_frame is not None:
                        frame = self._latest_frame
                        last_seq = self._latest_seq

                if frame is None:
                    stop_event.wait(0.05)
                    continue

                next_tick = time.monotonic() + interval
                yield frame
        finally:
            stop_event.set()
            thread.join(timeout=3.0)


def build_source(cfg: SourceConfig) -> RtspSource | Mp4Source:
    if cfg.type == "rtsp":
        return RtspSource(
            rtsp_url=cfg.rtsp_url,
            target_fps=cfg.target_fps,
            reconnect_secs=cfg.reconnect_secs,
        )
    if cfg.type == "mp4":
        return Mp4Source(path=cfg.mp4_path, target_fps=cfg.target_fps)
    raise ValueError(f"unsupported source.type: {cfg.type}")
