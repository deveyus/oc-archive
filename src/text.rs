use serde_json::Value as Json;

/// Guard against pathological single parts drowning the index.
const MAX_TEXT_BYTES: usize = 262_144;

/// Extract searchable content and tool name from a part's JSON payload.
/// Returns None for pure control parts that carry no content.
pub fn part_text(data: &Json) -> Option<(String, String)> {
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
            let tool = data.get("tool").and_then(Json::as_str).unwrap_or("").to_string();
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