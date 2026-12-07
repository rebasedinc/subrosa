//! HPACK fuzz target. The input is a list of header blocks, each after one byte that gives its length. One decoder
//! reads them in order, as one direction of a connection reads them. Decoding never panics, and a block that fails
//! ends the connection. The encoder writes each decoded block with the indexing that the length byte chooses. A
//! length byte of `f0` or more sets the limit first. A second decoder reads back the same fields, so the tables of
//! the encoder and of that decoder stay equal.

#![no_main]

use subrosa::sys::net::hpack::{Decoder, Encoder, INITIAL, Indexing};

fn run(data: &[u8]) {
    let mut decoder = Decoder::new(INITIAL, 1 << 16);
    let (mut encoder, mut again) = (Encoder::default(), Decoder::new(INITIAL, 1 << 16));
    let mut rest = data;
    while let Some((&length, tail)) = rest.split_first() {
        let (block, tail) = tail.split_at(usize::from(length).min(tail.len()));
        rest = tail;
        let mut fields = Vec::new();
        if decoder
            .decode(block, &mut |name, value| fields.push((name.to_vec(), value.to_vec())))
            .is_err()
        {
            return;
        }
        if length >= 0xf0 {
            encoder.limit(usize::from(length & 0x0f) << 8);
        }
        let indexing = [Indexing::Incremental, Indexing::Without, Indexing::Never][usize::from(length % 3)];
        let list: Vec<(&[u8], &[u8], Indexing)> = (fields.iter())
            .map(|(name, value)| (name.as_slice(), value.as_slice(), indexing))
            .collect();
        let mut out = Vec::new();
        encoder.encode(&list, &mut out);
        let mut back = Vec::new();
        let decoded = again.decode(&out, &mut |name, value| back.push((name.to_vec(), value.to_vec())));
        assert_eq!(decoded, Ok(()), "a block of the encoder fails: {out:02x?}");
        assert_eq!(back, fields, "the encoder changes the fields");
    }
}

libfuzzer_sys::fuzz_target!(|data: &[u8]| run(data));
