use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::transcript::{Entry, Role};
use crate::ui::{fade::faded, prefs};

const MAX_DEPTH: usize = 4;
const MAX_LOOKBACK: usize = 512;

fn lineage(entries: &[Entry], index: usize) -> (usize, Option<&str>) {
    let floor = index.saturating_sub(MAX_LOOKBACK);
    let mut current = index;
    let mut depth = 0;
    let mut name = None;
    while depth < MAX_DEPTH {
        let Some(parent) = entries[current]
            .tool
            .as_ref()
            .and_then(|tool| tool.parent_call_id.as_deref())
        else {
            break;
        };
        depth += 1;
        let Some((row, tool)) = (floor..current)
            .rev()
            .take_while(|&row| entries[row].role != Role::User)
            .filter_map(|row| entries[row].tool.as_deref().map(|tool| (row, tool)))
            .find(|(_, tool)| tool.call_id == parent)
        else {
            break;
        };
        if depth == 1 {
            name = Some(tool.name.as_str());
        }
        current = row;
    }
    (depth, name)
}

/// Preserve chronological order even when child calls from parallel parents
/// interleave. The rail shows depth; the label disambiguates the direct owner.
pub(in crate::ui::chat) fn row(
    entries: &[Entry],
    index: usize,
    body: AnyElement,
    cx: &App,
) -> AnyElement {
    let (depth, parent) = lineage(entries, index);
    if depth == 0 {
        return body;
    }
    let theme = cx.theme();
    div()
        .w_full()
        .min_w_0()
        .pl(prefs::scaled(12. * depth as f32))
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .items_start()
                .border_l_1()
                .border_color(theme.chat_secondary_foreground.opacity(0.45))
                .pl_2()
                .gap_2()
                .child(div().min_w_0().flex_1().child(body))
                .when_some(parent, |row, name| {
                    row.child(
                        div()
                            .max_w(prefs::scaled(112.))
                            .min_w_0()
                            .text_sm()
                            .text_color(theme.chat_secondary_foreground)
                            .child(faded(format!("↳ {name}"))),
                    )
                }),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcript::Transcript;
    use proteus_contracts::domain::{Event, ToolCall};

    #[::core::prelude::v1::test]
    fn nesting_follows_explicit_ids_across_interleaved_calls_and_partial_pages() {
        let mut transcript = Transcript::default();
        let thread = uuid::Uuid::nil();
        for (id, parent) in [
            ("code_mode", None),
            ("parallel", None),
            ("child", Some("code_mode")),
            ("sibling", Some("parallel")),
            ("grandchild", Some("child")),
        ] {
            transcript.apply_runtime_owned(
                thread,
                Event::ToolCallRequested {
                    call: ToolCall::new(id, id, serde_json::json!({})),
                    parent_call_id: parent.map(str::to_owned),
                },
            );
        }
        let rows = transcript.entries();
        assert_eq!(lineage(rows, 1), (0, None));
        assert_eq!(lineage(rows, 2), (1, Some("code_mode")));
        assert_eq!(lineage(rows, 3), (1, Some("parallel")));
        assert_eq!(lineage(rows, 4), (2, Some("child")));
        assert_eq!(lineage(&rows[1..], 1), (1, None));
    }
}
