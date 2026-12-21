//! Chats that finish or start waiting while the window is in the background
//! report through system notifications; «Открыть» shows that chat.

use std::path::{Path, PathBuf};

use gpui_kit::*;

use super::extensions::OpenDocument;
use super::prefs;
use super::workspace::Workspace;
use crate::attention::Attention;
use crate::notify;
use crate::preferences::Notifications;

impl Workspace {
    pub(super) fn attend(
        &mut self,
        connection: u64,
        dir: &Path,
        attention: Attention,
        cx: &mut Context<Self>,
    ) {
        let wanted = prefs::current(cx).notifications == Notifications::Background;
        if !wanted || cx.active_window().is_some() {
            return;
        }
        let title = self.session_title(&crate::tabs::ChatKey::Proteus(dir.to_path_buf()), cx);
        let opened = notify::show(&title, attention.body());
        let dir = dir.to_path_buf();
        let handle = self.window_handle;
        cx.spawn(async move |this, cx| {
            if opened.recv().await.is_ok() {
                let _ = cx.update_window(handle, |_, window, cx| {
                    this.update(cx, |this, cx| {
                        if this.has_core_connection(connection) {
                            window.activate_window();
                            show_chat(this, dir, window, cx);
                        }
                    })
                });
            }
        })
        .detach();
    }
}

fn show_chat(this: &mut Workspace, dir: PathBuf, window: &mut Window, cx: &mut Context<Workspace>) {
    let open = OpenDocument {
        preview: false,
        focus: true,
    };
    this.open_chat(crate::tabs::ChatKey::Proteus(dir), open, window, cx);
}
