use crate::stream::Video;
use axum::{
    extract::{DefaultBodyLimit, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use serde::{Deserialize, Serialize};
use std::{path::PathBuf, sync::Arc, time::Duration};
use tokio::{
    process::Command,
    sync::{watch, Mutex},
    time::{timeout, Instant},
};

const TRACK_INTERVAL: Duration = Duration::from_millis(80);
const JOG_LEASE: Duration = Duration::from_millis(900);

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    binary: PathBuf,
    port: PathBuf,
    pan_range: [f64; 2],
    tilt_range: [f64; 2],
    step_deg: u8,
    speed: u8,
    acceleration: u8,
    #[serde(default = "default_jog_speed")]
    jog_speed: u16,
}

fn default_jog_speed() -> u16 {
    60
}

impl Config {
    pub fn validate(&self) -> Result<(), String> {
        let valid_range =
            |[lo, hi]: [f64; 2], min: f64, max: f64| min <= lo && lo < hi && hi <= max;
        if !self.binary.is_absolute()
            || !self.port.is_absolute()
            || !valid_range(self.pan_range, -180.0, 180.0)
            || !valid_range(self.tilt_range, -30.0, 90.0)
            || !(2..=5).contains(&self.step_deg)
            || !(1..=20).contains(&self.speed)
            || !(1..=20).contains(&self.acceleration)
            || !(1..=2500).contains(&self.jog_speed)
        {
            return Err("云台需要绝对路径和有效的行程、步幅、速度及加速度".into());
        }
        Ok(())
    }
}

pub struct Control {
    video: Arc<Video>,
    uart: Arc<Mutex<SerialState>>,
}

#[derive(Default)]
struct SerialState {
    track_at: Option<Instant>,
    jog: Option<Jog>,
    closing: bool,
}

struct Jog {
    id: u32,
    expires: Instant,
}

impl Control {
    pub fn new(video: Arc<Video>) -> Arc<Self> {
        Arc::new(Self {
            video,
            uart: Arc::new(Mutex::new(SerialState::default())),
        })
    }

    pub async fn watch_jog(&self, mut shutdown: watch::Receiver<bool>) {
        let Some(cfg) = self.video.config.gimbal.as_ref() else {
            return;
        };
        let mut timer = tokio::time::interval(Duration::from_millis(100));
        loop {
            let stopping = tokio::select! {
                _ = timer.tick() => false,
                _ = shutdown.changed() => true,
            };
            let mut serial = self.uart.lock().await;
            if stopping {
                serial.closing = true;
            }
            if serial
                .jog
                .as_ref()
                .is_some_and(|jog| stopping || Instant::now() >= jog.expires)
            {
                let result = stop_jog(cfg, &mut serial).await;
                if result.status != "stopped" {
                    tracing::warn!(?result.reason, "云台停止指令发送失败");
                }
            }
            if stopping {
                return;
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Angles {
    pan: f64,
    tilt: f64,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Direction {
    Left,
    Right,
    Up,
    Down,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MoveRequest {
    direction: Direction,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Motion {
    Step(MoveRequest),
    Track(Angles),
    #[serde(skip_deserializing)]
    Aim(Angles),
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum JogRequest {
    Start { id: u32, direction: Direction },
    KeepAlive { id: u32 },
    Stop { id: u32 },
}

#[derive(Serialize, Deserialize)]
struct Limits {
    pan: [f64; 2],
    tilt: [f64; 2],
}

#[derive(Serialize, Deserialize)]
struct Outcome {
    status: String,
    reason: Option<String>,
    actual: Option<Angles>,
    target: Option<Angles>,
    #[serde(skip_serializing_if = "Option::is_none")]
    limits: Option<Limits>,
}

impl Outcome {
    fn status(status: &str) -> Self {
        Self {
            status: status.into(),
            reason: None,
            actual: None,
            target: None,
            limits: None,
        }
    }

    fn new(status: &str, reason: &str) -> Self {
        Self {
            status: status.into(),
            reason: Some(reason.into()),
            actual: None,
            target: None,
            limits: None,
        }
    }

    fn respond(self) -> Response {
        let code = match self.status.as_str() {
            "ok" | "arrived" | "already_at_target" | "sent" | "jogging" | "stopped" => {
                StatusCode::OK
            }
            "busy" | "rejected" => StatusCode::CONFLICT,
            "rate_limited" => StatusCode::TOO_MANY_REQUESTS,
            "forbidden" => StatusCode::FORBIDDEN,
            "timeout" => StatusCode::GATEWAY_TIMEOUT,
            _ => StatusCode::SERVICE_UNAVAILABLE,
        };
        (code, [(header::CACHE_CONTROL, "no-store")], Json(self)).into_response()
    }
}

pub fn router(state: Arc<Control>) -> Router {
    Router::new()
        .route("/api/gimbal", get(read).post(move_gimbal))
        .route("/api/gimbal/aim", axum::routing::post(aim_gimbal))
        .route("/api/gimbal/jog", axum::routing::post(jog_gimbal))
        .layer(DefaultBodyLimit::max(256))
        .with_state(state)
}

async fn read(State(state): State<Arc<Control>>) -> Response {
    execute(state, None).await.respond()
}

async fn move_gimbal(
    State(state): State<Arc<Control>>,
    headers: HeaderMap,
    Json(request): Json<Motion>,
) -> Response {
    control(state, headers, request).await
}

async fn aim_gimbal(
    State(state): State<Arc<Control>>,
    headers: HeaderMap,
    Json(target): Json<Angles>,
) -> Response {
    control(state, headers, Motion::Aim(target)).await
}

async fn jog_gimbal(
    State(state): State<Arc<Control>>,
    headers: HeaderMap,
    Json(request): Json<JogRequest>,
) -> Response {
    if !permitted(&headers, &state.video.config.server.listen.to_string()) {
        return Outcome::new("forbidden", "origin_not_allowed").respond();
    }
    tokio::spawn(async move { execute_jog(&state, request).await })
        .await
        .unwrap_or_else(|_| Outcome::new("error", "control_task_failed"))
        .respond()
}

async fn stop_jog(cfg: &Config, serial: &mut SerialState) -> Outcome {
    let result = cli(cfg, 300, &["stop".into()]).await;
    if result.status == "stopped" {
        serial.jog = None;
    }
    result
}

async fn execute_jog(state: &Control, request: JogRequest) -> Outcome {
    let Some(cfg) = state.video.config.gimbal.as_ref() else {
        return Outcome::new("disabled", "control_not_configured");
    };
    let mut serial = state.uart.lock().await;
    match request {
        JogRequest::Start { id, direction } => {
            if serial.closing {
                return Outcome::new("disabled", "service_stopping");
            }
            if serial.jog.is_some() {
                return Outcome::new("busy", "jog_active");
            }
            let initial = cli(cfg, 300, &["status".into()]).await;
            let (Some(mut target), "ok") = (initial.actual, initial.status.as_str()) else {
                return initial;
            };
            target.pan = target.pan.round().clamp(cfg.pan_range[0], cfg.pan_range[1]);
            target.tilt = target
                .tilt
                .round()
                .clamp(cfg.tilt_range[0], cfg.tilt_range[1]);
            match direction {
                Direction::Left => target.pan = cfg.pan_range[0],
                Direction::Right => target.pan = cfg.pan_range[1],
                Direction::Up => target.tilt = cfg.tilt_range[1],
                Direction::Down => target.tilt = cfg.tilt_range[0],
            }
            let mut args = target_args(cfg, "jog", target).to_vec();
            args.push(format!("--jog-speed={}", cfg.jog_speed));
            // Reserve the lease before writing in case the write succeeds but its result is lost.
            serial.jog = Some(Jog {
                id,
                expires: Instant::now() + JOG_LEASE,
            });
            let result = cli(cfg, 300, &args).await;
            if result.status == "sent" {
                return Outcome::status("jogging");
            }
            stop_jog(cfg, &mut serial).await;
            result
        }
        JogRequest::KeepAlive { id } => {
            if let Some(jog) = serial.jog.as_mut().filter(|jog| jog.id == id) {
                if Instant::now() < jog.expires {
                    jog.expires = Instant::now() + JOG_LEASE;
                    return Outcome::status("jogging");
                }
            }
            Outcome::new("rejected", "jog_expired")
        }
        JogRequest::Stop { id } => {
            if serial.jog.as_ref().is_some_and(|jog| jog.id == id) {
                stop_jog(cfg, &mut serial).await
            } else {
                Outcome::status("stopped")
            }
        }
    }
}

async fn control(state: Arc<Control>, headers: HeaderMap, motion: Motion) -> Response {
    if !permitted(&headers, &state.video.config.server.listen.to_string()) {
        return Outcome::new("forbidden", "origin_not_allowed").respond();
    }
    execute(state, Some(motion)).await.respond()
}

fn permitted(headers: &HeaderMap, authority: &str) -> bool {
    let field = |name| headers.get(name).and_then(|value| value.to_str().ok());
    field("host") == Some(authority)
        && field("origin") == Some(format!("http://{authority}").as_str())
        && field("x-catfriend-control") == Some("1")
}

async fn execute(state: Arc<Control>, motion: Option<Motion>) -> Outcome {
    if state.video.config.gimbal.is_none() {
        return Outcome::new("disabled", "control_not_configured");
    }
    let Ok(mut guard) = state.uart.clone().try_lock_owned() else {
        return Outcome::new("busy", "uart_busy");
    };
    if guard.jog.is_some() {
        return Outcome::new("busy", "jog_active");
    }
    // Keep the UART guard until the subprocess exits, even if the HTTP client leaves.
    tokio::spawn(async move {
        let cfg = state.video.config.gimbal.as_ref().unwrap();
        let direction = match motion {
            None => {
                let mut result = cli(cfg, 1500, &["status".into()]).await;
                result.limits = Some(Limits {
                    pan: cfg.pan_range,
                    tilt: cfg.tilt_range,
                });
                return result;
            }
            Some(Motion::Aim(target)) => {
                let target = Angles {
                    pan: target.pan.clamp(cfg.pan_range[0], cfg.pan_range[1]),
                    tilt: target.tilt.clamp(cfg.tilt_range[0], cfg.tilt_range[1]),
                };
                return cli(cfg, 300, &target_args(cfg, "aim", target)).await;
            }
            Some(Motion::Track(target)) => {
                let [pan_min, pan_max] = cfg.pan_range;
                let [tilt_min, tilt_max] = cfg.tilt_range;
                if !(pan_min..=pan_max).contains(&target.pan)
                    || !(tilt_min..=tilt_max).contains(&target.tilt)
                {
                    return Outcome::new("rejected", "target_outside_limits");
                }
                if guard
                    .track_at
                    .is_some_and(|last| last.elapsed() < TRACK_INTERVAL)
                {
                    return Outcome::new("rate_limited", "target_updates_too_fast");
                }
                guard.track_at = Some(Instant::now());
                // This mode can traverse the configured safe window. It requires
                // a fresh measured start, but does not wait for arrival.
                let max_step = (pan_max - pan_min).max(tilt_max - tilt_min);
                return cli(cfg, 300, &motion_args(cfg, "track", target, max_step)).await;
            }
            Some(Motion::Step(request)) => request.direction,
        };
        let initial = cli(cfg, 1500, &["status".into()]).await;
        let (Some(start), "ok") = (initial.actual, initial.status.as_str()) else {
            return initial;
        };
        let mut target = start;
        let step = f64::from(cfg.step_deg);
        match direction {
            Direction::Left => target.pan = start.pan.round() - step,
            Direction::Right => target.pan = start.pan.round() + step,
            Direction::Up => target.tilt = start.tilt.round() + step,
            Direction::Down => target.tilt = start.tilt.round() - step,
        }
        let mut result = cli(cfg, 1500, &motion_args(cfg, "move", target, step + 0.75)).await;
        // The previous sample is not a substitute for fresh feedback after a move.
        if result.status == "rejected" && result.actual.is_none() {
            result.actual = Some(start);
        }
        result
    })
    .await
    .unwrap_or_else(|_| Outcome::new("error", "control_task_failed"))
}

fn target_args(cfg: &Config, mode: &str, target: Angles) -> [String; 5] {
    let angle = |value| {
        if mode == "move" {
            format!("{value:.4}")
        } else {
            format!("{value}")
        }
    };
    [
        mode.into(),
        format!("--pan={}", angle(target.pan)),
        format!("--tilt={}", angle(target.tilt)),
        format!("--pan-range={}:{}", cfg.pan_range[0], cfg.pan_range[1]),
        format!("--tilt-range={}:{}", cfg.tilt_range[0], cfg.tilt_range[1]),
    ]
}

fn motion_args(cfg: &Config, mode: &str, target: Angles, max_step: f64) -> [String; 8] {
    let [command, pan, tilt, pan_range, tilt_range] = target_args(cfg, mode, target);
    [
        command,
        pan,
        tilt,
        pan_range,
        tilt_range,
        format!("--max-step={max_step}"),
        format!("--speed={}", cfg.speed),
        format!("--acceleration={}", cfg.acceleration),
    ]
}

async fn cli(cfg: &Config, timeout_ms: u64, args: &[String]) -> Outcome {
    let mut command = Command::new(&cfg.binary);
    command
        .kill_on_drop(true)
        .arg("--port")
        .arg(&cfg.port)
        .arg(format!("--timeout-ms={timeout_ms}"))
        .args(args);
    match timeout(
        Duration::from_millis(2 * timeout_ms + 1000),
        command.output(),
    )
    .await
    {
        Ok(Ok(output)) => {
            if let Ok(result) = serde_json::from_slice::<Outcome>(&output.stdout) {
                let expected = match result.status.as_str() {
                    "sent"
                        if args.first().is_some_and(|arg| arg == "aim" || arg == "jog")
                            && result.target.is_some() =>
                    {
                        Some(0)
                    }
                    "stopped" if args.first().is_some_and(|arg| arg == "stop") => Some(0),
                    "ok" | "arrived" | "already_at_target" | "sent" if result.actual.is_some() => {
                        Some(0)
                    }
                    "timeout" => Some(2),
                    "rejected" => Some(3),
                    _ => None,
                };
                if expected.is_some() && expected == output.status.code() {
                    return result;
                }
            }
            tracing::warn!(code = ?output.status.code(), "云台 CLI 未返回有效结果");
            Outcome::new("error", "serial_unavailable")
        }
        Ok(Err(err)) => {
            tracing::warn!(%err, "无法运行云台 CLI");
            Outcome::new("error", "control_unavailable")
        }
        Err(_) => Outcome::new("timeout", "control_timeout"),
    }
}
