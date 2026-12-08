mod capture;
mod config;
mod frame;
mod gimbal;
mod http;
mod media;
mod recording;
mod store;
mod stream;
mod transport;
mod whep;

use std::{path::PathBuf, time::Duration};
use tokio::sync::watch;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();
    let mut args = std::env::args().skip(1);
    let path = match (args.next().as_deref(), args.next(), args.next()) {
        (Some("--config"), Some(path), None) => PathBuf::from(path),
        (Some("--help" | "-h"), None, None) => {
            println!("用法：catfriend-video --config <TOML文件>\nMac测试：--config config/mac.example.toml");
            return Ok(());
        }
        _ => return Err("用法：catfriend-video --config <TOML文件>".into()),
    };
    let config = config::Config::load(&path)?;
    let event_store = match &config.recording {
        Some(recording) => {
            recording::ensure_dir(recording)?;
            Some(store::Store::open(&recording.resolved_db_path())?)
        }
        None => None,
    };
    let write_timeout = Duration::from_millis(config.server.write_timeout_ms);
    let listener = tokio::net::TcpListener::bind(config.server.listen).await?;
    let playback_listener = match &config.recording {
        Some(recording) => Some(tokio::net::TcpListener::bind(recording.playback_listen).await?),
        None => None,
    };
    tracing::info!(
        address = %listener.local_addr()?,
        playback = ?playback_listener.as_ref().and_then(|l| l.local_addr().ok()),
        source = ?config.capture.source,
        recording = config.recording.is_some(),
        "设备端视频服务启动"
    );
    let recording_config = config.recording.clone();
    let video = stream::Video::new(config);
    let sessions = whep::Sessions::new(video.clone());
    let gimbal = gimbal::Control::new(video.clone());
    let app = http::router_with_sessions(video.clone(), sessions.clone(), gimbal.clone());
    let (stop_sender, stop_receiver) = watch::channel(false);
    let session_task = tokio::spawn(sessions.run(stop_sender.subscribe()));
    let gimbal_stop = stop_sender.subscribe();
    let gimbal_task = tokio::spawn(async move { gimbal.watch_jog(gimbal_stop).await });
    let mut playback_task = tokio::spawn({
        let mut stop = stop_sender.subscribe();
        let rec = recording_config.clone();
        let store = event_store.clone();
        async move {
            match (playback_listener, rec, store) {
                (Some(listener), Some(recording), Some(store)) => {
                    let playback_app = http::playback_router(std::sync::Arc::new(recording), store);
                    transport::serve(listener, playback_app, write_timeout, stop).await
                }
                _ => {
                    loop {
                        if *stop.borrow_and_update() || stop.changed().await.is_err() {
                            break;
                        }
                    }
                    Ok(())
                }
            }
        }
    });
    let mut cleanup_task = tokio::spawn({
        let mut stop = stop_sender.subscribe();
        let store = event_store.clone();
        async move {
            match recording_config {
                Some(recording) => recording::run(recording, store, stop).await,
                None => loop {
                    if *stop.borrow_and_update() || stop.changed().await.is_err() {
                        break;
                    }
                },
            }
        }
    });
    let mut capture_task = tokio::spawn({
        let video = video.clone();
        async move {
            match video.config.mode {
                config::Mode::Mjpeg => capture::run(video, stop_receiver).await,
                config::Mode::Webrtc => media::run(video, stop_receiver).await,
            }
        }
    });
    let server = transport::serve(listener, app, write_timeout, stop_sender.subscribe());
    tokio::pin!(server);
    let result = tokio::select! {
        result = &mut server => {
            stop_sender.send_replace(true);
            result
        },
        result = &mut playback_task => {
            tracing::error!(?result, "回放服务提前结束，停止服务");
            stop_sender.send_replace(true);
            server.await
        },
        result = &mut capture_task => {
            tracing::error!(?result, "采集任务提前结束，停止服务");
            stop_sender.send_replace(true);
            server.await
        },
        result = &mut cleanup_task => {
            tracing::error!(?result, "录像清理任务提前结束，停止服务以防磁盘写满");
            stop_sender.send_replace(true);
            server.await
        },
        _ = shutdown_signal() => {
            tracing::info!("准备停止采集和观看连接");
            video.set_state(stream::CaptureState::Stopped, None);
            stop_sender.send_replace(true);
            server.await
        }
    };
    stop_sender.send_replace(true);
    video.set_state(stream::CaptureState::Stopped, None);
    if !capture_task.is_finished() {
        let _ = capture_task.await;
    }
    if !cleanup_task.is_finished() {
        let _ = cleanup_task.await;
    }
    if !playback_task.is_finished() {
        let _ = playback_task.await;
    }
    let _ = session_task.await;
    let _ = gimbal_task.await;
    result?;
    Ok(())
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("无法注册 SIGTERM");
        let mut hangup = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup())
            .expect("无法注册 SIGHUP");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
            _ = hangup.recv() => {}
        }
    }
    #[cfg(not(unix))]
    let _ = tokio::signal::ctrl_c().await;
}
