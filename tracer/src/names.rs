//! The programs that ask for each variable by its name, and the name that stands for each entry of the root `[env]`. The
//! tracer and subrosa, which includes this file, share both.

/// The root `[env]` as a whole: a name in the setting of the variables that a run lacks, and the name in the event `E` of
/// a program that can read each variable with no question.
pub(crate) const TABLE: &str = "[env]";

/// Whether `program` asks for each variable by its name: a tool of Rust or a C toolchain, or one that finds a library for a
/// build script. Its name can hold a target and a version, as in `x86_64-linux-gnu-gcc-15`. Each other program, such as a
/// shell, `make` or Perl, can take its environment with no question.
pub(crate) fn names_variables(program: &[u8]) -> bool {
    #[rustfmt::skip]
    const TOOLS: &[&[u8]] = &[
        b"rustc", b"rustdoc", b"cargo", b"sr", b"rust-lld",
        b"cc", b"c++", b"gcc", b"g++", b"cpp", b"clang", b"clang++", b"clang-cl", b"cc1", b"cc1plus", b"collect2",
        b"lto1", b"lto-wrapper", b"as", b"ld", b"ld.bfd", b"ld.gold", b"ld.lld", b"lld", b"lld-link", b"mold",
        b"ar", b"ranlib", b"nm", b"strip", b"objcopy", b"objdump", b"readelf", b"libtool", b"lipo", b"nasm", b"yasm",
        b"cl", b"link", b"lib", b"ml64", b"rc", b"pkg-config", b"pkgconf", b"uname", b"xcrun",
    ];
    let ends = |name: &[u8], end: &[u8]| {
        let start = name.len().checked_sub(end.len())?;
        name[start..].eq_ignore_ascii_case(end).then_some(start)
    };
    let name = program.rsplit(|&byte| byte == b'/').next().unwrap_or_default();
    let name = ends(name, b".exe").map_or(name, |end| &name[..end]);
    let digits = |byte: &u8| byte.is_ascii_digit() || *byte == b'.';
    let tail = name.iter().rev().take_while(|byte| digits(byte)).count();
    let name = name[..name.len() - tail].strip_suffix(b"-").unwrap_or(name);
    (TOOLS.iter()).any(|tool| ends(name, tool).is_some_and(|start| start == 0 || name[start - 1] == b'-'))
}
