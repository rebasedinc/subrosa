//! Evidence payload decoding stays bounded and preserves the canonical state encoding.
//! Catches field-order drift and noncanonical integers. Seeds contain retained and missing production records.
//! A record can precede another value. Its consumed prefix must encode byte for byte.

#![no_main]

use subrosa::{
    evidence::Record,
    format::state::{Decoder, Persist, Writer},
};

fn run(data: &[u8]) {
    let mut decoder = Decoder::new(data);
    if let Some(record) = Record::decode(&mut decoder) {
        let consumed = data.len() - decoder.rest().len();
        let mut encoded = Writer::default();
        record.encode(&mut encoded);
        assert_eq!(encoded.finish(), data[..consumed]);
    }
}

libfuzzer_sys::fuzz_target!(|data: &[u8]| run(data));
