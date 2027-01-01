use super::{Failure, Query, Reply, Result};
use crate::{
    Chat, Error, State,
    protocol::{MAX_FRAME, MAX_REQUEST, MAX_TEXT, valid_id},
};
use iroh::endpoint::{Connection, RecvStream};
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, time::Duration};
use zeroize::Zeroizing;

// Intentionally smaller than the host's Request. No generic JSON or binary tail.
#[derive(Serialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Call<'a> {
    Pair {
        code: &'a str,
        name: &'static str,
    },
    List,
    Watch {
        chat: &'a str,
        summaries: bool,
    },
    Send {
        chat: &'a str,
        text: &'a str,
        id: uuid::Uuid,
    },
    Forget,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Frame {
    Paired,
    Chats { chats: Vec<Chat> },
    State(Box<State>),
    Ok,
    Ping,
    Error { code: Error },
}

fn decode(bytes: &[u8]) -> Result<Frame> {
    let line = bytes.strip_suffix(b"\n").ok_or(Failure::Protocol)?;
    match serde_json::from_slice(line).map_err(|_| Failure::Protocol)? {
        Frame::Error { code } => Err(Failure::Host(code)),
        frame => Ok(frame),
    }
}

async fn open(link: &Connection, call: Call<'_>) -> Result<RecvStream> {
    let body = Zeroizing::new(serde_json::to_vec(&call).map_err(|_| Failure::Protocol)?);
    if body.len() > MAX_REQUEST {
        return Err(Failure::Host(Error::TooLarge));
    }
    let (mut send, recv) = link.open_bi().await.map_err(|_| Failure::Link)?;
    send.write_all(&body).await.map_err(|_| Failure::Link)?;
    send.finish().map_err(|_| Failure::Link)?;
    Ok(recv)
}

async fn rpc(link: &Connection, call: Call<'_>) -> Result<Frame> {
    let bytes = open(link, call)
        .await?
        .read_to_end(MAX_FRAME)
        .await
        .map_err(|_| Failure::Link)?;
    decode(&bytes)
}

pub(super) async fn pair(link: &Connection, code: Zeroizing<String>) -> Result<()> {
    let call = Call::Pair {
        code: &code,
        name: "Proteus Desktop",
    };
    match tokio::time::timeout(Duration::from_secs(15), rpc(link, call))
        .await
        .map_err(|_| Failure::Link)??
    {
        Frame::Paired => Ok(()),
        _ => Err(Failure::Protocol),
    }
}

pub(super) async fn forget(link: &Connection) -> Result<()> {
    match rpc(link, Call::Forget).await? {
        Frame::Ok => Ok(()),
        _ => Err(Failure::Protocol),
    }
}

// Watch does not end after a snapshot. Stop it as soon as a complete state
// arrives so an idle settings panel never occupies a host viewer slot.
async fn snapshot(link: &Connection, chat: &str) -> Result<Box<State>> {
    let mut recv = open(
        link,
        Call::Watch {
            chat,
            summaries: true,
        },
    )
    .await?;
    let mut bytes = Vec::new();
    while let Some(chunk) = recv
        .read_chunk(32 * 1024)
        .await
        .map_err(|_| Failure::Link)?
    {
        for part in chunk.split_inclusive(|b| *b == b'\n') {
            if bytes.len() + part.len() > MAX_FRAME {
                return Err(Failure::Protocol);
            }
            bytes.extend_from_slice(part);
            if !part.ends_with(b"\n") {
                continue;
            }
            match decode(&bytes)? {
                Frame::Ping => bytes.clear(),
                Frame::State(state) if state.chat == chat && state.messages.len() <= 100 => {
                    let mut ids = HashSet::new();
                    if !state
                        .messages
                        .iter()
                        .all(|row| valid_id(&row.id) && ids.insert(&row.id))
                    {
                        return Err(Failure::Protocol);
                    }
                    return Ok(state);
                }
                _ => return Err(Failure::Protocol),
            }
        }
    }
    Err(Failure::Link)
}

#[derive(Default)]
pub(super) struct Selection {
    listed: HashSet<String>,
    opened: Option<String>,
}

impl Selection {
    pub(super) async fn query(&mut self, link: &Connection, query: Query) -> Result<Reply> {
        match query {
            Query::List => {
                self.listed.clear();
                self.opened = None;
                let Frame::Chats { chats } = rpc(link, Call::List).await? else {
                    return Err(Failure::Protocol);
                };
                let mut ids = HashSet::new();
                if !chats
                    .iter()
                    .all(|chat| valid_id(&chat.id) && ids.insert(chat.id.clone()))
                {
                    return Err(Failure::Protocol);
                }
                self.listed = ids;
                Ok(Reply::Chats(chats))
            }
            Query::Read(chat) => {
                self.opened = None;
                if !self.listed.contains(&chat) {
                    return Err(Failure::Host(Error::Stale));
                }
                let state = snapshot(link, &chat).await?;
                self.opened = Some(chat);
                Ok(Reply::Snapshot(state))
            }
            Query::Send { chat, text } => {
                if self.opened.as_ref() != Some(&chat) {
                    return Err(Failure::Host(Error::Stale));
                }
                if text.len() > MAX_TEXT {
                    return Err(Failure::Host(Error::TooLarge));
                }
                if text.trim().is_empty() {
                    return Err(Failure::Host(Error::Invalid));
                }
                let mut bytes = [0; 16];
                getrandom::fill(&mut bytes).map_err(|_| Failure::Link)?;
                let id = uuid::Builder::from_random_bytes(bytes).into_uuid();
                match rpc(
                    link,
                    Call::Send {
                        chat: &chat,
                        text: &text,
                        id,
                    },
                )
                .await?
                {
                    Frame::Ok => Ok(Reply::Sent),
                    _ => Err(Failure::Protocol),
                }
            }
        }
    }
}
