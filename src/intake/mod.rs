pub mod opencode;
pub mod pi;

use anyhow::Result;

use crate::api::SourceStatus;

/// A normalized, index-ready conversation part. Sources map their native
/// payloads into this shape; the engine only ever sees these.
#[derive(Debug, Clone)]
pub struct PartRecord {
    pub part_id: String,
    pub session_id: String,
    pub time_created_ms: i64,
    pub time_updated_ms: i64,
    pub part_type: String,
    pub text: String,
    pub tool_name: String,
    pub title: String,
    pub directory: String,
    pub project: String,
    pub role: String,
    pub agent: String,
    pub model: String,
    pub source: String,
}

/// One source row after conversion. Index carries a doc; Skip means the row
/// was read (the source cursor still advances past it) but produced nothing
/// indexable, e.g. a step-border or an empty control part.
#[derive(Debug, Clone)]
pub enum Outcome {
    Index(Box<PartRecord>),
    Skip,
}

/// Read side of one conversation source. Implementations own their storage
/// format, their cursors, and their text extraction.
///
/// A cursor is an opaque string the source encodes itself. The engine stores
/// it verbatim in watermark.json keyed by `name()` and never inspects it.
pub trait Intake: Send + Sync {
    fn name(&self) -> &'static str;

    /// Records beyond `cursor` (one pass), plus the next cursor advanced past
    /// every row this call read. Called with None on a first run.
    fn rows_since(&self, cursor: Option<&str>) -> Result<(Vec<Outcome>, String)>;

    /// Every record in the source, for a full rebuild.
    fn full_scan(&self) -> Result<Vec<Outcome>>;

    /// Cursor positioned past every row, stamped after a full rebuild.
    fn end_cursor(&self) -> Result<String>;

    /// Records still beyond `cursor`. O(drift); the healing tripwire.
    fn remaining(&self, cursor: Option<&str>) -> Result<i64>;

    /// Human-readable cursor breakdown for the status endpoints.
    fn describe_cursor(&self, _cursor: Option<&str>) -> Result<Vec<SourceStatus>> {
        Ok(Vec::new())
    }
}
