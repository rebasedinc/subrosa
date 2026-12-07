//! The normalization of trybuild 1.0.122 (`src/normalize.rs`), ported for compile-fail cases.
//! trybuild is the work of David Tolnay, under MIT OR Apache-2.0. subrosa takes this port under the MIT
//! license, whose notice is in `LICENSE-MIT` beside this file. `SOURCE.md` names the commit of trybuild. Each
//! normalization is a variation. An expected file that equals one of them passes, so a file that an older trybuild wrote
//! still passes. `--bless` writes the last one. The steps keep the order and the rules of trybuild, over the absolute
//! paths that trybuild gets from Cargo.

use std::mem;

/// Each normalization of trybuild, in its order. A later one also takes each step of the earlier ones. trybuild adds
/// each new one at the end, so a file that an earlier one wrote keeps its variation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Normalization {
    Basic,
    StripCouldNotCompile,
    StripCouldNotCompile2,
    StripForMoreInformation,
    StripForMoreInformation2,
    TrimEnd,
    RustLib,
    TypeDirBackslash,
    WorkspaceLines,
    PathDependencies,
    CargoRegistry,
    ArrowOtherCrate,
    RelativeToDir,
    LinesOutsideInputFile,
    Unindent,
    AndOthers,
    StripLongTypeNameFiles,
    UnindentAfterHelp,
    AndOthersVerbose,
    UnindentMultilineNote,
    DependencyVersion,
    HeadingNote,
    UnindentSuggestion,
    CustomRegistry,
    MorePathDependencies,
}

use Normalization as N;

const ALL: [Normalization; 25] = [
    N::Basic,
    N::StripCouldNotCompile,
    N::StripCouldNotCompile2,
    N::StripForMoreInformation,
    N::StripForMoreInformation2,
    N::TrimEnd,
    N::RustLib,
    N::TypeDirBackslash,
    N::WorkspaceLines,
    N::PathDependencies,
    N::CargoRegistry,
    N::ArrowOtherCrate,
    N::RelativeToDir,
    N::LinesOutsideInputFile,
    N::Unindent,
    N::AndOthers,
    N::StripLongTypeNameFiles,
    N::UnindentAfterHelp,
    N::AndOthersVerbose,
    N::UnindentMultilineNote,
    N::DependencyVersion,
    N::HeadingNote,
    N::UnindentSuggestion,
    N::CustomRegistry,
    N::MorePathDependencies,
];

/// What the normalization knows of a case. Each directory is absolute, with `/` at its end.
#[derive(Debug)]
pub(super) struct Context<'a> {
    /// The name of the crate of the case, which becomes `$CRATE`.
    pub(super) krate: &'a str,
    /// The directory of the package.
    pub(super) source_dir: &'a str,
    pub(super) workspace: &'a str,
    /// The file of the case, from the package.
    pub(super) input_file: &'a str,
    pub(super) target_dir: &'a str,
    /// Each path dependency outside the workspace: its name, its directory, and the normalization from which it applies.
    pub(super) path_dependencies: &'a [(String, String, Normalization)],
}

/// Each variation of the rendered diagnostic `output`, one for each normalization, in their order.
pub(super) fn variations(output: &str, context: &Context<'_>) -> Vec<String> {
    let lines: Vec<_> = output.lines().collect();
    ALL.iter()
        .map(|&normalization| apply(&lines, normalization, context))
        .collect()
}

fn apply(lines: &[&str], normalization: Normalization, context: &Context<'_>) -> String {
    let mut filter = Filter {
        all_lines: lines,
        normalization,
        context,
        hide_numbers: 0,
        other_types: None,
    };
    let mut normalized = String::new();
    for index in 0..lines.len() {
        if let Some(line) = filter.apply(index) {
            normalized += &line;
            if !normalized.ends_with("\n\n") {
                normalized.push('\n');
            }
        }
    }
    let mut normalized = unindent(normalized, normalization);
    normalized.truncate(normalized.trim_end().len());
    if !normalized.is_empty() {
        normalized.push('\n');
    }
    normalized
}

/// The state of one normalization of one diagnostic, line by line.
struct Filter<'a> {
    all_lines: &'a [&'a str],
    normalization: Normalization,
    context: &'a Context<'a>,
    /// How many lines after this one lose their line numbers.
    hide_numbers: usize,
    /// How many types of a list of implementations came so far.
    other_types: Option<usize>,
}

impl Filter<'_> {
    /// The line at `index` under the normalization, or `None` when it goes.
    fn apply(&mut self, index: usize) -> Option<String> {
        let mut line = self.all_lines[index].to_owned();
        if self.hide_numbers > 0 {
            hide_leading_numbers(&mut line);
            self.hide_numbers -= 1;
        }
        let trim_start = line.trim_start();
        let indent = line.len() - trim_start.len();
        let prefix = ["--> ", "::: "]
            .into_iter()
            .find(|prefix| trim_start.starts_with(prefix));
        if prefix == Some("--> ")
            && self.normalization < N::ArrowOtherCrate
            && let Some(cut_end) = line.rfind(['/', '\\']).filter(|&cut_end| cut_end + 1 >= indent + 4)
        {
            line.replace_range(indent + 4..cut_end + 1, "$DIR/");
            return Some(line);
        }
        if prefix.is_some() {
            return Some(self.path_line(line, index, indent));
        }
        if line.starts_with("error: aborting due to ") || line == "To learn more, run the command again with --verbose."
        {
            return None;
        }
        if trim_start.starts_with("= note: this compiler was built on 2")
            && trim_start.ends_with("; consider upgrading it if it is out of date")
        {
            return None;
        }
        let dropped = [
            (N::StripCouldNotCompile, "error: Could not compile `"),
            (N::StripCouldNotCompile2, "error: could not compile `"),
            (
                N::StripForMoreInformation,
                "For more information about this error, try `rustc --explain",
            ),
            (N::StripForMoreInformation2, "Some errors have detailed explanations:"),
            (
                N::StripForMoreInformation2,
                "For more information about an error, try `rustc --explain",
            ),
        ];
        if (dropped.iter()).any(|&(from, start)| self.normalization >= from && line.starts_with(start)) {
            return None;
        }
        if self.normalization >= N::TrimEnd {
            line.truncate(line.trim_end().len());
        }
        if self.normalization >= N::TypeDirBackslash
            && (line.trim_start()).starts_with("= note: required because it appears within the type")
        {
            line = line.replace('\\', "/");
        }
        if self.normalization >= N::AndOthers {
            let trim_start = line.trim_start();
            let indent = line.len() - trim_start.len();
            if trim_start.starts_with("and ") && line.ends_with(" others") {
                let (start, end) = (indent + "and ".len(), line.len() - " others".len());
                if start < end
                    && line
                        .get(start..end)
                        .is_some_and(|number| number.bytes().all(|b| b.is_ascii_digit()))
                {
                    line.replace_range(start..end, "$N");
                }
            }
        }
        if self.normalization >= N::StripLongTypeNameFiles {
            let trimmed = line.trim_start();
            let trimmed = trimmed.strip_prefix("= note: ").unwrap_or(trimmed);
            if trimmed.starts_with("the full type name has been written to")
                || trimmed.starts_with("the full name for the type has been written to")
            {
                return None;
            }
        }
        if self.normalization >= N::AndOthersVerbose && self.listed_types(index, indent, &mut line) {
            return None;
        }
        line = line.replace(self.context.krate, "$CRATE");
        line = replace_case_insensitive(&line, self.context.source_dir, "$DIR/");
        line = replace_case_insensitive(&line, self.context.workspace, "$WORKSPACE/");
        Some(line)
    }

    /// The line at `index`, which names a file after `-->` or `:::` at `indent`, under the normalization. A file of
    /// another crate than the case loses its line numbers, and so do the source lines below it.
    fn path_line(&mut self, mut line: String, index: usize, indent: usize) -> String {
        let at = indent + 4;
        line = line.replace('\\', "/");
        let lower = line.to_ascii_lowercase();
        let pattern = |dir: &str| dir.to_ascii_lowercase().replace('\\', "/");
        let (target_dir, source_dir) = (pattern(self.context.target_dir), pattern(self.context.source_dir));
        let mut other_crate = false;
        if lower.find(&target_dir) == Some(at) {
            other_crate = out_dir(&mut line, at, at + target_dir.len());
        } else if let Some(i) = lower.find(&source_dir) {
            if self.normalization >= N::RelativeToDir && i == at {
                line.replace_range(i..i + source_dir.len(), "");
                if self.normalization < N::LinesOutsideInputFile {
                    return line;
                }
                // A line number stays only in the file of the case.
                let input_file = pattern(self.context.input_file);
                if lower
                    .get(i + source_dir.len()..)
                    .is_some_and(|rest| rest.starts_with(&input_file))
                {
                    return line;
                }
            } else {
                line.replace_range(i..i + source_dir.len() - 1, "$DIR");
                if self.normalization < N::LinesOutsideInputFile {
                    return line;
                }
            }
            other_crate = true;
        } else if let Some(i) = lower.find(&pattern(self.context.workspace)) {
            line.replace_range(i..i + self.context.workspace.len() - 1, "$WORKSPACE");
            other_crate = true;
        }
        if self.normalization >= N::PathDependencies && !other_crate {
            other_crate = self.path_dependency(&mut line, &lower);
        }
        if self.normalization >= N::RustLib && !other_crate {
            other_crate = rust_lib(&mut line, indent);
        }
        if self.normalization >= N::CargoRegistry
            && !other_crate
            && cargo_registry(&mut line, indent, self.normalization)
        {
            other_crate = true;
            if self.normalization >= N::DependencyVersion {
                dependency_version(&mut line, indent);
            }
        }
        if other_crate && self.normalization >= N::WorkspaceLines {
            // rustc reaches into code outside the case, so a change of that code changes no expected file.
            hide_trailing_numbers(&mut line);
            self.hide_numbers = 1;
            while let Some(next) = self.all_lines.get(index + self.hide_numbers) {
                match next.trim_start().chars().next().unwrap_or_default() {
                    '0'..='9' | '|' | '.' => self.hide_numbers += 1,
                    _ => break,
                }
            }
        }
        line
    }

    /// Replaces the directory of the longest path dependency in `line`, whose lower case is `lower`, with its variable.
    /// Before `MorePathDependencies`, the first one that matches counts. Whether one matched.
    fn path_dependency(&self, line: &mut String, lower: &str) -> bool {
        let mut longest: Option<(usize, &str, String)> = None;
        for (name, dir, from) in self.context.path_dependencies {
            if self.normalization < *from || longest.as_ref().is_some_and(|(_, known, _)| dir.len() <= known.len()) {
                continue;
            }
            let pattern = dir.to_ascii_lowercase().replace('\\', "/");
            if let Some(i) = lower.find(&pattern) {
                longest = Some((i, dir, name.to_uppercase().replace('-', "_")));
                if self.normalization < N::MorePathDependencies {
                    break;
                }
            }
        }
        longest.is_some_and(|(i, dir, name)| {
            line.replace_range(i..i + dir.len() - 1, &format!("${name}"));
            true
        })
    }

    /// Steps through a list of the implementations of a trait. The ninth type of a long list becomes `and $N others`,
    /// and `true` drops each type after it.
    fn listed_types(&mut self, index: usize, indent: usize, line: &mut String) -> bool {
        let trim_start = line.trim_start();
        if trim_start.starts_with("= help: the following types implement trait ")
            || trim_start.starts_with("= help: the following other types implement trait ")
        {
            self.other_types = Some(0);
        } else if let Some(count) = &mut self.other_types {
            if indent >= 12 && trim_start != "and $N others" {
                *count += 1;
                if *count == 9 {
                    if let Some(next) = self.all_lines.get(index + 1) {
                        let next_indent = next.len() - next.trim_start().len();
                        if indent == next_indent {
                            line.replace_range(indent - 2.., "and $N others");
                        }
                    }
                } else if *count > 9 {
                    return true;
                }
            } else {
                self.other_types = None;
            }
        }
        false
    }
}

/// Replaces the place of a file below `$OUT_DIR` of a crate in `line`, from `at` to the target directory at `from`:
/// `<crate>-<16 hex digits>/out/` becomes `$OUT_DIR[<crate>]`. Whether it replaced it.
fn out_dir(line: &mut String, at: usize, from: usize) -> bool {
    let mut offset = from;
    let mut crate_name: Option<String> = None;
    while let Some(slash) = line.get(offset..).and_then(|rest| rest.find('/')) {
        let component = line.get(offset..offset + slash).unwrap_or_default();
        if component == "out" {
            if let Some(name) = crate_name {
                line.replace_range(at..offset + 3, &format!("$OUT_DIR[{name}]"));
                return true;
            }
        } else if component.len() > 17
            && component.rfind('-') == Some(component.len() - 17)
            && component.get(component.len() - 16..).is_some_and(hex)
        {
            crate_name = component.get(..component.len() - 17).map(str::to_owned);
        } else {
            crate_name = None;
        }
        offset += slash + 1;
    }
    false
}

/// Replaces the place of the source of the standard library in `line`, after `-->` or `:::` at `indent`, with `$RUST`.
/// Whether it replaced it.
fn rust_lib(line: &mut String, indent: usize) -> bool {
    let at = indent + 4;
    if let Some(pos) = line.find("/rustlib/src/rust/src/") {
        // `/home/.rustup/toolchains/nightly/lib/rustlib/src/rust/src/libstd/net/ip.rs` → `$RUST/src/libstd/net/ip.rs`
        line.replace_range(at..pos + 17, "$RUST");
    } else if let Some(pos) = line.find("/rustlib/src/rust/library/") {
        // `/home/.rustup/toolchains/nightly/lib/rustlib/src/rust/library/std/src/net/ip.rs` → `$RUST/std/src/net/ip.rs`
        line.replace_range(at..pos + 25, "$RUST");
    } else if line.get(at..).is_some_and(|rest| rest.starts_with("/rustc/"))
        && line.get(at + 7..at + 47).is_some_and(hex)
        && line.get(at + 47..).is_some_and(|rest| rest.starts_with("/library/"))
    {
        // `/rustc/c5c7d2b37780dac1092e75f12ab97dd56c30861e/library/std/src/net/ip.rs` → `$RUST/std/src/net/ip.rs`
        line.replace_range(at..at + 55, "$RUST");
    } else {
        return false;
    }
    true
}

/// Replaces the place of a source of the registry of Cargo in `line`, after `-->` or `:::` at `indent`: each name to
/// `/registry/src/<registry>-<16 hex digits>` becomes `$CARGO`. Before `CustomRegistry`, only the registry of crates.io
/// counts. Whether it replaced it.
fn cargo_registry(line: &mut String, indent: usize, normalization: Normalization) -> bool {
    let prefix = "/registry/src/";
    let Some(pos) = line.find(prefix) else {
        return false;
    };
    let rest = line.get(pos + prefix.len()..).unwrap_or_default();
    let Some(slash) = rest.find('/') else {
        return false;
    };
    let Some((registry, hash)) = rest.get(..slash).and_then(|segment| segment.rsplit_once('-')) else {
        return false;
    };
    let known = normalization >= N::CustomRegistry || registry == "github.com" || registry == "index.crates.io";
    if !(known && hash.len() == 16 && hex(hash)) {
        return false;
    }
    line.replace_range(indent + 4..pos + prefix.len() + slash, "$CARGO");
    true
}

/// Replaces the version of the package of a source of the registry in `line`, after `$CARGO/` at `indent`, with
/// `$VERSION`: `$CARGO/serde_json-1.0.64/src/de.rs` becomes `$CARGO/serde_json-$VERSION/src/de.rs`.
fn dependency_version(line: &mut String, indent: usize) {
    let rest = line.get(indent + 11..).unwrap_or_default();
    let Some(end_of_version) = rest.find('/') else {
        return;
    };
    let end_of_name = (rest.get(..end_of_version))
        .and_then(|package| package.find('.'))
        .and_then(|dot| rest.get(..dot)?.rfind('-'));
    if let Some(end_of_name) = end_of_name {
        line.replace_range(indent + end_of_name + 12..indent + end_of_version + 11, "$VERSION");
    }
}

/// Whether `text` has only lower case hexadecimal digits.
fn hex(text: &str) -> bool {
    text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// `10 | T: Send,` becomes `   | T: Send,`.
fn hide_leading_numbers(line: &mut String) {
    let n = line.bytes().take_while(|&b| b == b' ' || b.is_ascii_digit()).count();
    line.replace_range(..n, &" ".repeat(n));
}

/// `main.rs:22:29` becomes `main.rs`.
fn hide_trailing_numbers(line: &mut String) {
    for _ in 0..2 {
        let digits = line.bytes().rev().take_while(u8::is_ascii_digit).count();
        if digits == 0 || !line.get(..line.len() - digits).is_some_and(|rest| rest.ends_with(':')) {
            return;
        }
        line.truncate(line.len() - digits - 1);
    }
}

/// `line` with each place of `pattern` as `replacement`, whatever the case of its ASCII letters and with `\` as `/`. A
/// `\` up to the next space or `:` after a place becomes `/` too. A place after a letter or a digit stays.
fn replace_case_insensitive(line: &str, pattern: &str, replacement: &str) -> String {
    let line_lower = line.to_ascii_lowercase().replace('\\', "/");
    let pattern_lower = pattern.to_ascii_lowercase().replace('\\', "/");
    let mut replaced = String::with_capacity(line.len());
    let mut split = line_lower.split(pattern_lower.as_str());
    let (mut pos, mut insert) = (0, false);
    while let Some(keep) = split.next() {
        if insert {
            replaced.push_str(replacement);
            pos += pattern.len();
        }
        let mut keep = line.get(pos..pos + keep.len()).unwrap_or_default();
        if insert {
            let end = keep.find([' ', ':']).unwrap_or(keep.len());
            replaced.push_str(&keep.get(..end).unwrap_or_default().replace('\\', "/"));
            pos += end;
            keep = keep.get(end..).unwrap_or_default();
        }
        replaced.push_str(keep);
        pos += keep.len();
        insert = true;
        if replaced.ends_with(|char: char| char.is_ascii_alphanumeric())
            && let Some(char) = line.get(pos..).and_then(|rest| rest.chars().next())
        {
            replaced.push(char);
            pos += char.len_utf8();
            split = line_lower.get(pos..).unwrap_or_default().split(pattern_lower.as_str());
            insert = false;
        }
    }
    replaced
}

/// The kind of a line of a diagnostic, for [`unindent`].
#[derive(PartialEq, Eq)]
enum Indented {
    /// `error` or `warning`.
    Heading,
    /// A line of source, a label, or a place: the most spaces that it lets go. `   --> foo` lets 2 go, `    | foo` 3,
    /// `   ::: foo` 2, and `10  | foo` 1.
    Code(usize),
    /// `note:` or `...`.
    Note,
    /// Another line, with its spaces at the start.
    Other(usize),
}

/// `diag` with the code block after each heading moved left as far as each of its lines lets it go. From `Unindent`.
fn unindent(diag: String, normalization: Normalization) -> String {
    if normalization < N::Unindent {
        return diag;
    }
    let mut normalized = String::new();
    let mut lines = diag.lines();
    while let Some(line) = lines.next() {
        normalized.push_str(line);
        normalized.push('\n');
        if indented(line, true, &mut false, normalization) != Indented::Heading {
            continue;
        }
        let mut ahead = lines.clone();
        let Some(next) = ahead.next() else {
            continue;
        };
        let Indented::Code(indent) = indented(next, false, &mut false, normalization) else {
            continue;
        };
        if !next.get(indent + 1..).is_some_and(|rest| rest.starts_with("--> ")) {
            continue;
        }
        let (mut block, mut least, mut note) = (1, indent, false);
        for line in ahead {
            match indented(line, false, &mut note, normalization) {
                Indented::Heading => break,
                Indented::Code(indent) => {
                    block += 1;
                    least = least.min(indent);
                }
                Indented::Note => block += 1,
                Indented::Other(spaces) if spaces > 10 => block += 1,
                Indented::Other(_) => break,
            }
        }
        note = false;
        for line in lines.by_ref().take(block) {
            match indented(line, false, &mut note, normalization) {
                Indented::Code(_) | Indented::Other(_) => {
                    let space = line.find(' ').unwrap_or_default();
                    normalized.push_str(line.get(..space).unwrap_or_default());
                    normalized.push_str(line.get(space + least..).unwrap_or_default());
                }
                Indented::Heading | Indented::Note => normalized.push_str(line),
            }
            normalized.push('\n');
        }
    }
    normalized
}

/// The kind of `line` for [`unindent`]. `first` holds for the first line of a block, and `note` says whether the line
/// before was a note, and becomes whether this one is.
fn indented(line: &str, first: bool, note: &mut bool, normalization: Normalization) -> Indented {
    let after_note = mem::replace(note, false);
    let heading = ["error", "warning"]
        .into_iter()
        .find(|heading| line.starts_with(heading));
    if heading.is_some_and(|heading| {
        line.get(heading.len()..)
            .is_some_and(|rest| rest.starts_with([':', '[']))
    }) {
        return Indented::Heading;
    }
    if first && normalization >= N::HeadingNote && line.starts_with("note: ") {
        return Indented::Heading;
    }
    if line.starts_with("note:")
        || line == "..."
        || (normalization >= N::UnindentAfterHelp && line.starts_with("help:"))
        || (normalization >= N::UnindentMultilineNote && after_note && line.starts_with("      "))
    {
        *note = true;
        return Indented::Note;
    }
    if let Some(rest) = line.strip_prefix("... ") {
        return Indented::Code(rest.bytes().take_while(|&b| b == b' ').count());
    }
    let mut spaces = line.bytes().take_while(|&b| b == b' ').count();
    let digits = line.bytes().skip(spaces).take_while(u8::is_ascii_digit).count();
    spaces += line.bytes().skip(spaces + digits).take_while(|&b| b == b' ').count();
    let rest = line.get(digits + spaces..).unwrap_or_default();
    let marks = matches!(rest.as_bytes(), [b'~' | b'+' | b'-'] | [b'~' | b'+' | b'-', b' ', ..]);
    if spaces > 0
        && (rest == "|"
            || rest.starts_with("| ")
            || (normalization >= N::UnindentSuggestion && digits > 0 && marks)
            || (digits == 0 && ["--> ", "::: ", "= "].iter().any(|start| rest.starts_with(start))))
    {
        return Indented::Code(spaces - 1);
    }
    Indented::Other(if digits == 0 { spaces } else { 0 })
}

#[cfg(test)]
mod tests {
    /// Each case of the suite of normalization of trybuild 1.0.122 (`src/tests/*.rs`): the diagnostic of rustc, then the
    /// variation that trybuild writes, with its context.
    macro_rules! test_normalize {
        (
            $(DIR=$dir:literal)?
            $(WORKSPACE=$workspace:literal)?
            $(INPUT=$input:literal)?
            $(TARGET=$target:literal)?
            $original:literal
            $expected:literal
        ) => {
            /// Contract: the last variation of `variations` is the one that trybuild
            /// 1.0.122 writes for this case of its suite. Catches a step of the port that differs from trybuild, or that
            /// applies in another order. Oracle: the vendored suite of trybuild (`tests/fixtures/trybuild`).
            #[test]
            fn gives_the_text_of_trybuild() {
                use super::super::{Context, N, variations};
                let dir = |dir: &str| format!("{}/", dir.trim_end_matches('/'));
                let diesel = dir("/home/user/documents/rust/diesel/diesel");
                let dependencies = [("diesel".to_owned(), diesel, N::PathDependencies)];
                let context = Context {
                    krate: "trybuild000",
                    input_file: { "tests/ui/error.rs" $(; $input)? },
                    source_dir: &dir({ "/git/trybuild/test_suite" $(; $dir)? }),
                    workspace: &dir({ "/git/trybuild" $(; $workspace)? }),
                    target_dir: &dir({ "/git/trybuild/target" $(; $target)? }),
                    path_dependencies: &dependencies,
                };
                let variations = variations($original, &context);
                assert_eq!(variations.last().map(String::as_str), Some($expected));
            }
        };
    }

    mod and_n_others {
        include!("../../../tests/fixtures/trybuild/and-n-others.rs");
    }
    mod and_others_verbose {
        include!("../../../tests/fixtures/trybuild/and-others-verbose.rs");
    }
    mod basic {
        include!("../../../tests/fixtures/trybuild/basic.rs");
    }
    mod cargo_registry_custom {
        include!("../../../tests/fixtures/trybuild/cargo-registry-custom.rs");
    }
    mod cargo_registry_sparse {
        include!("../../../tests/fixtures/trybuild/cargo-registry-sparse.rs");
    }
    mod cargo_registry {
        include!("../../../tests/fixtures/trybuild/cargo-registry.rs");
    }
    mod consteval {
        include!("../../../tests/fixtures/trybuild/consteval.rs");
    }
    mod dir_backslash {
        include!("../../../tests/fixtures/trybuild/dir-backslash.rs");
    }
    mod dropshot_required_by {
        include!("../../../tests/fixtures/trybuild/dropshot-required-by.rs");
    }
    mod erased_serde_trait_bound {
        include!("../../../tests/fixtures/trybuild/erased-serde-trait-bound.rs");
    }
    mod gated_feature {
        include!("../../../tests/fixtures/trybuild/gated-feature.rs");
    }
    mod ghost_note_help {
        include!("../../../tests/fixtures/trybuild/ghost-note-help.rs");
    }
    mod long_file_names {
        include!("../../../tests/fixtures/trybuild/long-file-names.rs");
    }
    mod multiline_note {
        include!("../../../tests/fixtures/trybuild/multiline-note.rs");
    }
    mod proc_macro_panic {
        include!("../../../tests/fixtures/trybuild/proc-macro-panic.rs");
    }
    mod py03_url {
        include!("../../../tests/fixtures/trybuild/py03-url.rs");
    }
    mod right_aligned_line_number {
        include!("../../../tests/fixtures/trybuild/right-aligned-line-number.rs");
    }
    mod rust_lib_with_githash {
        include!("../../../tests/fixtures/trybuild/rust-lib-with-githash.rs");
    }
    mod rust_lib {
        include!("../../../tests/fixtures/trybuild/rust-lib.rs");
    }
    mod strip_path_dependencies {
        include!("../../../tests/fixtures/trybuild/strip-path-dependencies.rs");
    }
    mod traits_must_be_implemented {
        include!("../../../tests/fixtures/trybuild/traits-must-be-implemented.rs");
    }
    mod type_dir_backslash {
        include!("../../../tests/fixtures/trybuild/type-dir-backslash.rs");
    }
    mod uniffi_out_dir {
        include!("../../../tests/fixtures/trybuild/uniffi-out-dir.rs");
    }
}
