use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::Result;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

use crate::api::SourceStatus;

use super::{Intake, Outcome, PartRecord};

/// Dual-cursor watermark semantics, unchanged from the pre-segmentation
/// engine: new parts are tracked by insertion rowid (immune to clock skew)
/// and rewritten parts by their update stamp.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
struct Wm {
    rowid: i64,
    time: i64,
}

#[derive(Debug, Serialize, Deserialize)]
struct CursorState {
    db: String,
    #[serde(flatten)]
    wm: Wm,
}

/// One DB is one sequential part stream with its own cursor slot.
pub struct OpencodeIntake {
    dbs: Vec<PathBuf>,
}

impl OpencodeIntake {
    /// Discover every *.db file in the opencode data directory.
    pub fn new(data_dir: &Path) -> Result<OpencodeIntake> {
        let mut dbs = Vec::new();
        for entry in std::fs::read_dir(data_dir)?.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("db") {
                dbs.push(path);
            }
        }
        dbs.sort();
        Ok(OpencodeIntake { dbs })
    }

    fn decode_cursor(cursor: Option<&str>) -> Result<HashMap<String, Wm>> {
        let Some(raw) = cursor else {
            return Ok(HashMap::new());
        };
        let states: Vec<CursorState> = serde_json::from_str(raw)?;
        Ok(states.into_iter().map(|s| (s.db, s.wm)).collect())
    }

    fn encode_cursor(cursors: &HashMap<String, Wm>) -> String {
        let mut states: Vec<CursorState> = cursors
            .iter()
            .map(|(db, wm)| CursorState {
                db: db.clone(),
                wm: *wm,
            })
            .collect();
        states.sort_by(|a, b| a.db.cmp(&b.db));
        serde_json::to_string(&states).unwrap_or_default()
    }

    fn part_to_record(row: &RawPart) -> Option<PartRecord> {
        let (text, tool_name) = part_text(&row.data)?;
        if row.part_type == "step-start" || row.part_type == "step-finish" {
            return None;
        }
        Some(PartRecord {
            part_id: row.part_id.clone(),
            session_id: row.session_id.clone(),
            time_created_ms: row.time_created,
            time_updated_ms: row.time_updated,
            part_type: row.part_type.clone(),
            text,
            tool_name,
            title: row.title.clone(),
            directory: row.directory.clone(),
            project: row.project.clone(),
            role: row.role.clone(),
            agent: row.agent.clone(),
            model: row.model.clone(),
            source: "opencode".to_string(),
        })
    }
}

impl Intake for OpencodeIntake {
    fn name(&self) -> &'static str {
        "opencode"
    }

    fn rows_since(&self, cursor: Option<&str>) -> Result<(Vec<Outcome>, String)> {
        let mut cursors = Self::decode_cursor(cursor)?;
        let mut outcomes = Vec::new();
        for db in self.dbs.iter().filter(|p| p.exists()) {
            let since = cursors.get(&db_path_key(db)).copied().unwrap_or_default();
            let conn = open_db(db)?;
            let rows = part_rows(&conn, &since)?;
            let mut new = since;
            for row in &rows {
                new.rowid = new.rowid.max(row.rowid);
                new.time = new.time.max(row.time_updated);
                match Self::part_to_record(row) {
                    Some(record) => outcomes.push(Outcome::Index(Box::new(record))),
                    None => outcomes.push(Outcome::Skip),
                }
            }
            cursors.insert(db_path_key(db), new);
        }
        Ok((outcomes, Self::encode_cursor(&cursors)))
    }

    fn full_scan(&self) -> Result<Vec<Outcome>> {
        let mut outcomes = Vec::new();
        for db in self.dbs.iter().filter(|p| p.exists()) {
            let conn = open_db(db)?;
            let rows = part_rows(&conn, &Wm::default())?;
            for row in &rows {
                match Self::part_to_record(row) {
                    Some(record) => outcomes.push(Outcome::Index(Box::new(record))),
                    None => outcomes.push(Outcome::Skip),
                }
            }
        }
        Ok(outcomes)
    }

    fn end_cursor(&self) -> Result<String> {
        let mut cursors = HashMap::new();
        for db in self.dbs.iter().filter(|p| p.exists()) {
            let conn = open_db(db)?;
            let (rowid, time): (i64, i64) = conn.query_row(
                "SELECT COALESCE(MAX(rowid), 0), COALESCE(MAX(time_updated), 0) FROM part",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            cursors.insert(db_path_key(db), Wm { rowid, time });
        }
        Ok(Self::encode_cursor(&cursors))
    }

    fn remaining(&self, cursor: Option<&str>) -> Result<i64> {
        let cursors = Self::decode_cursor(cursor)?;
        let mut total = 0i64;
        for db in self.dbs.iter().filter(|p| p.exists()) {
            let since = cursors.get(&db_path_key(db)).copied().unwrap_or_default();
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

    fn describe_cursor(&self, cursor: Option<&str>) -> Result<Vec<SourceStatus>> {
        let cursors = Self::decode_cursor(cursor)?;
        Ok(self
            .dbs
            .iter()
            .filter(|p| p.exists())
            .map(|db| {
                let wm = cursors.get(&db_path_key(db)).copied().unwrap_or_default();
                SourceStatus {
                    db: db_path_key(db),
                    watermark_ms: wm.time,
                    watermark_rowid: wm.rowid,
                }
            })
            .collect())
    }
}

struct RawPart {
    rowid: i64,
    part_id: String,
    session_id: String,
    time_created: i64,
    time_updated: i64,
    part_type: String,
    data: Json,
    title: String,
    directory: String,
    project: String,
    role: String,
    agent: String,
    model: String,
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

/// Guard against pathological single parts drowning the index.
const MAX_TEXT_BYTES: usize = 262_144;

/// Extract searchable content and tool name from a part's JSON payload.
/// Returns None for pure control parts that carry no content. Same contract
/// as the module-level extractor this code was moved from.
fn part_text(data: &Json) -> Option<(String, String)> {
    let kind = data.get("type").and_then(Json::as_str).unwrap_or("");
    match kind {
        "text" | "reasoning" => {
            let s = data
                .get("text")
                .and_then(Json::as_str)
                .map(|s| s.to_string())
                .unwrap_or_default();
            Some((s, String::new()))
        }
        "tool" => {
            let tool = data
                .get("tool")
                .and_then(Json::as_str)
                .unwrap_or("")
                .to_string();
            let mut content = String::new();
            if let Some(input) = data.pointer("/state/input") {
                match input {
                    Json::String(s) => content.push_str(&format!("input: {}\n", s)),
                    Json::Object(_) => {
                        if let Some(q) = input.get("query").and_then(Json::as_str) {
                            content.push_str(&format!("{} {}\n", tool, q));
                        } else {
                            content.push_str(&format!(
                                "input: {}\n",
                                serde_json::to_string(input).unwrap_or_default()
                            ));
                        }
                    }
                    other => {
                        content.push_str(&format!(
                            "input: {}\n",
                            serde_json::to_string(other).unwrap_or_default()
                        ));
                    }
                }
            }
            if let Some(output) = data.pointer("/state/output").and_then(Json::as_str) {
                content.push_str(output);
            }
            Some((content, tool))
        }
        "patch" => {
            let files = data
                .get("files")
                .and_then(Json::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Json::as_str)
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default();
            let content = if files.is_empty() {
                serde_json::to_string(data).unwrap_or_default()
            } else {
                format!("patched files:\n{}", files)
            };
            Some((content, String::new()))
        }
        "agent" => {
            let name = data.get("name").and_then(Json::as_str).unwrap_or("");
            Some((name.to_string(), String::new()))
        }
        "compaction" => Some((
            serde_json::to_string(data).unwrap_or_else(|_| kind.to_string()),
            String::new(),
        )),
        _ => Some((
            serde_json::to_string(data).unwrap_or_else(|_| kind.to_string()),
            String::new(),
        )),
    }
    .map(|(mut text, tool)| {
        if text.len() > MAX_TEXT_BYTES {
            text.truncate(MAX_TEXT_BYTES);
            text.push_str("\n[... truncated]");
        }
        (text, tool)
    })
}
