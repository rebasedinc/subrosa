//! The form of a Windows name in a record and a key: WTF-8 of its UTF-16 units. Each character takes its UTF-8 bytes,
//! and each surrogate with no pair the three bytes of its code point (`ED A0 80` to `ED BF BF`). The tracer writes the
//! names of its records in it, and subrosa, which includes this file, writes each key in it (`format::native`).

/// Gives `put` the bytes of each character and each surrogate with no pair of `units`, in order. Stops at the first
/// `None` of `put`, and gives it.
pub(crate) fn encode(units: impl Iterator<Item = u16>, mut put: impl FnMut(&[u8]) -> Option<()>) -> Option<()> {
    for unit in char::decode_utf16(units) {
        match unit {
            Ok(character) => put(character.encode_utf8(&mut [0; 4]).as_bytes())?,
            Err(error) => {
                let surrogate = error.unpaired_surrogate();
                let [.., high] = (0x80 | ((surrogate >> 6) & 0x3F)).to_be_bytes();
                let [.., low] = (0x80 | (surrogate & 0x3F)).to_be_bytes();
                put(&[0xED, high, low])?;
            }
        }
    }
    Some(())
}
