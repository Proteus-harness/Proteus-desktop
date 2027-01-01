//! Tool previews live only for a watch and only for the projected rows. Reading
//! one never reopens a file or runs a command on the computer.
use super::super::patch::displayed_patch;
use crate::tool_display;
use crate::transcript::{Entry, tool_args};
use proteus_contracts::app_protocol::AppTranscriptTool;
use proteus_remote::{Error, Message, ToolDetail};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, Weak},
};
use uuid::Uuid;

#[derive(Default)]
pub(super) struct Registry(Mutex<HashMap<Uuid, Window>>);

struct Window {
    chat: String,
    rows: HashMap<String, Weak<AppTranscriptTool>>,
    children: super::children::Links,
    history: async_channel::Sender<super::projection::Read>,
}

pub(super) struct Watch<'a> {
    registry: &'a Registry,
    pub(super) id: Uuid,
    pub(super) requests: async_channel::Receiver<super::projection::Read>,
}

impl Registry {
    #[cfg(test)]
    pub(super) fn watch(&self, chat: &str) -> Watch<'_> {
        self.watch_with_summaries(chat, false)
    }

    pub(super) fn watch_with_summaries(&self, chat: &str, summaries: bool) -> Watch<'_> {
        let id = Uuid::new_v4();
        let (history, requests) = async_channel::bounded(1);
        self.0.lock().unwrap().insert(
            id,
            Window {
                chat: chat.to_owned(),
                rows: HashMap::new(),
                children: super::children::Links::new(summaries),
                history,
            },
        );
        Watch {
            registry: self,
            id,
            requests,
        }
    }

    pub(super) fn with_children<T>(
        &self,
        chat: &str,
        watch: Uuid,
        f: impl FnOnce(&mut super::children::Links) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let mut windows = self.0.lock().unwrap();
        let window = windows
            .get_mut(&watch)
            .filter(|w| w.chat == chat)
            .ok_or(Error::Stale)?;
        f(&mut window.children)
    }

    pub(super) fn history(
        &self,
        chat: &str,
        cursor: proteus_remote::HistoryCursor,
    ) -> Result<super::projection::Source, Error> {
        let (reply, rx) = std::sync::mpsc::sync_channel(1);
        // Never hold the registry lock across the read or a Core round trip.
        self.0
            .lock()
            .unwrap()
            .get(&cursor.watch)
            .filter(|w| w.chat == chat)
            .ok_or(Error::Stale)?
            .history
            .try_send(super::projection::Read { cursor, reply })
            .map_err(|_| Error::Busy)?;
        rx.recv_timeout(std::time::Duration::from_secs(3))
            .map_err(|_| Error::Unavailable)?
    }

    pub(super) fn read(&self, chat: &str, watch: Uuid, row: &str) -> Result<ToolDetail, Error> {
        let tool = self
            .0
            .lock()
            .unwrap()
            .get(&watch)
            .filter(|window| window.chat == chat)
            .and_then(|window| window.rows.get(row))
            .and_then(Weak::upgrade)
            .ok_or(Error::NotFound)?;
        Ok(preview(&tool))
    }
}

pub(super) fn safe(tool: &AppTranscriptTool) -> bool {
    !matches!(
        tool.name.as_str(),
        "request_user_input" | "ask_user_question" | "request_permissions"
    ) && [&tool.args, tool_args(tool)].iter().all(|args| {
        ["is_secret", "secret"]
            .iter()
            .all(|key| args.get(*key).is_none_or(|v| v.as_bool() == Some(false)))
    })
}

impl Watch<'_> {
    pub(super) fn update(&self, entries: &[Entry], indices: &[usize], messages: &mut [Message]) {
        let offers = super::children::offers(entries, indices, messages);
        let mut rows = HashMap::new();
        for (&index, message) in indices.iter().zip(&mut *messages) {
            let (Some(tool), Some(layout)) = (&entries[index].tool, &mut message.tool_layout)
            else {
                continue;
            };
            // Task results may contain internal thread IDs or session paths.
            if !safe(tool) || crate::transcript::subagent::is_task(tool) {
                continue;
            }
            layout.watch = Some(self.id);
            rows.insert(message.id.clone(), Arc::downgrade(tool));
        }
        if let Some(window) = self.registry.0.lock().unwrap().get_mut(&self.id) {
            window.rows = rows;
            window.children.expose(self.id, offers, messages);
        }
    }
}

impl Drop for Watch<'_> {
    fn drop(&mut self) {
        self.registry.0.lock().unwrap().remove(&self.id);
    }
}

fn excerpt(value: &str, truncated: &mut bool) -> String {
    let end = value.floor_char_boundary(40_000.min(value.len()));
    *truncated |= end < value.len();
    value[..end].to_owned()
}

fn preview(tool: &AppTranscriptTool) -> ToolDetail {
    let args = tool_args(tool);
    let paths = tool_display::path_list_preview(&tool.name, args);
    // Do not fall back to arbitrary string arguments (e.g. headers or environment).
    let subject = displayed_patch(tool).or(paths.as_deref()).or_else(|| {
        let (key, value) = tool_display::subject(&tool.name, args)?;
        match key {
            "cmd" | "command" | "path" | "file_path" | "query" | "pattern" | "code" => {
                value.as_str()
            }
            "url" => value
                .as_str()?
                .split(['?', '#'])
                .next()
                .filter(|v| !v.contains('@')),
            _ => None,
        }
    });
    let mut truncated = false;
    let subject = excerpt(subject.unwrap_or_default(), &mut truncated);
    let output = excerpt(tool.result.as_deref().unwrap_or_default(), &mut truncated);
    ToolDetail {
        subject,
        output,
        truncated,
    }
}

#[test]
fn detail_preserves_copyable_whitespace_and_never_splits_a_codepoint() {
    let mut truncated = false;
    assert_eq!(excerpt("body  \n", &mut truncated), "body  \n");
    assert!(!truncated);
    let prefix = "x".repeat(39_999);
    assert_eq!(excerpt(&format!("{prefix}я"), &mut truncated), prefix);
    assert!(truncated);
}
