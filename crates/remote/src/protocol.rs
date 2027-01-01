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
    Child {
        chat: String,
        watch: Uuid,
        id: Uuid,
        before: Option<usize>,
    },
    Options {
        chat: String,
    },
    Providers {
        chat: String,
    },
    SetPicker {
        id: Uuid,
        chat: String,
        edit: PickerEdit,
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
        #[serde(default)]
        summaries: bool,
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
    Queue {
        id: Uuid,
        chat: String,
        message_id: Uuid,
        command: QueueOp,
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
    SetPicker {
        chat: String,
        edit: PickerEdit,
    },
    SetOption {
        chat: String,
        setting: String,
        value: String,
    },
    Queue {
        chat: String,
        message_id: Uuid,
        command: QueueOp,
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
            Self::SetPicker { id, chat, edit } if valid_id(&chat) && edit.valid() => {
                (id, Action::SetPicker { chat, edit })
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
            Self::Queue {
                id,
                chat,
                message_id,
                command,
            } if valid_id(&chat) && !message_id.is_nil() => (
                id,
                Action::Queue {
                    chat,
                    message_id,
                    command,
                },
            ),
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

pub use crate::wire::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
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
        summaries: bool,
    },
    Folders(Folders),
    Options {
        chat: String,
        settings: Vec<Setting>,
        blocked: bool,
        picker_supported: bool,
    },
    Providers {
        chat: String,
        catalog: PickerCatalog,
        settings: Vec<Setting>,
        blocked: bool,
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
    Child {
        chat: String,
        watch: Uuid,
        id: Uuid,
        before: Option<usize>,
        page: ChildPage,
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
