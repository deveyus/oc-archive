use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Result;
use serde_json::Value as Json;

use crate::api::SourceStatus;

use super::{Intake, Outcome, PartRecord};

/// Guard against a single pathological part drowning a session.
const MAX_TEXT_BYTES: usize = 262_144;

const SOURCE: &str = "pi";

/// One cursor slot per journal file: the byte offset already consumed.
/// Journals are append-only, so a single monotonic byte position per file is
/// the whole cursor. There are no rewrites in this format.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
struct CursorState {
    files: HashMap<String, u64>,
}

/// Session-level context stamped onto every part. A journal carries at most
/// one session line; the title falls back to the first user message. pi
/// never synthesizes titles, so this intake does not either.
#[derive(Debug, Clone, Default)]
struct SessionCtx {
    id: String,
    cwd: String,
    title: String,
}

/// pi stores each conversation as an append-only JSONL journal under
/// <journal_dir>/<cwd-slug>/<ISO-uuid>.jsonl. One event per line. Message
/// lines carry a nested `message` object; tool outputs arrive as separate
/// message roles (toolResult, bashExecution) rather than inline blocks.
/// There are no step borders and no reasoning parts in this format.
pub struct PiIntake {
    files: Vec<PathBuf>,
}

impl PiIntake {
    /// Discover every *.jsonl journal under the pi sessions directory.
    /// A missing or empty directory yields an empty intake, not an error.
    pub fn new(journal_dir: &Path) -> Result<PiIntake> {
        let mut files = Vec::new();
        if let Ok(entries) = fs::read_dir(journal_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.is_dir() {
                    continue;
                }
                if let Ok(inner) = fs::read_dir(&path) {
                    for f in inner.flatten() {
                        let fpath = f.path();
                        if fpath.extension().and_then(|e| e.to_str()) == Some("jsonl") {
                            files.push(fpath);
                        }
                    }
                }
            }
        }
        files.sort();
        Ok(PiIntake { files })
    }

    fn decode_cursor(cursor: Option<&str>) -> Result<CursorState> {
        let Some(raw) = cursor else {
            return Ok(CursorState::default());
        };
        if raw.trim().is_empty() {
            return Ok(CursorState::default());
        }
        Ok(serde_json::from_str(raw)?)
    }

    fn encode_cursor(state: &CursorState) -> String {
        serde_json::to_string(state).unwrap_or_else(|_| "{}".to_string())
    }

    /// Read a journal's raw bytes. A missing file reads empty so a file
    /// deleted between passes cannot wedge the cursor.
    fn journal_bytes(&self, path: &Path) -> Vec<u8> {
        fs::read(path).unwrap_or_default()
    }
}

/// A complete newline-terminated line with its byte range.
struct Line<'a> {
    start: usize,
    end: usize,
    text: &'a str,
}

/// Split raw journal bytes into complete lines with byte offsets. Pi appends
/// a line at a time, so a trailing line without a newline is a partial write
/// and is excluded to keep the cursor off uncommitted bytes.
fn split_lines(raw: &[u8]) -> Vec<Line<'_>> {
    let s = std::str::from_utf8(raw).unwrap_or("");
    let bytes = s.as_bytes();
    let mut out = Vec::new();
    let mut start = 0usize;
    for end in 0..bytes.len() {
        if bytes[end] == b'\n' {
            let text = &s[start..end];
            if !text.trim().is_empty() {
                out.push(Line {
                    start,
                    end: end + 1,
                    text,
                });
            }
            start = end + 1;
        }
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LineKind {
    Session,
    Message,
    Compaction,
    ModelChange,
    Control,
}

fn line_kind(js: &Json) -> LineKind {
    match js.get("type").and_then(Json::as_str) {
        Some("session") => LineKind::Session,
        Some("message") => LineKind::Message,
        Some("compaction") => LineKind::Compaction,
        Some("model_change") => LineKind::ModelChange,
        _ => LineKind::Control,
    }
}

/// Resolve session identity from the journal's session line, which pi writes
/// as the first line.
fn session_ctx(lines: &[Line<'_>]) -> SessionCtx {
    let mut ctx = SessionCtx::default();
    for line in lines {
        let Ok(js) = serde_json::from_str::<Json>(line.text) else {
            continue;
        };
        if line_kind(&js) == LineKind::Session {
            ctx.id = js
                .get("id")
                .and_then(Json::as_str)
                .unwrap_or_default()
                .to_string();
            ctx.cwd = js
                .get("cwd")
                .and_then(Json::as_str)
                .unwrap_or_default()
                .to_string();
            return ctx;
        }
    }
    ctx
}

/// Title = first user text in the whole journal, so it stays stable no matter
/// where the byte cursor sits.
fn title_from(lines: &[Line<'_>]) -> String {
    for line in lines {
        let Ok(js) = serde_json::from_str::<Json>(line.text) else {
            continue;
        };
        if line_kind(&js) != LineKind::Message {
            continue;
        }
        let Some(msg) = js.get("message") else {
            continue;
        };
        if msg.get("role").and_then(Json::as_str) == Some("user") {
            let t = text_blocks(msg);
            if !t.trim().is_empty() {
                return truncate(&t);
            }
        }
    }
    String::new()
}

/// Convert one journal line into records. Control lines and excluded parts
/// become Skip outcomes; message lines carry zero or more parts.
fn line_to_outcomes(js: &Json, ctx: &SessionCtx, line_start: usize) -> Vec<Outcome> {
    let time_ms = msg_time_ms(js, line_kind(js));
    match line_kind(js) {
        LineKind::Session | LineKind::Control => vec![Outcome::Skip],
        LineKind::ModelChange => {
            let model = js.get("modelId").and_then(Json::as_str).unwrap_or_default();
            if model.is_empty() {
                return vec![Outcome::Skip];
            }
            let rec = base_record(ctx, line_start, 0);
            let mut rec = rec;
            rec.part_type = "event".to_string();
            rec.text = format!("model changed to {model}");
            rec.time_created_ms = time_ms;
            rec.time_updated_ms = time_ms;
            vec![Outcome::Index(Box::new(rec))]
        }
        LineKind::Compaction => {
            let summary = js.get("summary").and_then(Json::as_str).unwrap_or_default();
            if summary.trim().is_empty() {
                return vec![Outcome::Skip];
            }
            let mut rec = base_record(ctx, line_start, 0);
            rec.part_type = "compaction".to_string();
            rec.text = truncate(summary);
            rec.time_created_ms = time_ms;
            rec.time_updated_ms = time_ms;
            vec![Outcome::Index(Box::new(rec))]
        }
        LineKind::Message => message_outcomes(js, ctx, line_start),
    }
}

fn msg_time_ms(js: &Json, kind: LineKind) -> i64 {
    // Message lines carry epoch ms directly; control-ish lines carry ISO.
    if kind == LineKind::Message {
        if let Some(ts) = js.pointer("/message/timestamp").and_then(Json::as_i64) {
            return ts;
        }
    }
    iso_to_ms(js.get("timestamp").and_then(Json::as_str)).unwrap_or_default()
}

fn message_outcomes(js: &Json, ctx: &SessionCtx, line_start: usize) -> Vec<Outcome> {
    let Some(msg) = js.get("message") else {
        return vec![Outcome::Skip];
    };
    if msg.get("excludeFromContext").and_then(Json::as_bool) == Some(true) {
        return vec![Outcome::Skip];
    }
    let role = msg.get("role").and_then(Json::as_str).unwrap_or_default();
    let model = msg
        .get("model")
        .and_then(Json::as_str)
        .unwrap_or_default()
        .to_string();
    let time_ms = msg
        .get("timestamp")
        .and_then(Json::as_i64)
        .unwrap_or_default();

    let mut outcomes = Vec::new();
    // Part ids are pi:<session>:<line-start>:<block>, stable across passes
    // because byte offsets never move in an append-only journal.
    let mut block = 0usize;
    let mut push = |outcomes: &mut Vec<Outcome>, text: &str, part_type: &str, tool_name: &str| {
        let mut rec = base_record(ctx, line_start, block);
        block += 1;
        rec.role = role.to_string();
        rec.model = model.clone();
        rec.part_type = part_type.to_string();
        rec.tool_name = tool_name.to_string();
        rec.text = text.to_string();
        rec.time_created_ms = time_ms;
        rec.time_updated_ms = time_ms;
        outcomes.push(Outcome::Index(Box::new(rec)));
    };

    match role {
        "user" => {
            let text = text_blocks(msg);
            if text.trim().is_empty() {
                return vec![Outcome::Skip];
            }
            push(&mut outcomes, &truncate(&text), "text", "");
        }
        "assistant" => {
            let Some(blocks) = msg.get("content").and_then(Json::as_array) else {
                return vec![Outcome::Skip];
            };
            for block in blocks {
                let Some(btype) = block.get("type").and_then(Json::as_str) else {
                    continue;
                };
                match btype {
                    "text" => {
                        if let Some(t) = block.get("text").and_then(Json::as_str) {
                            if !t.trim().is_empty() {
                                push(&mut outcomes, &truncate(t), "text", "");
                            }
                        }
                    }
                    "toolCall" => {
                        let name = block.get("name").and_then(Json::as_str).unwrap_or_default();
                        let text = match block.get("arguments") {
                            Some(Json::String(s)) => s.clone(),
                            Some(other) => other.to_string(),
                            None => String::new(),
                        };
                        if !text.trim().is_empty() {
                            push(&mut outcomes, &truncate(&text), "tool", name);
                        }
                    }
                    _ => {}
                }
            }
        }
        "toolResult" => {
            let tool = msg
                .get("toolName")
                .and_then(Json::as_str)
                .unwrap_or_default();
            let text = text_blocks(msg);
            if text.trim().is_empty() && tool.is_empty() {
                return vec![Outcome::Skip];
            }
            push(&mut outcomes, &truncate(&text), "tool", tool);
        }
        "bashExecution" => {
            let command = msg
                .get("command")
                .and_then(Json::as_str)
                .unwrap_or_default();
            let output = msg.get("output").and_then(Json::as_str).unwrap_or_default();
            let exit = msg
                .get("exitCode")
                .and_then(Json::as_i64)
                .unwrap_or_default();
            let text = format!("$ {command}\n{output}");
            let mut text = truncate(&text);
            if msg.get("cancelled").and_then(Json::as_bool) == Some(true) {
                text.push_str("\n[cancelled]");
            }
            text.push_str(&format!("\n[exit {exit}]"));
            push(&mut outcomes, &text, "tool", "bash");
        }
        _ => return vec![Outcome::Skip],
    }
    if outcomes.is_empty() {
        vec![Outcome::Skip]
    } else {
        outcomes
    }
}

/// Base part carrying session identity; source is always pi.
fn base_record(ctx: &SessionCtx, line_start: usize, block: usize) -> PartRecord {
    PartRecord {
        part_id: format!("pi:{}:{}:{}", ctx.id, line_start, block),
        session_id: ctx.id.clone(),
        time_created_ms: 0,
        time_updated_ms: 0,
        part_type: "text".to_string(),
        text: String::new(),
        tool_name: String::new(),
        title: ctx.title.clone(),
        directory: ctx.cwd.clone(),
        project: String::new(),
        role: String::new(),
        agent: String::new(),
        model: String::new(),
        source: SOURCE.to_string(),
    }
}

/// Concatenate every text block in a message object.
fn text_blocks(msg: &Json) -> String {
    let Some(blocks) = msg.get("content").and_then(Json::as_array) else {
        return String::new();
    };
    let mut out = String::new();
    for block in blocks {
        if block.get("type").and_then(Json::as_str) == Some("text") {
            if let Some(t) = block.get("text").and_then(Json::as_str) {
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str(t);
            }
        }
    }
    out
}

fn truncate(s: &str) -> String {
    if s.len() <= MAX_TEXT_BYTES {
        return s.to_string();
    }
    let cut = s.floor_char_boundary(MAX_TEXT_BYTES);
    let mut out = s[..cut].to_string();
    out.push_str("\n[... truncated]");
    out
}

/// Parse pi's ISO-8601 timestamps ("2026-06-22T21:05:35.268Z", fractional
/// seconds of any width, always Z) to epoch ms. Hand-rolled to avoid a date
/// dependency for a single fixed format.
fn iso_to_ms(iso: Option<&str>) -> Option<i64> {
    let iso = iso?;
    let body = iso.strip_suffix('Z')?;
    let (datetime, fraction) = match body.split_once('.') {
        Some((dt, frac)) => {
            let frac = frac.chars().take(3).collect::<String>();
            let frac = format!("{:0<3}", frac);
            (dt, frac.parse::<i64>().ok()?)
        }
        None => (body, 0i64),
    };
    let (date, time) = datetime.split_once('T')?;
    let mut parts = date.split('-');
    let year = parts.next()?.parse::<i64>().ok()?;
    let month = parts.next()?.parse::<i64>().ok()?;
    let day = parts.next()?.parse::<i64>().ok()?;
    let mut parts = time.split(':');
    let hour = parts.next()?.parse::<i64>().ok()?;
    let min = parts.next()?.parse::<i64>().ok()?;
    let sec = parts.next()?.parse::<i64>().ok()?;
    let days = days_from_civil(year, month, day)?;
    let secs = days * 86_400 + hour * 3600 + min * 60 + sec;
    Some(secs * 1000 + fraction)
}

/// Days since 1970-01-01 for a proleptic Gregorian date. Returns None for
/// out-of-range months so malformed lines degrade to zero rather than panic.
fn days_from_civil(y: i64, m: i64, d: i64) -> Option<i64> {
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + doe - 719_468)
}

fn path_string(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

impl Intake for PiIntake {
    fn name(&self) -> &'static str {
        SOURCE
    }

    fn rows_since(&self, cursor: Option<&str>) -> Result<(Vec<Outcome>, String)> {
        let state = Self::decode_cursor(cursor)?;
        let mut next = CursorState::default();
        let mut outcomes = Vec::new();
        for path in &self.files {
            let key = path_string(path);
            let since = state.files.get(&key).copied().unwrap_or(0);
            let raw = self.journal_bytes(path);
            let lines = split_lines(&raw);
            let ctx = session_ctx(&lines);
            let mut ctx = ctx;
            ctx.title = title_from(&lines);
            for line in &lines {
                if (line.start as u64) < since {
                    continue;
                }
                let Ok(js) = serde_json::from_str::<Json>(line.text) else {
                    // Unparseable complete line: consumer advances past it.
                    continue;
                };
                outcomes.extend(line_to_outcomes(&js, &ctx, line.start));
            }
            // Cursor advances to the last complete line, never past a partial
            // trailing write that split_lines already dropped.
            let consumed = lines
                .iter()
                .map(|l| l.end)
                .filter(|e| (*e as u64) > since)
                .max()
                .unwrap_or(since as usize) as u64;
            next.files.insert(key, consumed);
        }
        Ok((outcomes, Self::encode_cursor(&next)))
    }

    fn full_scan(&self) -> Result<Vec<Outcome>> {
        let mut outcomes = Vec::new();
        for path in &self.files {
            let raw = self.journal_bytes(path);
            let lines = split_lines(&raw);
            let mut ctx = session_ctx(&lines);
            ctx.title = title_from(&lines);
            for line in &lines {
                let Ok(js) = serde_json::from_str::<Json>(line.text) else {
                    continue;
                };
                outcomes.extend(line_to_outcomes(&js, &ctx, line.start));
            }
        }
        Ok(outcomes)
    }

    fn end_cursor(&self) -> Result<String> {
        let mut state = CursorState::default();
        for path in &self.files {
            let len = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
            state.files.insert(path_string(path), len);
        }
        Ok(Self::encode_cursor(&state))
    }

    fn remaining(&self, cursor: Option<&str>) -> Result<i64> {
        let state = Self::decode_cursor(cursor)?;
        let mut total = 0i64;
        for path in &self.files {
            let since = state.files.get(&path_string(path)).copied().unwrap_or(0);
            for line in split_lines(&self.journal_bytes(path)) {
                if (line.start as u64) >= since {
                    total += 1;
                }
            }
        }
        Ok(total)
    }

    fn describe_cursor(&self, cursor: Option<&str>) -> Result<Vec<SourceStatus>> {
        let state = Self::decode_cursor(cursor)?;
        Ok(self
            .files
            .iter()
            .map(|path| {
                let key = path_string(path);
                let bytes = state.files.get(&key).copied().unwrap_or(0);
                let watermark_ms = fs::metadata(path)
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_millis() as i64)
                    .unwrap_or(0);
                SourceStatus {
                    db: key,
                    watermark_ms,
                    // pi cursors have no rowid; bytes consumed is the analog.
                    watermark_rowid: bytes as i64,
                }
            })
            .collect())
    }
}
