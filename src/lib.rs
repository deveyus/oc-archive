pub mod api;
pub mod engine;
pub mod mcp;
pub mod search;
pub mod text;
pub mod web;

use std::sync::Arc;
use std::time::Duration;

/// Background loop that keeps a running serve process in sync with new
/// conversation parts. One process at a time holds the index write lock;
/// a losing contender's pass simply fails and retries next interval.
pub fn spawn_sync(archive: Arc<engine::Archive>, reader: Arc<tantivy::IndexReader>, interval_secs: u64) {
    let mut ticker = tokio::time::interval(Duration::from_secs(interval_secs.max(1)));
    tokio::spawn(async move {
        loop {
            ticker.tick().await;
            match archive.sync() {
                Ok(report) => {
                    if report.committed {
                        if let Err(e) = reader.reload() {
                            tracing::warn!("reader reload failed: {e}");
                        }
                        tracing::info!(
                            added = report.added,
                            skipped = report.skipped,
                            "archive sync complete"
                        );
                    }
                }
                Err(e) => {
                    tracing::warn!("archive sync failed: {e}");
                }
            }
        }
    });
}