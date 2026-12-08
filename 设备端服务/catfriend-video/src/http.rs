use crate::{
    config::{Mode, Recording},
    recording,
    store::{Annotation, Event, EventFilter, NewAnnotation, Store, StoreError, UpsertEvent},
    stream::Video,
    whep::Sessions,
};
use axum::{
    body::Body,
    extract::{Path as AxumPath, Query, State},
    http::{header, HeaderMap, HeaderValue, Method, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use bytes::Bytes;
use serde::{Deserialize, Serialize};
use std::{convert::Infallible, io::SeekFrom, sync::Arc, time::Duration};
use tokio::io::{AsyncReadExt, AsyncSeekExt};

#[cfg(test)]
pub fn router(video: Arc<Video>) -> Router {
    let sessions = Sessions::new(video.clone());
    let gimbal = crate::gimbal::Control::new(video.clone());
    router_with_sessions(video, sessions, gimbal)
}

pub fn router_with_sessions(
    video: Arc<Video>,
    sessions: Arc<Sessions>,
    gimbal: Arc<crate::gimbal::Control>,
) -> Router {
    Router::new()
        .route("/", get(index))
        .route("/style.css", get(style))
        .route("/player.js", get(player))
        .route("/webrtc.js", get(webrtc_player))
        .route("/gimbal.js", get(gimbal_player))
        .route("/api/status", get(status))
        .route("/snapshot.jpg", get(snapshot))
        .route("/stream.mjpg", get(mjpeg))
        .with_state(video.clone())
        .merge(crate::gimbal::router(gimbal))
        .merge(crate::whep::router(sessions))
}

fn no_cache(mut response: Response) -> Response {
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-store, no-cache, must-revalidate"),
    );
    response.headers_mut().insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    response
}

async fn index(State(video): State<Arc<Video>>) -> Response {
    asset(
        "text/html; charset=utf-8",
        match video.config.mode {
            Mode::Mjpeg => include_str!("../static/index.html"),
            Mode::Webrtc => include_str!("../static/webrtc.html"),
        },
    )
}

async fn style() -> Response {
    asset(
        "text/css; charset=utf-8",
        include_str!("../static/style.css"),
    )
}

async fn player() -> Response {
    asset(
        "text/javascript; charset=utf-8",
        include_str!("../static/player.js"),
    )
}

async fn webrtc_player() -> Response {
    asset(
        "text/javascript; charset=utf-8",
        include_str!("../static/webrtc.js"),
    )
}

async fn gimbal_player() -> Response {
    asset(
        "text/javascript; charset=utf-8",
        include_str!("../static/gimbal.js"),
    )
}

fn asset(content_type: &'static str, body: &'static str) -> Response {
    no_cache(([(header::CONTENT_TYPE, content_type)], body).into_response())
}

async fn status(State(video): State<Arc<Video>>) -> Response {
    no_cache(Json(video.status()).into_response())
}

async fn snapshot(State(video): State<Arc<Video>>) -> Response {
    if matches!(video.config.mode, Mode::Webrtc) {
        return no_cache((StatusCode::CONFLICT, "请使用网页中的截图按钮").into_response());
    }
    match video.fresh_frame() {
        Some(frame) => no_cache(
            (
                [
                    ("content-type", "image/jpeg"),
                    ("x-frame-sequence", &frame.sequence.to_string()),
                    ("x-captured-at-ms", &frame.captured_at_ms.to_string()),
                ],
                frame.jpeg.clone(),
            )
                .into_response(),
        ),
        None => no_cache((StatusCode::SERVICE_UNAVAILABLE, "视频源尚无新鲜画面").into_response()),
    }
}

async fn mjpeg(State(video): State<Arc<Video>>) -> Response {
    if matches!(video.config.mode, Mode::Webrtc) {
        return no_cache((StatusCode::CONFLICT, "当前为实时视频播放模式").into_response());
    }
    if video.stopped() {
        return no_cache((StatusCode::SERVICE_UNAVAILABLE, "视频服务已停止").into_response());
    }
    let Some(viewer) = video.acquire_viewer() else {
        return no_cache((StatusCode::TOO_MANY_REQUESTS, "观看连接已达上限").into_response());
    };
    let mut receiver = video.subscribe();
    let stream = async_stream::stream! {
        let _viewer = viewer; // Body 被取消或断连时自动释放名额。
        let mut last_sequence = 0;
        loop {
            let frame = receiver.borrow_and_update().clone();
            if let Some(frame) = frame.filter(|f| video.is_fresh(f) && f.sequence > last_sequence) {
                last_sequence = frame.sequence;
                let header = format!(
                    "--catfriend-frame\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\nX-Frame-Sequence: {}\r\nX-Captured-At-Ms: {}\r\n\r\n",
                    frame.jpeg.len(), frame.sequence, frame.captured_at_ms
                );
                yield Ok::<Bytes, Infallible>(Bytes::from(header));
                yield Ok(Bytes::clone(&frame.jpeg));
                yield Ok(Bytes::from_static(b"\r\n"));
            }
            if video.stopped() {
                break;
            }
            // 无帧时关闭连接，浏览器按退避策略重连，不无限挂住旧画面。
            match tokio::time::timeout(
                Duration::from_millis(video.config.capture.frame_timeout_ms),
                receiver.changed()
            ).await {
                Ok(Ok(())) => {}
                _ => break,
            }
        }
        yield Ok(Bytes::from_static(b"--catfriend-frame--\r\n"));
    };
    no_cache(
        (
            [
                (
                    "content-type",
                    "multipart/x-mixed-replace; boundary=catfriend-frame",
                ),
                ("x-accel-buffering", "no"),
            ],
            Body::from_stream(stream),
        )
            .into_response(),
    )
}

#[derive(Clone)]
struct PlaybackState {
    recording: Arc<Recording>,
    store: Store,
}

/// Independent desktop playback and event-storage router, bound only to loopback (e.g. 127.0.0.1:8091).
/// Never merged into the 8090 live-view router.
pub fn playback_router(recording: Arc<Recording>, store: Store) -> Router {
    Router::new()
        .route("/", get(playback_index))
        .route("/playback.js", get(playback_script))
        .route("/api/recordings", get(list_recordings))
        .route("/api/recordings/:name", get(serve_recording).head(serve_recording))
        .route("/api/events", get(list_events).post(upsert_event))
        .route(
            "/api/events/:id/annotations",
            get(list_annotations).post(insert_annotations),
        )
        .with_state(PlaybackState { recording, store })
}

async fn playback_index() -> Response {
    asset(
        "text/html; charset=utf-8",
        include_str!("../static/playback.html"),
    )
}

async fn playback_script() -> Response {
    asset(
        "text/javascript; charset=utf-8",
        include_str!("../static/playback.js"),
    )
}

#[derive(Deserialize)]
struct RecordingsQuery {
    from: Option<i64>,
    to: Option<i64>,
}

#[derive(Serialize)]
struct SegmentDto {
    name: String,
    start_ms: i64,
    size_bytes: u64,
    url: String,
}

#[derive(Serialize)]
struct RecordingsResponse {
    segment_secs: u64,
    retention_hours: u64,
    max_bytes: u64,
    available_disk_bytes: Option<u64>,
    total_bytes: u64,
    segments: Vec<SegmentDto>,
}

async fn list_recordings(
    State(state): State<PlaybackState>,
    Query(query): Query<RecordingsQuery>,
) -> Response {
    let rec = &state.recording;
    let dir = recording::stream_dir(rec);
    let scan = tokio::task::spawn_blocking(move || {
        let segments = recording::list_segments(&dir)?;
        let avail = recording::available_disk_bytes(&dir).ok();
        Ok::<_, std::io::Error>((segments, avail))
    })
    .await;

    let (all_segments, available_disk_bytes) = match scan {
        Ok(Ok(data)) => data,
        Ok(Err(err)) => {
            tracing::warn!(error = %err, "读取录像列表失败");
            return no_cache(
                (StatusCode::INTERNAL_SERVER_ERROR, "读取录像目录失败").into_response(),
            );
        }
        Err(err) => {
            tracing::error!(error = %err, "录像扫描任务失败");
            return no_cache((StatusCode::INTERNAL_SERVER_ERROR, "内部错误").into_response());
        }
    };

    let mut total_bytes: u64 = 0;
    let mut segments = Vec::with_capacity(all_segments.len());
    for seg in all_segments {
        total_bytes = total_bytes.saturating_add(seg.size_bytes);
        if let Some(from) = query.from {
            if seg.start_unix_ms < from {
                continue;
            }
        }
        if let Some(to) = query.to {
            if seg.start_unix_ms > to {
                continue;
            }
        }
        segments.push(SegmentDto {
            url: format!("/api/recordings/{}", seg.file_name),
            name: seg.file_name,
            start_ms: seg.start_unix_ms,
            size_bytes: seg.size_bytes,
        });
    }

    no_cache(
        Json(RecordingsResponse {
            segment_secs: rec.segment_secs,
            retention_hours: rec.retention_hours,
            max_bytes: rec.max_bytes,
            available_disk_bytes,
            total_bytes,
            segments,
        })
        .into_response(),
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ByteRange {
    Full,
    Partial { start: u64, end: u64 },
    Unsatisfiable,
}

fn parse_byte_range(header_value: Option<&str>, file_len: u64) -> ByteRange {
    let Some(raw) = header_value else {
        return ByteRange::Full;
    };
    let Some(spec) = raw.trim().strip_prefix("bytes=") else {
        return ByteRange::Full;
    };
    // Only single byte-range requests are supported for video seeking.
    if spec.contains(',') {
        return ByteRange::Unsatisfiable;
    }
    let Some((start_str, end_str)) = spec.trim().split_once('-') else {
        return ByteRange::Unsatisfiable;
    };
    if file_len == 0 {
        return ByteRange::Unsatisfiable;
    }
    let start_str = start_str.trim();
    let end_str = end_str.trim();
    if start_str.is_empty() {
        // Suffix range: bytes=-N
        let Ok(suffix) = end_str.parse::<u64>() else {
            return ByteRange::Unsatisfiable;
        };
        if suffix == 0 {
            return ByteRange::Unsatisfiable;
        }
        let start = file_len.saturating_sub(suffix);
        return ByteRange::Partial {
            start,
            end: file_len - 1,
        };
    }
    let Ok(start) = start_str.parse::<u64>() else {
        return ByteRange::Unsatisfiable;
    };
    if start >= file_len {
        return ByteRange::Unsatisfiable;
    }
    let end = if end_str.is_empty() {
        file_len - 1
    } else {
        let Ok(parsed_end) = end_str.parse::<u64>() else {
            return ByteRange::Unsatisfiable;
        };
        if parsed_end < start {
            return ByteRange::Unsatisfiable;
        }
        parsed_end.min(file_len - 1)
    };
    ByteRange::Partial { start, end }
}

#[derive(Deserialize)]
struct ServeRecordingQuery {
    start: Option<f64>,
}

fn recording_cache(mut response: Response, finalized: bool) -> Response {
    let cache_value = if finalized {
        HeaderValue::from_static("private, max-age=3600")
    } else {
        HeaderValue::from_static("no-store, no-cache, must-revalidate")
    };
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, cache_value);
    response.headers_mut().insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    response
}

async fn serve_recording(
    State(state): State<PlaybackState>,
    AxumPath(name): AxumPath<String>,
    Query(query): Query<ServeRecordingQuery>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let rec = &state.recording;
    // Strict whitelist: only valid MediaMTX timestamp filenames, no path traversal.
    let Some(start_unix_ms) = (!name.contains('/')
        && !name.contains('\\')
        && !name.contains(".."))
        .then(|| recording::parse_segment_start_ms(&name))
        .flatten()
    else {
        return no_cache((StatusCode::BAD_REQUEST, "非法的录像文件名").into_response());
    };

    let dir = recording::stream_dir(rec);
    let path = dir.join(&name);

    if let Some(start_secs) = query.start {
        let dir_for_scan = dir.clone();
        let path_for_scan = path.clone();
        let scan = tokio::task::spawn_blocking(move || {
            let finalized = recording::is_segment_finalized(&dir_for_scan, start_unix_ms);
            let index = recording::index_fmp4(&path_for_scan)?;
            Ok::<_, std::io::Error>((finalized, index))
        })
        .await;

        match scan {
            Ok(Ok((finalized, Some(idx)))) => {
                if let Some((frag_offset, rel_offset_sec)) = idx.seek_fragment(start_secs) {
                    let mut file = match tokio::fs::File::open(&path).await {
                        Ok(file) => file,
                        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                            return no_cache(
                                (StatusCode::NOT_FOUND, "录像分段不存在或已被清理").into_response(),
                            );
                        }
                        Err(err) => {
                            tracing::warn!(path = %path.display(), error = %err, "打开录像分段失败");
                            return no_cache(
                                (StatusCode::INTERNAL_SERVER_ERROR, "读取录像失败").into_response(),
                            );
                        }
                    };
                    let init_len = idx.init_end;
                    let tail_len = idx.file_len.saturating_sub(frag_offset);
                    let total_len = init_len.saturating_add(tail_len);
                    let body = if method == Method::HEAD {
                        Body::empty()
                    } else {
                        let stream = async_stream::stream! {
                            let mut buf = vec![0u8; 64 * 1024];
                            // 1. Stream init segment [0..init_len) (ftyp + moov)
                            let mut remaining = init_len;
                            while remaining > 0 {
                                let to_read = (remaining as usize).min(buf.len());
                                match file.read(&mut buf[..to_read]).await {
                                    Ok(0) => break,
                                    Ok(n) => {
                                        remaining -= n as u64;
                                        yield Ok::<Bytes, std::io::Error>(Bytes::copy_from_slice(&buf[..n]));
                                    }
                                    Err(err) => {
                                        yield Err(err);
                                        return;
                                    }
                                }
                            }
                            // 2. Jump directly to target moof offset if skipping earlier fragments
                            if frag_offset > init_len {
                                if let Err(err) = file.seek(SeekFrom::Start(frag_offset)).await {
                                    yield Err(err);
                                    return;
                                }
                            }
                            // 3. Stream from target moof to indexed EOF
                            let mut tail_rem = tail_len;
                            while tail_rem > 0 {
                                let to_read = (tail_rem as usize).min(buf.len());
                                match file.read(&mut buf[..to_read]).await {
                                    Ok(0) => break,
                                    Ok(n) => {
                                        tail_rem -= n as u64;
                                        yield Ok::<Bytes, std::io::Error>(Bytes::copy_from_slice(&buf[..n]));
                                    }
                                    Err(err) => {
                                        yield Err(err);
                                        return;
                                    }
                                }
                            }
                        };
                        Body::from_stream(stream)
                    };

                    let mut response = Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "video/mp4")
                        .header(header::CONTENT_LENGTH, total_len.to_string())
                        .header("x-media-base-sec", format!("{:.6}", idx.media_base_secs()))
                        .header("x-stream-offset-sec", format!("{:.6}", rel_offset_sec))
                        .body(body)
                        .unwrap();
                    if let Some(dur) = idx.duration_secs {
                        if let Ok(val) = HeaderValue::from_str(&format!("{dur:.6}")) {
                            response.headers_mut().insert("x-segment-duration-sec", val);
                        }
                    }
                    if let Some(codec) = idx.codec {
                        if let Ok(val) = HeaderValue::from_str(&codec) {
                            response.headers_mut().insert("x-video-codec", val);
                        }
                    }
                    return recording_cache(response, finalized);
                }
            }
            Ok(Ok((_, None))) => {
                // Not a fragmented MP4 yet (or empty); fall through to regular file serving.
            }
            Ok(Err(err)) if err.kind() == std::io::ErrorKind::NotFound => {
                return no_cache(
                    (StatusCode::NOT_FOUND, "录像分段不存在或已被清理").into_response(),
                );
            }
            Ok(Err(err)) => {
                tracing::warn!(path = %path.display(), error = %err, "索引录像分段失败");
                return no_cache(
                    (StatusCode::INTERNAL_SERVER_ERROR, "读取录像失败").into_response(),
                );
            }
            Err(err) => {
                tracing::error!(error = %err, "录像索引任务失败");
                return no_cache((StatusCode::INTERNAL_SERVER_ERROR, "内部错误").into_response());
            }
        }
    }

    let dir_for_finalized = dir.clone();
    let finalized = tokio::task::spawn_blocking(move || {
        recording::is_segment_finalized(&dir_for_finalized, start_unix_ms)
    })
    .await
    .unwrap_or(false);

    let mut file = match tokio::fs::File::open(&path).await {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return no_cache((StatusCode::NOT_FOUND, "录像分段不存在或已被清理").into_response());
        }
        Err(err) => {
            tracing::warn!(path = %path.display(), error = %err, "打开录像分段失败");
            return no_cache((StatusCode::INTERNAL_SERVER_ERROR, "读取录像失败").into_response());
        }
    };

    let metadata = match file.metadata().await {
        Ok(meta) if meta.is_file() => meta,
        _ => return no_cache((StatusCode::NOT_FOUND, "录像分段不存在").into_response()),
    };
    let file_len = metadata.len();
    let range_header = headers.get(header::RANGE).and_then(|v| v.to_str().ok());

    let (status, start, length, content_range) = match parse_byte_range(range_header, file_len) {
        ByteRange::Full => (StatusCode::OK, 0, file_len, None),
        ByteRange::Partial { start, end } => (
            StatusCode::PARTIAL_CONTENT,
            start,
            end - start + 1,
            Some(format!("bytes {start}-{end}/{file_len}")),
        ),
        ByteRange::Unsatisfiable => {
            let mut resp = (StatusCode::RANGE_NOT_SATISFIABLE, "请求范围无效").into_response();
            if let Ok(val) = HeaderValue::from_str(&format!("bytes */{file_len}")) {
                resp.headers_mut().insert(header::CONTENT_RANGE, val);
            }
            return no_cache(resp);
        }
    };

    if start > 0 {
        if let Err(err) = file.seek(SeekFrom::Start(start)).await {
            tracing::warn!(path = %path.display(), error = %err, "定位录像分段失败");
            return no_cache((StatusCode::INTERNAL_SERVER_ERROR, "读取录像失败").into_response());
        }
    }

    let body = if method == Method::HEAD {
        Body::empty()
    } else {
        let stream = async_stream::stream! {
            let mut remaining = length;
            let mut buf = vec![0u8; 64 * 1024];
            while remaining > 0 {
                let to_read = (remaining as usize).min(buf.len());
                match file.read(&mut buf[..to_read]).await {
                    Ok(0) => break,
                    Ok(n) => {
                        remaining -= n as u64;
                        yield Ok::<Bytes, std::io::Error>(Bytes::copy_from_slice(&buf[..n]));
                    }
                    Err(err) => {
                        yield Err(err);
                        break;
                    }
                }
            }
        };
        Body::from_stream(stream)
    };

    let mut response = Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "video/mp4")
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_LENGTH, length.to_string())
        .body(body)
        .unwrap();
    if let Some(cr) = content_range {
        if let Ok(val) = HeaderValue::from_str(&cr) {
            response.headers_mut().insert(header::CONTENT_RANGE, val);
        }
    }
    recording_cache(response, finalized)
}

#[derive(Deserialize)]
struct EventsQuery {
    from: Option<i64>,
    to: Option<i64>,
    event_type: Option<String>,
    limit: Option<usize>,
}

#[derive(Serialize)]
struct EventsResponse {
    events: Vec<Event>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum AnnotationsPayload {
    List(Vec<NewAnnotation>),
    Wrapped { annotations: Vec<NewAnnotation> },
}

impl AnnotationsPayload {
    fn into_vec(self) -> Vec<NewAnnotation> {
        match self {
            Self::List(items) | Self::Wrapped { annotations: items } => items,
        }
    }
}

#[derive(Serialize)]
struct InsertAnnotationsResponse {
    event_id: i64,
    inserted: usize,
}

#[derive(Deserialize)]
struct AnnotationsQuery {
    from: Option<i64>,
    to: Option<i64>,
}

#[derive(Serialize)]
struct AnnotationsResponse {
    event_id: i64,
    annotations: Vec<Annotation>,
}

fn store_error_response(err: StoreError) -> Response {
    match err {
        StoreError::InvalidInput(msg) => no_cache((StatusCode::BAD_REQUEST, msg).into_response()),
        StoreError::NotFound(msg) => no_cache((StatusCode::NOT_FOUND, msg).into_response()),
        StoreError::Io(err) => {
            tracing::warn!(error = %err, "事件存储 IO 失败");
            no_cache((StatusCode::INTERNAL_SERVER_ERROR, "存储读写失败").into_response())
        }
        StoreError::Db(err) => {
            tracing::warn!(error = %err, "事件存储数据库失败");
            no_cache((StatusCode::INTERNAL_SERVER_ERROR, "数据库操作失败").into_response())
        }
    }
}

async fn upsert_event(
    State(state): State<PlaybackState>,
    Json(payload): Json<UpsertEvent>,
) -> Response {
    let store = state.store;
    let result = tokio::task::spawn_blocking(move || store.upsert_event(payload)).await;
    match result {
        Ok(Ok((event, created))) => {
            let status = if created {
                StatusCode::CREATED
            } else {
                StatusCode::OK
            };
            no_cache((status, Json(event)).into_response())
        }
        Ok(Err(err)) => store_error_response(err),
        Err(err) => {
            tracing::error!(error = %err, "事件写入任务失败");
            no_cache((StatusCode::INTERNAL_SERVER_ERROR, "内部错误").into_response())
        }
    }
}

async fn list_events(
    State(state): State<PlaybackState>,
    Query(query): Query<EventsQuery>,
) -> Response {
    let store = state.store;
    let filter = EventFilter {
        from: query.from,
        to: query.to,
        event_type: query.event_type,
        limit: query.limit,
    };
    let result = tokio::task::spawn_blocking(move || store.list_events(filter)).await;
    match result {
        Ok(Ok(events)) => no_cache(Json(EventsResponse { events }).into_response()),
        Ok(Err(err)) => store_error_response(err),
        Err(err) => {
            tracing::error!(error = %err, "事件查询任务失败");
            no_cache((StatusCode::INTERNAL_SERVER_ERROR, "内部错误").into_response())
        }
    }
}

async fn insert_annotations(
    State(state): State<PlaybackState>,
    AxumPath(event_id): AxumPath<i64>,
    Json(payload): Json<AnnotationsPayload>,
) -> Response {
    let store = state.store;
    let items = payload.into_vec();
    let result =
        tokio::task::spawn_blocking(move || store.insert_annotations(event_id, &items)).await;
    match result {
        Ok(Ok(inserted)) => no_cache(
            (
                StatusCode::CREATED,
                Json(InsertAnnotationsResponse { event_id, inserted }),
            )
                .into_response(),
        ),
        Ok(Err(err)) => store_error_response(err),
        Err(err) => {
            tracing::error!(error = %err, "标注写入任务失败");
            no_cache((StatusCode::INTERNAL_SERVER_ERROR, "内部错误").into_response())
        }
    }
}

async fn list_annotations(
    State(state): State<PlaybackState>,
    AxumPath(event_id): AxumPath<i64>,
    Query(query): Query<AnnotationsQuery>,
) -> Response {
    let store = state.store;
    let result =
        tokio::task::spawn_blocking(move || store.list_annotations(event_id, query.from, query.to))
            .await;
    match result {
        Ok(Ok(annotations)) => {
            no_cache(Json(AnnotationsResponse { event_id, annotations }).into_response())
        }
        Ok(Err(err)) => store_error_response(err),
        Err(err) => {
            tracing::error!(error = %err, "标注查询任务失败");
            no_cache((StatusCode::INTERNAL_SERVER_ERROR, "内部错误").into_response())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{config::Config, transport};
    use std::io::Write;
    use tempfile::TempDir;
    use tokio::sync::watch;

    #[test]
    fn parses_http_byte_ranges() {
        assert_eq!(parse_byte_range(None, 100), ByteRange::Full);
        assert_eq!(
            parse_byte_range(Some("bytes=0-9"), 100),
            ByteRange::Partial { start: 0, end: 9 }
        );
        assert_eq!(
            parse_byte_range(Some("bytes=50-"), 100),
            ByteRange::Partial { start: 50, end: 99 }
        );
        assert_eq!(
            parse_byte_range(Some("bytes=90-500"), 100),
            ByteRange::Partial { start: 90, end: 99 }
        );
        assert_eq!(
            parse_byte_range(Some("bytes=-10"), 100),
            ByteRange::Partial { start: 90, end: 99 }
        );
        assert_eq!(
            parse_byte_range(Some("bytes=100-120"), 100),
            ByteRange::Unsatisfiable
        );
        assert_eq!(
            parse_byte_range(Some("bytes=20-10"), 100),
            ByteRange::Unsatisfiable
        );
        assert_eq!(
            parse_byte_range(Some("bytes=0-1, 2-3"), 100),
            ByteRange::Unsatisfiable
        );
        assert_eq!(
            parse_byte_range(Some("bytes=0-0"), 0),
            ByteRange::Unsatisfiable
        );
    }

    #[tokio::test]
    async fn playback_router_serves_list_range_and_isolates_live_router() {
        let tmp = TempDir::new().unwrap();
        let rec = Arc::new(Recording {
            dir: tmp.path().to_path_buf(),
            ..Recording::default()
        });
        recording::ensure_dir(&rec).unwrap();
        let live = recording::stream_dir(&rec);
        let payload = b"0123456789abcdefghijklmnopqrstuvwxyz";
        let seg1 = "2026-12-03_10-00-00-000000.mp4";
        let seg2 = "2026-12-03_10-01-00-000000.mp4";
        std::fs::File::create(live.join(seg1))
            .unwrap()
            .write_all(payload)
            .unwrap();
        std::fs::File::create(live.join(seg2))
            .unwrap()
            .write_all(b"second-segment")
            .unwrap();

        let pb_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let pb_addr = pb_listener.local_addr().unwrap();
        let live_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let live_addr = live_listener.local_addr().unwrap();

        let (stop_tx, stop_rx) = watch::channel(false);
        let pb_task = tokio::spawn(transport::serve(
            pb_listener,
            playback_router(rec, Store::open_in_memory().unwrap()),
            Duration::from_secs(5),
            stop_rx.clone(),
        ));
        let video = Video::new(Config::default());
        let live_task = tokio::spawn(transport::serve(
            live_listener,
            router(video),
            Duration::from_secs(5),
            stop_rx,
        ));

        let client = reqwest::Client::builder().no_proxy().build().unwrap();

        // 1. Live router (8090) must NOT expose playback endpoints.
        let live_resp = client
            .get(format!("http://{live_addr}/api/recordings"))
            .send()
            .await
            .unwrap();
        assert_eq!(live_resp.status(), StatusCode::NOT_FOUND);

        // 2. Playback page & script load.
        let html = client
            .get(format!("http://{pb_addr}/"))
            .send()
            .await
            .unwrap();
        assert_eq!(html.status(), StatusCode::OK);
        assert!(html.text().await.unwrap().contains("playback.js"));

        // 3. List segments & filter by time window.
        let list: serde_json::Value = client
            .get(format!("http://{pb_addr}/api/recordings"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(list["segments"].as_array().unwrap().len(), 2);
        let seg2_ms = list["segments"][1]["start_ms"].as_i64().unwrap();
        let filtered: serde_json::Value = client
            .get(format!("http://{pb_addr}/api/recordings?from={seg2_ms}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(filtered["segments"].as_array().unwrap().len(), 1);
        assert_eq!(filtered["segments"][0]["name"], seg2);

        // 4. Range request returns 206 with exact slice and headers.
        let partial = client
            .get(format!("http://{pb_addr}/api/recordings/{seg1}"))
            .header(header::RANGE, "bytes=10-19")
            .send()
            .await
            .unwrap();
        assert_eq!(partial.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(partial.headers()[header::ACCEPT_RANGES], "bytes");
        assert_eq!(
            partial.headers()[header::CACHE_CONTROL],
            "private, max-age=3600"
        );
        assert_eq!(
            partial.headers()[header::CONTENT_RANGE],
            format!("bytes 10-19/{}", payload.len())
        );
        assert_eq!(partial.bytes().await.unwrap().as_ref(), &payload[10..20]);

        // 5. HEAD request returns metadata with empty body.
        let head = client
            .head(format!("http://{pb_addr}/api/recordings/{seg1}"))
            .send()
            .await
            .unwrap();
        assert_eq!(head.status(), StatusCode::OK);
        assert_eq!(
            head.headers()[header::CONTENT_LENGTH],
            payload.len().to_string()
        );
        assert!(head.bytes().await.unwrap().is_empty());

        // 6. Out-of-bounds range returns 416.
        let bad_range = client
            .get(format!("http://{pb_addr}/api/recordings/{seg1}"))
            .header(header::RANGE, "bytes=999-1000")
            .send()
            .await
            .unwrap();
        assert_eq!(bad_range.status(), StatusCode::RANGE_NOT_SATISFIABLE);

        // 7. Invalid filename / traversal attempt is rejected.
        let bad_name = client
            .get(format!("http://{pb_addr}/api/recordings/..%2Fsecret.mp4"))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_name.status(), StatusCode::BAD_REQUEST);

        // 8. Newest active segment stays no-store.
        let newest_resp = client
            .get(format!("http://{pb_addr}/api/recordings/{seg2}"))
            .send()
            .await
            .unwrap();
        assert_eq!(
            newest_resp.headers()[header::CACHE_CONTROL],
            "no-store, no-cache, must-revalidate"
        );

        stop_tx.send_replace(true);
        pb_task.await.unwrap().unwrap();
        live_task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn playback_start_query_streams_init_plus_target_fragment() {
        fn mk_box(t: &[u8; 4], body: &[u8]) -> Vec<u8> {
            let mut v = Vec::with_capacity(8 + body.len());
            v.extend_from_slice(&((8 + body.len()) as u32).to_be_bytes());
            v.extend_from_slice(t);
            v.extend_from_slice(body);
            v
        }

        let tmp = TempDir::new().unwrap();
        let rec = Arc::new(Recording {
            dir: tmp.path().to_path_buf(),
            ..Recording::default()
        });
        recording::ensure_dir(&rec).unwrap();
        let live = recording::stream_dir(&rec);

        let ftyp = mk_box(b"ftyp", b"isom\0\0\x02\0isommp41");
        let mut mdhd_body = vec![0u8; 24];
        mdhd_body[12..16].copy_from_slice(&1000u32.to_be_bytes());
        let mdia = mk_box(b"mdia", &mk_box(b"mdhd", &mdhd_body));
        let moov = mk_box(b"moov", &mk_box(b"trak", &mdia));
        let mut init = Vec::new();
        init.extend_from_slice(&ftyp);
        init.extend_from_slice(&moov);

        let make_frag = |dt_ms: u32, data: &[u8]| {
            let mut tfdt_body = vec![0u8; 8];
            tfdt_body[4..8].copy_from_slice(&dt_ms.to_be_bytes());
            let moof = mk_box(b"moof", &mk_box(b"traf", &mk_box(b"tfdt", &tfdt_body)));
            let mdat = mk_box(b"mdat", data);
            [moof, mdat].concat()
        };
        let frag0 = make_frag(0, b"AAAA-frag0-data");
        let frag1 = make_frag(1000, b"BBBB-frag1-data");
        let frag2 = make_frag(2000, b"CCCC-frag2-data");

        let mut full_fmp4 = Vec::new();
        full_fmp4.extend_from_slice(&init);
        full_fmp4.extend_from_slice(&frag0);
        full_fmp4.extend_from_slice(&frag1);
        full_fmp4.extend_from_slice(&frag2);

        let seg1 = "2026-12-03_10-00-00-000000.mp4";
        let seg2 = "2026-12-03_10-01-00-000000.mp4";
        std::fs::write(live.join(seg1), &full_fmp4).unwrap();
        std::fs::write(live.join(seg2), &full_fmp4).unwrap();

        let pb_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let pb_addr = pb_listener.local_addr().unwrap();
        let (stop_tx, stop_rx) = watch::channel(false);
        let pb_task = tokio::spawn(transport::serve(
            pb_listener,
            playback_router(rec, Store::open_in_memory().unwrap()),
            Duration::from_secs(5),
            stop_rx,
        ));

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let resp = client
            .get(format!("http://{pb_addr}/api/recordings/{seg1}?start=1.4"))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(resp.headers()["x-stream-offset-sec"], "1.000000");
        assert_eq!(resp.headers()["x-media-base-sec"], "0.000000");
        assert_eq!(resp.headers()[header::CACHE_CONTROL], "private, max-age=3600");

        let body = resp.bytes().await.unwrap();
        let expected = [init.as_slice(), frag1.as_slice(), frag2.as_slice()].concat();
        assert_eq!(body.as_ref(), expected.as_slice());

        stop_tx.send_replace(true);
        pb_task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn playback_router_serves_events_and_annotations_isolated_from_live() {
        let tmp = TempDir::new().unwrap();
        let rec = Arc::new(Recording {
            dir: tmp.path().to_path_buf(),
            ..Recording::default()
        });
        let store = Store::open_in_memory().unwrap();

        let pb_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let pb_addr = pb_listener.local_addr().unwrap();
        let live_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let live_addr = live_listener.local_addr().unwrap();

        let (stop_tx, stop_rx) = watch::channel(false);
        let pb_task = tokio::spawn(transport::serve(
            pb_listener,
            playback_router(rec, store),
            Duration::from_secs(5),
            stop_rx.clone(),
        ));
        let video = Video::new(Config::default());
        let live_task = tokio::spawn(transport::serve(
            live_listener,
            router(video),
            Duration::from_secs(5),
            stop_rx,
        ));

        let client = reqwest::Client::builder().no_proxy().build().unwrap();

        // 1. Live router (8090) must NOT expose /api/events.
        let live_events = client
            .get(format!("http://{live_addr}/api/events"))
            .send()
            .await
            .unwrap();
        assert_eq!(live_events.status(), StatusCode::NOT_FOUND);

        // 2. Create event (201 Created).
        let create_resp = client
            .post(format!("http://{pb_addr}/api/events"))
            .json(&serde_json::json!({
                "event_type": "cat_detected",
                "model": "yolo11n",
                "start_ms": 1_700_000_000_000i64,
                "confidence": 0.84,
                "meta_json": {"track_id": 7}
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(create_resp.status(), StatusCode::CREATED);
        let created: Event = create_resp.json().await.unwrap();
        assert_eq!(created.event_type, "cat_detected");
        assert_eq!(created.end_ms, None);

        // 3. Update event (200 OK).
        let update_resp = client
            .post(format!("http://{pb_addr}/api/events"))
            .json(&serde_json::json!({
                "id": created.id,
                "end_ms": 1_700_000_008_000i64,
                "confidence": 0.93
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(update_resp.status(), StatusCode::OK);
        let updated: Event = update_resp.json().await.unwrap();
        assert_eq!(updated.id, created.id);
        assert_eq!(updated.end_ms, Some(1_700_000_008_000));
        assert_eq!(updated.confidence, Some(0.93));

        // 4. Batch insert annotations (wrapped form & array form).
        let ann_resp1 = client
            .post(format!("http://{pb_addr}/api/events/{}/annotations", created.id))
            .json(&serde_json::json!({
                "annotations": [
                    {
                        "ts_ms": 1_700_000_001_000i64,
                        "label": "cat",
                        "x": 0.2, "y": 0.3, "w": 0.25, "h": 0.35,
                        "confidence": 0.86
                    }
                ]
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(ann_resp1.status(), StatusCode::CREATED);
        let ann_body1: serde_json::Value = ann_resp1.json().await.unwrap();
        assert_eq!(ann_body1["inserted"], 1);

        let ann_resp2 = client
            .post(format!("http://{pb_addr}/api/events/{}/annotations", created.id))
            .json(&serde_json::json!([
                {
                    "ts_ms": 1_700_000_002_000i64,
                    "label": "cat",
                    "x": 0.25, "y": 0.31, "w": 0.25, "h": 0.35,
                    "confidence": 0.92,
                    "extra_json": {"gimbal_moving": false}
                }
            ]))
            .send()
            .await
            .unwrap();
        assert_eq!(ann_resp2.status(), StatusCode::CREATED);

        // 5. Query events by window & type.
        let list: serde_json::Value = client
            .get(format!(
                "http://{pb_addr}/api/events?from=1700000005000&to=1700000010000&event_type=cat_detected"
            ))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(list["events"].as_array().unwrap().len(), 1);
        assert_eq!(list["events"][0]["id"], created.id);

        // 6. Query annotations.
        let anns: serde_json::Value = client
            .get(format!("http://{pb_addr}/api/events/{}/annotations", created.id))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(anns["annotations"].as_array().unwrap().len(), 2);
        assert_eq!(anns["annotations"][1]["extra_json"]["gimbal_moving"], false);

        // 7. Validation & 404 checks.
        let missing = client
            .get(format!("http://{pb_addr}/api/events/99999/annotations"))
            .send()
            .await
            .unwrap();
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);

        let bad_req = client
            .post(format!("http://{pb_addr}/api/events"))
            .json(&serde_json::json!({ "event_type": "", "model": "yolo11n", "start_ms": 100 }))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_req.status(), StatusCode::BAD_REQUEST);

        stop_tx.send_replace(true);
        pb_task.await.unwrap().unwrap();
        live_task.await.unwrap().unwrap();
    }
}
