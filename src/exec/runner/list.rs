//! The list of the cases of a binary, the note of that list, the outcome of each case, and the line of a panic in the
//! output of a case.

use super::{Case, Harness};
use crate::{
    diagnostic::Diagnostic,
    digest::B3,
    model::hash::FastMap,
    sys::process::{self, Capture, Status},
};
use std::io::BufRead;
use std::io::BufReader;

/// The key of the note of the list of the libtest binary whose digest is `binary`: its [`identity_of`].
pub(in crate::exec) fn inventory(binary: &B3) -> String {
    identity_of(binary, Harness::Libtest, None)
}

/// The identity of the binary whose digest is `binary`, which runs with `harness`: the digest, the harness, and the
/// identity of its runner, or `none` for a binary that subrosa starts itself.
pub(super) fn identity_of(binary: &B3, harness: Harness, runner: Option<B3>) -> String {
    let runner = runner.map_or_else(|| "none".to_owned(), |runner| runner.to_string());
    format!("{binary} {} {runner}", harness.as_str())
}

/// The identity of a runner whose program has the digest `content`, with the arguments `args`: the digest of that
/// digest, then of each argument and a zero byte.
pub(super) fn runner_identity(content: B3, args: &[String]) -> B3 {
    let mut bytes = content.as_bytes().to_vec();
    for arg in args {
        bytes.extend_from_slice(arg.as_bytes());
        bytes.push(0);
    }
    B3::of(&bytes)
}

/// The cases of the note `payload` of a list ([`list_note`]), and whether it marks its binary to run with no trace.
/// `None` when it is not UTF-8.
pub(super) fn noted_cases(payload: Vec<u8>) -> Option<(Vec<(String, Case)>, bool)> {
    let names = String::from_utf8(payload).ok()?;
    let mut names: Vec<&str> = names.split_terminator('\n').collect();
    let untraced = names.last() == Some(&"");
    if untraced {
        names.pop();
    }
    Some((
        names
            .into_iter()
            .map(|name| (name.to_owned(), Case::Filtered))
            .collect(),
        untraced,
    ))
}

/// The note of the list `cases` of a binary: each name, then a line feed. An empty line after them marks a binary whose
/// cases run with no check and no trace while its digest stays. No name of a case is empty.
pub(super) fn list_note(cases: &[(String, Case)], untraced: bool) -> String {
    (cases.iter().flat_map(|(name, _)| [name.as_str(), "\n"]))
        .chain(untraced.then_some("\n"))
        .collect()
}

/// The cases of the list of a libtest binary (`--list --format terse`): each line `<name>: test` or `<name>:
/// benchmark`. `None` for another line, but for the doctests of a library, whose list rustdoc follows with its times.
pub(super) fn listed_cases(stdout: &Capture, doctests: bool) -> Option<Vec<(String, Case)>> {
    let mut cases = Vec::new();
    for line in BufReader::new(stdout.reader().ok()?).lines() {
        let line = line.ok()?;
        match (line.strip_suffix(": test")).or_else(|| line.strip_suffix(": benchmark")) {
            Some(name) => cases.push((name.to_owned(), Case::Filtered)),
            None if doctests => {}
            None => return None,
        }
    }
    Some(cases)
}

/// The cases that the lines `test <name> ... <outcome>` of the libtest run `result` name, in the order of the list of
/// libtest: by name, with no mark of how a doctest ran. A doctest marked ` - should panic` takes its name with no mark,
/// as [`outcomes`] gives it.
pub(super) fn named_cases(result: &process::ProcessResult) -> Vec<(String, Case)> {
    let lines = result.stdout.reader().ok().map(|reader| BufReader::new(reader).lines());
    let mut cases: Vec<(String, Case)> = (lines.into_iter().flatten().map_while(Result::ok))
        .filter_map(|line| {
            let (name, _) = line.strip_prefix("test ")?.rsplit_once(" ... ")?;
            Some((
                name.strip_suffix(" - should panic").unwrap_or(name).to_owned(),
                Case::Filtered,
            ))
        })
        .collect();
    cases.sort_by(|(one, _), (other, _)| unmarked(one).cmp(unmarked(other)));
    cases
}

/// What the process `result` of a run gave its cases: each case of `cases` of a `listed` harness, by its lines, or the
/// one case `krate` of a custom harness, by its status.
pub(super) fn gave(
    listed: bool,
    krate: &str,
    mut cases: Vec<(String, Case)>,
    result: &process::ProcessResult,
) -> Vec<(String, Case)> {
    if listed {
        outcomes(&mut cases, result);
        return cases;
    }
    let case = if result.status == Status::Exited(0) {
        Case::Passed
    } else {
        Case::Failed
    };
    vec![(krate.to_owned(), case)]
}

/// Reads the named results of libtest. A quiet run of one case gives its outcome in the final counts.
/// A failed process must report a failure even when it gives no named result.
pub(super) fn outcomes(cases: &mut [(String, Case)], result: &process::ProcessResult) {
    let index: FastMap<String, usize> = (cases.iter().enumerate())
        .map(|(at, (name, _))| (unmarked(name).to_owned(), at))
        .collect();
    let mut given: Vec<Option<Case>> = vec![None; cases.len()];
    let lines = result.stdout.reader().ok().map(|reader| BufReader::new(reader).lines());
    let mut known = lines.is_some();
    let mut single = None;
    for line in lines.into_iter().flatten() {
        let Ok(line) = line else {
            known = false;
            break;
        };
        let plain;
        let line = if line.contains('\x1b') {
            plain = crate::cli::render::uncolored(&line);
            plain.as_str()
        } else {
            line.as_str()
        };
        if cases.len() == 1
            && let Some(counts) = line.strip_prefix("test result: ok. ")
        {
            let mut fields = counts.split("; ");
            single = match std::array::from_fn(|_| fields.next().unwrap_or_default()) {
                ["1 passed", "0 failed", "0 ignored", "0 measured"]
                | ["0 passed", "0 failed", "0 ignored", "1 measured"] => Some(Case::Passed),
                ["0 passed", "0 failed", "1 ignored", "0 measured"] => Some(Case::Ignored),
                _ => None,
            };
        }
        let named = line.strip_prefix("test ").and_then(|rest| rest.rsplit_once(" ... "));
        let Some((name, outcome)) = named.or_else(|| line.strip_suffix(" --- FAILED").map(|name| (name, "FAILED")))
        else {
            continue;
        };
        let name = name.strip_suffix(" - should panic").unwrap_or(name);
        let case = match outcome {
            "ok" => Case::Passed,
            "FAILED" => Case::Failed,
            _ if outcome == "ignored" || outcome.starts_with("ignored, ") => Case::Ignored,
            _ if outcome.starts_with("bench:") => Case::Passed,
            _ => {
                known = false;
                break;
            }
        };
        match index.get(unmarked(name)) {
            Some(&at) if given[at].is_none() => {
                given[at] = Some(case);
                if cases[at].0 != name {
                    cases[at].0 = name.to_owned();
                }
            }
            _ => {
                known = false;
                break;
            }
        }
    }
    let passed = result.status == Status::Exited(0);
    let ended = matches!(result.status, Status::Exited(0 | 101));
    if !passed && (cases.len() == 1 || ended && !given.contains(&Some(Case::Failed))) {
        known = false;
    }
    for ((_, case), given) in cases.iter_mut().zip(given) {
        *case = match (known, given) {
            (true, Some(given)) => given,
            (true, None) if ended => single.unwrap_or(Case::Filtered),
            (false, _) if passed => Case::Passed,
            _ => Case::Failed,
        };
    }
}

/// The name of a case as its list names it: with no mark of a doctest that rustdoc only compiles (` - compile`, ` -
/// compile fail`).
pub(super) fn unmarked(name: &str) -> &str {
    [" - compile fail", " - compile"]
        .iter()
        .find_map(|mark| name.strip_suffix(mark))
        .unwrap_or(name)
}

/// SR5004: the binary of a run unit cannot start.
pub(super) fn unstarted(program: &std::path::Path, error: &std::io::Error) -> Diagnostic {
    Diagnostic::error("SR5004", format!("cannot start `{}`: {error}", program.display()))
}

/// The arguments of libtest that run the doctests at `taken` of `names` and no other: a word of
/// each one as a filter, and `--skip` with a word of each other one that a filter takes, or `--skip` alone. libtest runs
/// a test whose name holds a filter and no skip. rustdoc splits each test argument at white space, and each name holds a
/// space, so an argument is a word of a name. `None` when no such words exist.
pub(super) fn doctest_words(names: &[&str], taken: &[usize]) -> Option<Vec<String>> {
    let side = |inner: bool| -> Vec<&str> {
        (names.iter().enumerate())
            .filter(|(at, _)| taken.contains(at) == inner)
            .map(|(_, name)| *name)
            .collect()
    };
    let (inside, outside) = (side(true), side(false));
    let skip = |name: &str| word(name, &inside).map(|word| ["--skip".to_owned(), word.to_owned()]);
    let unskipped: Vec<&str> = (outside.iter().copied())
        .filter(|name| word(name, &inside).is_none())
        .collect();
    let skips = unskipped.is_empty().then(|| {
        outside
            .iter()
            .filter_map(|name| skip(name))
            .flatten()
            .collect::<Vec<_>>()
    });
    let filters: Option<Vec<&str>> = (inside.iter())
        .map(|name| word(name, &outside).or_else(|| word(name, &unskipped)))
        .collect();
    let filtered = filters.map(|filters| {
        let matched = |name: &str| filters.iter().any(|filter| name.contains(filter));
        let skips = (outside.iter().copied())
            .filter(|name| matched(name))
            .filter_map(skip)
            .flatten();
        filters
            .iter()
            .map(|filter| (*filter).to_owned())
            .chain(skips)
            .collect::<Vec<_>>()
    });
    match (filtered, skips) {
        (Some(filtered), Some(skips)) if skips.len() < filtered.len() => Some(skips),
        (Some(words), _) | (None, Some(words)) => Some(words),
        (None, None) => None,
    }
}

/// A word of `name` that no name of `others` holds ([`doctest_words`]).
fn word<'n>(name: &'n str, others: &[&str]) -> Option<&'n str> {
    name.split_whitespace()
        .find(|word| !others.iter().any(|other| other.contains(word)))
}

/// The peak footprint in bytes of the tree of the process `result`, when the host observed it.
pub(super) fn observed(result: &process::ProcessResult) -> Option<u64> {
    (result.memory.measure != crate::format::admission::Measure::Unknown).then_some(result.memory.peak)
}

/// Where a thread panicked, as one line of output names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Panic<'l> {
    /// The name of the thread. libtest names the thread of a test by the test.
    pub thread: &'l str,
    /// The file, as the compiler named it: relative to the directory of the compile, or absolute.
    pub file: &'l str,
    /// The line, from one.
    pub line: u32,
    /// The column, from one.
    pub column: u32,
}

/// The panic that `line` of the output of a test names, or `None` for a line of another form: the line of the default
/// panic hook of the standard library, `thread '<name>' panicked at <file>:<line>:<column>:`, or in newer releases
/// `thread '<name>' (<id>) panicked at …`. The last ` panicked at ` of the line starts the location, so the name of the
/// thread can hold any text.
#[must_use]
pub fn panicked(line: &str) -> Option<Panic<'_>> {
    let (head, location) = line.strip_prefix("thread '")?.rsplit_once(" panicked at ")?;
    let head = match head.strip_suffix(')') {
        Some(identified) => {
            let (head, id) = identified.rsplit_once(" (")?;
            id.bytes().all(|byte| byte.is_ascii_digit()).then_some(head)?
        }
        None => head,
    };
    let thread = head.strip_suffix('\'')?;
    let (rest, column) = location.strip_suffix(':')?.rsplit_once(':')?;
    let (file, line) = rest.rsplit_once(':')?;
    let number = |text: &str| {
        text.parse::<u32>()
            .ok()
            .filter(|&number| number > 0 && text.bytes().all(|b| b.is_ascii_digit()))
    };
    Some(Panic {
        thread,
        file: Some(file).filter(|file| !file.is_empty())?,
        line: number(line)?,
        column: number(column)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Contract: the line that the default panic hook writes, in each form of the releases that subrosa supports, gives
    /// its thread, its file, its line, and its column. Each other line gives none. Catches a reader that misses the ID of
    /// the thread of newer releases, takes the message of the form before Rust 1.73 for a file, splits a Windows path at
    /// its drive, or takes a line with no number, a zero, or a sign. Oracle: the hook of `std::panicking`, by hand:
    /// `thread '{name}' panicked at {location}:` with `Location` as `{file}:{line}:{col}`, the ID in parentheses after
    /// the name, and `<unnamed>` for a thread with no name.
    #[test]
    fn each_form_of_the_hook_reads_and_each_other_line_does_not() {
        let panic = |thread, file, line, column| {
            Some(Panic {
                thread,
                file,
                line,
                column,
            })
        };
        for (text, wanted) in [
            (
                "thread 'tests::speaks' panicked at util/src/lib.rs:9:9:",
                panic("tests::speaks", "util/src/lib.rs", 9, 9),
            ),
            (
                "thread 'tests::speaks' (149874625) panicked at util/src/lib.rs:9:9:",
                panic("tests::speaks", "util/src/lib.rs", 9, 9),
            ),
            (
                "thread '<unnamed>' panicked at src/main.rs:2:5:",
                panic("<unnamed>", "src/main.rs", 2, 5),
            ),
            (
                r"thread 'main' panicked at C:\a\b\src\lib.rs:12:30:",
                panic("main", r"C:\a\b\src\lib.rs", 12, 30),
            ),
            (
                "thread 'a' panicked at b' panicked at c.rs:1:1:",
                panic("a' panicked at b", "c.rs", 1, 1),
            ),
            ("thread 'x (y)' (7) panicked at f.rs:3:4:", panic("x (y)", "f.rs", 3, 4)),
            ("thread 'main' panicked at 'boom', src/main.rs:2:5", None),
            ("thread 'main' panicked at src/main.rs:2:5", None),
            ("thread 'main' panicked at src/main.rs:0:5:", None),
            ("thread 'main' panicked at src/main.rs:+2:5:", None),
            ("thread 'main' panicked at :2:5:", None),
            ("thread 'main' (x) panicked at a.rs:2:5:", None),
            ("thread main panicked at a.rs:2:5:", None),
            ("  thread 'main' panicked at a.rs:2:5:", None),
            ("test tests::speaks ... FAILED", None),
        ] {
            assert_eq!(panicked(text), wanted, "{text}");
        }
    }
}
