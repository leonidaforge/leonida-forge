//! Reads one entry's payload, picks a parser and persists what it finds.
//!
//! A structural document is parsed whole when it fits the document limit.
//! Anything else is streamed through the scanner in bounded chunks, and each
//! chunk's candidates are committed before the next chunk is read.

use std::fs::File;
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};

use lforge_rage9::rpf::metadata::Payload;
use lforge_rage9::rpf::names::extract;
use lforge_rage9::rpf::names::{ExtractKind, Limits as StringLimits, Scanner, detect};

use super::store::{NewHash, Store, TextCandidate};
/// Bytes read before a parser is chosen. Also enough for an archive signature.
pub const PREFIX_BYTES: usize = 4096;
/// Payload bytes read per step.
pub const CHUNK_BYTES: usize = 64 * 1024;

/// Caps one entry's scan.
#[derive(Debug, Clone, Copy)]
pub struct ScanLimits {
    pub max_document_bytes: u64,
    pub max_strings: usize,
    pub min_len: usize,
    pub max_len: usize,
}

impl Default for ScanLimits {
    fn default() -> Self {
        Self {
            max_document_bytes: 64 * 1024 * 1024,
            max_strings: 100_000,
            min_len: 4,
            max_len: 512,
        }
    }
}

impl ScanLimits {
    fn strings(self) -> StringLimits {
        StringLimits {
            min_len: self.min_len,
            max_len: self.max_len,
            max_strings: self.max_strings,
        }
    }
}

/// A payload being read: a decoded RPF9 row or a file the walker spooled.
pub enum Input<'a> {
    Payload(Box<Payload>),
    File(&'a mut File),
}

impl Input<'_> {
    pub fn read(&mut self, buffer: &mut [u8], cancel: &AtomicBool) -> Result<usize, String> {
        if cancel.load(Ordering::Relaxed) {
            return Err("cancelled".to_string());
        }
        match self {
            Input::Payload(payload) => payload
                .read_cancellable(buffer, cancel)
                .map_err(|err| err.to_string()),
            Input::File(file) => file.read(buffer).map_err(|err| err.to_string()),
        }
    }
}

/// Reads up to [`PREFIX_BYTES`] and returns them, shorter at the end of input.
pub fn read_prefix(input: &mut Input<'_>, cancel: &AtomicBool) -> Result<Vec<u8>, String> {
    let mut prefix = vec![0u8; PREFIX_BYTES];
    let mut filled = 0;
    while filled < prefix.len() {
        match input.read(&mut prefix[filled..], cancel) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(err) => return Err(err),
        }
    }
    prefix.truncate(filled);
    Ok(prefix)
}

/// What a finished scan established.
#[derive(Debug, Clone)]
pub struct Outcome {
    pub format: String,
    pub strings: u64,
    pub hashes: u64,
    /// Runs that failed the candidate shape policy.
    pub rejected: u64,
    pub bytes: u64,
    /// Time spent in the format-aware extraction.
    pub extract_seconds: f64,
    /// Time spent buffering the findings into the state.
    pub persist_seconds: f64,
    /// A recoverable warning, such as a fallback to the scanner.
    pub stage: Option<&'static str>,
    pub reason: Option<String>,
}

/// Scans a payload whose first `prefix.len()` bytes were already read.
/// `extra` holds keys the caller discovered about the entry itself, such as an
/// RPF9 row's stored name fields; they are committed with the first batch.
#[allow(clippy::too_many_arguments)]
pub fn scan_input(
    store: &mut Store,
    entry: i64,
    input: &mut Input<'_>,
    prefix: Vec<u8>,
    size: Option<u64>,
    extension: Option<&str>,
    limits: ScanLimits,
    extra: &[NewHash],
    cancel: &AtomicBool,
) -> Result<Outcome, (&'static str, String)> {
    let kind = detect(&prefix, extension);
    let declared = size.unwrap_or(u64::MAX);
    let fits = declared <= limits.max_document_bytes;
    if kind.is_structural() && fits {
        let mut document = prefix;
        let mut buffer = vec![0u8; CHUNK_BYTES];
        loop {
            let n = input
                .read(&mut buffer, cancel)
                .map_err(|err| ("decoding", err))?;
            if n == 0 {
                break;
            }
            document.extend_from_slice(&buffer[..n]);
            if document.len() as u64 > limits.max_document_bytes {
                return Err((
                    "limit",
                    format!(
                        "the document grew past the {} byte structural parse limit",
                        limits.max_document_bytes
                    ),
                ));
            }
        }
        let bytes = document.len() as u64;
        let extracting = std::time::Instant::now();
        let extracted = extract::extract(kind, &document, limits.strings());
        let extract_seconds = extracting.elapsed().as_secs_f64();
        let built: Vec<NewHash> = extracted
            .hashes
            .iter()
            .map(NewHash::from)
            .chain(extra.iter().cloned())
            .collect();
        let hashes = built.len() as u64;
        let persisting = std::time::Instant::now();
        let strings = persist_candidates(store, entry, kind, &extracted.candidates, &built)
            .map_err(|err| ("storage", err))?;
        let persist_seconds = persisting.elapsed().as_secs_f64();
        let (stage, reason) = if extracted.parsed {
            let mut reason = extracted.warnings.join("; ");
            if extracted.truncated {
                reason.push_str("; candidate limit reached");
            }
            (
                (!reason.is_empty()).then_some("warning"),
                (!reason.is_empty()).then_some(reason),
            )
        } else {
            (
                Some("fallback"),
                Some(format!(
                    "the structural parser failed; the payload was scanned: {}",
                    extracted.warnings.join("; ")
                )),
            )
        };
        return Ok(Outcome {
            format: kind.name().to_string(),
            strings,
            hashes,
            rejected: extracted.rejected,
            bytes,
            extract_seconds,
            persist_seconds,
            stage,
            reason,
        });
    }

    // A streamed payload keeps the detected encoding so a UTF-16 document is
    // not scanned as UTF-8.
    let stream_kind = match kind {
        ExtractKind::Xml
        | ExtractKind::Json
        | ExtractKind::Ini
        | ExtractKind::Toml
        | ExtractKind::Yaml
        | ExtractKind::Delimited(_)
        | ExtractKind::Rbf0 => ExtractKind::Text(extract::decode(&prefix).1),
        other => other,
    };
    let mut scanner = Scanner::new(stream_kind, limits.strings());
    let mut bytes = prefix.len() as u64;
    let stream_start = std::time::Instant::now();
    let mut persist_seconds = 0.0f64;
    scanner.push(&prefix);
    let mut strings = 0u64;
    let mut truncated = false;
    let mut extra_pending = extra;
    let drain =
        |store: &mut Store, scanner: &mut Scanner, extra: &mut &[NewHash]| -> Result<u64, String> {
            let candidates = scanner.drain();
            let keys = std::mem::take(extra);
            if candidates.is_empty() && keys.is_empty() {
                return Ok(0);
            }
            persist_candidates(store, entry, kind, &candidates, keys)
        };
    let persisting = std::time::Instant::now();
    strings += drain(store, &mut scanner, &mut extra_pending).map_err(|err| ("storage", err))?;
    persist_seconds += persisting.elapsed().as_secs_f64();
    let mut buffer = vec![0u8; CHUNK_BYTES];
    loop {
        let n = input
            .read(&mut buffer, cancel)
            .map_err(|err| ("decoding", err))?;
        if n == 0 {
            break;
        }
        bytes += n as u64;
        scanner.push(&buffer[..n]);
        let persisting = std::time::Instant::now();
        strings +=
            drain(store, &mut scanner, &mut extra_pending).map_err(|err| ("storage", err))?;
        persist_seconds += persisting.elapsed().as_secs_f64();
        truncated |= scanner.truncated();
    }
    scanner.finish();
    let persisting = std::time::Instant::now();
    strings += drain(store, &mut scanner, &mut extra_pending).map_err(|err| ("storage", err))?;
    persist_seconds += persisting.elapsed().as_secs_f64();
    truncated |= scanner.truncated();
    let extract_seconds = (stream_start.elapsed().as_secs_f64() - persist_seconds).max(0.0);
    let mut stage = None;
    let mut reason = Vec::new();
    if kind.is_structural() {
        stage = Some("fallback");
        reason.push(format!(
            "the payload is {declared} bytes; it was scanned instead of parsed"
        ));
    }
    if truncated {
        reason.push(format!(
            "the {} candidate limit was reached",
            limits.max_strings
        ));
    }
    let reason = (!reason.is_empty()).then(|| reason.join("; "));
    Ok(Outcome {
        format: stream_kind.name().to_string(),
        strings,
        hashes: extra.len() as u64,
        rejected: scanner.rejected(),
        bytes,
        extract_seconds,
        persist_seconds,
        stage,
        reason,
    })
}

fn persist_candidates(
    store: &mut Store,
    entry: i64,
    kind: ExtractKind,
    candidates: &[extract::Candidate],
    extra: &[NewHash],
) -> Result<u64, String> {
    let format = kind.name();
    let texts: Vec<TextCandidate<'_>> = candidates
        .iter()
        .filter(|candidate| !crate::names::sensitive_candidate(&candidate.text))
        .map(|candidate| TextCandidate {
            text: &candidate.text,
            origin: candidate.origin.name(),
            format,
        })
        .collect();
    let count = texts.len() as u64;
    if !texts.is_empty() || !extra.is_empty() {
        store.add_batch(entry, &texts, extra)?;
    }
    Ok(count)
}

#[cfg(test)]
mod tests;
