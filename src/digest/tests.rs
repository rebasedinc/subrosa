use super::*;

/// The official BLAKE3 test input: `0, 1, …, 250` repeated.
fn pattern(len: usize) -> Vec<u8> {
    (0..=250).cycle().take(len).collect()
}

/// A reader of `.0` that gives at most `.1` bytes for each read.
struct Trickle<'a>(&'a [u8], usize);

impl Read for Trickle<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let end = buffer.len().min(self.1);
        self.0.read(&mut buffer[..end])
    }
}

/// Contract: content digests are plain BLAKE3, read whole or streamed in
/// reads of any size. Catches a keyed or derive-key mode, and a wrong chunk or
/// tree split at 1,024-byte boundaries. Also catches a streamed read that
/// drops or repeats a partial buffer. Oracle: `test_vectors.json` from the
/// BLAKE3 team (the first 32 bytes of `hash`).
#[test]
fn content_digests_match_the_official_vectors() {
    let cases = [
        (0, "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262"),
        (1023, "10108970eeda3eb932baac1428c7a2163b0e924c9a9e25b35bba72b28f70bd11"),
        (1024, "42214739f095a406f3fc83deb889744ac00df831c10daa55189b5d121c855af7"),
        (1025, "d00278ae47eb27b34faecf67b4fe263f82d5412916c1ffd97c8cb7fb814b8444"),
        (2049, "5f4d72f40d7a5f82b15ca2b2e44b1de3c2ef86c426c95c1af0b6879522563030"),
        (
            102_400,
            "bc3e3d41a1146b069abffad3c0d44860cf664390afce4d9661f7902e7943e085",
        ),
    ];
    for (len, expected) in cases {
        let input = pattern(len);
        let expected = format!("b3:{expected}");
        assert_eq!(B3::of(&input).to_string(), expected, "{len} bytes whole");
        // 7 bytes never align with a block or chunk. 64 KiB holds most inputs
        // at once.
        for size in [7, 65_536] {
            let streamed = B3::read(&mut Trickle(&input, size)).expect("slices read");
            assert_eq!(streamed.to_string(), expected, "{len} bytes in reads of {size} bytes");
        }
    }
}

/// Contract: three threads hash an input in 1 MiB leaves. The result equals whole-input
/// BLAKE3 for an input larger than one leaf. An input of 1 MiB has no leaves, because the chaining value of one leaf
/// is not a digest. Catches one leaf for 1 MiB, an empty leaf after an input of whole leaves, and an odd value that
/// merges instead of moving up. The literal counts include each partial leaf. The official vectors check `B3::of`.
#[test]
fn leaves_hash_to_the_digest_of_the_whole_input() {
    const MIB: usize = 1024 * 1024;
    assert!(Leaves::of(MIB as u64).is_none());
    for (len, count) in [
        (MIB + 1, 2),
        (2 * MIB - 1, 2),
        (2 * MIB, 2),
        (2 * MIB + 1, 3),
        (8 * MIB + 17, 9),
    ] {
        let input = pattern(len);
        let leaves = Leaves::of(len as u64).unwrap();
        assert_eq!(leaves.count(), count, "{len} bytes");
        let hash = || leaves.hash(&mut io::Cursor::new(&input));
        std::thread::scope(|scope| {
            for _ in 0..3 {
                scope.spawn(|| hash().unwrap());
            }
        });
        assert_eq!(leaves.finish().unwrap(), B3::of(&input), "{len} bytes");
    }
}

/// A change in file length during a parallel read invalidates the digest, even inside the last leaf.
#[test]
fn a_changed_final_leaf_length_refuses_the_file() {
    for (size, error) in [(1, io::ErrorKind::UnexpectedEof), (3, io::ErrorKind::InvalidData)] {
        let leaves = Leaves::of(LEAF + 2).unwrap();
        let mut input = io::Cursor::new(pattern(usize::try_from(LEAF).unwrap() + size));
        assert_eq!(leaves.hash(&mut input).unwrap_err().kind(), error);
        assert_eq!(leaves.finish().unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
    }
}

/// Contract: a record is BLAKE3 derive-key under the context of its domain, in the canonical encoding (overview §5),
/// streamed or from kept bytes. Catches a wrong context, plain or keyed mode, a big-endian integer, a `u32` length,
/// and a lost length, count, or option tag. Oracle: bytes derived by hand from the encoding rules, and
/// `b3sum 1.8.7 --derive-key "<context>"` over them and over 2,049 pattern bytes (three chunks).
#[test]
fn records_are_derive_key_digests_of_the_canonical_encoding() {
    fn encode<S: Sink>(e: &mut Encoder<S>) {
        e.str("ab");
        e.u32(7);
        e.option(None, |e, value: &u64| e.u64(*value));
        e.option(Some(&5), |e, value: &u64| e.u64(*value));
        e.seq(&[true, false], |e, value| e.bool(*value));
        e.i64(-2);
    }
    let mut bytes = Encoder::into(Vec::new());
    encode(&mut bytes);
    let bytes = bytes.into_bytes();
    #[rustfmt::skip]
    let expected: &[u8] = &[
        2, 0, 0, 0, 0, 0, 0, 0, b'a', b'b',
        7, 0, 0, 0,
        0,
        1, 5, 0, 0, 0, 0, 0, 0, 0,
        2, 0, 0, 0, 0, 0, 0, 0, 1, 0,
        0xfe, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
    ];
    assert_eq!(bytes, expected);
    let domains = [
        (
            Domain::Tree,
            "3b724df7834b62b464e1b48185f5fd9670664f0886c9eeff48a08c5bce3b6afd",
        ),
        (
            Domain::Invocation,
            "59e0fbaaf4d5f1a4122ab6403dedd3d4873acb993e7f7260375be7233b708d4b",
        ),
        (
            Domain::ObservedInputs,
            "40d38ac62e96857ee1aec86f5a7e2cb71d7c6dec578795af8f1cb78061a48ff6",
        ),
        (
            Domain::Action,
            "9d9503b73c7833cb99b7c7b40b2014ffcc8147218f0c0cd7235cdd6047a6a60d",
        ),
        (
            Domain::Result,
            "cae7c9a485427dc60ab953d0e58f3dbf2bba3a6a0491a4d0a5dffb1709d28c98",
        ),
        (
            Domain::Unit,
            "f20fa217a97f5032ffeb9f856dac4ad653990c4038485b3391fdcadd3ddff916",
        ),
        (
            Domain::Source,
            "299d36f035820fd86de1de0ecb1a117288c38b5bcf7e38eed6f6728105b25d3c",
        ),
        (
            Domain::Package,
            "458a83cc9baefd163a867abd08e3e0fd2440942e1c74518f317d90d4379dd3c3",
        ),
        (
            Domain::Fingerprint,
            "c27a98b9569e2193dfa78170cbee9aa53020be33a8f15a4a33510248f53aa072",
        ),
    ];
    for (domain, expected) in domains {
        let expected = format!("b3:{expected}");
        let mut streamed = Encoder::new(domain);
        encode(&mut streamed);
        assert_eq!(streamed.finish().to_string(), expected, "{domain:?} streamed");
        assert_eq!(B3::record(domain, &bytes).to_string(), expected, "{domain:?} kept");
    }
    assert_eq!(
        B3::record(Domain::Fingerprint, &pattern(2049)).to_string(),
        "b3:6ef443abb9ec7c7ceb7706a038e86ba846c8c30664b8e51adec7322f828a2efe"
    );
}

/// Contract: SHA-256 is FIPS 180-4 SHA-256, printed `sha256:<hex>`. Catches
/// another SHA-2 variant and a broken two-block (padding) path. Oracle: the
/// FIPS 180 examples "abc" and the 56-byte two-block message.
#[test]
fn sha256_matches_the_fips_examples() {
    assert_eq!(
        Sha256::of(b"abc").to_string(),
        "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        Sha256::of(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq").to_string(),
        "sha256:248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
    );
}

/// Contract: the text form of a digest is its only spelling: the algorithm
/// prefix and 64 lowercase hex digits. Catches uppercase accepted, the prefix
/// of the other algorithm, a short or long value, and a digit that is not hex.
/// Also catches a parser that reads nibbles in the wrong order. Oracle: the
/// BLAKE3 vector for empty input, spelled by hand.
#[test]
fn digests_have_one_spelling() {
    let empty = "b3:af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262";
    assert_eq!(empty.parse::<B3>(), Ok(B3::of(b"")));
    let fips = "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    assert_eq!(fips.parse::<Sha256>(), Ok(Sha256::of(b"abc")));
    for wrong in [
        "b3:AF1349B9F5F9A1A6A0404DEA36DCC9499BCB25C9ADC112B7CC9A93CAE41F3262",
        "sha256:af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262",
        "b3:af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f326",
        "b3:af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f32620",
        "b3:ag1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262",
        "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262",
    ] {
        assert_eq!(wrong.parse::<B3>(), Err(InvalidDigest), "{wrong}");
    }
}
