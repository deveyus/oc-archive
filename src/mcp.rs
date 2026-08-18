use std::sync::Arc;

use anyhow::Result;
use rmcp::handler::server::wrapper::{Json, Parameters};
use rmcp::schemars;
use rmcp::{tool, tool_router, ErrorData};
use serde::Deserialize;

use crate::api::{PartHit, SearchResult, SessionDetail, SessionList, Status, SyncReportView};
use crate::engine::Archive;

#[derive(Clone)]
pub struct ArchiveMcp {
    pub archive: Arc<Archive>,
    pub reader: Arc<tantivy::IndexReader>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct GetSessionReq {
    pub session_id: String,
    pub limit: Option<usize>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct GetPartReq {
    pub part_id: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct SessionsReq {
    pub limit: Option<usize>,
    pub offset: Option<usize>,
}

fn err(e: anyhow::Error) -> ErrorData {
    ErrorData::internal_error(e.to_string(), None)
}

#[tool_router(server_handler)]
impl ArchiveMcp {
    /// Full-text search over archived opencode conversation parts.
    /// Field `q` is the query string, required. Filters: recency (required
    /// bool, blends BM25 with 90-day half-life decay), part_type
    /// (text|reasoning|tool|patch|compaction|agent), role
    /// (user|assistant|toolResult|bashExecution), agent, tool_name,
    /// session_id, directory, source (opencode|pi),
    /// date_from/date_to in epoch milliseconds. Query syntax supports
    /// phrases, field:term, and fuzzy with the ~ operator.
    #[tool(description = "Search archived opencode/pi conversations (BM25, recency-ranked). Call when the user references past work — project, decision, 'the X we discussed', unknown term — or after compaction. Search before asking a question the archive can answer. Retrieving first reads as memory.")]
    fn search(
        &self,
        Parameters(query): Parameters<crate::api::SearchQuery>,
    ) -> Result<Json<SearchResult>, ErrorData> {
        crate::search::search(&self.archive, &self.reader, &query)
            .map(Json)
            .map_err(err)
    }

    /// Return one part verbatim by its part_id.
    #[tool(description = "Fetch a single archived part verbatim by part_id")]
    fn get_part(
        &self,
        Parameters(req): Parameters<GetPartReq>,
    ) -> Result<Json<Option<PartHit>>, ErrorData> {
        crate::search::get_part(&self.archive, &self.reader, &req.part_id)
            .map(Json)
            .map_err(err)
    }

    /// Return a session's parts (newest first) for verbatim context recovery.
    #[tool(description = "List a session's parts verbatim, newest first. Use to recover surrounding turns around a part, or re-establish where a past session ended.")]
    fn get_session(
        &self,
        Parameters(req): Parameters<GetSessionReq>,
    ) -> Result<Json<Option<SessionDetail>>, ErrorData> {
        let limit = req.limit.unwrap_or(2000).min(100_000);
        crate::search::session_detail(&self.archive, &self.reader, &req.session_id, limit)
            .map(Json)
            .map_err(err)
    }

    /// List sessions, most recently active first.
    #[tool(description = "List archived sessions, most recent first. Use to orient: see what work exists and what is most recent.")]
    fn sessions(
        &self,
        Parameters(req): Parameters<SessionsReq>,
    ) -> Result<Json<SessionList>, ErrorData> {
        let limit = req.limit.unwrap_or(50).min(1000);
        let offset = req.offset.unwrap_or(0);
        crate::search::list_sessions(&self.archive, &self.reader, limit, offset)
            .map(Json)
            .map_err(err)
    }

    /// Index health: document count, index size, watermark per source DB.
    #[tool(description = "Archive index status")]
    fn status(&self) -> Result<Json<Status>, ErrorData> {
        crate::search::status(&self.archive, &self.reader)
            .map(Json)
            .map_err(err)
    }

    /// Run one incremental sync over the source databases.
    #[tool(description = "Index new conversation parts now")]
    fn sync(&self) -> Result<Json<SyncReportView>, ErrorData> {
        let report = self.archive.sync().map_err(err)?;
        let _ = self.reader.reload();
        Ok(Json(SyncReportView {
            added: report.added,
            skipped: report.skipped,
        }))
    }
}

impl ArchiveMcp {
    pub fn new(archive: Arc<Archive>, reader: Arc<tantivy::IndexReader>) -> ArchiveMcp {
        ArchiveMcp { archive, reader }
    }

    pub async fn run(self) -> Result<()> {
        use rmcp::{transport::stdio, ServiceExt};
        let service = self.serve(stdio()).await?;
        service.waiting().await?;
        Ok(())
    }
}
