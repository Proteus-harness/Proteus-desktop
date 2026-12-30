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

mod breakdown;
mod peaks;
mod sample;
use peaks::{Reading, Readings, View};
use sample::{Group, Row, Snapshot};

const INTERVAL: Duration = Duration::from_secs(2);

struct Shared(WeakEntity<Tracker>);
impl Global for Shared {}

struct Tracker {
    readings: Readings,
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
                    let next = executor
                        .spawn(async {
                            sample::collect().map(|snapshot| Reading {
                                at: chrono::Local::now(),
                                snapshot,
                            })
                        })
                        .await;
                    if this
                        .update(cx, |tracker, cx| {
                            tracker.readings.record(next);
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
                readings: Readings::default(),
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
    view: View,
    expanded: Option<Group>,
    detail: Option<breakdown::Family>,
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
                view: View::Live,
                expanded: Some(Group::Module),
                detail: None,
            })
        })
        .read(cx)
        .clone()
}

impl Render for Meter {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tracker = self.tracker.read(cx);
        let label = match tracker.readings.get(View::Live) {
            Some(s) => meter_label(&s.snapshot),
            None if tracker.sampled => "ОЗУ —".to_owned(),
            None => "ОЗУ …".to_owned(),
        };
        let owner = cx.entity();
        let handle = owner.downgrade();
        Popover::new("memory-popover")
            .on_open_change(move |open, _, cx| {
                if !open {
                    _ = handle.update(cx, |this, cx| this.select(View::Live, cx));
                }
            })
            // A command can change the width of the title-bar label while the
            // menu is open. Keep the menu centered under the same point.
            .anchor(Anchor::TopCenter)
            .offset(px(5.))
            .trigger(
                kit::button("memory-button")
                    .quiet(cx)
                    .small()
                    .label(label)
                    .accessibility_label("Память Proteus по процессам")
                    .tip_text("Память Proteus + запущенные команды · показать процессы"),
            )
            .content(move |_, window, cx| {
                let panel = owner.read(cx).panel(owner.downgrade(), window, cx);
                motion::native_popup("memory-panel", panel, cx)
            })
    }
}

const GROUPS: [(Group, &str); 7] = [
    (Group::Desktop, "Desktop"),
    (Group::Core, "Core"),
    (Group::Module, "Модули"),
    (Group::Extension, "Расширения"),
    (Group::Subagent, "Субагенты"),
    (Group::Tool, "Другие процессы"),
    (Group::Command, "Команды"),
];

fn meter_label(s: &Snapshot) -> String {
    let mark = if s.partial { "≥" } else { "" };
    let mut label = format!("ОЗУ {mark}{}", size_label(s.proteus_kib(), false));
    if s.commands_kib != 0 {
        label.push_str(" + ");
        label.push_str(&size_label(s.commands_kib, s.commands_kib < 1024));
    }
    label
}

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
    fn select(&mut self, view: View, cx: &mut Context<Self>) {
        if self.view == view {
            return;
        }
        self.detail = None;
        self.view = view;
        self.expanded = Some(match view {
            View::Total => Group::Command,
            View::Live | View::Proteus => Group::Module,
        });
        cx.notify();
    }

    fn tabs(&self, owner: WeakEntity<Self>, cx: &App) -> Div {
        h_flex()
            .w_full()
            .gap_1()
            .px_2()
            .py_1()
            .flex_wrap()
            .children(
                [
                    (View::Live, "Сейчас", "Последний замер"),
                    (
                        View::Proteus,
                        "Пик Proteus",
                        "Максимум без команд из shell и терминала",
                    ),
                    (View::Total, "Общий пик", "Максимум вместе с командами"),
                ]
                .into_iter()
                .map(|(view, title, hint)| {
                    let owner = owner.clone();
                    kit::button(("memory-view", view as usize))
                        .quiet(cx)
                        .small()
                        .selected(self.view == view)
                        .label(title)
                        .accessibility_label(title)
                        .tip_text(hint)
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            _ = owner.update(cx, |this, cx| this.select(view, cx));
                        })
                }),
            )
    }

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
        let readings = &tracker.readings;
        let panel = kit::popup_surface(crate::ui::shared::PopupKind::Panel, cx).w(width);
        let panel = if readings.get(View::Total).is_some() {
            panel.child(self.tabs(owner.clone(), cx))
        } else {
            panel
        };
        let Some(reading) = readings.get(self.view) else {
            return panel.child(div().p_3().text_sm().child(if tracker.sampled {
                "Не удалось прочитать данные о памяти в /proc."
            } else {
                "Измеряю память…"
            }));
        };
        let s = &reading.snapshot;
        let live = self.view == View::Live;
        let mark = if s.partial { "≥" } else { "" };
        let summary = |title: &'static str, current, peak: Option<(u64, bool)>| {
            h_flex()
                .gap_2()
                .child(div().flex_1().font_semibold().child(title))
                .when_some(peak, |line, (peak, partial)| {
                    let mark = if partial { "≥" } else { "" };
                    line.child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(format!("Пик: {mark}{}", size_label(peak, true))),
                    )
                })
                .child(
                    div()
                        .font_semibold()
                        .child(format!("{mark}{}", size_label(current, true))),
                )
        };
        let peak = |view| {
            readings
                .get(view)
                .filter(|_| live)
                .map(|p| (view.total_kib(&p.snapshot), p.snapshot.partial))
        };
        let proteus_peak = peak(View::Proteus);
        let total_peak = peak(View::Total);
        let mut body = v_flex().w_full().px_2().pb_2().text_sm().child(
            v_flex()
                .px_2()
                .py_1()
                .gap_1()
                .child(summary("Proteus", s.proteus_kib(), proteus_peak))
                .when(
                    self.view == View::Total
                        || (live && (s.commands_kib != 0 || total_peak != proteus_peak)),
                    |body| body.child(summary("Всего", s.total_kib, total_peak)),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .text_xs()
                        .text_color(muted)
                        .child(format!("Swap: {}", size_label(self.view.swap_kib(s), true)))
                        .child(div().flex_1())
                        .child(reading.at.format("%d.%m · %H:%M:%S").to_string()),
                ),
        );
        let mut groups = GROUPS;
        if self.view == View::Total && s.commands_kib != 0 {
            groups.sort_by_key(|(group, _)| *group != Group::Command);
        }
        for (group, title) in groups {
            if !self.view.includes(group) {
                continue;
            }
            let mut rows: Vec<_> = s.rows.iter().filter(|r| r.group == group).collect();
            if rows.is_empty() {
                continue;
            }
            let total = rows.iter().map(|r| r.pss_kib).sum::<u64>();
            let share = (total as f32 / self.view.total_kib(s).max(1) as f32).min(1.);
            let open = self.expanded == Some(group);
            // One subagent may have many workers. Count owners even when
            // their own rollup was missing in a partial snapshot.
            let families = (group == Group::Subagent || (open && group == Group::Module))
                .then(|| breakdown::families(&rows));
            let count = match (&families, group) {
                (Some(agents), Group::Subagent) => agents.len(),
                _ => rows.len(),
            };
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
                        this.detail = None;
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
                                .child(div().text_xs().text_color(muted).child(count.to_string()))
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
            if !open {
                continue;
            }
            if let Some(families) = families {
                for family in families {
                    body = self.append_family(body, family, &owner, cx);
                }
            } else {
                rows.sort_unstable_by_key(|r| (std::cmp::Reverse(r.pss_kib), r.pid));
                body = body.children(rows.into_iter().map(|r| process_row(r, cx)));
            }
        }
        body = body.child(
            v_flex()
                .px_2()
                .pt_2()
                .pb_1()
                .gap_1()
                .text_xs()
                .text_color(muted)
                .when(s.partial, |foot| {
                    foot.child("Часть процессов недоступна. Показан минимум.")
                })
                .child(match self.view {
                    View::Live => {
                        "После «+» — команды из shell и терминала. В «Всего» они уже учтены."
                    }
                    View::Proteus => "Процессы на пике Proteus без команд из shell и терминала.",
                    View::Total => "Процессы на общем пике, включая команды из shell и терминала.",
                })
                .child("PSS · Общие страницы учтены пропорционально, swap — отдельно.")
                .child("Внешние серверы не учитываются. Обновление каждые 2 с."),
        );
        panel.child(kit::contain_scroll(
            div()
                .id(("memory-scroll", self.view as usize))
                .max_h((height - prefs::scaled(40.).to_pixels(window.rem_size())).max(px(0.)))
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
        .child(div().flex_1().min_w_0().child(crate::ui::fade::faded(
            breakdown::display_name(row).to_owned(),
        )))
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
    use super::{Snapshot, meter_label, size_label};

    #[test]
    fn commands_are_separate_from_the_main_readout() {
        let mut snapshot = Snapshot {
            total_kib: 768 * 1024,
            commands_kib: 0,
            swap_kib: 100,
            partial: false,
            rows: vec![],
        };
        assert_eq!(meter_label(&snapshot), "ОЗУ 768 МиБ");
        snapshot.commands_kib = 1536 * 1024;
        snapshot.total_kib += snapshot.commands_kib;
        assert_eq!(meter_label(&snapshot), "ОЗУ 768 МиБ + 1,50 ГиБ");
        snapshot.partial = true;
        snapshot.total_kib = 1032;
        snapshot.commands_kib = 8;
        assert_eq!(meter_label(&snapshot), "ОЗУ ≥1 МиБ + 8 КиБ");
    }

    #[test]
    fn memory_labels_are_binary_and_keep_small_processes_visible() {
        assert_eq!(size_label(286 * 1024 + 520, false), "287 МиБ");
        assert_eq!(size_label(1024 + 512, true), "1,5 МиБ");
        assert_eq!(size_label(16, true), "16 КиБ");
        assert_eq!(size_label(1_310_720, false), "1,25 ГиБ");
    }
}
