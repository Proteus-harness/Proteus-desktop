//! Click-time copy reads a whole response without expanding the visible cache.
use std::{
    collections::HashSet,
    path::PathBuf,
    sync::{Arc, Weak},
};

use anyhow::{Result, anyhow, bail, ensure};
use proteus_contracts::app_protocol::{
    AppTranscriptCursor, AppTranscriptPage, HISTORY_PAGE_ROWS, MAX_HISTORY_PAGE_ROWS,
};

use super::Chat;
use crate::{
    agents::codex::{Item, ItemKind, Page, ThreadHandle},
    api::Api,
    transcript::Role,
};

const MAX_BYTES: usize = 16 * 1024 * 1024;
const MAX_PAGES: usize = 4096;

pub(super) struct Plan {
    parts: Parts,
    older: Option<Source>,
}

enum Source {
    Core {
        api: Api,
        session: PathBuf,
        cursor: AppTranscriptCursor,
    },
    Codex {
        handle: ThreadHandle,
        anchor: Anchor,
        cursor: Option<String>,
        seen: HashSet<String>,
    },
}

struct Anchor {
    turn: String,
    item: String,
    // Only answers have their text verified when the opaque anchor is found.
    answer: Option<Arc<str>>,
}

// Visible rows remain shared. Each fetched fragment has a single owner;
// keep its wire bytes, but not any spare capacity, until assembly.
enum Part {
    Visible(Arc<str>),
    Fetched(Box<str>),
}

impl Part {
    fn append_to(self, text: &mut String) {
        text.push_str("\n\n");
        text.push_str(match &self {
            Self::Visible(s) => s,
            Self::Fetched(s) => s,
        });
    }
}

#[derive(Default)]
struct Parts {
    newest_first: Vec<Part>,
    bytes: usize,
}

impl Parts {
    fn accept(&mut self, text: &str) -> Result<bool> {
        // Keep the original whitespace when copying nonblank answers.
        if text.trim_start().is_empty() {
            return Ok(false);
        }
        let separators = usize::from(self.bytes != 0) * 2;
        self.bytes = self
            .bytes
            .checked_add(text.len())
            .and_then(|n| n.checked_add(separators))
            .filter(|n| *n <= MAX_BYTES)
            .ok_or_else(|| anyhow!("Текст хода превышает лимит копирования 16 МиБ"))?;
        Ok(true)
    }

    fn push(&mut self, text: Arc<str>) -> Result<()> {
        if self.accept(&text)? {
            self.newest_first.push(Part::Visible(text));
        }
        Ok(())
    }

    fn push_owned(&mut self, text: String) -> Result<()> {
        if self.accept(&text)? {
            self.newest_first.push(Part::Fetched(text.into_boxed_str()));
        }
        Ok(())
    }

    fn finish(self) -> Result<String> {
        let mut parts = self.newest_first.into_iter();
        let mut text = match parts.next_back() {
            Some(Part::Fetched(first)) => first.into_string(),
            Some(Part::Visible(first)) => {
                let mut text = String::with_capacity(self.bytes);
                text.push_str(&first);
                text
            }
            None => bail!("В этом ходе нет текста ответа для копирования"),
        };
        let midpoint = self.bytes / 2;
        if midpoint >= 1024 * 1024 && text.capacity() < midpoint {
            // Copy part of the fetched prefix before reserving the entire output,
            // so those owned fragments have already been freed at the final grow.
            // Shared visible rows cannot free their text here. Avoid an extra grow
            // when the owned prefix before halfway is too small to be useful.
            let mut staged_end = text.len();
            let mut staged_rows = 0;
            let mut freed = 0;
            for part in parts.as_slice().iter().rev() {
                let Part::Fetched(fragment) = part else {
                    break;
                };
                let end = staged_end + 2 + fragment.len();
                if end > midpoint {
                    break;
                }
                staged_end = end;
                staged_rows += 1;
                freed += fragment.len();
            }
            if freed >= 256 * 1024 {
                text.reserve_exact(staged_end - text.len());
                for part in parts.by_ref().rev().take(staged_rows) {
                    part.append_to(&mut text);
                }
            }
        }
        text.reserve_exact(self.bytes - text.len());
        for part in parts.rev() {
            part.append_to(&mut text);
        }
        Ok(text)
    }
}

impl Chat {
    pub(super) fn turn_copy_plan(&self, end_key: u64) -> Result<Plan> {
        let transcript = self.display_transcript();
        let entries = transcript.entries();
        let end = self
            .row_of(end_key)
            .ok_or_else(|| anyhow!("Этот ход больше не находится в открытой истории"))?;
        ensure!(
            entries[end].role != Role::User,
            "У этого сообщения ещё нет ответа"
        );
        // The oldest accepted row supplies both the page anchor and the only turn
        // the background reader may copy. Keep its identity borrowed until paging.
        let mut codex_anchor = None;
        let mut codex_identity = self
            .codex
            .as_ref()
            .map(|_| transcript.external_identity_reader());
        let mut parts = Parts::default();
        let mut complete = false;
        for entry in entries[..=end].iter().rev() {
            if entry.role == Role::User {
                complete = true;
                break;
            }
            if let Some(find) = &mut codex_identity {
                let identity = find(entry.key).ok_or_else(|| {
                    if codex_anchor.is_none() {
                        anyhow!("Не удалось определить ход Codex")
                    } else {
                        anyhow!("Не удалось определить границу хода Codex")
                    }
                })?;
                if codex_anchor.is_some_and(|(turn, _)| turn != identity.0) {
                    complete = true;
                    break;
                }
                codex_anchor = Some(identity);
            }
            ensure!(
                !entry.streaming,
                "Ответ ещё изменяется; дождитесь завершения хода"
            );
            if entry.role == Role::Assistant {
                parts.push(entry.text.clone())?;
            }
        }
        let older = if complete {
            None
        } else if let Some(binding) = &self.codex {
            let first = &entries[0];
            let (turn, item) = codex_anchor
                .ok_or_else(|| anyhow!("Не удалось определить начало истории Codex"))?;
            // Archived windows trim whole pages, so this cursor still addresses
            // their oldest page. A moving live tail is resolved by opaque anchor.
            let cursor = binding.archive.as_ref().and_then(|_| {
                binding
                    .cursor_chain
                    .get(binding.oldest_page)
                    .cloned()
                    .flatten()
            });
            Some(Source::Codex {
                handle: binding.handle.clone(),
                anchor: Anchor {
                    turn: turn.to_owned(),
                    item: item.to_owned(),
                    answer: (first.role == Role::Assistant).then(|| first.text.clone()),
                },
                cursor,
                seen: transcript.external_item_ids_through(end),
            })
        } else {
            self.history
                .older_cursor()
                .map(|cursor| -> Result<Source> {
                    Ok(Source::Core {
                        api: self
                            .api
                            .clone()
                            .ok_or_else(|| anyhow!("Сервер истории недоступен"))?,
                        session: self.session.dir().to_path_buf(),
                        cursor,
                    })
                })
                .transpose()?
        };
        Ok(Plan { parts, older })
    }
}

impl Plan {
    /// Blocking, independent read. Call from the background executor.
    pub(super) fn read(mut self, intent: &Weak<()>) -> Result<String> {
        match self.older {
            Some(Source::Core {
                api,
                session,
                cursor,
            }) => {
                read_core(&mut self.parts, cursor, |cursor, rows| {
                    current_page(intent, || api.older_history_page(&session, cursor, rows))
                })?;
            }
            Some(Source::Codex {
                handle,
                anchor,
                cursor,
                seen,
            }) => {
                read_codex(&mut self.parts, anchor, cursor, seen, |cursor, boundary| {
                    current_page(intent, || {
                        match boundary {
                            Some(anchor) => handle.history_ending_at(cursor, anchor),
                            None => handle.history(cursor),
                        }
                        .map_err(Into::into)
                    })
                })?;
            }
            None => {}
        }
        require_current(intent)?;
        self.parts.finish()
    }
}

fn require_current(intent: &Weak<()>) -> Result<()> {
    ensure!(
        intent.strong_count() != 0,
        "Копирование уже заменено новым запросом"
    );
    Ok(())
}

fn current_page<T>(intent: &Weak<()>, read: impl FnOnce() -> Result<T>) -> Result<T> {
    require_current(intent)?;
    let page = read();
    // An RPC already running cannot be stopped here. Drop its reply before
    // scanning or retaining fragments if another click owns the clipboard.
    require_current(intent)?;
    page
}

fn read_core(
    parts: &mut Parts,
    mut cursor: AppTranscriptCursor,
    mut read: impl FnMut(&AppTranscriptCursor, usize) -> Result<AppTranscriptPage>,
) -> Result<()> {
    // More rows per request, not a larger total scan. The server can
    // shorten a contiguous suffix to fit its existing response byte cap.
    let mut remaining = MAX_PAGES * HISTORY_PAGE_ROWS;
    for _ in 0..MAX_PAGES {
        if cursor.before == 0 {
            return Ok(());
        }
        if remaining == 0 {
            break;
        }
        let page = read(&cursor, remaining.min(MAX_HISTORY_PAGE_ROWS))?;
        ensure!(
            super::history::page_matches(&cursor, &page) && page.total >= cursor.before,
            "История изменилась или страница хода недоступна; повторите копирование"
        );
        for message in page.messages.into_iter().rev() {
            ensure!(remaining > 0, "Ход превышает лимит строк для копирования");
            remaining -= 1;
            if message.role == "user" {
                return Ok(());
            }
            ensure!(
                !message.streaming,
                "Ответ в сохранённой истории ещё изменяется"
            );
            if message.role == "assistant" {
                parts.push_owned(message.text)?;
            }
        }
        cursor.before = page.start;
        if cursor.before == 0 {
            return Ok(());
        }
    }
    bail!("Ход превышает лимит страниц для копирования")
}

fn read_codex(
    parts: &mut Parts,
    anchor: Anchor,
    mut cursor: Option<String>,
    mut items: HashSet<String>,
    mut read: impl FnMut(Option<&str>, Option<(&str, &str)>) -> Result<Page<Item>>,
) -> Result<()> {
    let mut cursors = HashSet::new();
    let mut anchored = false;
    for _ in 0..MAX_PAGES {
        ensure!(
            cursors.insert(cursor.clone()),
            "Курсор истории Codex не продвигается"
        );
        let boundary = (!anchored).then_some((anchor.turn.as_str(), anchor.item.as_str()));
        let page = read(cursor.as_deref(), boundary)?;
        let end = if anchored {
            page.data.len()
        } else if let Some(index) = page
            .data
            .iter()
            .position(|item| item.turn_id == anchor.turn && item.id == anchor.item)
        {
            let item = &page.data[index];
            if let Some(answer) = &anchor.answer {
                let text = match &item.kind {
                    ItemKind::Assistant { text } | ItemKind::Plan { text } => text.as_str(),
                    _ => bail!("Начало хода Codex изменилось; повторите копирование"),
                };
                ensure!(
                    text == answer.as_ref(),
                    "Текст хода Codex изменился; повторите копирование"
                );
            }
            anchored = true;
            index
        } else {
            if page.next_cursor.is_none() {
                bail!("Начало открытого хода больше недоступно в истории Codex");
            }
            cursor = page.next_cursor;
            continue;
        };
        for item in page.data.into_iter().take(end).rev() {
            if item.turn_id != anchor.turn || matches!(&item.kind, ItemKind::User { .. }) {
                return Ok(());
            }
            ensure!(
                items.insert(item.id),
                "Страницы истории Codex перекрываются"
            );
            if let ItemKind::Assistant { text } | ItemKind::Plan { text } = item.kind {
                ensure!(
                    !matches!(item.status.as_str(), "inProgress" | "running"),
                    "Ответ Codex ещё изменяется"
                );
                parts.push_owned(text)?;
            }
        }
        let Some(next) = page.next_cursor else {
            return Ok(());
        };
        cursor = Some(next);
    }
    bail!("Ход Codex превышает лимит страниц для копирования")
}

#[cfg(test)]
mod tests;
