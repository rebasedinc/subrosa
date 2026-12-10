//! `sr report` gives the facts of a problem report and the link that files it (`docs/specs/reporting.md`).

use crate::support::{scratch, sr};

/// The page of the problem form, before the report.
const FORM: &str = "https://github.com/rebasedinc/subrosa/issues/new?template=problem.yml&report=";

/// Contract (`docs/specs/reporting.md`, promises 2 and 3): `sr report` prints one block of the typed fields of the
/// spec and the link of the problem form, which holds the same block. The block holds no path, argument, or
/// environment value. Catches a field that leaks the working directory, a variable, or the raw argument, a field that
/// the spec does not list, and a link that fills the form with other text than the developer read. The field list and
/// the private strings come from the spec by hand. The test decodes the link with its own reading of RFC 3986.
#[test]
fn a_report_holds_only_its_typed_fields_and_its_link_fills_the_form_with_them() {
    let scratch = scratch::Scratch::new("private-dir-a7c3").unwrap();
    let output = sr(&*scratch)
        .env("SUBROSA_PRIVATE", "private-value-b8d4")
        .args(["report", "sr9001"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));
    let (stdout, stderr) = (
        String::from_utf8(output.stdout).unwrap(),
        String::from_utf8(output.stderr).unwrap(),
    );
    for private in ["private-dir-a7c3", "private-value-b8d4", "sr9001"] {
        assert!(
            !stdout.contains(private) && !stderr.contains(private),
            "{private}:\n{stdout}{stderr}"
        );
    }
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!((lines.first(), lines.get(1)), (Some(&"```json"), Some(&"{")));
    assert_eq!(lines.get(lines.len() - 2..), Some(&["}", "```"][..]));
    let fields: Vec<&str> = lines[2..lines.len() - 2]
        .iter()
        .map(|line| line.split('"').nth(1).unwrap())
        .collect();
    let spec = [
        "type",
        "schema",
        "version",
        "revision",
        "target",
        "os",
        "os_version",
        "cpus",
        "memory_mib",
        "memory_limit_mib",
        "glibc",
        "write_rule",
        "code",
        "panic",
    ];
    assert_eq!(fields, spec);
    assert!(lines.contains(&"  \"code\": \"SR9001\","), "{stdout}");
    let link = stderr.lines().find_map(|line| line.strip_prefix(FORM)).expect(&stderr);
    assert_eq!(decoded(link), stdout);
}

/// `text` with each `%` and its two hex digits as one byte. Each other byte of `text` must be unreserved, so that the
/// browser keeps the link whole (RFC 3986, Section 2.3).
fn decoded(text: &str) -> String {
    let mut out = Vec::new();
    let mut bytes = text.bytes();
    while let Some(byte) = bytes.next() {
        out.push(match byte {
            b'%' => u8::from_str_radix(
                &String::from_utf8(vec![bytes.next().unwrap(), bytes.next().unwrap()]).unwrap(),
                16,
            )
            .unwrap(),
            byte if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) => byte,
            byte => panic!("`{}` is not encoded in the link", char::from(byte)),
        });
    }
    String::from_utf8(out).unwrap()
}
