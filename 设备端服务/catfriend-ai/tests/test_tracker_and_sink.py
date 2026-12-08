from __future__ import annotations

from datetime import datetime
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
from pathlib import Path
import threading
import unittest

from catfriend_ai.config import TrackerConfig
from catfriend_ai.detector import normalize_xyxy
from catfriend_ai.models import AnnotationItem, Detection
from catfriend_ai.sink import EventSink, HttpSink
from catfriend_ai.source import parse_recording_start_ms
from catfriend_ai.tracker import CatTracker


class MemorySink(EventSink):
    def __init__(self) -> None:
        self.events: dict[int, dict] = {}
        self.annotations: dict[int, list[dict]] = {}
        self._next_id = 1

    def create_event(
        self, *, event_type, model, start_ms, end_ms, confidence, meta_json
    ) -> int:
        eid = self._next_id
        self._next_id += 1
        self.events[eid] = {
            "id": eid,
            "event_type": event_type,
            "model": model,
            "start_ms": start_ms,
            "end_ms": end_ms,
            "confidence": confidence,
            "meta_json": dict(meta_json),
        }
        self.annotations[eid] = []
        return eid

    def update_event(self, *, event_id, end_ms, confidence, meta_json) -> bool:
        ev = self.events[event_id]
        ev["end_ms"] = end_ms
        ev["confidence"] = confidence
        ev["meta_json"] = dict(meta_json)
        return True

    def add_annotations(self, event_id: int, items: list[AnnotationItem]) -> bool:
        self.annotations[event_id].extend(item.to_api_dict() for item in items)
        return True


def _det(x: float, y: float, conf: float = 0.6) -> Detection:
    return Detection(label="cat", x=x, y=y, w=0.2, h=0.2, confidence=conf, raw_class_id=15)


class TestCatFriendAI(unittest.TestCase):
    def test_normalize_xyxy_clamps_to_unit(self) -> None:
        self.assertEqual(normalize_xyxy(-10, 0, 640, 720, 1280, 720), (0.0, 0.0, 0.5, 1.0))
        self.assertIsNone(normalize_xyxy(10, 10, 10, 20, 1280, 720))
        self.assertIsNone(normalize_xyxy(0, 0, 10, 10, 0, 720))

    def test_parse_recording_start_ms(self) -> None:
        p = Path("/home/cat/recordings/live/2026-12-08_12-17-12-583113.mp4")
        expected = int(datetime(2026, 12, 8, 12, 17, 12, 583113).timestamp() * 1000)
        self.assertEqual(parse_recording_start_ms(p), expected)

    def test_tracker_lifecycle_and_gap_tolerance(self) -> None:
        sink = MemorySink()
        cfg = TrackerConfig(
            confirm_frames=2,
            lost_timeout_secs=10.0,
            flush_interval_secs=3.0,
            flush_batch_size=10,
        )
        tracker = CatTracker(cfg, "yolo11n", sink)

        t0 = 1_700_000_000_000
        # Single flash frame should NOT create an event
        tracker.update(t0, [_det(0.1, 0.1, 0.5)], "cam")
        tracker.update(t0 + 500, [], "cam")
        self.assertEqual(len(sink.events), 0)

        # Two consecutive frames trigger event (and preserve both annotations)
        tracker.update(t0 + 1000, [_det(0.2, 0.3, 0.55)], "cam")
        tracker.update(t0 + 1500, [_det(0.22, 0.31, 0.72)], "cam")
        self.assertEqual(len(sink.events), 1)
        self.assertTrue(tracker.is_active)
        self.assertEqual(sink.events[1]["start_ms"], t0 + 1000)
        self.assertEqual(len(sink.annotations[1]), 2)

        # Brief 5s gap (< 10s) must keep the same event open
        tracker.update(t0 + 6500, [], "cam")
        self.assertTrue(tracker.is_active)

        # Multi-box frame should prefer the box closest to previous position (0.22, 0.31)
        tracker.update(t0 + 7000, [_det(0.8, 0.8, 0.9), _det(0.25, 0.32, 0.6)], "cam")
        self.assertTrue(tracker.is_active)

        # 10s without detection closes the event
        tracker.update(t0 + 17000, [], "cam")
        self.assertFalse(tracker.is_active)
        self.assertEqual(sink.events[1]["end_ms"], t0 + 7000)
        self.assertEqual(sink.events[1]["meta_json"]["status"], "closed")
        self.assertEqual(sink.events[1]["meta_json"]["frames"], 3)
        self.assertEqual(len(sink.annotations[1]), 3)
        self.assertAlmostEqual(sink.annotations[1][-1]["x"], 0.25, places=4)

    def test_http_sink_matches_api_contract(self) -> None:
        received: list[tuple[str, object]] = []

        class Handler(BaseHTTPRequestHandler):
            def do_POST(self) -> None:
                length = int(self.headers.get("Content-Length", "0"))
                body = json.loads(self.rfile.read(length).decode("utf-8"))
                received.append((self.path, body))
                if self.path == "/api/events":
                    eid = body.get("id", 42)
                    resp = {"id": eid, **body}
                    self.send_response(200 if "id" in body else 201)
                elif self.path == "/api/events/42/annotations":
                    resp = {"inserted": len(body)}
                    self.send_response(201)
                else:
                    resp = {"error": "not found"}
                    self.send_response(404)
                self.send_header("Content-Type", "application/json")
                self.end_headers()
                self.wfile.write(json.dumps(resp).encode("utf-8"))

            def log_message(self, format: str, *args: object) -> None:
                return

        server = HTTPServer(("127.0.0.1", 0), Handler)
        port = server.server_address[1]
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            sink = HttpSink(f"http://127.0.0.1:{port}", timeout_secs=2.0)
            eid = sink.create_event(
                event_type="cat_presence",
                model="yolo11n",
                start_ms=1700000000000,
                end_ms=1700000001000,
                confidence=0.75,
                meta_json={"status": "active"},
            )
            self.assertEqual(eid, 42)
            ok_ann = sink.add_annotations(
                42,
                [
                    AnnotationItem(
                        ts_ms=1700000000500,
                        label="cat",
                        x=0.1,
                        y=0.2,
                        w=0.3,
                        h=0.4,
                        confidence=0.75,
                    )
                ],
            )
            self.assertTrue(ok_ann)
            ok_upd = sink.update_event(
                event_id=42,
                end_ms=1700000005000,
                confidence=0.8,
                meta_json={"status": "closed"},
            )
            self.assertTrue(ok_upd)
        finally:
            server.shutdown()
            server.server_close()

        self.assertEqual([p for p, _ in received], [
            "/api/events",
            "/api/events/42/annotations",
            "/api/events",
        ])


if __name__ == "__main__":
    unittest.main()
