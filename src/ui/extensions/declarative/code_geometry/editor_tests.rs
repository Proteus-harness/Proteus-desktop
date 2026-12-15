//! Natural-fit fences must not scroll solely because of editor presentation.
use super::super::code_block;
use super::*;
use ::gpui::TestAppContext;
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

struct Fence {
    editor: Entity<EditorState>,
    source: SharedString,
    language: &'static str,
    measured: Rc<Cell<Pixels>>,
}

struct Document(Entity<EditorState>);

impl Render for Document {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div().w(px(360.)).h(px(160.)).child(
            code_block::readonly_editor(&self.0, cx)
                .bg(cx.theme().background)
                .h_full(),
        )
    }
}

#[cfg(target_os = "linux")]
#[::core::prelude::v1::test]
fn whitespace_glyphs_can_be_shared_without_sharing_line_positions() {
    // The mock text system returns empty raster bounds for every glyph.
    let platform = gpui_kit::platform::current_platform(true);
    let mut app = TestAppContext::build_with_text_system(
        ::gpui::TestDispatcher::new(0),
        None,
        platform.text_system(),
    );
    app.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::theme::init(cx);
        crate::ui::prefs::init_in_memory(cx);
    });
    let (document, cx) = app.add_window_view(|window, cx| {
        Document(cx.new(|cx| {
            let mut editor = EditorState::new(window, cx).rows(4).soft_wrap(false);
            editor.set_readonly(true, cx);
            editor.set_value("Я а\nб\tв\nдва  слова\nтекст", window, cx);
            editor
        }))
    });
    let editor = document.read_with(cx, |document, _| document.0.clone());
    let mut draw = |show| {
        cx.update(|window, cx| {
            editor.update(cx, |editor, cx| {
                editor.set_show_whitespaces(show, window, cx)
            });
            window.draw(cx).clear(cx);
            let scene = window.painted_scene();
            scene.monochrome_sprites.len() + scene.subpixel_sprites.len()
        })
    };
    let plain = draw(false);
    assert!(plain > 0);
    assert_eq!(draw(true), plain + 4);
    assert_eq!(draw(false), plain);
}

#[::core::prelude::v1::test]
fn scroll_fades_in_the_file_view_count_source_rows_and_ignore_the_editor_margin() {
    let mut app = TestAppContext::single();
    app.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::theme::init(cx);
        crate::ui::prefs::init_in_memory(cx);
    });
    let (document, cx) = app.add_window_view(|window, cx| {
        Document(cx.new(|cx| {
            let mut editor = EditorState::new(window, cx)
                .rows(1)
                .line_number(true)
                .soft_wrap(false)
                .scroll_beyond_last_line(Some(20));
            editor.set_readonly(true, cx);
            editor
                .set_scrollbar_renderer(Some(standalone_editor_scrollbar(cx.weak_entity(), true)));
            editor.set_value("one line", window, cx);
            editor
        }))
    });
    let editor = document.read_with(cx, |document, _| document.0.clone());
    let draw = |cx: &mut ::gpui::VisualTestContext| {
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let color = cx.theme().background;
            let clear = color.opacity(0.);
            let has = |a: Hsla, b: Hsla| {
                let gradient =
                    linear_gradient(180., linear_color_stop(a, 0.), linear_color_stop(b, 1.));
                window
                    .painted_quads()
                    .iter()
                    .any(|quad| quad.background == gradient)
            };
            (has(color, clear), has(clear, color))
        })
    };
    cx.run_until_parked();
    assert_eq!(draw(cx), (false, false));
    cx.update(|window, cx| {
        editor.update(cx, |editor, cx| {
            editor.set_value("sample\n".repeat(60), window, cx);
            editor.set_scroll_offset(Point::default(), cx);
        });
    });
    assert_eq!(draw(cx), (false, true));
    for (position, bottom) in [(-100., true), (-20_000., false)] {
        cx.update(|_, cx| {
            editor.update(cx, |editor, cx| {
                editor.set_scroll_offset(point(px(0.), px(position)), cx)
            });
        });
        assert_eq!(draw(cx), (true, bottom));
    }
}

impl Render for Fence {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let width = Width::Editor(self.editor.clone(), true);
        self.measured
            .set(width.measure(&"measured-fence".into(), window, cx));
        let rows = self.editor.read(cx).presentation_buffer_line_count();
        assert_eq!(rows, code_block::preview_rows(&self.source));
        let height = embedded_editor_height(
            rows,
            cx.theme().mono_font_size * 1.5,
            false,
            horizontal_track_height(cx),
        );
        let source = self.source.clone();
        div().w(px(400.)).min_w_0().child(
            code_block::shell(
                "fence-copy",
                self.language,
                move |_, _| source.clone(),
                None,
                code_block::readonly_editor(&self.editor, cx)
                    .pl_1p5()
                    .h(height)
                    .into_any_element(),
                cx,
            )
            .fit(width),
        )
    }
}

#[::core::prelude::v1::test]
fn natural_fit_code_fences_do_not_report_horizontal_overflow_for_short_source() {
    let mut app = TestAppContext::single();
    app.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::prefs::init_in_memory(cx);
    });
    let cx = app.add_empty_window();
    for scale in [1., 1.1] {
        cx.update(|window, cx| {
            window.set_rem_size(px(16. * scale));
            gpui_kit::component::Theme::update(cx, |theme| {
                theme.font_size = px(16. * scale);
                theme.mono_font_size = px(13. * scale);
            });
        });
        let language = "sh";
        for (text, overflowing) in [
            (String::new(), false),
            // NoopTextSystem assigns an advance even to LF. Include a
            // nonterminated row so that spare mock glyph cannot hide a
            // fractional shortage in the native editor's viewport.
            ("echo hi".into(), false),
            ("echo hi\n".into(), false),
            ("0123456789".repeat(100), true),
        ] {
            let presented = Rc::new(RefCell::new(None));
            let measured = Rc::new(Cell::new(px(0.)));
            let (editor, fence) = cx.update(|window, cx| {
                let editor = cx.new(|cx| {
                    let mut state = EditorState::new(window, cx)
                        .language(language)
                        .rows(1)
                        .line_number(true)
                        .min_line_number_digits(1)
                        .show_trailing_empty_line(false)
                        .folding(false)
                        .soft_wrap(false)
                        .scroll_beyond_last_line(Some(0));
                    state.set_readonly(true, cx);
                    state.set_scroll_bounce(false, cx);
                    state.set_value(text.clone(), window, cx);
                    let presented = presented.clone();
                    state.set_scrollbar_renderer(Some(Rc::new(move |context, window, cx| {
                        *presented.borrow_mut() = Some(context.clone());
                        editor_scrollbar(context, window, cx)
                    })));
                    state
                });
                let fence = cx.new(|_| Fence {
                    editor: editor.clone(),
                    source: text.clone().into(),
                    language,
                    measured: measured.clone(),
                });
                (editor, fence)
            });
            for _ in 0..2 {
                cx.draw(point(px(0.), px(0.)), size(px(500.), px(600.)), |_, _| {
                    fence.clone().into_any_element()
                });
            }
            let context: EditorScrollbarContext =
                presented.borrow().clone().expect("editor must prepaint");
            let input = cx.update(|_, cx| editor.read(cx).input_bounds());
            let range = context.horizontal_scroll_range();
            assert_eq!(
                range > px(0.),
                overflowing,
                "{language}, scale={scale}, bytes={}, natural_width={:?}, input={input:?}, viewport={:?}, content={:?}, range={range:?}",
                text.len(),
                measured.get(),
                context.viewport_bounds(),
                context.content_size(),
            );
        }
    }
}
