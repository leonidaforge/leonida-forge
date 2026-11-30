//! Reads one entry's payload, picks a parser and persists what it finds.
//!
//! A structural document is parsed whole when it fits the document limit.
//! Anything else is streamed through the scanner in bounded chunks, and each
//! chunk's candidates are committed before the next chunk is read.

use std::fs::File;
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};

use lforge_rage9::rpf::metadata::{ChunkTable, Payload};
use lforge_rage9::rpf::names::extract::{self, Encoding};
use lforge_rage9::rpf::names::{ExtractKind, Limits as StringLimits, Scanner, detect};

use super::store::{NewHash, Store, TextCandidate};
use super::structured;
/// Bytes read before a parser is chosen. Also enough for an archive signature.
pub const PREFIX_BYTES: usize = 4096;
/// Payload bytes read per step.
pub const CHUNK_BYTES: usize = 64 * 1024;

/// Caps one entry's scan.
#[derive(Debug, Clone, Copy)]
pub struct ScanLimits {
    pub max_document_bytes: u64,
    /// Largest payload read whole so its decoded structures can be read.
    pub max_structured_bytes: u64,
    /// Collect hashes and nothing else. No string is extracted, so the bytes
    /// of a payload the decoders do not recognise are never scanned.
    pub hashes_only: bool,
    pub max_strings: usize,
    pub min_len: usize,
    pub max_len: usize,
}

impl Default for ScanLimits {
    fn default() -> Self {
        Self {
            max_document_bytes: 64 * 1024 * 1024,
            max_structured_bytes: 64 * 1024 * 1024,
            hashes_only: false,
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
    /// A file read from its current position, at most `remaining` bytes. The
    /// budget keeps a region of a larger file from reading past its end.
    File {
        file: &'a mut File,
        remaining: u64,
    },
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
            Input::File { file, remaining } => {
                if *remaining == 0 {
                    return Ok(0);
                }
                let take = (*remaining).min(buffer.len() as u64) as usize;
                let read = file
                    .read(&mut buffer[..take])
                    .map_err(|err| err.to_string())?;
                *remaining -= read as u64;
                Ok(read)
            }
        }
    }
}

/// Where a scan's findings go.
///
/// Reading bytes and deciding what is a candidate is one job; what becomes of a
/// candidate is the caller's. The writer stores them, and a worker thread
/// collects them for the writer instead, which is what lets a payload be
/// scanned without a connection.
pub trait Sink {
    /// Records what one chunk or document produced, and returns how many texts
    /// the scan counted as findings of its own.
    fn add(
        &mut self,
        format: &'static str,
        candidates: &[extract::Candidate],
        hashes: &[NewHash],
    ) -> Result<u64, String>;
}

/// Writes one entry's findings to the state.
pub struct StoreSink<'a> {
    store: &'a mut Store,
    entry: i64,
}

impl<'a> StoreSink<'a> {
    pub fn new(store: &'a mut Store, entry: i64) -> Self {
        Self { store, entry }
    }

    /// Records everything a scan collected away from the state, in the order it
    /// found it. A payload scanned on a worker records exactly what it would
    /// have recorded in place, because both go through the same sink.
    pub fn replay(&mut self, collected: &Collected) -> Result<(), String> {
        let mut texts: Vec<TextCandidate<'_>> = Vec::with_capacity(REPLAY_BATCH);
        for (candidate, format) in &collected.texts {
            texts.push(TextCandidate {
                text: &candidate.text,
                origin: candidate.origin.name(),
                format,
            });
            if texts.len() >= REPLAY_BATCH {
                self.store.add_batch(self.entry, &texts, &[])?;
                texts.clear();
            }
        }
        if !texts.is_empty() || !collected.hashes.is_empty() {
            self.store
                .add_batch(self.entry, &texts, &collected.hashes)?;
        }
        Ok(())
    }
}

/// Texts replayed into the state per call.
const REPLAY_BATCH: usize = 4_096;

impl Sink for StoreSink<'_> {
    fn add(
        &mut self,
        format: &'static str,
        candidates: &[extract::Candidate],
        hashes: &[NewHash],
    ) -> Result<u64, String> {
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
        if !texts.is_empty() || !hashes.is_empty() {
            self.store.add_batch(self.entry, &texts, hashes)?;
        }
        Ok(count)
    }
}

/// Keeps what a scan found, for a scan that runs away from the state.
///
/// The writer replays this into [`StoreSink`], so a payload scanned on a worker
/// thread records exactly what it would have recorded in place.
#[derive(Debug, Default)]
pub struct Collected {
    /// Candidate and the format that produced it, in discovery order.
    pub texts: Vec<(extract::Candidate, &'static str)>,
    pub hashes: Vec<NewHash>,
    /// How many texts were counted as findings.
    pub count: u64,
}

impl Sink for Collected {
    fn add(
        &mut self,
        format: &'static str,
        candidates: &[extract::Candidate],
        hashes: &[NewHash],
    ) -> Result<u64, String> {
        let mut count = 0u64;
        for candidate in candidates {
            if crate::names::sensitive_candidate(&candidate.text) {
                continue;
            }
            self.texts.push((candidate.clone(), format));
            count += 1;
        }
        self.count += count;
        self.hashes.extend_from_slice(hashes);
        Ok(count)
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
    /// Runs at least the minimum length that the shape policy rejected.
    pub rejected: u64,
    /// Sequences shorter than the minimum, which were never candidates.
    pub excluded_short: u64,
    pub bytes: u64,
    /// Time spent in the format-aware extraction.
    pub extract_seconds: f64,
    /// Time spent in the UTF-16 passes a binary payload needs.
    pub wide_seconds: f64,
    /// Time spent buffering the findings into the state.
    pub persist_seconds: f64,
    /// A recoverable warning, such as a fallback to the scanner.
    pub stage: Option<&'static str>,
    pub reason: Option<String>,
}

/// Scans a payload whose first `prefix.len()` bytes were already read.
/// `extra` holds keys the caller discovered about the entry itself, such as an
/// RPF9 row's stored name fields; they are committed with the first batch.
/// `chunks` is the row's chunk table, which a 0DRP payload needs to be split.
#[allow(clippy::too_many_arguments)]
pub fn scan_input(
    sink: &mut dyn Sink,
    input: &mut Input<'_>,
    prefix: Vec<u8>,
    size: Option<u64>,
    extension: Option<&str>,
    limits: ScanLimits,
    extra: &[NewHash],
    chunks: Option<&ChunkTable>,
    cancel: &AtomicBool,
) -> Result<Outcome, (&'static str, String)> {
    let kind = detect(&prefix, extension);
    let declared = size.unwrap_or(u64::MAX);
    let fits = declared <= limits.max_document_bytes;
    // A payload a decoder may read is held whole, so its established hash
    // positions can be read from the parsed structure instead of guessed from
    // its bytes. Payloads past the limit are streamed and say so.
    let structured_fits = declared <= limits.max_structured_bytes;
    if limits.hashes_only && !kind.is_structural() {
        // Only a payload a decoder reads can carry hashes. The rest is bytes,
        // and bytes are somebody else's phase.
        if !structured_fits {
            return Ok(Outcome {
                format: kind.name().to_string(),
                strings: 0,
                hashes: 0,
                rejected: 0,
                excluded_short: 0,
                bytes: 0,
                extract_seconds: 0.0,
                wide_seconds: 0.0,
                persist_seconds: 0.0,
                stage: Some("limit"),
                reason: Some(format!(
                    "the payload is {declared} bytes, past the {} byte structured read limit; \
                     its hash positions were not read",
                    limits.max_structured_bytes
                )),
            });
        }
        let document = read_whole(input, prefix, limits.max_structured_bytes, cancel)
            .map_err(|err| ("decoding", err))?;
        let bytes = document.len() as u64;
        let extracting = std::time::Instant::now();
        let structured = structured::hashes(&document, chunks);
        let built: Vec<NewHash> = structured
            .hashes
            .into_iter()
            .chain(extra.iter().cloned())
            .collect();
        let extract_seconds = extracting.elapsed().as_secs_f64();
        let hashes = built.len() as u64;
        let persisting = std::time::Instant::now();
        sink.add(kind.name(), &[], &built)
            .map_err(|err| ("storage", err))?;
        let persist_seconds = persisting.elapsed().as_secs_f64();
        let (stage, reason) = match structured.reason {
            Some(err) => (
                Some("warning"),
                Some(format!("the payload's structures were not read: {err}")),
            ),
            None => (None, None),
        };
        return Ok(Outcome {
            format: structured.format.unwrap_or(kind.name()).to_string(),
            strings: 0,
            hashes,
            rejected: 0,
            excluded_short: 0,
            bytes,
            extract_seconds,
            wide_seconds: 0.0,
            persist_seconds,
            stage,
            reason,
        });
    }
    if !kind.is_structural() && structured_fits {
        return read_whole(input, prefix, limits.max_structured_bytes, cancel)
            .map_err(|err| ("decoding", err))
            .and_then(|document| scan_binary(sink, &document, kind, limits, extra, chunks));
    }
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
        let structured = structured::hashes(&document, chunks);
        let extract_seconds = extracting.elapsed().as_secs_f64();
        let built: Vec<NewHash> = extracted
            .hashes
            .iter()
            .map(NewHash::from)
            .chain(structured.hashes)
            .chain(extra.iter().cloned())
            .collect();
        let hashes = built.len() as u64;
        let persisting = std::time::Instant::now();
        let candidates: &[extract::Candidate] = if limits.hashes_only {
            &[]
        } else {
            &extracted.candidates
        };
        let strings = sink
            .add(kind.name(), candidates, &built)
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
            excluded_short: extracted.excluded_short,
            bytes,
            extract_seconds,
            wide_seconds: 0.0,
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
    let mut wide = Wide::new(stream_kind, limits.strings());
    let mut bytes = prefix.len() as u64;
    let mut seconds = StreamSeconds::default();
    let mut strings = 0u64;
    let mut truncated = false;
    let mut extra_pending = extra;
    strings += stream_chunk(
        sink,
        kind,
        &mut scanner,
        &mut wide,
        &prefix,
        &mut extra_pending,
        &mut truncated,
        &mut seconds,
    )
    .map_err(|err| ("storage", err))?;
    let mut buffer = vec![0u8; CHUNK_BYTES];
    loop {
        let n = input
            .read(&mut buffer, cancel)
            .map_err(|err| ("decoding", err))?;
        if n == 0 {
            break;
        }
        bytes += n as u64;
        strings += stream_chunk(
            sink,
            kind,
            &mut scanner,
            &mut wide,
            &buffer[..n],
            &mut extra_pending,
            &mut truncated,
            &mut seconds,
        )
        .map_err(|err| ("storage", err))?;
    }
    let extracting = std::time::Instant::now();
    scanner.finish();
    let candidates = scanner.drain();
    let keyed = std::mem::take(&mut extra_pending);
    truncated |= scanner.truncated();
    seconds.extract += extracting.elapsed().as_secs_f64();
    let scanning = std::time::Instant::now();
    let found = wide.finish();
    seconds.wide += scanning.elapsed().as_secs_f64();
    let persisting = std::time::Instant::now();
    if !candidates.is_empty() || !keyed.is_empty() {
        strings += sink
            .add(kind.name(), &candidates, keyed)
            .map_err(|err| ("storage", err))?;
    }
    strings += wide.persist(sink, found).map_err(|err| ("storage", err))?;
    seconds.persist += persisting.elapsed().as_secs_f64();
    truncated |= wide.truncated();
    let mut stage = None;
    let mut reason = Vec::new();
    if kind.is_structural() {
        stage = Some("fallback");
        reason.push(format!(
            "the payload is {declared} bytes; it was scanned instead of parsed"
        ));
    } else if let Some(format) = structured::recognised(&prefix) {
        // The payload is a document whose hash positions could not be read
        // because reading it whole would exceed the limit. Saying so keeps the
        // missing coverage from looking like a document with no hashes.
        reason.push(format!(
            "the payload is {format} and {declared} bytes, past the {} byte structured read \
             limit; its stored hash positions were not read",
            limits.max_structured_bytes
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
        rejected: scanner.rejected() + wide.rejected(),
        excluded_short: scanner.excluded_short() + wide.excluded_short(),
        bytes,
        extract_seconds: seconds.extract,
        wide_seconds: seconds.wide,
        persist_seconds: seconds.persist,
        stage,
        reason,
    })
}

/// How a streamed payload's time divides. The narrow pass, the wide passes and
/// the state write have different costs and different remedies, so they are
/// measured apart.
#[derive(Debug, Default, Clone, Copy)]
struct StreamSeconds {
    extract: f64,
    wide: f64,
    persist: f64,
}

/// Scans one chunk of a streamed payload and writes what it found.
#[allow(clippy::too_many_arguments)]
fn stream_chunk(
    sink: &mut dyn Sink,
    kind: ExtractKind,
    scanner: &mut Scanner,
    wide: &mut Wide,
    chunk: &[u8],
    extra: &mut &[NewHash],
    truncated: &mut bool,
    seconds: &mut StreamSeconds,
) -> Result<u64, String> {
    let extracting = std::time::Instant::now();
    scanner.push(chunk);
    let candidates = scanner.drain();
    let keyed = std::mem::take(extra);
    *truncated |= scanner.truncated();
    seconds.extract += extracting.elapsed().as_secs_f64();
    let scanning = std::time::Instant::now();
    let found = wide.scan(chunk);
    seconds.wide += scanning.elapsed().as_secs_f64();
    let persisting = std::time::Instant::now();
    let mut strings = 0u64;
    if !candidates.is_empty() || !keyed.is_empty() {
        strings += sink.add(kind.name(), &candidates, keyed)?;
    }
    strings += wide.persist(sink, found)?;
    seconds.persist += persisting.elapsed().as_secs_f64();
    Ok(strings)
}

/// Reads the rest of a payload into one buffer, refusing to grow past `limit`.
fn read_whole(
    input: &mut Input<'_>,
    prefix: Vec<u8>,
    limit: u64,
    cancel: &AtomicBool,
) -> Result<Vec<u8>, String> {
    let mut document = prefix;
    let mut buffer = vec![0u8; CHUNK_BYTES];
    loop {
        let n = input.read(&mut buffer, cancel)?;
        if n == 0 {
            break;
        }
        document.extend_from_slice(&buffer[..n]);
        if document.len() as u64 > limit {
            return Err(format!(
                "the payload is larger than the {limit} byte structured read limit"
            ));
        }
    }
    Ok(document)
}

/// Scans a payload held in memory, reading both its strings and the hash
/// positions its own decoder establishes.
fn scan_binary(
    sink: &mut dyn Sink,
    document: &[u8],
    kind: ExtractKind,
    limits: ScanLimits,
    extra: &[NewHash],
    chunks: Option<&ChunkTable>,
) -> Result<Outcome, (&'static str, String)> {
    let bytes = document.len() as u64;
    let extracting = std::time::Instant::now();
    let structured = structured::hashes(document, chunks);
    let mut pending: std::vec::IntoIter<NewHash> = structured
        .hashes
        .into_iter()
        .chain(extra.iter().cloned())
        .collect::<Vec<_>>()
        .into_iter();
    let hashes = pending.len() as u64;
    let structured_seconds = extracting.elapsed().as_secs_f64();
    let mut scanner = Scanner::new(kind, limits.strings());
    let mut wide = Wide::new(kind, limits.strings());
    let mut seconds = StreamSeconds::default();
    let mut strings = 0u64;
    let mut truncated = false;
    for chunk in document.chunks(CHUNK_BYTES) {
        let scanning = std::time::Instant::now();
        scanner.push(chunk);
        let candidates = scanner.drain();
        truncated |= scanner.truncated();
        seconds.extract += scanning.elapsed().as_secs_f64();
        let scanning = std::time::Instant::now();
        let found = wide.scan(chunk);
        seconds.wide += scanning.elapsed().as_secs_f64();
        let keys: Vec<NewHash> = pending.by_ref().collect();
        let persisting = std::time::Instant::now();
        if !candidates.is_empty() || !keys.is_empty() {
            strings += sink
                .add(kind.name(), &candidates, &keys)
                .map_err(|err| ("storage", err))?;
        }
        strings += wide.persist(sink, found).map_err(|err| ("storage", err))?;
        seconds.persist += persisting.elapsed().as_secs_f64();
    }
    let scanning = std::time::Instant::now();
    scanner.finish();
    let candidates = scanner.drain();
    truncated |= scanner.truncated();
    seconds.extract += scanning.elapsed().as_secs_f64();
    let scanning = std::time::Instant::now();
    let found = wide.finish();
    seconds.wide += scanning.elapsed().as_secs_f64();
    let persisting = std::time::Instant::now();
    if !candidates.is_empty() {
        strings += sink
            .add(kind.name(), &candidates, &[])
            .map_err(|err| ("storage", err))?;
    }
    strings += wide.persist(sink, found).map_err(|err| ("storage", err))?;
    seconds.persist += persisting.elapsed().as_secs_f64();
    truncated |= wide.truncated();
    let mut reason = Vec::new();
    if let Some(err) = structured.reason {
        reason.push(format!(
            "the payload is {} but its structures were not read: {err}",
            structured.format.unwrap_or("a recognised document")
        ));
    }
    if truncated {
        reason.push(format!(
            "the {} candidate limit was reached",
            limits.max_strings
        ));
    }
    let stage = if truncated || !reason.is_empty() {
        // Whatever was recorded, the strings were still scanned: this is a
        // warning on a scanned entry, not a failure.
        Some("warning")
    } else {
        None
    };
    Ok(Outcome {
        format: structured.format.unwrap_or(kind.name()).to_string(),
        strings,
        hashes,
        rejected: scanner.rejected() + wide.rejected(),
        excluded_short: scanner.excluded_short() + wide.excluded_short(),
        bytes,
        extract_seconds: seconds.extract + structured_seconds,
        wide_seconds: seconds.wide,
        persist_seconds: seconds.persist,
        stage,
        reason: (!reason.is_empty()).then(|| reason.join("; ")),
    })
}

/// The extra passes a binary payload needs: UTF-16 text in both byte orders.
///
/// The scanner understands UTF-16 only when a byte-order mark selects it, and
/// a binary payload has no byte-order mark. Wide strings inside one are still
/// real strings, so each binary payload is scanned a second and a third time.
/// Each scanner keeps its own partial state, so a string that straddles a read
/// boundary is assembled rather than split.
struct Wide {
    /// `le` and `be`, in that order.
    scanners: [Scanner; 2],
    /// Whether this payload needs the passes at all.
    active: bool,
    /// Whether wide text has been seen. Until it is, a chunk with no zero byte
    /// beside an ASCII character is skipped, because it cannot hold any.
    enabled: bool,
}

impl Wide {
    fn new(kind: ExtractKind, limits: StringLimits) -> Self {
        Self {
            scanners: [
                Scanner::new(ExtractKind::Text(Encoding::Utf16Le), limits),
                Scanner::new(ExtractKind::Text(Encoding::Utf16Be), limits),
            ],
            active: matches!(kind, ExtractKind::Binary),
            enabled: false,
        }
    }

    /// Scans one chunk in both byte orders and returns what they found. The
    /// write is [`Wide::persist`]'s, so reading and storing are timed apart.
    fn scan(&mut self, chunk: &[u8]) -> WideFound {
        let mut found = WideFound::default();
        if !self.active {
            return found;
        }
        if !self.enabled {
            // Wide text puts a zero byte beside every ASCII character. A chunk
            // without such a pair cannot hold any, so it costs one byte scan
            // instead of two full passes. Once wide text appears the passes stay
            // on, so a string that crosses a boundary is still assembled.
            if !has_wide_pairs(chunk) {
                return found;
            }
            self.enabled = true;
        }
        let [le, be] = &mut self.scanners;
        le.push(chunk);
        found.le = le.drain();
        be.push(chunk);
        found.be = be.drain();
        found
    }

    /// Closes both passes and returns what they had left.
    fn finish(&mut self) -> WideFound {
        let mut found = WideFound::default();
        if !self.active || !self.enabled {
            return found;
        }
        let [le, be] = &mut self.scanners;
        le.finish();
        found.le = le.drain();
        be.finish();
        found.be = be.drain();
        found
    }

    fn persist(&self, sink: &mut dyn Sink, found: WideFound) -> Result<u64, String> {
        let mut added = 0;
        for (candidates, format) in [(found.le, "binary-utf16le"), (found.be, "binary-utf16be")] {
            if candidates.is_empty() {
                continue;
            }
            added += sink.add(format, &candidates, &[])?;
        }
        Ok(added)
    }

    fn truncated(&self) -> bool {
        self.enabled && self.scanners.iter().any(Scanner::truncated)
    }

    fn rejected(&self) -> u64 {
        if !self.enabled {
            return 0;
        }
        self.scanners.iter().map(Scanner::rejected).sum()
    }

    fn excluded_short(&self) -> u64 {
        if !self.enabled {
            return 0;
        }
        self.scanners.iter().map(Scanner::excluded_short).sum()
    }
}

/// What the two wide passes found in one chunk.
#[derive(Debug, Default)]
struct WideFound {
    le: Vec<extract::Candidate>,
    be: Vec<extract::Candidate>,
}

/// Whether the bytes could hold wide text: a zero byte beside an ASCII
/// character, in either byte order.
fn has_wide_pairs(chunk: &[u8]) -> bool {
    let mut previous: u8 = 0;
    for &byte in chunk {
        if (previous == 0 && byte.is_ascii_graphic()) || (byte == 0 && previous.is_ascii_graphic())
        {
            return true;
        }
        previous = byte;
    }
    false
}

#[cfg(test)]
mod tests;
