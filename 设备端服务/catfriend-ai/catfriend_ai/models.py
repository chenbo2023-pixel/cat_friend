from __future__ import annotations

from dataclasses import dataclass, field
from typing import Any


@dataclass(slots=True)
class Frame:
    ts_ms: int
    image: Any  # numpy.ndarray (BGR)
    source_name: str = ""


@dataclass(slots=True)
class Detection:
    label: str
    x: float  # normalized [0, 1] top-left x
    y: float  # normalized [0, 1] top-left y
    w: float  # normalized [0, 1] width
    h: float  # normalized [0, 1] height
    confidence: float
    raw_class_id: int | None = None

    @property
    def cx(self) -> float:
        return self.x + self.w * 0.5

    @property
    def cy(self) -> float:
        return self.y + self.h * 0.5


@dataclass(slots=True)
class AnnotationItem:
    ts_ms: int
    label: str
    x: float
    y: float
    w: float
    h: float
    confidence: float
    extra_json: dict[str, Any] = field(default_factory=dict)

    def to_api_dict(self) -> dict[str, Any]:
        payload: dict[str, Any] = {
            "ts_ms": self.ts_ms,
            "label": self.label,
            "x": round(self.x, 5),
            "y": round(self.y, 5),
            "w": round(self.w, 5),
            "h": round(self.h, 5),
            "confidence": round(self.confidence, 4),
        }
        if self.extra_json:
            payload["extra_json"] = self.extra_json
        return payload
