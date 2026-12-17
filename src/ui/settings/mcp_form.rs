//! Form of a profile MCP server inside its row on the MCP page: the main
//! fields, the rarely needed ones folded, and the removal of the server.
//! Its text editors live in `mcp_editors`.

use crate::ui::kit::ButtonLabel as _;
use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use proteus_contracts::domain::ConfiguredMcpServerConfig;

use super::SettingsView;
use super::widgets::{
    MenuOption, changed_dot, described, disclosure, hashed_id, nested, nested_group, select_menu_in,
};
use crate::settings::mcp::{McpProblem, McpText, SAFETY_TITLES, mcp_text, safety_title};
use crate::ui::kit::{self, RowFit};
use crate::ui::kit::Hint as _;

const MAIN: [McpText; 5] = [
    McpText::Name,
    McpText::Command,
    McpText::Args,
    McpText::Cwd,
    McpText::Env,
];
pub(super) const ADVANCED: [McpText; 4] = [
    McpText::EnvAllowlist,
    McpText::TimeoutMs,
    McpText::MaxResponseBytes,
    McpText::ProtocolVersion,
];

/// Title, tooltip and profile key of a text field.
pub(super) fn describe_field(field: McpText) -> (&'static str, &'static str, &'static str) {
    match field {
        McpText::Name => (
            "Имя",
            "Имя сервера в профиле. Инструменты сервера называются имя__инструмент.",
            "name",
        ),
        McpText::Command => (
            "Команда",
            "Программа, которая запускает сервер; без пути ищется в PATH.",
            "command",
        ),
        McpText::Args => (
            "Аргументы",
            "JSON-массив строк. Пробелы и пустые строки сохраняются; пустой список — [].",
            "args",
        ),
        McpText::Cwd => (
            "Рабочая папка",
            "Папка запуска сервера. Относительный путь считается от рабочей папки агента, пустое поле — она сама.",
            "cwd",
        ),
        McpText::Env => (
            "Переменные окружения",
            "JSON-объект со строковыми значениями. Повторные имена запрещены; пустой набор — {}.",
            "env",
        ),
        McpText::EnvAllowlist => (
            "Наследуемые переменные",
            "Имена переменных окружения агента, которые сервер получит вдобавок к базовым вроде PATH, по одному на строку.",
            "env_allowlist",
        ),
        McpText::TimeoutMs => (
            "Тайм-аут, мс",
            "Сколько ждать ответа сервера. Пустое поле — значение runtime по умолчанию.",
            "timeout_ms",
        ),
        McpText::MaxResponseBytes => (
            "Предел ответа, байт",
            "Наибольший размер ответа сервера. Пустое поле — значение runtime по умолчанию.",
            "max_response_bytes",
        ),
        McpText::ProtocolVersion => (
            "Версия протокола",
            "Версия MCP, которую клиент предлагает серверу при подключении.",
            "protocol_version",
        ),
    }
}

pub(super) const SAFETY: (&str, &str) = ("Безопасность", "safety");
pub(super) const PARALLEL: (&str, &str) = ("Параллельные вызовы", "supports_parallel_tool_calls");

fn is_short(field: McpText) -> bool {
    matches!(field, McpText::TimeoutMs | McpText::MaxResponseBytes)
}

/// Title of a form row with its tooltip and the mark of an unsaved edit.
fn row_title(
    id: ElementId,
    title: &'static str,
    about: &'static str,
    key: &'static str,
    changed: bool,
    cx: &App,
) -> Div {
    h_flex()
        .min_w_0()
        .gap_1()
        .items_center()
        .child(described(
            id,
            title.into(),
            Some(about.into()),
            Some(format!("tools.mcp_servers.{key}").into()),
            cx,
        ))
        .when(changed, |title| title.child(changed_dot(cx)))
}

/// Rows one under another, divided by hairlines.
fn stacked(rows: Vec<AnyElement>, cx: &App) -> Div {
    use crate::ui::kit::RowRule as _;
    v_flex().children(
        rows.into_iter()
            .enumerate()
            .map(|(ix, row)| div().when(ix > 0, |cell| cell.row_rule(cx)).child(row)),
    )
}

impl SettingsView {
    /// Fields of the profile server at `ix`, the rarely needed ones folded,
    /// and its removal.
    pub(super) fn mcp_form(
        &self,
        ix: usize,
        server: &ConfiguredMcpServerConfig,
        problems: &[McpProblem],
        cx: &Context<Self>,
    ) -> AnyElement {
        let row = self.mcp_rows.at(ix);
        let saved = self.draft.mcp_baseline(&self.baseline, ix);
        let text_row = |field: McpText| self.mcp_text_row(ix, field, server, saved, problems, cx);
        let mut rows: Vec<AnyElement> = MAIN.into_iter().map(&text_row).collect();
        rows.push(self.mcp_safety_row(ix, server, saved, cx));

        let key = row.advanced();
        let changed = saved.is_some_and(|saved| {
            saved.supports_parallel_tool_calls != server.supports_parallel_tool_calls
                || ADVANCED
                    .into_iter()
                    .any(|field| mcp_text(saved, field) != mcp_text(server, field))
        });
        let header = disclosure(
            hashed_id("mcp-advanced", &row),
            self.is_open(&key),
            format!("Дополнительно · {}", ADVANCED.len() + 1),
            changed,
            Self::toggler(key.clone(), cx),
            cx,
        );
        let content = self.reveal(&key, cx, || {
            let advanced = std::iter::once(self.mcp_parallel_row(ix, server, saved, cx))
                .chain(ADVANCED.into_iter().map(&text_row))
                .collect();
            nested(stacked(advanced, cx)).into_any_element()
        });
        rows.push(nested_group(header, content, cx).into_any_element());
        rows.push(
            h_flex()
                .px_4()
                .py_2()
                .justify_end()
                .child(
                    kit::button(hashed_id("mcp-remove", &row))
                        .icon(Lucide::Trash)
                        .faded_label("Удалить сервер")
                        .quiet(cx)
                        .xsmall()
                        .hint("Убрать сервер из профиля при сохранении", cx)
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.remove_mcp_server(row, cx)),
                        ),
                )
                .into_any_element(),
        );
        nested(stacked(rows, cx)).into_any_element()
    }

    fn mcp_text_row(
        &self,
        ix: usize,
        field: McpText,
        server: &ConfiguredMcpServerConfig,
        saved: Option<&ConfiguredMcpServerConfig>,
        problems: &[McpProblem],
        cx: &Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let row = self.mcp_rows.at(ix);
        let form = self.editors.mcp.get(&row);
        let short = is_short(field);
        let fit = if field.is_multiline() {
            RowFit::Below
        } else if short {
            RowFit::Fixed
        } else {
            RowFit::Fill
        };
        let control = self.text_control(form.and_then(|form| form.inputs.get(&field)), short, cx);
        let error = form
            .and_then(|form| form.errors.get(&field).cloned())
            .or_else(|| {
                problems
                    .iter()
                    .find(|problem| problem.index == ix && problem.field == field)
                    .map(|problem| problem.message.into())
            });
        let control = v_flex()
            .gap_1()
            .map(|column| {
                if short {
                    column.items_end()
                } else {
                    column.w_full()
                }
            })
            .child(control)
            .children(error.map(|error| {
                div()
                    .text_xs()
                    .text_color(crate::ui::theme::danger_text(&theme))
                    .child(error)
            }));
        let (title, about, key) = describe_field(field);
        let changed = saved.is_some_and(|saved| mcp_text(saved, field) != mcp_text(server, field));
        let title = row_title(
            hashed_id("mcp-field", &(row, key)),
            title,
            about,
            key,
            changed,
            cx,
        );
        self.spotted(&row.field(key), kit::settings_row(title, control, fit), cx)
    }

    fn mcp_safety_row(
        &self,
        ix: usize,
        server: &ConfiguredMcpServerConfig,
        saved: Option<&ConfiguredMcpServerConfig>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let row = self.mcp_rows.at(ix);
        let options = SAFETY_TITLES
            .iter()
            .map(|(safety, title)| MenuOption {
                label: (*title).into(),
                value: safety.clone(),
                checked: *safety == server.safety,
            })
            .collect();
        let menu = select_menu_in(
            hashed_id("mcp-safety", &row),
            safety_title(&server.safety),
            options,
            self.draft_choice(cx, move |this, safety, _, cx| {
                this.update_draft(cx, |draft| {
                    draft.edit_mcp(ix, |server| server.safety = safety)
                })
            }),
        );
        let title = row_title(
            hashed_id("mcp-field", &(row, "safety")),
            SAFETY.0,
            "Класс действий инструментов сервера для политики подтверждений. Для MCP «Только чтение» и «Пишет файлы» считаются как «Запускает команды».",
            SAFETY.1,
            saved.is_some_and(|saved| saved.safety != server.safety),
            cx,
        );
        self.spotted(&row.field(SAFETY.1), kit::settings_row(title, menu, RowFit::Fixed), cx)
    }

    fn mcp_parallel_row(
        &self,
        ix: usize,
        server: &ConfiguredMcpServerConfig,
        saved: Option<&ConfiguredMcpServerConfig>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let row = self.mcp_rows.at(ix);
        let parallel = server.supports_parallel_tool_calls;
        let switch = kit::switch(hashed_id("mcp-parallel", &row))
            .checked(parallel)
            .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                let checked = *checked;
                let Some(ix) = this.mcp_rows.index(row) else {
                    return;
                };
                this.update_draft(cx, |draft| {
                    draft.edit_mcp(ix, |server| server.supports_parallel_tool_calls = checked)
                });
            }));
        let title = row_title(
            hashed_id("mcp-field", &(row, "parallel")),
            PARALLEL.0,
            "Модель может вызывать инструменты сервера одновременно. Инструменты с пометкой readOnlyHint параллельны и без этого.",
            PARALLEL.1,
            saved.is_some_and(|saved| saved.supports_parallel_tool_calls != parallel),
            cx,
        );
        self.spotted(
            &row.field(PARALLEL.1),
            kit::settings_row(title, switch, RowFit::Fixed),
            cx,
        )
    }
}
