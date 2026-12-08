from __future__ import annotations

import argparse
import logging
import signal
import threading
import time

from .config import AppConfig, load_config
from .detector import YoloDetector
from .sink import build_sink
from .source import build_source
from .tracker import CatTracker

logger = logging.getLogger("catfriend_ai")


def _parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description="CatFriend independent AI detection worker")
    parser.add_argument("--config", type=str, default=None, help="Path to TOML config file")
    parser.add_argument("--rtsp", type=str, default=None, help="Override RTSP URL and use rtsp source")
    parser.add_argument("--mp4", type=str, default=None, help="Override MP4 file/dir and use mp4 source")
    parser.add_argument("--model", type=str, default=None, help="Override YOLO model path")
    parser.add_argument("--imgsz", type=int, default=None, help="Override inference image size")
    parser.add_argument("--conf", type=float, default=None, help="Override confidence threshold")
    parser.add_argument("--fps", type=float, default=None, help="Override target inference FPS")
    parser.add_argument("--sink", choices=("http", "jsonl", "both"), default=None, help="Override sink type")
    parser.add_argument("--api-url", type=str, default=None, help="Override HTTP API base URL")
    parser.add_argument("--jsonl", type=str, default=None, help="Override JSONL output path")
    parser.add_argument("--log-level", type=str, default="INFO", help="Logging level")
    return parser.parse_args(argv)


def _apply_overrides(cfg: AppConfig, args: argparse.Namespace) -> AppConfig:
    if args.rtsp:
        cfg.source.type = "rtsp"
        cfg.source.rtsp_url = args.rtsp
    if args.mp4:
        cfg.source.type = "mp4"
        cfg.source.mp4_path = args.mp4
    if args.model:
        cfg.detector.model = args.model
    if args.imgsz is not None:
        cfg.detector.imgsz = args.imgsz
    if args.conf is not None:
        cfg.detector.conf = args.conf
    if args.fps is not None:
        cfg.source.target_fps = args.fps
    if args.sink:
        cfg.sink.type = args.sink
    if args.api_url:
        cfg.sink.api_base_url = args.api_url
    if args.jsonl:
        cfg.sink.jsonl_path = args.jsonl
    cfg.validate()
    return cfg


def run(cfg: AppConfig) -> int:
    stop_event = threading.Event()

    def _handle_signal(signum: int, _frame: object) -> None:
        logger.info("收到退出信号 (%s)，正在安全收尾...", signum)
        stop_event.set()

    signal.signal(signal.SIGINT, _handle_signal)
    signal.signal(signal.SIGTERM, _handle_signal)

    detector = YoloDetector(cfg.detector)
    sink = build_sink(cfg.sink)
    tracker = CatTracker(cfg.tracker, detector.model_name, sink)
    source = build_source(cfg.source)

    frames_processed = 0
    infer_ms_sum = 0.0
    last_stat_t = time.monotonic()

    try:
        for frame in source.frames(stop_event):
            t0 = time.perf_counter()
            detections = detector.detect(frame.image)
            infer_ms = (time.perf_counter() - t0) * 1000.0
            tracker.update(frame.ts_ms, detections, frame.source_name)

            frames_processed += 1
            infer_ms_sum += infer_ms

            now = time.monotonic()
            if now - last_stat_t >= 30.0:
                avg_ms = infer_ms_sum / max(1, frames_processed)
                logger.info(
                    "运行统计: frames=%d, avg_infer=%.1fms, events=%d, annotations=%d, active=%s",
                    frames_processed,
                    avg_ms,
                    tracker.events_created,
                    tracker.annotations_sent,
                    tracker.is_active,
                )
                last_stat_t = now
    finally:
        tracker.close()
        sink.close()
        avg_ms = infer_ms_sum / max(1, frames_processed)
        logger.info(
            "catfriend-ai 已退出: frames=%d, avg_infer=%.1fms, events=%d, annotations=%d",
            frames_processed,
            avg_ms,
            tracker.events_created,
            tracker.annotations_sent,
        )
    return 0


def main(argv: list[str] | None = None) -> int:
    args = _parse_args(argv)
    logging.basicConfig(
        level=getattr(logging, args.log_level.upper(), logging.INFO),
        format="%(asctime)s %(levelname)s [%(name)s] %(message)s",
    )
    cfg = _apply_overrides(load_config(args.config), args)
    return run(cfg)


if __name__ == "__main__":
    raise SystemExit(main())
