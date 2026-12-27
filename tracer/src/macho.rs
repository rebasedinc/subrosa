//! The rule by which a program of macOS loads no tracer, from the first bytes of its file. dyld ends a program that cannot
//! load the library: one that Rosetta runs, which has no part for the processor of the host, and one of the type
//! `arm64e`, as each program of macOS itself. So such a program starts with no tracer, and leaves no record. System
//! Integrity Protection hides the second case for the programs of macOS, because it takes the library out of their
//! environment. The tracer applies the rule to each program that a traced process starts, and subrosa, which includes this
//! file, to the first process of a traced run.

use core::ops::Range;

/// The first bytes of a file that the rule reads. The kernel reads as many for the interpreter of a script.
pub(crate) const BYTES: usize = 512;

/// The interpreter of the script that starts with `head`: the one that it names, or the shell, which the C library starts
/// for a script that names none. `None` for an image, for no bytes, and for no absolute path.
pub(crate) fn interpreter(head: &[u8]) -> Option<&[u8]> {
    let Some(script) = head.strip_prefix(b"#!") else {
        return (!head.is_empty() && image(head).is_none()).then_some(b"/bin/sh");
    };
    let first = &script[..script.iter().position(|&byte| byte == b'\n')?];
    let name = first.trim_ascii_start().split(u8::is_ascii_whitespace).next()?;
    (name.starts_with(b"/") && !name.contains(&0)).then_some(name)
}

/// Whether the image that starts with `head` runs as one that cannot load the tracer: it has no part for the processor of
/// the host, or it has an `arm64e` part, which the kernel prefers to an `arm64` part.
pub(crate) fn foreign(head: &[u8]) -> bool {
    /// `CPU_TYPE_ARM64` or `CPU_TYPE_X86_64`.
    const HOST: u32 = if cfg!(target_arch = "aarch64") {
        0x0100_000C
    } else {
        0x0100_0007
    };
    let Some((parts, order)) = image(head) else {
        return false;
    };
    let word = |at: usize| Some(order(*head.get(at..)?.first_chunk()?));
    let mut own = (parts.step_by(20).filter(|&at| word(at) == Some(HOST)))
        .filter_map(|at| word(at + 4))
        .peekable();
    // `CPU_SUBTYPE_ARM64E` and `CPU_SUBTYPE_ARM64E_X1`. The high byte holds flags.
    own.peek().is_none() || own.any(|subtype| matches!(subtype & 0x00FF_FFFF, 2 | 12))
}

/// Where an image gives the CPU type and then the subtype of each part, with 20 bytes for each, and the byte order of these
/// words.
type Parts = (Range<usize>, fn([u8; 4]) -> u32);

/// The parts of the image that starts with `head`. `None` for a file that is no image.
fn image(head: &[u8]) -> Option<Parts> {
    match head.first_chunk()? {
        // A 64-bit image, in the byte order of the host.
        [0xCF, 0xFA, 0xED, 0xFE] => Some((4..5, u32::from_le_bytes)),
        // A file with one part for each processor.
        [0xCA, 0xFE, 0xBA, 0xBE] => Some((8..BYTES, u32::from_be_bytes)),
        _ => None,
    }
}
