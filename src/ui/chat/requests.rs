use crate::ui::kit::ButtonLabel as _;
use std::borrow::Cow;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::menu::PopupMenuItem;
use gpui_kit::component::*;
use gpui_kit::*;
use proteus_contracts::app_protocol::{AppApprovalRequest, AppPendingRequests};
use proteus_contracts::contracts::ApprovalCacheScope;
use proteus_contracts::domain::ToolSafety;
use serde::ser::{Serialize, SerializeMap, Serializer};
use serde_json::{Map, Value};

use super::Chat;
use super::activity_dock::ActivityId;
use crate::tool_display;
use crate::ui::fade::faded;
use crate::ui::format;
use crate::ui::kit::{self, Hint as _};
use crate::ui::prefs;

const PREVIEW_LINES: usize = 24;
const PREVIEW_CHARS: usize = 6_000;
const JUSTIFICATION: &str = "justification";

impl Chat {
    /// The selected approval keeps its action bar when its preview is folded.
    pub(super) fn render_pending_approval(
        &self,
        activity: &ActivityId,
        expanded: bool,
        preview_visible: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<(Option<AnyElement>, AnyElement)> {
        let ActivityId::Approval(id) = activity else {
            return None;
        };
        let pending = self.session.pending.as_ref()?;
        let request = pending
            .approvals
            .iter()
            .find(|item| &item.approval_id == id)?;
        let preview = preview_visible.then(|| render_approval_preview(request, window, cx));
        if self.approvals_in_flight.contains(id) || !self.session.connected {
            let actions = if self.approvals_in_flight.contains(id) {
                sending("Передаю решение…", cx)
            } else {
                h_flex()
                    .px_3()
                    .py_2()
                    .justify_end()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child("Решение можно отправить после подключения")
                    .into_any_element()
            };
            return Some((preview, actions));
        }
        let identical = grouped_approval_ids(request, &pending.approvals);
        let show_shortcut = expanded
            && self.composer_blank
            && self.attachments.is_empty()
            && !self.attachments_loading;
        let actions = render_approval_actions(request, identical, expanded, show_shortcut, cx);
        Some((preview, actions))
    }

    pub(super) fn render_question(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let request = self.session.pending_user_input(id)?;
        if self.answers_in_flight.contains(id) {
            return Some(sending("Отправляю ответ…", cx));
        }
        Some(self.user_input.render_user_input(request, window, cx))
    }
}

fn sending(text: &'static str, cx: &App) -> AnyElement {
    h_flex()
        .px_3()
        .py_2()
        .gap_2()
        .justify_end()
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .child(crate::ui::motion::Spinner::new().small())
        .child(text)
        .into_any_element()
}

/// Only the hash lives in Recent. Approvals and questions have separate ID spaces.
#[derive(PartialEq, Eq, Hash)]
enum RequestCard<'a> {
    Approval(&'a str),
    Question(&'a str),
}

impl RequestCard<'_> {
    fn key(self) -> u64 {
        let mut hasher = DefaultHasher::new();
        self.hash(&mut hasher);
        hasher.finish()
    }
}

pub(super) fn request_fresh(activity: &ActivityId, chat: &Chat) -> bool {
    let card = match activity {
        ActivityId::Approval(id) => RequestCard::Approval(id),
        ActivityId::Question(id) => RequestCard::Question(id),
        ActivityId::Extension(_) => return false,
    };
    chat.fresh_requests.is_fresh(card.key())
}

/// Skip unchanged positions without hashing. A moved card may still be
/// anywhere in the old snapshot, including an already matched position.
pub(super) fn new_request_keys(
    pending: &AppPendingRequests,
    shown: Option<&AppPendingRequests>,
) -> impl Iterator<Item = u64> {
    let mut aligned = shown.into_iter().flat_map(request_cards);
    request_cards(pending).filter_map(move |card| {
        if aligned.next().is_some_and(|old| old == card) {
            return None;
        }
        let key = card.key();
        (!shown.is_some_and(|old| request_cards(old).any(|item| item.key() == key))).then_some(key)
    })
}

fn request_cards(pending: &AppPendingRequests) -> impl Iterator<Item = RequestCard<'_>> {
    let approvals = pending
        .approvals
        .iter()
        .map(|request| RequestCard::Approval(&request.approval_id));
    let inputs = pending
        .user_inputs
        .iter()
        .map(|request| RequestCard::Question(&request.request_id));
    approvals.chain(inputs)
}

/// Details sit inside the shared composer surface, without nested frames.
pub(super) fn panel_card(_: &App) -> Div {
    v_flex().p_3().gap_3()
}

/// What a tool asks to do, as the approval shows it.
pub(super) fn approval_icon(request: &AppApprovalRequest) -> Lucide {
    let kind = request
        .preview
        .as_ref()
        .map(|preview| preview.kind.as_str());
    match (request.call.name.as_str(), kind) {
        (_, Some("command")) | ("exec_command" | "shell" | "write_stdin", _) => {
            Lucide::SquareTerminal
        }
        (_, Some("patch" | "write_file")) | ("apply_patch" | "write_file" | "edit_file", _) => {
            Lucide::FilePen
        }
        (name, _) if name.starts_with("web") => Lucide::Globe,
        _ => Lucide::ShieldAlert,
    }
}

fn turn_exec_grant(request: &AppApprovalRequest) -> bool {
    request.call.name == "request_permissions"
        && request.call.args["permissions"]
            .as_array()
            .is_some_and(|permissions| {
                !permissions.is_empty() && permissions.iter().all(|p| p == "escalated_exec")
            })
}

fn allow_label(request: &AppApprovalRequest) -> &'static str {
    if turn_exec_grant(request) {
        "Разрешить до конца хода"
    } else {
        "Разрешить один раз"
    }
}

// This is the requested path on the Core host, not a path to resolve on the client.
fn command_directory(request: &AppApprovalRequest) -> Option<std::path::PathBuf> {
    if !matches!(request.call.name.as_str(), "exec_command" | "shell") {
        return None;
    }
    Some(match request.call.args["workdir"].as_str() {
        Some(path) if !path.trim().is_empty() => request.cwd.join(path),
        _ => request.cwd.clone(),
    })
}

pub(super) fn approval_title(request: &AppApprovalRequest) -> &'static str {
    if turn_exec_grant(request) {
        return "Разрешить команды без песочницы?";
    }
    if matches!(request.call.name.as_str(), "exec_command" | "shell")
        && request.call.args["with_escalated_permissions"] == true
    {
        return "Выполнить команду без песочницы?";
    }
    match approval_icon(request) {
        Lucide::FilePen => "Изменить файлы?",
        Lucide::SquareTerminal => "Выполнить команду?",
        Lucide::Globe if request.call.name == "web_fetch" => "Открыть страницу?",
        Lucide::Globe => "Обратиться к сети?",
        _ => "Разрешить вызов?",
    }
}

pub(super) fn approval_source(request: &AppApprovalRequest) -> Option<&str> {
    request
        .origin
        .as_ref()?
        .label
        .as_deref()
        .map(str::trim)
        .filter(|label| !label.is_empty())
}

/// Why the tool asks: the agent's own justification, else the policy reason.
fn approval_reason(request: &AppApprovalRequest) -> Option<String> {
    let reason = request
        .call
        .args
        .get(JUSTIFICATION)
        .and_then(Value::as_str)
        .unwrap_or(&request.reason)
        .trim();
    if reason.starts_with("codex policy requires approval for tool") {
        return None;
    }
    (!reason.is_empty()).then(|| reason.to_owned())
}

/// The text worth reading before allowing: the server preview, the
/// tool's main argument or the other arguments.
fn approval_body(request: &AppApprovalRequest) -> Option<Cow<'_, str>> {
    if request.call.name == tool_display::APPLY_PATCH
        && let Some(patch) = tool_display::patch_text(&request.call.args)
    {
        return Some(Cow::Borrowed(patch));
    }
    if let Some(preview) = &request.preview {
        return preview.body.as_deref().map(Cow::Borrowed);
    }
    let args = &request.call.args;
    if turn_exec_grant(request)
        && args
            .as_object()?
            .keys()
            .all(|key| matches!(key.as_str(), "permissions" | JUSTIFICATION))
    {
        return Some(Cow::Borrowed(
            "До конца хода агент сможет запускать команды с доступом к сети и файлам вне проекта без повторного подтверждения.",
        ));
    }
    let subject = tool_display::subject(&request.call.name, args)
        .filter(|(key, _)| *key != JUSTIFICATION)
        .and_then(|(_, value)| value.as_str())
        .map(Cow::Borrowed);
    subject.or_else(|| approval_arguments(args).map(Cow::Owned))
}

/// Match serde_json's native removal order without copying any argument value.
fn approval_arguments(args: &Value) -> Option<String> {
    let object = args.as_object()?;
    if object.is_empty() {
        return None;
    }
    if !object.contains_key(JUSTIFICATION) {
        return serde_json::to_string_pretty(object).ok();
    }
    if object.len() == 1 {
        return None;
    }
    serde_json::to_string_pretty(&ApprovalArguments(object)).ok()
}

struct ApprovalArguments<'a>(&'a Map<String, Value>);

impl Serialize for ApprovalArguments<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let args = self.0;
        // A preserve_order build uses swap removal; a sorted map does not.
        // Apply the same operation to a key-only map, then borrow its values.
        let mut order: Map<String, Value> =
            args.keys().map(|key| (key.clone(), Value::Null)).collect();
        order.remove(JUSTIFICATION);
        let mut output = serializer.serialize_map(Some(order.len()))?;
        for key in order.keys() {
            output.serialize_entry(key, &args[key])?;
        }
        output.end()
    }
}

#[cfg(test)]
mod approval_arguments_tests {
    use super::{JUSTIFICATION, approval_arguments};
    use serde_json::Value;

    #[test]
    fn fallback_serializes_the_original_arguments_in_map_removal_order() {
        let args: Value = serde_json::from_str(
            r#"{"before":"строка","justification":{"ignored":true},"middle":[null,42],"after":"a\nb"}"#,
        ).unwrap();
        let mut expected = args.as_object().unwrap().clone();
        expected.remove(JUSTIFICATION);
        assert_eq!(
            approval_arguments(&args).unwrap(),
            serde_json::to_string_pretty(&expected).unwrap()
        );
        assert!(args.get(JUSTIFICATION).is_some());
        let plain = serde_json::json!({"nested":[false, {"name":"α"}]});
        assert_eq!(
            approval_arguments(&plain),
            serde_json::to_string_pretty(&plain).ok()
        );
        assert!(approval_arguments(&serde_json::json!({})).is_none());
        assert!(approval_arguments(&serde_json::json!({"justification":"why"})).is_none());
    }
}

/// Ways to allow without being asked again, as the server takes them.
fn cache_choices(request: &AppApprovalRequest) -> Vec<(&'static str, ApprovalCacheScope)> {
    // A turn grant must not look reusable even if a remote Core omits the spec.
    if turn_exec_grant(request) {
        return Vec::new();
    }
    let metadata = request.tool_spec.as_ref().map(|spec| &spec.metadata);
    let cache = metadata.and_then(|metadata| metadata.pointer("/approval/cache"));
    if cache
        .and_then(|cache| cache.get("disabled"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return Vec::new();
    }
    let command = matches!(
        request.call.name.as_str(),
        "exec_command" | "shell" | "write_stdin"
    ) || request
        .preview
        .as_ref()
        .is_some_and(|preview| preview.kind == "command");
    let mut choices = vec![if command {
        (
            "Ту же команду в этой папке",
            ApprovalCacheScope::ExactCommand,
        )
    } else {
        (
            "Этот вызов с теми же параметрами",
            ApprovalCacheScope::ExactCall,
        )
    }];
    let writes = request
        .tool_spec
        .as_ref()
        .is_some_and(|spec| spec.safety == ToolSafety::WritesFiles);
    let flagged = cache
        .and_then(|cache| cache.get("workspace_write"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let listed = ["/approval/cache", "/approval/cache_scopes"]
        .into_iter()
        .filter_map(|pointer| metadata.and_then(|metadata| metadata.pointer(pointer)))
        .filter_map(Value::as_array)
        .flatten()
        .any(|scope| scope.as_str() == Some("workspace_write"));
    if writes && (flagged || listed) && !request.call.name.eq_ignore_ascii_case("shell") {
        choices.push((
            "Запись этим инструментом в рабочей папке",
            ApprovalCacheScope::WorkspaceWrite,
        ));
    }
    choices
}

/// The key that presses a button, shown on it.
fn key_hint(key: &'static str) -> Div {
    div().ml_1().text_xs().opacity(0.6).child(key)
}

/// Only the bulk button needs an owned snapshot. Keep queue order, including repeats.
fn grouped_approval_ids(
    request: &AppApprovalRequest,
    approvals: &[AppApprovalRequest],
) -> Vec<String> {
    if approvals.len() < 2 {
        return Vec::new();
    }
    let mut matching = approvals.iter().filter(|other| {
        request.call.name == other.call.name
            && request.call.args == other.call.args
            && request.cwd == other.cwd
            && request.origin == other.origin
            && request.preview == other.preview
    });
    let (Some(first), Some(second)) = (matching.next(), matching.next()) else {
        return Vec::new();
    };
    [first, second]
        .into_iter()
        .chain(matching)
        .map(|other| other.approval_id.clone())
        .collect()
}

fn render_approval_actions(
    request: &AppApprovalRequest,
    identical: Vec<String>,
    expanded: bool,
    show_shortcut: bool,
    cx: &mut Context<Chat>,
) -> AnyElement {
    let shortcut = if cx.platform_info().is_mac() {
        "⌘Enter"
    } else {
        "Ctrl+Enter"
    };
    let id = request.approval_id.clone();
    let (approve_id, deny_id) = (id.clone(), id.clone());
    let allow = kit::button(SharedString::from(format!("approve-{id}")))
        .faded_label(allow_label(request))
        .children(show_shortcut.then(|| key_hint(shortcut)))
        .primary()
        .small()
        .on_click(cx.listener(move |this, _, window, cx| {
            this.resolve_approval(approve_id.clone(), true, ApprovalCacheScope::None, cx);
            this.focus(window, cx);
        }));
    let choices = cache_choices(request);
    let always = (!choices.is_empty()).then(|| {
        if let [(_, scope)] = choices.as_slice() {
            let scope = *scope;
            let cached_id = id.clone();
            return kit::button(SharedString::from(format!("approve-exact-{id}")))
                .faded_label("Запомнить вызов")
                .hint(
                    "Разрешить этот вызов и его повторы с теми же параметрами и папкой в этой ветке до конца сеанса",
                    cx,
                )
                .small()
                .on_click(cx.listener(move |chat, _, window, cx| {
                    chat.resolve_approval(cached_id.clone(), true, scope, cx);
                    chat.focus(window, cx);
                }))
                .into_any_element();
        }
        let chat = cx.entity().downgrade();
        let menu_id = id.clone();
        crate::ui::context::menu_button(
            SharedString::from(format!("approve-menu-{id}")),
            kit::button(SharedString::from(format!("approve-always-{id}")))
                .faded_label("Запомнить для…")
                .small(),
            true,
            move |menu, _, _| {
                choices.iter().fold(menu, |menu, &(label, scope)| {
                    let (chat, id) = (chat.clone(), menu_id.clone());
                    menu.item(PopupMenuItem::new(label).on_click(move |_, window, cx| {
                        chat.update(cx, |chat, cx| {
                            chat.resolve_approval(id.clone(), true, scope, cx);
                            chat.focus(window, cx);
                        })
                        .ok();
                    }))
                })
            },
        )
        .align_end()
        .into_any_element()
    });
    // The identical requests describe the same operation, including its
    // arguments and scope. The bulk action submits only the IDs shown here.
    let all = (identical.len() > 1).then(|| {
        kit::button(SharedString::from(format!("approve-all-{id}")))
            .faded_label(format!("Все {}", identical.len()))
            .hint("Разрешить одинаковые запросы один раз", cx)
            .small()
            .on_click(cx.listener(move |chat, _, window, cx| {
                chat.resolve_approvals(&identical, true, ApprovalCacheScope::None, cx);
                chat.focus(window, cx);
            }))
    });
    let card_key = RequestCard::Approval(&id).key();
    h_flex()
        .id(SharedString::from(format!("approval-actions-{id}")))
        .px_3()
        .py_2()
        .justify_end()
        .flex_wrap()
        .gap_2()
        .capture_key_down(cx.listener(move |chat, event: &KeyDownEvent, _, cx| {
            if event.keystroke.key == "enter"
                && (event.is_held || chat.fresh_requests.is_fresh(card_key))
            {
                cx.stop_propagation();
            }
        }))
        .child(
            kit::button(SharedString::from(format!("deny-{deny_id}")))
                .faded_label("Отклонить")
                .quiet(cx)
                .children(expanded.then(|| key_hint("Esc")))
                .small()
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.resolve_approval(deny_id.clone(), false, ApprovalCacheScope::None, cx);
                    this.focus(window, cx);
                })),
        )
        .children(always)
        .children(all)
        .child(allow)
        .into_any_element()
}

fn render_approval_preview(
    request: &AppApprovalRequest,
    window: &mut Window,
    cx: &mut Context<Chat>,
) -> AnyElement {
    let theme = cx.theme().clone();
    let directory = command_directory(request);
    let summary = request
        .preview
        .as_ref()
        // The legacy shell summary names the project, not the requested workdir.
        .filter(|preview| {
            directory.is_none() || preview.kind != "command" || !preview.affected_files.is_empty()
        })
        .map(|preview| {
            if preview.affected_files.is_empty() {
                preview.summary.clone()
            } else {
                preview.affected_files.join(", ")
            }
        })
        .filter(|summary| !summary.trim().is_empty());
    let full_body = approval_body(request);
    let truncated = full_body
        .as_ref()
        .is_some_and(|body| body.len() > PREVIEW_CHARS || body.lines().count() > PREVIEW_LINES);

    let id = request.approval_id.clone();
    let patch = full_body.as_deref().filter(|patch| {
        (request.call.name == tool_display::APPLY_PATCH
            || request
                .preview
                .as_ref()
                .is_some_and(|preview| preview.kind == "patch"))
            && patch.len() <= 64 * 1024
    });
    let diff = patch.and_then(|patch| {
        let diff = window.use_keyed_state(
            SharedString::from(format!("approval-diff-{id}")),
            cx,
            |_, cx| crate::ui::diff::DiffView::new(Arc::new(patch.to_owned()), Vec::new(), cx),
        );
        diff.read(cx).has_files().then_some(diff)
    });
    let body = full_body
        .as_deref()
        .filter(|_| diff.is_none())
        .map(|body| format::clip_block(body, PREVIEW_LINES, PREVIEW_CHARS));
    panel_card(cx)
        .pb_0()
        .gap_2()
        .child(
            h_flex()
                .gap_2()
                .text_sm()
                .child(
                    Icon::new(approval_icon(request))
                        .small()
                        .tone(IconTone::Muted),
                )
                .child(div().font_medium().child(approval_title(request)))
                .child(
                    div()
                        .min_w_0()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(faded(request.call.name.clone())),
                )
                .children(approval_source(request).map(|source| {
                    div()
                        .min_w_0()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(faded(format!("Субагент · {source}")))
                }))
                .children(summary.map(|summary| {
                    div()
                        .min_w_0()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(faded(summary))
                })),
        )
        .children(directory.map(|path| {
            div()
                .id(SharedString::from(format!("approval-directory-{id}")))
                .max_h(prefs::scaled(72.))
                .overflow_y_scroll()
                .whitespace_normal()
                .text_sm()
                .text_color(theme.muted_foreground)
                .child(format!("Папка запуска: {path:?}"))
        }))
        .children(approval_reason(request).map(|reason| div().text_sm().child(reason)))
        .children(diff.map(|diff| div().w_full().h(prefs::scaled(220.)).child(diff)))
        .children(body.map(|body| {
            kit::code_surface(cx)
                .id(SharedString::from(format!("approval-body-{id}")))
                .max_h(prefs::scaled(280.))
                .overflow_y_scroll()
                .text_color(theme.muted_foreground)
                .child(body)
        }))
        .children(full_body.filter(|_| truncated).map(|body| {
            let body: SharedString = match body {
                Cow::Borrowed(text) => text.into(),
                Cow::Owned(text) => text.into(),
            };
            kit::button(SharedString::from(format!("approval-full-{id}")))
                .small()
                .faded_label("Показать действие полностью…")
                .on_click(move |_, window, cx| {
                    use gpui_kit::component::input::{Editor, EditorState};
                    let source = body.clone();
                    let editor = cx.new(|cx| {
                        let mut editor = EditorState::new(window, cx).rows(16).soft_wrap(true);
                        editor.set_value(source, window, cx);
                        editor.set_readonly(true, cx);
                        editor
                    });
                    let copy = body.clone();
                    window.open_dialog(cx, move |dialog, _, cx| {
                        let copy = copy.clone();
                        dialog
                            .title("Полное действие для подтверждения")
                            .w(px(900. * prefs::scale(cx)))
                            .child(Editor::new(&editor).readonly(true).w_full())
                            .child(
                                kit::copy_button(
                                    "approval-copy-full",
                                    "Скопировать полностью",
                                    move |_| Some(copy.to_string()),
                                )
                                .label("Скопировать полностью"),
                            )
                    });
                })
        }))
        .into_any_element()
}

#[cfg(test)]
mod approval_scope_tests {
    use super::{
        AppApprovalRequest, ApprovalCacheScope, allow_label, approval_body, approval_title,
        cache_choices, command_directory, grouped_approval_ids,
    };
    use proteus_contracts::domain::ToolCall;

    fn request(id: &str, cwd: &str) -> AppApprovalRequest {
        AppApprovalRequest::new(
            id.into(),
            ToolCall::new(
                id,
                "web_fetch",
                serde_json::json!({"url":"https://example.org"}),
            ),
            cwd.into(),
            String::new(),
            None,
        )
    }

    #[test]
    fn terminal_approval_shows_the_requested_directory_and_sandbox_mode() {
        let mut r = request("one", "/project");
        assert!(command_directory(&r).is_none());
        for tool in ["exec_command", "shell"] {
            let key = if tool == "shell" { "command" } else { "cmd" };
            r.call = ToolCall::new("one", tool, serde_json::json!({(key):"pwd"}));
            assert_eq!(command_directory(&r).unwrap(), r.cwd);
            assert_eq!(approval_title(&r), "Выполнить команду?");
            r.call.args["workdir"] = "теста".into();
            assert_eq!(command_directory(&r).unwrap(), r.cwd.join("теста"));
            r.call.args["workdir"] = "/other/project".into();
            r.call.args["with_escalated_permissions"] = true.into();
            assert_eq!(
                command_directory(&r).unwrap(),
                std::path::Path::new("/other/project")
            );
            assert!(approval_title(&r).contains("без песочницы"));
            assert_eq!(allow_label(&r), "Разрешить один раз");
        }
    }

    #[test]
    fn turn_grant_is_not_described_as_a_one_shot_command() {
        let mut r = request("grant", "/project");
        r.call = ToolCall::new(
            "grant",
            "request_permissions",
            serde_json::json!({
                "permissions": ["escalated_exec"], "justification": "Проверка"
            }),
        );
        assert_eq!(allow_label(&r), "Разрешить до конца хода");
        assert!(cache_choices(&r).is_empty());
        assert!(
            approval_body(&r)
                .unwrap()
                .contains("без повторного подтверждения")
        );
        assert!(command_directory(&r).is_none());
        r.call.args["permissions"] = serde_json::json!(["escalated_exec", "unknown"]);
        assert!(approval_body(&r).unwrap().contains("unknown"));
        assert_eq!(approval_title(&r), "Разрешить вызов?");
    }

    #[test]
    fn web_read_is_exact_and_does_not_group_across_workspaces() {
        let first = request("a", "/project");
        assert_eq!(approval_title(&first), "Открыть страницу?");
        assert_eq!(cache_choices(&first)[0].1, ApprovalCacheScope::ExactCall);
        let others = [
            first.clone(),
            request("b", "/project"),
            request("c", "/other"),
        ];
        assert_eq!(grouped_approval_ids(&first, &others), ["a", "b"]);
    }
}
