# H.264 + WebRTC 手动部署说明

## 1. 使用范围

部署顺序是本地检查、同步源码、安装必要工具、构建、前台启动和复验。已有环境可直接跳到第 5 节启动。历史部署、同步记录和实测结果见[部署记录](部署记录.md)。

### Mac 控制页预览

当前 WebRTC 页面将完整的 16:9 视频与居中的四向轮盘放在手机竖屏首屏，实际角度与视频指标可展开「设备详情」查看。轮盘的位置独立于状态文案。配置中省略 `[gimbal]` 时，页面显示云台未启用。启用时将现有 WebRTC 配置复制为独立预览文件，再添加以下配置。当前预览使用微雪 `T=134` 的角度范围。整机实际可用行程还受支架和排线影响，待实机核对。`binary` 指向支持 `jog` 和 `stop` 的云台 CLI。[微雪固件限位](https://github.com/waveshareteam/ugv_base_general/blob/main/General_Driver/gimbal_module.h#L42-L50)

```toml
[gimbal]
binary = "/path/to/catfriend-gimbal"
port = "/dev/serial0"
pan_range = [-180.0, 180.0]
tilt_range = [-30.0, 90.0]
step_deg = 3
speed = 5
acceleration = 2
jog_speed = 600
```

保持微雪 `app.py` 停止，确认串口和摄像头没有被别的进程占用，用新构建的 `catfriend-video --config <预览文件>` 前台运行。Mac 开启 WireGuard 后按 `server.listen` 配置的地址直接打开页面，例如 `http://10.0.0.3:8090/`。控制入口只接受同源请求，串口每次处理一个请求。

按住方向键时，树莓派读取一次角度以保留另一轴的位置，随后朝该方向配置边界发 `T=134`。速度字段 `SX`、`SY` 取 `jog_speed`，预览配置设为微雪板载网页的速度 600。松手时发 `T=135`，再读取实际角度。按住期间浏览器通过 `/api/gimbal/jog` 续期，树莓派在 900 毫秒未收到续期后发停止指令。`step_deg`、`speed` 和 `acceleration` 配置用于原点按及 `track` 接口。前台服务用 Ctrl-C 停止。[微雪板载方向键指令](https://github.com/waveshareteam/ugv_base_general/blob/main/General_Driver/web_page.h#L822-L873)

本地集成测试使用 Chrome、MediaMTX、FFmpeg 测试画面和模拟 CLI，运行 `node tests/gimbal_browser_smoke.cjs`，并提供 `CATFRIEND_PLAYWRIGHT`（可选模块路径）和 `CATFRIEND_MEDIAMTX`（可执行文件路径）。本地测试通过不代替 Pi 实机页面验收。

树莓派方向键预览在 Mac 的 `CatFriend 方向键预览` 终端通过 SSH 前台运行。用 Ctrl-C 停止。停止后或树莓派重启后，从 Mac 运行下方命令重新启动。

```bash
ssh -t cat-pi 'cd "$HOME/.local/share/catfriend/releases/waveshare-dpad-20261202" &&
  exec ./catfriend-video/target/release/catfriend-video \
    --config "$PWD/pi.gimbal.dpad.local.toml"'
```

若需回退到拖动摇杆版，先停下当前方向键预览，再运行旧版前台命令。

```bash
ssh -t cat-pi 'cd "$HOME/.local/share/catfriend/releases/waveshare-drag-20261202" &&
  exec ./catfriend-video/target/release/catfriend-video \
    --config "$PWD/pi.gimbal.official.local.toml"'
```

若驱动板重启后页面读角超时，先在 Pi 上运行 `joystick-69a6f91e` 发布目录中的 `./catfriend-gimbal/target/release/catfriend-gimbal status --enable-feedback`。若串口的 `T=1001` 帧仍无 `pan` 和 `tilt`，确保微雪 `app.py` 与预览服务均已停止，再在 Pi 上用现有微雪 Python 环境关闭自稳并选择云台模块。微雪固件仅在云台模块模式下加入两个角度字段。[微雪固件反馈与模块选择源码](https://github.com/waveshareteam/ugv_base_general/blob/main/General_Driver/ugv_advance.h#L403-L432)

```bash
~/ugv_rpi/ugv-env/bin/python - <<'PY'
import serial

with serial.Serial("/dev/serial0", 115200, exclusive=True, write_timeout=1) as port:
    port.write(b'{"T":137,"s":0,"y":0}\n{"T":4,"cmd":2}\n')
    port.flush()
PY
```

确认 CLI 的 `status` 返回实际角度后再启动预览。

## 2. 管线、协议与网络

Pi 管线：

```text
rpicam-vid 硬件 H.264 baseline（--inline --flush，stdout）
  → FFmpeg（H.264 pipe:0，补时间戳，-c:v copy，无二次编码）
  → RTSP over TCP /live
  → MediaMTX v1.21.4
  → WebRTC H.264 / DTLS-SRTP
  → 浏览器 <video>
```

Mac `test_pattern` 则由 FFmpeg `testsrc2` + libx264 生成 baseline、无B帧的低延迟 H.264，不能用于证明 Pi 硬件编码性能。

浏览器 ICE 候选收集完成后，向 Rust 同源 `POST /api/whep` 发送完整 SDP（非 trickle），Rust 转发到回环 `http://127.0.0.1:8889/live/whep`。返回201、SDP answer 与 `/api/whep/{id}`；每15秒空 `PATCH` 延长60秒租约，退出尽力 `DELETE`。PATCH 是本服务的租约操作，不转发 trickle ICE。服务每5秒扫描过期会话，释放上游会话与观看名额；默认最多4名，超额429。

运行时 Rust 生成唯一临时 MediaMTX YAML，退出清理；不手工部署默认 `mediamtx.yml`。生成配置限制回环发布/读取/API，只允许 `/live` 发布者且不允许替换已有发布者；清除 MediaMTX 子进程的 `MTX_*` 环境覆盖。HLS、RTMP、SRT、播放服务等关闭。

| 监听 / 访问 | 协议与职责 |
|---|---|
| `10.0.0.3:8090` | 隧道内 TCP HTTP，网页、`/api/status`、同源 WHEP POST/DELETE/PATCH |
| `10.0.0.3:8189` | 隧道内 UDP，浏览器 ICE、DTLS-SRTP 媒体 |
| `127.0.0.1:8554` | 内部 RTSP/TCP，FFmpeg 发布 |
| `127.0.0.1:8889` | 内部 WHEP HTTP，由 Rust 代理，浏览器不直连 |
| `127.0.0.1:9997` | 内部 MediaMTX API，Rust 检查 `/live` 和实际字节增长 |

网页可达和媒体可达是两项独立检查：已有 WireGuard 隧道需同时承载到 Pi 的 TCP8090 与 UDP8189。媒体不经 HTTP 信令端口，当前不启用 WebRTC TCP 媒体、STUN 或 TURN，只宣告配置的私网 `media_ip`；YAML 的 `udpMaxPayloadSize` 为1200。沿用现有 WireGuard Peer、路由和云主机转发，不新增云服务、公网端口或云防火墙规则；视频仍经过星形隧道的云主机并消耗转发带宽。

## 3. 本地检查与源码同步

先在 Mac 的 `设备端服务/catfriend-video` 目录执行[视频服务 README](README.md#验证命令)中的构建与回归检查。

真实媒体测试另需本机 MediaMTX v1.21.4 和带 libx264 的 FFmpeg。下方命令使用PATH中的工具；需绝对工具路径时，复制示例为独立 `config/mac.webrtc.local.toml`，仅在该文件设置路径并将运行命令的 `--config` 改为它，不修改示例或Pi基线。启动720p本地测试源：

```bash
cargo +stable run --locked -- --config config/mac.webrtc.example.toml
```

在另一终端运行真实 Chromium 冒烟（使用已准备好的 Playwright/Chromium；下面是独立临时安装位置）：

```bash
npm install --prefix /tmp/catfriend-browser --no-save playwright
/tmp/catfriend-browser/node_modules/.bin/playwright install chromium
CATFRIEND_PLAYWRIGHT=/tmp/catfriend-browser/node_modules/playwright \
  node tests/webrtc_smoke.cjs http://127.0.0.1:8090
```

脚本默认观测10秒，核对1280×720、持续解码、PNG截图下载、pagehide/pageshow、reload、关闭页面后观看人数回零和跨源POST拒绝，并输出 `first_frame_seconds`（页面导航到首帧）。设置 `CATFRIEND_SMOKE_SECONDS=20` 可观测20秒；它不等于一小时/Android/采集到显示延迟验收。完成后Ctrl-C停止测试服务。

同步前检查树莓派工作区和目标提交，保留树莓派现有的 `tests/pi_verify.py` 用户版、配置和本地数据。日常 Git 操作见[Mac 操作指南](../../Mac操作指南.md)。WebRTC 实机复验使用第 6 节的 `tests/webrtc_pi_verify.py`。

## 4. Pi 必要工具与固定版本

本地检查完成后，通过已有 SSH 前台进入：

```bash
ssh cat-pi
cd /home/cat/cat_friend/设备端服务/catfriend-video
uname -m
rpicam-hello --list-cameras
command -v rpicam-vid
rpicam-vid --help
ip -br address show wg0
```

基线为 Bookworm 64位、aarch64、用户cat，WireGuard 地址10.0.0.3。核对相机未被其他程序占用，rpicam 参数支持 H.264、baseline、inline、flush、bitrate 和 intra。

### 4.1 MediaMTX v1.21.4

当前已安装的路径：

```text
/home/cat/cat_friend/设备端服务/catfriend-video/tools/mediamtx
```

先检查 `./tools/mediamtx --version` 应为 v1.21.4。以下是缺失时的可复现安装命令，只安装用户目录二进制，不用 sudo、不使用随包默认配置；已有工具则仅核对版本：

```bash
cd /home/cat/cat_friend/设备端服务/catfriend-video
if ! test -x tools/mediamtx; then
  (
    set -eu
    archive="$(mktemp /tmp/catfriend-mediamtx.XXXXXX)"
    unpack="$(mktemp -d /tmp/catfriend-mediamtx-unpack.XXXXXX)"
    trap 'rm -f "$archive"; rm -rf "$unpack"' EXIT
    curl -fL --retry 3 \
      https://github.com/bluenviron/mediamtx/releases/download/v1.21.4/mediamtx_v1.21.4_linux_arm64.tar.gz \
      -o "$archive"
    printf '%s  %s\n' \
      47784081da54c0608ea4dc359f5cfb19880209434769c532b3ed3a67ea99c29d \
      "$archive" | sha256sum -c -
    tar -xzf "$archive" -C "$unpack" mediamtx
    mkdir -p tools
    install -m 0755 "$unpack/mediamtx" tools/mediamtx
  )
fi
./tools/mediamtx --version
```

SHA256 校验失败即停止，不运行或安装该包。`tools/` 已忽略提交。

### 4.2 FFmpeg

已有 FFmpeg 时核对版本。缺失时在树莓派安装：

```bash
sudo apt-get install -y --no-install-recommends ffmpeg
/usr/bin/ffmpeg -version
```

Pi 路径使用 `-c:v copy`。libx264 用于 Mac 测试源。

## 5. 独立配置、构建与前台运行

保留旧 `config/pi.toml`（省略 mode 即 MJPEG）。新建自己的实际配置，存在时不覆盖：

```bash
cd /home/cat/cat_friend/设备端服务/catfriend-video
test -f config/pi.webrtc.local.toml || \
  cp config/pi.webrtc.example.toml config/pi.webrtc.local.toml
```

核对新文件与示例一致：

- 顶层 `mode = "webrtc"`，`server.listen = "10.0.0.3:8090"`，`max_viewers = 4`。
- `capture.source = "rpicam"`，binary `/usr/bin/rpicam-vid`，camera0，1280×720，15fps，stale5000ms、timeout15000ms。
- `media.mediamtx_binary` 为上面的用户绝对路径，`ffmpeg_binary = "/usr/bin/ffmpeg"`。
- `media_ip = "10.0.0.3"`，RTSP8554、WHEP8889、API9997、UDP8189。
- `bitrate = 1500000`（bit/s），`keyframe_frames = 15`，传给 rpicam 的 `--bitrate` / `--intra`。

`config/*.local.toml` 已忽略提交。JPEG quality/max_frame_bytes 不参与 H.264 媒体处理；当前不会根据浏览器接收码率自动调整编码目标。

在树莓派用 `cat` 的 Rust 1.87.0 工具链及锁文件进行单任务构建：

```bash
/home/cat/.cargo/bin/cargo +1.87.0 build --release --locked -j 1
```

默认源不稳定时，沿用已有命令行临时 rsproxy，不创建全局镜像配置：

```bash
/home/cat/.cargo/bin/cargo +1.87.0 \
  --config 'source.crates-io.replace-with="rsproxy"' \
  --config 'source.rsproxy.registry="sparse+https://rsproxy.cn/index/"' \
  build --release --locked -j 1
```

成功构建后，先停止旧视频进程，再在 SSH 前台运行一个入口：

```bash
./target/release/catfriend-video --config config/pi.webrtc.local.toml
```

这个入口管理 MediaMTX、rpicam 和 FFmpeg，运行期间持续采集。使用结束按 Ctrl-C，等终端返回提示符。当前采用前台手动启停，仓库中的 systemd 文件供以后选用。

## 6. 实机复验与测量口径

### 6.1 Mac 一条命令短时复验

先在原用户SSH终端按Ctrl-C停止旧视频服务，确认相机与端口空闲；Mac已有WireGuard开启，SSH认证/连接复用可用（脚本使用BatchMode，不等待密码输入）。在Mac项目目录执行：

```bash
cd /Users/chenbo21/Desktop/cat_friend/设备端服务/catfriend-video
CATFRIEND_PLAYWRIGHT=/tmp/catfriend-browser/node_modules/playwright \
  python3 tests/webrtc_pi_verify.py --seconds 20
```

脚本自动拥有一个远端SSH前台Rust服务，等待真实媒体健康，输出子进程/相机fd和监听信息，调用 `webrtc_smoke.cjs` 检查解码、PNG截图、页面首帧与生命周期；结束后发送SIGINT并检查TCP/UDP端口释放，日志默认在Mac `/tmp/catfriend-webrtc-pi-service.log`。它会停止自己启动的服务，**不是给用户常驻观看的启动命令**；日常观看按第5节手动SSH启动。

复验结果记入[部署记录](部署记录.md)。需要确认硬件编码时，核对 rpicam 打开的设备和对应 sysfs 名称。

### 6.2 手动检查与未完成验收

1. 在另一 SSH 终端检查 `curl -fsS http://10.0.0.3:8090/api/status`，应为 mode=webrtc；连续样本的 `media_bytes_received` 增长且 `healthy` 为true。通过 `ss -lntup` 核对第2节监听地址，不把内部 API/WHEP/RTSP 暴露到 WireGuard。
2. Mac已有WireGuard开启后，浏览器打开 `http://10.0.0.3:8090/`，确认真实相机画面、持续解码、保存PNG截图、手动重新连接。若已按第5节启动Pi前台服务，在**Mac终端**仅执行浏览器冒烟（不同时运行6.1的服务拥有脚本）：

   ```bash
   cd /Users/chenbo21/Desktop/cat_friend/设备端服务/catfriend-video
   CATFRIEND_PLAYWRIGHT=/tmp/catfriend-browser/node_modules/playwright \
     node tests/webrtc_smoke.cjs http://10.0.0.3:8090
   ```

3. Android 启用已有 WireGuard，用浏览器访问同一地址，记录新模式基础观看和截图、后台返回、网络切换、弱网恢复。历史 MJPEG Android 通过不是这些项目的通过凭据。
4. 在正常观看条件下持续至少一小时，记录断流和重连、浏览器解码帧率、接收码率、源字节进度和资源占用。用画面中的外部时钟等方式单独测量采集到显示延迟。
5. 关闭网页核对观看人数回零，采集仍继续；Ctrl-C 停止 Rust 后检查 rpicam、FFmpeg、MediaMTX 不再残留，8090/8554/8889/9997/8189 释放、相机可再次使用，再重复前台启停。

网页 WebRTC 截图由 canvas 从当前 `<video>` 保存 PNG；`/snapshot.jpg` 和 `/stream.mjpg` 在该模式均返回409，不再提供旧媒体数据。

测量必须区分：

| 字段 / 页面指标 | 实际含义 |
|---|---|
| `configured_fps`、`configured_bitrate_bps` | 配置目标，不是实际测量 |
| `first_frame_seconds` | 冒烟脚本从页面导航开始到检测到首帧的时间；包含页面/连接启动，不是采集到显示延迟 |
| 浏览器解码帧率 | `getStats()` 入站视频 `framesDecoded` 差分，缺失显示“—”；呈现回调只证明进度 |
| 浏览器接收码率 Mbps | 入站 RTP `bytesReceived` 差分，不是编码器目标或云主机总带宽 |
| `media_bytes_received`、`bitrate_bps` | MediaMTX `/live` 上游实际接收字节与差分 bit/s，不是浏览器接收统计 |
| `healthy`、`media_age_ms` | `/live` 就绪且最近字节实际增长、距增长时间，不单凭进程存活 |
| `measured_fps`、`frame_sequence`、`frame_age_ms` | WebRTC 不测 JPEG 源帧率：分别0、null、null，不能解读为浏览器0fps |

这些指标不能推导端到端延迟，不能混作 WireGuard 封装后的总流量。当前不实现自动编码码率自适应。

需回到MJPEG时，Ctrl-C完全停止后，使用同一程序 `--config config/pi.toml` 启动；旧二进制另保留于 `target/release/catfriend-video.mjpeg-backup`，无需改旧配置或云端。记录每次构建、模式和实际验收边界，历史MJPEG与新模式结果分开维护。