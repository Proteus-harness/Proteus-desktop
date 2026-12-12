//! Images enter Core's native image pathway. Other files must be readable by
//! project-scoped tools, so they live in a dedicated, ignored project folder.
//! A newly generated directory and numeric prefixes prevent collisions.
use proteus_contracts::domain::{ImageAttachment, MAX_IMAGE_BYTES, MAX_INPUT_IMAGES};
use proteus_remote::{Attachment, AttachmentKind, Error};
use rustix::fs::{self, AtFlags, Mode, OFlags};
use std::{
    fs::File,
    io::{self, Read, Write},
    path::Path,
};
use uuid::Uuid;

const DIRECTORY: &str = ".proteus-attachments";
const IGNORE: &[u8] = b"*\n";
const FOLDER: OFlags = OFlags::DIRECTORY
    .union(OFlags::CLOEXEC)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::RDONLY);
const CREATE: OFlags = OFlags::CREATE
    .union(OFlags::EXCL)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::WRONLY)
    .union(OFlags::CLOEXEC);
const INLINE: usize = 8 * 1024;

fn documents(workspace: &Path, files: &[Attachment]) -> io::Result<Vec<String>> {
    let workspace = fs::open(workspace, FOLDER, Mode::empty())?;
    match fs::mkdirat(&workspace, DIRECTORY, Mode::RWXU) {
        Ok(()) | Err(rustix::io::Errno::EXIST) => {}
        Err(e) => return Err(e.into()),
    }
    let folder = fs::openat(&workspace, DIRECTORY, FOLDER, Mode::empty())?;
    let stat = fs::fstat(&folder)?;
    if stat.st_uid != rustix::process::geteuid().as_raw() || stat.st_mode & 0o077 != 0 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    // Never edit the project's own ignore rules or follow an existing link.
    match fs::openat(&folder, ".gitignore", CREATE, Mode::RUSR | Mode::WUSR) {
        Ok(file) => {
            let mut file = File::from(file);
            file.write_all(IGNORE)?;
            file.sync_all()?;
        }
        Err(rustix::io::Errno::EXIST) => {
            let file = fs::openat(
                &folder,
                ".gitignore",
                OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK | OFlags::NOFOLLOW,
                Mode::empty(),
            )?;
            let file = File::from(file);
            if !file.metadata()?.is_file() {
                return Err(io::ErrorKind::InvalidData.into());
            }
            let mut content = Vec::new();
            file.take(3).read_to_end(&mut content)?;
            if content != IGNORE {
                return Err(io::ErrorKind::InvalidData.into());
            }
        }
        Err(e) => return Err(e.into()),
    }
    let batch = Uuid::new_v4().simple().to_string();
    fs::mkdirat(&folder, batch.as_str(), Mode::RWXU)?;
    let current = fs::openat(&folder, batch.as_str(), FOLDER, Mode::empty())?;
    let mut created = Vec::new();
    let result = (|| {
        for (i, item) in files.iter().enumerate() {
            let name = format!("{:02}-{}", i + 1, item.name);
            let output = fs::openat(&current, name.as_str(), CREATE, Mode::RUSR | Mode::WUSR)?;
            created.push(name);
            let mut output = File::from(output);
            output.write_all(&item.bytes)?;
            output.sync_all()?;
        }
        fs::fsync(&current)?;
        Ok(())
    })();
    if let Err(error) = result {
        for name in &created {
            let _ = fs::unlinkat(&current, name.as_str(), AtFlags::empty());
        }
        let _ = fs::unlinkat(&folder, batch.as_str(), AtFlags::REMOVEDIR);
        return Err(error);
    }
    Ok(created
        .into_iter()
        .map(|name| format!("{DIRECTORY}/{batch}/{name}"))
        .collect())
}

pub(super) fn prepare(
    workspace: &Path,
    local: bool,
    mut text: String,
    files: Vec<Attachment>,
) -> Result<(String, Vec<ImageAttachment>), Error> {
    if files.len() > MAX_INPUT_IMAGES {
        return Err(Error::TooLarge);
    }
    let mut image_bytes = 0;
    let mut images = Vec::new();
    let mut docs = Vec::new();
    for file in files {
        match file.kind {
            AttachmentKind::Image => {
                image_bytes += file.bytes.len();
                if image_bytes > MAX_IMAGE_BYTES {
                    return Err(Error::TooLarge);
                }
                images.push(
                    ImageAttachment::from_bytes(file.name, &file.bytes)
                        .map_err(|_| Error::Invalid)?,
                );
            }
            AttachmentKind::File => {
                if !local || !workspace.is_absolute() {
                    return Err(Error::Unsupported);
                }
                if file.name.is_empty()
                    || file.name.len() > 200
                    || file.name.contains(['/', '\\'])
                    || file.name.chars().any(char::is_control)
                    || matches!(file.name.as_str(), "." | "..")
                    || file.bytes.is_empty()
                    || file.bytes.len() > MAX_IMAGE_BYTES
                {
                    return Err(Error::Invalid);
                }
                docs.push(file);
            }
        }
    }
    if !docs.is_empty() {
        let paths = documents(workspace, &docs).map_err(|_| Error::Attachment)?;
        let mut remaining = INLINE;
        for (doc, path) in docs.iter().zip(paths) {
            if !text.is_empty() {
                text.push_str("\n\n");
            }
            // Quote paths as data, including user-supplied punctuation. Offer
            // complete small text files inline, never partial binary previews.
            text.push_str("Файл в проекте ");
            text.push_str(&serde_json::to_string(&path).map_err(|_| Error::Invalid)?);
            if doc.bytes.len() <= remaining
                && let Ok(body) = std::str::from_utf8(&doc.bytes)
                && !body
                    .chars()
                    .any(|ch| ch.is_control() && !ch.is_whitespace())
            {
                remaining -= doc.bytes.len();
                let longest = body.split(|c| c != '`').map(str::len).max().unwrap_or(0);
                let fence = "`".repeat(3.max(longest + 1));
                text.push_str(&format!("\n{fence}\n{body}\n{fence}"));
            }
        }
    }
    Ok((text, images))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    fn doc(name: &str, data: &[u8]) -> Attachment {
        Attachment {
            name: name.into(),
            kind: AttachmentKind::File,
            bytes: data.to_owned(),
        }
    }

    #[test]
    fn repeated_names_and_binary_bytes_arrive_in_distinct_private_files() {
        let root = tempfile::tempdir().unwrap();
        let (text, images) = prepare(
            root.path(),
            true,
            "hello".into(),
            vec![doc("файл.txt", b"demo"), doc("файл.txt", &[0, 255])],
        )
        .unwrap();
        assert!(images.is_empty());
        assert!(
            text.contains("demo") && text.contains("01-файл.txt") && text.contains("02-файл.txt")
        );
        let base = root.path().join(DIRECTORY);
        assert_eq!(std::fs::read(base.join(".gitignore")).unwrap(), IGNORE);
        let batch = std::fs::read_dir(base)
            .unwrap()
            .filter_map(Result::ok)
            .map(|f| f.path())
            .find(|p| p.is_dir())
            .unwrap();
        assert_eq!(std::fs::read(batch.join("01-файл.txt")).unwrap(), b"demo");
        assert_eq!(std::fs::read(batch.join("02-файл.txt")).unwrap(), [0, 255]);
        assert_eq!(
            batch.metadata().unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            batch
                .join("01-файл.txt")
                .metadata()
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }

    #[test]
    fn attached_origins_and_links_cannot_redirect_phone_files() {
        let root = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        assert!(
            prepare(
                root.path(),
                false,
                String::new(),
                vec![doc("test", b"bytes")]
            )
            .is_err()
        );
        assert!(
            prepare(
                root.path(),
                true,
                String::new(),
                vec![doc("../test", b"bytes")]
            )
            .is_err()
        );
        assert!(!root.path().join(DIRECTORY).exists());
        symlink(elsewhere.path(), root.path().join(DIRECTORY)).unwrap();
        assert!(
            prepare(
                root.path(),
                true,
                String::new(),
                vec![doc("test", b"bytes")]
            )
            .is_err()
        );
        assert!(
            std::fs::read_dir(elsewhere.path())
                .unwrap()
                .next()
                .is_none()
        );
    }

    #[test]
    fn a_photo_uses_the_native_image_request_with_no_project_file() {
        let root = tempfile::tempdir().unwrap();
        let png = include_bytes!("../../../../assets/icon.png");
        let (text, images) = prepare(
            root.path(),
            true,
            String::new(),
            vec![Attachment {
                name: "фото.png".into(),
                kind: AttachmentKind::Image,
                bytes: png.to_vec(),
            }],
        )
        .unwrap();
        assert!(text.is_empty());
        assert_eq!(images[0].mime_type, "image/png");
        assert_eq!(images[0].decode().unwrap(), png);
        assert!(!root.path().join(DIRECTORY).exists());
    }
}
