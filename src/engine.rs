use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result};
use tantivy::directory::MmapDirectory;
use tantivy::schema::{
    DateOptions, Field, IndexRecordOption, Schema, SchemaBuilder, TextFieldIndexing, TextOptions,
    STORED, STRING,
};

use crate::intake::{Intake, Outcome};

pub const SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone)]
pub struct Config {
    pub data_dir: PathBuf,
    pub index_dir: PathBuf,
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
        Config {
            data_dir,
            index_dir,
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
    pub source: Field,
    pub time_created: Field,
}

fn text_field(builder: &mut SchemaBuilder, name: &str) -> Field {
    let opts = TextOptions::default().set_stored().set_indexing_options(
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
            source: tag_field(&mut builder, "source"),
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
    pub intakes: Vec<Arc<dyn Intake>>,
}

impl Archive {
    pub fn open(config: Config, intakes: Vec<Arc<dyn Intake>>) -> Result<Archive> {
        let (fields, schema) = Fields::build();
        fs::create_dir_all(&config.index_dir).context("create index dir")?;
        let index = tantivy::Index::open_or_create(MmapDirectory::open(&config.index_dir)?, schema)
            .context("open tantivy index")?;
        Ok(Archive {
            fields,
            index,
            config,
            intakes,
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

    /// Full rebuild from every intake. Explicit and rare: wipes existing
    /// documents, indexes everything, then commits once so readers atomically
    /// see the old index or the new one.
    pub fn reindex(&self) -> Result<usize> {
        let mut writer = self.writer()?;
        writer.delete_all_documents()?;
        let mut cursors: HashMap<String, String> = HashMap::new();
        let mut n = 0usize;
        for intake in &self.intakes {
            let scan = intake.full_scan()?;
            for outcome in &scan {
                if let Outcome::Index(record) = outcome {
                    writer.add_document(doc_from_part(&self.fields, record))?;
                    n += 1;
                }
            }
            cursors.insert(intake.name().to_string(), intake.end_cursor()?);
        }
        writer.commit()?;
        self.write_watermark(&cursors)?;
        Ok(n)
    }

    /// One incremental pass across all intakes: index parts beyond each
    /// intake's watermark, then advance it. A cursor advance comes only from
    /// rows this pass actually read, so it can never exceed coverage.
    pub fn sync(&self) -> Result<SyncReport> {
        let mut writer = self.writer()?;
        let mut report = SyncReport::default();
        let wm = self.read_watermark()?;
        for intake in &self.intakes {
            let cursor = wm.get(intake.name()).cloned();
            let (outcomes, next) = intake.rows_since(cursor.as_deref())?;
            for outcome in &outcomes {
                match outcome {
                    Outcome::Index(record) => {
                        // Rewrites of a part re-add a fresh doc under the same id.
                        writer.delete_term(tantivy::Term::from_field_text(
                            self.fields.part_id,
                            &record.part_id,
                        ));
                        writer.add_document(doc_from_part(&self.fields, record))?;
                        report.added += 1;
                    }
                    Outcome::Skip => report.skipped += 1,
                }
            }
            report.new_cursors.insert(intake.name().to_string(), next);
        }
        writer.commit()?;
        let mut next_wm = self.read_watermark()?;
        for (name, cursor) in &report.new_cursors {
            next_wm.insert(name.clone(), cursor.clone());
        }
        self.write_watermark(&next_wm)?;
        report.committed = true;
        Ok(report)
    }

    /// Rows still beyond the committed cursors across all intakes. O(drift),
    /// used by the background loop as the tripwire for persistent catch-up
    /// failure.
    pub fn remaining(&self) -> Result<i64> {
        let wm = self.read_watermark()?;
        let mut total = 0i64;
        for intake in &self.intakes {
            let cursor = wm.get(intake.name()).cloned();
            total += intake.remaining(cursor.as_deref())?;
        }
        Ok(total)
    }

    fn watermark_path(&self) -> PathBuf {
        self.config.index_dir.join("watermark.json")
    }

    /// Per-intake opaque cursors. Day-1 dev: there is no legacy format and
    /// upgrades rebuild the corpus; a cursor missing from the file simply
    /// means the source re-scans once.
    pub fn read_watermark(&self) -> Result<HashMap<String, String>> {
        let path = self.watermark_path();
        if !path.exists() {
            return Ok(HashMap::new());
        }
        let raw = fs::read_to_string(&path)?;
        let value: serde_json::Value = serde_json::from_str(&raw)?;
        let mut cursors = HashMap::new();
        if let Some(object) = value.as_object() {
            for (name, cursor) in object {
                if let serde_json::Value::String(s) = cursor {
                    cursors.insert(name.clone(), s.clone());
                }
            }
        }
        Ok(cursors)
    }

    fn write_watermark(&self, cursors: &HashMap<String, String>) -> Result<()> {
        let tmp = self.watermark_path().with_extension("json.tmp");
        let raw = serde_json::to_string_pretty(cursors)?;
        fs::write(&tmp, raw)?;
        fs::rename(&tmp, self.watermark_path())?;
        Ok(())
    }
}

fn doc_from_part(fields: &Fields, part: &crate::intake::PartRecord) -> tantivy::TantivyDocument {
    let created =
        tantivy::DateTime::from_timestamp_micros(part.time_created_ms.saturating_mul(1000));
    let mut doc = tantivy::TantivyDocument::default();
    doc.add_text(fields.part_id, &part.part_id);
    doc.add_text(fields.text, &part.text);
    doc.add_text(fields.session_title, &part.title);
    doc.add_text(fields.session_id, &part.session_id);
    doc.add_text(fields.directory, &part.directory);
    doc.add_text(fields.project, &part.project);
    doc.add_text(fields.part_type, &part.part_type);
    doc.add_text(fields.tool_name, &part.tool_name);
    doc.add_text(fields.role, &part.role);
    doc.add_text(fields.agent, &part.agent);
    doc.add_text(fields.model, &part.model);
    doc.add_text(fields.source, &part.source);
    doc.add_date(fields.time_created, created);
    doc
}

#[derive(Debug, Default, serde::Serialize)]
pub struct SyncReport {
    pub added: usize,
    pub skipped: usize,
    pub committed: bool,
    pub new_cursors: HashMap<String, String>,
}
