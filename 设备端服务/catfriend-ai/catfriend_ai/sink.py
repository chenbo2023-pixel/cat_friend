from __future__ import annotations

from abc import ABC, abstractmethod
import json
import logging
from pathlib import Path
from typing import Any
from urllib import error as urlerror, request as urlrequest

from .config import SinkConfig
from .models import AnnotationItem

logger = logging.getLogger(__name__)


class EventSink(ABC):
    @abstractmethod
    def create_event(
        self,
        *,
        event_type: str,
        model: str,
        start_ms: int,
        end_ms: int,
        confidence: float,
        meta_json: dict[str, Any],
    ) -> int | None: ...

    @abstractmethod
    def update_event(
        self,
        *,
        event_id: int,
        end_ms: int,
        confidence: float,
        meta_json: dict[str, Any],
    ) -> bool: ...

    @abstractmethod
    def add_annotations(self, event_id: int, items: list[AnnotationItem]) -> bool: ...

    def close(self) -> None:
        return None


class HttpSink(EventSink):
    """HTTP sink targeting catfriend-video playback API (127.0.0.1:8091)."""

    def __init__(self, api_base_url: str, timeout_secs: float = 5.0) -> None:
        self._base = api_base_url.rstrip("/")
        self._timeout = timeout_secs

    def _post_json(self, path: str, payload: Any) -> dict[str, Any] | None:
        url = f"{self._base}{path}"
        body = json.dumps(payload, ensure_ascii=False).encode("utf-8")
        req = urlrequest.Request(
            url,
            data=body,
            headers={"Content-Type": "application/json"},
            method="POST",
        )
        try:
            with urlrequest.urlopen(req, timeout=self._timeout) as resp:
                raw = resp.read().decode("utf-8")
                return json.loads(raw) if raw else {}
        except (urlerror.URLError, TimeoutError, json.JSONDecodeError) as exc:
            logger.warning("HTTP 上报失败 %s: %s", url, exc)
            return None

    def create_event(
        self,
        *,
        event_type: str,
        model: str,
        start_ms: int,
        end_ms: int,
        confidence: float,
        meta_json: dict[str, Any],
    ) -> int | None:
        res = self._post_json(
            "/api/events",
            {
                "event_type": event_type,
                "model": model,
                "start_ms": start_ms,
                "end_ms": end_ms,
                "confidence": round(confidence, 4),
                "meta_json": meta_json,
            },
        )
        if not isinstance(res, dict) or "id" not in res:
            return None
        return int(res["id"])

    def update_event(
        self,
        *,
        event_id: int,
        end_ms: int,
        confidence: float,
        meta_json: dict[str, Any],
    ) -> bool:
        res = self._post_json(
            "/api/events",
            {
                "id": event_id,
                "end_ms": end_ms,
                "confidence": round(confidence, 4),
                "meta_json": meta_json,
            },
        )
        return res is not None

    def add_annotations(self, event_id: int, items: list[AnnotationItem]) -> bool:
        if not items:
            return True
        res = self._post_json(
            f"/api/events/{event_id}/annotations",
            [item.to_api_dict() for item in items],
        )
        return res is not None


class JsonlSink(EventSink):
    """Local JSONL sink for offline evaluation and debugging."""

    def __init__(self, path: str | Path) -> None:
        self._path = Path(path)
        self._path.parent.mkdir(parents=True, exist_ok=True)
        self._fp = self._path.open("a", encoding="utf-8")
        self._next_id = 1

    def _write(self, record: dict[str, Any]) -> None:
        self._fp.write(json.dumps(record, ensure_ascii=False) + "\n")
        self._fp.flush()

    def create_event(
        self,
        *,
        event_type: str,
        model: str,
        start_ms: int,
        end_ms: int,
        confidence: float,
        meta_json: dict[str, Any],
    ) -> int | None:
        eid = self._next_id
        self._next_id += 1
        self._write(
            {
                "op": "create_event",
                "id": eid,
                "event_type": event_type,
                "model": model,
                "start_ms": start_ms,
                "end_ms": end_ms,
                "confidence": round(confidence, 4),
                "meta_json": meta_json,
            }
        )
        return eid

    def update_event(
        self,
        *,
        event_id: int,
        end_ms: int,
        confidence: float,
        meta_json: dict[str, Any],
    ) -> bool:
        self._write(
            {
                "op": "update_event",
                "id": event_id,
                "end_ms": end_ms,
                "confidence": round(confidence, 4),
                "meta_json": meta_json,
            }
        )
        return True

    def add_annotations(self, event_id: int, items: list[AnnotationItem]) -> bool:
        if not items:
            return True
        self._write(
            {
                "op": "add_annotations",
                "event_id": event_id,
                "count": len(items),
                "items": [item.to_api_dict() for item in items],
            }
        )
        return True

    def close(self) -> None:
        self._fp.close()


class MultiSink(EventSink):
    """Fan-out sink; the primary sink provides authoritative event IDs."""

    def __init__(self, primary: EventSink, *secondaries: EventSink) -> None:
        self._primary = primary
        self._secondaries = list(secondaries)

    def create_event(self, **kwargs: Any) -> int | None:
        eid = self._primary.create_event(**kwargs)
        for sec in self._secondaries:
            sec.create_event(**kwargs)
        return eid

    def update_event(self, **kwargs: Any) -> bool:
        ok = self._primary.update_event(**kwargs)
        for sec in self._secondaries:
            sec.update_event(**kwargs)
        return ok

    def add_annotations(self, event_id: int, items: list[AnnotationItem]) -> bool:
        ok = self._primary.add_annotations(event_id, items)
        for sec in self._secondaries:
            sec.add_annotations(event_id, items)
        return ok

    def close(self) -> None:
        self._primary.close()
        for sec in self._secondaries:
            sec.close()


def build_sink(cfg: SinkConfig) -> EventSink:
    if cfg.type == "http":
        return HttpSink(cfg.api_base_url, cfg.timeout_secs)
    if cfg.type == "jsonl":
        return JsonlSink(cfg.jsonl_path)
    if cfg.type == "both":
        return MultiSink(
            HttpSink(cfg.api_base_url, cfg.timeout_secs),
            JsonlSink(cfg.jsonl_path),
        )
    raise ValueError(f"unsupported sink.type: {cfg.type}")
