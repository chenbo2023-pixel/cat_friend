from __future__ import annotations

from dataclasses import dataclass, field
from pathlib import Path
import tomllib


@dataclass(slots=True)
class SourceConfig:
    type: str = "rtsp"
    rtsp_url: str = "rtsp://127.0.0.1:8554/live"
    mp4_path: str = ""
    target_fps: float = 2.0
    reconnect_secs: float = 2.0


@dataclass(slots=True)
class DetectorConfig:
    model: str = "yolo11n.pt"
    model_name: str = ""
    imgsz: int = 640
    conf: float = 0.35
    target_classes: list[int] = field(default_factory=lambda: [15, 16])
    output_label: str = "cat"

    @property
    def resolved_model_name(self) -> str:
        if self.model_name.strip():
            return self.model_name.strip()
        p = Path(self.model)
        return p.stem if p.suffix else p.name


@dataclass(slots=True)
class TrackerConfig:
    event_type: str = "cat_presence"
    confirm_frames: int = 2
    lost_timeout_secs: float = 10.0
    flush_interval_secs: float = 3.0
    flush_batch_size: int = 20


@dataclass(slots=True)
class SinkConfig:
    type: str = "http"
    api_base_url: str = "http://127.0.0.1:8091"
    timeout_secs: float = 5.0
    jsonl_path: str = "catfriend-ai-events.jsonl"


@dataclass(slots=True)
class AppConfig:
    source: SourceConfig = field(default_factory=SourceConfig)
    detector: DetectorConfig = field(default_factory=DetectorConfig)
    tracker: TrackerConfig = field(default_factory=TrackerConfig)
    sink: SinkConfig = field(default_factory=SinkConfig)

    def validate(self) -> None:
        if self.source.type not in ("rtsp", "mp4"):
            raise ValueError(f"unsupported source.type: {self.source.type}")
        if self.source.type == "rtsp" and not self.source.rtsp_url.strip():
            raise ValueError("source.rtsp_url is required when source.type == 'rtsp'")
        if self.source.type == "mp4" and not self.source.mp4_path.strip():
            raise ValueError("source.mp4_path is required when source.type == 'mp4'")
        if self.source.target_fps <= 0:
            raise ValueError("source.target_fps must be > 0")
        if self.detector.imgsz < 64:
            raise ValueError("detector.imgsz must be >= 64")
        if not (0.0 < self.detector.conf <= 1.0):
            raise ValueError("detector.conf must be in (0, 1]")
        if self.tracker.confirm_frames < 1:
            raise ValueError("tracker.confirm_frames must be >= 1")
        if self.tracker.lost_timeout_secs <= 0:
            raise ValueError("tracker.lost_timeout_secs must be > 0")
        if self.sink.type not in ("http", "jsonl", "both"):
            raise ValueError(f"unsupported sink.type: {self.sink.type}")


def load_config(path: str | Path | None) -> AppConfig:
    if path is None:
        return AppConfig()
    data = tomllib.loads(Path(path).read_text(encoding="utf-8"))
    src = data.get("source", {})
    det = data.get("detector", {})
    trk = data.get("tracker", {})
    snk = data.get("sink", {})
    cfg = AppConfig(
        source=SourceConfig(**src),
        detector=DetectorConfig(**det),
        tracker=TrackerConfig(**trk),
        sink=SinkConfig(**snk),
    )
    cfg.validate()
    return cfg
