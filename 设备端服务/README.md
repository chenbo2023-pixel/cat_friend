# 树莓派设备端服务

设备端与云端服务、ESP32 固件和项目文档共用 `cat_friend` 仓库。Android 浏览器经 WireGuard 访问树莓派网页，云主机转发隧道流量。

| 模块 | 职责 | 查阅入口 |
|---|---|---|
| `catfriend-video/` | 提供视频网页、MJPEG 和 H.264/WebRTC、可配置网页云台控制，以及本地 fMP4 分段录像、`127.0.0.1:8091` 独立桌面回放与 SQLite 事件/轨迹 API | [配置与接口](catfriend-video/README.md)、[WebRTC 启停与复验](catfriend-video/WebRTC部署说明.md)、[视频部署记录](catfriend-video/部署记录.md) |
| `catfriend-ai/` | 独立 Python 进程，复用本机 RTSP（或离线 MP4）运行轻量 YOLO 猫咪检测与简易追踪，上报事件与轨迹至 `127.0.0.1:8091` | [配置示例](catfriend-ai/config.example.toml)、[部署与实测记录](catfriend-video/部署记录.md) |
| `catfriend-gimbal/` | Rust CLI 经 GPIO UART 调用微雪出厂固件，负责实际角度回读与目标下发 | [云台 CLI 用法与实测](catfriend-gimbal/README.md)、[网页控制配置](catfriend-video/WebRTC部署说明.md#mac-控制页预览) |

在 Mac 上通过 VS Code Remote SSH 连接 `cat-pi`，打开 `/home/cat/cat_friend/设备端服务`。连接和 Git 同步见[Mac 操作指南](../Mac操作指南.md)，项目进度见[项目计划](../项目计划.md)，模块设计见[技术方案设计](../技术方案设计.md)第 19 节。

实际设备配置、下载工具、运行日志和 `target/` 由各设备保存。配置示例随源码维护。
