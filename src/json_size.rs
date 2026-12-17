//! Count compact JSON without keeping another copy of the payload. The caller
//! owns any transport delimiter, queue overhead and refusal policy.
use std::io::{self, Write};

use serde::Serialize;

pub(crate) fn compact(value: &impl Serialize) -> serde_json::Result<usize> {
    bounded(value, usize::MAX, "compact JSON length must fit in usize")
}

pub(crate) fn bounded(
    value: &impl Serialize,
    limit: usize,
    message: &'static str,
) -> serde_json::Result<usize> {
    struct Count {
        len: usize,
        limit: usize,
        message: &'static str,
    }

    impl Write for Count {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.len = self
                .len
                .checked_add(bytes.len())
                .filter(|size| *size <= self.limit)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, self.message))?;
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let mut count = Count {
        len: 0,
        limit,
        message,
    };
    serde_json::to_writer(&mut count, value)?;
    Ok(count.len)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_escaped_bytes_without_a_transport_delimiter() {
        let value = serde_json::json!({"Б": ["🎨\n\t\u{0}\\\"", 1.25, null]});
        let bytes = serde_json::to_vec(&value).unwrap().len();
        assert_eq!(compact(&value).unwrap(), bytes);
        assert_eq!(bounded(&value, bytes, "limit").unwrap(), bytes);
        let error = bounded(&value, bytes - 1, "limit").unwrap_err();
        assert_eq!(error.io_error_kind(), Some(io::ErrorKind::InvalidData));
        assert_eq!(error.to_string(), "limit");
    }
}
