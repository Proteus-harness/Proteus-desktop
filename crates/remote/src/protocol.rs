//! The allowlist of phone operations is independent of the Core HTTP API.
//! Session directories, profile JSON and transport credentials never cross it.
use crate::upload::{Attachment, FileHeader};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use uuid::Uuid;

pub(crate) const MAX_REQUEST: usize = 64 * 1024;
pub(crate) const MAX_FRAME: usize = 4 * 1024 * 1024;
pub const MAX_TEXT: usize = 32_000;

#[derive(Deserialize)]
#[serde(deny_unknown_fields, tag = "op", rename_all = "snake_case")]
pub(crate) enum Request {
    Pair {
        code: String,
        name: String,
    },
    List {},
    Folders {
        parent: Option<Uuid>,
    },
    ToolDetail {
        chat: String,
        watch: Uuid,
        row: String,
    },
    History {
        chat: String,
        cursor: HistoryCursor,
    },
    Options {
        chat: String,
    },
    SetOption {
        id: Uuid,
        chat: String,
        setting: String,
        value: String,
    },
    SendFiles {
        id: Uuid,
        chat: String,
        text: String,
        files: Vec<FileHeader>,
    },
    Watch {
        chat: String,
    },
    New {
        id: Uuid,
        project: Option<Uuid>,
    },
    CreateProject {
        id: Uuid,
        parent: Uuid,
        name: String,
    },
    Send {
        id: Uuid,
        chat: String,
        text: String,
    },
    Cancel {
        id: Uuid,
        chat: String,
        run_id: String,
    },
    Approve {
        id: Uuid,
        chat: String,
        request_id: String,
        approved: bool,
    },
    Answer {
        id: Uuid,
        chat: String,
        request_id: String,
        answers: BTreeMap<String, Vec<String>>,
    },
    Forget {},
}

pub enum Action {
    New {
        project: Option<Uuid>,
    },
    CreateProject {
        parent: Uuid,
        name: String,
    },
    Send {
        chat: String,
        text: String,
        files: Vec<Attachment>,
    },
    SetOption {
        chat: String,
        setting: String,
        value: String,
    },
    Cancel {
        chat: String,
        run_id: String,
    },
    Approve {
        chat: String,
        request_id: String,
        approved: bool,
    },
    Answer {
        chat: String,
        request_id: String,
        answers: BTreeMap<String, Vec<String>>,
    },
}

pub(crate) fn valid_id(s: &str) -> bool {
    !s.is_empty() && s.len() <= 512 && !s.chars().any(char::is_control)
}

/// A single visible path component that fits the phone's folder label and NAME_MAX.
pub fn valid_folder_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && name.chars().count() <= 128
        && name == name.trim()
        && !name.starts_with('.')
        && !name.chars().any(|ch| {
            ch.is_control()
                || matches!(ch, '/' | '\\' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
}

impl Action {
    fn send(chat: String, text: String, files: Vec<Attachment>) -> Result<Self, Error> {
        if !valid_id(&chat) || (files.is_empty() && text.trim().is_empty()) {
            return Err(Error::Invalid);
        }
        if text.len() > MAX_TEXT {
            return Err(Error::TooLarge);
        }
        Ok(Self::Send { chat, text, files })
    }
}

impl Request {
    pub(crate) fn action(self, payload: Vec<Attachment>) -> Result<(Uuid, Action), Error> {
        let pair = match self {
            Self::New { id, project } if project.is_none_or(|id| !id.is_nil()) => {
                (id, Action::New { project })
            }
            Self::CreateProject { id, parent, name } if !parent.is_nil() => {
                if !valid_folder_name(&name) {
                    return Err(Error::InvalidFolderName);
                }
                (id, Action::CreateProject { parent, name })
            }
            Self::Send { id, chat, text } => (id, Action::send(chat, text, vec![])?),
            Self::SendFiles {
                id,
                chat,
                text,
                files,
            } if !payload.is_empty() && payload.len() == files.len() => {
                (id, Action::send(chat, text, payload)?)
            }
            Self::SetOption {
                id,
                chat,
                setting,
                value,
            } if valid_id(&chat)
                && matches!(setting.as_str(), "model" | "reasoning_effort")
                && !value.is_empty()
                && value.len() <= 4096
                && !value.chars().any(char::is_control) =>
            {
                (
                    id,
                    Action::SetOption {
                        chat,
                        setting,
                        value,
                    },
                )
            }
            Self::Cancel { id, chat, run_id } if valid_id(&chat) && valid_id(&run_id) => {
                (id, Action::Cancel { chat, run_id })
            }
            Self::Approve {
                id,
                chat,
                request_id,
                approved,
            } if valid_id(&chat) && valid_id(&request_id) => (
                id,
                Action::Approve {
                    chat,
                    request_id,
                    approved,
                },
            ),
            Self::Answer {
                id,
                chat,
                request_id,
                answers,
            } if valid_id(&chat)
                && valid_id(&request_id)
                && (1..=32).contains(&answers.len())
                && answers.iter().all(|(id, values)| {
                    valid_id(id)
                        && (1..=64).contains(&values.len())
                        && values
                            .iter()
                            .all(|v| !v.trim().is_empty() && v.len() <= MAX_TEXT)
                }) =>
            {
                (
                    id,
                    Action::Answer {
                        chat,
                        request_id,
                        answers,
                    },
                )
            }
            _ => return Err(Error::Invalid),
        };
        if pair.0.is_nil() {
            return Err(Error::Invalid);
        }
        Ok(pair)
    }
}

#[derive(Serialize)]
pub struct Folder {
    pub id: Uuid,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
}

#[derive(Serialize)]
pub struct Folders {
    pub current: Option<Folder>,
    pub folders: Vec<Folder>,
    pub truncated: bool,
}

#[derive(Serialize)]
pub struct Setting {
    pub id: String,
    pub name: String,
    pub value: String,
    pub options: Vec<SettingChoice>,
}

#[derive(Serialize)]
pub struct SettingChoice {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    pub value: String,
    pub name: String,
    pub description: Option<String>,
}

#[derive(Clone, Serialize)]
pub struct Chat {
    pub id: String,
    pub title: String,
    pub workspace: String,
    /// An opaque, service-local ID distinguishes folders with the same name.
    pub project: Uuid,
    pub running: bool,
    pub pending: usize,
    pub updated_at_ms: u64,
}

#[derive(Default, Serialize)]
pub struct State {
    pub chat: String,
    pub title: String,
    pub run_id: Option<String>,
    pub messages: Vec<Message>,
    pub requests: Vec<Prompt>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub older: Option<HistoryCursor>,
    pub truncated: bool,
}

/// Only addresses a currently open watch. Session paths and archive revision
/// names stay on the desktop, just like tool detail handles.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct HistoryCursor {
    pub watch: Uuid,
    pub epoch: Uuid,
    pub before: usize,
}

#[derive(Serialize)]
pub struct HistoryPage {
    pub messages: Vec<Message>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub older: Option<HistoryCursor>,
    pub clipped: bool,
}

#[derive(Serialize)]
pub struct Message {
    pub id: String,
    pub role: Role,
    pub text: String,
    pub streaming: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timestamp_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_layout: Option<ToolLayout>,
    /// Only on the final visible row of a completed turn. Older peers ignore it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn: Option<TurnInfo>,
}

#[derive(Serialize)]
pub struct TurnInfo {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tps: Option<f64>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub model: String,
}

/// Bounded display text, fetched on disclosure of one visible tool.
#[derive(Default, Serialize)]
pub struct ToolDetail {
    pub subject: String,
    pub output: String,
    pub truncated: bool,
}

/// Local transcript row IDs, never the provider's call IDs or raw tool payloads.
#[derive(Default, Serialize)]
pub struct ToolLayout {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub watch: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chain: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub calls: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub patch: Option<(usize, usize)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lines: Option<usize>,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    User,
    Assistant,
    Tool,
    System,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Prompt {
    Desktop {
        id: String,
        title: String,
    },
    Approval {
        id: String,
        title: String,
        detail: String,
    },
    Input {
        id: String,
        title: String,
        questions: Vec<Question>,
    },
}

#[derive(Serialize)]
pub struct Question {
    pub id: String,
    pub header: String,
    pub question: String,
    pub multi_select: bool,
    pub is_other: bool,
    pub options: Vec<Choice>,
}

#[derive(Serialize)]
pub struct Choice {
    pub label: String,
    pub description: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Error {
    Unauthorized,
    Expired,
    Invalid,
    NotFound,
    Busy,
    Stale,
    Unavailable,
    Unsupported,
    TooLarge,
    Attachment,
    InvalidFolderName,
    FolderExists,
    FolderCreationFailed,
    FolderCreated,
    Persistence,
}

impl Error {
    fn message(self) -> &'static str {
        match self {
            Self::Unauthorized => "Нет доступа. Привяжите телефон на компьютере.",
            Self::Expired => "Ссылка больше не действует. Создайте новую на компьютере.",
            Self::Invalid => "Не удалось обработать запрос.",
            Self::NotFound => "Чат больше недоступен.",
            Self::Busy => "Предыдущий запрос ещё выполняется.",
            Self::Stale => "Состояние чата изменилось. Проверьте последние сообщения.",
            Self::Unavailable => "Нет связи с ядром Proteus.",
            Self::Unsupported => "Завершите действие на компьютере.",
            Self::Attachment => "Не удалось сохранить файл в папке проекта.",
            Self::InvalidFolderName => "Укажите допустимое имя папки без пути.",
            Self::FolderExists => "Файл или папка с таким именем уже есть.",
            Self::FolderCreationFailed => {
                "Не удалось создать папку. Проверьте доступ на компьютере."
            }
            Self::FolderCreated => {
                "Папка создана, но чат открыть не удалось. Выберите папку заново."
            }
            Self::Persistence => {
                "Не удалось сохранить привязки на компьютере. Проверьте доступ к папке phones и повторите попытку."
            }
            Self::TooLarge => "Превышен размер сообщения.",
        }
    }
}

#[derive(Clone, Serialize, Debug, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Ack {
    Ok,
    Created { chat: String },
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum Reply<'a> {
    Paired {
        name: &'static str,
    },
    Chats {
        chats: Vec<Chat>,
        folders: bool,
        create_project: bool,
    },
    Folders(Folders),
    Options {
        chat: String,
        settings: Vec<Setting>,
    },
    ToolDetail {
        chat: String,
        watch: Uuid,
        row: String,
        detail: ToolDetail,
    },
    History {
        chat: String,
        cursor: HistoryCursor,
        page: HistoryPage,
    },
    State(&'a State),
    Ping,
    Error {
        code: Error,
        message: &'static str,
    },
}

impl Error {
    pub(crate) fn reply(self) -> Reply<'static> {
        Reply::Error {
            code: self,
            message: self.message(),
        }
    }
}
