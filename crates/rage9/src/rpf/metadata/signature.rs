//! RSASSA-PKCS1-v1_5 with SHA-256 verification for the RPF9 metadata
//! signature.
//!
//! The engine fixes the scheme: a 256-byte signature, SHA-256, PKCS#1 v1.5
//! block type 1 and the SHA-256 DigestInfo payload. It also fixes the signed
//! spans, which are the metadata bytes after step 1 and before steps 4 and 5.
//!
//! The public key is read from the caller's executable. It is not bundled and
//! no storage address is assumed: candidate key-table entries are recognized by
//! their `(key_id << 32) | 0x05000000` store key and a valid DER
//! `rsaEncryption` SubjectPublicKeyInfo.
//!
//! Nothing here prints or returns key material, signature bytes or decrypted
//! metadata.

use std::fmt;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};

use lforge_binary::pe::{ExecutableView, Section};
use rsa::pkcs1v15::Pkcs1v15Sign;
use rsa::pkcs8::DecodePublicKey;
use rsa::traits::PublicKeyParts;
use rsa::{BigUint, RsaPublicKey};
use sha2::{Digest, Sha256};

use super::{Stored, u16_at, u32_at, u64_at};

/// Signature length fixed by the engine.
pub const SIGNATURE_LEN: usize = 0x100;
/// The only key-store namespace observed in the verifier.
const KEY_STORE_NAMESPACE: u64 = 0x0500_0000;
/// Larger key blobs are not read.
const MAX_KEY_BLOB: u64 = 64 * 1024;
/// Raw bytes read per key-table scan step.
const KEY_SCAN_CHUNK: usize = 1024 * 1024;
/// Key-table scan bounds.
const MAX_KEY_SCAN_BYTES: u64 = 256 * 1024 * 1024;
const MAX_KEY_SCAN_OFFSETS: u64 = 33_554_432;
/// Offsets between cancellation checks.
const CANCEL_CHECK_OFFSETS: u64 = 4096;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignatureError {
    /// No B sub-block 6 or 2 exists.
    Missing,
    /// The signature record, spans or lengths are invalid.
    Malformed(&'static str),
    /// The record's message type is not 0 or 1.
    UnsupportedMessageType(u8),
    /// No key-table entry matches the archive's key identifier.
    KeyNotFound,
    /// More than one key-table entry matches.
    KeyAmbiguous,
    /// A matching key entry does not hold a usable RSA-2048 key.
    KeyMalformed(&'static str),
    /// The signature does not verify.
    Invalid,
    /// The caller cancelled the scan.
    Cancelled,
    /// A scan bound was exceeded.
    ResourceLimit { what: &'static str, limit: u64 },
    /// The executable could not be read.
    Image(&'static str),
}

impl fmt::Display for SignatureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SignatureError::Missing => f.write_str("no signature sub-block"),
            SignatureError::Malformed(reason) => write!(f, "malformed signature record: {reason}"),
            SignatureError::UnsupportedMessageType(kind) => {
                write!(f, "unsupported signature message type {kind}")
            }
            SignatureError::KeyNotFound => f.write_str("no verification key"),
            SignatureError::KeyAmbiguous => f.write_str("more than one verification key"),
            SignatureError::KeyMalformed(reason) => {
                write!(f, "malformed verification key: {reason}")
            }
            SignatureError::Invalid => f.write_str("signature does not verify"),
            SignatureError::Cancelled => f.write_str("cancelled"),
            SignatureError::ResourceLimit { what, limit } => {
                write!(f, "the {what} exceeds the limit of {limit}")
            }
            SignatureError::Image(reason) => {
                write!(f, "the executable could not be read: {reason}")
            }
        }
    }
}

impl std::error::Error for SignatureError {}

/// A parsed signature record. Its fields are not printed.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct SignatureRecord {
    pub message_type: u8,
    pub key_id: u32,
    pub signature: Range<usize>,
}

impl fmt::Debug for SignatureRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SignatureRecord")
            .field("message_type", &self.message_type)
            .finish_non_exhaustive()
    }
}

/// Reads the signature record from the post-step-1 `B` block. Sub-block 6 is
/// preferred; sub-block 2 is the fallback with message type 0.
pub(crate) fn record(stored: &Stored, bytes: &[u8]) -> Result<SignatureRecord, SignatureError> {
    match record_for(stored, bytes, 6) {
        Err(SignatureError::Missing) => record_for(stored, bytes, 2),
        result => result,
    }
}

fn record_for(
    stored: &Stored,
    bytes: &[u8],
    sub_block: u16,
) -> Result<SignatureRecord, SignatureError> {
    let offset = stored
        .sub_block(bytes, sub_block)
        .ok_or(SignatureError::Missing)?;
    let b = stored.layout().b_block.clone();
    let start = b
        .start
        .checked_add(offset as usize)
        .ok_or(SignatureError::Malformed("the signature offset overflows"))?;
    let header_end = start
        .checked_add(4)
        .ok_or(SignatureError::Malformed("the signature header overflows"))?;
    let end = header_end
        .checked_add(SIGNATURE_LEN)
        .ok_or(SignatureError::Malformed("the signature length overflows"))?;
    if start < b.start || end > b.end || end > bytes.len() {
        return Err(SignatureError::Malformed(
            "the signature record lies outside the B block",
        ));
    }
    let (message_type, key_id) = if sub_block == 6 {
        (
            bytes[start],
            u16_at(bytes, start + 2)
                .map(u32::from)
                .ok_or(SignatureError::Malformed("short signature header"))?,
        )
    } else {
        (
            0,
            u32_at(bytes, start).ok_or(SignatureError::Malformed("short signature header"))?,
        )
    };
    if message_type > 1 {
        return Err(SignatureError::UnsupportedMessageType(message_type));
    }
    Ok(SignatureRecord {
        message_type,
        key_id,
        signature: header_end..end,
    })
}

/// The exact message spans the engine hashes, in order, over the post-step-1
/// metadata. The signature bytes are excluded.
pub(crate) fn message_spans(
    stored: &Stored,
    record: &SignatureRecord,
) -> Result<Vec<Range<usize>>, SignatureError> {
    let primary = stored.prefix().primary_len as usize;
    let metadata = stored.prefix().metadata_len as usize;
    let signature = &record.signature;
    if signature.end > metadata || signature.start > signature.end {
        return Err(SignatureError::Malformed(
            "the signature lies outside the metadata area",
        ));
    }
    if signature.start < 0x18 || signature.end > primary {
        return Err(SignatureError::Malformed(
            "the signed spans are outside the primary area",
        ));
    }
    let mut spans = Vec::with_capacity(4);
    spans.push(0..0x10);
    if record.message_type == 1 {
        spans.push(0x18..signature.start);
        spans.push(signature.end..primary);
    } else {
        spans.push(signature.end..primary);
    }
    if metadata > primary {
        spans.push(primary..metadata);
    }
    if spans
        .iter()
        .any(|span| span.start > span.end || span.end > metadata)
    {
        return Err(SignatureError::Malformed("a signed span is out of range"));
    }
    Ok(spans)
}

/// Concatenates the signed spans. The caller MUST have checked the spans.
pub(crate) fn message(bytes: &[u8], spans: &[Range<usize>]) -> Vec<u8> {
    let len = spans.iter().map(|span| span.len()).sum();
    let mut message = Vec::with_capacity(len);
    for span in spans {
        message.extend_from_slice(&bytes[span.clone()]);
    }
    message
}

/// Verifies a PKCS#1 v1.5 SHA-256 signature. The signature length MUST match
/// the modulus; the cryptographic library checks the padding and DigestInfo.
///
/// The engine hashes the signed message itself and passes that digest to the
/// RSA verifier, which applies SHA-256 again. The signed value is therefore the
/// double hash of the message.
pub fn verify_message(
    key: &RsaPublicKey,
    message: &[u8],
    signature: &[u8],
) -> Result<(), SignatureError> {
    if signature.len() != key.size() || signature.len() != SIGNATURE_LEN {
        return Err(SignatureError::Malformed(
            "the signature length does not match the key",
        ));
    }
    let message_digest = Sha256::digest(message);
    let signed = Sha256::digest(message_digest);
    key.verify(Pkcs1v15Sign::new::<Sha256>(), &signed, signature)
        .map_err(|_| SignatureError::Invalid)
}

/// Resolves the public key for `key_id` from a static key-table entry in the
/// executable. One match is required.
pub fn resolve_public_key(
    image: &ExecutableView,
    key_id: u32,
    cancel: &AtomicBool,
) -> Result<RsaPublicKey, SignatureError> {
    let wanted = (u64::from(key_id) << 32) | KEY_STORE_NAMESPACE;
    let sections: Vec<&Section> = image
        .sections()
        .iter()
        .filter(|section| {
            section.is_read_only() && section.is_initialized() && !section.is_executable()
        })
        .collect();
    let scan_bytes: u64 = sections
        .iter()
        .map(|section| u64::from(section.raw_size))
        .sum();
    if scan_bytes > MAX_KEY_SCAN_BYTES {
        return Err(SignatureError::ResourceLimit {
            what: "key-table scan",
            limit: MAX_KEY_SCAN_BYTES,
        });
    }

    let mut found = Vec::new();
    let mut offsets = 0u64;
    for section in sections {
        scan_section(image, cancel, section, wanted, &mut offsets, &mut found)?;
    }
    match found.len() {
        0 => Err(SignatureError::KeyNotFound),
        1 => Ok(found.pop().expect("one key")),
        _ => Err(SignatureError::KeyAmbiguous),
    }
}

fn scan_section(
    image: &ExecutableView,
    cancel: &AtomicBool,
    section: &Section,
    wanted: u64,
    offsets: &mut u64,
    found: &mut Vec<RsaPublicKey>,
) -> Result<(), SignatureError> {
    let size = section.raw_size as usize;
    if size < 0x18 {
        return Ok(());
    }
    let base_rva = u64::from(section.virtual_address);
    let mut chunk_start = 0usize;
    while chunk_start + 0x18 <= size {
        if cancel.load(Ordering::Relaxed) {
            return Err(SignatureError::Cancelled);
        }
        let window = (size - chunk_start).min(KEY_SCAN_CHUNK);
        let read_len = (window + 0x18).min(size - chunk_start);
        let bytes = image
            .read_rva(base_rva + chunk_start as u64, read_len)
            .map_err(|_| SignatureError::Image("a data section cannot be read"))?;
        let mut local = 0usize;
        while local + 0x18 <= read_len && local < window {
            *offsets += 1;
            if *offsets > MAX_KEY_SCAN_OFFSETS {
                return Err(SignatureError::ResourceLimit {
                    what: "key-table scan steps",
                    limit: MAX_KEY_SCAN_OFFSETS,
                });
            }
            if offsets.is_multiple_of(CANCEL_CHECK_OFFSETS) && cancel.load(Ordering::Relaxed) {
                return Err(SignatureError::Cancelled);
            }
            let store_key = u64_at(&bytes, local).expect("checked length");
            if store_key == wanted {
                let pointer = u64_at(&bytes, local + 8).expect("checked length");
                let length = u64_at(&bytes, local + 16).expect("checked length");
                if length == 0 || length > MAX_KEY_BLOB {
                    return Err(SignatureError::KeyMalformed(
                        "the key blob length is not usable",
                    ));
                }
                let der = image
                    .read_va(pointer, length as usize)
                    .map_err(|_| SignatureError::KeyMalformed("the key blob cannot be read"))?;
                let key = RsaPublicKey::from_public_key_der(&der)
                    .map_err(|_| SignatureError::KeyMalformed("the key is not RSA SPKI"))?;
                if key.size() != SIGNATURE_LEN {
                    return Err(SignatureError::KeyMalformed("the key is not RSA-2048"));
                }
                let exponent = key.e();
                if exponent.bits() > 32
                    || exponent < &BigUint::from(3u32)
                    || exponent % BigUint::from(2u32) == BigUint::from(0u32)
                {
                    return Err(SignatureError::KeyMalformed(
                        "the RSA exponent is not usable",
                    ));
                }
                found.push(key);
            }
            local += 8;
        }
        chunk_start += KEY_SCAN_CHUNK;
    }
    Ok(())
}

/// Fixed RSA keys for tests.
///
/// An unoptimized build generates a 2048-bit key in seconds, and every test
/// process that needs a signature paid that once. The components are fixed so
/// a test is deterministic and pays only the signature it checks.
#[cfg(test)]
pub(crate) mod test_key {
    use std::sync::OnceLock;

    use rsa::{BigUint, RsaPrivateKey};

    const N: &str = "e0e78be261cdff9af4e9076fa6bde8b484db65c9e09508aa5d88ea2e4385a6bf824d962398e9b7c0aa08cb69ee47938f683cfaf14b475109702b02c2baa33465126ec9ecd40d31ab8d61bb41871f95c58e1320741d5ee2726b39c7f64752403c3fcc115e1032b64841059b136d33a5e13ef5b63adf5f268d5f298e45a3b406a60bd8667bedee27f46631416963af72a813d51b90d91f1a67da1a3377d54c23dbf9a2c839b27421e7c997781b61cb68a19f55ab4b008a147659fa926e0841b17c8895a3e5c0aea18d5aba696e2224a0f7cb8e730179e4f243670cdc64dbdf99357da7bf96954b058969d6da8d646e6dde74cdfcbe8a85c0fc76ecfaffde54498b";
    const E: &str = "10001";
    const D: &str = "cb6a4187f8a403da9846a7f6211ec4f978eca30ccb36a086ce6086465fc5e342754d4d4d570194b40a5637fcd08a26795f734018bbd87e000656b08185a315419141691aedd41d27a7914c77810a5d4138362e75371759c2d91e82b04a63a73b970c306d1e436fc0bc26a0d31a42cb7685a66132b05374200b811f6ff7175da660c6d066c3f29266f5447b9f478dd4043ecd353828549e6cc168d2ea11dee3bc44f80b59034aa1e7ee62650c3933afc2ff9b847f7527d0eadd711d07f8b45e09a67851221a73adbbc82ad1bc568df795d43860ba282b813ad4c7aa2cf91ae398da3eca54b3fd4688d9a0d6f1046fd9e406b6869807fb87127f607c0c70981019";
    const P: &str = "e6419631f523cc03c1ab1a786fa2be7c2ab3dd67fe4b9d8807a858761500d6e36755570ae3200e2abe4e2d279e13d03ef60c9b99036315ebcdabc145cb83a8f10b9bbe23682f8e4f085feb0a109fa96541f1de4c1d1bf0bd9bac22ebcbd9549e0a36290516ddc0042e7f11e7b5d7c86878c5271a8f543f0f2a8b06d75c10c157";
    const Q: &str = "fa0cc84664f22fa3a5c881e7eae27217bf295eecd66f50246fb698e726fab7866880d7ff496a5063d640f26787c12dcf7806d296826f6ceb6479a63c6dd66b322f61254cf608244d0955013f4428192295c801d6d7b6d264d41f11ca6a65a6ad9db1383ac0ac7f4f7a89a6af31dd68c92d0bfa327e036a9f4f97742fc76d94ed";

    const OTHER_N: &str = "c9ba0ecd426fff62fbeb114442ed88d243a7292347f5464313517938596e7cf0c1a2aabab42781b4a4c183090b41eab2bd1674d53187244c00e29267236b47a543cd14142929d47c0352905c6605c4cb0991133f520d6ffd592f3a634642d9f6abcedd055914f2dab1d4fbd08cce36f994c76180382e2d8d4a16072e926fa0add6f6758d34082a7bc5f19a23926999e11e4a08d32216e5b4608ec9cd1353859fd99b6987fe4dc030cf685872cff33991c45da8f16d42e01d6a3f1169b265be8357746d7ac13c035d7169623c2e060bcf5814e35592200e8cf98692c6d4a65c0db13f92e7658674894521e63ee75f63a98889f2ebd5f7bf4442629049388521d9";
    const OTHER_E: &str = "10001";
    const OTHER_D: &str = "83015ad5805cfdad09cf5a124ba8b95f5be2363c1c623474211a9b2fb61ca3f532bb7246f7f26430ad82a297800119eb64132e62b9dc7afd04e21f93ed93a11eb9ce7848b386dfe07dc3e3ceadcef743a87dd7d31a7571924595ff44337ffccf4e3a749d21821249668ddbcf4f72288fa3486c90796bbbd77312a52d609a2fed2e46bcaf646a382134bc7abb8a0fa8fa4f5822013be42367770c6404151c34ced2cb9f1275f996f3b56e0203c6fc23d34344ebbfb5ef8742975b52cc45e381c7dc5ea27eaae766f5af0d68e1616b137d39e4ca2740b079887303ba0e708caed7140ed728d8989aa31051efa4985a7af748de1c27eb01cd64a1b61f4f13631281";
    const OTHER_P: &str = "dbd88bd0ed5fb2da2d46b65cb1ff2f6caa512987c1f14404c22a127d99127482fbff82f2ccef039025d125e9a42fdcdcb2d0a637070a1b6f8419e1b0fb8c1bec983a0c9e70056df8fb513001521dfd1b0faa4656bcfb77d97ba46fc69efeb77d76bb04d69dc76aff8d70b743fddee3feaa6f8e8843f557f7f6e09459f9408851";
    const OTHER_Q: &str = "eae6b3d8e3658635730738bb2c419dd7201da6b75356cbaa96699b14678d579cf92aa419821d1d601a2f66d4a3cd8be75d534c30b54c53d9e4ee4686c4b8c8a30a600b61901625637677854c017468da8a94896c36e48444149d972d7332d33f16975fce8ec6c5611028c28741f97f9a4aa22da4253211b414d3eb3df5bc2709";

    fn key(n: &str, e: &str, d: &str, p: &str, q: &str) -> RsaPrivateKey {
        let big =
            |text: &str| BigUint::parse_bytes(text.as_bytes(), 16).expect("a fixed RSA component");
        RsaPrivateKey::from_components(big(n), big(e), big(d), vec![big(p), big(q)])
            .expect("a fixed RSA key")
    }

    pub(crate) fn private() -> &'static RsaPrivateKey {
        static KEY: OnceLock<RsaPrivateKey> = OnceLock::new();
        KEY.get_or_init(|| key(N, E, D, P, Q))
    }

    /// A second key, for the test that another key's signature is refused.
    pub(crate) fn other() -> &'static RsaPrivateKey {
        static KEY: OnceLock<RsaPrivateKey> = OnceLock::new();
        KEY.get_or_init(|| key(OTHER_N, OTHER_E, OTHER_D, OTHER_P, OTHER_Q))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::OnceLock;

    use rsa::{Pkcs1v15Sign, RsaPrivateKey, RsaPublicKey};
    use sha2::{Digest, Sha256};

    use super::{SignatureError, verify_message};

    const MESSAGE: &[u8] = b"synthetic RPF9 metadata";

    fn private() -> &'static RsaPrivateKey {
        super::test_key::private()
    }

    fn public() -> RsaPublicKey {
        RsaPublicKey::from(private())
    }

    fn sign(digest: &[u8]) -> Vec<u8> {
        private()
            .sign(Pkcs1v15Sign::new::<Sha256>(), digest)
            .expect("a synthetic signature")
    }

    fn engine_signature(message: &[u8]) -> Vec<u8> {
        // The fixed test message is signed by four tests; signing with a
        // 2048-bit key in an unoptimized build is the expensive part.
        if message == MESSAGE {
            static SIGNED: OnceLock<Vec<u8>> = OnceLock::new();
            return SIGNED
                .get_or_init(|| sign(&Sha256::digest(Sha256::digest(MESSAGE))))
                .clone();
        }
        let message_digest = Sha256::digest(message);
        sign(&Sha256::digest(message_digest))
    }

    #[test]
    fn verifies_the_engine_double_hash() {
        let signature = engine_signature(MESSAGE);
        assert!(verify_message(&public(), MESSAGE, &signature).is_ok());
    }

    #[test]
    fn rejects_a_single_hash_signature() {
        let signature = sign(&Sha256::digest(MESSAGE));
        assert!(matches!(
            verify_message(&public(), MESSAGE, &signature),
            Err(SignatureError::Invalid)
        ));
    }

    #[test]
    fn rejects_a_mutated_message() {
        let signature = engine_signature(MESSAGE);
        assert!(matches!(
            verify_message(&public(), b"synthetic RPF9 metadat", &signature),
            Err(SignatureError::Invalid)
        ));
    }

    #[test]
    fn rejects_a_mutated_signature() {
        let mut signature = engine_signature(MESSAGE);
        let last = signature.len() - 1;
        signature[last] ^= 1;
        assert!(matches!(
            verify_message(&public(), MESSAGE, &signature),
            Err(SignatureError::Invalid)
        ));
    }

    #[test]
    fn rejects_a_short_signature() {
        let signature = engine_signature(MESSAGE);
        assert!(matches!(
            verify_message(&public(), MESSAGE, &signature[..signature.len() - 1]),
            Err(SignatureError::Malformed(_))
        ));
    }

    #[test]
    fn rejects_a_signature_from_another_key() {
        let other_public = RsaPublicKey::from(super::test_key::other());
        let signature = engine_signature(MESSAGE);
        assert!(matches!(
            verify_message(&other_public, MESSAGE, &signature),
            Err(SignatureError::Invalid)
        ));
    }
}
