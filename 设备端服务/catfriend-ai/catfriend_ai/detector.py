from __future__ import annotations

import logging
from pathlib import Path
from typing import Any

import cv2
import numpy as np

from .config import DetectorConfig
from .models import Detection

logger = logging.getLogger(__name__)


def normalize_xyxy(
    x1: float, y1: float, x2: float, y2: float, width: int, height: int
) -> tuple[float, float, float, float] | None:
    """Convert pixel xyxy coordinates into clamped normalized (x, y, w, h) in [0, 1]."""
    if width <= 0 or height <= 0:
        return None
    nx1 = max(0.0, min(1.0, x1 / width))
    ny1 = max(0.0, min(1.0, y1 / height))
    nx2 = max(0.0, min(1.0, x2 / width))
    ny2 = max(0.0, min(1.0, y2 / height))
    w = max(0.0, min(1.0, nx2 - nx1))
    h = max(0.0, min(1.0, ny2 - ny1))
    if w <= 0.0 or h <= 0.0:
        return None
    return nx1, ny1, w, h


def _letterbox(
    image: np.ndarray, new_size: int
) -> tuple[np.ndarray, float, tuple[float, float]]:
    h, w = image.shape[:2]
    scale = min(new_size / h, new_size / w)
    new_w, new_h = int(round(w * scale)), int(round(h * scale))
    pad_w = (new_size - new_w) / 2.0
    pad_h = (new_size - new_h) / 2.0
    if (w, h) != (new_w, new_h):
        resized = cv2.resize(image, (new_w, new_h), interpolation=cv2.INTER_LINEAR)
    else:
        resized = image
    top, bottom = int(round(pad_h - 0.1)), int(round(pad_h + 0.1))
    left, right = int(round(pad_w - 0.1)), int(round(pad_w + 0.1))
    padded = cv2.copyMakeBorder(
        resized, top, bottom, left, right, cv2.BORDER_CONSTANT, value=(114, 114, 114)
    )
    return padded, scale, (pad_w, pad_h)


def decode_yolo_onnx_output(
    output: np.ndarray,
    *,
    orig_w: int,
    orig_h: int,
    scale: float,
    pad: tuple[float, float],
    conf_thres: float,
    target_classes: list[int],
    output_label: str,
    iou_thres: float = 0.45,
) -> list[Detection]:
    """Decode Ultralytics YOLOv8/v11 ONNX output shape (1, 4+C, N) into normalized Detections."""
    preds = output[0].T  # (N, 4+C)
    if preds.size == 0 or not target_classes:
        return []
    boxes_xywh = preds[:, :4]
    cls_scores = preds[:, 4:]
    valid_cls = [c for c in target_classes if 0 <= c < cls_scores.shape[1]]
    if not valid_cls:
        return []

    sub_scores = cls_scores[:, valid_cls]
    best_idx = np.argmax(sub_scores, axis=1)
    best_conf = sub_scores[np.arange(len(best_idx)), best_idx]
    mask = best_conf >= conf_thres
    if not np.any(mask):
        return []

    boxes_xywh = boxes_xywh[mask]
    best_conf = best_conf[mask]
    best_cls = np.array(valid_cls, dtype=np.int32)[best_idx[mask]]

    pad_w, pad_h = pad
    cx = (boxes_xywh[:, 0] - pad_w) / scale
    cy = (boxes_xywh[:, 1] - pad_h) / scale
    bw = boxes_xywh[:, 2] / scale
    bh = boxes_xywh[:, 3] / scale
    x1 = cx - bw * 0.5
    y1 = cy - bh * 0.5
    x2 = cx + bw * 0.5
    y2 = cy + bh * 0.5

    nms_boxes = [[float(a), float(b), float(c), float(d)] for a, b, c, d in zip(x1, y1, bw, bh)]
    indices = cv2.dnn.NMSBoxes(nms_boxes, best_conf.tolist(), conf_thres, iou_thres)
    if len(indices) == 0:
        return []

    detections: list[Detection] = []
    for raw_i in np.asarray(indices).reshape(-1):
        i = int(raw_i)
        norm = normalize_xyxy(
            float(x1[i]), float(y1[i]), float(x2[i]), float(y2[i]), orig_w, orig_h
        )
        if norm is None:
            continue
        nx, ny, nw, nh = norm
        detections.append(
            Detection(
                label=output_label,
                x=nx,
                y=ny,
                w=nw,
                h=nh,
                confidence=max(0.0, min(1.0, float(best_conf[i]))),
                raw_class_id=int(best_cls[i]),
            )
        )
    return detections


class OnnxYoloDetector:
    """Zero-PyTorch ONNX Runtime YOLO detector for low-overhead Raspberry Pi inference."""

    def __init__(self, cfg: DetectorConfig) -> None:
        import onnxruntime as ort

        self._cfg = cfg
        sess_opts = ort.SessionOptions()
        sess_opts.intra_op_num_threads = 3
        sess_opts.inter_op_num_threads = 1
        sess_opts.graph_optimization_level = ort.GraphOptimizationLevel.ORT_ENABLE_ALL
        self._session = ort.InferenceSession(
            cfg.model, sess_options=sess_opts, providers=["CPUExecutionProvider"]
        )
        inp = self._session.get_inputs()[0]
        self._input_name = inp.name
        shape = inp.shape
        if len(shape) == 4 and isinstance(shape[2], int) and shape[2] > 0:
            self._imgsz = int(shape[2])
        else:
            self._imgsz = cfg.imgsz
        logger.info(
            "加载 ONNX YOLO 模型: %s (imgsz=%d, conf=%.2f, classes=%s)",
            cfg.model,
            self._imgsz,
            cfg.conf,
            cfg.target_classes,
        )

    @property
    def model_name(self) -> str:
        return self._cfg.resolved_model_name

    def detect(self, image: Any) -> list[Detection]:
        orig_h, orig_w = image.shape[:2]
        padded, scale, pad = _letterbox(image, self._imgsz)
        rgb = cv2.cvtColor(padded, cv2.COLOR_BGR2RGB)
        blob = np.ascontiguousarray(rgb.transpose(2, 0, 1), dtype=np.float32) / 255.0
        blob = blob[None, ...]
        outputs = self._session.run(None, {self._input_name: blob})
        return decode_yolo_onnx_output(
            outputs[0],
            orig_w=orig_w,
            orig_h=orig_h,
            scale=scale,
            pad=pad,
            conf_thres=self._cfg.conf,
            target_classes=self._cfg.target_classes,
            output_label=self._cfg.output_label,
        )


class YoloDetector:
    """Thin wrapper around Ultralytics YOLO supporting .pt, NCNN directory, and .onnx."""

    def __init__(self, cfg: DetectorConfig) -> None:
        self._cfg = cfg
        if Path(cfg.model).suffix.lower() == ".onnx":
            self._impl: Any = OnnxYoloDetector(cfg)
            return
        from ultralytics import YOLO

        logger.info(
            "加载 Ultralytics YOLO 模型: %s (imgsz=%d, conf=%.2f, classes=%s)",
            cfg.model,
            cfg.imgsz,
            cfg.conf,
            cfg.target_classes,
        )
        self._impl = None
        self._model = YOLO(cfg.model, task="detect")

    @property
    def model_name(self) -> str:
        return self._cfg.resolved_model_name

    def detect(self, image: Any) -> list[Detection]:
        if self._impl is not None:
            return self._impl.detect(image)
        height, width = image.shape[:2]
        results = self._model.predict(
            image,
            imgsz=self._cfg.imgsz,
            conf=self._cfg.conf,
            classes=self._cfg.target_classes,
            verbose=False,
        )
        if not results:
            return []
        boxes = results[0].boxes
        if boxes is None or len(boxes) == 0:
            return []

        detections: list[Detection] = []
        for box in boxes:
            xyxy = box.xyxy[0].tolist()
            norm = normalize_xyxy(xyxy[0], xyxy[1], xyxy[2], xyxy[3], width, height)
            if norm is None:
                continue
            x, y, w, h = norm
            conf = max(0.0, min(1.0, float(box.conf[0])))
            cls_id = int(box.cls[0])
            detections.append(
                Detection(
                    label=self._cfg.output_label,
                    x=x,
                    y=y,
                    w=w,
                    h=h,
                    confidence=conf,
                    raw_class_id=cls_id,
                )
            )
        return detections
