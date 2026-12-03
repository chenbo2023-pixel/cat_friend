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

---

## 接下来做什么

### 3. 通用 SQLite 存储与事件/轨迹 API（`store.rs`）← 下一步

- **目标**：在 `catfriend-video` 内提供 SQLite 唯一读写入口，存储 AI 检测结果与帧级轨迹，供 `catfriend-ai` 写入和回放页查询。
- **数据模型（已收敛为两张表）**：
  - 不建 `recordings` 表：录像列表继续直接扫目录（12 小时约 720 个文件，< 2 ms），旧事件随 12 小时循环清理按时间窗口同步删除。
  - `events`（事件）：`id`、`event_type`（如 `cat_detected`）、`model`（如 `yolo11n`）、`start_ms`、`end_ms`、`confidence`、`meta_json`。
  - `annotations`（帧级标注/轨迹，外键关联 `events.id` 并级联删除）：`id`、`event_id`、`ts_ms`、`label`、`x`、`y`、`w`、`h`（归一化坐标）、`confidence`、`extra_json`。
- **接口范围（仅挂在 `127.0.0.1:8091`）**：
  - 写入接口：`POST /api/events`（创建/更新事件）、`POST /api/events/:id/annotations`（批量写入帧级标注）。
  - 查询接口：`GET /api/events?from=...&to=...&event_type=...`、`GET /api/events/:id/annotations`。
- **涉及模块**：`设备端服务/catfriend-video/`（新增 `store.rs`，接入 `http.rs`、`recording.rs` 清理联动、`config.rs`、`main.rs`）

### 4. 独立 AI 进程 `catfriend-ai`（YOLO 猫咪检测与简易轨迹）

- **目标**：在树莓派上独立运行轻量 YOLO 检测并聚合简易移动轨迹，与视频服务进程隔离。
- **模块分层**：`source`（支持本机 RTSP 实时流与本地 MP4 离线回放）→ `detector`（首版轻量 YOLO，2–3 fps 试跑，忙时丢旧帧）→ `tracker`（相邻框距离/重叠关联与出没生命周期）→ `sink`（HTTP POST 上报 `127.0.0.1:8091`，预留 ROS 2 输出口）。
- **验证顺序**：先用已录下的真实画面（白天、夜间、超广角远距）离线评估模型效果，再在树莓派实测直播 + 录像 + YOLO 并发负载与温度。

### 5. 桌面回放页叠加猫咪出没时间线与轨迹

- **目标**：在桌面回放页展示“猫咪出没”事件列表与时间线高亮，点击事件直接跳转到对应录像，播放时按视频帧时间同步叠加检测框和移动轨迹。
- **涉及模块**：`设备端服务/catfriend-video/static/playback.html`、`playback.js`
- **待考虑要点**：以视频帧时间轴对齐录像与轨迹，跨分段/重连可对齐；云台转动期间在展示层断开轨迹连线，避免将镜头位移画成猫的移动。
