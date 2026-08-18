use std::ops::Bound;
use std::time::Instant;

use anyhow::Result;
use tantivy::collector::{Count, TopDocs};
use tantivy::query::{AllQuery, BooleanQuery, Occur, Query, QueryParser, RangeQuery, TermQuery};
use tantivy::schema::{Field, IndexRecordOption, Term, Value};
use tantivy::snippet::SnippetGenerator;
use tantivy::{DateTime, DocAddress, IndexReader, Order, TantivyDocument};

use crate::api::{PartHit, SearchQuery, SearchResult, SessionDetail, SessionItem, SessionList};
use crate::engine::Archive;

const MAX_SNIPPET_CHARS: usize = 240;

/// Recency decay, mirroring the Qdrant fork's exp_decay boost.
/// decay(dt) = exp(-dt / lambda); lambda chosen for a 90-day half-life.
const RECENCY_HALF_LIFE_MS: f64 = 90.0 * 86_400_000.0 / std::f64::consts::LN_2;
/// Scales how much recency can lift a score: fresh docs reach (1 + WEIGHT).
const RECENCY_WEIGHT: f64 = 1.0;

/// Recency factor in [0, 1]. Missing timestamps get 0 (no boost); future
/// timestamps saturate to 1.
fn recency_factor(time_created_ms: Option<i64>) -> f64 {
    let Some(created) = time_created_ms else {
        return 0.0;
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    if now <= created {
        return 1.0;
    }
    (-((now - created) as f64) / RECENCY_HALF_LIFE_MS).exp()
}

/// Final score when recency blending is on: bm25 * (1 + weight * decay).
fn blend_score(bm25: f32, time_created_ms: Option<i64>) -> f32 {
    bm25 * (1.0 + RECENCY_WEIGHT * recency_factor(time_created_ms)) as f32
}

fn add_term_filter(
    clauses: &mut Vec<(Occur, Box<dyn Query>)>,
    field: Field,
    value: &Option<String>,
) {
    if let Some(v) = value.as_ref().filter(|v| !v.is_empty()) {
        let term = Term::from_field_text(field, v);
        clauses.push((
            Occur::Must,
            Box::new(TermQuery::new(term, IndexRecordOption::Basic)),
        ));
    }
}

fn build_query(archive: &Archive, q: &SearchQuery) -> Result<Box<dyn Query>> {
    let mut clauses: Vec<(Occur, Box<dyn Query>)> = Vec::new();

    let text_query: Box<dyn Query> = if q.q.trim().is_empty() {
        Box::new(AllQuery)
    } else {
        let mut parser = QueryParser::for_index(
            &archive.index,
            vec![archive.fields.text, archive.fields.session_title],
        );
        parser.set_field_boost(archive.fields.session_title, 3.0);
        parser.set_field_boost(archive.fields.directory, 0.5);
        parser.parse_query(&q.q)?
    };
    clauses.push((Occur::Must, text_query));

    add_term_filter(&mut clauses, archive.fields.part_type, &q.part_type);
    add_term_filter(&mut clauses, archive.fields.role, &q.role);
    add_term_filter(&mut clauses, archive.fields.agent, &q.agent);
    add_term_filter(&mut clauses, archive.fields.tool_name, &q.tool_name);
    add_term_filter(&mut clauses, archive.fields.session_id, &q.session_id);
    add_term_filter(&mut clauses, archive.fields.directory, &q.directory);
    add_term_filter(&mut clauses, archive.fields.source, &q.source);

    if q.date_from.is_some() || q.date_to.is_some() {
        let lower = match q.date_from {
            Some(ms) => Bound::Included(date_term(archive, ms)),
            None => Bound::Unbounded,
        };
        let upper = match q.date_to {
            Some(ms) => Bound::Included(date_term(archive, ms)),
            None => Bound::Unbounded,
        };
        clauses.push((Occur::Must, Box::new(RangeQuery::new(lower, upper))));
    }

    Ok(Box::new(BooleanQuery::new(clauses)))
}

fn date_term(archive: &Archive, epoch_ms: i64) -> Term {
    let dt = DateTime::from_timestamp_millis(epoch_ms);
    Term::from_field_date_for_search(archive.fields.time_created, dt)
}

fn doc_to_hit(
    archive: &Archive,
    doc: &TantivyDocument,
    score: f32,
    text_highlight: Option<&SnippetGenerator>,
) -> PartHit {
    let get = |field: Field| -> String {
        doc.get_first(field)
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string()
    };
    let time_created_ms = doc
        .get_first(archive.fields.time_created)
        .and_then(|v| v.as_datetime())
        .map(|d| d.into_timestamp_millis());
    let text = get(archive.fields.text);
    let snippet = match text_highlight {
        Some(gen) => gen.snippet_from_doc(doc).to_html(),
        None => text.chars().take(MAX_SNIPPET_CHARS).collect(),
    };
    PartHit {
        score,
        part_id: get(archive.fields.part_id),
        session_id: get(archive.fields.session_id),
        session_title: get(archive.fields.session_title),
        part_type: get(archive.fields.part_type),
        tool_name: get(archive.fields.tool_name),
        role: get(archive.fields.role),
        agent: get(archive.fields.agent),
        source: get(archive.fields.source),
        directory: get(archive.fields.directory),
        time_created_ms,
        snippet,
        text,
    }
}

pub fn search(archive: &Archive, reader: &IndexReader, q: &SearchQuery) -> Result<SearchResult> {
    let started = Instant::now();
    let searcher = reader.searcher();
    let query = build_query(archive, q)?;
    let limit = q.limit.unwrap_or(20).min(200) as usize;
    let offset = q.offset.unwrap_or(0) as usize;
    let total = searcher.search(&*query, &Count)?;
    let top = TopDocs::with_limit(limit)
        .and_offset(offset)
        .order_by_score();
    let top_docs = searcher.search(&*query, &top)?;
    let snippet_gen = SnippetGenerator::create(&searcher, &*query, archive.fields.text)?;
    let mut hits = Vec::with_capacity(top_docs.len());
    for (score, addr) in top_docs {
        let doc = searcher.doc::<TantivyDocument>(addr)?;
        let mut hit = doc_to_hit(archive, &doc, score, Some(&snippet_gen));
        if q.recency {
            hit.score = blend_score(hit.score, hit.time_created_ms);
        }
        hits.push(hit);
    }
    hits.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    Ok(SearchResult {
        query: q.q.clone(),
        total,
        took_ms: started.elapsed().as_millis() as u64,
        hits,
    })
}

/// Fetch a single part by its id, with a best-effort score of 1.0.
pub fn get_part(archive: &Archive, reader: &IndexReader, part_id: &str) -> Result<Option<PartHit>> {
    let searcher = reader.searcher();
    let term = Term::from_field_text(archive.fields.part_id, part_id);
    let query = TermQuery::new(term, IndexRecordOption::Basic);
    let top = TopDocs::with_limit(1).order_by_score();
    let mut docs = searcher.search(&query, &top)?;
    match docs.pop() {
        Some((_, addr)) => {
            let doc = searcher.doc::<TantivyDocument>(addr)?;
            Ok(Some(doc_to_hit(archive, &doc, 1.0, None)))
        }
        None => Ok(None),
    }
}

fn scan_all(reader: &IndexReader) -> Result<Vec<(DocAddress, TantivyDocument)>> {
    let searcher = reader.searcher();
    let mut out = Vec::with_capacity(searcher.num_docs() as usize);
    for (ordinal, segment_reader) in searcher.segment_readers().iter().enumerate() {
        for doc_id in segment_reader.doc_ids_alive() {
            let addr = DocAddress::new(ordinal as u32, doc_id);
            let doc = searcher.doc::<TantivyDocument>(addr)?;
            out.push((addr, doc));
        }
    }
    Ok(out)
}

/// Full session detail in chronological order, newest first.
pub fn session_detail(
    archive: &Archive,
    reader: &IndexReader,
    session_id: &str,
    limit: usize,
) -> Result<Option<SessionDetail>> {
    let searcher = reader.searcher();
    let term = Term::from_field_text(archive.fields.session_id, session_id);
    let query = TermQuery::new(term, IndexRecordOption::Basic);
    let schema = archive.index.schema();
    let time_field = schema.get_field_name(archive.fields.time_created);
    let top = TopDocs::with_limit(limit)
        .order_by_fast_field::<tantivy::DateTime>(time_field, Order::Desc);
    let docs = searcher.search(&query, &top)?;
    let mut parts = Vec::with_capacity(docs.len());
    let mut compactions = 0;
    for (_, addr) in docs {
        let doc = searcher.doc::<TantivyDocument>(addr)?;
        if doc
            .get_first(archive.fields.part_type)
            .and_then(|v| v.as_str())
            == Some("compaction")
        {
            compactions += 1;
        }
        parts.push(doc_to_hit(archive, &doc, 0.0, None));
    }
    if parts.is_empty() {
        return Ok(None);
    }
    Ok(Some(SessionDetail {
        session_id: parts[0].session_id.clone(),
        title: parts[0].session_title.clone(),
        directory: parts[0].directory.clone(),
        project: String::new(),
        docs: parts.len(),
        compactions,
        parts,
    }))
}

/// Aggregate a fresh session index by scanning every stored document.
pub fn list_sessions(
    archive: &Archive,
    reader: &IndexReader,
    limit: usize,
    offset: usize,
) -> Result<SessionList> {
    let mut by_session: std::collections::HashMap<String, SessionItem> =
        std::collections::HashMap::new();
    for (_, doc) in scan_all(reader)? {
        let get = |field: Field| -> String {
            doc.get_first(field)
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string()
        };
        let id = get(archive.fields.session_id);
        if id.is_empty() {
            continue;
        }
        let ts = doc
            .get_first(archive.fields.time_created)
            .and_then(|v| v.as_datetime())
            .map(|d| d.into_timestamp_millis());
        let item = by_session.entry(id.clone()).or_insert_with(|| SessionItem {
            session_id: id.clone(),
            title: get(archive.fields.session_title),
            directory: get(archive.fields.directory),
            project: get(archive.fields.project),
            source: get(archive.fields.source),
            docs: 0,
            compactions: 0,
            first_ms: None,
            last_ms: None,
        });
        item.docs += 1;
        if get(archive.fields.part_type) == "compaction" {
            item.compactions += 1;
        }
        if let Some(ts) = ts {
            item.first_ms = Some(item.first_ms.map_or(ts, |f: i64| f.min(ts)));
            item.last_ms = Some(item.last_ms.map_or(ts, |l: i64| l.max(ts)));
        }
    }
    let mut sessions: Vec<SessionItem> = by_session.into_values().collect();
    sessions.sort_by_key(|b| std::cmp::Reverse(b.last_ms));
    let total = sessions.len();
    let page = sessions.into_iter().skip(offset).take(limit).collect();
    Ok(SessionList {
        total,
        sessions: page,
    })
}

pub fn status(archive: &Archive, reader: &IndexReader) -> Result<crate::api::Status> {
    let searcher = reader.searcher();
    let mut index_bytes = 0u64;
    for entry in std::fs::read_dir(&archive.config.index_dir)? {
        let entry = entry?;
        if entry.path().is_file() {
            index_bytes += entry.metadata()?.len();
        }
    }
    let wm = archive.read_watermark()?;
    let mut sources = Vec::new();
    for intake in &archive.intakes {
        let cursor = wm.get(intake.name()).map(|c| c.as_str());
        sources.extend(intake.describe_cursor(cursor)?);
    }
    Ok(crate::api::Status {
        docs: searcher.num_docs() as usize,
        index_bytes,
        sources,
    })
}
