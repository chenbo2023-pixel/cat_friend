from __future__ import annotations

from dataclasses import dataclass, field
import logging
import math
from typing import Any

from .config import TrackerConfig
from .models import AnnotationItem, Detection
from .sink import EventSink

logger = logging.getLogger(__name__)

_MAX_ASSOC_DIST = 0.35


@dataclass
class _ActiveTrack:
    event_id: int | None
    start_ms: int
    last_seen_ms: int
    last_flush_ms: int
    last_cx: float
    last_cy: float
    peak_conf: float
    total_frames: int
    source_name: str
    pending_annotations: list[AnnotationItem] = field(default_factory=list)


class CatTracker:
    """Single-target presence lifecycle tracker that emits events & trajectory annotations."""

    def __init__(self, cfg: TrackerConfig, model_name: str, sink: EventSink) -> None:
        self._cfg = cfg
        self._model_name = model_name
        self._sink = sink
        self._lost_timeout_ms = int(round(cfg.lost_timeout_secs * 1000.0))
        self._flush_interval_ms = int(round(cfg.flush_interval_secs * 1000.0))

        self._pending: list[tuple[int, Detection, str]] = []
        self._active: _ActiveTrack | None = None
        self.events_created: int = 0
        self.annotations_sent: int = 0

    @property
    def is_active(self) -> bool:
        return self._active is not None

    def _select_detection(self, detections: list[Detection]) -> Detection:
        if len(detections) == 1:
            return detections[0]
        if self._active is not None:
            ref_cx, ref_cy = self._active.last_cx, self._active.last_cy
            nearest = min(
                detections,
                key=lambda d: math.hypot(d.cx - ref_cx, d.cy - ref_cy),
            )
            if math.hypot(nearest.cx - ref_cx, nearest.cy - ref_cy) <= _MAX_ASSOC_DIST:
                return nearest
        return max(detections, key=lambda d: d.confidence)

    @staticmethod
    def _to_annotation(ts_ms: int, det: Detection) -> AnnotationItem:
        extra: dict[str, Any] = {
            "cx": round(det.cx, 5),
            "cy": round(det.cy, 5),
        }
        if det.raw_class_id is not None:
            extra["raw_class_id"] = det.raw_class_id
        return AnnotationItem(
            ts_ms=ts_ms,
            label=det.label,
            x=det.x,
            y=det.y,
            w=det.w,
            h=det.h,
            confidence=det.confidence,
            extra_json=extra,
        )

    def _build_meta(self, track: _ActiveTrack, closed: bool) -> dict[str, Any]:
        return {
            "frames": track.total_frames,
            "peak_conf": round(track.peak_conf, 4),
            "source": track.source_name,
            "status": "closed" if closed else "active",
        }

    def _flush_active(self, force: bool = False) -> None:
        track = self._active
        if track is None:
            return
        if not force:
            enough_items = len(track.pending_annotations) >= self._cfg.flush_batch_size
            enough_time = (track.last_seen_ms - track.last_flush_ms) >= self._flush_interval_ms
            if not (enough_items or enough_time):
                return

        if track.event_id is None:
            track.event_id = self._sink.create_event(
                event_type=self._cfg.event_type,
                model=self._model_name,
                start_ms=track.start_ms,
                end_ms=track.last_seen_ms,
                confidence=track.peak_conf,
                meta_json=self._build_meta(track, closed=False),
            )
            if track.event_id is not None:
                self.events_created += 1

        if track.event_id is None:
            return

        if track.pending_annotations:
            ok = self._sink.add_annotations(track.event_id, track.pending_annotations)
            if ok:
                self.annotations_sent += len(track.pending_annotations)
                track.pending_annotations.clear()

        self._sink.update_event(
            event_id=track.event_id,
            end_ms=track.last_seen_ms,
            confidence=track.peak_conf,
            meta_json=self._build_meta(track, closed=False),
        )
        track.last_flush_ms = track.last_seen_ms

    def _close_active(self) -> None:
        track = self._active
        if track is None:
            return
        self._flush_active(force=True)
        if track.event_id is not None:
            self._sink.update_event(
                event_id=track.event_id,
                end_ms=track.last_seen_ms,
                confidence=track.peak_conf,
                meta_json=self._build_meta(track, closed=True),
            )
            logger.info(
                "结束猫咪出没事件 id=%s (duration=%.1fs, frames=%d, peak_conf=%.2f)",
                track.event_id,
                (track.last_seen_ms - track.start_ms) / 1000.0,
                track.total_frames,
                track.peak_conf,
            )
        self._active = None

    def update(self, ts_ms: int, detections: list[Detection], source_name: str = "") -> None:
        if detections:
            det = self._select_detection(detections)
            if self._active is None:
                self._pending.append((ts_ms, det, source_name))
                if len(self._pending) >= self._cfg.confirm_frames:
                    first_ts, _, first_src = self._pending[0]
                    annotations = [self._to_annotation(t, d) for t, d, _ in self._pending]
                    peak_conf = max(d.confidence for _, d, _ in self._pending)
                    event_id = self._sink.create_event(
                        event_type=self._cfg.event_type,
                        model=self._model_name,
                        start_ms=first_ts,
                        end_ms=ts_ms,
                        confidence=peak_conf,
                        meta_json={
                            "frames": len(annotations),
                            "peak_conf": round(peak_conf, 4),
                            "source": first_src,
                            "status": "active",
                        },
                    )
                    if event_id is not None:
                        self.events_created += 1
                        logger.info(
                            "发现猫咪，创建事件 id=%s (start_ms=%d, conf=%.2f)",
                            event_id,
                            first_ts,
                            peak_conf,
                        )
                    self._active = _ActiveTrack(
                        event_id=event_id,
                        start_ms=first_ts,
                        last_seen_ms=ts_ms,
                        last_flush_ms=ts_ms,
                        last_cx=det.cx,
                        last_cy=det.cy,
                        peak_conf=peak_conf,
                        total_frames=len(annotations),
                        source_name=first_src,
                        pending_annotations=annotations,
                    )
                    self._pending.clear()
                    self._flush_active(force=True)
            else:
                track = self._active
                track.last_seen_ms = max(track.last_seen_ms, ts_ms)
                track.last_cx = det.cx
                track.last_cy = det.cy
                track.peak_conf = max(track.peak_conf, det.confidence)
                track.total_frames += 1
                track.pending_annotations.append(self._to_annotation(ts_ms, det))
                self._flush_active(force=False)
        else:
            if self._pending:
                self._pending.clear()
            if self._active is not None:
                if (ts_ms - self._active.last_seen_ms) >= self._lost_timeout_ms:
                    self._close_active()

    def close(self) -> None:
        self._pending.clear()
        self._close_active()
