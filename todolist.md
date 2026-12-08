# 高优先级待办

## 架构约定（已确认）

- **运行边界**：首版全部运行在树莓派 4B（电脑不参与首版），保持持续采集与录像（已取消“无人观看关闭摄像头”）。
- **视频分路**：复用 `rpicam-vid` 硬件 H.264 → `ffmpeg -c:v copy` → MediaMTX 链路，统一分出直播、分段录像和本机 RTSP，不重复采集和二次编码。
- **访问隔离**：`10.0.0.3:8090` 保持纯直播与云台控制（手机与电脑直连一致）；回放与事件接口仅监听 `127.0.0.1:8091`，与 SSH 权限绑定，Mac 及未来电脑通过 `ssh -N -L 8091:127.0.0.1:8091 cat-pi` 访问 `http://127.0.0.1:8091`。
- **模块解耦**：`catfriend-video`（Rust）统一负责媒体、录像、回放与 SQLite 读写；`catfriend-ai`（独立 Python 进程）负责拉流、检测、追踪与 HTTP 上报，预留后续多 AI 模型练习与扩展能力。

---

## 已完成（已部署树莓派并实机验收）

### 1. MediaMTX 分段录像与 12 小时循环清理

- **已验证状态**：树莓派已启用 MediaMTX `fmp4` 分段录像（`part_secs = 1`、`segment_secs = 60`），`recording.rs` 后台周期清理按 **12 小时保留 / 12 GiB 上限 / 2 GiB 磁盘下限** 任一先到即删最旧分段，始终保护当前正在写入的最新分段。
- **涉及模块**：`设备端服务/catfriend-video/`（`media.rs`、`recording.rs`、`config.rs`、`main.rs`）

### 2. 独立桌面回放服务与 MSE 秒开优化（`127.0.0.1:8091`）

- **已验证状态**：
  - `127.0.0.1:8091` 独立回放服务与桌面时间轴页面已实机验收，与 `10.0.0.3:8090` 直播路由完全隔离。
  - **起播与拖动优化已验收**：树莓派 Rust 端新增 `index_fmp4` 本地盒偏移扫描与 `/api/recordings/:name?start=<secs>` 寻址流（拼 `[ftyp][moov]` + 目标关键帧 `moof` 起流式下发，附带 `x-video-codec` / 时长响应头）；前端 `playback.js` 改用 MSE 边收边播并用 `AbortController` 取消旧流；已完成的历史分段放开 `Cache-Control: private, max-age=3600`（最新正在写入段保持 `no-store`），经云主机中转隧道起播与拖动由 20–35 秒降至约 0.5–1 秒。
- **涉及模块**：`设备端服务/catfriend-video/`（`recording.rs`、`http.rs`、`static/playback.html`、`static/playback.js`）

### 3. 通用 SQLite 存储与事件/轨迹 API（`store.rs`）

- **已验证状态**：
  - 树莓派已部署并在 `/home/cat/recordings/catfriend.db` 自动初始化 SQLite（WAL 模式 + `foreign_keys = ON`），包含 `events` 与 `annotations`（外键 `ON DELETE CASCADE`）两张表，周期清理任务随 `retention_hours` 同步按时间窗口清理过期事件及级联标注。
  - `127.0.0.1:8091` 实机验收通过：`POST /api/events`（创建 `201` / 局部更新 `200`）、`POST /api/events/:id/annotations`（批量写入 `201`）、`GET /api/events?from=...&to=...&event_type=...`、`GET /api/events/:id/annotations` 均正常，`10.0.0.3:8090/api/events` 返回 `404` 保持隔离，直播 `/api/status` 保持 `healthy=true`。
- **涉及模块**：`设备端服务/catfriend-video/`（新增 `store.rs`，接入 `http.rs`、`recording.rs` 清理联动、`config.rs`、`main.rs`）

### 4. 独立 AI 进程 `catfriend-ai`（YOLO 猫咪检测与简易轨迹）

- **已验证状态**：
  - 已实现 `source`（实时 RTSP 独立抓帧线程丢旧帧 + 本地 MP4 离线回放）→ `detector`（纯 `onnxruntime` 零 PyTorch 推理，兼容 Ultralytics `.pt` / NCNN，默认合并 COCO `cat(15)` + `dog(16)` 为 `cat`）→ `tracker`（2 帧确认触发、10 秒消失封口、周期批量刷出归一化框与中心点）→ `sink`（HTTP 上报 `127.0.0.1:8091` 与 JSONL 调试）。
  - **树莓派 4B 实机并发验收**：部署在 `/home/cat/cat_friend/设备端服务/catfriend-ai/`（独立 venv `/home/cat/catfriend-ai-venv` 复用系统 `cv2` 仅装 `onnxruntime`）。实测 `yolo11n_640.onnx` 约 `661 ms/帧`、`yolo11n_480.onnx` 约 `377–392 ms/帧`（稳跑 `2.0 fps`）；直播 + 录像 + 实时 RTSP 并发下 SoC 温度约 `55–56.4°C`、`throttled=0x0`，直播 `/api/status` 保持 `healthy=true`。真实录像 `12-17-12` 实机入库 `catfriend.db` 并回读事件（`id=2`）与 20 条标注通过；后续调整摄像头机位后继续观察实景准确率。
- **涉及模块**：`设备端服务/catfriend-ai/`（`config.py`、`models.py`、`source.py`、`detector.py`、`tracker.py`、`sink.py`、`main.py`、`tests/`）

---

## 接下来做什么

### 5. 桌面回放页叠加猫咪出没时间线与轨迹

- **当前状态（已部署树莓派，待浏览器目视验收）**：
  - `playback.html` / `playback.js` 已新增右侧可折叠“猫咪出没”事件列表（点击直接跳转到事件开始前 1 秒并起播，预留 `meta_json.summary` 行为描述展示）、底部时间轴暖色事件高亮与悬停提示，以及视频画面帧同步 `<canvas>` 叠加层（精准适配 `object-fit: contain` 尺寸，实时绘制检测框、置信度标签与移动轨迹；相邻间隔 > 4 秒或标注含 `camera_moving: true` 时自动断开连线）。
  - 树莓派已重新编译部署 `catfriend-video` 并重启验收通过：`10.0.0.3:8090/api/status` 保持 `healthy=true`，`127.0.0.1:8091/` 与 `/playback.js` 已提供新界面，且 `catfriend-ai` 在服务重启后自动完成 RTSP 断线重连。待用户在浏览器刷新 `http://127.0.0.1:8091` 点击 `12:17` 事件目视验收叠加效果。
- **涉及模块**：`设备端服务/catfriend-video/static/playback.html`、`playback.js`
