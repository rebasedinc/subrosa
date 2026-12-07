use super::{DepInfo, parse};

/// Dep-info from a pinned-rustc compile with three outputs. Contains one rule per output, one empty rule per input,
/// then variables after a blank line.
const RUSTC: &str = "/store/out/ab/x/a-0123.d: a/src/lib.rs a/src/my\\ module.rs a/data.txt

/store/out/ab/x/liba-0123.rlib: a/src/lib.rs a/src/my\\ module.rs a/data.txt

/store/out/ab/x/liba-0123.rmeta: a/src/lib.rs a/src/my\\ module.rs a/data.txt

a/src/lib.rs:
a/src/my\\ module.rs:
a/data.txt:

# env-dep:CARGO_PKG_NAME=a
# env-dep:SUBROSA_ESCAPED=back\\\\slash\\nline\\rreturn
# env-dep:SUBROSA_UNSET
";

/// Contract (module doc): the paths of the first rule, with `\\ ` as a space, and each variable with its value or
/// none, without escapes. On Windows, a drive colon and each `\\` of a path stay. Catches repeated paths from
/// multiple rules, splits at drive colons, and escaped spaces splitting paths. Also catches lost unset variables and
/// unprocessed value escapes. Oracle: the writer of rustc (`escape_dep_filename`, `escape_dep_env`) and the reader of
/// Cargo (`parse_rustc_dep_info`), read by hand.
#[test]
fn the_first_rule_and_each_variable_are_read_without_escapes() {
    let owned = |items: &[&str]| items.iter().map(|&item| item.to_owned()).collect::<Vec<_>>();
    assert_eq!(
        parse(RUSTC),
        Some(DepInfo {
            paths: owned(&["a/src/lib.rs", "a/src/my module.rs", "a/data.txt"]),
            env: vec![
                ("CARGO_PKG_NAME".to_owned(), Some("a".to_owned())),
                (
                    "SUBROSA_ESCAPED".to_owned(),
                    Some("back\\slash\nline\rreturn".to_owned())
                ),
                ("SUBROSA_UNSET".to_owned(), None),
            ],
        })
    );
    let windows = "C:\\store\\out\\ab\\x\\a-0123.d: a/src\\lib.rs a/src\\my\\ module.rs C:\\vendor\\b.rs\n";
    assert_eq!(
        parse(windows).unwrap().paths,
        owned(&["a/src\\lib.rs", "a/src\\my module.rs", "C:\\vendor\\b.rs"])
    );
}

/// Contract (module doc): reject paths ending in incomplete escapes. Also reject variable escapes that rustc never
/// writes. Catches a half path that a key would hash, and an escape that a value keeps. Oracle: the writer of rustc,
/// which escapes only a space in a path, and `\\`, `\n`, and `\r` in a variable.
#[test]
fn a_broken_escape_is_not_dep_info() {
    assert_eq!(parse("out: a/src/lib.rs a/src\\\n"), None);
    assert_eq!(parse("out: a/src/lib.rs\n\n# env-dep:NAME=a\\tb\n"), None);
    assert_eq!(parse("out: a/src/lib.rs\n\n# env-dep:NAME=a\\\n"), None);
}
