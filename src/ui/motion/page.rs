//! A moving disclosure only contributes one viewport of height to its grid.
//! Keep that prefix stable, warming the window's line cache for the settled
//! page instead of remeasuring a different prefix every animation frame.
use std::sync::Arc;

use gpui_kit::{base::SelectableText, *};

#[derive(IntoElement)]
pub(in crate::ui) struct OpeningPage {
    pub id: ElementId,
    pub text: SharedString,
    pub progress: Option<f32>,
    pub paint_order: bool,
}

impl RenderOnce for OpeningPage {
    fn render(self, window: &mut Window, _: &mut App) -> impl IntoElement {
        let run = if let Some(progress) = self.progress
            && let Some(end) = visible_prefix(
                &self.text,
                window.viewport_size().height,
                window.pixel_snap(window.line_height()),
            ) {
            window.with_global_id(self.id.clone(), |id, window| {
                window.with_element_state(id, |state: Option<Warmup>, window| {
                    let mut lines = state
                        .filter(|state| state.source == self.text)
                        .unwrap_or_else(|| Warmup {
                            source: self.text.clone(),
                            next: end + 1,
                            held: Vec::new(),
                        });
                    let target = end + ((self.text.len() - end) as f32 * progress) as usize;
                    lines.advance(target, window);
                    ((), lines)
                });
            });
            SelectableText::new_prefix(self.id, self.text, end)
        } else {
            SelectableText::new(self.id, self.text)
        };
        if self.paint_order {
            run.in_paint_order().without_synthetic_auto_scroll()
        } else {
            run
        }
    }
}

/// GPUI retains unwrapped lines while a layout holds them. Only the window's
/// normal, font-aware cache can reuse one; these references never supply a
/// measurement. The element state goes away when the motion stops.
struct Warmup {
    source: SharedString,
    next: usize,
    held: Vec<Arc<LineLayout>>,
}

impl Warmup {
    fn advance(&mut self, target: usize, window: &Window) {
        let style = window.text_style();
        let size = style.font_size.to_pixels(window.rem_size());
        while self.next < target && self.next < self.source.len() {
            let rest = &self.source[self.next..];
            let line = rest.split_once('\n').map_or(rest, |(line, _)| line);
            self.next += line.len() + 1;
            if !line.is_empty() {
                self.held.push(window.text_system().layout_line(
                    line,
                    size,
                    &[style.to_run(line.len())],
                    None,
                ));
            }
        }
    }
}

/// Wrapping can only increase the height. Include one extra physical line
/// for pixel snapping and end before a whole newline, never mid-cluster.
fn visible_prefix(text: &str, viewport: Pixels, line: Pixels) -> Option<usize> {
    if viewport <= px(0.) || line <= px(0.) {
        return None;
    }
    let rows = (f32::from(viewport) / f32::from(line)).ceil() as usize;
    memchr::memchr_iter(b'\n', text.as_bytes()).nth(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn warmup_retains_whole_lines_for_the_settled_layout() {
        let mut app = ::gpui::TestAppContext::single();
        let cx = app.add_empty_window();
        let source: SharedString = "first\nβeta\n\nnext".into();
        let mut lines = Warmup {
            source: source.clone(),
            next: 6,
            held: Vec::new(),
        };
        cx.draw(
            point(px(0.), px(0.)),
            size(px(300.), px(300.)),
            |window, _| {
                lines.advance(7, window); // in the middle of the UTF-8 beta
                assert_eq!(lines.held.len(), 1);
                assert_eq!(&source[lines.next..], "\nnext");
                div().into_any_element()
            },
        );
        cx.draw(
            point(px(0.), px(0.)),
            size(px(300.), px(300.)),
            |window, _| {
                lines.advance(source.len(), window);
                assert_eq!(lines.held.len(), 2);
                let style = window.text_style();
                let measured = window
                    .text_system()
                    .shape_text(
                        source.clone(),
                        style.font_size.to_pixels(window.rem_size()),
                        &[style.to_run(source.len())],
                        Some(px(300.)),
                        None,
                    )
                    .unwrap();
                assert!(Arc::ptr_eq(&measured[1].unwrapped_layout, &lines.held[0]));
                assert!(Arc::ptr_eq(&measured[3].unwrapped_layout, &lines.held[1]));
                div().into_any_element()
            },
        );
    }

    #[::core::prelude::v1::test]
    fn prefix_fills_the_viewport_and_includes_only_complete_lines() {
        let text = "λ 👋 привет\n\n".repeat(180);
        let end = visible_prefix(&text, px(721.), px(18.)).unwrap();
        assert_eq!(text[..end].split('\n').count(), 42);
        assert!(text[end..].starts_with('\n'));
        for small in ["", "ひらがな", "a\nb\n", &"λ".repeat(8000)] {
            assert_eq!(visible_prefix(small, px(900.), px(12.)), None);
        }
        assert_eq!(visible_prefix(&text, px(0.), px(19.)), None);
    }
}
