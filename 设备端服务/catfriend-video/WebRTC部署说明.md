# H.264 + WebRTC 手动部署说明

## 1. 当前状态与边界

这是 H.264/WebRTC 新模式的可复现部署与手动启停步骤。11月19日源码与相关文档纳入 Mac 本地提交，尚未推送或同步远端提交历史。11月16日真实Pi短时验证已通过，证据和后续复验由[部署记录](部署记录.md)维护；不据验收结果宣称服务当前常驻运行。

| 项目 | 当前状态 |
|---|---|
| 历史 MJPEG | Pi 已部署640×480、5fps、质量75；短时 JPEG 约1.3Mbps，Android 基础观看历史通过 |
| 新模式实现 | `mode = "webrtc"` 已实现，默认仍为 MJPEG |
| 本地验证 | 24项Rust通过，另1项opt-in真实二进制测试单独通过；29项Node、fmt、Clippy、HTTP/MJPEG冒烟、真实裸H.264假管道测试通过；杀死真实本地H.264子管线后自动恢复、SIGHUP清理通过 |
| Pi 工具 | MediaMTX v1.21.4 已放在用户目录 `tools/mediamtx`；FFmpeg 5.1.9 apt 包已安装 |
| Pi 构建与硬件 | Bookworm64/aarch64、Rust1.87 release构建完成（9分06秒）；rpicam打开 `/dev/video11`，sysfs名称 `bcm2835-codec-encode`，硬件H.264确认；实际1280×720、15fps、目标1.5Mbps、intra15，以 `-c:v copy` 发布 |
| Mac 经 WireGuard | Chromium真实相机20秒解码14.95fps；页面导航到首帧0.661秒（不是采集到显示延迟）；PNG截图、PATCH租约、pagehide/pageshow/reload、观看名额回收通过 |
| Pi 停止清理 | SIGINT停止远端前台服务，TCP8090/8554/8889/9997与UDP8189全部释放，无rpicam/MediaMTX残留 |
| 用户与长期验收 | Android新模式用户观看/手机后台/网络切换/弱网、至少一小时运行和采集到显示延迟待验收 |

部署顺序为本地检查→同步→安装必要工具→构建→前台运行→验收。本轮采用SSH手动启停；实际结果见[部署记录](部署记录.md)。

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

## 3. 本地检查与此前源码同步记录

先在 Mac 项目目录完成当前源码的检查，数量以最新命令输出为准：

```bash
cd /Users/chenbo21/Desktop/cat_friend/设备端服务/catfriend-video
cargo +stable fmt -- --check
cargo +stable test --locked
cargo +stable clippy --locked --all-targets -- -D warnings
cargo +stable build --locked
node --check static/player.js
node --check static/webrtc.js
node --test tests/player.test.cjs tests/webrtc.test.cjs
```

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

11月16日部署时源码尚未提交，不能靠 `git pull` 获取。当时采用**变更文件逐项复制**到 `/home/cat/cat_friend/设备端服务/catfriend-video`：同时包含已修改的 Cargo.toml/Cargo.lock、Rust/网页文件和新媒体模块、配置示例及测试，复制后核对这些文件哈希；未执行 `git pull`、reset、clean 或带删除语义的目录镜像同步。11月19日 Mac 本地提交不自动改变树莓派工作树；后续同步提交历史前需先核对远端已有改动。

本轮源码与独立配置已传输并核对哈希。远端未跟踪的 `tests/pi_verify.py` 是用户版本，与本地文件**哈希不同**，明确排除复制，哈希前缀 `02a9f7d…` 未变；远端其他未跟踪文件、`camera_test/front.jpg`、原MJPEG `config/pi.toml` 均保留。旧二进制已备份为 `target/release/catfriend-video.mjpeg-backup`。新验收脚本是独立的 `tests/webrtc_pi_verify.py`，不替换用户脚本；复制、构建、验收分别记录。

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

当前Pi已安装FFmpeg5.1.9；本轮使用已有apt索引执行下方安装命令，0项升级、144项新增包（含FFmpeg及依赖）、新增磁盘占用325MB。已有工具只核对版本，不重复安装：

```bash
sudo apt-get install -y --no-install-recommends ffmpeg
/usr/bin/ffmpeg -version
```

本轮仅新增必要apt工具及依赖，不执行apt upgrade/full-upgrade，不更新相机固件或改云端。Pi路径使用 `-c:v copy`，不要求用libx264软件重编码；libx264是Mac测试源的需求。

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

11月16日已使用cat用户Rust/Cargo1.87.0和锁文件完成release构建，用时9分06秒。后续源码变更时按下方单任务重建：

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

该Rust二进制拥有MediaMTX、rpicam、FFmpeg全部子进程，不另开常驻MediaMTX或shell推流管线；无观众也持续采集。子进程退出、`live`不就绪或字节不增长达15秒时，清理整条管线并退避重启。使用结束Ctrl-C，等待返回提示符；SIGINT/SIGTERM/SIGHUP都走退出清理。真实本地H.264子管线故障恢复和SIGHUP清理通过；Pi已实测SIGINT停止与全部端口释放，后续重复启停继续记入部署记录。不安装视频systemd自启动。

## 6. 实机复验与测量口径

### 6.1 Mac 一条命令短时复验

先在原用户SSH终端按Ctrl-C停止旧视频服务，确认相机与端口空闲；Mac已有WireGuard开启，SSH认证/连接复用可用（脚本使用BatchMode，不等待密码输入）。在Mac项目目录执行：

```bash
cd /Users/chenbo21/Desktop/cat_friend/设备端服务/catfriend-video
CATFRIEND_PLAYWRIGHT=/tmp/catfriend-browser/node_modules/playwright \
  python3 tests/webrtc_pi_verify.py --seconds 20
```

脚本自动拥有一个远端SSH前台Rust服务，等待真实媒体健康，输出子进程/相机fd和监听信息，调用 `webrtc_smoke.cjs` 检查解码、PNG截图、页面首帧与生命周期；结束后发送SIGINT并检查TCP/UDP端口释放，日志默认在Mac `/tmp/catfriend-webrtc-pi-service.log`。它会停止自己启动的服务，**不是给用户常驻观看的启动命令**；日常观看按第5节手动SSH启动。

11月16日实测结果见第1节；硬件证据为rpicam实际打开 `/dev/video11` 且对应sysfs名称 `bcm2835-codec-encode`，不是仅凭 `--codec h264` 参数推断。PATCH续租亦已验证；后续复验逐项记录，不将短时成功外推为Android或长期通过。

### 6.2 手动检查与未完成验收

1. 在另一 SSH 终端检查 `curl -fsS http://10.0.0.3:8090/api/status`，应为 mode=webrtc；连续样本的 `media_bytes_received` 增长且 `healthy` 为true。通过 `ss -lntup` 核对第2节监听地址，不把内部 API/WHEP/RTSP 暴露到 WireGuard。
2. Mac已有WireGuard开启后，浏览器打开 `http://10.0.0.3:8090/`，确认真实相机画面、持续解码、保存PNG截图、手动重新连接。若已按第5节启动Pi前台服务，在**Mac终端**仅执行浏览器冒烟（不同时运行6.1的服务拥有脚本）：

   ```bash
   cd /Users/chenbo21/Desktop/cat_friend/设备端服务/catfriend-video
   CATFRIEND_PLAYWRIGHT=/tmp/catfriend-browser/node_modules/playwright \
     node tests/webrtc_smoke.cjs http://10.0.0.3:8090
   ```

3. Android 启用已有 WireGuard，用浏览器访问同一地址，记录新模式基础观看和截图、后台返回、网络切换、弱网恢复。历史 MJPEG Android 通过不是这些项目的通过凭据。
4. 待执行：在正常观看条件下持续至少一小时，记录断流/重连、浏览器解码帧率/接收码率、源字节进度和资源占用；用画面内外部时钟等方式单独测采集到显示延迟。首帧0.661秒不能替代该测量。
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