//! Read-only access to GTA VI RPF9 archives.
//!
//! The engine processes most of the table of contents in place before reading
//! it, with algorithms that are not known; [`metadata`] parses the table once
//! it is available in that processed form. The native table of contents is the
//! only source of entries, and a processed table needs a local executable to
//! authenticate it.
//!
//! This module owns the archive header and the byte ranges it declares.
//! [`names`] resolves stored keys against name tables, and [`resource`] locates
//! the pages of a native resource row.

pub mod metadata;
pub mod names;
pub mod resource;

use std::fmt;
use std::io::{self, Read, Seek, SeekFrom};

use crate::resource::{Layout, Segment};

pub const MAGIC: [u8; 4] = *b"9FPR";
pub const HEADER_LEN: usize = 0x40;
/// Data offsets are multiples of this.
pub const ALIGN: u64 = 16;
/// Largest system segment read to find a resource page map.
pub const RESOURCE_SYSTEM_LIMIT: u64 = 64 << 20;

#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    NotRpf9,
    InvalidHeader(String),
    Cancelled,
    TooLarge {
        len: u64,
        limit: u64,
    },
    /// The archive no longer matches its index.
    Changed(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(err) => err.fmt(f),
            Error::NotRpf9 => f.write_str("not an RPF9 archive"),
            Error::InvalidHeader(reason) => write!(f, "invalid RPF9 header: {reason}"),
            Error::Cancelled => f.write_str("cancelled"),
            Error::TooLarge { len, limit } => {
                write!(
                    f,
                    "the entry is too large to read ({len} bytes, limit {limit})"
                )
            }
            Error::Changed(reason) => write!(f, "the archive has changed: {reason}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<io::Error> for Error {
    fn from(err: io::Error) -> Self {
        Error::Io(err)
    }
}

impl From<Error> for io::Error {
    fn from(err: Error) -> Self {
        match err {
            Error::Io(err) => err,
            Error::Cancelled => io::Error::new(io::ErrorKind::Interrupted, "cancelled"),
            Error::NotRpf9 | Error::InvalidHeader(_) => {
                io::Error::new(io::ErrorKind::InvalidData, err.to_string())
            }
            other => io::Error::other(other.to_string()),
        }
    }
}

pub fn is_rpf9(signature: &[u8]) -> bool {
    signature.starts_with(&MAGIC)
}

/// The fixed 64-byte header. Only the magic and the end of the table of
/// contents are understood; the other fields are kept as raw bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header {
    bytes: [u8; HEADER_LEN],
}

impl Header {
    pub fn parse(bytes: &[u8], archive_len: u64) -> Result<Self, Error> {
        if !is_rpf9(bytes) {
            return Err(Error::NotRpf9);
        }
        let bytes: [u8; HEADER_LEN] = bytes
            .get(..HEADER_LEN)
            .and_then(|bytes| bytes.try_into().ok())
            .ok_or_else(|| Error::InvalidHeader("the file is shorter than the header".into()))?;
        let header = Self { bytes };
        let toc_end = header.toc_end();
        if toc_end < HEADER_LEN as u64 {
            return Err(Error::InvalidHeader(format!(
                "the table of contents ends at {toc_end:#x}, inside the header"
            )));
        }
        if toc_end > archive_len {
            return Err(Error::InvalidHeader(format!(
                "the table of contents ends at {toc_end:#x}, after the end of the file ({archive_len:#x})"
            )));
        }
        header.payload_end(archive_len)?;
        Ok(header)
    }

    pub fn bytes(&self) -> &[u8; HEADER_LEN] {
        &self.bytes
    }

    /// The little-endian `u32` at `offset`, which must be within the header.
    pub fn u32_at(&self, offset: usize) -> u32 {
        let bytes = self.bytes[offset..offset + 4].try_into().expect("4 bytes");
        u32::from_le_bytes(bytes)
    }

    /// The end of the encrypted table of contents, which starts after the header.
    pub fn toc_end(&self) -> u64 {
        self.u32_at(0x04).into()
    }

    /// The byte length of the trailing region, the `u32` at `0x0C`. Its
    /// contents are not interpreted.
    pub fn trailer_len(&self) -> u32 {
        self.u32_at(0x0C)
    }

    /// The end of the stored payload data: `archive_len - hdr[0x0C]`.
    ///
    /// A zero length declares no trailing region and leaves the whole file
    /// available; every archive of the measured population declares one. A
    /// declared boundary must be a multiple of [`ALIGN`], lie above the end
    /// of the table of contents and below the end of the file.
    pub fn payload_end(&self, archive_len: u64) -> Result<u64, Error> {
        let trailer = u64::from(self.trailer_len());
        if trailer == 0 {
            return Ok(archive_len);
        }
        let end = archive_len.checked_sub(trailer).ok_or_else(|| {
            Error::InvalidHeader(format!(
                "the {trailer}-byte trailing region is longer than the {archive_len}-byte file"
            ))
        })?;
        if end % ALIGN != 0 {
            return Err(Error::InvalidHeader(format!(
                "the trailing region starts at {end:#x}, not on a {ALIGN}-byte boundary"
            )));
        }
        if end <= self.toc_end() {
            return Err(Error::InvalidHeader(format!(
                "the trailing region starts at {end:#x}, at or before the end of the table of contents ({:#x})",
                self.toc_end()
            )));
        }
        Ok(end)
    }
}

pub fn read_header(source: &mut (impl Read + Seek)) -> Result<Header, Error> {
    let len = source.seek(SeekFrom::End(0))?;
    source.seek(SeekFrom::Start(0))?;
    let mut bytes = Vec::with_capacity(HEADER_LEN);
    source.take(HEADER_LEN as u64).read_to_end(&mut bytes)?;
    Header::parse(&bytes, len)
}

/// The segment and 1-based position of `page` within its segment.
pub fn page_label(layout: &Layout, position: usize) -> (Segment, usize) {
    let page = &layout.pages[position];
    let before = layout.pages[..position]
        .iter()
        .filter(|other| other.segment == page.segment)
        .count();
    (page.segment, before + 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn header(toc_end: u32, trailer: u32, len: usize) -> Vec<u8> {
        let mut bytes = vec![0u8; len.max(HEADER_LEN)];
        bytes[..4].copy_from_slice(&MAGIC);
        bytes[0x04..0x08].copy_from_slice(&toc_end.to_le_bytes());
        bytes[0x0C..0x10].copy_from_slice(&trailer.to_le_bytes());
        bytes
    }

    #[test]
    fn recognises_the_signature() {
        assert!(is_rpf9(b"9FPR"));
        assert!(!is_rpf9(b"RPF9"));
        assert!(!is_rpf9(b""));
    }

    #[test]
    fn parses_the_declared_table_boundary() {
        let parsed = Header::parse(&header(0x40, 0, HEADER_LEN), HEADER_LEN as u64).unwrap();
        assert_eq!(parsed.toc_end(), 0x40);
        assert_eq!(parsed.trailer_len(), 0);
        assert_eq!(
            parsed.payload_end(HEADER_LEN as u64).unwrap(),
            HEADER_LEN as u64
        );
    }

    #[test]
    fn rejects_a_table_that_ends_inside_the_header() {
        let err = Header::parse(&header(0x20, 0, HEADER_LEN), HEADER_LEN as u64);
        assert!(matches!(err, Err(Error::InvalidHeader(_))));
    }

    #[test]
    fn rejects_a_table_that_ends_after_the_file() {
        let err = Header::parse(&header(0x80, 0, HEADER_LEN), HEADER_LEN as u64);
        assert!(matches!(err, Err(Error::InvalidHeader(_))));
    }

    #[test]
    fn rejects_a_trailing_region_off_the_alignment() {
        let err = Header::parse(&header(0x40, 0x10, 0x105), 0x105);
        assert!(matches!(err, Err(Error::InvalidHeader(_))));
    }

    #[test]
    fn rejects_a_trailing_region_longer_than_the_file() {
        let err = Header::parse(&header(0x40, 0x100, HEADER_LEN), HEADER_LEN as u64);
        assert!(matches!(err, Err(Error::InvalidHeader(_))));
    }

    #[test]
    fn rejects_data_without_the_signature() {
        assert!(matches!(
            Header::parse(b"not an archive", 14),
            Err(Error::NotRpf9)
        ));
    }

    #[test]
    fn reads_the_header_from_a_source() {
        let mut source = Cursor::new(header(0x40, 0, HEADER_LEN));
        let parsed = read_header(&mut source).unwrap();
        assert_eq!(parsed.toc_end(), 0x40);
        assert!(matches!(
            read_header(&mut Cursor::new(Vec::new())),
            Err(Error::NotRpf9)
        ));
    }
}
