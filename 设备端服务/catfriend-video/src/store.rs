//! SQLite storage for AI detection events and frame-level trajectory annotations.
use rusqlite::{params, params_from_iter, types::Value as SqlValue, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use std::{
    fmt,
    path::Path,
    sync::{Arc, Mutex},
};

pub const DEFAULT_EVENTS_LIMIT: usize = 1000;
pub const MAX_EVENTS_LIMIT: usize = 5000;
pub const MAX_ANNOTATIONS_BATCH: usize = 5000;
const MAX_LABEL_LEN: usize = 64;

#[derive(Debug)]
pub enum StoreError {
    InvalidInput(String),
    NotFound(String),
    Io(std::io::Error),
    Db(rusqlite::Error),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(msg) => write!(f, "{msg}"),
            Self::NotFound(msg) => write!(f, "{msg}"),
            Self::Io(err) => write!(f, "存储 IO 错误：{err}"),
            Self::Db(err) => write!(f, "数据库错误：{err}"),
        }
    }
}

impl std::error::Error for StoreError {}

impl From<std::io::Error> for StoreError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err)
    }
}

impl From<rusqlite::Error> for StoreError {
    fn from(err: rusqlite::Error) -> Self {
        Self::Db(err)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Event {
    pub id: i64,
    pub event_type: String,
    pub model: String,
    pub start_ms: i64,
    pub end_ms: Option<i64>,
    pub confidence: Option<f64>,
    pub meta_json: Option<JsonValue>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct UpsertEvent {
    pub id: Option<i64>,
    pub event_type: Option<String>,
    pub model: Option<String>,
    pub start_ms: Option<i64>,
    pub end_ms: Option<i64>,
    pub confidence: Option<f64>,
    pub meta_json: Option<JsonValue>,
}

#[derive(Debug, Clone, Default)]
pub struct EventFilter {
    pub from: Option<i64>,
    pub to: Option<i64>,
    pub event_type: Option<String>,
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Annotation {
    pub id: i64,
    pub event_id: i64,
    pub ts_ms: i64,
    pub label: String,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub confidence: Option<f64>,
    pub extra_json: Option<JsonValue>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct NewAnnotation {
    pub ts_ms: i64,
    pub label: String,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub confidence: Option<f64>,
    pub extra_json: Option<JsonValue>,
}

#[derive(Clone)]
pub struct Store {
    conn: Arc<Mutex<Connection>>,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self, StoreError> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let conn = Connection::open(path)?;
        Self::init(conn)
    }

    #[cfg(test)]
    pub fn open_in_memory() -> Result<Self, StoreError> {
        let conn = Connection::open_in_memory()?;
        Self::init(conn)
    }

    fn init(conn: Connection) -> Result<Self, StoreError> {
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 5000;

             CREATE TABLE IF NOT EXISTS events (
                 id          INTEGER PRIMARY KEY AUTOINCREMENT,
                 event_type  TEXT NOT NULL,
                 model       TEXT NOT NULL,
                 start_ms    INTEGER NOT NULL,
                 end_ms      INTEGER,
                 confidence  REAL,
                 meta_json   TEXT
             );
             CREATE INDEX IF NOT EXISTS idx_events_start_ms ON events(start_ms);
             CREATE INDEX IF NOT EXISTS idx_events_type_start ON events(event_type, start_ms);

             CREATE TABLE IF NOT EXISTS annotations (
                 id          INTEGER PRIMARY KEY AUTOINCREMENT,
                 event_id    INTEGER NOT NULL REFERENCES events(id) ON DELETE CASCADE,
                 ts_ms       INTEGER NOT NULL,
                 label       TEXT NOT NULL,
                 x           REAL NOT NULL,
                 y           REAL NOT NULL,
                 w           REAL NOT NULL,
                 h           REAL NOT NULL,
                 confidence  REAL,
                 extra_json  TEXT
             );
             CREATE INDEX IF NOT EXISTS idx_annotations_event_ts ON annotations(event_id, ts_ms);",
        )?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    /// Create a new event when `req.id` is `None`, or update an existing event when `req.id` is `Some`.
    /// Returns `(event, created)`.
    pub fn upsert_event(&self, req: UpsertEvent) -> Result<(Event, bool), StoreError> {
        let conn = self.conn.lock().expect("store mutex poisoned");
        match req.id {
            None => {
                let event_type = validate_non_empty_tag(
                    req.event_type.as_deref(),
                    "event_type",
                )?;
                let model = validate_non_empty_tag(req.model.as_deref(), "model")?;
                let start_ms = req
                    .start_ms
                    .ok_or_else(|| StoreError::InvalidInput("创建事件必须提供 start_ms".into()))?;
                validate_timestamp(start_ms, "start_ms")?;
                if let Some(end_ms) = req.end_ms {
                    validate_timestamp(end_ms, "end_ms")?;
                    if end_ms < start_ms {
                        return Err(StoreError::InvalidInput("end_ms 不能小于 start_ms".into()));
                    }
                }
                validate_confidence(req.confidence)?;
                let meta_str = encode_json(req.meta_json.as_ref())?;

                conn.execute(
                    "INSERT INTO events (event_type, model, start_ms, end_ms, confidence, meta_json)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![event_type, model, start_ms, req.end_ms, req.confidence, meta_str],
                )?;
                let id = conn.last_insert_rowid();
                let event = Event {
                    id,
                    event_type,
                    model,
                    start_ms,
                    end_ms: req.end_ms,
                    confidence: req.confidence,
                    meta_json: req.meta_json,
                };
                Ok((event, true))
            }
            Some(id) => {
                let existing = get_event_locked(&conn, id)?
                    .ok_or_else(|| StoreError::NotFound(format!("事件 {id} 不存在")))?;

                let event_type = match req.event_type.as_deref() {
                    Some(v) => validate_non_empty_tag(Some(v), "event_type")?,
                    None => existing.event_type,
                };
                let model = match req.model.as_deref() {
                    Some(v) => validate_non_empty_tag(Some(v), "model")?,
                    None => existing.model,
                };
                let start_ms = match req.start_ms {
                    Some(ts) => {
                        validate_timestamp(ts, "start_ms")?;
                        ts
                    }
                    None => existing.start_ms,
                };
                let end_ms = match req.end_ms {
                    Some(ts) => {
                        validate_timestamp(ts, "end_ms")?;
                        Some(ts)
                    }
                    None => existing.end_ms,
                };
                if let Some(end) = end_ms {
                    if end < start_ms {
                        return Err(StoreError::InvalidInput("end_ms 不能小于 start_ms".into()));
                    }
                }
                let confidence = match req.confidence {
                    Some(c) => {
                        validate_confidence(Some(c))?;
                        Some(c)
                    }
                    None => existing.confidence,
                };
                let meta_json = match req.meta_json {
                    Some(v) => Some(v),
                    None => existing.meta_json,
                };
                let meta_str = encode_json(meta_json.as_ref())?;

                conn.execute(
                    "UPDATE events
                     SET event_type = ?1, model = ?2, start_ms = ?3, end_ms = ?4, confidence = ?5, meta_json = ?6
                     WHERE id = ?7",
                    params![event_type, model, start_ms, end_ms, confidence, meta_str, id],
                )?;

                let event = Event {
                    id,
                    event_type,
                    model,
                    start_ms,
                    end_ms,
                    confidence,
                    meta_json,
                };
                Ok((event, false))
            }
        }
    }

    pub fn list_events(&self, filter: EventFilter) -> Result<Vec<Event>, StoreError> {
        let conn = self.conn.lock().expect("store mutex poisoned");
        let mut sql = String::from(
            "SELECT id, event_type, model, start_ms, end_ms, confidence, meta_json FROM events WHERE 1=1",
        );
        let mut values: Vec<SqlValue> = Vec::new();

        if let Some(from) = filter.from {
            sql.push_str(" AND COALESCE(end_ms, start_ms) >= ?");
            values.push(SqlValue::Integer(from));
        }
        if let Some(to) = filter.to {
            sql.push_str(" AND start_ms <= ?");
            values.push(SqlValue::Integer(to));
        }
        if let Some(event_type) = filter.event_type.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            sql.push_str(" AND event_type = ?");
            values.push(SqlValue::Text(event_type.to_owned()));
        }

        let limit = filter
            .limit
            .unwrap_or(DEFAULT_EVENTS_LIMIT)
            .clamp(1, MAX_EVENTS_LIMIT) as i64;
        sql.push_str(" ORDER BY start_ms ASC, id ASC LIMIT ?");
        values.push(SqlValue::Integer(limit));

        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(values), row_to_event)?;
        let mut events = Vec::new();
        for row in rows {
            events.push(row?);
        }
        Ok(events)
    }

    pub fn insert_annotations(
        &self,
        event_id: i64,
        items: &[NewAnnotation],
    ) -> Result<usize, StoreError> {
        if items.len() > MAX_ANNOTATIONS_BATCH {
            return Err(StoreError::InvalidInput(format!(
                "单次最多写入 {MAX_ANNOTATIONS_BATCH} 条标注"
            )));
        }
        let mut prepared = Vec::with_capacity(items.len());
        for (idx, item) in items.iter().enumerate() {
            let label = validate_non_empty_tag(Some(&item.label), "label")
                .map_err(|e| StoreError::InvalidInput(format!("第 {idx} 条标注：{e}")))?;
            validate_timestamp(item.ts_ms, "ts_ms")
                .map_err(|e| StoreError::InvalidInput(format!("第 {idx} 条标注：{e}")))?;
            validate_unit_coord(item.x, "x")
                .and_then(|()| validate_unit_coord(item.y, "y"))
                .and_then(|()| validate_unit_coord(item.w, "w"))
                .and_then(|()| validate_unit_coord(item.h, "h"))
                .map_err(|e| StoreError::InvalidInput(format!("第 {idx} 条标注：{e}")))?;
            validate_confidence(item.confidence)
                .map_err(|e| StoreError::InvalidInput(format!("第 {idx} 条标注：{e}")))?;
            let extra_str = encode_json(item.extra_json.as_ref())?;
            prepared.push((
                item.ts_ms,
                label,
                item.x,
                item.y,
                item.w,
                item.h,
                item.confidence,
                extra_str,
            ));
        }

        let mut conn = self.conn.lock().expect("store mutex poisoned");
        if !event_exists_locked(&conn, event_id)? {
            return Err(StoreError::NotFound(format!("事件 {event_id} 不存在")));
        }
        if prepared.is_empty() {
            return Ok(0);
        }

        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare_cached(
                "INSERT INTO annotations (event_id, ts_ms, label, x, y, w, h, confidence, extra_json)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            )?;
            for (ts_ms, label, x, y, w, h, confidence, extra_str) in &prepared {
                stmt.execute(params![
                    event_id, ts_ms, label, x, y, w, h, confidence, extra_str
                ])?;
            }
        }
        tx.commit()?;
        Ok(prepared.len())
    }

    pub fn list_annotations(
        &self,
        event_id: i64,
        from: Option<i64>,
        to: Option<i64>,
    ) -> Result<Vec<Annotation>, StoreError> {
        let conn = self.conn.lock().expect("store mutex poisoned");
        if !event_exists_locked(&conn, event_id)? {
            return Err(StoreError::NotFound(format!("事件 {event_id} 不存在")));
        }

        let mut sql = String::from(
            "SELECT id, event_id, ts_ms, label, x, y, w, h, confidence, extra_json
             FROM annotations
             WHERE event_id = ?",
        );
        let mut values: Vec<SqlValue> = vec![SqlValue::Integer(event_id)];
        if let Some(from) = from {
            sql.push_str(" AND ts_ms >= ?");
            values.push(SqlValue::Integer(from));
        }
        if let Some(to) = to {
            sql.push_str(" AND ts_ms <= ?");
            values.push(SqlValue::Integer(to));
        }
        sql.push_str(" ORDER BY ts_ms ASC, id ASC");

        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(values), row_to_annotation)?;
        let mut annotations = Vec::new();
        for row in rows {
            annotations.push(row?);
        }
        Ok(annotations)
    }

    /// Delete events whose end (or start if ongoing) is older than `cutoff_ms`.
    /// Associated annotations are removed automatically via `ON DELETE CASCADE`.
    pub fn prune_before(&self, cutoff_ms: i64) -> Result<usize, StoreError> {
        let conn = self.conn.lock().expect("store mutex poisoned");
        let deleted = conn.execute(
            "DELETE FROM events WHERE COALESCE(end_ms, start_ms) < ?1",
            params![cutoff_ms],
        )?;
        Ok(deleted)
    }
}

fn event_exists_locked(conn: &Connection, id: i64) -> Result<bool, rusqlite::Error> {
    let exists: Option<i64> = conn
        .query_row("SELECT 1 FROM events WHERE id = ?1", params![id], |r| r.get(0))
        .optional()?;
    Ok(exists.is_some())
}

fn get_event_locked(conn: &Connection, id: i64) -> Result<Option<Event>, rusqlite::Error> {
    conn.query_row(
        "SELECT id, event_type, model, start_ms, end_ms, confidence, meta_json
         FROM events WHERE id = ?1",
        params![id],
        row_to_event,
    )
    .optional()
}

fn row_to_event(row: &rusqlite::Row<'_>) -> rusqlite::Result<Event> {
    let meta_raw: Option<String> = row.get(6)?;
    Ok(Event {
        id: row.get(0)?,
        event_type: row.get(1)?,
        model: row.get(2)?,
        start_ms: row.get(3)?,
        end_ms: row.get(4)?,
        confidence: row.get(5)?,
        meta_json: decode_json(meta_raw),
    })
}

fn row_to_annotation(row: &rusqlite::Row<'_>) -> rusqlite::Result<Annotation> {
    let extra_raw: Option<String> = row.get(9)?;
    Ok(Annotation {
        id: row.get(0)?,
        event_id: row.get(1)?,
        ts_ms: row.get(2)?,
        label: row.get(3)?,
        x: row.get(4)?,
        y: row.get(5)?,
        w: row.get(6)?,
        h: row.get(7)?,
        confidence: row.get(8)?,
        extra_json: decode_json(extra_raw),
    })
}

fn encode_json(value: Option<&JsonValue>) -> Result<Option<String>, StoreError> {
    match value {
        None => Ok(None),
        Some(v) => serde_json::to_string(v)
            .map(Some)
            .map_err(|e| StoreError::InvalidInput(format!("JSON 序列化失败：{e}"))),
    }
}

fn decode_json(raw: Option<String>) -> Option<JsonValue> {
    raw.map(|s| serde_json::from_str(&s).unwrap_or(JsonValue::String(s)))
}

fn validate_non_empty_tag(value: Option<&str>, field: &str) -> Result<String, StoreError> {
    let trimmed = value.map(str::trim).unwrap_or("");
    if trimmed.is_empty() {
        return Err(StoreError::InvalidInput(format!("{field} 不能为空")));
    }
    if trimmed.len() > MAX_LABEL_LEN {
        return Err(StoreError::InvalidInput(format!(
            "{field} 长度不能超过 {MAX_LABEL_LEN} 字节"
        )));
    }
    Ok(trimmed.to_owned())
}

fn validate_timestamp(ts_ms: i64, field: &str) -> Result<(), StoreError> {
    if ts_ms < 0 {
        return Err(StoreError::InvalidInput(format!("{field} 不能为负数")));
    }
    Ok(())
}

fn validate_confidence(conf: Option<f64>) -> Result<(), StoreError> {
    if let Some(c) = conf {
        if !c.is_finite() || !(0.0..=1.0).contains(&c) {
            return Err(StoreError::InvalidInput(
                "confidence 必须在 0.0..=1.0 之间".into(),
            ));
        }
    }
    Ok(())
}

fn validate_unit_coord(v: f64, field: &str) -> Result<(), StoreError> {
    if !v.is_finite() || !(0.0..=1.0).contains(&v) {
        return Err(StoreError::InvalidInput(format!(
            "归一化坐标 {field} 必须在 0.0..=1.0 之间"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::TempDir;

    #[test]
    fn creates_updates_queries_events_and_annotations_with_cascade_prune() {
        let store = Store::open_in_memory().unwrap();

        // 1. Create event
        let (ev1, created) = store
            .upsert_event(UpsertEvent {
                event_type: Some("cat_detected".into()),
                model: Some("yolo11n".into()),
                start_ms: Some(1_000_000),
                end_ms: None,
                confidence: Some(0.85),
                meta_json: Some(json!({"track_id": 1})),
                ..UpsertEvent::default()
            })
            .unwrap();
        assert!(created);
        assert_eq!(ev1.id, 1);
        assert_eq!(ev1.end_ms, None);

        // 2. Partial update (close event with end_ms & higher confidence)
        let (ev1_updated, created) = store
            .upsert_event(UpsertEvent {
                id: Some(ev1.id),
                end_ms: Some(1_005_000),
                confidence: Some(0.92),
                ..UpsertEvent::default()
            })
            .unwrap();
        assert!(!created);
        assert_eq!(ev1_updated.event_type, "cat_detected");
        assert_eq!(ev1_updated.model, "yolo11n");
        assert_eq!(ev1_updated.start_ms, 1_000_000);
        assert_eq!(ev1_updated.end_ms, Some(1_005_000));
        assert_eq!(ev1_updated.confidence, Some(0.92));
        assert_eq!(ev1_updated.meta_json, Some(json!({"track_id": 1})));

        // 3. Create second event of another type
        let (ev2, _) = store
            .upsert_event(UpsertEvent {
                event_type: Some("motion".into()),
                model: Some("mog2".into()),
                start_ms: Some(2_000_000),
                end_ms: Some(2_010_000),
                confidence: Some(0.7),
                ..UpsertEvent::default()
            })
            .unwrap();

        // 4. Batch insert annotations
        let inserted = store
            .insert_annotations(
                ev1.id,
                &[
                    NewAnnotation {
                        ts_ms: 1_001_000,
                        label: "cat".into(),
                        x: 0.1,
                        y: 0.2,
                        w: 0.3,
                        h: 0.4,
                        confidence: Some(0.88),
                        extra_json: Some(json!({"cx": 0.25})),
                    },
                    NewAnnotation {
                        ts_ms: 1_002_000,
                        label: "cat".into(),
                        x: 0.15,
                        y: 0.22,
                        w: 0.3,
                        h: 0.4,
                        confidence: Some(0.91),
                        extra_json: None,
                    },
                ],
            )
            .unwrap();
        assert_eq!(inserted, 2);

        // 5. Query events by window overlap & event_type
        let overlap = store
            .list_events(EventFilter {
                from: Some(1_003_000),
                to: Some(1_500_000),
                ..EventFilter::default()
            })
            .unwrap();
        assert_eq!(overlap.len(), 1);
        assert_eq!(overlap[0].id, ev1.id);

        let by_type = store
            .list_events(EventFilter {
                event_type: Some("motion".into()),
                ..EventFilter::default()
            })
            .unwrap();
        assert_eq!(by_type.len(), 1);
        assert_eq!(by_type[0].id, ev2.id);

        // 6. Query annotations with time filter
        let anns = store.list_annotations(ev1.id, Some(1_001_500), None).unwrap();
        assert_eq!(anns.len(), 1);
        assert_eq!(anns[0].ts_ms, 1_002_000);

        // 7. Prune ev1 and verify cascade deletion of annotations
        let pruned = store.prune_before(1_500_000).unwrap();
        assert_eq!(pruned, 1);

        let remaining = store.list_events(EventFilter::default()).unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].id, ev2.id);

        // Verify annotations table is empty after cascade
        let count: i64 = store
            .conn
            .lock()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM annotations", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 0);
    }

    #[test]
    fn validates_inputs_and_handles_missing_events() {
        let store = Store::open_in_memory().unwrap();

        // Missing required fields on create
        assert!(matches!(
            store.upsert_event(UpsertEvent::default()),
            Err(StoreError::InvalidInput(_))
        ));

        // end_ms < start_ms
        assert!(matches!(
            store.upsert_event(UpsertEvent {
                event_type: Some("cat_detected".into()),
                model: Some("yolo11n".into()),
                start_ms: Some(2000),
                end_ms: Some(1000),
                ..UpsertEvent::default()
            }),
            Err(StoreError::InvalidInput(_))
        ));

        // Updating nonexistent event returns NotFound
        assert!(matches!(
            store.upsert_event(UpsertEvent {
                id: Some(999),
                end_ms: Some(2000),
                ..UpsertEvent::default()
            }),
            Err(StoreError::NotFound(_))
        ));

        // Inserting / listing annotations for nonexistent event returns NotFound
        assert!(matches!(
            store.insert_annotations(999, &[]),
            Err(StoreError::NotFound(_))
        ));
        assert!(matches!(
            store.list_annotations(999, None, None),
            Err(StoreError::NotFound(_))
        ));

        // Out-of-range coordinate rejected
        let (ev, _) = store
            .upsert_event(UpsertEvent {
                event_type: Some("cat_detected".into()),
                model: Some("yolo11n".into()),
                start_ms: Some(1000),
                ..UpsertEvent::default()
            })
            .unwrap();
        assert!(matches!(
            store.insert_annotations(
                ev.id,
                &[NewAnnotation {
                    ts_ms: 1000,
                    label: "cat".into(),
                    x: 1.5,
                    y: 0.2,
                    w: 0.2,
                    h: 0.2,
                    confidence: Some(0.9),
                    extra_json: None,
                }]
            ),
            Err(StoreError::InvalidInput(_))
        ));
    }

    #[test]
    fn persists_to_file_on_disk() {
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("nested/catfriend.db");
        {
            let store = Store::open(&db_path).unwrap();
            store
                .upsert_event(UpsertEvent {
                    event_type: Some("cat_detected".into()),
                    model: Some("yolo11n".into()),
                    start_ms: Some(123_456),
                    ..UpsertEvent::default()
                })
                .unwrap();
        }
        let reopened = Store::open(&db_path).unwrap();
        let events = reopened.list_events(EventFilter::default()).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].start_ms, 123_456);
    }
}
