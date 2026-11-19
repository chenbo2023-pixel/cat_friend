//! WHEP signaling stays on loopback; media travels over the configured private IP.
use crate::{
    config::Mode,
    stream::{Video, Viewer},
};
use axum::{
    body::{to_bytes, Body},
    extract::{Path, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
    Router,
};
use reqwest::{Client, Url};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::watch;
use uuid::Uuid;

const MAX_SDP: usize = 64 * 1024;
const LEASE: Duration = Duration::from_secs(60);

struct Session {
    upstream: Url,
    expires: Instant,
    _viewer: Viewer,
}

pub struct Sessions {
    video: Arc<Video>,
    client: Client,
    upstream: Url,
    entries: Mutex<HashMap<Uuid, Session>>,
    closing: std::sync::atomic::AtomicBool,
}

impl Sessions {
    pub fn new(video: Arc<Video>) -> Arc<Self> {
        let upstream = Url::parse(&format!(
            "http://127.0.0.1:{}/live/whep",
            video.config.media.whep_port
        ))
        .expect("validated port");
        Arc::new(Self {
            video,
            client: Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(8))
                .build()
                .expect("HTTP client"),
            upstream,
            entries: Mutex::new(HashMap::new()),
            closing: std::sync::atomic::AtomicBool::new(false),
        })
    }

    fn session_url(&self, location: &str) -> Option<Url> {
        let url = self.upstream.join(location).ok()?;
        let id = url.path().strip_prefix("/live/whep/")?;
        if url.origin() != self.upstream.origin()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || Uuid::parse_str(id).is_err()
        {
            return None;
        }
        Some(url)
    }

    async fn delete_upstream(&self, url: Url) {
        if let Err(error) = self
            .client
            .delete(url)
            .timeout(Duration::from_secs(2))
            .send()
            .await
        {
            tracing::debug!(%error, "媒体会话清理请求失败");
        }
    }

    async fn create(self: Arc<Self>, offer: Vec<u8>, viewer: Viewer) -> Response {
        // This operation is spawned by the handler: HTTP cancellation cannot abandon
        // an accepted upstream session before it is registered for lease cleanup.
        if self.closing.load(std::sync::atomic::Ordering::Acquire) {
            return failure(StatusCode::SERVICE_UNAVAILABLE, "视频服务正在停止");
        }
        let result = self
            .client
            .post(self.upstream.clone())
            .header("content-type", "application/sdp")
            .body(offer)
            .send()
            .await;
        let mut response = match result {
            Ok(response) if response.status() == StatusCode::CREATED => response,
            Ok(_) => {
                return failure(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "视频源暂未就绪，请稍后重试",
                )
            }
            Err(_) => return failure(StatusCode::BAD_GATEWAY, "暂时无法建立画面连接"),
        };
        let Some(url) = response
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| self.session_url(v))
        else {
            return failure(StatusCode::BAD_GATEWAY, "媒体服务返回了无效会话地址");
        };
        let answer = async {
            let mut bytes = Vec::new();
            while let Some(chunk) = response.chunk().await? {
                if bytes.len() + chunk.len() > MAX_SDP {
                    return Err(std::io::Error::other("SDP too large").into());
                }
                bytes.extend_from_slice(&chunk);
            }
            Ok::<_, Box<dyn std::error::Error + Send + Sync>>(bytes)
        }
        .await;
        let answer = match answer {
            Ok(answer) if answer.starts_with(b"v=0") => answer,
            _ => {
                self.delete_upstream(url).await;
                return failure(StatusCode::BAD_GATEWAY, "媒体服务返回了无效播放参数");
            }
        };
        let id = Uuid::new_v4();
        {
            let mut entries = self.entries.lock().unwrap();
            if !self.closing.load(std::sync::atomic::Ordering::Acquire) {
                entries.insert(
                    id,
                    Session {
                        upstream: url.clone(),
                        expires: Instant::now() + LEASE,
                        _viewer: viewer,
                    },
                );
            }
        }
        if self.closing.load(std::sync::atomic::Ordering::Acquire) {
            self.remove(id).await;
            self.delete_upstream(url).await;
            return failure(StatusCode::SERVICE_UNAVAILABLE, "视频服务正在停止");
        }
        (
            StatusCode::CREATED,
            [
                (header::CONTENT_TYPE, "application/sdp".to_owned()),
                (header::LOCATION, format!("/api/whep/{id}")),
                (header::CACHE_CONTROL, "no-store".to_owned()),
            ],
            answer,
        )
            .into_response()
    }

    async fn remove(&self, id: Uuid) {
        let session = self.entries.lock().unwrap().remove(&id);
        if let Some(session) = session {
            // Keep its permit until upstream cleanup finishes.
            self.delete_upstream(session.upstream.clone()).await;
        }
    }

    pub async fn run(self: Arc<Self>, mut stop: watch::Receiver<bool>) {
        let mut interval = tokio::time::interval(Duration::from_secs(5));
        let mut cleanup = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                _ = stop.changed() => break,
                _ = cleanup.join_next(), if !cleanup.is_empty() => {}
                _ = interval.tick() => {
                    let expired: Vec<_> = {
                        let mut entries = self.entries.lock().unwrap();
                        let ids: Vec<_> = entries.iter().filter(|(_, s)| s.expires <= Instant::now())
                            .map(|(id, _)| *id).collect();
                        ids.into_iter().filter_map(|id| entries.remove(&id)).collect()
                    };
                    for session in expired {
                        let this = self.clone();
                        cleanup.spawn(async move {
                            this.delete_upstream(session.upstream.clone()).await;
                            drop(session);
                        });
                    }
                }
            }
        }
        self.closing
            .store(true, std::sync::atomic::Ordering::Release);
        let sessions: Vec<_> = self
            .entries
            .lock()
            .unwrap()
            .drain()
            .map(|(_, s)| s)
            .collect();
        for session in sessions {
            let this = self.clone();
            cleanup.spawn(async move {
                this.delete_upstream(session.upstream.clone()).await;
                drop(session);
            });
        }
        while cleanup.join_next().await.is_some() {}
    }
}

pub fn router(sessions: Arc<Sessions>) -> Router {
    Router::new()
        .route("/api/whep", post(create))
        .route("/api/whep/:id", axum::routing::delete(remove).patch(renew))
        .with_state(sessions)
}

fn failure(code: StatusCode, message: &str) -> Response {
    (
        code,
        [(header::CACHE_CONTROL, "no-store")],
        message.to_owned(),
    )
        .into_response()
}

fn same_origin(headers: &HeaderMap, video: &Video) -> bool {
    if headers
        .get("sec-fetch-site")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v != "same-origin" && v != "none")
    {
        return false;
    }
    let Some(origin) = headers.get(header::ORIGIN) else {
        return true;
    };
    let Ok(origin) = origin.to_str() else {
        return false;
    };
    let listen = video.config.server.listen;
    origin == format!("http://{listen}")
        || (listen.ip().is_loopback() && origin == format!("http://localhost:{}", listen.port()))
}

async fn create(State(sessions): State<Arc<Sessions>>, headers: HeaderMap, body: Body) -> Response {
    if !matches!(sessions.video.config.mode, Mode::Webrtc) || sessions.video.stopped() {
        return failure(
            StatusCode::SERVICE_UNAVAILABLE,
            "当前视频模式不可建立此连接",
        );
    }
    if !same_origin(&headers, &sessions.video) {
        return failure(StatusCode::FORBIDDEN, "请通过设备页面连接");
    }
    if headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        != Some("application/sdp")
    {
        return failure(StatusCode::UNSUPPORTED_MEDIA_TYPE, "需要播放协商参数");
    }
    let Some(viewer) = sessions.video.acquire_viewer() else {
        return failure(StatusCode::TOO_MANY_REQUESTS, "观看连接已达上限");
    };
    let offer = match tokio::time::timeout(Duration::from_secs(5), to_bytes(body, MAX_SDP)).await {
        Ok(Ok(bytes)) if bytes.starts_with(b"v=0") => bytes.to_vec(),
        _ => return failure(StatusCode::BAD_REQUEST, "播放协商参数无效或读取超时"),
    };
    match tokio::spawn(sessions.create(offer, viewer)).await {
        Ok(response) => response,
        Err(_) => failure(StatusCode::INTERNAL_SERVER_ERROR, "画面连接建立失败"),
    }
}

async fn remove(
    State(sessions): State<Arc<Sessions>>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Response {
    if !same_origin(&headers, &sessions.video) {
        return failure(StatusCode::FORBIDDEN, "请通过设备页面连接");
    }
    // Deletion must also complete if the client disconnects mid-request.
    let _ = tokio::spawn(async move { sessions.remove(id).await }).await;
    StatusCode::NO_CONTENT.into_response()
}

async fn renew(
    State(sessions): State<Arc<Sessions>>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Response {
    if !same_origin(&headers, &sessions.video) {
        return failure(StatusCode::FORBIDDEN, "请通过设备页面连接");
    }
    let mut entries = sessions.entries.lock().unwrap();
    match entries.get_mut(&id) {
        Some(session) if session.expires > Instant::now() => {
            session.expires = Instant::now() + LEASE;
            StatusCode::NO_CONTENT.into_response()
        }
        _ => failure(StatusCode::NOT_FOUND, "画面会话已过期，请重新连接"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    #[test]
    fn restricts_session_locations_to_fixed_loopback_stream() {
        let sessions = Sessions::new(Video::new(Config::default()));
        let id = Uuid::new_v4();
        assert!(sessions.session_url(&format!("/live/whep/{id}")).is_some());
        for location in [
            format!("http://example.com/live/whep/{id}"),
            format!("/other/whep/{id}"),
            format!("/live/whep/{id}?redirect=1"),
            "/live/whep/not-a-session".into(),
        ] {
            assert!(sessions.session_url(&location).is_none());
        }
    }

    #[test]
    fn rejects_cross_origin_session_mutations() {
        let video = Video::new(Config::default());
        let mut headers = HeaderMap::new();
        assert!(same_origin(&headers, &video));
        headers.insert(header::ORIGIN, "http://127.0.0.1:8090".parse().unwrap());
        assert!(same_origin(&headers, &video));
        headers.insert(header::ORIGIN, "https://example.com".parse().unwrap());
        assert!(!same_origin(&headers, &video));
        headers.remove(header::ORIGIN);
        headers.insert("sec-fetch-site", "cross-site".parse().unwrap());
        assert!(!same_origin(&headers, &video));
    }

    #[tokio::test]
    async fn expired_sessions_release_viewing_permits() {
        let mut config = Config::default();
        config.server.max_viewers = 1;
        let video = Video::new(config);
        let sessions = Sessions::new(video.clone());
        let id = Uuid::new_v4();
        sessions.entries.lock().unwrap().insert(
            id,
            Session {
                upstream: sessions.upstream.clone(),
                expires: Instant::now(),
                _viewer: video.acquire_viewer().unwrap(),
            },
        );
        assert!(video.acquire_viewer().is_none());
        sessions.remove(id).await;
        assert!(video.acquire_viewer().is_some());
    }

    #[tokio::test]
    async fn canceled_creation_is_registered_and_shutdown_deletes_it() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let deletes = Arc::new(AtomicUsize::new(0));
        let notify = Arc::new(tokio::sync::Notify::new());
        let create_notify = notify.clone();
        let delete_counter = deletes.clone();
        let mock = Router::new()
            .route(
                "/live/whep",
                post(move || {
                    let notify = create_notify.clone();
                    async move {
                        notify.notify_one();
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        (
                            StatusCode::CREATED,
                            [(header::LOCATION, format!("/live/whep/{}", Uuid::nil()))],
                            "v=0\r\n",
                        )
                    }
                }),
            )
            .route(
                "/live/whep/:id",
                axum::routing::delete(move || {
                    let deletes = delete_counter.clone();
                    async move {
                        deletes.fetch_add(1, Ordering::Relaxed);
                        StatusCode::NO_CONTENT
                    }
                }),
            );
        let upstream = tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
        let mut config = Config {
            mode: Mode::Webrtc,
            ..Config::default()
        };
        config.media.whep_port = port;
        config.server.max_viewers = 1;
        let video = Video::new(config);
        let sessions = Sessions::new(video.clone());
        let handler_sessions = sessions.clone();
        let mut headers = HeaderMap::new();
        headers.insert(header::CONTENT_TYPE, "application/sdp".parse().unwrap());
        let handler = tokio::spawn(async move {
            create(State(handler_sessions), headers, Body::from("v=0\r\n")).await
        });
        notify.notified().await;
        handler.abort();
        tokio::time::timeout(Duration::from_secs(2), async {
            while sessions.entries.lock().unwrap().is_empty() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert!(video.acquire_viewer().is_none());
        let (stop, receiver) = watch::channel(false);
        let cleaner = tokio::spawn(sessions.clone().run(receiver));
        stop.send_replace(true);
        cleaner.await.unwrap();
        assert_eq!(deletes.load(Ordering::Relaxed), 1);
        assert!(video.acquire_viewer().is_some());
        upstream.abort();
    }
}
