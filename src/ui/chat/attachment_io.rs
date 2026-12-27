//! One bounded reader for picked, dropped and pasted images. It runs on the
//! background executor; a batch never reads bytes it cannot fit in the draft.
use std::io::Read as _;
use std::path::{Path, PathBuf};

use proteus_contracts::domain::{MAX_IMAGE_BYTES, image_mime_type};

#[derive(Clone, Copy)]
pub(super) struct Budget {
    pub slots: usize,
    pub bytes: usize,
}

pub(super) enum Source {
    File(PathBuf),
    Bytes(String, Vec<u8>),
}

pub(super) enum ClipboardReject {
    Budget,
    Unsupported(String),
}

impl Budget {
    /// Take the owned clipboard snapshot buffer only after budget/type checks.
    pub(super) fn take_clipboard(
        &mut self,
        name: String,
        bytes: &mut Vec<u8>,
    ) -> Result<Source, ClipboardReject> {
        if self.slots == 0 || bytes.len() > self.bytes {
            return Err(ClipboardReject::Budget);
        }
        if image_mime_type(bytes).is_none() {
            return Err(ClipboardReject::Unsupported(name));
        }
        self.slots -= 1;
        self.bytes -= bytes.len();
        let mut admitted = std::mem::take(bytes);
        // An oversized platform allocation must not stay in the draft after
        // only its bounded logical length has been admitted.
        admitted.shrink_to_fit();
        Ok(Source::Bytes(name, admitted))
    }
}

pub(super) struct Prepared {
    pub name: String,
    pub aspect: Option<f32>,
    pub mime_type: &'static str,
    pub bytes: Vec<u8>,
}

#[derive(Default)]
pub(super) struct Batch {
    pub images: Vec<Prepared>,
    pub errors: Vec<String>,
}

pub(super) fn prepare(name: String, bytes: Vec<u8>) -> Result<Prepared, String> {
    if bytes.len() > MAX_IMAGE_BYTES {
        return Err(format!("{name}: image exceeds 5 MiB"));
    }
    let mime_type =
        image_mime_type(&bytes).ok_or_else(|| format!("{name}: unsupported image format"))?;
    Ok(Prepared {
        aspect: crate::ui::render_image::decode::aspect(&bytes),
        name,
        mime_type,
        bytes,
    })
}

pub(super) fn read_batch(
    sources: Vec<Source>,
    mut budget: Budget,
    canceled: impl Fn() -> bool,
) -> Option<Batch> {
    let mut batch = Batch::default();
    let mut omitted_errors = 0;
    for source in sources {
        // The open file may finish in the background, but a closed composer
        // must not keep opening further paths or retaining its partial batch.
        if canceled() {
            return None;
        }
        // Check before metadata/open/read: the rest of a large drop is not
        // loaded merely to be rejected by the UI afterwards.
        if budget.slots == 0 || budget.bytes == 0 {
            batch.errors.push(
                "Остальные изображения не помещаются в лимит сообщения (4 изображения, 5 МиБ)"
                    .into(),
            );
            break;
        }
        let prepared = match source {
            Source::File(path) => read_file(&path, budget.bytes),
            Source::Bytes(name, bytes) => {
                if bytes.len() > budget.bytes {
                    Err(format!("{name}: изображения сообщения вместе больше 5 МиБ"))
                } else {
                    prepare(name, bytes)
                }
            }
        };
        match prepared {
            Ok(image) => {
                budget.slots -= 1;
                budget.bytes -= image.bytes.len();
                batch.images.push(image);
            }
            Err(error) if batch.errors.len() < 4 => batch.errors.push(error),
            Err(_) => omitted_errors += 1,
        }
    }
    if omitted_errors > 0 {
        batch
            .errors
            .push(format!("Ещё отклонённых файлов: {omitted_errors}"));
    }
    (!canceled()).then_some(batch)
}

fn read_file(path: &Path, limit: usize) -> Result<Prepared, String> {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string());
    let metadata = std::fs::metadata(path).map_err(|error| format!("{name}: {error}"))?;
    if !metadata.is_file() {
        return Err(format!("{name}: выберите обычный файл изображения"));
    }
    if metadata.len() > limit as u64 {
        return Err(format!(
            "{name}: изображение не помещается в оставшийся лимит 5 МиБ"
        ));
    }
    let file = std::fs::File::open(path).map_err(|error| format!("{name}: {error}"))?;
    let bytes = read_limited(file, limit, metadata.len() as usize)
        .map_err(|error| format!("{name}: {error}"))?;
    prepare(name, bytes)
}

/// A file may grow after metadata. `take(limit + 1)` still caps the actual
/// read, including the lookahead needed to report that growth as too large.
/// Unsupported files need only their twelve-byte magic, not their contents.
fn read_limited(
    mut reader: impl std::io::Read,
    limit: usize,
    expected: usize,
) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    reader
        .by_ref()
        .take((limit.saturating_add(1)).min(12) as u64)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    if bytes.len() > limit {
        return Err("изображения сообщения вместе больше 5 МиБ".into());
    }
    if image_mime_type(&bytes).is_none() {
        return Err("поддерживаются PNG, JPEG, WebP и GIF".into());
    }
    // Append in stages whose capacities fit the draft budget. A file that
    // grows past the stat size by one byte must not double a multi-MiB Vec
    // past the limit before we can detect EOF. Probe growth on the stack.
    let mut target = expected.min(limit).max(bytes.len());
    bytes.reserve_exact(target - bytes.len());
    loop {
        reader
            .by_ref()
            .take((target - bytes.len()) as u64)
            .read_to_end(&mut bytes)
            .map_err(|error| error.to_string())?;
        if bytes.len() < target {
            break;
        }
        let mut next = [0];
        match reader.read_exact(&mut next) {
            Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(error) => return Err(error.to_string()),
            Ok(()) if target == limit => {
                return Err("изображения сообщения вместе больше 5 МиБ".into());
            }
            Ok(()) => {}
        }
        target = target.saturating_mul(2).min(limit);
        bytes.reserve_exact(target - bytes.len());
        bytes.push(next[0]);
    }
    if bytes.len() != expected {
        // The file changed since metadata; retain only the bytes actually read.
        bytes.shrink_to_fit();
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn png(size: usize) -> Vec<u8> {
        let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        bytes.resize(size.max(bytes.len()), 0);
        bytes
    }

    #[::core::prelude::v1::test]
    fn clipboard_only_moves_a_valid_image_within_budget() {
        let mut budget = Budget {
            slots: 1,
            bytes: 4 * 1024 * 1024,
        };
        let mut bmp = vec![0; budget.bytes];
        bmp[..2].copy_from_slice(b"BM");
        let before = bmp.as_ptr();
        assert!(matches!(
            budget.take_clipboard("clipboard.bmp".into(), &mut bmp),
            Err(ClipboardReject::Unsupported(name)) if name == "clipboard.bmp"
        ));
        assert_eq!(&bmp[..2], b"BM");
        assert_eq!(bmp.as_ptr(), before);
        assert_eq!(budget.slots, 1);
        assert_eq!(budget.bytes, bmp.len());

        let mut png = png(16);
        png.shrink_to_fit();
        let start = png.as_ptr();
        let len = png.len();
        assert!(matches!(
            budget.take_clipboard("clipboard.png".into(), &mut png),
            Ok(Source::Bytes(name, bytes)) if name == "clipboard.png"
                && bytes.as_ptr() == start && bytes.len() == len
                && bytes.starts_with(b"\x89PNG\r\n\x1a\n")
        ));
        assert_eq!(png.capacity(), 0);
        assert_eq!(budget.slots, 0);
        assert_eq!(budget.bytes, bmp.len() - len);
        assert!(matches!(
            budget.take_clipboard("clipboard.png".into(), &mut png),
            Err(ClipboardReject::Budget)
        ));
    }

    #[test]
    fn oversized_or_overallocated_clipboard_buffers_preserve_the_draft_bound() {
        let mut budget = Budget {
            slots: 2,
            bytes: 64,
        };
        let mut oversized = png(65);
        assert!(matches!(
            budget.take_clipboard("large.png".into(), &mut oversized),
            Err(ClipboardReject::Budget)
        ));
        assert_eq!(oversized.len(), 65);
        assert_eq!(budget.bytes, 64);
        assert_eq!(budget.slots, 2);

        let mut image = Vec::with_capacity(4 * 1024 * 1024);
        image.extend(png(64));
        let Ok(Source::Bytes(name, new)) = budget.take_clipboard("valid.png".into(), &mut image)
        else {
            panic!("an admitted logical size should not be rejected");
        };
        assert_eq!(name, "valid.png");
        assert_eq!(new, png(64));
        assert_eq!(new.capacity(), 64);
        assert_eq!(budget.bytes, 0);
        assert_eq!(budget.slots, 1);
        assert_eq!(image.capacity(), 0);
    }

    #[test]
    fn growing_file_read_stops_at_the_remaining_budget_plus_one() {
        let mut source = Cursor::new(png(1024));
        assert!(read_limited(&mut source, 32, 16).is_err());
        assert_eq!(source.position(), 33);
    }

    #[test]
    fn unsupported_file_only_reads_its_signature() {
        let mut source = Cursor::new(vec![b'x'; 1024]);
        assert!(read_limited(&mut source, 1024, 1024).is_err());
        assert_eq!(source.position(), 12);
    }

    #[test]
    fn changed_file_size_never_pads_or_truncates_the_draft() {
        let original = png(12_345);
        for expected in [12, original.len(), 64 * 1024] {
            let bytes = read_limited(Cursor::new(&original), 64 * 1024, expected).unwrap();
            assert_eq!(bytes, original);
        }
    }

    #[::core::prelude::v1::test]
    fn closing_the_composer_discards_a_partially_prepared_batch() {
        let polls = std::cell::Cell::new(0);
        let batch = read_batch(
            vec![
                Source::Bytes("first.png".into(), png(16)),
                Source::Bytes("second.png".into(), png(16)),
                Source::Bytes("third.png".into(), png(16)),
            ],
            Budget {
                slots: 3,
                bytes: 48,
            },
            || {
                let count = polls.get() + 1;
                polls.set(count);
                count > 1
            },
        );
        assert!(batch.is_none());
        assert_eq!(polls.get(), 2, "stop at the next source, not at completion");
    }

    #[test]
    fn accepted_bytes_and_file_sources_share_one_remaining_budget() {
        let root =
            std::env::temp_dir().join(format!("proteus-image-budget-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        let path = root.join("from-file.png");
        std::fs::write(&path, png(16)).unwrap();
        let batch = read_batch(
            vec![
                Source::Bytes("pasted.png".into(), png(16)),
                Source::File(path),
                Source::File(root.join("must-not-be-opened.png")),
            ],
            Budget {
                slots: 2,
                bytes: 32,
            },
            || false,
        )
        .unwrap();
        assert_eq!(batch.images.len(), 2);
        assert_eq!(
            batch
                .images
                .iter()
                .map(|image| image.bytes.len())
                .sum::<usize>(),
            32
        );
        assert_eq!(batch.errors.len(), 1);
        assert!(batch.errors[0].starts_with("Остальные изображения"));
        std::fs::remove_dir_all(root).unwrap();
    }
}
