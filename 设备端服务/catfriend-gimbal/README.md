# catfriend-gimbal

猫岗哨的树莓派本地云台工具。复用微雪出厂固件，默认使用 `/dev/serial0`，串口 115200、8N1，无流控。不会自动归中，也不访问摄像头。

在本目录构建及验证：

```sh
cargo build --release --locked
cargo test --locked
```

在 Linux 上可额外运行 `python3 tests/pty_smoke.py target/release/catfriend-gimbal`，用虚拟串口验证收发，不接触真实 UART。

点按版验收：Rust 1.87.0 在 Mac 和树莓派上均通过构建和 3 项单元测试；树莓派 Linux 虚拟串口另通过 5 项端到端测试。2026-11-30 实机 `/dev/serial0` 只读三次均返回 `107.08° / 7.38°`；单次水平为主的小幅移动目标 `104° / 7°`，CLI 返回 `arrived`（`104.88° / 7.12°`，退出码 0），退出后重新读到 `104.62° / 7.12°` 并确认串口已释放。用户已确认网页点按闭环通过。

2026-12-01 连续摇杆预览版在树莓派通过 9 项 Linux 虚拟串口测试，覆盖 `track` 发送、目标替换和无反馈时不下发。已验证实机无云台角度帧时返回超时，切换驱动板模块后实机 `status` 回读通过。`track` 实机运动与松手到位仍待验收。详见[部署记录](../catfriend-video/部署记录.md)。

在树莓派上，先从原终端停止微雪 `app.py` 并确认 UART 没被其他进程占用。先执行只读命令，确认有实际回读：

```sh
./target/release/catfriend-gimbal status
```

若反馈流未开启，`status --enable-feedback` 按官方程序设置反馈间隔并开启反馈流，不发送移动。之后用 `status` 再确认反馈可读。若有 `T=1001` 但无 `pan` 和 `tilt`，参见[预览回读恢复步骤](../catfriend-video/WebRTC部署说明.md#mac-控制页预览)。若串口未收到数据，检查接线、固件和串口占用。

`move` 的目标是**绝对角度**。第一次实机测试前，先确认起始读数与目标采用相同角度坐标，记录归中值，检查配线和实际安全行程；保持一个轴为当前值，只小幅改变另一个轴。以下为参数模板，双轴行程、步幅、速度及加速度均需取已核实的实机值：

```sh
./target/release/catfriend-gimbal move \
  --pan "$TARGET_PAN" --tilt "$TARGET_TILT" \
  --pan-range="$PAN_MIN:$PAN_MAX" --tilt-range="$TILT_MIN:$TILT_MAX" \
  --max-step "$VERIFIED_STEP" --speed "$VERIFIED_SPEED" --acceleration "$VERIFIED_ACCEL"
```

起始值和目标都必须在配置行程内，单次步幅限制分别作用于两轴；读不到起始角度时不发移动命令。起始值在每轴 `0.1°` 内则返回 `already_at_target`，不发移动命令。下发后两轴需连续三条有效反馈都落入容差才返回 `arrived`；每轴容差最大 `2°`，小幅移动时收紧到较大轴位移的一半。`--timeout-ms` 默认 3000，读取起始角度与等待到位分别计时。

执行结果为一行 JSON，`actual` 是最近一次用于判断的回读（没有可用读数则为 `null`），`target` 是目标，`ignored_lines` 统计无效和非位置帧。退出码：`0` 正常；`2` 超时；`3` 拒绝；`1` 串口等运行错误，详细原因在 stderr（命令行参数解析失败由参数库直接报告）。`T=1001` 没有对应指令的序号，`arrived` 只表示观察到位置到达；超时不自动重发，也不表示云台已停止。

`track` 接受与 `move` 相同的参数。它读取并校验实测起点，发送一条 `T=133` 后立即返回 `sent`，其中 `actual` 为下发前读数。即使目标与当时位置很近，也会发送以覆盖可能仍在执行的旧目标。

`aim` 接受 `--pan`、`--tilt`、`--pan-range` 和 `--tilt-range`，用于摇杆版。它校验目标行程，直接发送 `T=133`、`SPD=0`、`ACC=128`，返回 `sent` 时 `actual` 为 `null`。

方向键版使用 `jog` 和 `stop`。`jog` 在 `aim` 的目标和行程参数上增加 `--jog-speed`，发送 `T=134`，将 `SX`、`SY` 设为该值。`stop` 发送 `T=135`。网页服务负责按键续期、松手或失联时请求停止，再独立读回实际位置。