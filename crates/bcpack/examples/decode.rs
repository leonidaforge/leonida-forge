//! Decode one BCPack chunk to BCn blocks for verification against a reference.
//!
//! `cargo run --release -p lforge-bcpack --example decode -- bc1 chunk.bin 524288 out.bc1`

use std::sync::atomic::AtomicBool;

fn main() {
    let mut args = std::env::args().skip(1);
    let codec = match args.next().as_deref() {
        Some("bc1") => lforge_bcpack::Codec::Bc1,
        Some("bc3") => lforge_bcpack::Codec::Bc3,
        Some("bc4") => lforge_bcpack::Codec::Bc4,
        Some("bc5") => lforge_bcpack::Codec::Bc5,
        Some("bc6h") => lforge_bcpack::Codec::Bc6h,
        Some("bc7") => lforge_bcpack::Codec::Bc7,
        other => {
            eprintln!("usage: decode bc1|bc3|bc4|bc5|bc6h|bc7 CHUNK OUTPUT_LEN OUT [START [END]]");
            eprintln!("got codec {other:?}");
            std::process::exit(2);
        }
    };
    let chunk = args.next().expect("chunk path");
    let output_len: usize = args.next().expect("output length").parse().expect("number");
    let out = args.next().expect("output path");
    let start: usize = args.next().map_or(0, |v| v.parse().expect("start"));
    let end: usize = args.next().map_or(usize::MAX, |v| v.parse().expect("end"));
    let bytes = std::fs::read(&chunk).expect("read chunk");
    let body = &bytes[start.min(bytes.len())..end.min(bytes.len())];
    let cancel = AtomicBool::new(false);
    let decoded = lforge_bcpack::decode(codec, body, output_len, &cancel).expect("decode");
    std::fs::write(&out, decoded).expect("write output");
    println!(
        "decoded {} bytes from {} chunk bytes",
        output_len,
        body.len()
    );
}
