//! Window-owned image viewer. Callers supply bytes, not paths or session state.
//! Only an explicit open reads the original; closing releases the large bitmap.
use std::{
    cell::Cell,
    rc::Rc,
    sync::{Arc, LazyLock},
};

use super::{Bitmap, decode};
use crate::ui::{fade::faded, kit, kit::ButtonLabel as _, tip};
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

// A rapid sequence of open/close actions must not decode an unbounded number
// of originals. Keep this separate from background history prefetch.
static LOADER: LazyLock<(async_channel::Sender<()>, async_channel::Receiver<()>)> =
    LazyLock::new(|| async_channel::bounded(1));

pub(in crate::ui) fn open(
    name: SharedString,
    read: impl FnOnce() -> anyhow::Result<Vec<u8>> + Send + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    open_with(name, read, decode::large_while_owned, window, cx);
}

/// A draft already owns the immutable original. Move its shared handle
/// into the worker, not another encoded buffer.
pub(in crate::ui) fn open_shared(
    name: SharedString,
    source: Arc<Vec<u8>>,
    window: &mut Window,
    cx: &mut App,
) {
    open_with(
        name,
        move || Ok(source),
        decode::large_shared_while_owned,
        window,
        cx,
    );
}

fn open_with<B: Send + 'static>(
    name: SharedString,
    read: impl FnOnce() -> anyhow::Result<B> + Send + 'static,
    decode: fn(B, &std::sync::Weak<()>) -> anyhow::Result<decode::Preview>,
    window: &mut Window,
    cx: &mut App,
) {
    tip::dismiss(window, cx);
    let view = cx.new(|_| Viewer {
        // The pending request belongs to the dialog, not the waiting task.
        // In particular, a retired draft must not keep its original alive
        // behind a different viewer's large decode.
        pending: Some(Box::new(move |alive| {
            load_while_owned(alive, read, |bytes| decode(bytes, alive))
        })),
        ..Viewer::default()
    });
    let target = view.downgrade();
    let alive = Arc::downgrade(&view.read(cx).owner);
    window.open_dialog(cx, move |dialog, window, _| {
        dialog
            // A nearly window-sized photo should not slide out from under
            // the pointer on close, especially while zoomed in.
            .entrance(dialog::DialogEntrance::Fade)
            .centered()
            .w(window.viewport_size().width * 0.95)
            .title(div().min_w_0().pr_8().child(faded(name.clone())))
            .child(view.clone())
    });
    cx.spawn(async move |cx| {
        let (enter, leave) = &*LOADER;
        if enter.send(()).await.is_err() {
            return;
        }
        if let Ok(Some(load)) = target.update(cx, |viewer, _| viewer.pending.take()) {
            let decoded = cx
                .background_executor()
                .spawn(async move { load(&alive) })
                .await;
            if let Some(decoded) = decoded {
                let _ = target.update(cx, |viewer, cx| {
                    viewer.result = Some(decoded.map(|p| Bitmap::new(p.image, Some(cx))).map_err(
                        |error| format!("Не удалось открыть изображение: {error}").into(),
                    ));
                    cx.notify();
                });
            }
        }
        let _ = leave.try_recv();
    })
    .detach();
}

// Do not start a costly decode if the dialog retired during its read.
// This is a best-effort check at phase boundaries, not cancellation of I/O.
// Animated decoders additionally check ownership between frames.
fn load_while_owned<T, B>(
    alive: &std::sync::Weak<()>,
    read: impl FnOnce() -> anyhow::Result<B>,
    decode: impl FnOnce(B) -> anyhow::Result<T>,
) -> Option<anyhow::Result<T>> {
    if alive.strong_count() == 0 {
        return None;
    }
    let bytes = read();
    if alive.strong_count() == 0 {
        return None;
    }
    let result = bytes.and_then(decode);
    (alive.strong_count() != 0).then_some(result)
}

type PendingLoad =
    Box<dyn FnOnce(&std::sync::Weak<()>) -> Option<anyhow::Result<decode::Preview>> + Send>;

#[derive(Default)]
struct Viewer {
    pending: Option<PendingLoad>,
    owner: Arc<()>,
    result: Option<Result<Arc<Bitmap>, SharedString>>,
    area: Rc<Cell<Bounds<Pixels>>>,
    transform: Transform,
    drag: Option<Point<Pixels>>,
}

// Zoom is relative to the fitted rectangle. Panning stops at each edge of
// the actual picture, not the letterbox, and never moves a fitting axis.
struct Transform {
    zoom: f32,
    offset: Point<Pixels>,
}

impl Default for Transform {
    fn default() -> Self {
        Self {
            zoom: 1.,
            offset: Point::default(),
        }
    }
}

impl Transform {
    fn clamp(&mut self, area: gpui_kit::Size<Pixels>, fitted: gpui_kit::Size<Pixels>) {
        let limit = |offset: Pixels, picture: Pixels, available: Pixels| {
            let max = ((picture * self.zoom - available) / 2.).max(px(0.));
            offset.clamp(-max, max)
        };
        self.offset.x = limit(self.offset.x, fitted.width, area.width);
        self.offset.y = limit(self.offset.y, fitted.height, area.height);
    }

    fn zoom_at(&mut self, factor: f32, anchor: Point<Pixels>) {
        let next = (self.zoom * factor).clamp(1., 32.);
        self.offset = anchor + (self.offset - anchor) * (next / self.zoom);
        self.zoom = next;
    }
}

impl Render for Viewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut stage = div()
            .id("image-viewport")
            .relative()
            .w_full()
            .h((window.viewport_size().height * 0.94 - window.rem_size() * 8.).max(px(48.)))
            .overflow_hidden()
            .flex()
            .items_center()
            .justify_center()
            .bg(cx.theme().muted);
        let bitmap = match &self.result {
            None => return stage.child("Загрузка изображения…").into_any_element(),
            Some(Err(error)) => {
                return stage
                    .child(div().p_4().child(error.clone()))
                    .into_any_element();
            }
            Some(Ok(bitmap)) => bitmap,
        };
        let bounds = self.area.get();
        let source = bitmap.image().size(0);
        if bounds.size.width > px(0.) && bounds.size.height > px(0.) {
            self.transform.clamp(
                bounds.size,
                ObjectFit::Contain.get_bounds(bounds, source).size,
            );
        }
        let area = self.area.clone();
        let view = cx.entity_id();
        let track = canvas(
            move |bounds, window, _| {
                if area.replace(bounds).size != bounds.size {
                    window.on_next_frame(move |_, cx| cx.notify(view));
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0();
        let zoom = self.transform.zoom;
        let offset = self.transform.offset;
        let weak = Arc::downgrade(bitmap);
        let loader = weak.clone();
        let image = img(move |_: &mut Window, _: &mut App| super::load(&loader).map(Ok));
        let aspect = bounds.size.width.max(px(1.)) / bounds.size.height.max(px(1.));
        let image = super::contained(image, aspect).id("original");
        let picture = div()
            .absolute()
            .w(relative(zoom))
            .h(relative(zoom))
            .left(bounds.size.width * ((1. - zoom) / 2.) + offset.x)
            .top(bounds.size.height * ((1. - zoom) / 2.) + offset.y)
            .child(super::retain("original-lease", view, weak, image));
        stage = stage
            .child(track)
            .child(picture)
            .when(zoom > 1., |s| s.cursor_grab())
            .on_scroll(cx.listener(|this, event: &ScrollEvent, _, cx| {
                let delta = f32::from(event.delta.pixel_delta(px(36.)).y);
                this.transform.zoom_at(
                    (delta * 0.005).exp(),
                    event.position - this.area.get().center(),
                );
                cx.stop_propagation();
                cx.notify();
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, e: &MouseDownEvent, _, _| {
                    this.drag = Some(e.position);
                }),
            )
            .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, _, cx| {
                if e.dragging()
                    && let Some(previous) = this.drag
                {
                    this.drag = Some(e.position);
                    this.transform.offset = this.transform.offset + (e.position - previous);
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.drag = None),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.drag = None),
            );
        let step = |id: &'static str, label: &'static str, factor: f32| {
            kit::button(id)
                .small()
                .faded_label(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.transform.zoom_at(factor, Point::default());
                    cx.notify();
                }))
        };
        v_flex()
            .w_full()
            .gap_2()
            .child(stage)
            .child(
                h_flex()
                    .justify_center()
                    .gap_2()
                    .child(step("image-smaller", "−", 0.8))
                    .child(div().text_xs().child(format!("{:.0}%", zoom * 100.)))
                    .child(step("image-larger", "+", 1.25))
                    .child(
                        kit::button("image-fit")
                            .small()
                            .faded_label("Вписать")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.transform = Transform::default();
                                cx.notify();
                            })),
                    ),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn viewer_admission_checks_ownership_before_and_after_read() {
        let owner = Arc::new(());
        let alive = Arc::downgrade(&owner);
        let result = load_while_owned::<(), Vec<u8>>(
            &alive,
            || {
                drop(owner);
                Ok(vec![1, 2, 3])
            },
            |_| panic!("closed viewer must not decode"),
        );
        assert!(result.is_none());
        assert!(
            load_while_owned::<(), Vec<u8>>(
                &alive,
                || panic!("closed viewer must not read"),
                |_| panic!("closed viewer must not decode"),
            )
            .is_none()
        );

        let owner = Arc::new(());
        let alive = Arc::downgrade(&owner);
        let result = load_while_owned(&alive, || Ok(vec![1, 2, 3]), Ok);
        assert_eq!(result.unwrap().unwrap(), [1, 2, 3]);
        let result = load_while_owned::<(), Vec<u8>>(
            &alive,
            || Err(anyhow::anyhow!("read error")),
            |_| panic!("failed read must not decode"),
        );
        assert_eq!(result.unwrap().unwrap_err().to_string(), "read error");
        let result = load_while_owned::<(), Vec<u8>>(
            &alive,
            || Ok(vec![1]),
            |_| Err(anyhow::anyhow!("decoder error")),
        );
        assert_eq!(result.unwrap().unwrap_err().to_string(), "decoder error");
        drop(owner);
    }

    #[::core::prelude::v1::test]
    fn viewer_drops_an_error_from_a_decoder_after_its_owner_closes() {
        let owner = Arc::new(());
        let alive = Arc::downgrade(&owner);
        let result = load_while_owned::<(), Vec<u8>>(
            &alive,
            || Ok(vec![1]),
            |_| {
                drop(owner);
                Err(anyhow::anyhow!("cancelled"))
            },
        );
        assert!(result.is_none());
    }

    #[::core::prelude::v1::test]
    fn live_viewer_accepts_real_encoded_image() {
        let mut encoded = std::io::Cursor::new(Vec::new());
        let image = image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
            129,
            95,
            image::Rgba([10, 20, 30, 255]),
        ));
        image
            .write_to(&mut encoded, image::ImageFormat::Png)
            .unwrap();
        let bytes = encoded.into_inner();
        let owner = Arc::new(());
        let alive = Arc::downgrade(&owner);
        let reference = decode::large(bytes.clone()).unwrap();
        let shared = Arc::new(bytes.clone());
        let result = load_while_owned(
            &alive,
            || Ok(bytes),
            |bytes| decode::large_while_owned(bytes, &alive),
        )
        .unwrap()
        .unwrap();
        assert_eq!(result.image.size(0), reference.image.size(0));
        assert_eq!(result.pixels, reference.pixels);
        assert_eq!(result.image.as_bytes(0), reference.image.as_bytes(0));

        let source = shared;
        let result = load_while_owned(
            &alive,
            || Ok(source.clone()),
            |bytes| {
                assert!(Arc::ptr_eq(&source, &bytes));
                decode::large_shared_while_owned(bytes, &alive)
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(result.image.size(0), reference.image.size(0));
        assert_eq!(result.pixels, reference.pixels);
        assert_eq!(result.image.as_bytes(0), reference.image.as_bytes(0));
        assert_eq!(Arc::strong_count(&source), 1);
        drop(owner);
    }

    // Keep uses of the process-wide viewer loader on one test dispatcher.
    #[::core::prelude::v1::test]
    fn queued_viewer_releases_original_when_dialog_unmounts() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct Workspace;
        impl Render for Workspace {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().size_full()
            }
        }
        static DECODES: AtomicUsize = AtomicUsize::new(0);
        fn decode_once(
            bytes: Arc<Vec<u8>>,
            alive: &std::sync::Weak<()>,
        ) -> anyhow::Result<decode::Preview> {
            DECODES.fetch_add(1, Ordering::Relaxed);
            decode::large_shared_while_owned(bytes, alive)
        }

        let mut app = ::gpui::TestAppContext::single();
        app.update(|cx| {
            gpui_kit::init(cx);
            crate::ui::prefs::init_in_memory(cx);
            cx.set_reduce_motion(true);
        });
        let visual = app.add_empty_window();
        visual.simulate_resize(size(px(1200.), px(1000.)));
        visual.update(|window, cx| {
            let root = cx.new(|_| Workspace);
            window.replace_root(cx, |window, cx| Root::new(root, window, cx));
        });

        // Simulate a different original whose read/decode holds the worker.
        let (enter, leave) = &*LOADER;
        enter.try_send(()).unwrap();
        let reads = Arc::new(AtomicUsize::new(0));
        let source = Arc::new(vec![0; 4096]);
        let retired = Arc::downgrade(&source);
        let retired_reads = reads.clone();
        visual.update(|window, cx| {
            open_with(
                "retired.png".into(),
                move || {
                    retired_reads.fetch_add(1, Ordering::Relaxed);
                    Ok(source)
                },
                decode_once,
                window,
                cx,
            );
        });
        visual.update(|window, cx| window.draw(cx).clear(cx));
        visual.run_until_parked();
        assert_eq!(retired.strong_count(), 1);
        visual.update(|window, cx| window.close_dialog(cx));
        visual.update(|window, cx| window.draw(cx).clear(cx));
        visual.run_until_parked();
        let retained_while_waiting = retired.strong_count();

        // The surviving dialog still owns its source until admission.
        let mut encoded = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
            3,
            2,
            image::Rgba([10, 20, 30, 255]),
        ))
        .write_to(&mut encoded, image::ImageFormat::Png)
        .unwrap();
        let source = Arc::new(encoded.into_inner());
        let live = Arc::downgrade(&source);
        let live_reads = reads.clone();
        visual.update(|window, cx| {
            open_with(
                "live.png".into(),
                move || {
                    live_reads.fetch_add(1, Ordering::Relaxed);
                    Ok(source)
                },
                decode_once,
                window,
                cx,
            );
        });
        visual.update(|window, cx| window.draw(cx).clear(cx));
        visual.run_until_parked();
        assert_eq!(live.strong_count(), 1);
        assert_eq!(reads.load(Ordering::Relaxed), 0);
        leave.try_recv().unwrap();
        visual.run_until_parked();
        assert_eq!(retained_while_waiting, 0);
        assert_eq!(retired.strong_count(), 0);
        assert_eq!(live.strong_count(), 0);
        assert_eq!(reads.load(Ordering::Relaxed), 1);
        assert_eq!(DECODES.load(Ordering::Relaxed), 1);
        assert!(enter.is_empty());
        visual.update(|window, cx| window.close_dialog(cx));
        visual.update(|window, cx| window.draw(cx).clear(cx));
        visual.run_until_parked();
    }

    #[::core::prelude::v1::test]
    fn zoom_follows_pointer_and_pan_cannot_lose_the_image() {
        let mut t = Transform::default();
        let area = size(px(600.), px(400.));
        let fitted = size(px(600.), px(120.));
        t.zoom_at(2., point(px(100.), px(30.)));
        t.clamp(area, fitted);
        assert_eq!(t.offset, point(px(-100.), px(0.)));
        t.offset = point(px(800.), px(-500.));
        t.clamp(area, fitted);
        assert_eq!(t.offset, point(px(300.), px(0.)));
        t.zoom_at(0.01, Point::default());
        t.clamp(area, fitted);
        assert_eq!(t.zoom, 1.);
        assert_eq!(t.offset, Point::default());
    }
}
