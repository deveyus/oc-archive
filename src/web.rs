use std::sync::Arc;

use anyhow::Result;
use poem::{
    get,
    handler,
    listener::TcpListener,
    web::{Html, Query},
    EndpointExt, Route, Server,
};
use poem_openapi::{
    param::Path,
    payload::Json,
    Object, OpenApi, OpenApiService, Tags,
};

use crate::api::{
    PartHit, SearchQuery, SearchResult, SessionDetail, SessionList, Status, SyncReportView,
};
use crate::engine::Archive;

#[derive(Tags)]
enum ApiTags {
    /// Search across archived conversations.
    Search,
    /// Session browsing.
    Sessions,
    /// Archive status and sync.
    Status,
}

#[derive(Clone)]
pub struct WebState {
    pub archive: Arc<Archive>,
    pub reader: Arc<tantivy::IndexReader>,
}

#[derive(Debug, Clone, Default, serde::Deserialize, Object)]
struct SessionsParams {
    limit: Option<usize>,
    offset: Option<usize>,
}

#[OpenApi]
impl WebState {
    /// Search archived conversation parts.
    #[oai(path = "/search", method = "get", tag = "ApiTags::Search")]
    async fn search(&self, Query(query): Query<SearchQuery>) -> poem::Result<Json<SearchResult>> {
        let result = crate::search::search(&self.archive, &self.reader, &query)?;
        Ok(Json(result))
    }

    /// Fetch a single part verbatim.
    #[oai(path = "/part/:id", method = "get", tag = "ApiTags::Search")]
    async fn get_part(&self, Path(id): Path<String>) -> poem::Result<Json<Option<PartHit>>> {
        let hit = crate::search::get_part(&self.archive, &self.reader, &id)?;
        Ok(Json(hit))
    }

    /// Session detail with parts newest first.
    #[oai(path = "/session/:id", method = "get", tag = "ApiTags::Sessions")]
    async fn get_session(
        &self,
        Path(id): Path<String>,
        Query(params): Query<SessionsParams>,
    ) -> poem::Result<Json<Option<SessionDetail>>> {
        let limit = params.limit.unwrap_or(2000).min(100_000);
        let detail = crate::search::session_detail(&self.archive, &self.reader, &id, limit)?;
        Ok(Json(detail))
    }

    /// List sessions, most recently active first.
    #[oai(path = "/sessions", method = "get", tag = "ApiTags::Sessions")]
    async fn sessions(&self, Query(params): Query<SessionsParams>) -> poem::Result<Json<SessionList>> {
        let limit = params.limit.unwrap_or(50).min(1000);
        let offset = params.offset.unwrap_or(0);
        let sessions = crate::search::list_sessions(&self.archive, &self.reader, limit, offset)?;
        Ok(Json(sessions))
    }

    /// Archive index status.
    #[oai(path = "/status", method = "get", tag = "ApiTags::Status")]
    async fn status(&self) -> poem::Result<Json<Status>> {
        let status = crate::search::status(&self.archive, &self.reader)?;
        Ok(Json(status))
    }

    /// Run one incremental sync now.
    #[oai(path = "/sync", method = "post", tag = "ApiTags::Status")]
    async fn sync(&self) -> poem::Result<Json<SyncReportView>> {
        let report = self.archive.sync()?;
        let _ = self.reader.reload();
        Ok(Json(SyncReportView {
            added: report.added,
            skipped: report.skipped,
        }))
    }
}

#[handler]
fn index() -> Html<String> {
    Html(include_str!("../web/index.html").to_string())
}

pub async fn run(
    state: WebState,
    host: &str,
    port: u16,
) -> Result<()> {
    let api_service = OpenApiService::new(
        state.clone(),
        "opencode-archive",
        env!("CARGO_PKG_VERSION"),
    )
    .server(format!("http://{}:{}/", host, port));
    let ui = api_service.swagger_ui();
    let spec = api_service.spec();

    let route = Route::new()
        .nest("/api", api_service)
        .nest("/ui", ui)
        .at("/spec", poem::endpoint::make_sync(move |_| spec.clone()))
        .at("/", get(index))
        .with(poem::middleware::Cors::new());

    Server::new(TcpListener::bind((host, port)))
        .run(route)
        .await?;
    Ok(())
}