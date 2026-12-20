//! The readout lives only in windows with the meter enabled. Share one
//! background scan across those windows, never sample during layout or paint.
use std::time::Duration;

use gpui_kit::base::Popover;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::ui::kit::ButtonLabel as _;
use crate::ui::tip::Tip as _;
use crate::ui::{kit, motion, prefs};

mod sample;
use sample::{Group, Row, Snapshot};

const INTERVAL: Duration = Duration::from_secs(2);

struct Shared(WeakEntity<Tracker>);
impl Global for Shared {}

struct Tracker {
    current: Option<Snapshot>,
    peak_kib: u64,
    sampled: bool,
    _task: Task<()>,
}

impl Tracker {
    fn shared(cx: &mut App) -> Entity<Self> {
        if let Some(tracker) = cx.try_global::<Shared>().and_then(|s| s.0.upgrade()) {
            return tracker;
        }
        let tracker = cx.new(|cx: &mut Context<Self>| {
            let executor = cx.background_executor().clone();
            let task = cx.spawn(async move |this, cx| {
                loop {
                    let next = executor.spawn(async { sample::collect() }).await;
                    if this
                        .update(cx, |tracker, cx| {
                            if let Some(snapshot) = &next {
                                tracker.peak_kib = tracker.peak_kib.max(snapshot.total_kib);
                            }
                            tracker.current = next;
                            tracker.sampled = true;
                            cx.notify();
                        })
                        .is_err()
                    {
                        break;
                    }
                    executor.timer(INTERVAL).await;
                }
            });
            Self {
                current: None,
                peak_kib: 0,
                sampled: false,
                _task: task,
            }
        });
        cx.set_global(Shared(tracker.downgrade()));
        tracker
    }
}

struct Meter {
    tracker: Entity<Tracker>,
    _subscription: Subscription,
    expanded: Option<Group>,
}

pub(super) fn readout(window: &mut Window, cx: &mut App) -> impl IntoElement + use<> {
    // The title bar retains a handle, not a notification subscription to the
    // measurements. An update should redraw this small view, not the workspace.
    window
        .use_keyed_state("memory-readout", cx, |_, cx| {
            let tracker = Tracker::shared(cx);
            cx.new(|cx| Meter {
                _subscription: cx.observe(&tracker, |_, _, cx| cx.notify()),
                tracker,
                expanded: Some(Group::Module),
            })
        })
        .read(cx)
        .clone()
}

impl Render for Meter {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tracker = self.tracker.read(cx);
        let label = match &tracker.current {
            Some(s) => format!(
                "ОЗУ {}{}",
                if s.partial { "≥" } else { "" },
                size_label(s.total_kib, false)
            ),
            None if tracker.sampled => "ОЗУ —".to_owned(),
            None => "ОЗУ …".to_owned(),
        };
        let owner = cx.entity();
        Popover::new("memory-popover")
            .anchor(Anchor::TopRight)
            .offset(px(5.))
            .trigger(
                kit::button("memory-button")
                    .quiet(cx)
                    .small()
                    .label(label)
                    .accessibility_label("Память Proteus по процессам")
                    .tip_text("Память Proteus · показать процессы"),
            )
            .content(move |_, window, cx| owner.read(cx).panel(owner.downgrade(), window, cx))
    }
}

const GROUPS: [(Group, &str); 6] = [
    (Group::Desktop, "Desktop"),
    (Group::Core, "Core"),
    (Group::Module, "Модули"),
    (Group::Extension, "Расширения"),
    (Group::Subagent, "Ядра субагентов"),
    (Group::Tool, "Другие процессы"),
];

fn size_label(kib: u64, detailed: bool) -> String {
    let mib = kib as f64 / 1024.;
    if mib >= 1024. {
        format!("{:.2} ГиБ", mib / 1024.).replace('.', ",")
    } else if detailed && kib < 1024 {
        format!("{kib} КиБ")
    } else if detailed {
        format!("{mib:.1} МиБ").replace('.', ",")
    } else {
        format!("{mib:.0} МиБ")
    }
}

impl Meter {
    fn panel(&self, owner: WeakEntity<Self>, window: &Window, cx: &App) -> Div {
        let tracker = self.tracker.read(cx);
        let width = prefs::scaled(396.)
            .to_pixels(window.rem_size())
            .min((window.viewport_size().width - px(16.)).max(px(0.)));
        let height = prefs::scaled(460.).to_pixels(window.rem_size()).min(
            (window.viewport_size().height
                - prefs::scaled(super::BAR_HEIGHT + 22.).to_pixels(window.rem_size()))
            .max(px(0.)),
        );
        let muted = cx.theme().muted_foreground;
        let mut body = v_flex().w_full().p_2().text_sm();
        let panel = kit::popup_surface(cx).w(width);
        let Some(s) = &tracker.current else {
            return panel.child(body.p_3().child(if tracker.sampled {
                "Не удалось прочитать данные о памяти в /proc."
            } else {
                "Измеряю память…"
            }));
        };
        body = body.child(
            v_flex()
                .px_2()
                .py_2()
                .gap_1()
                .child(
                    h_flex()
                        .justify_between()
                        .font_semibold()
                        .child("Память Proteus")
                        .child(size_label(s.total_kib, true)),
                )
                .child(
                    h_flex()
                        .justify_between()
                        .text_xs()
                        .text_color(muted)
                        .child(format!("Пик: {}", size_label(tracker.peak_kib, true)))
                        .child(format!("Swap: {}", size_label(s.swap_kib, true))),
                ),
        );
        for (group, title) in GROUPS {
            let mut rows: Vec<_> = s.rows.iter().filter(|r| r.group == group).collect();
            if rows.is_empty() {
                continue;
            }
            let total = rows.iter().map(|r| r.pss_kib).sum::<u64>();
            let share = (total as f32 / s.total_kib.max(1) as f32).min(1.);
            let open = self.expanded == Some(group);
            let handle = owner.clone();
            body = body.child(
                kit::disclosure_header(
                    ("memory-section", group as usize),
                    kit::DisclosureDensity::Compact,
                    cx,
                )
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    let _ = handle.update(cx, |this, cx| {
                        this.expanded = (this.expanded != Some(group)).then_some(group);
                        cx.notify();
                    });
                })
                .child(motion::chevron(
                    ("memory-arrow", group as usize),
                    open,
                    muted,
                    cx,
                ))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_1()
                        .child(
                            h_flex()
                                .w_full()
                                .gap_2()
                                .child(title)
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(muted)
                                        .child(rows.len().to_string()),
                                )
                                .child(div().flex_1())
                                .child(size_label(total, true)),
                        )
                        .child(
                            div()
                                .w_full()
                                .h(px(3.))
                                .rounded_full()
                                .bg(cx.theme().border)
                                .child(
                                    div()
                                        .h_full()
                                        .w(relative(share))
                                        .rounded_full()
                                        .bg(cx.theme().link),
                                ),
                        ),
                ),
            );
            if open {
                rows.sort_unstable_by_key(|r| (std::cmp::Reverse(r.pss_kib), r.pid));
                body = body.children(rows.into_iter().map(|r| process_row(r, cx)));
            }
        }
        body = body.child(v_flex().px_2().pt_2().pb_1().gap_1().text_xs().text_color(muted)
            .when(s.partial, |foot| foot.child("Часть процессов недоступна. Показан минимум."))
            .child("PSS · Desktop и его дочерние процессы. Общие страницы учтены пропорционально, swap — отдельно.")
            .child("Внешние серверы не учитываются. Обновление каждые 2 с."));
        panel.child(kit::contain_scroll(
            div()
                .id("memory-scroll")
                .max_h(height)
                .overflow_y_scroll()
                .child(body),
        ))
    }
}

fn process_row(row: &Row, cx: &App) -> impl IntoElement + use<> {
    let muted = cx.theme().muted_foreground;
    h_flex()
        .id(("memory-pid", row.pid as usize))
        .w_full()
        .pl_7()
        .pr_2()
        .py_1()
        .gap_2()
        .text_xs()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(crate::ui::fade::faded(row.name.clone())),
        )
        .child(div().text_color(muted).child(format!("PID {}", row.pid)))
        .child(size_label(row.pss_kib, true))
        .tip_text(format!(
            "{} · PID {} · Swap: {}",
            row.name,
            row.pid,
            size_label(row.swap_kib, true)
        ))
}

#[cfg(test)]
mod tests {
    use super::size_label;

    #[test]
    fn memory_labels_are_binary_and_keep_small_processes_visible() {
        assert_eq!(size_label(286 * 1024 + 520, false), "287 МиБ");
        assert_eq!(size_label(1024 + 512, true), "1,5 МиБ");
        assert_eq!(size_label(16, true), "16 КиБ");
        assert_eq!(size_label(1_310_720, false), "1,25 ГиБ");
    }
}
