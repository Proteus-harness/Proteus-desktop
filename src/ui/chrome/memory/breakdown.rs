//! Summarize one reading only. Keep the exact PIDs in the snapshot so a peak
//! can be expanded even when none of the processes are still alive.
use std::{cmp::Reverse, collections::BTreeMap};

use super::{
    App, Div, ElementId, Group, Meter, Row, WeakEntity, kit, motion, process_row, size_label,
};
use gpui_kit::{component::*, prelude::FluentBuilder as _, *};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Family {
    Module(String),
    Agent(u32),
}

pub(super) struct Breakdown<'a> {
    key: Family,
    pub(super) total: u64,
    pub(super) rows: Vec<&'a Row>,
}

pub(super) fn families<'a>(rows: &[&'a Row]) -> Vec<Breakdown<'a>> {
    let mut groups = BTreeMap::<Family, Vec<&Row>>::new();
    for &row in rows {
        let key = match row.agent_pid {
            Some(pid) => Family::Agent(pid),
            None => Family::Module(row.name.clone()),
        };
        groups.entry(key).or_default().push(row);
    }
    let mut families: Vec<_> = groups
        .into_iter()
        .map(|(key, mut rows)| {
            rows.sort_unstable_by_key(|row| (Reverse(row.pss_kib), row.pid));
            let total = rows.iter().map(|row| row.pss_kib).sum();
            Breakdown { key, total, rows }
        })
        .collect();
    // Stable ties use the family name or agent PID, not procfs traversal order.
    families.sort_by_key(|family| Reverse(family.total));
    families
}

pub(super) fn display_name(row: &Row) -> &str {
    if row.agent_pid == Some(row.pid) {
        return "Core";
    }
    if matches!(row.group, Group::Module | Group::Subagent)
        && let Some(id) = row
            .name
            .strip_prefix("proteus-")
            .and_then(|n| n.strip_suffix("-module"))
    {
        return id;
    }
    &row.name
}

impl Meter {
    pub(super) fn append_family(
        &self,
        body: Div,
        family: Breakdown,
        owner: &WeakEntity<Self>,
        cx: &App,
    ) -> Div {
        let Breakdown { key, total, rows } = family;
        if rows.len() == 1 && matches!(key, Family::Module(_)) {
            return body.child(process_row(rows[0], cx));
        }
        let (id, label) = match &key {
            Family::Module(name) => (
                format!("memory-module-{name}"),
                display_name(rows[0]).to_owned(),
            ),
            Family::Agent(pid) => (
                format!("memory-agent-{pid}"),
                format!("Субагент · PID {pid}"),
            ),
        };
        let expanded = self.detail.as_ref() == Some(&key);
        let muted = cx.theme().muted_foreground;
        let owner = owner.clone();
        let arrow = ElementId::Name(format!("{id}-arrow").into());
        let header = kit::disclosure_header(
            ElementId::Name(id.into()),
            kit::DisclosureDensity::Compact,
            cx,
        )
        .pl_3()
        .text_xs()
        .gap_1()
        .child(motion::chevron(arrow, expanded, muted, cx))
        .child(
            div()
                .min_w_0()
                .flex_1()
                .child(crate::ui::fade::faded(label)),
        )
        .child(div().text_color(muted).child(format!("×{}", rows.len())))
        .child(size_label(total, true))
        .on_click(move |_, _, cx| {
            cx.stop_propagation();
            _ = owner.update(cx, |this, cx| {
                this.detail = (this.detail.as_ref() != Some(&key)).then(|| key.clone());
                cx.notify();
            });
        });
        body.child(header).when(expanded, |body| {
            body.child(
                v_flex()
                    .pl_3()
                    .children(rows.into_iter().map(|row| process_row(row, cx))),
            )
        })
    }
}
