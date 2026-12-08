//! Local fMP4 segment scanning and retention/capacity cleanup.
use crate::config::Recording;
use std::{
    ffi::CString,
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{sync::watch, time::MissedTickBehavior};

pub const STREAM_NAME: &str = "live";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    pub path: PathBuf,
    pub file_name: String,
    pub start_unix_ms: i64,
    pub size_bytes: u64,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CleanupReport {
    pub deleted_files: usize,
    pub deleted_bytes: u64,
    pub remaining_files: usize,
    pub remaining_bytes: u64,
    pub failed_deletions: usize,
}

pub fn stream_dir(config: &Recording) -> PathBuf {
    config.dir.join(STREAM_NAME)
}

pub fn ensure_dir(config: &Recording) -> Result<(), String> {
    let dir = stream_dir(config);
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("创建录像目录 {} 失败：{e}", dir.display()))?;
    Ok(())
}

/// Build MediaMTX `recordPath` value (YAML double-quoted string content, escaped).
pub fn record_path_template(config: &Recording) -> String {
    let base = config.dir.to_string_lossy();
    let trimmed = base.trim_end_matches('/');
    let raw = format!("{trimmed}/%path/%Y-%m-%d_%H-%M-%S-%f");
    escape_yaml_double_quoted(&raw)
}

fn escape_yaml_double_quoted(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            _ => out.push(ch),
        }
    }
    out
}

/// Parse MediaMTX segment filename `YYYY-MM-DD_HH-MM-SS[-ffffff].mp4` in local time
/// into Unix epoch milliseconds.
pub fn parse_segment_start_ms(file_name: &str) -> Option<i64> {
    let stem = file_name.strip_suffix(".mp4")?;
    let (date_part, time_part) = stem.split_once('_')?;
    let mut date_iter = date_part.split('-');
    let year: i32 = date_iter.next()?.parse().ok()?;
    let month: i32 = date_iter.next()?.parse().ok()?;
    let day: i32 = date_iter.next()?.parse().ok()?;
    if date_iter.next().is_some() {
        return None;
    }

    let mut time_iter = time_part.split('-');
    let hour: i32 = time_iter.next()?.parse().ok()?;
    let minute: i32 = time_iter.next()?.parse().ok()?;
    let second: i32 = time_iter.next()?.parse().ok()?;
    let frac = time_iter.next();
    if time_iter.next().is_some() {
        return None;
    }

    if !(1970..=2999).contains(&year)
        || !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&minute)
        || !(0..=60).contains(&second)
    {
        return None;
    }

    let millis: i64 = match frac {
        None => 0,
        Some(f) if f.is_empty() || f.len() > 9 || !f.bytes().all(|b| b.is_ascii_digit()) => {
            return None;
        }
        Some(f) => {
            let mut scaled = [b'0'; 3];
            for (dst, src) in scaled.iter_mut().zip(f.bytes()) {
                *dst = src;
            }
            std::str::from_utf8(&scaled).ok()?.parse().ok()?
        }
    };

    let unix_secs = local_datetime_to_unix_secs(year, month, day, hour, minute, second)?;
    unix_secs.checked_mul(1000)?.checked_add(millis)
}

#[cfg(unix)]
fn local_datetime_to_unix_secs(
    year: i32,
    month: i32,
    day: i32,
    hour: i32,
    minute: i32,
    second: i32,
) -> Option<i64> {
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    tm.tm_year = year - 1900;
    tm.tm_mon = month - 1;
    tm.tm_mday = day;
    tm.tm_hour = hour;
    tm.tm_min = minute;
    tm.tm_sec = second;
    tm.tm_isdst = -1;
    let secs = unsafe { libc::mktime(&mut tm) };
    if secs == -1 && (year != 1969 || month != 12 || day != 31) {
        return None;
    }
    Some(secs as i64)
}

pub fn list_segments(dir: &Path) -> io::Result<Vec<Segment>> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err),
    };
    let mut segments = Vec::new();
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(err) => {
                tracing::warn!(dir = %dir.display(), error = %err, "读取录像目录项失败");
                continue;
            }
        };
        let file_name = match entry.file_name().into_string() {
            Ok(name) => name,
            Err(_) => continue,
        };
        let Some(start_unix_ms) = parse_segment_start_ms(&file_name) else {
            continue;
        };
        let metadata = match entry.metadata() {
            Ok(meta) => meta,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => {
                tracing::warn!(file = %file_name, error = %err, "读取录像文件元信息失败");
                continue;
            }
        };
        if !metadata.is_file() {
            continue;
        }
        segments.push(Segment {
            path: entry.path(),
            file_name,
            start_unix_ms,
            size_bytes: metadata.len(),
        });
    }
    segments.sort_by(|a, b| {
        a.start_unix_ms
            .cmp(&b.start_unix_ms)
            .then_with(|| a.file_name.cmp(&b.file_name))
    });
    Ok(segments)
}

/// Returns true when a newer segment already exists in `dir`, meaning the segment at
/// `start_unix_ms` is no longer being appended to by MediaMTX and can be cached safely.
pub fn is_segment_finalized(dir: &Path, start_unix_ms: i64) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if parse_segment_start_ms(&name).is_some_and(|ms| ms > start_unix_ms) {
            return true;
        }
    }
    false
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fmp4Fragment {
    pub offset: u64,
    pub decode_time: u64,
    pub duration: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Fmp4Index {
    pub init_end: u64,
    pub file_len: u64,
    pub timescale: u32,
    pub codec: Option<String>,
    pub fragments: Vec<Fmp4Fragment>,
    pub duration_secs: Option<f64>,
}

impl Fmp4Index {
    pub fn media_base_secs(&self) -> f64 {
        if self.timescale == 0 {
            return 0.0;
        }
        self.fragments
            .first()
            .map(|f| f.decode_time as f64 / self.timescale as f64)
            .unwrap_or(0.0)
    }

    /// Find the last fragment whose relative decode time is `<= start_secs`,
    /// returning `(byte_offset, relative_start_secs)`.
    pub fn seek_fragment(&self, start_secs: f64) -> Option<(u64, f64)> {
        let first = self.fragments.first()?;
        if self.timescale == 0 || !start_secs.is_finite() || start_secs <= 0.0 {
            return Some((first.offset, 0.0));
        }
        let scale = self.timescale as f64;
        let base_dt = first.decode_time;
        let mut chosen = (first.offset, 0.0);
        for frag in &self.fragments {
            let rel = frag.decode_time.saturating_sub(base_dt) as f64 / scale;
            if rel <= start_secs + 1e-6 {
                chosen = (frag.offset, rel);
            } else {
                break;
            }
        }
        Some(chosen)
    }
}

/// Scan top-level MP4 boxes on local disk, skipping `mdat` payloads via `seek`,
/// to extract init-segment boundary, video timescale/codec, and per-fragment offsets.
pub fn index_fmp4(path: &Path) -> io::Result<Option<Fmp4Index>> {
    let mut file = File::open(path)?;
    let file_len = file.metadata()?.len();
    if file_len < 16 {
        return Ok(None);
    }

    let mut pos: u64 = 0;
    let mut init_end: Option<u64> = None;
    let mut timescale: Option<u32> = None;
    let mut default_sample_duration: u32 = 0;
    let mut codec: Option<String> = None;
    let mut fragments = Vec::new();
    let mut hdr = [0u8; 8];

    while pos + 8 <= file_len {
        file.seek(SeekFrom::Start(pos))?;
        if file.read_exact(&mut hdr).is_err() {
            break;
        }
        let size32 = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as u64;
        let box_type = [hdr[4], hdr[5], hdr[6], hdr[7]];
        let (box_size, header_len) = match size32 {
            0 => (file_len - pos, 8u64),
            1 => {
                if pos + 16 > file_len {
                    break;
                }
                let mut ext = [0u8; 8];
                if file.read_exact(&mut ext).is_err() {
                    break;
                }
                (u64::from_be_bytes(ext), 16u64)
            }
            n => (n, 8u64),
        };
        if box_size < header_len || pos.checked_add(box_size).is_none_or(|end| end > file_len) {
            break;
        }
        let payload_len = (box_size - header_len) as usize;
        let next_pos = pos + box_size;

        match &box_type {
            b"moov" if payload_len <= 4 * 1024 * 1024 => {
                let mut payload = vec![0u8; payload_len];
                if file.read_exact(&mut payload).is_ok() {
                    let info = parse_moov(&payload);
                    if info.timescale.is_some() {
                        timescale = info.timescale;
                    }
                    if info.default_sample_duration > 0 {
                        default_sample_duration = info.default_sample_duration;
                    }
                    if info.codec.is_some() {
                        codec = info.codec;
                    }
                }
            }
            b"moof" if payload_len <= 1024 * 1024 => {
                if init_end.is_none() {
                    init_end = Some(pos);
                }
                let mut payload = vec![0u8; payload_len];
                if file.read_exact(&mut payload).is_ok() {
                    if let Some((decode_time, duration)) =
                        parse_moof(&payload, default_sample_duration)
                    {
                        fragments.push(Fmp4Fragment {
                            offset: pos,
                            decode_time,
                            duration,
                        });
                    }
                }
            }
            _ => {}
        }

        pos = next_pos;
    }

    let (Some(init_end), Some(timescale)) = (init_end, timescale) else {
        return Ok(None);
    };
    if timescale == 0 || fragments.is_empty() {
        return Ok(None);
    }

    let first_dt = fragments[0].decode_time;
    let last = fragments.last().unwrap();
    let tail_dur = if last.duration > 0 {
        last.duration
    } else if fragments.len() >= 2 {
        let prev = &fragments[fragments.len() - 2];
        last.decode_time.saturating_sub(prev.decode_time)
    } else {
        0
    };
    let total_ticks = last.decode_time.saturating_sub(first_dt).saturating_add(tail_dur);
    let duration_secs = if total_ticks > 0 {
        Some(total_ticks as f64 / timescale as f64)
    } else {
        None
    };

    Ok(Some(Fmp4Index {
        init_end,
        file_len,
        timescale,
        codec,
        fragments,
        duration_secs,
    }))
}

struct MoovInfo {
    timescale: Option<u32>,
    default_sample_duration: u32,
    codec: Option<String>,
}

fn iter_child_boxes(data: &[u8]) -> impl Iterator<Item = ([u8; 4], &[u8])> {
    let mut offset = 0usize;
    std::iter::from_fn(move || {
        if offset + 8 > data.len() {
            return None;
        }
        let size32 = u32::from_be_bytes(data[offset..offset + 4].try_into().ok()?) as usize;
        let box_type: [u8; 4] = data[offset + 4..offset + 8].try_into().ok()?;
        let (box_size, header_len) = match size32 {
            0 => (data.len() - offset, 8usize),
            1 => {
                if offset + 16 > data.len() {
                    return None;
                }
                let s = u64::from_be_bytes(data[offset + 8..offset + 16].try_into().ok()?);
                (usize::try_from(s).ok()?, 16usize)
            }
            n => (n, 8usize),
        };
        if box_size < header_len || offset + box_size > data.len() {
            return None;
        }
        let payload = &data[offset + header_len..offset + box_size];
        offset += box_size;
        Some((box_type, payload))
    })
}

fn parse_moov(moov: &[u8]) -> MoovInfo {
    let mut info = MoovInfo {
        timescale: None,
        default_sample_duration: 0,
        codec: None,
    };
    for (box_type, payload) in iter_child_boxes(moov) {
        match &box_type {
            b"trak" => {
                let mut is_video = false;
                let mut track_ts = None;
                let mut track_codec = None;
                for (t_type, t_payload) in iter_child_boxes(payload) {
                    if &t_type == b"mdia" {
                        for (m_type, m_payload) in iter_child_boxes(t_payload) {
                            match &m_type {
                                b"mdhd" => track_ts = parse_mdhd_timescale(m_payload),
                                b"hdlr" => {
                                    // FullBox (4) + pre_defined (4) + handler_type (4)
                                    if m_payload.len() >= 12 && &m_payload[8..12] == b"vide" {
                                        is_video = true;
                                    }
                                }
                                b"minf" => {
                                    track_codec = parse_minf_avc_codec(m_payload);
                                }
                                _ => {}
                            }
                        }
                    }
                }
                if is_video || info.timescale.is_none() {
                    if track_ts.is_some() {
                        info.timescale = track_ts;
                    }
                    if track_codec.is_some() {
                        info.codec = track_codec;
                    }
                }
            }
            b"mvex" => {
                for (m_type, m_payload) in iter_child_boxes(payload) {
                    if &m_type == b"trex" && m_payload.len() >= 16 {
                        // FullBox (4) + track_id (4) + default_sample_desc_idx (4) + default_sample_duration (4)
                        info.default_sample_duration =
                            u32::from_be_bytes(m_payload[12..16].try_into().unwrap());
                    }
                }
            }
            _ => {}
        }
    }
    info
}

fn parse_mdhd_timescale(mdhd: &[u8]) -> Option<u32> {
    let version = *mdhd.first()?;
    match version {
        0 if mdhd.len() >= 16 => Some(u32::from_be_bytes(mdhd[12..16].try_into().ok()?)),
        1 if mdhd.len() >= 24 => Some(u32::from_be_bytes(mdhd[20..24].try_into().ok()?)),
        _ => None,
    }
}

fn parse_minf_avc_codec(minf: &[u8]) -> Option<String> {
    for (b_type, b_payload) in iter_child_boxes(minf) {
        if &b_type == b"stbl" {
            for (s_type, s_payload) in iter_child_boxes(b_payload) {
                if &s_type == b"stsd" && s_payload.len() > 8 {
                    // FullBox (4) + entry_count (4)
                    for (e_type, e_payload) in iter_child_boxes(&s_payload[8..]) {
                        if (&e_type == b"avc1" || &e_type == b"avc3") && e_payload.len() > 78 {
                            // VisualSampleEntry fixed fields = 78 bytes before child boxes
                            for (c_type, c_payload) in iter_child_boxes(&e_payload[78..]) {
                                if &c_type == b"avcC" && c_payload.len() >= 4 {
                                    return Some(format!(
                                        "avc1.{:02x}{:02x}{:02x}",
                                        c_payload[1], c_payload[2], c_payload[3]
                                    ));
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    None
}

fn parse_moof(moof: &[u8], trex_default_dur: u32) -> Option<(u64, u64)> {
    for (box_type, payload) in iter_child_boxes(moof) {
        if &box_type == b"traf" {
            let mut decode_time = None;
            let mut default_dur = trex_default_dur;
            let mut trun_dur: u64 = 0;

            for (t_type, t_payload) in iter_child_boxes(payload) {
                match &t_type {
                    b"tfdt" => {
                        decode_time = parse_tfdt(t_payload);
                    }
                    b"tfhd" => {
                        if let Some(d) = parse_tfhd_default_duration(t_payload) {
                            default_dur = d;
                        }
                    }
                    b"trun" => {
                        trun_dur = trun_dur.saturating_add(parse_trun_duration(t_payload, default_dur));
                    }
                    _ => {}
                }
            }
            if let Some(dt) = decode_time {
                return Some((dt, trun_dur));
            }
        }
    }
    None
}

fn parse_tfdt(tfdt: &[u8]) -> Option<u64> {
    let version = *tfdt.first()?;
    match version {
        0 if tfdt.len() >= 8 => Some(u32::from_be_bytes(tfdt[4..8].try_into().ok()?) as u64),
        1 if tfdt.len() >= 12 => Some(u64::from_be_bytes(tfdt[4..12].try_into().ok()?)),
        _ => None,
    }
}

fn parse_tfhd_default_duration(tfhd: &[u8]) -> Option<u32> {
    if tfhd.len() < 8 {
        return None;
    }
    let flags = u32::from_be_bytes([0, tfhd[1], tfhd[2], tfhd[3]]);
    let mut off = 8usize; // version+flags (4) + track_id (4)
    if flags & 0x000001 != 0 {
        off += 8; // base-data-offset
    }
    if flags & 0x000002 != 0 {
        off += 4; // sample-description-index
    }
    if flags & 0x000008 != 0 && off + 4 <= tfhd.len() {
        return Some(u32::from_be_bytes(tfhd[off..off + 4].try_into().ok()?));
    }
    None
}

fn parse_trun_duration(trun: &[u8], default_dur: u32) -> u64 {
    if trun.len() < 8 {
        return 0;
    }
    let flags = u32::from_be_bytes([0, trun[1], trun[2], trun[3]]);
    let sample_count = u32::from_be_bytes(trun[4..8].try_into().unwrap()) as u64;
    let mut off = 8usize;
    if flags & 0x000001 != 0 {
        off += 4; // data-offset
    }
    if flags & 0x000004 != 0 {
        off += 4; // first-sample-flags
    }
    let has_dur = flags & 0x000100 != 0;
    let has_size = flags & 0x000200 != 0;
    let has_flags = flags & 0x000400 != 0;
    let has_cto = flags & 0x000800 != 0;
    if !has_dur {
        return sample_count.saturating_mul(default_dur as u64);
    }
    let entry_size = (has_dur as usize + has_size as usize + has_flags as usize + has_cto as usize) * 4;
    let mut total: u64 = 0;
    for _ in 0..sample_count {
        if off + entry_size > trun.len() {
            break;
        }
        let d = u32::from_be_bytes(trun[off..off + 4].try_into().unwrap()) as u64;
        total = total.saturating_add(d);
        off += entry_size;
    }
    total
}

#[cfg(unix)]
pub fn available_disk_bytes(path: &Path) -> io::Result<u64> {
    let c_path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "路径包含 NUL 字节"))?;
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    let block_size = if stat.f_frsize > 0 {
        stat.f_frsize as u64
    } else {
        stat.f_bsize as u64
    };
    Ok((stat.f_bavail as u64).saturating_mul(block_size))
}

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Remove oldest segments when retention time, total size limit, or free disk floor is exceeded.
/// Always keeps the newest segment untouched because MediaMTX may still be writing to it.
pub fn cleanup_once(
    dir: &Path,
    config: &Recording,
    now_ms: i64,
    available_bytes: Option<u64>,
) -> io::Result<CleanupReport> {
    let segments = list_segments(dir)?;
    let mut total_bytes: u64 = segments.iter().map(|s| s.size_bytes).sum();
    let total_files = segments.len();
    if total_files <= 1 {
        return Ok(CleanupReport {
            deleted_files: 0,
            deleted_bytes: 0,
            remaining_files: total_files,
            remaining_bytes: total_bytes,
            failed_deletions: 0,
        });
    }

    let retention_ms = (config.retention_hours as i64).saturating_mul(3600 * 1000);
    let cutoff_ms = now_ms.saturating_sub(retention_ms);
    let mut report = CleanupReport {
        remaining_files: total_files,
        remaining_bytes: total_bytes,
        ..CleanupReport::default()
    };
    let mut freed_bytes: u64 = 0;

    // Never delete the last (newest) segment: MediaMTX may still be appending fragments.
    for seg in &segments[..total_files - 1] {
        let expired = seg.start_unix_ms < cutoff_ms;
        let over_cap = total_bytes > config.max_bytes;
        let low_disk = config.min_free_bytes > 0
            && available_bytes
                .is_some_and(|avail| avail.saturating_add(freed_bytes) < config.min_free_bytes);

        if !expired && !over_cap && !low_disk {
            break;
        }

        match std::fs::remove_file(&seg.path) {
            Ok(()) => {
                total_bytes = total_bytes.saturating_sub(seg.size_bytes);
                freed_bytes = freed_bytes.saturating_add(seg.size_bytes);
                report.deleted_files += 1;
                report.deleted_bytes = report.deleted_bytes.saturating_add(seg.size_bytes);
                report.remaining_files -= 1;
                report.remaining_bytes = total_bytes;
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                total_bytes = total_bytes.saturating_sub(seg.size_bytes);
                report.remaining_files -= 1;
                report.remaining_bytes = total_bytes;
            }
            Err(err) => {
                report.failed_deletions += 1;
                tracing::warn!(
                    path = %seg.path.display(),
                    error = %err,
                    "删除旧录像分段失败，跳过继续"
                );
            }
        }
    }

    Ok(report)
}

async fn run_cleanup_pass(config: &Recording, store: Option<&crate::store::Store>) {
    let dir = stream_dir(config);
    let cfg = config.clone();
    let store = store.cloned();
    let result = tokio::task::spawn_blocking(move || {
        let now_ms = now_unix_ms();
        let avail = match available_disk_bytes(&dir) {
            Ok(bytes) => Some(bytes),
            Err(err) => {
                tracing::warn!(dir = %dir.display(), error = %err, "查询磁盘剩余空间失败");
                None
            }
        };
        let report = cleanup_once(&dir, &cfg, now_ms, avail);
        let pruned_events = store.as_ref().and_then(|s| {
            let retention_ms = (cfg.retention_hours as i64).saturating_mul(3600 * 1000);
            let cutoff_ms = now_ms.saturating_sub(retention_ms);
            match s.prune_before(cutoff_ms) {
                Ok(n) => Some(n),
                Err(err) => {
                    tracing::warn!(error = %err, "清理过期 AI 事件失败");
                    None
                }
            }
        });
        (report, pruned_events)
    })
    .await;

    match result {
        Ok((Ok(report), pruned_events)) => {
            if report.deleted_files > 0
                || report.failed_deletions > 0
                || pruned_events.unwrap_or(0) > 0
            {
                tracing::info!(
                    deleted_files = report.deleted_files,
                    deleted_bytes = report.deleted_bytes,
                    remaining_files = report.remaining_files,
                    remaining_bytes = report.remaining_bytes,
                    failed_deletions = report.failed_deletions,
                    pruned_events = pruned_events.unwrap_or(0),
                    "录像与事件清理完成"
                );
            }
        }
        Ok((Err(err), _)) => {
            tracing::warn!(error = %err, "录像目录扫描失败");
        }
        Err(err) => {
            tracing::error!(error = %err, "录像清理阻塞任务异常终止");
            panic!("录像清理任务 panic: {err}");
        }
    }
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

/// Periodic retention and disk-space cleanup task. Stops cleanly when `stop` signals true.
pub async fn run(
    config: Recording,
    store: Option<crate::store::Store>,
    mut stop: watch::Receiver<bool>,
) {
    let mut ticker = tokio::time::interval(Duration::from_secs(config.cleanup_interval_secs));
    ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            biased;
            _ = stopped(&mut stop) => break,
            _ = ticker.tick() => {}
        }
        if *stop.borrow() {
            break;
        }
        run_cleanup_pass(&config, store.as_ref()).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::io::Write;
    use tempfile::TempDir;

    fn write_segment(dir: &Path, name: &str, bytes: usize) {
        let mut f = File::create(dir.join(name)).unwrap();
        f.write_all(&vec![0u8; bytes]).unwrap();
    }

    fn base_config(dir: &Path) -> Recording {
        Recording {
            dir: dir.to_path_buf(),
            max_bytes: 100 * 1024 * 1024,
            min_free_bytes: 0,
            ..Recording::default()
        }
    }

    #[test]
    fn parses_valid_segment_names_and_rejects_invalid() {
        let a = parse_segment_start_ms("2026-12-03_10-00-00-000000.mp4").unwrap();
        let b = parse_segment_start_ms("2026-12-03_10-01-00-500000.mp4").unwrap();
        assert_eq!(b - a, 60_500);
        let c = parse_segment_start_ms("2026-12-03_10-00-00.mp4").unwrap();
        assert_eq!(c, a);

        for invalid in [
            "notes.txt",
            "2026-12-03_10-00-00.mkv",
            "2026-13-03_10-00-00-000000.mp4",
            "2026-12-03_25-00-00-000000.mp4",
            "2026-12-03_10-00-00-abc.mp4",
            "not-a-timestamp.mp4",
        ] {
            assert!(parse_segment_start_ms(invalid).is_none(), "{invalid}");
        }
    }

    #[test]
    fn cleanup_deletes_expired_segments_and_protects_newest() {
        let tmp = TempDir::new().unwrap();
        let cfg = base_config(tmp.path());
        ensure_dir(&cfg).unwrap();
        let live = stream_dir(&cfg);

        // 14h ago, 13h ago, 11h ago, 1m ago
        write_segment(&live, "2026-12-03_00-00-00-000000.mp4", 1000);
        write_segment(&live, "2026-12-03_01-00-00-000000.mp4", 1000);
        write_segment(&live, "2026-12-03_03-00-00-000000.mp4", 1000);
        write_segment(&live, "2026-12-03_13-59-00-000000.mp4", 1000);

        let now = parse_segment_start_ms("2026-12-03_14-00-00-000000.mp4").unwrap();
        let report = cleanup_once(&live, &cfg, now, None).unwrap();
        assert_eq!(report.deleted_files, 2);
        assert_eq!(report.remaining_files, 2);
        let left: Vec<_> = list_segments(&live)
            .unwrap()
            .into_iter()
            .map(|s| s.file_name)
            .collect();
        assert_eq!(
            left,
            vec![
                "2026-12-03_03-00-00-000000.mp4",
                "2026-12-03_13-59-00-000000.mp4",
            ]
        );
    }

    #[test]
    fn cleanup_never_deletes_the_only_or_newest_active_segment() {
        let tmp = TempDir::new().unwrap();
        let cfg = base_config(tmp.path());
        ensure_dir(&cfg).unwrap();
        let live = stream_dir(&cfg);

        // Even if the sole file is older than 12h, keep it untouched.
        write_segment(&live, "2026-12-01_00-00-00-000000.mp4", 5000);
        let now = parse_segment_start_ms("2026-12-03_14-00-00-000000.mp4").unwrap();
        let report = cleanup_once(&live, &cfg, now, None).unwrap();
        assert_eq!(report.deleted_files, 0);
        assert_eq!(report.remaining_files, 1);
    }

    #[test]
    fn cleanup_enforces_max_bytes_and_min_free_bytes_oldest_first() {
        let tmp = TempDir::new().unwrap();
        let mut cfg = base_config(tmp.path());
        cfg.max_bytes = 2500;
        ensure_dir(&cfg).unwrap();
        let live = stream_dir(&cfg);

        write_segment(&live, "2026-12-03_13-55-00-000000.mp4", 1000);
        write_segment(&live, "2026-12-03_13-56-00-000000.mp4", 1000);
        write_segment(&live, "2026-12-03_13-57-00-000000.mp4", 1000);
        write_segment(&live, "2026-12-03_13-58-00-000000.mp4", 1000);

        let now = parse_segment_start_ms("2026-12-03_13-59-00-000000.mp4").unwrap();
        // 4000 bytes > 2500 -> delete oldest 2 to reach 2000 bytes.
        let report = cleanup_once(&live, &cfg, now, None).unwrap();
        assert_eq!(report.deleted_files, 2);
        assert_eq!(report.remaining_bytes, 2000);

        // Now trigger min_free_bytes floor: available = 500, floor = 1200 -> need to free >= 700,
        // so delete 1 more (keeping the newest 1 protected).
        cfg.min_free_bytes = 1200;
        let report = cleanup_once(&live, &cfg, now, Some(500)).unwrap();
        assert_eq!(report.deleted_files, 1);
        assert_eq!(report.remaining_files, 1);
        let left = list_segments(&live).unwrap();
        assert_eq!(left[0].file_name, "2026-12-03_13-58-00-000000.mp4");
    }

    #[test]
    fn record_path_template_escapes_yaml_quotes_and_slashes() {
        let cfg = Recording {
            dir: PathBuf::from("/var/lib/cat\"friend/"),
            ..Recording::default()
        };
        assert_eq!(
            record_path_template(&cfg),
            "/var/lib/cat\\\"friend/%path/%Y-%m-%d_%H-%M-%S-%f"
        );
    }

    #[tokio::test]
    async fn cleanup_task_stops_promptly_on_signal() {
        let tmp = TempDir::new().unwrap();
        let cfg = base_config(tmp.path());
        ensure_dir(&cfg).unwrap();
        let (tx, rx) = watch::channel(false);
        let handle = tokio::spawn(run(cfg, None, rx));
        tx.send_replace(true);
        tokio::time::timeout(Duration::from_secs(2), handle)
            .await
            .expect("cleanup task did not exit")
            .unwrap();
    }

    fn make_box(box_type: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(8 + payload.len());
        out.extend_from_slice(&((8 + payload.len()) as u32).to_be_bytes());
        out.extend_from_slice(box_type);
        out.extend_from_slice(payload);
        out
    }

    fn build_synthetic_fmp4(timescale: u32, frags: &[(u64, u32, &[u8])]) -> (Vec<u8>, usize) {
        let ftyp = make_box(b"ftyp", b"isom\0\0\x02\0isommp41");

        // mdhd v0: version/flags(4) + creation(4) + mod(4) + timescale(4) + duration(4) + lang/pre(4)
        let mut mdhd_payload = vec![0u8; 24];
        mdhd_payload[12..16].copy_from_slice(&timescale.to_be_bytes());
        let mdhd = make_box(b"mdhd", &mdhd_payload);

        // hdlr: FullBox(4) + pre_defined(4) + handler_type("vide")
        let mut hdlr_payload = vec![0u8; 16];
        hdlr_payload[8..12].copy_from_slice(b"vide");
        let hdlr = make_box(b"hdlr", &hdlr_payload);

        // avcC -> avc1 -> stsd -> stbl -> minf
        let avcc = make_box(b"avcC", &[1, 0x42, 0xe0, 0x1f]);
        let mut avc1_payload = vec![0u8; 78];
        avc1_payload.extend_from_slice(&avcc);
        let avc1 = make_box(b"avc1", &avc1_payload);
        let mut stsd_payload = vec![0u8; 8];
        stsd_payload[4..8].copy_from_slice(&1u32.to_be_bytes());
        stsd_payload.extend_from_slice(&avc1);
        let stsd = make_box(b"stsd", &stsd_payload);
        let stbl = make_box(b"stbl", &stsd);
        let minf = make_box(b"minf", &stbl);

        let mut mdia_payload = Vec::new();
        mdia_payload.extend_from_slice(&mdhd);
        mdia_payload.extend_from_slice(&hdlr);
        mdia_payload.extend_from_slice(&minf);
        let mdia = make_box(b"mdia", &mdia_payload);
        let trak = make_box(b"trak", &mdia);
        let moov = make_box(b"moov", &trak);

        let mut data = Vec::new();
        data.extend_from_slice(&ftyp);
        data.extend_from_slice(&moov);
        let init_end = data.len();

        for (decode_time, sample_dur, mdat_body) in frags {
            // tfdt v1: version=1 (1) + flags(3) + baseMediaDecodeTime(8)
            let mut tfdt_payload = vec![0u8; 12];
            tfdt_payload[0] = 1;
            tfdt_payload[4..12].copy_from_slice(&decode_time.to_be_bytes());
            let tfdt = make_box(b"tfdt", &tfdt_payload);

            // tfhd: flags=0x000008 (default-sample-duration-present), track_id=1, default_dur
            let mut tfhd_payload = vec![0u8; 12];
            tfhd_payload[3] = 0x08;
            tfhd_payload[4..8].copy_from_slice(&1u32.to_be_bytes());
            tfhd_payload[8..12].copy_from_slice(&sample_dur.to_be_bytes());
            let tfhd = make_box(b"tfhd", &tfhd_payload);

            // trun: flags=0, sample_count=1
            let mut trun_payload = vec![0u8; 8];
            trun_payload[4..8].copy_from_slice(&1u32.to_be_bytes());
            let trun = make_box(b"trun", &trun_payload);

            let mut traf_payload = Vec::new();
            traf_payload.extend_from_slice(&tfhd);
            traf_payload.extend_from_slice(&tfdt);
            traf_payload.extend_from_slice(&trun);
            let traf = make_box(b"traf", &traf_payload);
            let moof = make_box(b"moof", &traf);
            let mdat = make_box(b"mdat", mdat_body);
            data.extend_from_slice(&moof);
            data.extend_from_slice(&mdat);
        }

        (data, init_end)
    }

    #[test]
    fn indexes_fmp4_fragments_codec_and_seeks_by_relative_time() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("sample.mp4");
        // Base decode time is non-zero (1000s in 90kHz), fragments at +0s, +1s, +2s.
        let base = 90_000_000u64;
        let (bytes, init_end) = build_synthetic_fmp4(
            90_000,
            &[
                (base, 90_000, b"frame0"),
                (base + 90_000, 90_000, b"frame1-payload"),
                (base + 180_000, 90_000, b"frame2"),
            ],
        );
        std::fs::write(&path, &bytes).unwrap();

        let idx = index_fmp4(&path).unwrap().expect("expected valid fMP4 index");
        assert_eq!(idx.init_end, init_end as u64);
        assert_eq!(idx.timescale, 90_000);
        assert_eq!(idx.codec.as_deref(), Some("avc1.42e01f"));
        assert_eq!(idx.fragments.len(), 3);
        assert!((idx.media_base_secs() - 1000.0).abs() < 1e-6);
        assert!((idx.duration_secs.unwrap() - 3.0).abs() < 1e-6);

        let (off0, rel0) = idx.seek_fragment(0.0).unwrap();
        assert_eq!(off0, idx.fragments[0].offset);
        assert_eq!(rel0, 0.0);

        let (off1, rel1) = idx.seek_fragment(1.7).unwrap();
        assert_eq!(off1, idx.fragments[1].offset);
        assert!((rel1 - 1.0).abs() < 1e-6);

        let (off2, rel2) = idx.seek_fragment(10.0).unwrap();
        assert_eq!(off2, idx.fragments[2].offset);
        assert!((rel2 - 2.0).abs() < 1e-6);
    }

    #[test]
    fn detects_finalized_vs_active_segment() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path();
        write_segment(dir, "2026-12-03_10-00-00-000000.mp4", 10);
        write_segment(dir, "2026-12-03_10-01-00-000000.mp4", 10);
        let t1 = parse_segment_start_ms("2026-12-03_10-00-00-000000.mp4").unwrap();
        let t2 = parse_segment_start_ms("2026-12-03_10-01-00-000000.mp4").unwrap();
        assert!(is_segment_finalized(dir, t1));
        assert!(!is_segment_finalized(dir, t2));
    }

    #[tokio::test]
    async fn cleanup_pass_prunes_expired_store_events() {
        use crate::store::{EventFilter, Store, UpsertEvent};

        let tmp = TempDir::new().unwrap();
        let cfg = base_config(tmp.path());
        ensure_dir(&cfg).unwrap();
        let store = Store::open_in_memory().unwrap();

        let now = now_unix_ms();
        let old_ms = now - (cfg.retention_hours as i64 + 1) * 3600 * 1000;
        let fresh_ms = now - 60 * 1000;

        store
            .upsert_event(UpsertEvent {
                event_type: Some("cat_detected".into()),
                model: Some("yolo11n".into()),
                start_ms: Some(old_ms),
                end_ms: Some(old_ms + 5000),
                ..UpsertEvent::default()
            })
            .unwrap();
        let (fresh, _) = store
            .upsert_event(UpsertEvent {
                event_type: Some("cat_detected".into()),
                model: Some("yolo11n".into()),
                start_ms: Some(fresh_ms),
                ..UpsertEvent::default()
            })
            .unwrap();

        run_cleanup_pass(&cfg, Some(&store)).await;

        let remaining = store.list_events(EventFilter::default()).unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].id, fresh.id);
    }
}
