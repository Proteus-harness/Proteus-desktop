//! Control messages keep their 64 KiB ceiling. Binary payloads have a separate
//! authenticated envelope so a photo never has to be represented as JSON.
use crate::{
    Error,
    protocol::{MAX_REQUEST, Request},
};
use iroh::endpoint::RecvStream;
use serde::Deserialize;
use sha2::{Digest, Sha256};

const FILE_BYTES: usize = 5 * 1024 * 1024;
const MAX_FILES: usize = 4;

#[derive(Deserialize, Clone, Copy, Debug, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum AttachmentKind {
    Image,
    File,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FileHeader {
    name: String,
    kind: AttachmentKind,
    size: usize,
}

pub struct Attachment {
    pub name: String,
    pub kind: AttachmentKind,
    pub bytes: Vec<u8>,
}

pub(crate) fn valid_name(name: &str) -> bool {
    !name.trim().is_empty()
        && name.len() <= 200
        && !matches!(name, "." | "..")
        && !name.chars().any(|c| {
            c.is_control() || matches!(c,'/'|'\\'|'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
        })
}

fn validate(files: &[FileHeader]) -> Result<(), Error> {
    if !(1..=MAX_FILES).contains(&files.len()) {
        return Err(Error::Invalid);
    }
    let mut image_bytes = 0;
    for file in files {
        if !valid_name(&file.name) || file.size == 0 {
            return Err(Error::Invalid);
        }
        if file.size > FILE_BYTES {
            return Err(Error::TooLarge);
        }
        if file.kind == AttachmentKind::Image {
            image_bytes += file.size;
        }
    }
    if image_bytes > FILE_BYTES {
        return Err(Error::TooLarge);
    }
    Ok(())
}

pub(crate) struct Header {
    pub request: Request,
    pub digest: Sha256,
    initial: Vec<u8>,
}

pub(crate) async fn header(recv: &mut RecvStream) -> Result<Header, Error> {
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 8192];
    let mut initial = Vec::new();
    let mut delimited = false;
    while let Some(n) = recv.read(&mut chunk).await.map_err(|_| Error::Invalid)? {
        if let Some(end) = chunk[..n].iter().position(|byte| *byte == b'\n') {
            delimited = true;
            bytes.extend_from_slice(&chunk[..end]);
            initial.extend_from_slice(&chunk[end + 1..n]);
            break;
        }
        bytes.extend_from_slice(&chunk[..n]);
        if bytes.len() > MAX_REQUEST {
            return Err(Error::TooLarge);
        }
    }
    if bytes.len() > MAX_REQUEST {
        return Err(Error::TooLarge);
    }
    let request: Request = serde_json::from_slice(&bytes).map_err(|_| Error::Invalid)?;
    let mut digest = Sha256::new();
    digest.update(&bytes);
    if let Request::SendFiles { files, .. } = &request {
        if !delimited {
            return Err(Error::Invalid);
        }
        validate(files)?;
        digest.update(b"\n");
    } else if delimited
        && (!initial.is_empty()
            || recv
                .read(&mut chunk[..1])
                .await
                .map_err(|_| Error::Invalid)?
                .is_some())
    {
        return Err(Error::Invalid);
    }
    Ok(Header {
        request,
        digest,
        initial,
    })
}

impl Header {
    // Only called after authorization and upload slot reservation. Bound each
    // allocation by the validated lengths, require FIN, and hash the bytes
    // too so retries cannot reuse an action ID for different attachments.
    pub(crate) async fn attachments(
        &mut self,
        recv: &mut RecvStream,
    ) -> Result<Vec<Attachment>, Error> {
        let Request::SendFiles { files, .. } = &self.request else {
            return Err(Error::Invalid);
        };
        let mut tail = self.initial.as_slice();
        let mut payload = Vec::with_capacity(files.len());
        for file in files {
            let mut bytes = vec![0; file.size];
            let shared = tail.len().min(file.size);
            bytes[..shared].copy_from_slice(&tail[..shared]);
            tail = &tail[shared..];
            if shared < file.size {
                recv.read_exact(&mut bytes[shared..])
                    .await
                    .map_err(|_| Error::Invalid)?;
            }
            self.digest.update(&bytes);
            payload.push(Attachment {
                name: file.name.clone(),
                kind: file.kind,
                bytes,
            });
        }
        if !tail.is_empty()
            || recv
                .read(&mut [0])
                .await
                .map_err(|_| Error::Invalid)?
                .is_some()
        {
            return Err(Error::Invalid);
        }
        Ok(payload)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn entry(name: &str, kind: AttachmentKind, size: usize) -> FileHeader {
        FileHeader {
            name: name.into(),
            kind,
            size,
        }
    }
    #[test]
    fn names_and_sizes_are_checked_before_allocating_a_payload() {
        use AttachmentKind::*;
        for name in [".", "..", "a/b", "a\\b", "a\nb", "\u{202e}bad", "  "] {
            assert!(validate(&[entry(name, File, 2)]).is_err());
        }
        assert!(validate(&[entry("a", File, usize::MAX)]).is_err());
        assert!(validate(&[entry("a", File, 0)]).is_err());
        assert!(validate(&[entry("фото.png", Image, FILE_BYTES), entry("b", Image, 1)]).is_err());
        assert!(
            validate(&[
                entry("фото.png", Image, FILE_BYTES),
                entry("c", File, FILE_BYTES)
            ])
            .is_ok()
        );
        let entries = (0..=MAX_FILES)
            .map(|_| entry("a", File, 1))
            .collect::<Vec<_>>();
        assert!(validate(&entries).is_err());
    }
}
