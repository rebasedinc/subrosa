//! Provisional compile metadata. The native claim protects this record.
//!
//! The bytes are `sr-claim`, version 1, then the output directory, file name, and BLAKE3 digest in the state encoding.
//! A reader accepts only an output directory and one `.rmeta` file. Each accepted record has one canonical encoding.

use crate::digest::B3;

use super::state::{Decoder, Writer};

const HEADER: &[u8] = b"sr-claim\x01";
/// The largest metadata record, in bytes.
pub const MAX_BYTES: usize = 4096;

/// The metadata of a compile that has not published its result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Metadata {
    /// The output directory, relative to the store.
    pub dir: String,
    /// The `.rmeta` file in that directory.
    pub name: String,
    /// The digest of that file.
    pub digest: B3,
}

/// The canonical bytes of `metadata`.
#[must_use]
pub fn write(metadata: &Metadata) -> Vec<u8> {
    let mut writer = Writer::into(HEADER.to_vec());
    writer.str(&metadata.dir);
    writer.str(&metadata.name);
    writer.digest(&metadata.digest);
    writer.finish()
}

/// One bounded record. Rejects paths outside `out/`, nested file names, and trailing bytes.
#[must_use]
pub fn read(bytes: &[u8]) -> Option<Metadata> {
    if bytes.len() > MAX_BYTES {
        return None;
    }
    let mut decoder = Decoder::new(bytes.strip_prefix(HEADER)?);
    let dir = decoder.str()?;
    let name = decoder.str()?;
    let leaf = dir.strip_prefix("out/")?;
    if leaf.is_empty()
        || leaf.len() > 255
        || !leaf
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f' | b'-'))
    {
        return None;
    }
    let stem = name.strip_suffix(".rmeta")?;
    if stem.is_empty()
        || name.len() > 255
        || !stem
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    {
        return None;
    }
    let digest = decoder.digest()?;
    decoder.rest().is_empty().then(|| Metadata {
        dir: dir.to_owned(),
        name: name.to_owned(),
        digest,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Contract: a claim names one bounded output file and digest in a canonical record.
    /// Catches changed field order, truncated records, trailing bytes, and a path that escapes the output directory.
    /// Oracle: the version-1 state bytes below encode `out/a`, `liba.rmeta`, and the bytes 0 through 31.
    #[test]
    fn a_claim_names_one_output_file() {
        let bytes =
            b"sr-claim\x01\x05out/a\x0aliba.rmeta\x00\x01\x02\x03\x04\x05\x06\x07\x08\x09\x0a\x0b\x0c\x0d\x0e\x0f\x10\x11\x12\x13\x14\x15\x16\x17\x18\x19\x1a\x1b\x1c\x1d\x1e\x1f";
        let metadata = Metadata {
            dir: "out/a".to_owned(),
            name: "liba.rmeta".to_owned(),
            digest: B3::from_bytes([
                0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27,
                28, 29, 30, 31,
            ]),
        };
        assert_eq!(write(&metadata), bytes);
        assert_eq!(read(bytes), Some(metadata));
        for end in 0..bytes.len() {
            assert_eq!(read(&bytes[..end]), None, "prefix {end}");
        }
        let mut trailing = bytes.to_vec();
        trailing.push(0);
        assert_eq!(read(&trailing), None);
        for (dir, name) in [
            ("out/..", "liba.rmeta"),
            ("out/a/b", "liba.rmeta"),
            ("out\\a", "liba.rmeta"),
            ("out/a", "../liba.rmeta"),
            ("out/a", "liba.dll"),
            ("out/a", "a\\liba.rmeta"),
            ("out/a", ".rmeta"),
        ] {
            let mut invalid = b"sr-claim\x01".to_vec();
            invalid.push(u8::try_from(dir.len()).unwrap());
            invalid.extend_from_slice(dir.as_bytes());
            invalid.push(u8::try_from(name.len()).unwrap());
            invalid.extend_from_slice(name.as_bytes());
            invalid.extend(0..32);
            assert_eq!(read(&invalid), None, "{dir} {name}");
        }
    }
}
