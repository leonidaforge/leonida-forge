use std::io::Cursor;
use std::sync::atomic::AtomicBool;

use lforge_core::access::{Archive, ArchiveEntry};
use lforge_core::metadata::Document;
use lforge_rage9::odrp;

/// Reads one entry's decoded payload, then decodes a `0DRP` document.
pub(crate) fn decode_odrp(
    archive: &Archive,
    entry: &ArchiveEntry,
    max_bytes: u64,
    cancel: &AtomicBool,
) -> Result<(odrp::Document, u64), String> {
    let mut bytes = Vec::new();
    archive
        .write_entry(entry, &mut bytes, Some(max_bytes), cancel)
        .map_err(|err| format!("{}: {err}", entry.display()))?;
    let decoded_bytes = bytes.len() as u64;
    if decoded_bytes > max_bytes {
        return Err(format!(
            "{}: decoded payload is over the {max_bytes} byte limit",
            entry.display()
        ));
    }
    if !odrp::is_odrp(&bytes) {
        return Err(format!(
            "{}: payload is not a 0DRP resource",
            entry.display()
        ));
    }

    let row = entry
        .row
        .ok_or_else(|| format!("{}: the entry has no native row", entry.display()))?;
    let chunks = archive
        .native()
        .metadata
        .chunk_table(row)
        .map_err(|err| format!("{}: {err}", entry.display()))?
        .ok_or_else(|| format!("{}: the entry has no chunk table", entry.display()))?;
    let split = lforge_rage9::rpf::resource::page_split(
        &mut Cursor::new(bytes.as_slice()),
        bytes.len() as u64,
        &chunks,
        lforge_rage9::rpf::RESOURCE_SYSTEM_LIMIT,
    )
    .map_err(|err| format!("{}: {err}", entry.display()))?;
    let document = lforge_core::metadata::decode_with_split(&bytes, Some(split))
        .map_err(|err| format!("{}: {err}", entry.display()))?;
    match document {
        Document::Odrp(document) => Ok((*document, decoded_bytes)),
        other => Err(format!(
            "{}: decoded as {}, not 0DRP",
            entry.display(),
            other.format()
        )),
    }
}
