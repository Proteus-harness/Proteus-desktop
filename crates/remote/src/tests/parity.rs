//! Synthetic root transcript for the localhost Android interop test.
use super::*;

pub(super) fn cursor() -> HistoryCursor {
    HistoryCursor {
        watch: Uuid::from_u128(15),
        epoch: Uuid::from_u128(16),
        before: 300,
        text_end: None,
    }
}

fn tool(id: String, status: &str, layout: ToolLayout) -> Message {
    Message {
        id,
        role: Role::Tool,
        text: format!("shell · {status}"),
        tool_name: Some("shell".into()),
        tool_status: Some(status.into()),
        tool_span: None,
        tool_layout: Some(layout),
        streaming: false,
        outside_context: false,
        prefix: None,
        child: None,
        timestamp_ms: None,
        turn: None,
    }
}

// No intervening user or assistant row: only the footer on step:299
// prevents this live detail owner from joining the archived calls.
pub(super) fn live_tool() -> Message {
    let mut row = tool(
        "row-5".into(),
        "done",
        ToolLayout {
            watch: Some(cursor().watch),
            ..Default::default()
        },
    );
    row.tool_span = Some(300..301);
    row
}

pub(super) fn history(chat: &str, at: HistoryCursor) -> Result<HistoryPage, Error> {
    let before = at.before;
    let expected = HistoryCursor { before, ..cursor() };
    if chat != CHAT || !matches!(before, 300 | 200 | 100) || at != expected {
        return Err(Error::Stale);
    }
    let start = before - 100;
    // Desktop's mobile row_page projects each saved page independently.
    // Do not pre-stitch the three chains on behalf of the reader.
    let layout = ToolLayout {
        chain: Some(format!("section:{start}")),
        ..Default::default()
    };
    let messages = (start..before)
        .map(|i| {
            let status = match i {
                42 => "failed",
                142 => "interrupted",
                _ => "done",
            };
            let mut row = tool(format!("step:{i}"), status, layout.clone());
            row.tool_span = Some(i..i + 1);
            if i == 200 {
                row.outside_context = true;
                row.child = Some(ChildLink {
                    watch: at.watch,
                    id: Uuid::from_u128(17),
                    title: "Субагент".into(),
                });
            }
            if i == 299 {
                row.turn = Some(TurnInfo {
                    model: "Atlas".into(),
                    input_tokens: Some(900),
                    cached_input_tokens: None,
                    output_tokens: Some(321),
                    tps: None,
                });
            }
            row
        })
        .collect();
    Ok(HistoryPage {
        messages,
        older: (start > 0).then_some(HistoryCursor {
            before: start,
            ..at
        }),
        clipped: false,
    })
}
