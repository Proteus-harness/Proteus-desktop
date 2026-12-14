//! Tool previews live only for a watch and only for the projected rows. Reading
//! one never reopens a file or runs a command on the computer.
use super::super::tool_row::{displayed_patch, tool_args};
use crate::{tool_display, transcript::Entry};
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
}

pub(super) struct Watch<'a> {
    registry: &'a Registry,
    id: Uuid,
}

impl Registry {
    pub(super) fn watch(&self, chat: &str) -> Watch<'_> {
        let id = Uuid::new_v4();
        self.0.lock().unwrap().insert(
            id,
            Window {
                chat: chat.to_owned(),
                rows: HashMap::new(),
            },
        );
        Watch { registry: self, id }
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

impl Watch<'_> {
    pub(super) fn update(&self, entries: &[Entry], indices: &[usize], messages: &mut [Message]) {
        let mut rows = HashMap::new();
        for (&index, message) in indices.iter().zip(messages) {
            let (Some(tool), Some(layout)) = (&entries[index].tool, &mut message.tool_layout)
            else {
                continue;
            };
            if matches!(
                tool.name.as_str(),
                "request_user_input" | "ask_user_question" | "request_permissions"
            ) || tool.args["is_secret"] == true
                || tool.args["secret"] == true
                || tool_args(tool)["is_secret"] == true
                || tool_args(tool)["secret"] == true
            {
                continue;
            }
            layout.watch = Some(self.id);
            rows.insert(message.id.clone(), Arc::downgrade(tool));
        }
        if let Some(window) = self.registry.0.lock().unwrap().get_mut(&self.id) {
            window.rows = rows;
        }
    }
}

impl Drop for Watch<'_> {
    fn drop(&mut self) {
        self.registry.0.lock().unwrap().remove(&self.id);
    }
}

fn excerpt(value: &str, truncated: &mut bool) -> String {
    let end = value.floor_char_boundary((16 * 1024).min(value.len()));
    *truncated |= end < value.len();
    value[..end].trim_end().to_owned()
}

fn preview(tool: &AppTranscriptTool) -> ToolDetail {
    let args = tool_args(tool);
    let paths = tool_display::path_list_preview(&tool.name, args);
    // Do not fall back to arbitrary string arguments (e.g. headers or environment).
    let subject = displayed_patch(tool).or(paths.as_deref()).or_else(|| {
        let key = tool_display::subject_key(&tool.name, args)?;
        match key {
            "cmd" | "command" | "path" | "file_path" | "query" | "pattern" | "code" => {
                args.get(key)?.as_str()
            }
            "url" => args
                .get(key)?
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
