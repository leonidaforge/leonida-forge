//! Reusable line framing for the text name formats.
//!
//! The parsers keep their own grammar. This reader only strips the line ending
//! and an optional UTF-8 BOM on the first line. It consumes through EOF,
//! including a final record without a newline, and propagates an I/O error
//! instead of presenting a partial file as a complete one.

use std::io::{self, BufRead};

/// Reads LF or CRLF records from a buffered source without a line-size cap.
pub(crate) struct LineReader<R> {
    inner: R,
    number: usize,
    first: bool,
}

impl<R: BufRead> LineReader<R> {
    pub(crate) fn new(inner: R) -> Self {
        Self {
            inner,
            number: 0,
            first: true,
        }
    }

    /// Reads the next record into `buffer` and returns its one-based line
    /// number, or `None` at EOF.
    ///
    /// The caller owns the buffer, so a line may be used after the reader is
    /// called again. The ending and a first-line BOM are removed.
    pub(crate) fn read_line(&mut self, buffer: &mut Vec<u8>) -> io::Result<Option<usize>> {
        buffer.clear();
        let read = self.inner.read_until(b'\n', buffer)?;
        if read == 0 {
            return Ok(None);
        }
        self.number += 1;
        if buffer.last() == Some(&b'\n') {
            buffer.pop();
        }
        if buffer.last() == Some(&b'\r') {
            buffer.pop();
        }
        if self.first {
            self.first = false;
            if buffer.starts_with(b"\xEF\xBB\xBF") {
                buffer.drain(..3);
            }
        }
        Ok(Some(self.number))
    }
}
