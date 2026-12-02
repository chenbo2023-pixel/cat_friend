# Android 网页视频监控

树莓派视频服务使用 Rust/tokio/axum，提供默认 MJPEG 和 `mode = "webrtc"` 两种模式。Android 浏览器通过 WireGuard 访问设备网页。WebRTC 页面可配置云台控制，串口由独立的 [catfriend-gimbal](../catfriend-gimbal/README.md) CLI 持有。

WebRTC 配置、启停和复验见[部署说明](WebRTC部署说明.md)，历次实测结果见[部署记录](部署记录.md)。

## 文件与执行位置

| 文件 | 职责 | 执行位置 |
|---|---|---|
| `src/main.rs` | 配置加载、启动和退出协调 | Mac 或树莓派 |
| `src/config.rs` | TOML 解析、地址和资源范围检查 | Mac 或树莓派 |
| `src/frame.rs` | JPEG 数据、序号、服务收到帧的时间 | Mac 或树莓派 |
| `src/capture/mod.rs` | 选择采集器，失败后按 1/2/5/10 秒退避重试 | Mac 或树莓派 |
| `src/capture/test_pattern.rs` | 移动色条与二进制序号测试图，JPEG 编码 | Mac 或树莓派 |
| `src/capture/rpicam.rs` | 运行一个 `rpicam-vid`，读取 stdout，管理超时与子进程 | 树莓派；本地可用模拟进程验证 |
| `src/capture/jpeg.rs` | 处理任意读取块边界、JPEG 标记段和缓冲上限 | Mac 或树莓派 |
| `src/stream.rs` | MJPEG 最新帧与源帧率；WebRTC 上游字节进度、健康、码率；共用观看名额 | Mac 或树莓派 |
| `src/media.rs` | 生成私有 MediaMTX YAML，管理 H.264 管线、故障恢复和全部子进程 | Mac 测试源或树莓派相机 |
| `src/whep.rs` | 同源 WHEP POST、DELETE、PATCH 租约与名额回收 | Mac 或树莓派 |
| `src/http.rs` | 按模式提供网页、MJPEG/截图和状态路由 | Mac 或树莓派 |
| `src/gimbal.rs`、`static/gimbal.js` | 网页云台请求、互斥执行及控制交互 | 设备端服务、浏览器 |
| `src/transport.rs` | TCP 写入无进展超时、HTTP 连接管理、有界退出 | Mac 或树莓派 |
| `static/index.html`、`style.css`、`player.js` | 页面、画面连接、状态轮询、重连和页面生命周期 | Android 浏览器；本地可模拟逻辑 |
| `static/webrtc.html`、`webrtc.js` | WebRTC 播放、浏览器统计、canvas 截图和会话生命周期 | 浏览器 |
| `config/*.example.toml` | Mac 测试和 Pi 相机配置示例 | 运行设备读取 |
| `deploy/catfriend-video.service` | 未来可选的 systemd 模板，目前不安装或启用 | 树莓派 |
| `tests/` | HTTP 与模拟相机测试、网页逻辑测试 | 开发设备 |

网页源文件保存在 `static/`，通过 `include_str!` 编译进可执行文件，不依赖当前目录寻找静态文件；修改网页后也需要重新构建。MJPEG 部署需要程序与 TOML；WebRTC 另需 MediaMTX、FFmpeg，Pi 还需 rpicam。MediaMTX 的 YAML 由程序运行时生成并清理，不使用下载包附带的默认 YAML。

## Mac 本地运行（默认 MJPEG）

进入项目目录：

```bash
cd /Users/chenbo21/Desktop/cat_friend/设备端服务/catfriend-video
cargo +stable run --locked -- --config config/mac.example.toml
```

浏览器打开 `http://127.0.0.1:8090/`。应看到移动色条，底部色块随帧序号变化，页面标注“测试画面”。按 Ctrl-C 停止。

项目要求至少 Rust1.87（`Cargo.toml` 的 `rust-version`），Pi 已安装 Rust/Cargo1.87.0；Mac 命令使用 stable。使用可满足 `Cargo.lock` 依赖的工具链；Bookworm 自带的旧 Rust 包不能直接视为满足要求。`Cargo.lock` 随源码管理，`target/` 不提交。

## 树莓派手动运行（历史已部署的 MJPEG）

在树莓派进入 `/home/cat/cat_friend/设备端服务/catfriend-video`。如 shell 未加载用户级 Rust 工具链，构建时使用下方绝对路径。

先检查摄像头和工具：

```bash
rpicam-hello --list-cameras
command -v rpicam-vid
rpicam-vid --help
```

确认摄像头未被官方应用或拍照程序占用。检查版本是否支持 MJPEG、quality 及示例配置中的参数。树莓派需保持供电和家庭联网，WireGuard 地址 `10.0.0.3` 应已就绪。

核对配置并手动构建、运行：

```bash
cd /home/cat/cat_friend/设备端服务/catfriend-video
test -f config/pi.toml || cp config/pi.example.toml config/pi.toml
/home/cat/.cargo/bin/cargo +1.87.0 build --release --locked -j 1
./target/release/catfriend-video --config config/pi.toml
```

`pi.toml` 是忽略提交的实际设备配置，可调整相机编号、工具路径和画面参数。`-j 1` 限制并行编译，降低 Pi4 构建期的内存压力。

历史 MJPEG 编译通过命令行临时指定rsproxy源，未创建全局Cargo镜像配置。若默认源下载不稳定，可使用：

```bash
/home/cat/.cargo/bin/cargo +1.87.0 \
  --config 'source.crates-io.replace-with="rsproxy"' \
  --config 'source.rsproxy.registry="sparse+https://rsproxy.cn/index/"' \
  build --release --locked -j 1
```

历史MJPEG与新工作树Pi release构建均已完成；当前二进制仍可读取原MJPEG配置。手动运行MJPEG的命令为：

```bash
ssh cat-pi
cd /home/cat/cat_friend/设备端服务/catfriend-video
./target/release/catfriend-video --config config/pi.toml
```

使用期间保留这个 SSH 终端。结束时按 Ctrl-C，等待程序退出、终端回到提示符，再执行 `exit` 退出 SSH。程序处理 SIGINT、SIGTERM 和 SIGHUP，退出时停止采集子进程；本地模拟测试覆盖终端挂断信号。网络断开何时触发远端终端挂断取决于 SSH 对断连的检测，日常关闭使用 Ctrl-C 明确停止。

Android 启用已有 WireGuard 后，浏览器打开 `http://10.0.0.3:8090/`。HTTP 在 WireGuard 隧道内传输；本服务没有账号或证书鉴权，默认 Pi 配置只绑定 WireGuard IP，不绑定所有网卡。另行绑定家庭私网 IP 会把访问范围扩大到该网络，应按实际用途配置。

## 配置与接口

| 配置 | 含义 |
|---|---|
| `mode` | `mjpeg`（缺省）或 `webrtc`，启动时选择，切换需停止再启动 |
| `server.listen` | 本机或私网监听地址；拒绝公网及 `0.0.0.0`/`::` |
| `server.max_viewers` | 最大 MJPEG 连接数或 WebRTC 会话数，默认 4，允许 1～16 |
| `server.write_timeout_ms` | TCP 写入没有进展的超时，默认 10 秒 |
| `capture.source` | `test_pattern` 或 `rpicam` |
| `capture.binary`、`camera` | rpicam 可执行文件路径和相机编号 |
| `capture.width`、`height`、`fps`、`quality` | 宽高和帧率共用；`quality` 仅用于 MJPEG，基线640×480、5fps、质量75 |
| `capture.max_frame_bytes` | MJPEG 单帧解析缓冲上限，默认 4MiB，不参与 H.264 媒体处理 |
| `capture.stale_after_ms` | MJPEG 帧龄或 WebRTC 距最近上游字节增长超过此值视为不健康，默认 5 秒 |
| `capture.frame_timeout_ms` | MJPEG 无完整帧或 WebRTC 源不就绪/无字节增长的重启超时，默认 15 秒 |
| `media.mediamtx_binary`、`ffmpeg_binary` | WebRTC 子进程工具路径，Pi 使用用户目录 `tools/mediamtx` 和 `/usr/bin/ffmpeg` |
| `media.media_ip`、`udp_port` | WebRTC 媒体监听与 ICE 宣告地址，Pi 为 `10.0.0.3:8189/UDP` |
| `media.rtsp_port`、`whep_port`、`api_port` | 仅回环监听的内部端口，默认8554、8889、9997 |
| `media.bitrate`、`keyframe_frames` | H.264 配置目标 bit/s 和关键帧间隔，Pi 示例1500000、15；无自动编码码率自适应 |

| HTTP 接口 | 返回 / 模式 |
|---|---|
| `/` | 按模式选择 MJPEG 或 WebRTC 监控网页 |
| `/stream.mjpg` | MJPEG 连续 JPEG；超额429；WebRTC 模式返回409，不可用 |
| `/snapshot.jpg` | MJPEG 新鲜 JPEG，无画面503；WebRTC 模式返回409，改用网页 canvas 保存 PNG |
| `/api/status` | 模式、源状态/健康、配置尺寸和帧率、观看人数、最近错误；各模式测量字段见下文 |
| `POST /api/whep` | WebRTC 非 trickle 的完整 SDP offer，返回201、SDP answer 及同源 `Location: /api/whep/{id}`；超额429 |
| `DELETE /api/whep/{id}` | 释放媒体会话和名额，返回204 |
| `PATCH /api/whep/{id}` | 本服务的60秒租约续期，返回204；过期404。不是 trickle ICE PATCH |

源状态为 `starting`、`streaming`、`reconnecting`、`stopped`。MJPEG 故障时清空最新帧，防止新请求把故障前画面当作实时图像；断线释放连接，半失联且停止读取时由 TCP 写入超时回收名额。WebRTC 媒体连接的名额通过 DELETE/租约到期回收，不依赖 HTTP TCP 写入超时判断媒体断线。

两种网页每两秒轮询状态，画面错误按 1/2/5/10 秒重连，隐藏时暂停观看与轮询，返回重新连接。MJPEG 的 `img.onload` 不用作逐帧时钟，“源正在出帧”不证明浏览器渲染。WebRTC 等 ICE 收集完成再 POST，每15秒 PATCH 续租；pagehide/隐藏/离线会关闭 peer、尽力 DELETE，服务每5秒扫描过期租约兜底回收。网页独立检测解码/呈现进度，约8秒无新画面触发重连；本地及Mac经WG访问Pi的pagehide/pageshow/reload、续租与名额回收通过，Android对应场景待实测。

帧时间是服务接收到完整 JPEG 时记录的本机时间，不是传感器曝光时刻。源帧率按最近约五秒的收到帧时间统计。端到端延迟需用画面中的外部时钟等方法测量，不能从这些状态字段或网络 RTT 推导。

WebRTC 不经过 JPEG 帧接口：`frame_sequence`/`frame_age_ms` 为 null，`measured_fps` 为0（未测源帧率，不表示浏览器0fps）。`healthy` 必须同时满足 MediaMTX `live` 就绪及最近实际接收字节增长；`media_bytes_received` 是上游累计字节，`media_age_ms` 是距最近增长时间，`bitrate_bps` 由上游字节差分得到，`configured_bitrate_bps` 才是配置目标。网页“浏览器解码帧率”取 `getStats().framesDecoded` 差分，“浏览器接收码率”取入站 RTP `bytesReceived` 差分，缺失显示“—”，不拿目标值填充。这三种码率口径不同，均不等同 WireGuard/云主机总流量；当前不根据接收统计自动调整编码器。

WebRTC 网络需要隧道内 TCP8090（网页/信令）和 UDP8189（ICE、DTLS-SRTP 媒体），后者不是经 HTTP8090 传输。RTSP8554、WHEP8889、API9997 都只在 Pi 回环；运行时 YAML 设置 `udpMaxPayloadSize: 1200`，不配置 STUN/TURN 或 WebRTC TCP 媒体。沿用已有 WireGuard 路由，不修改云端服务、云防火墙或相机固件。

## 验证命令

在项目目录执行：

```bash
cargo +stable fmt -- --check
cargo +stable test --locked
cargo +stable clippy --locked --all-targets -- -D warnings
cargo +stable build --locked
chmod +x tests/fake_rpicam.py
python3 tests/smoke.py
node --check static/player.js
node --test tests/player.test.cjs
node --check static/webrtc.js
node --test tests/webrtc.test.cjs
```

HTTP 测试创建临时配置，启动回环服务并在结束后清理。模拟相机使用测试源。上述 Python 测试和 Node 网页逻辑测试仅依赖标准库。历史 MJPEG 的实机验收脚本为 `python3 tests/pi_verify.py --seconds 20`。WebRTC 浏览器冒烟和 Pi 短时复验见[部署说明](WebRTC部署说明.md)第 3、6 节。

## 手动运行与未来微雪环境

日常通过 SSH 前台启停。微雪程序与视频服务切换时，先释放 CSI 摄像头。安装影响和设备切换见[设备与硬件指南](../../设备与硬件指南.md#手动运行与复验)。