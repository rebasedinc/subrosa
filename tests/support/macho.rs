//! The bytes of a Mach-O file that the path of the store does not decide.

/// `bytes` with the payload of `LC_UUID` and the code signature set to zero, when `bytes` is a 64-bit Mach-O file.
/// ld64 derives both from the debug map of a link, which names each object by its path in the store. So a build for
/// CI gives other values of them in each store, and equal bytes elsewhere (owner, 2026-12-02). Each other file stays as
/// it is.
pub(crate) fn without_identity(bytes: &[u8]) -> Vec<u8> {
    const MAGIC: usize = 0xfeed_facf;
    const LC_UUID: usize = 0x1b;
    const LC_CODE_SIGNATURE: usize = 0x1d;
    let word = |at: usize| -> Option<usize> {
        let word = bytes.get(at..at.checked_add(4)?)?;
        usize::try_from(u32::from_le_bytes([word[0], word[1], word[2], word[3]])).ok()
    };
    let mut out = bytes.to_vec();
    if word(0) != Some(MAGIC) {
        return out;
    }
    // The load commands follow the header of 32 bytes. Each one starts with its kind and its size.
    let mut at = 32;
    for _ in 0..word(16).unwrap_or_default() {
        let (Some(kind), Some(size)) = (word(at), word(at + 4)) else {
            break;
        };
        let zero = match kind {
            LC_UUID => Some((at + 8, 16)),
            // A `linkedit_data_command`: the offset and the size of the signature in the file.
            LC_CODE_SIGNATURE => word(at + 8).zip(word(at + 12)),
            _ => None,
        };
        if let Some((from, len)) = zero
            && let Some(range) = out.get_mut(from..from.saturating_add(len))
        {
            range.fill(0);
        }
        if size == 0 {
            break;
        }
        at = at.saturating_add(size);
    }
    out
}
