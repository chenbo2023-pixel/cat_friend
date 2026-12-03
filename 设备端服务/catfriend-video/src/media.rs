//! Owned H264 pipeline: MediaMTX + FFmpeg, and (on Pi) rpicam-vid.
use crate::{
    config::{Config, Source},
    stream::{CaptureState, Video},
};
use serde::Deserialize;
use std::{
    io::Write,
    net::SocketAddr,
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};
use tempfile::NamedTempFile;
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::{Child, Command},
    sync::watch,
    task::JoinSet,
    time::{Instant, MissedTickBehavior},
};

/// MediaMTX v1.21.4. Signalling/API/ingest are reachable only by the local service.
/// ICE advertises only the explicitly configured private (usually WireGuard) IP.
pub fn config_yaml(config: &Config) -> String {
    let m = &config.media;
    let udp = SocketAddr::new(m.media_ip, m.udp_port);
    let record_section = match &config.recording {
        Some(rec) => format!(
            r#"    record: true
    recordPath: "{path}"
    recordFormat: fmp4
    recordPartDuration: {part}s
    recordSegmentDuration: {seg}s
    recordDeleteAfter: 0s
"#,
            path = crate::recording::record_path_template(rec),
            part = rec.part_secs,
            seg = rec.segment_secs,
        ),
        None => String::new(),
    };
    format!(
        r#"logLevel: warn
logDestinations: [stdout]
udpMaxPayloadSize: 1200
authMethod: internal
authInternalUsers:
  - user: any
    pass: ""
    ips: ["127.0.0.1", "::1"]
    permissions:
      - action: publish
        path: live
      - action: read
        path: live
      - action: api
api: true
apiAddress: "127.0.0.1:{api}"
apiTrustedProxies: []
metrics: false
pprof: false
rtsp: true
rtspTransports: [tcp]
rtspAddress: "127.0.0.1:{rtsp}"
rtmp: false
hls: false
srt: false
playback: false
moq: false
webrtc: true
webrtcAddress: "127.0.0.1:{whep}"
webrtcTrustedProxies: []
webrtcLocalUDPAddress: "{udp}"
webrtcLocalTCPAddress: ""
webrtcIPsFromInterfaces: false
webrtcAdditionalHosts: ["{ip}"]
webrtcICEServers2: []
paths:
  live:
    source: publisher
    overridePublisher: false
    maxReaders: {readers}
{record_section}"#,
        api = m.api_port,
        rtsp = m.rtsp_port,
        whep = m.whep_port,
        ip = m.media_ip,
        readers = config.server.max_viewers,
    )
}

fn ffmpeg_args(config: &Config) -> Vec<String> {
    let c = &config.capture;
    let m = &config.media;
    let mut args: Vec<String> = ["-nostdin", "-hide_banner", "-loglevel", "warning"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    match c.source {
        Source::TestPattern => {
            args.extend(["-re", "-f", "lavfi", "-i"].map(str::to_owned));
            args.push(format!(
                "testsrc2=size={}x{}:rate={}",
                c.width, c.height, c.fps
            ));
            args.extend(
                [
                    "-c:v",
                    "libx264",
                    "-threads",
                    "2",
                    "-pix_fmt",
                    "yuv420p",
                    "-profile:v",
                    "baseline",
                    "-preset",
                    "ultrafast",
                    "-tune",
                    "zerolatency",
                    "-bf",
                    "0",
                    "-sc_threshold",
                    "0",
                    "-g",
                    &m.keyframe_frames.to_string(),
                    "-keyint_min",
                    &m.keyframe_frames.to_string(),
                    "-b:v",
                    &m.bitrate.to_string(),
                    "-maxrate",
                    &m.bitrate.to_string(),
                    "-bufsize",
                    &m.bitrate.to_string(),
                ]
                .map(str::to_owned),
            );
        }
        Source::Rpicam => {
            // Raw H264 has no container timestamps. Assign input timestamps at the
            // configured frame rate and use wall clock timestamps for stream copy.
            args.extend(
                [
                    "-fflags",
                    "+genpts",
                    "-use_wallclock_as_timestamps",
                    "1",
                    "-framerate",
                    &c.fps.to_string(),
                    "-f",
                    "h264",
                    "-i",
                    "pipe:0",
                    "-c:v",
                    "copy",
                ]
                .map(str::to_owned),
            );
        }
    }
    args.extend(["-an", "-f", "rtsp", "-rtsp_transport", "tcp"].map(str::to_owned));
    args.push(format!("rtsp://127.0.0.1:{}/live", m.rtsp_port));
    args
}

fn camera_args(config: &Config) -> Vec<String> {
    let c = &config.capture;
    let m = &config.media;
    [
        "--nopreview",
        "--timeout",
        "0",
        "--codec",
        "h264",
        "--inline",
        "--flush",
        "--profile",
        "baseline",
        "--camera",
        &c.camera.to_string(),
        "--width",
        &c.width.to_string(),
        "--height",
        &c.height.to_string(),
        "--framerate",
        &c.fps.to_string(),
        "--bitrate",
        &m.bitrate.to_string(),
        "--intra",
        &m.keyframe_frames.to_string(),
        "--output",
        "-",
    ]
    .map(str::to_owned)
    .to_vec()
}

struct Resources {
    children: Vec<(&'static str, Child)>,
    logs: JoinSet<()>,
    diagnostic: Arc<Mutex<String>>,
    // Keep the secure, uniquely named file alive until all children have exited.
    _yaml: NamedTempFile,
}

impl Resources {
    fn drain(&mut self, name: &'static str, mut pipe: impl AsyncRead + Unpin + Send + 'static) {
        let diagnostic = self.diagnostic.clone();
        self.logs.spawn(async move {
            let mut buffer = [0; 2048];
            while let Ok(n) = pipe.read(&mut buffer).await {
                if n == 0 {
                    break;
                }
                let text = String::from_utf8_lossy(&buffer[..n]);
                tracing::debug!(child = name, message = %text, "media child output");
                // Bounded diagnostic tail; do not accumulate an unbounded log line.
                let mut tail = diagnostic.lock().unwrap();
                tail.push_str(&format!("{name}: {text}"));
                if tail.len() > 4096 {
                    let mut start = tail.len() - 4096;
                    while !tail.is_char_boundary(start) {
                        start += 1;
                    }
                    tail.drain(..start);
                }
            }
        });
    }

    fn spawn(
        &mut self,
        name: &'static str,
        mut command: Command,
        camera: bool,
    ) -> Result<(), String> {
        command
            .kill_on_drop(true)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(target_os = "linux")]
        unsafe {
            // Ensure child processes (especially MediaMTX) exit if parent is SIGKILLed.
            command.pre_exec(|| {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = command
            .spawn()
            .map_err(|e| format!("启动 {name} 失败：{e}"))?;
        // Register ownership before doing any fallible pipe setup.
        self.children.push((name, child));
        let child = &mut self.children.last_mut().unwrap().1;
        let stderr = child.stderr.take().ok_or("子进程 stderr 不可用")?;
        let stdout = if camera { None } else { child.stdout.take() };
        self.drain(name, stderr);
        if let Some(stdout) = stdout {
            self.drain(name, stdout);
        }
        Ok(())
    }

    fn check_children(&mut self) -> Result<(), String> {
        for (name, child) in &mut self.children {
            if let Some(status) = child
                .try_wait()
                .map_err(|e| format!("检查 {name} 失败：{e}"))?
            {
                return Err(format!("{name} 已退出：{status}"));
            }
        }
        Ok(())
    }

    fn kill_all(&mut self) {
        for (_, child) in &mut self.children {
            let _ = child.start_kill();
        }
    }

    #[cfg(unix)]
    fn term_children_reverse(&self) {
        // Signal upstream producers (ffmpeg/rpicam) before mediamtx so it can flush the active fMP4 segment.
        for (_, child) in self.children.iter().rev() {
            if let Some(pid) = child.id() {
                unsafe {
                    libc::kill(pid as libc::pid_t, libc::SIGTERM);
                }
            }
        }
    }

    async fn cleanup(&mut self) {
        #[cfg(unix)]
        {
            self.term_children_reverse();
            let graceful_deadline = Instant::now() + Duration::from_millis(2500);
            for (name, child) in self.children.iter_mut().rev() {
                match tokio::time::timeout_at(graceful_deadline, child.wait()).await {
                    Ok(Ok(_)) => {}
                    Ok(Err(err)) => {
                        tracing::warn!(child = name, error = %err, "media child graceful wait failed");
                    }
                    Err(_) => {
                        let _ = child.start_kill();
                        match tokio::time::timeout(Duration::from_millis(500), child.wait()).await {
                            Ok(Ok(_)) => {}
                            result => {
                                tracing::warn!(child = name, ?result, "media child force reap failed");
                            }
                        }
                    }
                }
            }
        }
        #[cfg(not(unix))]
        {
            self.kill_all();
            let deadline = Instant::now() + Duration::from_secs(3);
            for (name, child) in &mut self.children {
                match tokio::time::timeout_at(deadline, child.wait()).await {
                    Ok(Ok(_)) => {}
                    result => tracing::warn!(child = name, ?result, "media child reap failed"),
                }
            }
        }
        // After kill/reap, allow pipe readers to consume their buffered tail.
        let deadline = Instant::now() + Duration::from_secs(1);
        while !self.logs.is_empty() {
            if tokio::time::timeout_at(deadline, self.logs.join_next())
                .await
                .is_err()
            {
                self.logs.abort_all();
                while self.logs.join_next().await.is_some() {}
                break;
            }
        }
    }
}

struct Pipeline {
    resources: Option<Resources>,
    video: Arc<Video>,
}

impl Drop for Pipeline {
    fn drop(&mut self) {
        self.video.media_ready(false);
        if let Some(mut resources) = self.resources.take() {
            if !self.video.stopped() {
                self.video.set_state(
                    CaptureState::Reconnecting,
                    Some("H264 pipeline canceled".into()),
                );
            }
            resources.kill_all();
            // Cancellation must not detach running children or their log readers.
            // If the runtime itself is gone, kill_on_drop + Tokio's reaper is the fallback.
            if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                runtime.spawn(async move { resources.cleanup().await });
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PathProgress {
    ready: bool,
    bytes_received: u64,
}

async fn path_progress(client: &reqwest::Client, config: &Config) -> Result<PathProgress, String> {
    client
        .get(format!(
            "http://127.0.0.1:{}/v3/paths/get/live",
            config.media.api_port
        ))
        .send()
        .await
        .map_err(|e| e.to_string())?
        .error_for_status()
        .map_err(|e| e.to_string())?
        .json::<PathProgress>()
        .await
        .map_err(|e| e.to_string())
}

async fn stopped(stop: &mut watch::Receiver<bool>) {
    loop {
        if *stop.borrow_and_update() {
            return;
        }
        if stop.changed().await.is_err() {
            return;
        }
    }
}

async fn attempt(
    pipeline: &mut Pipeline,
    client: &reqwest::Client,
    stop: &mut watch::Receiver<bool>,
) -> Result<(), String> {
    let video = &pipeline.video;
    let config = &video.config;
    let resources = pipeline.resources.as_mut().unwrap();
    let mut mtx = Command::new(&config.media.mediamtx_binary);
    mtx.arg(resources._yaml.path()).stdin(Stdio::null());
    // MTX_* environment settings could silently override private bindings/auth.
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("MTX_") {
            mtx.env_remove(key);
        }
    }
    resources.spawn("mediamtx", mtx, false)?;
    let startup_deadline = Instant::now() + config.capture.frame_timeout();
    loop {
        resources.check_children()?;
        let url = format!("http://127.0.0.1:{}/v3/paths/list", config.media.api_port);
        let result = tokio::select! {
            biased;
            _ = stopped(stop) => return Ok(()),
            result = client.get(url).send() => result,
        };
        if result.is_ok_and(|r| r.status().is_success()) {
            break;
        }
        if Instant::now() >= startup_deadline {
            return Err("MediaMTX API 启动超时".into());
        }
        tokio::select! {
            _ = stopped(stop) => return Ok(()),
            _ = tokio::time::sleep(Duration::from_millis(200)) => {}
        }
    }
    let input = match config.capture.source {
        Source::TestPattern => Stdio::null(),
        Source::Rpicam => {
            let mut camera = Command::new(&config.capture.binary);
            camera.args(camera_args(config)).stdin(Stdio::null());
            resources.spawn("rpicam", camera, true)?;
            let stdout = resources
                .children
                .last_mut()
                .unwrap()
                .1
                .stdout
                .take()
                .ok_or("rpicam H264 stdout 不可用")?;
            stdout
                .try_into()
                .map_err(|e: std::io::Error| format!("连接 H264 管道失败：{e}"))?
        }
    };
    let mut ffmpeg = Command::new(&config.media.ffmpeg_binary);
    ffmpeg.args(ffmpeg_args(config)).stdin(input);
    resources.spawn("ffmpeg", ffmpeg, false)?;

    let mut ticker = tokio::time::interval(Duration::from_millis(500));
    ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut last_bytes = None;
    let mut last_progress = Instant::now();
    loop {
        tokio::select! {
            biased;
            _ = stopped(stop) => return Ok(()),
            _ = ticker.tick() => {}
        }
        resources.check_children()?;
        let sample = tokio::select! {
            biased;
            _ = stopped(stop) => return Ok(()),
            result = path_progress(client, config) => result,
        };
        match sample {
            Ok(sample) if sample.ready => {
                video.media_ready(true);
                video.media_progress(sample.bytes_received);
                if last_bytes.is_some_and(|previous| sample.bytes_received > previous) {
                    last_progress = Instant::now();
                }
                last_bytes = Some(sample.bytes_received);
            }
            result => {
                video.media_ready(false);
                last_bytes = None;
                tracing::debug!(error = ?result.err(), "live path not ready");
            }
        }
        if Instant::now().duration_since(last_progress) >= config.capture.frame_timeout() {
            return Err("H264 超时：live 未就绪或 bytesReceived 未实际增长".into());
        }
    }
}

/// Run until stop (or sender closure), retrying failed pipelines with capped backoff.
pub async fn run(video: Arc<Video>, mut stop: watch::Receiver<bool>) {
    let client = match reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(1))
        .build()
    {
        Ok(client) => client,
        Err(error) => {
            video.set_state(
                CaptureState::Stopped,
                Some(format!("媒体 HTTP 客户端失败：{error}")),
            );
            return;
        }
    };
    let mut backoff = Duration::from_millis(500);
    while !*stop.borrow() && stop.has_changed().is_ok() && !video.stopped() {
        video.set_state(CaptureState::Starting, None);
        let result = (|| -> Result<Pipeline, String> {
            if let Some(recording) = &video.config.recording {
                crate::recording::ensure_dir(recording)?;
            }
            let mut yaml = tempfile::Builder::new()
                .prefix("catfriend-mediamtx-")
                .suffix(".yml")
                .tempfile()
                .map_err(|e| e.to_string())?;
            yaml.write_all(config_yaml(&video.config).as_bytes())
                .map_err(|e| e.to_string())?;
            yaml.flush().map_err(|e| e.to_string())?;
            Ok(Pipeline {
                resources: Some(Resources {
                    children: Vec::new(),
                    logs: JoinSet::new(),
                    diagnostic: Arc::new(Mutex::new(String::new())),
                    _yaml: yaml,
                }),
                video: video.clone(),
            })
        })();
        let error = match result {
            Ok(mut pipeline) => {
                let result = attempt(&mut pipeline, &client, &mut stop).await;
                let healthy = video.media_health();
                video.media_ready(false);
                // Retain ownership during await: cancellation invokes Pipeline::drop.
                let resources = pipeline.resources.as_mut().unwrap();
                resources.cleanup().await;
                let tail = resources.diagnostic.lock().unwrap().clone();
                pipeline.resources.take();
                if healthy {
                    backoff = Duration::from_millis(500);
                }
                match result {
                    Ok(()) => break,
                    Err(error) => format!("{error}；{tail}"),
                }
            }
            Err(error) => error,
        };
        if *stop.borrow() || stop.has_changed().is_err() || video.stopped() {
            break;
        }
        tracing::warn!(%error, ?backoff, "H264 pipeline reconnecting");
        video.set_state(CaptureState::Reconnecting, Some(error));
        tokio::select! {
            _ = stopped(&mut stop) => break,
            _ = tokio::time::sleep(backoff) => {}
        }
        backoff = (backoff * 2).min(Duration::from_secs(5));
    }
    video.set_state(CaptureState::Stopped, None);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn yaml_restricts_listeners_auth_and_publishers() {
        let mut config = Config::default();
        config.media.media_ip = "fd00::2".parse().unwrap();
        config.server.max_viewers = 3;
        let yaml = config_yaml(&config);
        for expected in [
            "rtspTransports: [tcp]",
            "rtspAddress: \"127.0.0.1:8554\"",
            "webrtcAddress: \"127.0.0.1:8889\"",
            "apiAddress: \"127.0.0.1:9997\"",
            "webrtcLocalUDPAddress: \"[fd00::2]:8189\"",
            "webrtcAdditionalHosts: [\"fd00::2\"]",
            "webrtcIPsFromInterfaces: false",
            "ips: [\"127.0.0.1\", \"::1\"]",
            "overridePublisher: false",
            "maxReaders: 3",
            "hls: false",
            "rtmp: false",
            "srt: false",
            "playback: false",
            "moq: false",
        ] {
            assert!(yaml.contains(expected), "missing {expected}");
        }
        assert!(!yaml.contains("ips: []"));
        assert!(!yaml.contains("record: true"));
    }

    #[test]
    fn yaml_enables_fmp4_recording_when_configured() {
        let mut config = Config {
            mode: crate::config::Mode::Webrtc,
            ..Config::default()
        };
        config.recording = Some(crate::config::Recording {
            dir: std::path::PathBuf::from("/var/lib/catfriend/recordings"),
            ..crate::config::Recording::default()
        });
        let yaml = config_yaml(&config);
        for expected in [
            "record: true",
            "recordPath: \"/var/lib/catfriend/recordings/%path/%Y-%m-%d_%H-%M-%S-%f\"",
            "recordFormat: fmp4",
            "recordPartDuration: 1s",
            "recordSegmentDuration: 60s",
            "recordDeleteAfter: 0s",
        ] {
            assert!(yaml.contains(expected), "missing {expected}");
        }
    }

    #[test]
    fn test_source_encodes_baseline_and_pi_copies_timestamped_h264() {
        let mut config = Config::default();
        let args = ffmpeg_args(&config);
        for pair in [
            ["-c:v", "libx264"],
            ["-profile:v", "baseline"],
            ["-tune", "zerolatency"],
            ["-bf", "0"],
            ["-rtsp_transport", "tcp"],
        ] {
            assert!(args.windows(2).any(|window| window == pair));
        }
        assert!(args.iter().any(|arg| arg.starts_with("testsrc2=")));
        config.capture.source = Source::Rpicam;
        let args = ffmpeg_args(&config);
        for pair in [
            ["-c:v", "copy"],
            ["-framerate", "5"],
            ["-fflags", "+genpts"],
            ["-f", "h264"],
            ["-i", "pipe:0"],
        ] {
            assert!(args.windows(2).any(|window| window == pair));
        }
        assert!(!args.iter().any(|arg| arg == "libx264"));
        let args = camera_args(&config);
        assert!(args.windows(2).any(|window| window == ["--codec", "h264"]));
        assert!(args.contains(&"--inline".into()));
    }

    #[tokio::test]
    async fn partial_spawn_failure_kills_and_reaps_registered_child_and_drains_logs() {
        let video = Video::new(Config::default());
        let mut pipeline = Pipeline {
            video,
            resources: Some(Resources {
                children: Vec::new(),
                logs: JoinSet::new(),
                diagnostic: Arc::new(Mutex::new(String::new())),
                _yaml: NamedTempFile::new().unwrap(),
            }),
        };
        let resources = pipeline.resources.as_mut().unwrap();
        let mut command = Command::new("/bin/sleep");
        command.arg("60").stdin(Stdio::null());
        resources.spawn("sleeper", command, false).unwrap();
        assert!(resources
            .spawn(
                "missing",
                Command::new("/nonexistent/catfriend-binary"),
                false
            )
            .is_err());
        resources.cleanup().await;
        assert!(resources.children[0].1.try_wait().unwrap().is_some());
        assert!(resources.logs.is_empty());
        pipeline.resources.take();
    }

    #[tokio::test]
    async fn drains_output_and_keeps_a_bounded_utf8_diagnostic_tail() {
        use tokio::io::AsyncWriteExt;
        let mut resources = Resources {
            children: Vec::new(),
            logs: JoinSet::new(),
            diagnostic: Arc::new(Mutex::new(String::new())),
            _yaml: NamedTempFile::new().unwrap(),
        };
        let (mut writer, reader) = tokio::io::duplex(1024);
        resources.drain("noisy", reader);
        writer
            .write_all("猫".repeat(10000).as_bytes())
            .await
            .unwrap();
        drop(writer);
        resources.cleanup().await;
        let tail = resources.diagnostic.lock().unwrap();
        assert!(!tail.is_empty());
        assert!(tail.len() <= 4096);
        assert!(tail.ends_with('猫'));
        assert!(resources.logs.is_empty());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn canceled_pipeline_reaps_child_removes_yaml_and_clears_health() {
        let config = Config {
            mode: crate::config::Mode::Webrtc,
            ..Config::default()
        };
        let video = Video::new(config);
        video.media_ready(true);
        video.media_progress(100);
        video.media_progress(200);
        assert!(video.media_health());
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let owner = video.clone();
        let task = tokio::spawn(async move {
            let mut pipeline = Pipeline {
                video: owner,
                resources: Some(Resources {
                    children: Vec::new(),
                    logs: JoinSet::new(),
                    diagnostic: Arc::new(Mutex::new(String::new())),
                    _yaml: NamedTempFile::new().unwrap(),
                }),
            };
            let resources = pipeline.resources.as_mut().unwrap();
            let mut command = Command::new("/bin/sleep");
            command.arg("60").stdin(Stdio::null());
            resources.spawn("sleeper", command, false).unwrap();
            sender
                .send((
                    resources.children[0].1.id().unwrap(),
                    resources._yaml.path().to_owned(),
                ))
                .unwrap();
            std::future::pending::<()>().await;
            drop(pipeline);
        });
        let (pid, yaml) = receiver.await.unwrap();
        task.abort();
        let _ = task.await;
        assert!(!video.media_health());
        tokio::time::timeout(Duration::from_secs(5), async {
            while yaml.exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("cancellation cleanup did not finish");
        let status = Command::new("/bin/kill")
            .args(["-0", &pid.to_string()])
            .stderr(Stdio::null())
            .status()
            .await
            .unwrap();
        assert!(
            !status.success(),
            "child remains alive or unreaped after cancellation"
        );
    }

    #[tokio::test]
    async fn stop_or_sender_closure_is_observed_without_false_update_stopping() {
        let (sender, mut receiver) = watch::channel(false);
        sender.send_replace(false);
        assert!(
            tokio::time::timeout(Duration::from_millis(10), stopped(&mut receiver))
                .await
                .is_err()
        );
        sender.send_replace(true);
        stopped(&mut receiver).await;
        let (sender, mut receiver) = watch::channel(false);
        drop(sender);
        stopped(&mut receiver).await;
    }

    /// Opt-in real-binary check; does not install tools or leave a service running.
    #[tokio::test]
    #[ignore = "requires MediaMTX v1.21.4 and FFmpeg/libx264 on PATH"]
    async fn real_test_pattern_publishes_h264_and_stops() {
        let mut config = Config {
            mode: crate::config::Mode::Webrtc,
            ..Config::default()
        };
        config.capture.fps = 15;
        config.media.mediamtx_binary =
            std::env::var("CATFRIEND_TEST_MEDIAMTX").unwrap_or_else(|_| "mediamtx".into());
        config.media.ffmpeg_binary =
            std::env::var("CATFRIEND_TEST_FFMPEG").unwrap_or_else(|_| "ffmpeg".into());
        // Independent of the normal example/service ports.
        config.media.rtsp_port = 18554;
        config.media.whep_port = 18889;
        config.media.api_port = 19997;
        config.media.udp_port = 18189;
        let video = Video::new(config);
        let (sender, receiver) = watch::channel(false);
        // Keep the supervisor future owned, not a detached JoinHandle.
        let mut supervisor = Box::pin(run(video.clone(), receiver));
        let monitor = async {
            tokio::time::timeout(Duration::from_secs(20), async {
                while !video.media_health() {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            })
            .await?;
            let client = reqwest::Client::builder().no_proxy().build().unwrap();
            let first = path_progress(&client, &video.config).await.unwrap();
            tokio::time::sleep(Duration::from_secs(1)).await;
            let second = path_progress(&client, &video.config).await.unwrap();
            assert!(first.ready && second.ready);
            assert!(second.bytes_received > first.bytes_received);
            let status = serde_json::to_value(video.status()).unwrap();
            assert_eq!(status["measured_fps"], 0.0);
            assert_eq!(status["frame_sequence"], serde_json::Value::Null);
            assert!(status["bitrate_bps"].as_u64().unwrap() > 0);
            Ok::<(), tokio::time::error::Elapsed>(())
        };
        let result = tokio::select! {
            _ = &mut supervisor => panic!("supervisor stopped before media became healthy"),
            result = monitor => result,
        };
        sender.send_replace(true);
        tokio::time::timeout(Duration::from_secs(6), supervisor)
            .await
            .unwrap();
        assert!(video.stopped());
        assert!(!video.media_health());
        result.expect("no real H264 byte progress within 20 seconds");
    }
}
