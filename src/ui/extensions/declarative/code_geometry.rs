// Адаптировано из Zed: crates/markdown/src/markdown.rs (reserved scrollbar
// track) and crates/editor/src/split_editor_view.rs (text/track bounds).
//! Width and overflow presentation for readonly fences. The editor keeps its
//! own scroll system; these decorations never register a pointer hitbox.
use gpui_kit::base::{
    ScrollbarAxis, ScrollbarHandle as _,
    input::{EditorScrollbarContext, EditorScrollbarRenderer},
};
use gpui_kit::component::{ActiveTheme as _, input::EditorState, scroll::Scrollbar};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::sync::Arc;

pub(super) enum Width {
    Editor(Entity<EditorState>, bool),
    Source(SharedString),
    SharedSource(Arc<SharedString>),
    Preview(f32),
}

impl Width {
    pub(super) fn measure(&self, id: &ElementId, window: &mut Window, cx: &mut App) -> Pixels {
        let font = Font {
            family: cx.theme().mono_font_family.clone(),
            ..Font::default()
        };
        let size = cx.theme().mono_font_size;
        let cap = window.viewport_size().width;
        match self {
            Self::Preview(width) => crate::ui::prefs::scaled(*width).to_pixels(window.rem_size()),
            Self::Editor(state, numbered) => {
                // xsmall Editor has 4 px input insets on both sides; numbered
                // fences add the same 6 px inset as their rendered Editor.
                let insets = embedded_editor_insets(*numbered, window);
                let unwrapped = state
                    .read(cx)
                    .unwrapped_content_width(font, size, cap, window);
                #[cfg(debug_assertions)]
                trace_geometry(|| {
                    serde_json::json!({
                        "kind":"width", "editor":format!("{:?}",state.entity_id()),
                        "family":cx.theme().mono_font_family.as_ref(),
                        "font_size":f32::from(size),
                        "inherited_font":format!("{:?}",window.text_style().font()),
                        "rem_size":f32::from(window.rem_size()), "numbered":numbered,
                        "unwrapped":f32::from(unwrapped), "insets":f32::from(insets),
                        "natural_width":f32::from(unwrapped+insets), "cap":f32::from(cap),
                    })
                });
                unwrapped + insets
            }
            Self::Source(source) => {
                measure_source(id, source, None, font, size, cap, window, cx)
            }
            Self::SharedSource(owner) => {
                measure_source(id, owner, Some(owner), font, size, cap, window, cx)
            }
        }
    }
}

fn measure_source(
    id: &ElementId,
    source: &SharedString,
    preview_owner: Option<&Arc<SharedString>>,
    font: Font,
    size: Pixels,
    cap: Pixels,
    window: &mut Window,
    cx: &mut App,
) -> Pixels {
    let cache = window.use_keyed_state((id.clone(), "source-width"), cx, |_, _| {
        SourceWidth::default()
    });
    cache.update(cx, |cache, _| {
        cache.measure(source, preview_owner, font, size, cap, window)
    })
}

/// Match each authored input padding after GPUI's pre-layout pixel snapping.
/// Adding fractional paddings first can leave a natural-fit editor narrower
/// than its text and create a spurious subpixel horizontal scroll range.
pub(super) fn embedded_editor_insets(numbered: bool, window: &Window) -> Pixels {
    let padding = gpui_kit::component::Size::XSmall.input_px();
    window.pixel_snap(padding) * 2.
        + if numbered {
            window.pixel_snap(rems(0.375).to_pixels(window.rem_size()))
        } else {
            px(0.)
        }
}

/// The fallback shares its source and remembers only the measured prefix and its maximum width.
#[derive(Default)]
struct SourceWidth {
    source: SharedString,
    // Keep the outer owner only as long as this keyed width state already
    // keeps the same text. Normal/closed sources release it.
    preview_owner: Option<Arc<SharedString>>,
    font: Font,
    size: Pixels,
    scanned: usize,
    width: Pixels,
}

impl SourceWidth {
    fn measure(
        &mut self,
        source: &SharedString,
        preview_owner: Option<&Arc<SharedString>>,
        font: Font,
        size: Pixels,
        cap: Pixels,
        window: &mut Window,
    ) -> Pixels {
        if self.source != *source || self.font != font || self.size != size {
            *self = Self {
                source: source.clone(),
                preview_owner: preview_owner.cloned(),
                font,
                size,
                scanned: 0,
                width: px(0.),
            };
        } else {
            // Equal clipped text can have a new owner. Keep its allocation
            // without resetting the prefix measured for this viewport.
            if preview_owner.is_some() && self.source.as_ptr() != source.as_ptr() {
                self.source = source.clone();
            }
            self.preview_owner = preview_owner.cloned();
        }
        let font = &self.font;
        let size = self.size;
        advance_source_width(source.as_ref(), &mut self.scanned, &mut self.width, cap, |line| {
            // Match the plain SelectableText shaper used by this fallback.
            let line = SharedString::from(line);
            let run = TextRun {
                len: line.len(),
                font: font.clone(),
                color: black(),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            window.text_system().shape_line(line, size, &[run], None).width()
        })
    }
}

/// Continue a previously measured prefix when the viewport gets wider.
fn advance_source_width(
    source: &str,
    scanned: &mut usize,
    width: &mut Pixels,
    cap: Pixels,
    mut measure: impl FnMut(&str) -> Pixels,
) -> Pixels {
    if *scanned == source.len() || (*scanned != 0 && cap <= *width) {
        return (*width).min(cap);
    }
    for raw in source[*scanned..].split_inclusive('\n') {
        let line = raw.strip_suffix('\n').unwrap_or(raw).trim_end_matches('\r');
        *width = (*width).max(measure(line));
        *scanned += raw.len();
        if *width >= cap {
            break;
        }
    }
    (*width).min(cap)
}

fn hidden_edges(width: Pixels, content: Pixels, offset: Pixels) -> (bool, bool) {
    let max = (content - width).max(px(0.));
    (
        max > px(1.) && offset < px(-1.),
        max > px(1.) && offset > px(1.) - max,
    )
}

fn fade(leading: bool, color: Hsla) -> Div {
    let (from, to) = if leading {
        (color, color.opacity(0.))
    } else {
        (color.opacity(0.), color)
    };
    div()
        .absolute()
        .top_0()
        .bottom_0()
        .w(rems(1.))
        .when(leading, |this| this.left_0())
        .when(!leading, |this| this.right_0())
        .bg(linear_gradient(
            90.,
            linear_color_stop(from, 0.),
            linear_color_stop(to, 1.),
        ))
}

/// The rendered track and the reserved strip use one size at every UI scale.
pub(super) fn horizontal_track_height(cx: &App) -> Pixels {
    Scrollbar::width() * crate::ui::prefs::scale(cx)
}

pub(super) fn embedded_editor_height(
    rows: usize,
    line_height: Pixels,
    horizontal_overflow: bool,
    track_height: Pixels,
) -> Pixels {
    // GPUI TextStyle::line_height_in_pixels rounds each row before Editor
    // lays it out. Rounding the aggregate height leaves short fences with a
    // real one-pixel vertical range (13px mono: 2 × round(19.5) = 40).
    line_height.round() * rows as f32
        + if horizontal_overflow {
            track_height
        } else {
            px(0.)
        }
}

fn scrollbar_axis(horizontal: bool, vertical: bool) -> Option<ScrollbarAxis> {
    match (horizontal, vertical) {
        (true, true) => Some(ScrollbarAxis::Both),
        (true, false) => Some(ScrollbarAxis::Horizontal),
        (false, true) => Some(ScrollbarAxis::Vertical),
        (false, false) => None,
    }
}

/// The native editor owns offsets, caret scrolling, hit testing and ranges.
/// Observe its actual horizontal endpoint after layout, without deriving it
/// from content_size (which includes an extra presentation margin).
pub(super) fn embedded_editor_scrollbar(
    owner: WeakEntity<super::view::DeclarativeView>,
    id: String,
    editor_id: EntityId,
) -> EditorScrollbarRenderer {
    std::rc::Rc::new(move |context, window, cx| {
        #[cfg(debug_assertions)]
        trace_geometry(|| {
            let input = owner.upgrade().and_then(|owner| {
                owner.read(cx).fields.codes.get(&id).and_then(|code| {
                    code.editor()
                        .filter(|state| state.entity_id() == editor_id)
                        .map(|state| state.read(cx).input_bounds())
                })
            });
            serde_json::json!({
                "kind":"scrollbar", "editor":format!("{editor_id:?}"),
                "font":format!("{:?}",window.text_style().font()),
                "font_size":f32::from(window.text_style().font_size.to_pixels(window.rem_size())),
                "rem_size":f32::from(window.rem_size()),
                "axis":format!("{:?}",context.axis()),
                "input_bounds":input.map(|bounds| serde_json::json!({
                    "x":f32::from(bounds.left()), "y":f32::from(bounds.top()),
                    "width":f32::from(bounds.size.width), "height":f32::from(bounds.size.height),
                })),
                "viewport_width":f32::from(context.viewport_bounds().size.width),
                "viewport_height":f32::from(context.viewport_bounds().size.height),
                "scroll_viewport_width":f32::from(context.scroll_viewport_size().width),
                "scroll_viewport_height":f32::from(context.scroll_viewport_size().height),
                "content_width":f32::from(context.content_size().width),
                "content_height":f32::from(context.content_size().height),
                "horizontal_range":f32::from(context.horizontal_scroll_range()),
                "offset_x":f32::from(context.offset().x), "offset_y":f32::from(context.offset().y),
            })
        });
        let horizontal = matches!(
            context.axis(),
            ScrollbarAxis::Horizontal | ScrollbarAxis::Both
        ) && context.horizontal_scroll_range() > px(0.);
        // Do not allocate a deferred callback on ordinary repaint/scroll. The
        // entity identity also fences late prepaint from a replaced Code id.
        let changed = owner.upgrade().is_some_and(|owner| {
            matches!(
                owner.read(cx).fields.codes.get(&id),
                Some(super::fields::Code::Editor { state, horizontal_overflow, .. })
                    if state.entity_id() == editor_id && *horizontal_overflow != horizontal
            )
        });
        if changed {
            let (owner, id) = (owner.clone(), id.clone());
            cx.defer(move |cx| {
                let _ = owner.update(cx, |owner, cx| {
                    let changed = match owner.fields.codes.get_mut(&id) {
                        Some(super::fields::Code::Editor {
                            state,
                            horizontal_overflow,
                            ..
                        }) if state.entity_id() == editor_id
                            && *horizontal_overflow != horizontal =>
                        {
                            *horizontal_overflow = horizontal;
                            true
                        }
                        _ => false,
                    };
                    if changed {
                        // Automatic geometry follows the ordinary rendered
                        // observer/row remeasurement. WillResize marks a user
                        // disclosure gesture and would stop following the chat.
                        cx.notify();
                    }
                });
            });
        }
        editor_scrollbar(context, window, cx)
    })
}

/// Opt-in bounded diagnostics of sizes/fonts only; never source text.
#[cfg(debug_assertions)]
fn trace_geometry(value: impl FnOnce() -> serde_json::Value) {
    use std::sync::{
        LazyLock,
        atomic::{AtomicUsize, Ordering},
    };
    use std::time::Instant;
    static ENABLED: LazyLock<bool> =
        LazyLock::new(|| std::env::var("PROTEUS_SCROLL_TRACE").as_deref() == Ok("1"));
    static START: LazyLock<Instant> = LazyLock::new(Instant::now);
    static COUNT: AtomicUsize = AtomicUsize::new(0);
    if !*ENABLED {
        return;
    }
    let index = COUNT.fetch_add(1, Ordering::Relaxed);
    if index < 6000 {
        eprintln!(
            "PROTEUS_CODE_GEOMETRY {}",
            serde_json::json!({"index":index, "elapsed_ms":START.elapsed().as_secs_f64()*1000., "geometry":value()}),
        );
    }
}

/// Called after caret scroll, so fades and the thumb share this frame's text.
/// Any horizontal track occupies the reserved bottom strip; the gutter stays
/// outside its viewport, exactly as in the editor's native context.
fn editor_scrollbar(context: EditorScrollbarContext, _: &mut Window, cx: &mut App) -> AnyElement {
    let horizontal = matches!(
        context.axis(),
        ScrollbarAxis::Horizontal | ScrollbarAxis::Both
    ) && context.horizontal_scroll_range() > px(0.);
    let vertical = matches!(
        context.axis(),
        ScrollbarAxis::Vertical | ScrollbarAxis::Both
    ) && context.content_size().height > context.viewport_bounds().size.height;
    let axis = scrollbar_axis(horizontal, vertical);
    let (left, right) = hidden_edges(
        context.viewport_bounds().size.width,
        context.viewport_bounds().size.width + context.horizontal_scroll_range(),
        context.offset().x,
    );
    let track_height = horizontal_track_height(cx);
    div()
        .relative()
        .size_full()
        .when(left, |this| this.child(fade(true, cx.theme().muted)))
        .when(right, |this| this.child(fade(false, cx.theme().muted)))
        .when_some(axis, |this, axis| {
            this.child(
                Scrollbar::new(&context)
                    .axis(axis)
                    .viewport_from_layout()
                    .styles(|styles| styles.track(|track| track.width(track_height))),
            )
        })
        .into_any_element()
}

/// The editor owns its scroll position, including extra blank space after
/// the last line. The text paints before this layer, so the current line
/// height and wrap count are already cached even if the caret is offscreen.
pub(super) fn standalone_editor_scrollbar(
    editor: WeakEntity<EditorState>,
    document: bool,
) -> EditorScrollbarRenderer {
    use crate::ui::wheel::fades;
    std::rc::Rc::new(move |context, _, cx| {
        let background = if document {
            cx.theme().background
        } else {
            cx.theme().muted
        };
        let viewport = context.scroll_viewport_size().height;
        let editor = editor.clone();
        let scrollbar = Scrollbar::new(&context)
            .axis(context.axis())
            .viewport_from_layout();
        div()
            .relative()
            .size_full()
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, cx| {
                        let Some(editor) = editor.upgrade() else {
                            return;
                        };
                        let state = editor.read(cx);
                        let Some(line) = state.line_height() else {
                            return;
                        };
                        let edges = fades::Edges::from_editor(
                            viewport.into(),
                            line.into(),
                            state.display_map().wrap_row_count(),
                            state.scroll_offset().y.into(),
                        );
                        fades::paint(bounds, edges, background, fades::PANEL, window);
                    },
                )
                .absolute()
                .inset_0(),
            )
            .child(scrollbar)
            .into_any_element()
    })
}

/// The plain source uses a native ScrollHandle. Read it during prepaint,
/// after layout, rather than introducing a one-frame overflow observer.
pub(super) fn source_fades(handle: ScrollHandle, track: Pixels, cx: &App) -> impl IntoElement {
    let color = cx.theme().muted;
    canvas(
        move |bounds, _, _| {
            (
                bounds,
                hidden_edges(
                    bounds.size.width,
                    handle.max_offset().x + bounds.size.width,
                    handle.offset().x,
                ),
            )
        },
        move |_, (bounds, (left, right)), window, _| {
            let width = rems(1.)
                .to_pixels(window.rem_size())
                .min(bounds.size.width / 2.);
            for leading in [true, false] {
                if !(if leading { left } else { right }) {
                    continue;
                }
                let (from, to) = if leading {
                    (color, color.opacity(0.))
                } else {
                    (color.opacity(0.), color)
                };
                let origin = point(
                    if leading {
                        bounds.left()
                    } else {
                        bounds.right() - width
                    },
                    bounds.top(),
                );
                window.paint_quad(fill(
                    Bounds::new(origin, size(width, bounds.size.height)),
                    linear_gradient(90., linear_color_stop(from, 0.), linear_color_stop(to, 1.)),
                ));
            }
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .right_0()
    .bottom(track)
}

#[cfg(test)]
#[path = "code_geometry/editor_tests.rs"]
mod editor_tests;

#[cfg(test)]
#[path = "code_geometry/inset_tests.rs"]
mod inset_tests;

#[cfg(test)]
mod tests {
    use super::{advance_source_width, embedded_editor_height, hidden_edges};
    use gpui_kit::px;
    #[test]
    fn widening_source_layout_resumes_after_the_last_measured_line() {
        let source = "\r\n短行\r\n12345\r\n\n123456789";
        let (mut scanned, mut width) = (0, px(0.));
        let mut lines = Vec::new();
        for (cap, expected, measured) in [(3., 3., 3), (4., 4., 3), (1., 1., 3), (8., 8., 5), (12., 9., 5)] {
            let got = advance_source_width(source, &mut scanned, &mut width, px(cap), |line| {
                lines.push(line.to_owned());
                px(line.chars().count() as f32)
            });
            assert_eq!(got, px(expected));
            assert_eq!(lines.len(), measured);
        }
        assert_eq!(lines, ["", "短行", "12345", "", "123456789"]);
    }

    #[test]
    fn actual_horizontal_overflow_reserves_one_track_below_all_source_rows() {
        for scale in [0.75, 1., 1.5, 2.] {
            let line = px(19.5 * scale);
            let track = gpui_kit::component::scroll::Scrollbar::width() * scale;
            assert_eq!(
                embedded_editor_height(2, line, false, track),
                line.round() * 2.
            );
            assert_eq!(
                embedded_editor_height(2, line, true, track),
                line.round() * 2. + track
            );
            assert_eq!(
                embedded_editor_height(1, line, true, track),
                line.round() + track
            );
        }
    }

    #[test]
    fn editor_height_rounds_each_row_like_gpui_before_multiplying() {
        for (raw_line, two_rows) in [(19.5, 40.), (23.4, 46.), (23.6, 48.)] {
            assert_eq!(
                embedded_editor_height(2, px(raw_line), false, px(16.)),
                px(two_rows)
            );
            assert_eq!(
                embedded_editor_height(2, px(raw_line), true, px(16.)),
                px(two_rows + 16.)
            );
        }
    }

    #[test]
    fn edges_follow_real_scroll_range_and_endpoints() {
        assert_eq!(hidden_edges(px(300.), px(300.), px(0.)), (false, false));
        assert_eq!(hidden_edges(px(300.), px(800.), px(0.)), (false, true));
        assert_eq!(hidden_edges(px(300.), px(800.), px(-250.)), (true, true));
        assert_eq!(hidden_edges(px(300.), px(800.), px(-500.)), (true, false));
        assert_eq!(hidden_edges(px(300.), px(300.5), px(0.)), (false, false));
    }
}
