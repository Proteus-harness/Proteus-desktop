//! Bounded display projection of the app-server protocol. No transcript cache.
use super::{Delta, DeltaKind, Event, Item, ItemKind, Model, Summary};
use serde_json::Value;
#[cfg(test)]
use serde_json::json;
use std::fmt::{self, Write as _};
use std::path::PathBuf;

pub(super) const MAX_TEXT: usize = 128 * 1024;
const TRUNCATED: &str = "\n[… показаны первые 128 КиБ]";

pub(super) fn text(value: &Value, key: &str) -> String {
    clipped(value.get(key).and_then(Value::as_str).unwrap_or_default())
}

pub(super) fn clipped(value: &str) -> String {
    if value.len() <= MAX_TEXT {
        return value.to_owned();
    }
    let end = value.floor_char_boundary(MAX_TEXT);
    let mut result = String::with_capacity(end + TRUNCATED.len());
    result.push_str(&value[..end]);
    result.push_str(TRUNCATED);
    result
}

fn joined(value: Option<&Value>) -> String {
    let Some(values) = value.and_then(Value::as_array) else {
        return String::new();
    };
    let mut result = String::new();
    let mut truncated = false;
    for value in values {
        let Some(chunk) = value
            .as_str()
            .or_else(|| value.get("text").and_then(Value::as_str))
        else {
            continue;
        };
        if !result.is_empty() {
            if result.len() == MAX_TEXT {
                truncated = true;
                break;
            }
            result.push('\n');
        }
        let left = MAX_TEXT - result.len();
        let end = chunk.floor_char_boundary(left.min(chunk.len()));
        result.push_str(&chunk[..end]);
        if end < chunk.len() {
            // Nothing after an omitted codepoint is part of this prefix.
            truncated = true;
            break;
        }
    }
    if truncated {
        result.reserve_exact(TRUNCATED.len());
        result.push_str(TRUNCATED);
    }
    result
}

/// Keep the same compact JSON prefix as `clipped(&value.to_string())`, but
/// stop the formatter as soon as the display limit is known to be exceeded.
fn json_preview(value: &Value) -> (String, bool) {
    struct Prefix(String);
    impl fmt::Write for Prefix {
        fn write_str(&mut self, chunk: &str) -> fmt::Result {
            let left = MAX_TEXT - self.0.len();
            if chunk.len() <= left {
                self.0.push_str(chunk);
                return Ok(());
            }
            self.0.push_str(&chunk[..chunk.floor_char_boundary(left)]);
            Err(fmt::Error)
        }
    }
    let mut prefix = Prefix(String::new());
    let truncated = write!(&mut prefix, "{value}").is_err();
    if truncated {
        prefix.0.reserve_exact(TRUNCATED.len());
        prefix.0.push_str(TRUNCATED);
    }
    (prefix.0, truncated)
}

/// Returned text is retained by the chat; discard spare formatter capacity.
fn json_text(value: &Value) -> String {
    let (mut text, _) = json_preview(value);
    text.shrink_to_fit();
    text
}

// Move already projected fields without serializing them again. Direct
// insertion also avoids a temporary sort buffer with the default BTreeMap.
fn display_object<const N: usize>(fields: [(&str, Value); N]) -> Value {
    let mut object = serde_json::Map::with_capacity(N);
    for (key, value) in fields {
        object.insert(key.into(), value);
    }
    Value::Object(object)
}

fn display_preview(value: &Value) -> Option<Value> {
    let (mut preview, truncated) = json_preview(value);
    truncated.then(|| {
        // Move only the visible prefix, not spare formatter capacity.
        preview.shrink_to_fit();
        display_object([
            ("preview", Value::String(preview)),
            ("truncated", Value::Bool(true)),
        ])
    })
}

fn display_json(value: &Value) -> Value {
    display_preview(value).unwrap_or_else(|| value.clone())
}

pub(super) fn take_display_json(value: &mut Value) -> Value {
    fn tighten(value: &mut Value) {
        match value {
            Value::String(text) => text.shrink_to_fit(),
            Value::Array(items) => {
                items.shrink_to_fit();
                items.iter_mut().for_each(tighten);
            }
            Value::Object(fields) => fields.values_mut().for_each(tighten),
            _ => {}
        }
    }

    // Check the existing display cap before taking ownership. When it fits,
    // release parser slack without rebuilding object nodes or copying strings.
    display_preview(value).unwrap_or_else(|| {
        let mut owned = std::mem::take(value);
        tighten(&mut owned);
        owned
    })
}

pub fn summary(value: &mut Value) -> Option<Summary> {
    // The caller owns the reply. Move its tight strings just as history
    // moves display text; keep the exact title cap and lineage fallback.
    let id = take_history_string(value.get_mut("id"))?;
    let title = if value
        .get("name")
        .and_then(Value::as_str)
        .is_some_and(|name| !name.is_empty())
    {
        take_text(value, "name")
    } else {
        take_text(value, "preview")
    };
    let cwd = PathBuf::from(take_history_string(value.get_mut("cwd")).unwrap_or_default());
    let parent_thread_id = take_history_string(value.get_mut("parentThreadId")).or_else(|| {
        take_history_string(value.pointer_mut("/source/subAgent/thread_spawn/parent_thread_id"))
    });
    Some(Summary {
        id,
        title,
        cwd,
        parent_thread_id,
        created_at: value
            .get("createdAt")
            .and_then(Value::as_i64)
            .unwrap_or_default(),
        updated_at: value
            .get("updatedAt")
            .and_then(Value::as_i64)
            .unwrap_or_default(),
        model: take_history_string(value.get_mut("model")),
        effort: take_history_string(value.get_mut("reasoningEffort")),
        active: value.pointer("/status/type").and_then(Value::as_str) == Some("active"),
    })
}

#[cfg(test)]
fn item(
    value: &Value,
    turn_id: impl Into<String>,
    completed: bool,
    timestamp_ms: Option<i64>,
) -> Option<Item> {
    let (id, name) = item_header(value)?;
    Some(Item {
        id: id.to_owned(),
        turn_id: turn_id.into(),
        kind: item_kind(value, name, None, None),
        status: value
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or(if completed { "completed" } else { "inProgress" })
            .to_owned(),
        timestamp_ms,
    })
}

/// These history fields already have the representation the UI needs. Move
/// tight, in-limit strings; other variants keep the shared clipping rules.
pub(super) fn history_item(
    mut value: Value,
    turn_id: impl Into<String>,
    timestamp_ms: Option<i64>,
) -> Option<Item> {
    owned_item(&mut value, turn_id, true, timestamp_ms)
}

fn owned_item(
    value: &mut Value,
    turn_id: impl Into<String>,
    completed: bool,
    timestamp_ms: Option<i64>,
) -> Option<Item> {
    let id = take_history_string(value.get_mut("id"))?;
    let status = take_history_string(value.get_mut("status"))
        .unwrap_or_else(|| (if completed { "completed" } else { "inProgress" }).into());
    let field = match value.get("type").and_then(Value::as_str) {
        Some("agentMessage" | "plan") => value.get_mut("text"),
        Some("commandExecution") => value.get_mut("aggregatedOutput"),
        Some("userMessage") => single_chunk(value.get_mut("content")),
        // Only the public summary is display text, never the reasoning payload.
        Some("reasoning") => single_chunk(value.get_mut("summary")),
        _ => None,
    };
    let primary_text = match field {
        Some(Value::String(text)) if text.len() <= MAX_TEXT && text.capacity() == text.len() => {
            Some(std::mem::take(text))
        }
        _ => None,
    };
    let input_field = match value.get("type")?.as_str()? {
        "fileChange" => Some("changes"),
        "mcpToolCall" | "dynamicToolCall" => Some("arguments"),
        "collabAgentToolCall" => Some("receiverThreadIds"),
        _ => None,
    };
    let primary_input = input_field
        .and_then(|key| value.get_mut(key))
        .map(take_display_json);
    let name = value.get("type")?.as_str()?;
    Some(Item {
        id,
        turn_id: turn_id.into(),
        kind: item_kind(value, name, primary_text, primary_input),
        status,
        timestamp_ms,
    })
}

/// Archive rows are owned. Keep exact opaque strings, but do not retain
/// unused parser capacity; borrowed notifications still use their own path.
pub(super) fn take_history_string(value: Option<&mut Value>) -> Option<String> {
    let Value::String(value) = value? else {
        return None;
    };
    Some(if value.capacity() == value.len() {
        std::mem::take(value)
    } else {
        value.clone()
    })
}

/// With one chunk there is nothing to join. Multi-part and non-text content
/// still go through the same borrowed projection used by live notifications.
fn single_chunk(value: Option<&mut Value>) -> Option<&mut Value> {
    let [chunk] = value?.as_array_mut()?.as_mut_slice() else {
        return None;
    };
    if chunk.is_string() {
        Some(chunk)
    } else {
        chunk.get_mut("text")
    }
}

pub(super) fn item_header(value: &Value) -> Option<(&str, &str)> {
    Some((value.get("id")?.as_str()?, value.get("type")?.as_str()?))
}

fn item_kind(
    value: &Value,
    name: &str,
    primary_text: Option<String>,
    primary_input: Option<Value>,
) -> ItemKind {
    match name {
        "userMessage" => ItemKind::User {
            text: primary_text.unwrap_or_else(|| joined(value.get("content"))),
        },
        "agentMessage" => ItemKind::Assistant {
            text: primary_text.unwrap_or_else(|| text(value, "text")),
        },
        "reasoning" => ItemKind::Reasoning {
            text: primary_text.unwrap_or_else(|| joined(value.get("summary"))),
        },
        "plan" => ItemKind::Plan {
            text: primary_text.unwrap_or_else(|| text(value, "text")),
        },
        "commandExecution" => ItemKind::Tool {
            name: "shell".into(),
            input: display_object([
                ("command", Value::String(text(value, "command"))),
                ("cwd", Value::String(text(value, "cwd"))),
                ("processId", value["processId"].clone()),
            ]),
            output: primary_text.unwrap_or_else(|| text(value, "aggregatedOutput")),
        },
        "fileChange" => ItemKind::Tool {
            name: "apply_patch".into(),
            input: primary_input.unwrap_or_else(|| display_json(&value["changes"])),
            output: String::new(),
        },
        "mcpToolCall" | "dynamicToolCall" => ItemKind::Tool {
            name: if name == "mcpToolCall" {
                format!("{} / {}", text(value, "server"), text(value, "tool"))
            } else {
                text(value, "tool")
            },
            input: primary_input.unwrap_or_else(|| display_json(&value["arguments"])),
            output: value
                .get("result")
                .or_else(|| value.get("contentItems"))
                .or_else(|| value.get("error"))
                .filter(|v| !v.is_null())
                .map(json_text)
                .unwrap_or_default(),
        },
        "collabAgentToolCall" => ItemKind::Tool {
            name: text(value, "tool"),
            input: display_object([
                ("prompt", Value::String(text(value, "prompt"))),
                (
                    "receiverThreadIds",
                    primary_input.unwrap_or_else(|| display_json(&value["receiverThreadIds"])),
                ),
            ]),
            output: json_text(&value["agentsStates"]),
        },
        "webSearch" => ItemKind::Tool {
            name: "web_search".into(),
            input: display_object([("query", Value::String(text(value, "query")))]),
            output: String::new(),
        },
        "functionCallOutput" => ItemKind::Tool {
            name: text(value, "name"),
            input: Value::Null,
            output: json_text(&value["output"]),
        },
        _ => ItemKind::Other {
            name: name.into(),
            text: value
                .get("text")
                .or_else(|| value.get("review"))
                .and_then(Value::as_str)
                .map(clipped)
                .unwrap_or_default(),
        },
    }
}

// The router owns the wire object. Move tight delta fields into the queue,
// retaining the same UTF-8 clipping and no spare capacity for oversized inputs.
fn take_text(params: &mut Value, key: &str) -> String {
    match params.get_mut(key) {
        Some(Value::String(value))
            if value.len() <= MAX_TEXT && value.capacity() == value.len() =>
        {
            std::mem::take(value)
        }
        Some(Value::String(value)) => clipped(value),
        _ => String::new(),
    }
}

pub(super) fn notification(method: &str, params: &mut Value) -> Option<Event> {
    let mut delta = |kind, separator: Option<&str>| {
        Event::Delta(Delta {
            kind,
            id: take_text(params, "itemId"),
            turn_id: take_text(params, "turnId"),
            text: separator.map_or_else(|| take_text(params, "delta"), str::to_owned),
        })
    };
    Some(match method {
        "item/started" | "item/completed" => {
            let completed = method == "item/completed";
            let timestamp_ms = params
                .get(if completed { "completedAtMs" } else { "startedAtMs" })
                .and_then(Value::as_i64);
            let turn_id = take_text(params, "turnId");
            Event::ItemUpsert(owned_item(
                params.get_mut("item")?,
                turn_id,
                completed,
                timestamp_ms,
            )?)
        }
        "item/agentMessage/delta" | "item/plan/delta" => delta(DeltaKind::Text, None),
        "item/reasoning/summaryTextDelta" => delta(DeltaKind::Reasoning, None),
        "item/reasoning/summaryPartAdded" => delta(DeltaKind::Reasoning, Some("\n")),
        "item/commandExecution/outputDelta" | "item/fileChange/outputDelta" => {
            delta(DeltaKind::ToolOutput, None)
        }
        "turn/started" => Event::TurnStarted {
            id: text(&params["turn"], "id"),
        },
        "turn/completed" => Event::TurnCompleted {
            id: text(&params["turn"], "id"),
            status: text(&params["turn"], "status"),
            error: params
                .pointer("/turn/error/message")
                .and_then(Value::as_str)
                .map(clipped),
        },
        "serverRequest/resolved" => Event::RequestResolved {
            id: params.get("requestId")?.clone(),
        },
        // `error` may describe an automatic retry (`willRetry: true`). Even a
        // non-retry notice is not the authoritative turn lifecycle boundary.
        // Only turn/completed settles a run and releases send/interrupt state.
        "error" => return None,
        _ => return None,
    })
}

pub(super) fn model(value: &mut Value) -> Option<Model> {
    // The wire ID is required for a catalog row, but turn/start uses `model`.
    value.get("id")?.as_str()?;
    Some(Model {
        model: take_text(value, "model"),
        title: take_text(value, "displayName"),
        default: value
            .get("isDefault")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        default_effort: take_text(value, "defaultReasoningEffort"),
        efforts: value
            .get_mut("supportedReasoningEfforts")
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
            .filter_map(|v| take_history_string(v.get_mut("reasoningEffort")))
            .collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn owned_catalog_rows_reuse_tight_text_and_keep_wire_projection() {
        let mut row = json!({
            "id":"opaque", "model":"model", "displayName":"Название",
            "isDefault":true, "defaultReasoningEffort":"high",
            "supportedReasoningEfforts":[{"reasoningEffort":"high"},null,{"reasoningEffort":"low"}],
        });
        let tight = |s: &str| -> Value { Value::String(s.to_owned()) };
        row["model"] = tight("execution-model");
        row["displayName"] = tight("Название");
        row["defaultReasoningEffort"] = tight("high");
        row["supportedReasoningEfforts"][0]["reasoningEffort"] = tight("high");
        let model_ptr = row["model"].as_str().unwrap().as_ptr();
        let name_ptr = row["displayName"].as_str().unwrap().as_ptr();
        let effort_ptr = row["defaultReasoningEffort"].as_str().unwrap().as_ptr();
        let choice_ptr = row["supportedReasoningEfforts"][0]["reasoningEffort"]
            .as_str()
            .unwrap()
            .as_ptr();
        let projection = model(&mut row).unwrap();
        assert_eq!(projection.model, "execution-model");
        assert_eq!(projection.title, "Название");
        assert!(projection.default);
        assert_eq!(projection.default_effort, "high");
        assert_eq!(projection.efforts, ["high", "low"]);
        assert_eq!(projection.model.as_ptr(), model_ptr);
        assert_eq!(projection.title.as_ptr(), name_ptr);
        assert_eq!(projection.default_effort.as_ptr(), effort_ptr);
        assert_eq!(projection.efforts[0].as_ptr(), choice_ptr);

        let long = format!("{}Я", "a".repeat(MAX_TEXT - 1));
        let expected = clipped(&long);
        let mut oversized = json!({"id":"opaque", "displayName":long,
            "supportedReasoningEfforts":[{"reasoningEffort":"future"}]});
        let projection = model(&mut oversized).unwrap();
        assert_eq!(projection.title, expected);
        assert!(projection.model.is_empty());
        assert!(!projection.default);
        assert_eq!(projection.efforts, ["future"]);
    }

    #[test]
    fn model_catalog_requires_wire_id_but_keeps_execution_name() {
        for mut invalid in [json!({}), json!({"id": null}), json!({"id": 7})] {
            assert!(model(&mut invalid).is_none());
        }
        let row = model(&mut json!({"id":"catalog-key", "model":"execution-name"})).unwrap();
        assert_eq!(row.model, "execution-name");
    }

    #[test]
    fn spawned_thread_uses_real_source_lineage_when_top_level_parent_is_absent() {
        let mut value = json!({"id":"child:opaque", "parentThreadId":null, "source":{"subAgent":{"thread_spawn":{
            "parent_thread_id":"parent:opaque", "depth":1, "agent_role":"worker"
        }}}});
        assert_eq!(
            summary(&mut value).unwrap().parent_thread_id.as_deref(),
            Some("parent:opaque")
        );
        assert_eq!(
            summary(&mut json!({"id":"main","source":"appServer"}))
                .unwrap()
                .parent_thread_id,
            None
        );
    }
    #[test]
    fn error_notice_is_nonterminal_even_when_no_retry_is_planned() {
        for will_retry in [true, false] {
            assert_eq!(
                notification(
                    "error",
                    &mut json!({"threadId":"thread", "turnId":"turn", "willRetry":will_retry,
                "error":{"message":"synthetic error", "codexErrorInfo":"streamDisconnected"}})
                ),
                None
            );
        }
    }
    #[test]
    fn interrupted_is_not_success_and_ids_remain_opaque() {
        assert_eq!(
            notification(
                "turn/completed",
                &mut json!({"threadId":"thread:external","turn":{"id":"opaque-turn","status":"interrupted"}})
            ),
            Some(Event::TurnCompleted {
                id: "opaque-turn".into(),
                status: "interrupted".into(),
                error: None
            })
        );
    }
    #[test]
    fn collaboration_projects_as_tool_without_losing_receivers() {
        let value = json!({"id":"collab","type":"collabAgentToolCall","tool":"spawnAgent","receiverThreadIds":["child:1"],"agentsStates":{"child:1":{"status":"running"}},"prompt":"job","status":"inProgress"});
        let item = item(&value, "turn", false, None).unwrap();
        match item.kind {
            ItemKind::Tool { name, input, .. } => {
                assert_eq!(name, "spawnAgent");
                assert_eq!(input["receiverThreadIds"][0], "child:1");
            }
            _ => panic!(),
        }
    }
    #[test]
    fn historical_reasoning_uses_summary_not_private_content() {
        let item = item(
            &json!({"id":"r","type":"reasoning","summary":["visible"],"content":["private"]}),
            "t",
            true,
            None,
        )
        .unwrap();
        assert_eq!(
            item.kind,
            ItemKind::Reasoning {
                text: "visible".into()
            }
        );
    }
    #[test]
    fn multipart_prompt_and_public_summary_display_the_exact_bounded_prefix() {
        let mut cases = Vec::new();
        let prefix = "x".repeat(MAX_TEXT - 4);
        cases.push((
            json!([prefix, {"text": "🦀tail"}, "later"]),
            clipped(&format!("{prefix}\n🦀tail\nlater")),
        ));
        let exact = "x".repeat(MAX_TEXT - 1);
        cases.push((json!([exact, {"text": ""}]), format!("{exact}\n")));
        let exact = "x".repeat(MAX_TEXT);
        cases.push((json!([exact, {"kind": "image"}]), exact.clone()));
        cases.push((
            json!([exact, {"kind": "image"}, {"text": "later"}]),
            clipped(&format!("{exact}\nlater")),
        ));
        for (chunks, expected) in cases {
            for (kind, field) in [("userMessage", "content"), ("reasoning", "summary")] {
                let mut value = json!({"id":"fixture", "type":kind});
                value[field] = chunks.clone();
                let live = item(&value, "turn", true, None).unwrap();
                let saved = history_item(value, "turn", None).unwrap();
                assert_eq!(live, saved);
                let text = match live.kind {
                    ItemKind::User { text } | ItemKind::Reasoning { text } => text,
                    _ => panic!("expected a public text row"),
                };
                // Avoid dumping a 128 KiB prompt on assertion failure.
                assert!(
                    text == expected,
                    "{kind}: prefix mismatch at the display boundary (len {}, expected {})",
                    text.len(),
                    expected.len(),
                );
            }
        }
    }

    #[test]
    fn bounded_json_matches_full_serialization_at_display_boundaries() {
        for value in [
            Value::Null,
            json!({"n": -123.5, "s": "quote\" tab\t newline\n", "v": [true, null]}),
            json!("x".repeat(MAX_TEXT - 3)), // one byte below, counting quotes
            json!("x".repeat(MAX_TEXT - 2)),
            json!("x".repeat(MAX_TEXT - 1)),
            json!(format!("{}🦀tail", "x".repeat(MAX_TEXT - 3))),
            json!(format!("{}\n", "x".repeat(MAX_TEXT - 2))),
            json!({"rows": vec![json!({"value": "я 🦀"}); MAX_TEXT / 8]}),
        ] {
            let full = value.to_string();
            let expected = clipped(&full);
            let truncated = full.len() > MAX_TEXT;
            assert_eq!(json_preview(&value), (expected.clone(), truncated));
            assert_eq!(json_text(&value), expected);
            assert_eq!(
                display_json(&value),
                if truncated {
                    json!({"preview": expected, "truncated": true})
                } else {
                    value
                }
            );
        }
    }

    #[test]
    fn upsert_keeps_the_same_bounded_turn_id_and_started_or_completed_stamp() {
        let turn = format!("{}🦀 tail", "a".repeat(MAX_TEXT - 2));
        let mut message = json!({
            "turnId": turn,
            "startedAtMs": 12,
            "completedAtMs": 34,
            "item": {"id": "synthetic", "type": "agentMessage", "text": "visible"}
        });
        let expected = format!("{}{}", "a".repeat(MAX_TEXT - 2), TRUNCATED);
        for (method, time, status) in [
            ("item/started", 12, "inProgress"),
            ("item/completed", 34, "completed"),
        ] {
            let Some(Event::ItemUpsert(item)) = notification(method, &mut message) else {
                panic!("expected projected item");
            };
            assert_eq!(item.turn_id, expected);
            assert_eq!(item.timestamp_ms, Some(time));
            assert_eq!(item.status, status);
        }
    }

    #[test]
    fn deltas_move_tight_strings_and_clip_without_retaining_spare_capacity() {
        let mut value = json!({"threadId":"a","turnId":"turn","itemId":"item","delta":"текст"});
        let original = value["delta"].as_str().unwrap().as_ptr();
        let Some(Event::Delta(delta)) = notification("item/agentMessage/delta", &mut value) else {
            panic!("missing delta");
        };
        assert_eq!(delta.text.as_ptr(), original);
        assert_eq!(value["threadId"], "a");
        let mut padded = String::with_capacity(MAX_TEXT);
        padded.push_str("small");
        value["delta"] = Value::String(padded);
        value["turnId"] = json!("я".repeat(MAX_TEXT));
        let Some(Event::Delta(delta)) =
            notification("item/commandExecution/outputDelta", &mut value)
        else {
            panic!("missing tool output");
        };
        assert_eq!(delta.turn_id, clipped(&"я".repeat(MAX_TEXT)));
        assert_eq!(delta.text, "small");
        assert_eq!(delta.text.capacity(), delta.text.len());
    }

    #[test]
    fn truncation_respects_utf8() {
        let s = "я".repeat(MAX_TEXT);
        let output = clipped(&s);
        assert!(output.len() < MAX_TEXT + 100);
    }
}

#[cfg(test)]
mod owned_shell_history_tests {
    use super::*;

    #[test]
    fn tight_command_output_keeps_its_wire_allocation_and_fields() {
        let mut raw = json!({
            "id": "opaque", "type": "commandExecution", "status": "running",
            "command": "fixture", "cwd": "/sample", "processId": 3,
            "aggregatedOutput": "a short saved result"
        });
        // Only a tight buffer can be reused by the retained view.
        raw["aggregatedOutput"] = Value::String("saved 🦀 output".into());
        let before = raw["aggregatedOutput"].as_str().unwrap().as_ptr();
        let expected = item(&raw, "turn", true, Some(17));
        let got = history_item(raw, "turn", Some(17));
        assert_eq!(got, expected);
        let ItemKind::Tool { output, .. } = got.unwrap().kind else {
            panic!("tool output expected");
        };
        assert_eq!(output.as_ptr(), before);
    }
}
