//! MCP page: servers of the profile and of packages. Profile servers are
//! added and edited in place (`mcp_form`), package servers only switch on
//! and off; tools and errors come from the discovery of the saved assembly.

use crate::ui::kit::ButtonLabel as _;
use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::*;
use gpui_kit::*;
use proteus_contracts::app_protocol::addons::AppMcpServerState;

use super::addons::AddonsState;
use super::mcp_editors::McpForm;
use super::widgets::{
    Tone, card, chip, disclosure, hashed_id, mono_line, nested_group, note, section,
};
use super::{SettingsView, spot};
use crate::settings::addons::{McpServer, mcp_servers};
use crate::settings::catalog::{find_tool, plural};
use crate::settings::mcp::{McpProblem, mcp_problems};
use crate::ui::kit;
use crate::ui::kit::Hint as _;
use crate::ui::prefs;

/// Disclosure key of a server, also opened from the Tools page.
pub(super) fn mcp_key(server: &str) -> String {
    format!("mcp:{server}")
}

/// Disclosure key of the folded fields of a profile server.
pub(super) fn mcp_advanced_key(server: &str) -> String {
    format!("mcp-advanced:{server}")
}

impl SettingsView {
    pub(super) fn mcp_page(&self, cx: &Context<Self>) -> Vec<AnyElement> {
        let mut parts: Vec<AnyElement> = self.addons_notice(cx).into_iter().collect();
        let problems = std::cell::OnceCell::new();
        let mut enabled = 0;
        let servers = mcp_servers(&self.draft, self.addons());
        let mut rows = Vec::with_capacity(servers.size_hint().0.max(1));
        for server in servers {
            let (name, _) = server.label();
            let on = self.draft.mcp_enabled(name);
            enabled += usize::from(on);
            rows.push(self.mcp_row(server, on, &problems, cx));
        }
        let count = rows.len();
        if rows.is_empty() {
            if matches!(self.addons, AddonsState::Loading { .. }) {
                return parts;
            }
            rows.push(
                note(
                    "Серверов нет. Добавьте свой сервер или подключите пакет в разделе «Пакеты».",
                    cx,
                )
                .into_any_element(),
            );
        }
        let add = kit::button("mcp-add")
            .icon(Lucide::Plus)
            .faded_label("Добавить сервер")
            .quiet(cx)
            .xsmall()
            .hint("Новая запись [[tools.mcp_servers]] профиля", cx)
            .on_click(cx.listener(|this, _, _, cx| this.add_mcp_server(cx)));
        parts.push(
            section(
                if count > 1 {format!("Серверы · {enabled} из {count}")} else {"Серверы".into()},
                Some(
                    "Включённый сервер запускается при сборке агента и отдаёт ему свои инструменты."
                        .into(),
                ),
                Some(add.into_any_element()),
                card(rows, cx),
                cx,
            )
            .into_any_element(),
        );
        parts
    }

    /// Appends a profile server and opens its form.
    fn add_mcp_server(&mut self, cx: &mut Context<Self>) {
        let mut name = String::new();
        self.update_draft(cx, |draft| {
            let ix = draft.add_mcp();
            name = draft.addons.mcp_servers[ix].name.clone();
        });
        let key = mcp_key(&name);
        if !self.is_open(&key) {
            self.toggle_open(&key, cx);
        }
    }

    fn mcp_row(
        &self,
        server: McpServer,
        on: bool,
        diagnostics: &std::cell::OnceCell<Vec<McpProblem>>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let (server_name, package) = server.label();
        let state = server.state(self.addons());
        let configured = match server {
            McpServer::Profile(ix, entry) => Some((ix, entry)),
            McpServer::Package(..) => None,
        };
        let key = mcp_key(server_name);
        let open = self.is_open(&key);
        let problems = || diagnostics.get_or_init(|| mcp_problems(&self.draft, self.addons()));
        let changed = on != self.baseline.mcp_enabled(server_name)
            || configured.is_some_and(|(ix, configured)| {
                self.draft.mcp_baseline(&self.baseline, ix) != Some(configured)
            });
        let origin = match (configured, package) {
            (Some(_), _) => "профиль".to_string(),
            (None, Some(package)) => format!("пакет {package}"),
            (None, None) => "пакет".to_string(),
        };
        let mut chips = vec![chip(origin, Tone::Muted, cx)];
        if configured.is_some_and(|(ix, _)| {
            self.editors.mcp.get(&ix).is_some_and(McpForm::has_errors)
                || problems().iter().any(|problem| problem.index == ix)
        }) {
            chips.push(chip("нужно исправить", Tone::Danger, cx));
        }
        match state {
            Some(state) if state.error.is_some() => chips.push(chip("ошибка", Tone::Danger, cx)),
            Some(state) if state.enabled => chips.push(chip(
                plural(
                    state.tools.len(),
                    "инструмент",
                    "инструмента",
                    "инструментов",
                ),
                Tone::Success,
                cx,
            )),
            // Off in the saved assembly though the profile allows it.
            Some(_) if self.baseline.mcp_enabled(server_name) => chips.push(chip(
                package.map_or("не запущен".to_string(), |package| {
                    format!("пакет {package} выключен")
                }),
                Tone::Warning,
                cx,
            )),
            _ => {}
        }
        let line = disclosure(
            hashed_id("mcp", &key),
            open,
            div().flex_1().min_w_0().child(crate::ui::fade::caption(
                hashed_id("mcp-name", &key),
                server_name.to_string(),
            )),
            changed,
            Self::toggler(key.clone(), cx),
            cx,
        );
        let name = server_name.to_string();
        let switch = kit::switch(hashed_id("mcp-switch", &key))
            .checked(on)
            .hint(
                if on {
                    "Выключить сервер"
                } else {
                    "Включить сервер"
                },
                cx,
            )
            .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                cx.stop_propagation();
                let checked = *checked;
                this.update_draft(cx, |draft| draft.set_mcp(&name, checked));
            }));
        // The whole row is one hover target, so the switch sits inside it.
        let header = line.children(chips).child(switch);
        let content = self.reveal(&key, cx, || {
            let form = configured.map(|(ix, entry)| self.mcp_form(ix, entry, problems(), cx));
            self.mcp_details(state, configured.is_some(), v_flex().children(form), cx)
        });
        nested_group(
            self.spotted(&spot::mcp(server_name), header.into_any_element(), cx),
            content,
            cx,
        )
    }

    fn mcp_details(
        &self,
        state: Option<&AppMcpServerState>,
        configured: bool,
        mut content: Div,
        cx: &Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let Some(state) = state else {
            return content.into_any_element();
        };
        if let Some(error) = &state.error {
            content = content.child(
                div()
                    .px_4()
                    .pb_2()
                    .text_sm()
                    .text_color(crate::ui::theme::danger_text(&theme))
                    .child(error.clone()),
            );
        } else if !state.enabled {
            content = content.child(note(
                "Сервер выключен: сборка его не запускала, инструменты неизвестны.",
                cx,
            ));
        } else if state.tools.is_empty() {
            content = content.child(note("Сервер не сообщил инструментов.", cx));
        } else if configured {
            content = content.child(
                div()
                    .px_4()
                    .py_1()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child("Инструменты сохранённой сборки"),
            );
        }
        let snapshot = self.snapshot();
        for name in &state.tools {
            let safety = snapshot
                .and_then(|snapshot| find_tool(snapshot, name))
                .map(|tool| chip(tool.safety.clone(), Tone::Muted, cx));
            content = content.child(
                h_flex()
                    .pl(prefs::scaled(40.))
                    .pr_4()
                    .py_1p5()
                    .gap_2()
                    .items_center()
                    .child(mono_line(name.clone(), cx).text_sm().flex_1())
                    .children(safety),
            );
        }
        content.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{mcp_advanced_key, mcp_key};

    #[test]
    fn advanced_fields_do_not_share_a_disclosure_with_a_named_server() {
        assert_ne!(mcp_advanced_key("tools"), mcp_key("tools:advanced"));
        assert_ne!(
            mcp_advanced_key("package:tools"),
            mcp_key("package:tools:advanced")
        );
    }
}
