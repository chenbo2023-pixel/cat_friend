use serde::Deserialize;
use std::{
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Mjpeg,
    Webrtc,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub mode: Mode,
    pub server: Server,
    pub capture: Capture,
    pub media: Media,
    pub recording: Option<Recording>,
    pub gimbal: Option<crate::gimbal::Config>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Recording {
    pub dir: PathBuf,
    pub db_path: Option<PathBuf>,
    pub playback_listen: SocketAddr,
    pub segment_secs: u64,
    pub part_secs: u64,
    pub retention_hours: u64,
    pub max_bytes: u64,
    pub min_free_bytes: u64,
    pub cleanup_interval_secs: u64,
}

impl Default for Recording {
    fn default() -> Self {
        Self {
            dir: PathBuf::new(),
            db_path: None,
            playback_listen: "127.0.0.1:8091".parse().unwrap(),
            segment_secs: 60,
            part_secs: 1,
            retention_hours: 12,
            max_bytes: 12 * 1024 * 1024 * 1024,
            min_free_bytes: 2 * 1024 * 1024 * 1024,
            cleanup_interval_secs: 60,
        }
    }
}

impl Recording {
    pub fn resolved_db_path(&self) -> PathBuf {
        self.db_path
            .clone()
            .unwrap_or_else(|| self.dir.join("catfriend.db"))
    }

    pub fn validate(&self) -> Result<(), String> {
        let dir_str = self
            .dir
            .to_str()
            .ok_or_else(|| "recording.dir 必须是有效的 UTF-8 路径".to_owned())?;
        if dir_str.trim().is_empty() {
            return Err("recording.dir 不能为空".into());
        }
        if dir_str.contains('\n') || dir_str.contains('\r') || dir_str.contains('\0') {
            return Err("recording.dir 不能包含控制字符".into());
        }
        if let Some(db_path) = &self.db_path {
            let db_str = db_path
                .to_str()
                .ok_or_else(|| "recording.db_path 必须是有效的 UTF-8 路径".to_owned())?;
            if db_str.trim().is_empty() {
                return Err("recording.db_path 不能为空".into());
            }
            if db_str.contains('\n') || db_str.contains('\r') || db_str.contains('\0') {
                return Err("recording.db_path 不能包含控制字符".into());
            }
        }
        if !self.playback_listen.ip().is_loopback() || self.playback_listen.port() == 0 {
            return Err("recording.playback_listen 必须是回环地址且端口非零（仅经 SSH 转发访问）".into());
        }
        if !(5..=600).contains(&self.segment_secs) {
            return Err("recording.segment_secs 必须在 5..=600 秒".into());
        }
        if !(1..=10).contains(&self.part_secs) || self.part_secs > self.segment_secs {
            return Err("recording.part_secs 必须在 1..=10 秒且不得大于 segment_secs".into());
        }
        if !(1..=168).contains(&self.retention_hours) {
            return Err("recording.retention_hours 必须在 1..=168 小时".into());
        }
        if self.max_bytes < 10 * 1024 * 1024 {
            return Err("recording.max_bytes 至少为 10 MiB".into());
        }
        if !(5..=3600).contains(&self.cleanup_interval_secs) {
            return Err("recording.cleanup_interval_secs 必须在 5..=3600 秒".into());
        }
        Ok(())
    }
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Media {
    pub mediamtx_binary: String,
    pub ffmpeg_binary: String,
    pub rtsp_port: u16,
    pub whep_port: u16,
    pub api_port: u16,
    pub udp_port: u16,
    pub media_ip: IpAddr,
    pub bitrate: u32,
    pub keyframe_frames: u32,
}

impl Default for Media {
    fn default() -> Self {
        Self {
            mediamtx_binary: "mediamtx".into(),
            ffmpeg_binary: "ffmpeg".into(),
            rtsp_port: 8554,
            whep_port: 8889,
            api_port: 9997,
            udp_port: 8189,
            media_ip: IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
            bitrate: 1_500_000,
            keyframe_frames: 15,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Server {
    pub listen: SocketAddr,
    pub max_viewers: usize,
    pub write_timeout_ms: u64,
}

impl Default for Server {
    fn default() -> Self {
        Self {
            listen: "127.0.0.1:8090".parse().unwrap(),
            max_viewers: 4,
            write_timeout_ms: 10000,
        }
    }
}

#[derive(Debug, Clone, Copy, Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    TestPattern,
    Rpicam,
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Capture {
    pub source: Source,
    pub binary: String,
    pub camera: u32,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub quality: u8,
    pub max_frame_bytes: usize,
    pub stale_after_ms: u64,
    pub frame_timeout_ms: u64,
}

impl Default for Capture {
    fn default() -> Self {
        Self {
            source: Source::TestPattern,
            binary: "rpicam-vid".into(),
            camera: 0,
            width: 640,
            height: 480,
            fps: 5,
            quality: 75,
            max_frame_bytes: 4 * 1024 * 1024,
            stale_after_ms: 5000,
            frame_timeout_ms: 15000,
        }
    }
}

impl Config {
    pub fn load(path: &Path) -> Result<Self, Box<dyn std::error::Error>> {
        let config: Self = toml::from_str(&std::fs::read_to_string(path)?)?;
        config.validate().map_err(std::io::Error::other)?;
        Ok(config)
    }

    fn validate(&self) -> Result<(), String> {
        if let Some(recording) = &self.recording {
            if self.mode != Mode::Webrtc {
                return Err("录像功能只在 WebRTC 模式下启用".into());
            }
            recording.validate()?;
        }
        if let Some(gimbal) = &self.gimbal {
            if self.mode != Mode::Webrtc {
                return Err("云台控制只在 WebRTC 页面启用".into());
            }
            gimbal.validate()?;
        }
        let ip = self.server.listen.ip();
        let private = match ip {
            std::net::IpAddr::V4(ip) => ip.is_private(),
            std::net::IpAddr::V6(ip) => ip.is_unique_local(),
        };
        if !ip.is_loopback() && !private {
            return Err("listen 必须是回环或私网地址；服务依赖 WireGuard 准入".into());
        }
        if self.server.listen.port() == 0 || !(1..=16).contains(&self.server.max_viewers) {
            return Err("端口不能为 0，max_viewers 必须在 1..=16".into());
        }
        if !(1000..=60000).contains(&self.server.write_timeout_ms) {
            return Err("write_timeout_ms 必须在 1000..=60000".into());
        }
        let c = &self.capture;
        if !(16..=1920).contains(&c.width)
            || !(16..=1080).contains(&c.height)
            || c.width % 2 != 0
            || c.height % 2 != 0
        {
            return Err("画面宽高必须是偶数，范围为 16..=1920 × 16..=1080".into());
        }
        if !(1..=30).contains(&c.fps) || !(1..=100).contains(&c.quality) {
            return Err("fps 必须在 1..=30，quality 必须在 1..=100".into());
        }
        if !(64 * 1024..=16 * 1024 * 1024).contains(&c.max_frame_bytes) {
            return Err("max_frame_bytes 必须在 64KiB..=16MiB".into());
        }
        if c.stale_after_ms < 3000 / u64::from(c.fps)
            || c.stale_after_ms > 60000
            || c.frame_timeout_ms < c.stale_after_ms
            || c.frame_timeout_ms > 120000
        {
            return Err(
                "帧过期时间需至少覆盖三个帧间隔；采集超时不得小于过期时间，最大 120 秒".into(),
            );
        }
        if c.binary.trim().is_empty() {
            return Err("rpicam binary 不能为空".into());
        }
        let m = &self.media;
        let private = match m.media_ip {
            IpAddr::V4(ip) => ip.is_private(),
            IpAddr::V6(ip) => ip.is_unique_local(),
        };
        if !m.media_ip.is_loopback() && !private {
            return Err("media_ip 必须是回环或私网地址（建议 WireGuard 地址）".into());
        }
        let mut ports = vec![
            self.server.listen.port(),
            m.rtsp_port,
            m.whep_port,
            m.api_port,
            m.udp_port,
        ];
        if let Some(recording) = &self.recording {
            ports.push(recording.playback_listen.port());
        }
        if ports
            .iter()
            .enumerate()
            .any(|(i, port)| *port == 0 || ports[..i].contains(port))
        {
            return Err("服务和媒体端口必须非零且互不相同".into());
        }
        if !(64_000..=50_000_000).contains(&m.bitrate) || !(1..=300).contains(&m.keyframe_frames) {
            return Err("bitrate 必须在 64000..=50000000，keyframe_frames 必须在 1..=300".into());
        }
        if m.mediamtx_binary.trim().is_empty() || m.ffmpeg_binary.trim().is_empty() {
            return Err("mediamtx_binary 和 ffmpeg_binary 不能为空".into());
        }
        Ok(())
    }
}

impl Capture {
    pub fn frame_timeout(&self) -> Duration {
        Duration::from_millis(self.frame_timeout_ms)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_webrtc_settings_and_rejects_unsafe_media() {
        let valid = "mode = 'webrtc'\n[media]\nmedia_ip = '10.8.0.2'\n";
        let config = toml::from_str::<Config>(valid).expect("WebRTC config must parse");
        assert!(config.validate().is_ok());
        for settings in [
            "media_ip = '0.0.0.0'",
            "media_ip = '8.8.8.8'",
            "media_ip = '::'",
            "rtsp_port = 8889",
            "api_port = 8090",
            "udp_port = 0",
            "bitrate = 0",
            "bitrate = 50000001",
            "keyframe_frames = 0",
            "keyframe_frames = 301",
            "ffmpeg_binary = ' '",
        ] {
            let config =
                toml::from_str::<Config>(&format!("mode = 'webrtc'\n[media]\n{settings}")).unwrap();
            assert!(config.validate().is_err(), "{settings}");
        }
    }

    #[test]
    fn existing_examples_still_load_without_mode_or_media() {
        for text in [
            include_str!("../config/mac.example.toml"),
            include_str!("../config/pi.example.toml"),
        ] {
            let config: Config = toml::from_str(text).unwrap();
            assert!(config.validate().is_ok());
        }
    }

    #[test]
    fn defaults_are_mjpeg_and_webrtc_examples_validate() {
        assert_eq!(Config::default().mode, Mode::Mjpeg);
        assert_eq!(toml::from_str::<Config>("").unwrap().mode, Mode::Mjpeg);
        for text in [
            include_str!("../config/mac.webrtc.example.toml"),
            include_str!("../config/pi.webrtc.example.toml"),
        ] {
            let config: Config = toml::from_str(text).unwrap();
            assert_eq!(config.mode, Mode::Webrtc);
            assert!(config.validate().is_ok());
        }
        assert_eq!(serde_json::to_string(&Mode::Webrtc).unwrap(), "\"webrtc\"");
        assert_eq!(serde_json::to_string(&Mode::Mjpeg).unwrap(), "\"mjpeg\"");
    }

    #[test]
    fn rejects_public_binding_and_resource_abuse() {
        let mut config = Config::default();
        assert!(config.validate().is_ok());
        config.server.listen = "0.0.0.0:8090".parse().unwrap();
        assert!(config.validate().is_err());
        config.server.listen = "10.0.0.3:8090".parse().unwrap();
        config.capture.width = u32::MAX;
        assert!(config.validate().is_err());
        config.capture.width = 640;
        config.capture.fps = 0;
        assert!(config.validate().is_err());
    }

    #[test]
    fn rejects_misspelled_configuration() {
        assert!(toml::from_str::<Config>("[capture]\nframerate = 5").is_err());
    }

    #[test]
    fn validates_recording_settings_and_requires_webrtc_mode() {
        let valid = "mode = 'webrtc'\n[recording]\ndir = '/tmp/catfriend-rec'\n";
        let config = toml::from_str::<Config>(valid).expect("recording config must parse");
        assert!(config.validate().is_ok());
        let rec = config.recording.unwrap();
        assert_eq!(rec.segment_secs, 60);
        assert_eq!(rec.part_secs, 1);
        assert_eq!(rec.retention_hours, 12);
        assert_eq!(rec.resolved_db_path(), PathBuf::from("/tmp/catfriend-rec/catfriend.db"));

        let with_db = "mode = 'webrtc'\n[recording]\ndir = '/tmp/rec'\ndb_path = '/tmp/custom.db'\n";
        let cfg = toml::from_str::<Config>(with_db).unwrap();
        assert!(cfg.validate().is_ok());
        assert_eq!(cfg.recording.unwrap().resolved_db_path(), PathBuf::from("/tmp/custom.db"));

        // Recording is rejected in MJPEG mode.
        let mjpeg = "mode = 'mjpeg'\n[recording]\ndir = '/tmp/catfriend-rec'\n";
        assert!(toml::from_str::<Config>(mjpeg).unwrap().validate().is_err());

        for bad in [
            "dir = ''",
            "dir = '   '",
            "dir = '/tmp/rec'\ndb_path = ''",
            "dir = '/tmp/rec'\ndb_path = '   '",
            "dir = '/tmp/rec'\nsegment_secs = 4",
            "dir = '/tmp/rec'\nsegment_secs = 601",
            "dir = '/tmp/rec'\npart_secs = 0",
            "dir = '/tmp/rec'\nsegment_secs = 5\npart_secs = 6",
            "dir = '/tmp/rec'\nretention_hours = 0",
            "dir = '/tmp/rec'\nretention_hours = 169",
            "dir = '/tmp/rec'\nmax_bytes = 1024",
            "dir = '/tmp/rec'\ncleanup_interval_secs = 4",
            "dir = '/tmp/rec'\nplayback_listen = '10.0.0.3:8091'",
            "dir = '/tmp/rec'\nplayback_listen = '0.0.0.0:8091'",
            "dir = '/tmp/rec'\nplayback_listen = '127.0.0.1:0'",
            "dir = '/tmp/rec'\nplayback_listen = '127.0.0.1:8090'",
        ] {
            let cfg =
                toml::from_str::<Config>(&format!("mode = 'webrtc'\n[recording]\n{bad}")).unwrap();
            assert!(cfg.validate().is_err(), "{bad}");
        }
    }
}
