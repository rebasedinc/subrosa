//! The rule by which Windows compares the names of paths, which NTFS follows by default: two characters are the same
//! when they have the same simple uppercase, and `\` is `/`. Each comparison of a traced name with a prefix follows it,
//! in the tracer and in subrosa, which includes this file.

/// The simple uppercase of `c`: its uppercase when that is one character, else `c`. NTFS maps each character so.
pub(crate) fn upper(c: char) -> char {
    let mut upper = c.to_uppercase();
    match (upper.next(), upper.next()) {
        (Some(one), None) => one,
        _ => c,
    }
}

fn first(bytes: &[u8]) -> Option<(char, &[u8])> {
    let len = match *bytes.first()? {
        0..0x80 => 1,
        0xc0..0xe0 => 2,
        0xe0..0xf0 => 3,
        _ => 4,
    };
    let c = core::str::from_utf8(bytes.get(..len)?).ok()?.chars().next()?;
    Some((c, &bytes[len..]))
}

/// The UTF-8 `name` after `prefix` by the rule, or `None` when `name` does not start with `prefix`.
pub(crate) fn strip_prefix<'n>(mut name: &'n [u8], mut prefix: &[u8]) -> Option<&'n [u8]> {
    let separator = |c: char| c == '/' || c == '\\';
    while let Some((want, rest)) = first(prefix) {
        let (got, after) = first(name)?;
        if got != want && upper(got) != upper(want) && !(separator(got) && separator(want)) {
            return None;
        }
        (name, prefix) = (after, rest);
    }
    prefix.is_empty().then_some(name)
}
