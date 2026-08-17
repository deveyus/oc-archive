use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use rusqlite::Connection;
use serde_json::Value as Json;
use tantivy::directory::MmapDirectory;
use tantivy::schema::{
    DateOptions, Field, IndexRecordOption, Schema, SchemaBuilder, TextFieldIndexing,
    TextOptions, STRING, STORED,
};

use crate::text::part_text;

pub const SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone)]
pub struct Config {
    pub data_dir: PathBuf,
    pub index_dir: PathBuf,
    pub dbs: Vec<PathBuf>,
}

impl Config {
    pub fn default_paths() -> Config {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/home/serafina"));
        let data_dir = home.join(".local/share/opencode");
        let index_dir = home.join(".local/share/opencode-archive");
        Config::from_dirs(data_dir, index_dir)
    }

    pub fn from_dirs(data_dir: PathBuf, index_dir: PathBuf) -> Config {
        let mut dbs = Vec::new();
        if let Ok(dir) = fs::read_dir(&data_dir) {
            for entry in dir.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) == Some("db") {
                    dbs.push(path);
                }
            }
        }
        Config {
            data_dir,
            index_dir,
            dbs,
        }
    }
}

pub struct Fields {
    pub part_id: Field,
    pub text: Field,
    pub session_title: Field,
    pub session_id: Field,
    pub directory: Field,
    pub project: Field,
    pub part_type: Field,
    pub tool_name: Field,
    pub role: Field,
    pub agent: Field,
    pub model: Field,
    pub time_created: Field,
}

fn text_field(builder: &mut SchemaBuilder, name: &str) -> Field {
    let opts = TextOptions::default()
        .set_stored()
        .set_indexing_options(
            TextFieldIndexing::default()
                .set_tokenizer("en_stem")
                .set_index_option(IndexRecordOption::WithFreqsAndPositions),
        );
    builder.add_text_field(name, opts)
}

fn tag_field(builder: &mut SchemaBuilder, name: &str) -> Field {
    builder.add_text_field(name, STRING | STORED)
}

impl Fields {
    pub fn build() -> (Fields, Schema) {
        let mut builder = SchemaBuilder::default();
        let fields = Fields {
            part_id: tag_field(&mut builder, "part_id"),
            text: text_field(&mut builder, "text"),
            session_title: text_field(&mut builder, "session_title"),
            session_id: tag_field(&mut builder, "session_id"),
            directory: tag_field(&mut builder, "directory"),
            project: tag_field(&mut builder, "project"),
            part_type: tag_field(&mut builder, "part_type"),
            tool_name: tag_field(&mut builder, "tool_name"),
            role: tag_field(&mut builder, "role"),
            agent: tag_field(&mut builder, "agent"),
            model: tag_field(&mut builder, "model"),
            time_created: builder.add_date_field(
                "time_created",
                DateOptions::default()
                    .set_stored()
                    .set_indexed()
                    .set_fast()
                    .set_precision(tantivy::schema::DateTimePrecision::Milliseconds),
            ),
        };
        (fields, builder.build())
    }
}

pub struct Archive {
    pub fields: Fields,
    pub index: tantivy::Index,
    pub config: Config,
}

impl Archive {
    pub fn open(config: Config) -> Result<Archive> {
        let (fields, schema) = Fields::build();
        fs::create_dir_all(&config.index_dir).context("create index dir")?;
        let index = tantivy::Index::open_or_create(MmapDirectory::open(&config.index_dir)?, schema)
            .context("open tantivy index")?;
        Ok(Archive {
            fields,
            index,
            config,
        })
    }

    pub fn reader(&self) -> Result<tantivy::IndexReader> {
        let reader = self
            .index
            .reader_builder()
            .reload_policy(tantivy::ReloadPolicy::OnCommitWithDelay)
            .try_into()?;
        Ok(reader)
    }

    fn writer(&self) -> Result<tantivy::IndexWriter> {
        // 2 indexing threads, 256MB buffer between commits
        Ok(self.index.writer_with_num_threads(2, 256 << 20)?)
    }

    /// Full rebuild from every configured source DB. Explicit and rare:
    /// wipes existing documents, indexes everything, then commits once so
    /// readers atomically see the old index or the new one.
    pub fn reindex(&self) -> Result<usize> {
        let mut writer = self.writer()?;
        writer.delete_all_documents()?;
        let mut wm = self.read_watermark()?;
        let mut n = 0usize;
        for db in &self.config.dbs {
            if !db.exists() {
                continue;
            }
            let conn = open_db(db)?;
            let mut rows = part_rows(&conn, &Wm::default())?;
            let mut new = Wm::default();
            for part in rows.drain(..) {
                new.rowid = new.rowid.max(part.rowid);
                new.time = new.time.max(part.time_updated);
                if let Some(doc) = self.part_to_doc(&part) {
                    writer.add_document(doc)?;
                    n += 1;
                }
            }
            wm.insert(db_path_key(db), new);
        }
        writer.commit()?;
        self.write_watermark(&wm)?;
        Ok(n)
    }

    fn part_to_doc(&self, part: &RawPart) -> Option<tantivy::TantivyDocument> {
        let (content, tool_name) = part_text(&part.data)?;
        if part.part_type == "step-start" || part.part_type == "step-finish" {
            return None;
        }
        let created = tantivy::DateTime::from_timestamp_micros(part.time_created * 1000);
        let mut doc = tantivy::TantivyDocument::default();
        doc.add_text(self.fields.part_id, &part.part_id);
        doc.add_text(self.fields.text, &content);
        doc.add_text(self.fields.session_title, &part.title);
        doc.add_text(self.fields.session_id, &part.session_id);
        doc.add_text(self.fields.directory, &part.directory);
        doc.add_text(self.fields.project, &part.project);
        doc.add_text(self.fields.part_type, &part.part_type);
        doc.add_text(self.fields.tool_name, &tool_name);
        doc.add_text(self.fields.role, &part.role);
        doc.add_text(self.fields.agent, &part.agent);
        doc.add_text(self.fields.model, &part.model);
        doc.add_date(self.fields.time_created, created);
        Some(doc)
    }

    /// One incremental pass: index parts beyond each DB's watermark, then
    /// advance the watermark. Watermark advance comes only from rows this
    /// pass actually indexed, so it can never exceed coverage.
    pub fn sync(&self) -> Result<SyncReport> {
        let mut writer = self.writer()?;
        let mut report = SyncReport::default();
        let mut wm = self.read_watermark()?;
        for db in &self.config.dbs {
            if !db.exists() {
                continue;
            }
            let since = wm.get(&db_path_key(db)).cloned().unwrap_or_default();
            let conn = open_db(db)?;
            let mut rows = part_rows(&conn, &since)?;
            let mut new = since;
            for part in rows.drain(..) {
                new.rowid = new.rowid.max(part.rowid);
                new.time = new.time.max(part.time_updated);
                match self.part_to_doc(&part) {
                    Some(doc) => {
                        // Rewrites of a part re-add a fresh doc under the same id.
                        writer.delete_term(tantivy::Term::from_field_text(
                            self.fields.part_id,
                            &part.part_id,
                        ));
                        writer.add_document(doc)?;
                        report.added += 1;
                    }
                    None => report.skipped += 1,
                }
            }
            report.new_watermark.insert(db_path_key(db), new);
            wm.insert(db_path_key(db), new);
        }
        writer.commit()?;
        self.write_watermark(&wm)?;
        report.committed = true;
        Ok(report)
    }

    /// Rows still beyond the committed watermarks. O(drift), used by the
    /// background loop as the tripwire for persistent catch-up failure.
    pub fn remaining(&self) -> Result<i64> {
        let wm = self.read_watermark()?;
        let mut total = 0i64;
        for db in &self.config.dbs {
            if !db.exists() {
                continue;
            }
            let since = wm.get(&db_path_key(db)).cloned().unwrap_or_default();
            let conn = open_db(db)?;
            let n: i64 = conn.query_row(
                "SELECT count(*) FROM part WHERE rowid > ?1 OR time_updated > ?2",
                rusqlite::params![since.rowid, since.time],
                |r| r.get(0),
            )?;
            total += n;
        }
        Ok(total)
    }

    fn watermark_path(&self) -> PathBuf {
        self.config.index_dir.join("watermark.json")
    }

    pub fn read_watermark(&self) -> Result<HashMap<String, Wm>> {
        let path = self.watermark_path();
        if !path.exists() {
            return Ok(HashMap::new());
        }
        let raw = fs::read_to_string(&path)?;
        Ok(serde_json::from_str(&raw)?)
    }

    fn write_watermark(&self, wm: &HashMap<String, Wm>) -> Result<()> {
        let tmp = self.watermark_path().with_extension("json.tmp");
        let raw = serde_json::to_string_pretty(wm)?;
        fs::write(&tmp, raw)?;
        fs::rename(&tmp, self.watermark_path())?;
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, Default, serde::Serialize, serde::Deserialize)]
pub struct Wm {
    /// New parts are tracked by insertion rowid: a strict sequence immune to
    /// clock skew, same-millisecond stamps, and out-of-order commits.
    pub rowid: i64,
    /// Modified parts are tracked by update stamp; rewrites re-stamp to now.
    pub time: i64,
}

#[derive(Debug, Default, serde::Serialize)]
pub struct SyncReport {
    pub added: usize,
    pub skipped: usize,
    pub committed: bool,
    pub new_watermark: HashMap<String, Wm>,
}

pub struct RawPart {
    pub rowid: i64,
    pub part_id: String,
    pub session_id: String,
    pub time_created: i64,
    pub time_updated: i64,
    pub part_type: String,
    pub data: Json,
    pub title: String,
    pub directory: String,
    pub project: String,
    pub role: String,
    pub agent: String,
    pub model: String,
}

fn open_db(path: &Path) -> Result<Connection> {
    let conn = Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    Ok(conn)
}

fn db_path_key(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

const PART_SQL: &str = "
SELECT p.rowid, p.id, p.session_id, p.time_created, p.time_updated, p.data,
       COALESCE(s.title, ''),
       COALESCE(s.directory, ''),
       COALESCE(s.project_id, ''),
       COALESCE(m.data, '{}')
FROM part p
LEFT JOIN message m ON m.id = p.message_id
LEFT JOIN session s ON s.id = p.session_id
WHERE p.rowid > ?1 OR p.time_updated > ?2
ORDER BY p.rowid
";

/// Read parts beyond the watermark, joined with message/session context.
/// New parts surface through `rowid`, rewritten parts through `time_updated`.
/// Overlap between the two cursors is harmless: upserts are idempotent by id.
fn part_rows(conn: &Connection, since: &Wm) -> Result<Vec<RawPart>> {
    let mut stmt = conn.prepare(PART_SQL)?;
    let rows = stmt.query_map(rusqlite::params![since.rowid, since.time], |row| {
        let msg: String = row.get(9)?;
        let msg = serde_json::from_str::<Json>(&msg).unwrap_or(Json::Null);
        let role = msg
            .get("role")
            .and_then(Json::as_str)
            .unwrap_or("assistant")
            .to_string();
        let agent = msg
            .get("agent")
            .and_then(Json::as_str)
            .unwrap_or("")
            .to_string();
        let model = msg
            .get("model")
            .and_then(|m| m.get("modelID"))
            .and_then(Json::as_str)
            .unwrap_or_else(|| msg.get("modelID").and_then(Json::as_str).unwrap_or(""))
            .to_string();
        let data_raw: String = row.get(5)?;
        let data = serde_json::from_str::<Json>(&data_raw).unwrap_or(Json::Null);
        let part_type = data
            .get("type")
            .and_then(Json::as_str)
            .unwrap_or("unknown")
            .to_string();
        Ok(RawPart {
            rowid: row.get(0)?,
            part_id: row.get(1)?,
            session_id: row.get(2)?,
            time_created: row.get(3)?,
            time_updated: row.get(4)?,
            data,
            part_type,
            title: row.get(6)?,
            directory: row.get(7)?,
            project: row.get(8)?,
            role,
            agent,
            model,
        })
    })?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}