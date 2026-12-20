//! Bounded JSONL framing, adapted from crates/codex-client/src/process.rs.

use std::{io::BufRead, sync::Arc};

use anyhow::{Context as _, Result, bail};

use super::Lifecycle;
use super::budget::{Budget, Permit};

/// This is an encoded frame limit, not an estimate of a parsed widget tree's
/// heap. One enormous view fails explicitly instead of bypassing the budget.
pub(super) const MAX_FRAME: usize = 16 * 1024 * 1024;
pub(super) const MAX_LOG_LINE: usize = 8 * 1024;

// Search a borrowed cursor with std's buffered delimiter scan. The real
// reader advances only after the frame limit and borrowed decode are settled.
fn line_chunk(bytes: &[u8]) -> (usize, bool) {
    let mut cursor = bytes;
    let consumed = cursor
        .skip_until(b'\n')
        .expect("reading a slice cannot fail");
    let complete = bytes[..consumed].ends_with(b"\n");
    (consumed - usize::from(complete), complete)
}

/// Decode while the bytes are borrowed or locally owned. The parsed result
/// cannot borrow the pipe buffer, and the permit still follows delivery.
pub(super) fn read_frame<T>(
    reader: &mut impl BufRead,
    incoming: &Arc<Budget>,
    lifecycle: &Lifecycle,
    decode: impl FnOnce(&[u8]) -> T,
) -> Result<Option<(T, Permit)>> {
    // Waiting for an idle child's first bytes holds only BufReader's fixed 8KiB
    // buffer. Reserve room for a complete frame before growing the line: partial
    // frames from different children cannot deadlock each other at the byte cap.
    if reader.fill_buf()?.is_empty() {
        return Ok(None);
    }
    let mut permit = incoming.reserve(MAX_FRAME + 1, lifecycle)?;
    let mut output = Vec::new();
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            // Preserve the previous reader's acceptance of a final JSON line
            // without a newline; it is still checked by the protocol parser.
            permit.shrink(output.len());
            return Ok(Some((decode(&output), permit)));
        }
        let (content, complete) = line_chunk(available);
        if output.len().saturating_add(content) > MAX_FRAME {
            bail!("сообщение расширения превышает лимит 16 МиБ");
        }
        if output.is_empty() && complete {
            permit.shrink(content + 1);
            let result = decode(&available[..content]);
            reader.consume(content + 1);
            return Ok(Some((result, permit)));
        }
        // `Vec`'s geometric growth would reserve up to twice the frame budget.
        if output.capacity() < output.len() + content {
            let desired = (output.capacity().max(8192) * 2).min(MAX_FRAME);
            let desired = desired.max(output.len() + content);
            output.reserve_exact(desired - output.len());
        }
        output.extend_from_slice(&available[..content]);
        reader.consume(content + usize::from(complete));
        if complete {
            permit.shrink(output.len() + 1);
            return Ok(Some((decode(&output), permit)));
        }
    }
}

/// Keep draining an overlong stderr line without retaining its unbounded tail.
pub(super) fn read_log(mut reader: impl BufRead, mut each: impl FnMut(String)) {
    let mut line = Vec::new();
    loop {
        let available = match reader.fill_buf() {
            Ok([]) | Err(_) => {
                if !line.is_empty() {
                    each(String::from_utf8_lossy(&line).into_owned());
                }
                return;
            }
            Ok(available) => available,
        };
        let (content, complete) = line_chunk(available);
        let retained = content.min(MAX_LOG_LINE - line.len());
        line.extend_from_slice(&available[..retained]);
        reader.consume(content + usize::from(complete));
        if complete {
            let text = String::from_utf8_lossy(&line);
            each(text.trim_end_matches('\r').to_owned());
            line.clear();
        }
    }
}

const FRAME_TOO_LARGE: &str = "сообщение превышает лимит 16 МиБ";
const MEASURE_FAILED: &str = "не удалось измерить сообщение расширения";

pub(super) fn encoded_size(message: &super::Outgoing<'_>) -> Result<usize> {
    let bytes =
        crate::json_size::bounded(message, MAX_FRAME, FRAME_TOO_LARGE).context(MEASURE_FAILED)?;
    Ok(bytes + 1)
}

/// The producer has already measured the immutable envelope with an empty
/// source. Reuse that measurement before allocating the output buffer.
pub(super) fn encoded_render_size(
    empty_source_bytes: usize,
    source: Option<&str>,
) -> Result<usize> {
    let Some(source) = source else {
        return Ok(empty_source_bytes);
    };
    // Subtract the two quotes of the empty string and trailing LF. Count its
    // replacement with the same serializer and the remaining frame budget.
    let metadata = empty_source_bytes - 3;
    let source = crate::json_size::bounded(&source, MAX_FRAME - metadata, FRAME_TOO_LARGE)
        .context(MEASURE_FAILED)?;
    Ok(metadata + source + 1)
}

pub(super) fn encode(message: &super::Outgoing<'_>, size: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::with_capacity(size);
    serde_json::to_writer(&mut bytes, message).context("не удалось записать JSON расширения")?;
    bytes.push(b'\n');
    debug_assert_eq!(bytes.len(), size);
    Ok(bytes)
}
