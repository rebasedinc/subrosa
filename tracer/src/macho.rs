//! The rule by which a program of macOS loads no tracer, from the first bytes of its file. Rosetta runs a program with no
//! part for the processor of the host, and dyld ends a program that cannot load the library. So such a program starts
//! with no tracer, and leaves no record. The tracer applies the rule to each program that a traced process starts, and
//! subrosa, which includes this file, to the first process of a traced run.

/// The first bytes of a file that the rule reads. The kernel reads as many for the interpreter of a script.
pub(crate) const BYTES: usize = 512;

/// The interpreter that the script which starts with `head` names. `None` for no script, and for no absolute path.
pub(crate) fn interpreter(head: &[u8]) -> Option<&[u8]> {
    let script = head.strip_prefix(b"#!")?;
    let first = &script[..script.iter().position(|&byte| byte == b'\n')?];
    let name = first.trim_ascii_start().split(u8::is_ascii_whitespace).next()?;
    (name.starts_with(b"/") && !name.contains(&0)).then_some(name)
}

/// Whether the image that starts with `head` has no part for the processor of the host.
pub(crate) fn foreign(head: &[u8]) -> bool {
    /// `CPU_TYPE_ARM64` or `CPU_TYPE_X86_64`.
    const HOST: u32 = if cfg!(target_arch = "aarch64") {
        0x0100_000C
    } else {
        0x0100_0007
    };
    let word = |at: usize| Some(u32::from_be_bytes(*head.get(at..)?.first_chunk()?));
    match word(0) {
        // A 64-bit image, in the byte order of the host.
        Some(0xCFFA_EDFE) => word(4) != Some(HOST.swap_bytes()),
        // A file with one part for each processor.
        Some(0xCAFE_BABE) => !(8..BYTES).step_by(20).any(|at| word(at) == Some(HOST)),
        _ => false,
    }
}
