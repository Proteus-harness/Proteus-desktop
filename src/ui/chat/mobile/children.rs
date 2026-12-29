//! A child is a saved document, never a chat address. A watch retains only
//! bindings that have actually made it into its bounded, public row projection.
use super::{Chats, details, projection};
use crate::transcript::{Entry, Role, subagent};
use proteus_contracts::app_protocol::{AppSubagentSession, AppTranscriptCursor};
use proteus_remote::{ChildLink, ChildPage, Error, Message};
use std::collections::VecDeque;
use uuid::Uuid;

// Keep links stable when the live tail moves or the reader pages backwards,
// without retaining the transcript or an unbounded session catalog.
const MAX_LINKS: usize = 512;

#[derive(Default)]
pub(super) struct Links {
    bindings: VecDeque<Binding>,
    summaries: bool,
}

struct Binding {
    id: Uuid,
    session: AppSubagentSession,
    active: bool,
    older: Option<AppTranscriptCursor>,
}

pub(super) struct Offer {
    row: usize,
    session: AppSubagentSession,
    title: String,
    active: Option<bool>,
}

/// Only the same two typed sources as Desktop's read-only document. Never
/// infer a session from tool arguments, results, display text or a thread id.
pub(super) fn offers(entries: &[Entry], indices: &[usize], messages: &[Message]) -> Vec<Offer> {
    indices
        .iter()
        .zip(messages)
        .enumerate()
        .filter_map(|(row, (&index, message))| {
            let entry = &entries[index];
            if entry.role != Role::System {
                return None;
            }
            if entry
                .tool
                .as_ref()
                .is_some_and(|tool| message.tool_name.is_none() || !details::safe(tool))
            {
                return None;
            }
            let (session, title, status) = if let Some(agent) = &entry.subagent {
                let session = agent.session.as_ref()?;
                if agent.child_thread_id.is_empty() || !session.session_dir.is_absolute() {
                    return None;
                }
                (
                    session.clone(),
                    agent.role.as_str(),
                    subagent::status(&agent.status),
                )
            } else {
                let tool = entry.tool.as_ref()?;
                let (_, session) = subagent::task_link(tool)?;
                // A task caption can include the logical target or private arguments.
                (session, "Субагент", subagent::task_status(tool))
            };
            if session.session_id.is_nil() {
                return None;
            }
            Some(Offer {
                row,
                session,
                title: super::title(title).unwrap_or_else(|| "Субагент".into()),
                active: match status {
                    "running" | "waiting_approval" | "waiting_input" => Some(true),
                    "completed" | "failed" | "cancelled" | "idle" => Some(false),
                    _ => None,
                },
            })
        })
        .collect()
}

impl Links {
    pub(super) fn new(summaries: bool) -> Self {
        Self {
            summaries,
            ..Default::default()
        }
    }

    pub(super) fn expose(&mut self, watch: Uuid, offers: Vec<Offer>, messages: &mut [Message]) {
        for offer in offers {
            let mut binding = self
                .bindings
                .iter()
                .position(|b| b.session == offer.session)
                .and_then(|i| self.bindings.remove(i))
                .unwrap_or_else(|| Binding {
                    id: Uuid::new_v4(),
                    session: offer.session,
                    active: false,
                    older: None,
                });
            // A background spawn acknowledgement doesn't settle the live child.
            if let Some(active) = offer.active {
                binding.active = active;
            }
            messages[offer.row].child = Some(ChildLink {
                watch,
                id: binding.id,
                title: offer.title,
            });
            self.bindings.push_front(binding);
            self.bindings.truncate(MAX_LINKS);
        }
    }

    fn binding(&mut self, id: Uuid) -> Result<&mut Binding, Error> {
        self.bindings
            .iter_mut()
            .find(|b| b.id == id)
            .ok_or(Error::Stale)
    }
}

impl Chats {
    pub(super) fn read_child(
        &self,
        chat: &str,
        watch: Uuid,
        id: Uuid,
        before: Option<usize>,
    ) -> Result<ChildPage, Error> {
        self.resolve(chat)?;
        let (dir, cursor, summaries) = self.tools.with_children(chat, watch, |links| {
            let summaries = links.summaries;
            let binding = links.binding(id)?;
            let cursor = match before {
                None => None,
                Some(before) => Some(
                    binding
                        .older
                        .as_ref()
                        .filter(|at| at.before == before)
                        .ok_or(Error::Stale)?
                        .clone(),
                ),
            };
            Ok((binding.session.session_dir.clone(), cursor, summaries))
        })?;
        // The RPC worker holds no registry lock across a Core read. No resume,
        // runtime subscription, pending prompts or writer for the child.
        let page = match cursor.as_ref() {
            None => self.api.initial_history_page(&dir),
            Some(at) => self.api.mobile_archive_page(&dir, at),
        }
        .map_err(|_| Error::Unavailable)?;
        let revision = page.revision.clone();
        let (mut page, offers) = projection::child_page(page, cursor.as_ref(), summaries)?;
        self.tools.with_children(chat, watch, |links| {
            let binding = links.binding(id)?;
            if cursor.is_some() && binding.older != cursor {
                return Err(Error::Stale);
            }
            binding.older = page.older.map(|before| AppTranscriptCursor {
                revision,
                before,
                base: None,
            });
            page.active = binding.active;
            links.expose(watch, offers, &mut page.messages);
            Ok(page)
        })
    }
}
