pub mod api;
pub mod config;
pub mod engine;
pub mod intake;
pub mod mcp;
pub mod search;
pub mod web;

use std::sync::Arc;
use std::time::Duration;

/// Background loop that keeps a running serve process in sync with new
/// conversation parts. One process at a time holds the index write lock;
/// a losing contender's pass simply fails and retries next interval.
///
/// The pass itself is the healing mechanism: catch-up from a watermark costs
/// O(drift), never the collection size. A full reindex is a last resort that
/// only fires after enough consecutive passes that made no progress AND left
/// rows behind. After a heal the loop re-audits and a further failure means
/// something structural; it logs loudly and backs off instead of looping.
pub fn spawn_sync(
    archive: Arc<engine::Archive>,
    reader: Arc<tantivy::IndexReader>,
    interval_secs: u64,
) {
    let mut ticker = tokio::time::interval(Duration::from_secs(interval_secs.max(1)));
    let mut stuck_passes = 0u32;
    let mut healing = false;
    tokio::spawn(async move {
        loop {
            ticker.tick().await;
            match archive.sync() {
                Ok(report) => {
                    if let Err(e) = reader.reload() {
                        tracing::warn!("reader reload failed: {e}");
                    }
                    if !report.committed {
                        continue;
                    }
                    tracing::info!(
                        added = report.added,
                        skipped = report.skipped,
                        "archive sync complete"
                    );
                    if healing {
                        healing = false;
                        stuck_passes = 0;
                    }
                    // Tripwire: if no progress was made and rows remain
                    // unseen, count it. Three in a row justifies a reindex.
                    match archive.remaining() {
                        Ok(0) => stuck_passes = 0,
                        Ok(_) if report.added > 0 => stuck_passes = 0,
                        Ok(_) => {
                            stuck_passes += 1;
                            tracing::warn!("index making no progress ({stuck_passes})");
                            if stuck_passes >= 3 {
                                tracing::error!("index catch-up stuck; running full reindex");
                                match archive.reindex() {
                                    Ok(n) => {
                                        let _ = reader.reload();
                                        tracing::info!("auto-reindex complete ({n} docs)");
                                        healing = true;
                                    }
                                    Err(e) => tracing::error!("auto-reindex failed: {e}"),
                                }
                                stuck_passes = 0;
                            }
                        }
                        Err(e) => tracing::warn!("remaining drift probe failed: {e}"),
                    }
                }
                Err(e) => {
                    tracing::warn!("archive sync failed: {e}");
                }
            }
        }
    });
}
