use poem_openapi::Object;
use rmcp::schemars;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize, Object, schemars::JsonSchema)]
pub struct SearchQuery {
    pub q: String,
    /// Required. When true, blend BM25 with recency decay (90-day half-life).
    pub recency: bool,
    pub part_type: Option<String>,
    pub role: Option<String>,
    pub agent: Option<String>,
    pub tool_name: Option<String>,
    pub session_id: Option<String>,
    pub directory: Option<String>,
    /// Which source produced the part: opencode or pi.
    pub source: Option<String>,
    /// Epoch milliseconds, inclusive.
    pub date_from: Option<i64>,
    /// Epoch milliseconds, inclusive.
    pub date_to: Option<i64>,
    pub limit: Option<u32>,
    pub offset: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Object, schemars::JsonSchema)]
pub struct PartHit {
    pub score: f32,
    pub part_id: String,
    pub session_id: String,
    pub session_title: String,
    pub part_type: String,
    pub tool_name: String,
    pub role: String,
    pub agent: String,
    pub source: String,
    pub directory: String,
    pub time_created_ms: Option<i64>,
    pub snippet: String,
    pub text: String,
}

#[derive(Debug, Serialize, Deserialize, Object, schemars::JsonSchema)]
pub struct SearchResult {
    pub query: String,
    pub total: usize,
    pub took_ms: u64,
    pub hits: Vec<PartHit>,
}

#[derive(Debug, Serialize, Deserialize, Object, schemars::JsonSchema)]
pub struct SessionItem {
    pub session_id: String,
    pub title: String,
    pub directory: String,
    pub project: String,
    pub source: String,
    pub docs: usize,
    pub compactions: usize,
    pub first_ms: Option<i64>,
    pub last_ms: Option<i64>,
}

#[derive(Debug, Serialize, Deserialize, Object, schemars::JsonSchema)]
pub struct SessionDetail {
    pub session_id: String,
    pub title: String,
    pub directory: String,
    pub project: String,
    pub docs: usize,
    pub compactions: usize,
    pub parts: Vec<PartHit>,
}

#[derive(Debug, Serialize, Deserialize, Object, schemars::JsonSchema)]
pub struct SessionList {
    pub total: usize,
    pub sessions: Vec<SessionItem>,
}

#[derive(Debug, Serialize, Deserialize, Object, schemars::JsonSchema)]
pub struct SourceStatus {
    pub db: String,
    pub watermark_ms: i64,
    pub watermark_rowid: i64,
}

#[derive(Debug, Serialize, Deserialize, Object, schemars::JsonSchema)]
pub struct Status {
    pub docs: usize,
    pub index_bytes: u64,
    pub sources: Vec<SourceStatus>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, Object, schemars::JsonSchema)]
pub struct SyncReportView {
    pub added: usize,
    pub skipped: usize,
}
