//! One-line labels that run out of room fade out at the end instead of
//! breaking off with an ellipsis. The fade lowers the alpha toward the
//! clipped edge, independently of the background. A label whose end
//! matters more, such as a folder path, is cut at its start.

use std::{cell::Cell, rc::Rc};

use gpui_kit::*;

/// Width of the fade in font sizes.
const FADE: f32 = 1.;

/// One tooltip combines the title (according to actual clipping and the
/// title preference) with optional description/context. The caller supplies
/// an id inside the row/cell that owns it.
#[derive(IntoElement)]
pub(in crate::ui) struct Caption {
    id: ElementId,
    text: SharedString,
    anchor: Option<crate::ui::tip::TooltipAnchor>,
    start: bool,
    busy: bool,
    description: Option<SharedString>,
    context: Option<SharedString>,
    suffix: Option<AnyElement>,
}

pub(in crate::ui) fn caption(id: impl Into<ElementId>, text: impl Into<SharedString>) -> Caption {
    Caption {
        id: id.into(),
        text: text.into(),
        anchor: None,
        start: false,
        busy: false,
        description: None,
        context: None,
        suffix: None,
    }
}

impl Caption {
    pub(in crate::ui) fn busy(mut self, busy: bool) -> Self {
        self.busy = busy;
        self
    }

    pub(in crate::ui) fn description(
        mut self,
        description: Option<impl AsRef<str> + Into<SharedString>>,
    ) -> Self {
        // Bound hover previews before copying text from an extension's schema.
        const LIMIT: usize = 600;
        self.description = description.map(|text| {
            let value = text.as_ref();
            if value.len() > LIMIT
                && let Some((end, _)) = value.char_indices().nth(LIMIT)
            {
                return [&value[..end], "…"].concat().into();
            }
            text.into()
        });
        self
    }

    pub(in crate::ui) fn context(mut self, context: Option<SharedString>) -> Self {
        self.context = context;
        self
    }

    pub(in crate::ui) fn suffix(mut self, suffix: impl IntoElement) -> Self {
        self.suffix = Some(suffix.into_any_element());
        self
    }

    /// Keep the end of a clipped path while preserving the same clip-only hint.
    pub(in crate::ui) fn fade_start(mut self) -> Self {
        self.start = true;
        self
    }

    /// The full tab/row/chip owns the tooltip position, while this caption
    /// still decides from its own visible width whether a hint is needed.
    pub(in crate::ui) fn anchor(mut self, anchor: crate::ui::tip::TooltipAnchor) -> Self {
        self.anchor = Some(anchor);
        self
    }
}

impl RenderOnce for Caption {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        use crate::ui::tip::Tip as _;
        let text = self.text.clone();
        // The retained label reports clipping to the same single tooltip as
        // the idle label. Don't subscribe the whole tab strip to the clock.
        let (label, clipped) = if self.busy && !self.start {
            let view = ActivityLabel(self.text).view(window, cx);
            let clipped = view.read(cx).clipped.clone();
            (view.into_any_element(), clipped)
        } else {
            let clipped = Rc::new(Cell::new(false));
            let label = if self.start {
                faded_start(self.text)
            } else {
                faded(self.text)
            };
            (
                label.report_clipping(clipped.clone()).into_any_element(),
                clipped,
            )
        };
        let content = match self.suffix {
            Some(suffix) => gpui_kit::component::h_flex()
                .min_w_0()
                .gap_1()
                .child(div().flex_1().min_w_0().child(label))
                .child(suffix)
                .into_any_element(),
            None => label,
        };
        let resolve = move |cx: &App| {
            let hints = cx
                .try_global::<crate::ui::prefs::WindowVisualPreferences>()
                .map(|prefs| prefs.value.hints)
                .unwrap_or_default();
            crate::ui::tip::TooltipContent::filtered(
                hints,
                Some((&text, clipped.get())),
                self.description.as_deref(),
                None,
                self.context.as_deref(),
            )
        };
        let label = div().id(self.id).relative().min_w_0().child(content);
        match self.anchor {
            Some(anchor) => label.tip_content_when_at(anchor, resolve),
            None => label.tip_content_when(resolve),
        }
    }
}

/// A cut multi-line preview fades into its actual background, using the
/// same treatment in tool output and long settings descriptions. Its
/// parent owns clipping and decides when the preview is incomplete.
pub(in crate::ui) fn bottom(background: Hsla, height: Rems) -> Div {
    div()
        .absolute()
        .left_0()
        .right_0()
        .bottom_0()
        .h(height)
        .bg(linear_gradient(
            180.,
            linear_color_stop(background.opacity(0.), 0.),
            linear_color_stop(background, 0.9),
        ))
}

/// A label clipped at its right edge, fading out there when it does not fit.
/// The font, colour and decorations come from the surrounding text style.
pub(in crate::ui) struct Faded {
    activity: Option<Option<f32>>,
    text: SharedString,
    clipped: Option<Rc<Cell<bool>>>,
    /// Cut at the start and keep the end visible.
    start: bool,
}

/// Line breaks become spaces: the label is a single line.
pub(in crate::ui) fn faded(text: impl Into<SharedString>) -> Faded {
    let text: SharedString = text.into();
    let text = if text.contains(['\n', '\r']) {
        text.replace(['\n', '\r'], " ").into()
    } else {
        text
    };
    Faded {
        activity: None,
        text,
        start: false,
        clipped: None,
    }
}

/// Keep the ordinary label's exact clipping/ellipsis and width. Only the
/// mounted busy caption subscribes to the shared tick, never its owner list.
pub(in crate::ui) fn activity_label(text: SharedString, busy: bool) -> AnyElement {
    if busy {
        ActivityLabel(text).into_any_element()
    } else {
        faded(text).into_any_element()
    }
}

#[derive(IntoElement)]
struct ActivityLabel(SharedString);

impl RenderOnce for ActivityLabel {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        self.view(window, cx)
    }
}

impl ActivityLabel {
    fn view(self, window: &mut Window, cx: &mut App) -> Entity<RunningTitle> {
        window.with_global_id("running-title".into(), |id, window| {
            window.with_element_state(id, |old: Option<Entity<RunningTitle>>, _| {
                let view = old
                    .filter(|v| v.read(cx).text == self.0)
                    .unwrap_or_else(|| {
                        cx.new(|_| RunningTitle {
                            text: self.0,
                            clipped: Rc::default(),
                        })
                    });
                (view.clone(), view)
            })
        })
    }
}

struct RunningTitle {
    text: SharedString,
    clipped: Rc<Cell<bool>>,
}

impl Render for RunningTitle {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut label = faded(self.text.clone()).report_clipping(self.clipped.clone());
        label.activity = Some(super::motion::Shimmer::phase(window, cx));
        label
    }
}

/// A label clipped at its left edge, fading in there when it does not fit.
pub(in crate::ui) fn faded_start(text: impl Into<SharedString>) -> Faded {
    Faded {
        start: true,
        ..faded(text)
    }
}

impl Faded {
    /// Share the actual painted clipping with the enclosing control's single
    /// tooltip, without creating a nested hover trigger or retained entity.
    pub(in crate::ui) fn report_clipping(mut self, clipped: Rc<Cell<bool>>) -> Self {
        self.clipped = Some(clipped);
        self
    }
}

struct Metrics {
    font_size: Pixels,
    line_height: Pixels,
    style: TextStyle,
}

fn metrics(window: &Window) -> Metrics {
    let style = window.text_style();
    let font_size = style.font_size.to_pixels(window.rem_size());
    let line_height = window.pixel_snap(
        style
            .line_height
            .to_pixels(font_size.into(), window.rem_size()),
    );
    Metrics {
        font_size,
        line_height,
        style,
    }
}

pub(in crate::ui) struct PaintedLine {
    line: ShapedLine,
    line_height: Pixels,
    shift: Pixels,
    fade_width: Option<Pixels>,
}

impl Element for Faded {
    type RequestLayoutState = ();
    type PrepaintState = Option<PaintedLine>;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        _: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let Metrics {
            font_size,
            line_height,
            style,
        } = metrics(window);
        let runs = [style.to_run(self.text.len())];
        let width = window
            .text_system()
            .shape_line(self.text.clone(), font_size, &runs, None)
            // Taffy snaps layout edges to pixels. A fractional intrinsic
            // width must round up, or a fitting label can lose its final
            // fraction of a pixel and incorrectly enter the fade branch.
            .width()
            .ceil();
        let mut layout = Style::default();
        layout.size.height = line_height.into();
        layout.min_size.width = px(0.).into();
        // Shrinks like clipped content: down to nothing, never past the text.
        let id = window.request_measured_layout(layout, move |known, available, _, _| {
            let width = known.width.unwrap_or(match available.width {
                AvailableSpace::Definite(room) => width.min(room),
                AvailableSpace::MinContent => px(0.),
                AvailableSpace::MaxContent => width,
            });
            size(width, line_height)
        });
        (id, ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let Metrics {
            font_size,
            line_height,
            style,
        } = metrics(window);
        let text = &self.text;
        let system = window.text_system();
        let line = system.shape_line(text.clone(), font_size, &[style.to_run(text.len())], None);
        let room = bounds.size.width;
        // The two edges of an intrinsic flex item snap independently. A
        // subpixel discrepancy is not a reason to fade the last few letters.
        let clipped = line.width() > room + px(1. / window.scale_factor());
        if let Some(report) = &self.clipped {
            report.set(clipped);
        }
        if !clipped {
            return Some(PaintedLine {
                line,
                line_height,
                shift: px(0.),
                fade_width: None,
            });
        }
        let ellipsis = cx
            .try_global::<crate::ui::prefs::WindowVisualPreferences>()
            .is_some_and(|prefs| {
                prefs.value.label_truncation == crate::preferences::LabelTruncation::Ellipsis
            });
        if ellipsis {
            let mark: SharedString = "…".into();
            let mark_width = system
                .shape_line(mark, font_size, &[style.to_run("…".len())], None)
                .width();
            let available = (room - mark_width).max(px(0.));
            let clipped: SharedString = if self.start {
                let at = line
                    .index_for_x(line.width() - available)
                    .unwrap_or(text.len());
                let at = text.ceil_char_boundary(at);
                format!("…{}", &text[at..]).into()
            } else {
                let at = line.index_for_x(available).unwrap_or(0);
                let at = text.floor_char_boundary(at);
                format!("{}…", &text[..at]).into()
            };
            let line = system.shape_line(
                clipped.clone(),
                font_size,
                &[style.to_run(clipped.len())],
                None,
            );
            return Some(PaintedLine {
                line,
                line_height,
                shift: px(0.),
                fade_width: None,
            });
        }
        let fade = (font_size * FADE).min(room * 0.25);
        if fade <= px(0.) {
            return None;
        }
        let shift = if self.start {
            line.width() - room
        } else {
            px(0.)
        };
        Some(PaintedLine {
            line,
            line_height,
            shift,
            fade_width: Some(fade),
        })
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(PaintedLine {
            line,
            line_height,
            shift,
            fade_width,
        }) = prepaint.take()
        else {
            return;
        };
        // Apply the sweep to what is on screen, not the hidden suffix of a long title.
        let line = if let Some(phase) = self.activity {
            let style = window.text_style();
            let visible = line
                .index_for_x(bounds.size.width)
                .unwrap_or(line.text.len());
            let end = line
                .text
                .ceil_char_boundary(visible)
                .max(line.text.chars().next().map_or(0, char::len_utf8));
            let mut runs =
                super::motion::Shimmer::running_runs(&line.text[..end], &style, phase, cx);
            if end < line.text.len() {
                runs.push(style.to_run(line.text.len() - end));
            }
            window.text_system().shape_line(
                line.text.clone(),
                style.font_size.to_pixels(window.rem_size()),
                &runs,
                None,
            )
        } else {
            line
        };
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            let mut paint_line = |window: &mut Window| {
                let _ = line.paint(
                    bounds.origin - point(shift, px(0.)),
                    line_height,
                    TextAlign::Left,
                    None,
                    window,
                    cx,
                );
            };
            if let Some(fade_width) = fade_width {
                let (transparent, opaque) = if self.start {
                    (bounds.left(), bounds.left() + fade_width)
                } else {
                    (bounds.right(), bounds.right() - fade_width)
                };
                window.with_text_edge_fade(transparent, opaque, paint_line);
            } else {
                paint_line(window);
            }
        });
    }
}
