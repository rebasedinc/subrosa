//! The rule by which a program of macOS loads no tracer, from the first bytes of its file. Rosetta runs a program with no
//! part for the processor of the host, and dyld ends a program that cannot load the library. So such a program starts
//! with no tracer, and leaves no record. The tracer applies the rule to each program that a traced process starts, and
//! subrosa, which includes this file, to the first process of a traced run.

/// The first bytes of a file that the rule reads. The kernel reads as many for the interpreter of a script.
pub(crate) const BYTES: usize = 512;

/// The first line of the script that starts with `head`, after `#!`, up to the end that the kernel sees. Empty for no
/// script, and for an interpreter with no absolute path.
pub(crate) fn line(head: &[u8]) -> &[u8] {
    let line = head.strip_prefix(b"#!").unwrap_or_default();
    let end = line.iter().position(|byte| matches!(byte, b'\n' | b'#')).unwrap_or(0);
    match words(&line[..end]).next() {
        Some([b'/', ..]) if !line[..end].contains(&0) => &line[..end],
        _ => &[],
    }
}

/// The words of the first line of a script, as the kernel splits it: the interpreter and the arguments for it.
pub(crate) fn words(line: &[u8]) -> impl Iterator<Item = &[u8]> {
    (line.split(|byte| matches!(byte, b' ' | b'\t'))).filter(|word| !word.is_empty())
}

/// The interpreter that the script which starts with `head` names. `None` for no script.
pub(crate) fn interpreter(head: &[u8]) -> Option<&[u8]> {
    words(line(head)).next()
}

/// The processor of the host: `CPU_TYPE_ARM64` or `CPU_TYPE_X86_64`.
pub(crate) const HOST: u32 = if cfg!(target_arch = "aarch64") {
    0x0100_000C
} else {
    0x0100_0007
};

/// Whether the image that starts with `head` has no part for the processor of the host.
pub(crate) fn foreign(head: &[u8]) -> bool {
    let word = |at: usize| Some(u32::from_be_bytes(*head.get(at..)?.first_chunk()?));
    match word(0) {
        // A 64-bit image, in the byte order of the host.
        Some(0xCFFA_EDFE) => word(4) != Some(HOST.swap_bytes()),
        // A file with one part for each processor.
        Some(0xCAFE_BABE) => !(8..BYTES).step_by(20).any(|at| word(at) == Some(HOST)),
        _ => false,
    }
}
