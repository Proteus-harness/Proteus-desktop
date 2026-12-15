//! Font installation must invalidate both a node's carried measurement and
//! a StyledText that a caller kept with its already measured TextLayout.

use std::{
    borrow::Cow,
    cell::RefCell,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use crate::{
    App, AppContext as _, Bounds, Context, DevicePixels, Element, ElementId, Font, FontId,
    FontMetrics, FontRun, GlobalElementId, GlyphId, InspectorElementId, IntoElement, LayoutId,
    LineLayout, NoopTextSystem, ParentElement as _, Pixels, PlatformTextSystem, Point, Render,
    RenderGlyphParams, Result, Size, Styled as _, StyledText, TestAppContext, TestDispatcher,
    TextLayout, TextRenderingMode, Window, WindowHandle, div, px,
};

/// Deterministic installation changes the glyphs and advances behind one
/// unchanged family name. Real font-file coverage is in the native audit.
#[derive(Default)]
struct InstallingFonts(AtomicBool);

impl PlatformTextSystem for InstallingFonts {
    fn add_fonts(&self, _: Vec<Cow<'static, [u8]>>) -> Result<()> {
        self.0.store(true, Ordering::Relaxed);
        Ok(())
    }
    fn all_font_names(&self) -> Vec<String> {
        vec!["Runtime face".into()]
    }
    fn font_id(&self, font: &Font) -> Result<FontId> {
        NoopTextSystem.font_id(font)
    }
    fn font_metrics(&self, id: FontId) -> FontMetrics {
        NoopTextSystem.font_metrics(id)
    }
    fn typographic_bounds(&self, font: FontId, glyph: GlyphId) -> Result<Bounds<f32>> {
        NoopTextSystem.typographic_bounds(font, glyph)
    }
    fn advance(&self, font: FontId, glyph: GlyphId) -> Result<Size<f32>> {
        NoopTextSystem.advance(font, glyph)
    }
    fn glyph_for_char(&self, font: FontId, ch: char) -> Option<GlyphId> {
        NoopTextSystem.glyph_for_char(font, ch)
    }
    fn glyph_raster_bounds(&self, params: &RenderGlyphParams) -> Result<Bounds<DevicePixels>> {
        NoopTextSystem.glyph_raster_bounds(params)
    }
    fn rasterize_glyph(
        &self,
        params: &RenderGlyphParams,
        bounds: Bounds<DevicePixels>,
    ) -> Result<(Size<DevicePixels>, Vec<u8>)> {
        NoopTextSystem.rasterize_glyph(params, bounds)
    }
    fn recommended_rendering_mode(&self, font: FontId, size: Pixels) -> TextRenderingMode {
        NoopTextSystem.recommended_rendering_mode(font, size)
    }
    fn layout_line(&self, text: &str, size: Pixels, runs: &[FontRun]) -> LineLayout {
        let mut line = NoopTextSystem.layout_line(text, size, runs);
        if self.0.load(Ordering::Relaxed) {
            line.width *= 1.5;
            for run in &mut line.runs {
                let mut glyphs = std::mem::take(&mut run.glyphs).into_vec();
                for glyph in &mut glyphs {
                    glyph.position.x *= 1.5;
                    glyph.id.0 += 10;
                }
                run.glyphs = crate::ShapedGlyphs::from_vec(glyphs);
            }
        }
        line
    }
}

/// Delegates the actual StyledText lifecycle while retaining the element, as
/// rich-text callers do. The second test path constructs fresh text each frame.
struct BorrowedText(Rc<RefCell<StyledText>>);

impl Element for BorrowedText {
    type RequestLayoutState = ();
    type PrepaintState = ();
    fn id(&self) -> Option<ElementId> {
        None
    }
    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }
    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        self.0
            .borrow_mut()
            .request_layout(id, inspector, window, cx)
    }
    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.0
            .borrow_mut()
            .prepaint(id, inspector, bounds, state, window, cx)
    }
    fn paint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut (),
        painted: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.0
            .borrow_mut()
            .paint(id, inspector, bounds, state, painted, window, cx)
    }
}

const TEXT: &str = "one unchanged family, text, style, and width";

struct TextView {
    retained: Option<Rc<RefCell<StyledText>>>,
    layout: Option<TextLayout>,
}

impl TextView {
    fn new(retain: bool) -> Self {
        Self {
            retained: retain.then(|| Rc::new(RefCell::new(StyledText::new(TEXT)))),
            layout: None,
        }
    }
}

impl Render for TextView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let text = self
            .retained
            .clone()
            .unwrap_or_else(|| Rc::new(RefCell::new(StyledText::new(TEXT))));
        self.layout = Some(text.borrow().layout().clone());
        div()
            .w(px(180.))
            .font_family("Runtime face")
            .text_size(px(16.))
            .child(BorrowedText(text))
    }
}

#[derive(Debug, PartialEq)]
struct Snapshot {
    size: Size<Pixels>,
    widths: Vec<Pixels>,
    wraps: Vec<Vec<(usize, usize)>>,
    glyphs: Vec<(FontId, GlyphId, Point<Pixels>, usize)>,
}

fn draw(cx: &mut TestAppContext, view: WindowHandle<TextView>) -> Snapshot {
    view.update(cx, |_, _, cx| cx.notify()).unwrap();
    cx.update_window(view.into(), |_, window, cx| window.draw(cx).clear(cx))
        .unwrap();
    view.update(cx, |view, _, _| {
        let layout = view.layout.as_ref().unwrap();
        let lines = layout.line_layouts();
        Snapshot {
            size: layout.bounds().size,
            widths: lines
                .iter()
                .map(|line| line.unwrapped_layout.width)
                .collect(),
            wraps: lines
                .iter()
                .map(|line| {
                    line.wrap_boundaries
                        .iter()
                        .map(|b| (b.run_ix, b.glyph_ix))
                        .collect()
                })
                .collect(),
            glyphs: lines
                .iter()
                .flat_map(|line| {
                    line.unwrapped_layout.runs.iter().flat_map(|run| {
                        run.glyphs
                            .iter()
                            .map(|glyph| (run.font_id, glyph.id, glyph.position, glyph.index))
                    })
                })
                .collect(),
        }
    })
    .unwrap()
}

fn installation_remeasures(retain: bool) {
    let fonts = Arc::new(InstallingFonts::default());
    let mut cx = TestAppContext::build_with_text_system(TestDispatcher::new(0), None, fonts);
    let view = cx.add_window(|_, _| TextView::new(retain));
    let before = draw(&mut cx, view);
    assert_eq!(
        before,
        draw(&mut cx, view),
        "unchanged text before installation"
    );
    cx.update(|cx| cx.text_system().add_fonts(vec![]).unwrap());

    // New node and new TextLayout, measured against the installed face.
    let fresh = cx.add_window(|_, _| TextView::new(false));
    let expected = draw(&mut cx, fresh);
    assert_ne!(
        before, expected,
        "installation must change real glyph geometry"
    );
    assert_eq!(draw(&mut cx, view), expected, "retain StyledText: {retain}");
    assert_eq!(
        draw(&mut cx, view),
        expected,
        "unchanged installed face: {retain}"
    );
}

#[test]
fn installing_a_font_remeasures_a_carried_node() {
    installation_remeasures(false);
}

#[test]
fn installing_a_font_remeasures_a_previously_measured_styled_text() {
    installation_remeasures(true);
}
