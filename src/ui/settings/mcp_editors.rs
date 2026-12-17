//! Text editors of the profile MCP server forms. Retained inputs follow the
//! same local row identity as the disclosure and search destination.

use std::collections::HashMap;

use gpui_kit::*;
use proteus_contracts::domain::ConfiguredMcpServerConfig;
use proteus_contracts::domain::mcp_protocol_version;

use super::editors::TextInput;
use super::{SettingsView, mcp_rows::Id};
use crate::settings::mcp::{McpText, mcp_text};

pub(super) struct McpForm {
    pub inputs: HashMap<McpText, TextInput>,
    /// Text that does not parse; the draft keeps the last valid value.
    pub errors: HashMap<McpText, SharedString>,
    pub last_edit: Option<u64>,
    subscriptions: Vec<Subscription>,
}

impl McpForm {
    pub fn has_errors(&self) -> bool {
        !self.errors.is_empty()
    }
}

fn placeholder(field: McpText) -> String {
    match field {
        McpText::Name => "Имя сервера".into(),
        McpText::Command => "Например, npx".into(),
        McpText::Args => r#"["--stdio"]"#.into(),
        McpText::Cwd => "Рабочая папка агента".into(),
        McpText::Env => r#"{"KEY": "VALUE"}"#.into(),
        McpText::EnvAllowlist => "Имя переменной на строку".into(),
        McpText::TimeoutMs | McpText::MaxResponseBytes => "По умолчанию".into(),
        McpText::ProtocolVersion => mcp_protocol_version(),
    }
}

impl SettingsView {
    /// Builds editors for the open profile servers that lack them.
    pub(super) fn prepare_mcp_forms(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for (ix, server) in self.draft.addons.mcp_servers.iter().enumerate() {
            let row = self.mcp_rows.at(ix);
            if self.editors.mcp.contains_key(&row) || !self.is_open(&row.key()) {
                continue;
            }
            let mut form = McpForm {
                inputs: HashMap::new(),
                errors: HashMap::new(),
                last_edit: None,
                subscriptions: Vec::new(),
            };
            for (field, _) in McpText::grouped() {
                let (input, subscription) = TextInput::bind(
                    mcp_text(server, field),
                    placeholder(field),
                    field.is_multiline(),
                    false,
                    window,
                    cx,
                    move |this, text, cx| this.mcp_text_changed(row, field, text, cx),
                );
                form.inputs.insert(field, input);
                form.subscriptions.push(subscription);
            }
            self.editors.mcp.insert(row, form);
        }
    }

    pub(super) fn mcp_text_changed(
        &mut self,
        row: Id,
        field: McpText,
        text: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(ix) = self.mcp_rows.index(row) else {
            return;
        };
        let mut result: Result<(), String> = Ok(());
        self.update_draft(cx, |draft| result = draft.set_mcp_text(ix, field, text));
        if let Some(form) = self.editors.mcp.get_mut(&row) {
            form.last_edit = Some(self.edit_revision);
            match result {
                Ok(()) => form.errors.remove(&field),
                Err(error) => form.errors.insert(field, error.into()),
            };
        }
    }

    /// Share the position reconciliation between disclosure keys and raw forms.
    pub(super) fn remap_mcp_editors(&mut self, before: &[ConfiguredMcpServerConfig]) {
        let after = &self.draft.addons.mcp_servers;
        if before == after {
            return;
        }
        self.mcp_rows.reconcile(before, after, |row, stays| {
            self.editors.mcp.remove(&row);
            if !stays {
                self.open.remove(&row.key());
                self.open.remove(&row.advanced());
            }
        });
    }

    pub(super) fn remove_mcp_server(&mut self, row: Id, cx: &mut Context<Self>) {
        let Some(ix) = self.mcp_rows.index(row) else {
            return;
        };
        self.open.remove(&row.key());
        self.open.remove(&row.advanced());
        self.editors.mcp.remove(&row);
        self.mcp_rows.remove(ix);
        self.update_draft(cx, |draft| draft.remove_mcp(ix));
    }
}
