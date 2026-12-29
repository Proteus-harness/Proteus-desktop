//! The filter runs locally over shared summaries. An incomplete catalog belongs
//! to its project, not to the query or chat visible when a page arrives.
use std::path::{Path, PathBuf};
use std::time::Instant;

use gpui_kit::component::*;
use gpui_kit::*;

use crate::agents::codex::{CatalogCursor, CodexService, Error, Page, Summary};
use crate::tabs::ChatKey;
use crate::ui::kit::{self, ButtonLabel as _, Hint as _};
use crate::ui::tip::Tip as _;
use crate::ui::workspace::Workspace;

#[cfg(test)]
mod tests;

#[derive(Default)]
pub(in crate::ui) struct CodexCatalog {
    cursor: CatalogCursor,
    failure: Option<Failure>,
    refresh_pending: bool,
}

struct Failure {
    from_start: bool,
    detail: SharedString,
    at: Instant,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Read {
    Refresh,
    More,
    Retry,
}

impl CodexCatalog {
    pub(in crate::ui) fn has_more(&self) -> bool {
        self.failure.is_some() || self.cursor.has_more()
    }

    fn request(&self, read: Read) -> Option<Option<String>> {
        let from_start = match read {
            Read::Refresh => true,
            Read::More if self.failure.is_some() => return None,
            Read::More => false,
            Read::Retry => self.failure.as_ref()?.from_start,
        };
        self.cursor.request(from_start)
    }

    fn fail(&mut self, error: Error, from_start: bool) {
        self.failure = Some(Failure {
            from_start,
            detail: error.to_string().into(),
            at: Instant::now(),
        });
    }
}

impl Workspace {
    pub(in crate::ui) fn refresh_codex_sessions(&mut self, cx: &mut Context<Self>) {
        self.refresh_codex_project(self.active_project_path().to_path_buf(), cx);
    }

    pub(in crate::ui) fn refresh_codex_project(
        &mut self,
        project: PathBuf,
        cx: &mut Context<Self>,
    ) {
        self.load_codex_catalog_page(project, Read::Refresh, cx);
    }

    pub(in crate::ui) fn more_codex_sessions(&mut self, project: PathBuf, cx: &mut Context<Self>) {
        // Explicitly expanding a failed project can also resume its page.
        let read = if self
            .codex_catalogs
            .get(&project)
            .is_some_and(|c| c.failure.is_some())
        {
            Read::Retry
        } else {
            Read::More
        };
        self.load_codex_catalog_page(project, read, cx);
    }

    /// Keep paging other projects after a failure. Typing another character
    /// must not resubmit the failed request.
    pub(in crate::ui) fn continue_codex_catalogs(&mut self, cx: &mut Context<Self>) {
        if self.codex_catalog_loading {
            return;
        }
        if let Some((project, _)) = self.codex_catalogs.iter().find(|(_, c)| c.refresh_pending) {
            return self.load_codex_catalog_page(project.clone(), Read::Refresh, cx);
        }
        let searching = !self.session_list.search.is_empty();
        let project = self.codex_catalogs.iter().find_map(|(project, catalog)| {
            (catalog.failure.is_none()
                && catalog.cursor.has_more()
                && (searching || self.session_list.expanded.contains(project)))
            .then(|| project.clone())
        });
        if let Some(project) = project {
            self.load_codex_catalog_page(project, Read::More, cx);
        }
    }

    fn load_codex_catalog_page(&mut self, project: PathBuf, read: Read, cx: &mut Context<Self>) {
        let catalog = self.codex_catalogs.entry(project.clone()).or_default();
        if self.codex_catalog_loading {
            catalog.refresh_pending |= read == Read::Refresh;
            return;
        }
        let Some(cursor) = catalog.request(read) else {
            return;
        };
        catalog.refresh_pending = false;
        self.codex_catalog_loading = true;
        let epoch = self.session_catalog_epoch;
        let slot = self.windows.codex_slot();
        let retry_cwd = (read == Read::Retry).then(|| self.workspace_path.clone());
        let requested_project = project.clone();
        let requested_cursor = cursor.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    // Passive discovery must not start Codex in a Core-only window.
                    let service = match retry_cwd {
                        Some(cwd) => Some(Self::connect_codex(&slot, || {
                            CodexService::spawn_installed(cwd)
                        })?),
                        None => slot.lock().unwrap().clone(),
                    };
                    let page = service
                        .as_ref()
                        .map(|service| {
                            service.list(&requested_project, requested_cursor.as_deref())
                        })
                        .transpose();
                    Ok::<_, Error>((service, page))
                })
                .await;
            this.update(cx, |this, cx| {
                let result = result.and_then(|(service, page)| {
                    if read == Read::Retry
                        && let Some(service) = service
                    {
                        this.windows.watch_codex(&service, cx);
                    }
                    page
                });
                this.finish_codex_catalog_page(project, cursor.as_deref(), epoch, result, cx);
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn finish_codex_catalog_page(
        &mut self,
        project: PathBuf,
        cursor: Option<&str>,
        epoch: u64,
        result: Result<Option<Page<Summary>>, Error>,
        cx: &mut Context<Self>,
    ) {
        self.codex_catalog_loading = false;
        let catalog = self.codex_catalogs.get_mut(&project).unwrap();
        if epoch != self.session_catalog_epoch || catalog.refresh_pending {
            // A delete or a newer refresh supersedes both rows and errors.
            return self.load_codex_catalog_page(project, Read::Refresh, cx);
        }
        match result {
            Ok(Some(mut page)) => {
                match catalog.cursor.accept(cursor, page.next_cursor) {
                    Ok(()) => catalog.failure = None,
                    // A repeated cursor ends this traversal. Only a fresh
                    // traversal can recover, while the returned rows are useful.
                    Err(error) => catalog.fail(error, true),
                }
                // Only a row actually present on this page can retire the hint.
                for open in self.chats.values_mut() {
                    let Some(title) = open
                        .initial_title
                        .as_ref()
                        .filter(|t| t.session_id.is_none())
                    else {
                        continue;
                    };
                    let ChatKey::Codex(id) = &open.view.read(cx).session.key else {
                        continue;
                    };
                    if let Some(row) = page.data.iter_mut().rev().find(|row| &row.id == id) {
                        if title.can_fill(Some(&row.title), None) {
                            row.title.clone_from(&title.text);
                        } else {
                            open.initial_title = None;
                        }
                    }
                }
                // A short final page or a tiny catalog costs less to scan directly.
                if page.data.len() <= 8 || self.sessions.len() <= 32 {
                    for row in page.data {
                        let row = crate::conversations::from_codex_owned(row);
                        if !self.deleting_sessions.contains(&row.key) {
                            self.sessions.upsert(row);
                        }
                    }
                } else {
                    crate::conversations::merge_codex_page(
                        self.sessions.make_mut(),
                        page.data,
                        &self.deleting_sessions.iter().cloned().collect(),
                    );
                }
                self.sessions_arrived.get_or_insert_with(Instant::now);
            }
            Ok(None) => {
                self.codex_catalogs.remove(&project);
            }
            Err(error) => catalog.fail(error, cursor.is_none()),
        }
        self.continue_codex_catalogs(cx);
        cx.notify();
    }

    fn retry_codex_catalog(&mut self, project: &Path, window: &mut Window, cx: &mut Context<Self>) {
        if self.codex_catalog_loading
            || self
                .codex_catalogs
                .get(project)
                .is_none_or(|c| c.failure.is_none())
        {
            return;
        }
        self.load_codex_catalog_page(project.to_path_buf(), Read::Retry, cx);
        if self.session_list.search.is_empty() {
            self.session_list.focus.focus(window, cx);
        } else {
            crate::ui::search::focus(&self.session_list.filter, window, cx);
        }
    }

    /// Keep the notice next to the filter even when partial results fill the viewport.
    pub(in crate::ui) fn render_codex_catalog_notice(
        &self,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        // A persistently failing folder must not monopolize the retry button.
        let failed = self
            .codex_catalogs
            .iter()
            .filter_map(|(project, catalog)| Some((project, catalog.failure.as_ref()?)))
            .min_by_key(|(_, failure)| failure.at);
        let searching = !self.session_list.search.is_empty();
        if self.codex_catalog_loading {
            return (searching || failed.is_some()).then(|| {
                crate::ui::state::loading(
                    "sessions-catalog-loading",
                    if searching {
                        "Поиск продолжается…"
                    } else {
                        "Загрузка чатов Codex…"
                    },
                    cx,
                )
            });
        }
        let (project, failure) = failed?;
        let project = project.clone();
        let retry = kit::button("sessions-catalog-retry")
            .debug_selector(|| "sessions-catalog-retry".into())
            .quiet(cx)
            .xsmall()
            .faded_label("Повторить")
            .hint(
                &format!("Повторить загрузку чатов Codex в {}", project.display()),
                cx,
            );
        let folder = crate::ui::chrome::folder_name(&project);
        Some(
            v_flex()
                .flex_none()
                .w_full()
                .px_4()
                .py_1()
                .child(
                    div()
                        .text_sm()
                        .text_color(crate::ui::theme::danger_text(&cx.theme()))
                        .child(if searching {
                            "Поиск в чатах Codex не завершён"
                        } else {
                            "Не удалось загрузить чаты Codex"
                        })
                        .tip_text(failure.detail.clone()),
                )
                .child(
                    h_flex()
                        .gap_1()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(crate::ui::fade::faded(folder)),
                        )
                        .child(retry.on_click(cx.listener(move |this, _, window, cx| {
                            this.retry_codex_catalog(&project, window, cx);
                        }))),
                )
                .into_any_element(),
        )
    }
}
