# 树莓派设备端服务

设备端代码统一保存在现有 `cat_friend` Git 仓库的本目录中，与云端服务、ESP32 固件及项目文档分文件夹管理。使用同一套提交历史，不创建子仓库或 Git 子模块。

## 当前范围与状态

Android 浏览器经已有 WireGuard 访问树莓派，网页和视频服务运行在设备端；云主机负责已有隧道路由转发，视频仍经过云主机并消耗带宽，新模式不修改云端。

- **历史已部署基线**：`catfriend-video` Rust/MJPEG、rpicam 和 Android 网页通过 Pi 两轮短时真实采集/启停，用户 Android 基础观看通过。640×480、5fps、质量75，Pi 短时 HTTP 约5.3fps、JPEG约1.3Mbps，不代表 Android 显示帧率或端到端延迟。
- **当前工作树**：已实现 `mode = "webrtc"`，rpicam 硬件 H.264 stdout → FFmpeg stream copy → RTSP/TCP → MediaMTX v1.21.4 → 浏览器 WHEP；Rust 同源 POST/DELETE/PATCH 管理60秒租约，网页每15秒续期、支持解码统计与 canvas 截图。默认 MJPEG 和原 `config/pi.toml` 保留，新模式用 `config/pi.webrtc.local.toml`。
- **11月16日真实 Pi 通过**：Bookworm64/aarch64、Rust1.87 release构建完成（9分06秒）；MediaMTX v1.21.4和FFmpeg5.1.9已就绪。rpicam打开 `/dev/video11`，sysfs名称 `bcm2835-codec-encode`，硬件H.264已核实；实际1280×720、15fps，目标1.5Mbps、intra15，FFmpeg以 `-c:v copy` 发布。Mac Chromium经已有WireGuard观看真实相机，20秒解码14.95fps，页面导航到首帧0.661秒（不是采集到显示延迟）；PNG截图、PATCH续租、pagehide/pageshow/reload、名额回收通过。SIGINT后TCP8090/8554/8889/9997和UDP8189释放，无rpicam/MediaMTX残留。
- **本地回归与待验边界**：24项Rust测试通过，另1项opt-in真实二进制测试单独通过；29项Node、fmt、Clippy、HTTP/MJPEG冒烟和真实裸H.264假管道测试通过；杀死真实本地H.264子进程后自动恢复、SIGHUP清理通过。Android新模式用户观看、手机后台/网络切换/弱网、一小时持续运行和采集到显示延迟仍待验，历史MJPEG Android基础观看通过仍有效。

通过 SSH 前台运行一个 Rust 入口，由其拥有全部管线子进程；Ctrl-C 后停止全部子进程。运行期间无观众仍采集，不安装视频 systemd 自启动。运行步骤见[视频服务说明](catfriend-video/README.md)和[WebRTC部署说明](catfriend-video/WebRTC部署说明.md)，实际 Pi 测量由[部署记录](catfriend-video/部署记录.md)单独记录。

## 代码位置与职责

当前结构如下；自启动文件是未来可选模板，当前不安装：

```text
设备端服务/
├── README.md
└── catfriend-video/
    ├── Cargo.toml
    ├── Cargo.lock
    ├── src/
    │   ├── main.rs
    │   ├── config.rs
    │   ├── frame.rs
    │   ├── capture/
    │   │   ├── mod.rs
    │   │   ├── jpeg.rs
    │   │   ├── rpicam.rs
    │   │   └── test_pattern.rs
    │   ├── stream.rs
    │   ├── media.rs
    │   ├── whep.rs
    │   ├── http.rs
    │   └── transport.rs
    ├── static/
    │   ├── index.html
    │   ├── style.css
    │   ├── player.js
    │   ├── webrtc.html
    │   └── webrtc.js
    ├── config/
    │   ├── mac.example.toml
    │   ├── pi.example.toml
    │   ├── mac.webrtc.example.toml
    │   └── pi.webrtc.example.toml
    ├── deploy/
    │   └── catfriend-video.service
    ├── tests/
    │   ├── fake_rpicam.py
    │   ├── smoke.py
    │   ├── pi_verify.py
    │   ├── player.test.cjs
    │   ├── webrtc.test.cjs
    │   ├── webrtc_pi_verify.py
    │   └── webrtc_smoke.cjs
    ├── 部署记录.md
    ├── WebRTC部署说明.md
    └── README.md
```

| 位置 | 职责 | 执行位置 |
|---|---|---|
| `src/main.rs` | 加载配置、启动任务和协调退出 | Mac 或树莓派 |
| `src/config.rs` | 读取和检查输入类型、画面参数及监听地址 | Mac 或树莓派 |
| `src/frame.rs` | 定义 JPEG 帧序号、采集时间、宽高和数据 | Mac 或树莓派 |
| `src/capture/` | 定义采集接口，适配 rpicam 和变化的测试画面 | rpicam 在树莓派；测试输入可在 Mac 验证 |
| `src/stream.rs` | MJPEG 最新帧、WebRTC 上游字节健康和码率、共用观看限额 | Mac 或树莓派 |
| `src/media.rs` | 生成私有 MediaMTX YAML，拥有 H.264 管线、恢复与退出清理 | Mac 测试源或树莓派 |
| `src/whep.rs` | 同源 WHEP 代理、会话租约、名额回收 | Mac 或树莓派 |
| `src/http.rs` | 按模式提供网页、MJPEG/截图和采集状态接口 | Mac 或树莓派 |
| `src/transport.rs` | HTTP 连接、TCP 写入超时和有界退出 | Mac 或树莓派 |
| `static/` | 页面、样式和播放重连逻辑，使用同源相对接口地址 | 服务提供文件，Android 浏览器执行网页代码 |
| `config/` | 可复制的配置示例，IP、端口和采集参数不硬编码 | 运行程序的设备 |
| `deploy/` | 未来可选的后台运行和开机启动模板，当前不安装 | 树莓派 |

网页源文件在 `static/`，编译时嵌入程序，修改后需重新构建；MJPEG 需可执行文件及 TOML，新 WebRTC 另需 MediaMTX/FFmpeg（Pi 还需 rpicam）。MediaMTX YAML 运行时生成：API9997、WHEP8889、RTSP8554 仅回环；媒体 UDP8189 绑定10.0.0.3，payload1200。浏览器需通过隧道访问 TCP8090 和 UDP8189，不直连内部监听。

WebRTC 模式旧 `/snapshot.jpg`、`/stream.mjpg` 返回409，截图改为网页 canvas PNG。浏览器解码 fps/接收 Mbps、MediaMTX 上游字节差分码率和配置目标分开统计，缺失的浏览器统计显示“—”；没有自动编码码率自适应。

未来 UART 桥接和 ROS2 节点按功能在 `设备端服务/` 下建立同级目录，具体名称和实现待对应阶段确定。

## Mac、树莓派和 Git 同步

Mac 当前仓库为 `/Users/chenbo21/Desktop/cat_friend`。树莓派已在 `/home/cat/cat_friend` 接入同一个仓库，保留原有相机验收照片，GitHub拉取已验证；远端推送认证尚未配置或验收。

通过 VS Code Remote SSH 连接 `cat-pi` 后，打开 `/home/cat/cat_friend/设备端服务/catfriend-video` 即可直接编辑、编译和运行设备端代码。编辑器界面在 Mac，文件和远程终端在树莓派。

Git 不会自动同步保存的文件。11月19日 H.264/WebRTC 源码与相关文档纳入 Mac 本地提交，尚未推送或同步远端提交历史；此前部署时源码未提交，已采用变更文件逐项复制并核对哈希，未执行 `git pull`、reset、clean 或删除式镜像同步。远端未跟踪的 `tests/pi_verify.py` 与本地哈希不同，是用户版本，明确排除复制，哈希前缀 `02a9f7d…` 保持不变；原有照片和 `config/pi.toml` 未改，旧二进制备份为 `target/release/catfriend-video.mjpeg-backup`。同步、构建和验收分别记录，后续提交历史同步与此前文件复制分开处理。

编译产物、运行日志、实际设备配置和私钥等不进入源码提交；已忽略 `target/`、`config/mac.toml`/`pi.toml`、`config/*.local.toml`、`tools/` 及项目日志。新模式使用用户级 `tools/mediamtx`，不 sudo 安装 MediaMTX；Rust1.87.0 `--locked -j 1` 构建后从 `target/release/` 前台启动。

## 微雪环境复用

采集适配器与帧分发、HTTP 服务和网页分开。未来可以继续使用 rpicam，或在核实官方视频接口后增加官方输出适配器。同一颗 CSI 摄像头由一个采集程序持有，再向其他功能分发画面。

自研目录与 `/home/cat/ugv_rpi` 分开；官方依赖安装可能改变共享系统和相机栈，目录隔离不能代替安装前后复验。JPEG 帧接口不直接用于 H.264/WebRTC，当前已新增独立媒体路径并保留 MJPEG；新路径已通过真实Pi短时硬件与Mac经WireGuard验证，Android新模式和长期指标仍待验。

完整方案见[技术方案设计第19节](../技术方案设计.md)，实施顺序见[周计划](../周计划.md)。