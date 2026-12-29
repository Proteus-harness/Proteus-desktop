//! Images of the composer draft: picked or dropped files and clipboard
//! pastes, checked against the host limits before they are sent.

use crate::ui::kit::Frame as _;
use std::cell::OnceCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock};

use gpui_kit::component::*;
use gpui_kit::*;
use proteus_contracts::domain::{ImageAttachment, MAX_IMAGE_BYTES, MAX_INPUT_IMAGES};

use super::Chat;
use super::attachment_io::{self, Batch, Budget, ClipboardReject, Prepared, Source};
use crate::ui::kit::Hint as _;
use crate::ui::tip::Tip as _;
use crate::ui::{kit, prefs, render_image};
use gpui_kit::assets::IconName as Lucide;

const THUMB: f32 = 56.;

/// Only the original is passed to the send worker. It never goes through
/// GPUI's application-lifetime image asset cache.
#[derive(Clone)]
pub(super) struct Attachment {
    name: String,
    bytes: Arc<Vec<u8>>,
}

impl Attachment {
    pub(super) fn encode(self) -> anyhow::Result<ImageAttachment> {
        ImageAttachment::from_bytes(self.name, &self.bytes)
    }
}

#[derive(Clone)]
struct DraftImage {
    /// Local occurrence, not the content hash: identical files can coexist.
    id: u64,
    original: Attachment,
    aspect: Option<f32>,
    /// Shared through send, queue and restore. Empty while loading; None on
    /// decode failure, which must not prevent sending a host-approved source.
    preview: Rc<OnceCell<Option<Arc<render_image::Bitmap>>>>,
}

impl DraftImage {
    fn load_preview(&self, cx: &mut Context<Chat>) {
        // One full-size decode at a time across drafts. Neither the wait nor
        // the resize blocks sending, even if the whole batch was pasted at once.
        static LOADER: LazyLock<(async_channel::Sender<()>, async_channel::Receiver<()>)> =
            LazyLock::new(|| async_channel::bounded(1));
        let target = Rc::downgrade(&self.preview);
        let source = Arc::downgrade(&self.original.bytes);
        cx.spawn(async move |chat, cx| {
            let (enter, leave) = &*LOADER;
            if enter.send(()).await.is_err() {
                return;
            }
            if target.strong_count() > 0 {
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        let source = source.upgrade()?;
                        render_image::decode::prepare(source.as_slice(), 384).ok()
                    })
                    .await;
                let _ = chat.update(cx, |_, cx| {
                    if let Some(target) = target.upgrade() {
                        let _ = target
                            .set(result.map(|p| render_image::Bitmap::new(p.image, Some(cx))));
                        cx.notify();
                    }
                });
            }
            let _ = leave.try_recv();
        })
        .detach();
    }

    fn thumbnail(&self, aspect: f32, cx: &App) -> Stateful<Div> {
        let source = self.original.bytes.clone();
        let name = SharedString::from(self.original.name.clone());
        let frame =
            div()
                .id("preview")
                .size_full()
                .cursor_pointer()
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    let source = source.clone();
                    render_image::open(name.clone(), move || Ok((*source).clone()), window, cx);
                });
        match self.preview.get() {
            Some(Some(bitmap)) => {
                let weak = Arc::downgrade(bitmap);
                let image =
                    img(move |_: &mut Window, _: &mut App| render_image::load(&weak).map(Ok));
                frame.child(render_image::retain(
                    "bitmap-lease",
                    self.id,
                    Arc::downgrade(bitmap),
                    render_image::contained(image.rounded(cx.theme().radius), aspect)
                        .id(("bitmap", self.id)),
                ))
            }
            status => {
                let icon = if status.is_none() {
                    Lucide::LoaderCircle
                } else {
                    Lucide::ImageOff
                };
                frame
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(Icon::new(icon).small().tone(IconTone::Muted))
            }
        }
    }
}

#[derive(Clone, Default)]
pub(super) struct Attachments {
    items: Vec<DraftImage>,
}

impl Attachments {
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub(super) fn images(&self) -> Vec<Attachment> {
        self.items
            .iter()
            .map(|item| item.original.clone())
            .collect()
    }

    pub(super) fn image_names(&self) -> Vec<String> {
        self.items
            .iter()
            .map(|item| item.original.name.clone())
            .collect()
    }

    pub(super) fn render_pending(&self, cx: &App) -> Option<AnyElement> {
        (!self.is_empty()).then(|| {
            h_flex()
                .flex_wrap()
                .justify_end()
                .gap_2()
                .children(self.items.iter().enumerate().map(|(index, item)| {
                    let (width, height) = super::images::thumbnail_size(item.aspect);
                    div()
                        .id(("pending-attachment", index))
                        .w(prefs::scaled(width))
                        .max_w_full()
                        .h(prefs::scaled(height))
                        .flex_none()
                        .tip_text(item.original.name.as_str())
                        .child(item.thumbnail(width / height, cx))
                }))
                .into_any_element()
        })
    }

    fn budget(&self) -> Budget {
        Budget {
            slots: MAX_INPUT_IMAGES.saturating_sub(self.items.len()),
            bytes: MAX_IMAGE_BYTES.saturating_sub(
                self.items
                    .iter()
                    .map(|item| item.original.bytes.len())
                    .sum(),
            ),
        }
    }

    fn remove(&mut self, id: u64) -> bool {
        let Some(index) = self.items.iter().position(|item| item.id == id) else {
            return false;
        };
        self.items.remove(index);
        true
    }

    /// Adds an image the host accepts; the error says why it would not.
    #[cfg(test)]
    pub(super) fn add(&mut self, name: String, bytes: Vec<u8>) -> Result<(), String> {
        self.add_prepared(attachment_io::prepare(name, bytes)?)
            .map(|_| ())
    }

    fn add_prepared(&mut self, prepared: Prepared) -> Result<&DraftImage, String> {
        let Prepared {
            aspect,
            name,
            bytes,
        } = prepared;
        if self.items.len() >= MAX_INPUT_IMAGES {
            return Err(format!(
                "{name}: к сообщению можно приложить не больше {MAX_INPUT_IMAGES} изображений"
            ));
        }
        let total: usize = self
            .items
            .iter()
            .map(|item| item.original.bytes.len())
            .sum();
        if total + bytes.len() > MAX_IMAGE_BYTES {
            return Err(format!("{name}: изображения сообщения вместе больше 5 МиБ"));
        }
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        self.items.push(DraftImage {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            original: Attachment {
                name,
                bytes: Arc::new(bytes),
            },
            aspect,
            preview: Rc::default(),
        });
        Ok(self.items.last().unwrap())
    }
}

/// The picker returns None only for a normal cancellation. Platform failures
/// and a dropped response channel both leave the draft untouched.
fn image_selection<E>(
    result: Result<anyhow::Result<Option<Vec<PathBuf>>>, E>,
) -> Result<Option<Vec<PathBuf>>, &'static str> {
    match result {
        Ok(Ok(selection)) => Ok(selection),
        Ok(Err(_)) | Err(_) => Err(
            "Не удалось выбрать изображения. Перетащите файлы в чат или вставьте их из буфера обмена.",
        ),
    }
}

/// GPUI pastes nonempty strings, falling back to displayed file paths.
/// Leave that text to the input without joining it just to route the paste.
fn has_paste_text(item: &ClipboardItem) -> bool {
    item.entries().iter().any(|entry| match entry {
        ClipboardEntry::String(value) => !value.text().is_empty(),
        ClipboardEntry::ExternalPaths(paths) => paths
            .paths()
            .iter()
            .any(|path| !path.as_os_str().is_empty()),
        ClipboardEntry::Image(_) => false,
    })
}

impl Chat {
    pub(super) fn can_pick_images(&self) -> bool {
        self.supports_core()
            && self.session.connected
            && !self.image_picker_open
            && !self.attachments_loading
    }

    pub(super) fn attach_files<P: Into<PathBuf>>(
        &mut self,
        paths: impl IntoIterator<Item = P>,
        cx: &mut Context<Self>,
    ) {
        if !self.supports_core() {
            self.show_notice(
                "В этом подключении Codex пока поддерживается только текст",
                cx,
            );
            return;
        }
        self.load_attachments(
            paths.into_iter().map(|path| Source::File(path.into())),
            vec![],
            cx,
        );
    }

    /// Takes images and copied files from a paste; text, even beside an
    /// image, stays for the input.
    pub(super) fn attach_clipboard(
        &mut self,
        item: &mut ClipboardItem,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.supports_core() {
            return false;
        }
        if has_paste_text(item) {
            return false;
        }
        if self.attachments_loading {
            self.show_notice("Дождитесь загрузки изображений", cx);
            return true;
        }
        let mut sources = Vec::new();
        let mut errors = Vec::new();
        // Bound admitted clipboard buffers too. File paths themselves are cheap;
        // the background reader charges them against the same final budget.
        let mut remaining = self.attachments.budget();
        let mut reported_budget = false;
        for entry in &mut item.entries {
            match entry {
                ClipboardEntry::Image(image) => {
                    let name = format!("clipboard.{}", image.format.extension());
                    match remaining.take_clipboard(name, &mut image.bytes) {
                        Ok(source) => sources.push(source),
                        Err(ClipboardReject::Unsupported(name)) if errors.len() < 4 => {
                            errors.push(format!("{name}: unsupported image format"));
                        }
                        Err(ClipboardReject::Budget) if !reported_budget => {
                            errors.push("Изображения из буфера не помещаются в лимит сообщения (4 изображения, 5 МиБ)".into());
                            reported_budget = true;
                        }
                        Err(_) => {}
                    }
                }
                ClipboardEntry::ExternalPaths(paths) => {
                    sources.extend(paths.paths().iter().cloned().map(Source::File));
                }
                ClipboardEntry::String(_) => {}
            }
        }
        if sources.is_empty() && errors.is_empty() {
            return false;
        }
        self.load_attachments(sources, errors, cx);
        true
    }

    pub(super) fn choose_images(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_pick_images() {
            return;
        }
        let generation = self.attachment_generation;
        self.image_picker_open = true;
        cx.notify();
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Прикрепить".into()),
        });
        cx.spawn(async move |this, cx| {
            let selection = image_selection(paths.await);
            this.update(cx, |this, cx| {
                // A normal cancel and a failed platform response both release
                // the chooser without changing the image-read state.
                this.image_picker_open = false;
                match selection {
                    Ok(Some(paths)) if this.attachment_generation == generation => {
                        this.attach_files(paths, cx);
                    }
                    Ok(Some(_)) => {
                        this.show_notice("Черновик изменился; прикрепите изображения ещё раз", cx);
                    }
                    Ok(None) => {}
                    Err(message) => this.show_notice(message, cx),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn load_attachments(
        &mut self,
        sources: impl IntoIterator<Item = Source>,
        errors: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        if self.attachments_loading {
            self.show_notice("Дождитесь загрузки изображений", cx);
            return;
        }
        let sources: Vec<_> = sources.into_iter().collect();
        if sources.is_empty() {
            if !errors.is_empty() {
                self.show_notice(errors.join("\n"), cx);
            }
            return;
        }
        let budget = self.attachments.budget();
        let generation = self.attachment_generation;
        self.attachments_loading = true;
        cx.notify();
        let canceled = Arc::new(AtomicBool::new(false));
        let release = cx.on_release({
            let canceled = canceled.clone();
            move |_, _| canceled.store(true, Ordering::Release)
        });
        cx.spawn(async move |this, cx| {
            let batch = cx
                .background_executor()
                .spawn(async move {
                    attachment_io::read_batch(sources, budget, || canceled.load(Ordering::Acquire))
                })
                .await;
            drop(release);
            this.update(cx, |this, cx| {
                this.attachments_loading = false;
                if generation == this.attachment_generation
                    && let Some(mut batch) = batch
                {
                    batch.errors.extend(errors);
                    this.finish_attachments(batch, cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn finish_attachments(&mut self, batch: Batch, cx: &mut Context<Self>) {
        let mut errors = batch.errors;
        for image in batch.images {
            match self.attachments.add_prepared(image) {
                Ok(item) => item.load_preview(cx),
                Err(error) => errors.push(error),
            }
        }
        if !errors.is_empty() {
            self.show_notice(errors.join("\n"), cx);
        }
    }

    pub(super) fn render_attachments(&self, cx: &Context<Self>) -> Option<AnyElement> {
        if self.attachments.is_empty() {
            return None;
        }
        let thumbs = self.attachments.items.iter().map(|item| {
            let id = item.id;
            // Leave room for the remove control on narrow portraits.
            let width = (THUMB * item.aspect.unwrap_or(1.5)).clamp(36., THUMB * 3.);
            div()
                .id(("attachment", id))
                .group("attachment")
                .relative()
                .w(prefs::scaled(width))
                .h(prefs::scaled(THUMB))
                .flex_none()
                .frame(cx)
                .tip_text(item.original.name.as_str())
                .child(
                    item.thumbnail(width / THUMB, cx).relative().child(
                        div()
                            .absolute()
                            .top_0p5()
                            .right_0p5()
                            .invisible()
                            .group_hover("attachment", |style| style.visible())
                            .child(
                                kit::button(("attachment-remove", id))
                                    .icon(IconName::Close)
                                    .hint("Убрать", cx)
                                    .xsmall()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        // Removing a draft must not activate its viewer.
                                        cx.stop_propagation();
                                        if this.attachments.remove(id) {
                                            cx.notify();
                                        }
                                    })),
                            ),
                    ),
                )
        });
        Some(
            h_flex()
                .flex_wrap()
                .gap_2()
                .px_1()
                .pt_1()
                .children(thumbs)
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use proteus_contracts::domain::{MAX_IMAGE_BYTES, MAX_INPUT_IMAGES};

    use super::Attachments;
    use gpui_kit::SharedString;

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";

    #[test]
    fn paste_routing_matches_gpui_text_including_mixed_entries_and_paths() {
        use gpui_kit::{ClipboardEntry, ClipboardItem, ExternalPaths, Image};

        let image = ClipboardEntry::Image(Image::empty());
        let paths = ClipboardEntry::ExternalPaths(ExternalPaths(
            [std::path::PathBuf::from("photo.png")]
                .into_iter()
                .collect(),
        ));
        for entries in [
            vec![image.clone()],
            vec![String::new().into(), image.clone()],
            vec![image.clone(), String::from(" ").into()],
            vec![String::new().into(), paths, image],
        ] {
            let item = ClipboardItem { entries };
            assert_eq!(
                super::has_paste_text(&item),
                item.text().is_some_and(|text| !text.is_empty())
            );
        }
    }

    #[test]
    fn image_picker_cancellation_is_silent_but_failures_are_reported_without_paths() {
        use super::image_selection;
        assert_eq!(image_selection::<()>(Ok(Ok(None))), Ok(None));
        let paths = vec![std::path::PathBuf::from("photo.png")];
        assert_eq!(
            image_selection::<()>(Ok(Ok(Some(paths.clone())))),
            Ok(Some(paths))
        );
        let error = image_selection::<()>(Ok(Err(anyhow::anyhow!("private-path")))).unwrap_err();
        assert!(!error.contains("private-path"));
        assert_eq!(image_selection(Err(())), Err(error));
    }

    #[::core::prelude::v1::test]
    fn image_picker_owns_one_pending_prompt_and_cancel_allows_reopen() {
        use crate::api::Api;
        use crate::ui::chat::{Chat, Session};
        use gpui_kit::{AppContext as _, WeakEntity};
        use std::rc::Rc;

        let mut app = ::gpui::TestAppContext::single();
        app.update(|cx| {
            gpui_kit::init(cx);
            crate::ui::prefs::init_in_memory(cx);
        });
        let visual = app.add_empty_window();
        let chat = visual.update(|window, cx| {
            cx.new(|cx| {
                let mut session = Session::new("image-picker-test".into());
                session.connected = true;
                Chat::base(
                    Some(Api::new("http://127.0.0.1:1", "unused")),
                    WeakEntity::new_invalid(),
                    session,
                    Rc::new(|_, _, _| None),
                    window,
                    cx,
                )
            })
        });
        for _ in 0..2 {
            visual.update(|window, cx| {
                chat.update(cx, |chat, cx| {
                    assert!(chat.can_pick_images());
                    chat.choose_images(window, cx);
                    chat.choose_images(window, cx);
                    assert!(!chat.can_pick_images());
                    assert!(!chat.attachments_loading);
                });
            });
            assert!(visual.did_prompt_for_paths());
            visual.simulate_path_prompt_response(|options| {
                assert!(options.files && options.multiple);
                None
            });
            visual.run_until_parked();
            assert!(!visual.did_prompt_for_paths());
            visual.update(|_, cx| {
                let chat = chat.read(cx);
                assert!(chat.can_pick_images());
                assert!(chat.attachments.is_empty());
            });
        }
    }

    fn png(size: usize) -> Vec<u8> {
        let mut bytes = PNG.to_vec();
        bytes.resize(size.max(PNG.len()), 0);
        bytes
    }

    #[test]
    fn filename_and_bytes_survive_moving_the_draft_and_removing_its_preview() {
        let name = "Длинное имя вложения 🦀 и пробелы.png";
        let mut draft = Attachments::default();
        draft.add(name.to_owned(), png(16)).unwrap();
        draft.add(name.to_owned(), png(24)).unwrap();
        let saved = std::mem::take(&mut draft);
        assert!(draft.is_empty());
        let tooltip: SharedString = saved.items[0].original.name.as_str().into();
        let send = saved.images();
        assert_eq!(saved.image_names(), [name, name]);

        draft = saved;
        assert!(draft.remove(draft.items[0].id));
        assert_eq!(draft.len(), 1);
        assert_eq!(*draft.items[0].original.bytes, png(24));
        assert_eq!(tooltip.as_str(), name);

        let sent = send
            .into_iter()
            .map(|attachment| attachment.encode().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(sent[0].name, name);
        assert_eq!(sent[0].decode().unwrap(), png(16));
        assert_eq!(sent[1].name, name);
        assert_eq!(sent[1].decode().unwrap(), png(24));
    }

    #[test]
    fn delayed_remove_targets_an_occurrence_not_its_old_slot_or_contents() {
        let mut draft = Attachments::default();
        for _ in 0..3 {
            draft.add("same.png".into(), png(16)).unwrap();
        }
        let clicked = draft.items[1].id;
        let last = draft.items[2].id;
        assert!(draft.remove(draft.items[0].id));
        assert!(draft.remove(clicked));
        assert_eq!(draft.items[0].id, last);
        assert!(!draft.remove(clicked));

        let _sent = std::mem::take(&mut draft);
        draft.add("same.png".into(), png(16)).unwrap();
        assert!(!draft.remove(last));
        assert_eq!(draft.len(), 1);
    }

    #[test]
    fn draft_takes_what_the_host_accepts() {
        let mut draft = Attachments::default();
        assert!(draft.add("notes.txt".into(), b"plain".to_vec()).is_err());
        for index in 0..MAX_INPUT_IMAGES {
            draft.add(format!("{index}.png"), png(16)).unwrap();
        }
        assert!(draft.add("extra.png".into(), png(16)).is_err());

        assert!(draft.remove(draft.items[0].id));
        assert!(draft.add("big.png".into(), png(MAX_IMAGE_BYTES)).is_err());
        draft
            .add("fits.png".into(), png(MAX_IMAGE_BYTES - 48))
            .unwrap();

        let images: Vec<_> = draft
            .images()
            .into_iter()
            .map(|image| image.encode().unwrap())
            .collect();
        assert_eq!(images.len(), MAX_INPUT_IMAGES);
        assert_eq!(images[0].mime_type, "image/png");
    }

    // Keep all uses of the process-wide preview loader on one test dispatcher.
    #[::core::prelude::v1::test]
    fn async_draft_preview_follows_draft_owners_not_the_send_worker() {
        use super::{Batch, attachment_io, render_image};
        use crate::ui::chat::{Chat, Session};
        use gpui_kit::{AppContext as _, WeakEntity};
        use std::{cell::Cell, io::Cursor, rc::Rc, sync::Arc};

        let mut app = ::gpui::TestAppContext::single();
        app.update(|cx| {
            gpui_kit::init(cx);
            crate::ui::prefs::init_in_memory(cx);
        });
        let chat = app.add_empty_window().update(|window, cx| {
            cx.new(|cx| {
                Chat::base(
                    None,
                    WeakEntity::new_invalid(),
                    Session::new("draft-preview".into()),
                    Rc::new(|_, _, _| None),
                    window,
                    cx,
                )
            })
        });
        app.run_until_parked();
        let notified = Rc::new(Cell::new(false));
        let _observe = app.update(|cx| {
            let notified = notified.clone();
            cx.observe(&chat, move |_, _| notified.set(true))
        });

        let mut bytes = Vec::new();
        image::RgbaImage::from_pixel(512, 256, image::Rgba([255, 0, 0, 255]))
            .write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::Png)
            .unwrap();
        let start = |app: &mut ::gpui::TestAppContext| {
            chat.update(app, |chat, cx| {
                let mut batch = Batch::default();
                let image = attachment_io::prepare("red.png".into(), bytes.clone()).unwrap();
                batch.images.push(image);
                chat.finish_attachments(batch, cx);
                std::mem::take(&mut chat.attachments)
            })
        };

        // Removing the last owner before the first poll must not schedule a decode.
        let canceled = start(&mut app);
        let source = Arc::downgrade(&canceled.items[0].original.bytes);
        let target = Rc::downgrade(&canceled.items[0].preview);
        drop(canceled);
        assert!(source.upgrade().is_none() && target.upgrade().is_none());
        let dispatched = app.dispatcher.tick(false);
        let decoded = app.dispatcher.tick(true);
        app.run_until_parked();
        assert!(dispatched && !decoded, "canceled preview scheduled work");
        assert!(!notified.get());

        // Run the worker, then release the draft before the UI receives its result.
        let stale = start(&mut app);
        let dispatched = app.dispatcher.tick(false);
        let decoded = app.dispatcher.tick(true);
        drop(stale);
        app.run_until_parked();
        assert!(dispatched && decoded, "expected a background decode");
        assert!(!notified.get(), "stale preview notified the chat");

        let mut draft = start(&mut app);
        let mut queued = draft.clone();
        let item = &draft.items[0];
        let id = item.id;
        assert_eq!(item.aspect, Some(2.0));
        assert!(item.preview.get().is_none());
        assert!(Rc::ptr_eq(&item.preview, &queued.items[0].preview));
        let send = draft.images().pop().unwrap();
        assert!(Arc::ptr_eq(&send.bytes, &item.original.bytes));
        app.run_until_parked();
        assert!(notified.get());
        let token = Arc::downgrade(item.preview.get().unwrap().as_ref().unwrap());
        assert!(draft.remove(id));
        let frame = render_image::load(&token).unwrap();
        let size = frame.size(0);
        assert_eq!((size.width.0, size.height.0), (384, 192));
        assert_eq!(&frame.as_bytes(0).unwrap()[..4], &[0, 0, 255, 255]);

        assert!(queued.remove(id));
        assert!(render_image::load(&token).is_none());
        assert_eq!(Arc::strong_count(&send.bytes), 1);
        let sent = send.encode().unwrap();
        assert_eq!(sent.name, "red.png");
        assert_eq!(sent.decode().unwrap(), bytes);
        app.run_until_parked();
    }
}
