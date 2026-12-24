//! GitHub Actions output. When `GITHUB_ACTIONS` is `true`, human output writes each diagnostic that it renders as one
//! workflow command, and the command appends one section to the step summary when it ends. Both read the diagnostics and
//! the records that the other output reads. JSON output does not change.
//!
//! The runner writes the message of each workflow command into the log, so the log holds each diagnostic once, and the
//! annotation points at its location. The runner keeps at most 4096 UTF-16 units of a message, so the text past
//! [`MESSAGE`] units follows the command as plain lines. Each other text of a compiler, a test, or a user that can hold a
//! workflow command is between `::stop-commands::<token>` and `::<token>::`, so no line of it runs as a workflow command.
//! The token comes from the random keys of the process, so no output can resume the commands early.
//!
//! GitHub shows 10 annotations of each level for one step. The log of the step still holds each diagnostic past that
//! limit, and one notice counts them. Each table of the summary holds at most [`TABLE`] bytes of rows, then one line that
//! counts the others. When the summary of the step cannot take the section within [`STEP`] bytes, subrosa appends
//! nothing, and SR5031 warns.

use std::{
    fmt::Write as _,
    fs::OpenOptions,
    hash::{BuildHasher, RandomState},
    io::Write,
    path::{Path, PathBuf},
    sync::{MutexGuard, OnceLock},
};

use super::{
    EXIT_OK, records, render,
    term::{Style, count},
};
use crate::{
    diagnostic::{Diagnostic, Severity},
    exec::Given,
    ops::since::{Reason, Selection},
    sys::rt::Mutex,
};

/// The annotations of each level that GitHub shows for one step.
const ANNOTATIONS: usize = 10;
/// The most UTF-16 units of the message of a workflow command. The runner keeps 4096 units of the message of an
/// annotation, and it cuts the line of the log to the same units (`AddIssue` of actions/runner). The margin keeps a
/// message whole when the runner masks a short secret with `***`.
const MESSAGE: usize = 4000;
/// The most bytes of the rows of one table of the summary.
const TABLE: usize = 16 * 1024;
/// The most bytes of the summary of one step that subrosa writes. GitHub shows at most 1 MiB, and it drops a summary near
/// that size with no error (actions/runner#4337).
const STEP: u64 = 960 * 1024;

/// The header of each table of the summary, in the order of [`State::tables`].
const TABLES: [&str; 5] = [
    "| Check | Status |\n| --- | --- |\n",
    "| Profile | Compiled | Reused | Tests |\n| --- | ---: | ---: | --- |\n",
    "| Unit | Selected | Reason |\n| --- | --- | --- |\n",
    "| Shard | Assignment | Status | Result |\n| --- | --- | --- | --- |\n",
    "| Level | Location | Diagnostic |\n| --- | --- | --- |\n",
];
/// The table of each required check of `sr ci`.
const CHECKS: usize = 0;
/// The table of each build.
const BUILDS: usize = 1;
/// The table of each unit of the plan of `--since`.
const UNITS: usize = 2;
/// The table of each assignment of the plan of `sr ci verify`.
const COVERAGE: usize = 3;
/// The table of each diagnostic. Each failure has one row in it.
const DIAGNOSTICS: usize = 4;

/// The GitHub output of one command.
#[derive(Debug)]
pub(crate) struct Github {
    /// The file of the step summary (`GITHUB_STEP_SUMMARY`), when GitHub gives one.
    summary: Option<PathBuf>,
    /// The token that resumes the workflow commands after a text that stops them.
    token: String,
    state: Mutex<State>,
}

/// What the command gave so far.
#[derive(Debug, Default)]
struct State {
    /// The annotations of errors, then of warnings, that GitHub shows.
    shown: [usize; 2],
    /// The workflow commands of errors, then of warnings, past the limit of GitHub. Each one gives no annotation.
    unshown: [usize; 2],
    /// The rows of each table of the summary.
    tables: [Rows; 5],
    /// The line before the table of coverage: how many assignments verified.
    verified: Option<String>,
    /// The real root of the project of the last build. A relative file of a diagnostic of subrosa is below it.
    root: Option<PathBuf>,
}

/// The rows of one table, at most [`TABLE`] bytes, and the number of rows past that bound.
#[derive(Debug, Default)]
struct Rows {
    text: String,
    omitted: usize,
}

impl Rows {
    /// Adds the row of `cells` when it fits. After the first row that does not fit, no row does.
    fn push(&mut self, cells: &[&str]) {
        let mut row = String::from("|");
        for cell in cells {
            row.push(' ');
            row.push_str(&markdown(cell));
            row.push_str(" |");
        }
        row.push('\n');
        match self.omitted == 0 && self.text.len() + row.len() <= TABLE {
            true => self.text.push_str(&row),
            false => self.omitted += 1,
        }
    }

    fn is_empty(&self) -> bool {
        self.text.is_empty() && self.omitted == 0
    }
}

/// Where a diagnostic points: its file as human output names it, then the line and the column of its start and of its
/// end. Lines and columns start at one.
struct At {
    file: String,
    lines: [u64; 4],
}

impl Github {
    /// The GitHub output of this process, with the step summary `summary`.
    pub(super) fn process(summary: Option<PathBuf>) -> &'static Self {
        static PROCESS: OnceLock<Github> = OnceLock::new();
        PROCESS.get_or_init(|| Self::new(summary))
    }

    fn new(summary: Option<PathBuf>) -> Self {
        let keys = RandomState::new();
        Self {
            summary,
            token: format!("sr-{:016x}{:016x}", keys.hash_one(0_u8), keys.hash_one(1_u8)),
            state: Mutex::default(),
        }
    }

    /// The workflow command that stops each workflow command after it, then the one that resumes them.
    pub(super) fn stop(&self) -> (String, String) {
        let token = &self.token;
        (format!("::stop-commands::{token}\n"), format!("::{token}::\n"))
    }

    /// Takes `root`, the real root of the project of a build, for each later diagnostic of subrosa.
    pub(super) fn rooted(&self, root: &Path) {
        self.state().root = Some(root.to_path_buf());
    }

    /// The workflow command of `diagnostic` of subrosa, whose message is its human text. Adds its row to the summary.
    /// The command names a relative file below the root of the last build, when a build ran.
    pub(super) fn diagnostic(&self, diagnostic: &Diagnostic) -> String {
        let at = diagnostic
            .source
            .as_ref()
            .zip(diagnostic.located())
            .map(|(source, label)| {
                let (line, column) = render::line_column(&source.text, label.span.start);
                let (end_line, end_column) = render::line_column(&source.text, label.span.end);
                At {
                    file: source.name.clone(),
                    lines: [line, column, end_line, end_column].map(|number| number as u64),
                }
            });
        let text = render::human(diagnostic, Style { color: false });
        let root = self.state().root.clone();
        self.annotate(diagnostic.severity, at, root.as_deref(), &text)
    }

    /// The workflow command of the diagnostic of rustc `given`, whose message is the text of rustc. Adds its row to the
    /// summary. A relative file of rustc is below `root`. A note of rustc gives neither command nor row: `shown`, its
    /// human text, stays as it is.
    pub(super) fn given(&self, given: &Given, root: Option<&Path>, shown: &str) -> String {
        let reported = &given.reported;
        let severity = match (reported.is_warning(), given.denied) {
            (true, false) => Severity::Warning,
            (true, true) => Severity::Error,
            (false, _) if reported.is_error() => Severity::Error,
            (false, _) => return self.guarded(shown),
        };
        let at = match &given.clippy_root {
            Some((_, file)) => Some(At {
                file: file.display().to_string(),
                lines: [1; 4],
            }),
            None => reported.primary().map(|span| At {
                file: span.file,
                lines: [span.line, span.column, span.end_line, span.end_column],
            }),
        };
        self.annotate(severity, at, root, &render::reported(given, false))
    }

    /// `text` on lines of its own. When a line of it can read as a workflow command, the commands stop around it. The
    /// runner reads a command at the start of a line, after white space, and an old command after `##[` at any place.
    fn guarded(&self, text: &str) -> String {
        if text.is_empty() {
            return String::new();
        }
        let end = if text.ends_with('\n') { "" } else { "\n" };
        if !text.contains("::") && !text.contains("##[") {
            return format!("{text}{end}");
        }
        let (stop, resume) = self.stop();
        format!("{stop}{text}{end}{resume}")
    }

    /// The workflow command of the diagnostic `text` at `at`, whose message is the text, then each line past [`MESSAGE`]
    /// UTF-16 units. Adds its row to the summary. Past the limit of GitHub, the command gives no annotation, and the log
    /// still holds it. The command names a relative file below `root`, as JSON does.
    fn annotate(&self, severity: Severity, at: Option<At>, root: Option<&Path>, text: &str) -> String {
        let heading = text.lines().next().unwrap_or_default();
        let location =
            (at.as_ref()).map_or_else(String::new, |at| format!("{}:{}:{}", at.file, at.lines[0], at.lines[1]));
        let mut state = self.state();
        state.tables[DIAGNOSTICS].push(&[severity.as_str(), &location, heading]);
        let level = usize::from(severity == Severity::Warning);
        match state.shown[level] == ANNOTATIONS {
            true => state.unshown[level] += 1,
            false => state.shown[level] += 1,
        }
        drop(state);
        let mut command = format!("::{}", severity.as_str());
        if let Some(At { file, lines }) = at {
            let file = match root {
                Some(root) => records::absolute(root, &file),
                None => file,
            };
            let [line, column, end_line, end_column] = lines;
            write!(
                command,
                " file={},line={line},col={column},endLine={end_line},endColumn={end_column}",
                property(&file)
            )
            .unwrap_or_default();
        }
        let (message, rest) = cut(text.trim_end());
        format!("{command}::{}\n{}", data(message), self.guarded(rest))
    }

    /// Adds the row of the build in `profile`: the actions that it compiled and reused, and, when it ran tests, the cases
    /// that passed, failed, were ignored, and were filtered. The row of each diagnostic names each failure.
    pub(super) fn build(&self, profile: &str, (ran, reused): (usize, usize), cases: Option<[usize; 6]>) {
        let tests = cases.map_or_else(
            String::new,
            |[passed, failed, ignored, filtered, unstarted, omitted]| {
                let mut tests = format!("{passed} passed, {failed} failed, {ignored} ignored, {filtered} filtered");
                if omitted > 0 {
                    write!(tests, ", {omitted} omitted").unwrap_or_default();
                }
                match unstarted {
                    0 => tests,
                    unstarted => format!("{tests}, {unstarted} unstarted"),
                }
            },
        );
        let cells = [profile, &ran.to_string(), &reused.to_string(), &tests];
        self.state().tables[BUILDS].push(&cells);
    }

    /// Adds the row of each unit of the plan of `selection`: whether the selection keeps it, and why.
    pub(super) fn selection(&self, selection: &Selection) {
        let mut state = self.state();
        for choice in selection.units.iter().chain(&selection.removed) {
            let mut unit = format!("{}/{} {}", choice.package, choice.krate, choice.kind.as_str());
            if choice.harness {
                unit.push_str(" test");
            }
            let reason = match (&choice.reason, &selection.widened) {
                (Reason::Widened, Some(widened)) => widened.message(),
                (reason, _) => (reason.cause()).map_or_else(
                    || reason.name().to_owned(),
                    |cause| format!("{}: {cause}", reason.name()),
                ),
            };
            let selected = if choice.selected { "yes" } else { "no" };
            state.tables[UNITS].push(&[&unit, selected, &reason]);
        }
    }

    /// Adds the table of coverage of `sr ci verify`: the line `line` that counts the assignments that
    /// verified, then the row of each assignment of `rows`: its shard, its work, its status, and its last result key.
    pub(super) fn coverage(&self, line: &str, rows: impl Iterator<Item = [String; 4]>) {
        let mut state = self.state();
        state.verified = Some(line.to_owned());
        for row in rows {
            state.tables[COVERAGE].push(&row.each_ref().map(String::as_str));
        }
    }

    /// Adds the row of the required check `name` of `sr ci` with its status.
    pub(super) fn check(&self, name: &str, status: &str) {
        self.state().tables[CHECKS].push(&[name, status]);
    }

    /// The notice that counts each annotation past the limit of GitHub, or nothing.
    pub(super) fn notice(&self) -> String {
        let [errors, warnings] = self.state().unshown;
        let counted: Vec<String> = [(errors, "error"), (warnings, "warning")]
            .into_iter()
            .filter(|&(number, _)| number > 0)
            .map(|(number, noun)| count(number, noun))
            .collect();
        if counted.is_empty() {
            return String::new();
        }
        format!(
            "::notice::GitHub shows {ANNOTATIONS} annotations of each level for one step. It shows no annotation for {}. \
             The log holds each diagnostic.\n",
            counted.join(" and ")
        )
    }

    /// Appends the section of the command `command`, which exits with `code`, to the step summary. A command with no
    /// row appends nothing. SR5031 when the summary cannot take the section.
    pub(super) fn summary(&self, command: &str, code: u8) -> Option<Diagnostic> {
        let path = self.summary.as_deref()?;
        let state = self.state();
        if state.tables.iter().all(Rows::is_empty) && state.verified.is_none() {
            return None;
        }
        let outcome = if code == EXIT_OK { "passed" } else { "failed" };
        let mut section = format!(
            "### {} · {outcome}\n",
            markdown(&format!("{} {command}", crate::PROGRAM))
        );
        for (at, (head, rows)) in TABLES.iter().zip(&state.tables).enumerate() {
            if let (COVERAGE, Some(line)) = (at, &state.verified) {
                writeln!(section, "\n{}", markdown(line)).unwrap_or_default();
            }
            if rows.is_empty() {
                continue;
            }
            section.push('\n');
            section.push_str(head);
            section.push_str(&rows.text);
            if rows.omitted > 0 {
                writeln!(section, "\nThis summary leaves out {}.", count(rows.omitted, "row")).unwrap_or_default();
            }
        }
        drop(state);
        section.push('\n');
        let appended = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .and_then(|mut file| {
                let held = file.metadata()?.len();
                match held + section.len() as u64 > STEP {
                    true => Ok(Some(held)),
                    false => file.write_all(section.as_bytes()).map(|()| None),
                }
            });
        let shown = path.display();
        let warning = match appended {
            Ok(None) => return None,
            Ok(Some(held)) => Diagnostic::warning(
                "SR5031",
                format!("the step summary `{shown}` cannot take {} more bytes", section.len()),
            )
            .note(format!(
                "it holds {held} bytes, and subrosa keeps it below {STEP} bytes"
            ))
            .help("run this command in a step of its own"),
            Err(error) => Diagnostic::warning("SR5031", format!("cannot write the step summary `{shown}`: {error}")),
        };
        Some(warning)
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock()
    }
}

/// `text` in two parts: the lines that fit in [`MESSAGE`] UTF-16 units, then the rest. A first line that does not fit
/// ends at its last character that fits.
fn cut(text: &str) -> (&str, &str) {
    let (mut units, mut line_end) = (0, None);
    for (at, c) in text.char_indices() {
        units += c.len_utf16();
        if units > MESSAGE {
            let (message, rest) = text.split_at_checked(line_end.unwrap_or(at)).unwrap_or((text, ""));
            return (message, rest.strip_prefix('\n').unwrap_or(rest));
        }
        if c == '\n' {
            line_end = Some(at);
        }
    }
    (text, "")
}

/// `text` as the message of a workflow command: `%`, CR, and LF are escapes, so the command stays one line.
fn data(text: &str) -> String {
    text.replace('%', "%25").replace('\r', "%0D").replace('\n', "%0A")
}

/// `text` as a property of a workflow command: `:` and `,` are escapes too, because they end a property.
fn property(text: &str) -> String {
    data(text).replace(':', "%3A").replace(',', "%2C")
}

/// `text` as the text of one table cell: a `\` before each ASCII punctuation character, so each one shows as itself, a
/// space for each line break, and U+FFFD for each other character that [`render::is_unsafe`] rejects.
fn markdown(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\n' | '\r' => out.push(' '),
            c if c.is_ascii_punctuation() => {
                out.push('\\');
                out.push(c);
            }
            c if render::is_unsafe(c) => out.push('\u{fffd}'),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::{ffi::OsString, fs, path::Path};

    use super::*;
    use crate::{
        cli::{Environment, Format, report, run, surface::SURFACE},
        sys::rt,
    };

    /// Human output in GitHub Actions, with the step summary `summary`.
    fn environment(summary: &Path) -> Environment {
        let github: &'static Github = Box::leak(Box::new(Github::new(Some(summary.to_path_buf()))));
        Environment {
            stdout_color: false,
            stderr_color: false,
            width: 80,
            live: false,
            plain_progress: false,
            accent: false,
            cases: false,
            check: None,
            github: Some(github),
            worker: Default::default(),
            before: Default::default(),
        }
    }

    /// The name, the properties, and the message of the workflow command `line`, as the runner of GitHub reads them
    /// (`ActionCommand.TryParseV2` of actions/runner). The properties end at the first `::` after the name. A `,` ends
    /// each property, and the first `=` ends its key. The escapes read back in the order of the runner, `%25` last.
    fn parsed(line: &str) -> (String, Vec<(String, String)>, String) {
        let line = line.strip_prefix("::").unwrap();
        let (info, message) = line.split_once("::").unwrap();
        let (name, properties) = info.split_once(' ').unwrap_or((info, ""));
        let unescape = |text: &str, escapes: &[(&str, &str)]| {
            (escapes.iter()).fold(text.to_owned(), |text, (escape, value)| text.replace(escape, value))
        };
        let data = [("%0D", "\r"), ("%0A", "\n"), ("%25", "%")];
        let property = [("%0D", "\r"), ("%0A", "\n"), ("%3A", ":"), ("%2C", ","), ("%25", "%")];
        let properties = (properties.split(',').filter(|pair| !pair.is_empty()))
            .map(|pair| {
                let (key, value) = pair.split_once('=').unwrap();
                (key.to_owned(), unescape(value, &property))
            })
            .collect();
        (name.to_owned(), properties, unescape(message, &data))
    }

    /// Contract (the workflow commands of GitHub): a diagnostic is one workflow command on one line, whose message the
    /// log shows, so the log holds it once. Its message escapes `%`, CR, and LF, and each property also escapes `:` and
    /// `,`. So the text of a compiler, a test, or a file name cannot end the command or a property, or start another
    /// command. A text with no annotation is between `::stop-commands::<token>` and `::<token>::` when a line of it can
    /// run as a command, so it runs none, and each output has a token of its own. A cell of the summary escapes each ASCII
    /// punctuation character of Markdown, so a `|` cannot start a cell. Catches a value that breaks the line, ends a
    /// property early, or splits a cell, a diagnostic that the log shows twice, a line of text that runs as a command, and
    /// a token that another output can know. Oracle: the escapes of `escapeData` and `escapeProperty` of `@actions/core`,
    /// applied by hand, the stop of the runner, and its parse, which [`parsed`] repeats.
    #[test]
    fn each_value_keeps_its_text_through_a_workflow_command_and_a_cell() {
        let scratch = crate::scratch::Scratch::new("github-escapes").unwrap();
        let path = scratch.join("summary.md");
        let environment = environment(&path);
        let github = environment.github.unwrap();
        let (stop, resume) = github.stop();
        let token = stop.strip_prefix("::stop-commands::").unwrap().trim_end();
        let hex = token.strip_prefix("sr-").unwrap();
        assert!(hex.len() == 32 && hex.chars().all(|c| c.is_ascii_hexdigit()), "{token}");
        assert_eq!(resume, format!("::{token}::\n"));
        assert_ne!(Github::new(None).stop(), (stop.clone(), resume.clone()));
        let args = [OsString::from("explain"), OsString::from("a%b:c,d|e\n::error::f")];
        let output = (rt::Runtime::new().unwrap())
            .run(async |runtime| run(runtime, &SURFACE, &args, environment, &mut Vec::new()).await);
        let text = "error[SR0007]: `a%b:c,d|e\n::error::f` is not a subrosa diagnostic code\n  = help: codes look like \
                    `SR0002` and appear in brackets after `error`";
        let command = "::error::error[SR0007]: `a%25b:c,d|e%0A::error::f` is not a subrosa diagnostic code%0A  = help: codes \
                       look like `SR0002` and appear in brackets after `error`";
        assert_eq!((output.code, output.stderr), (2, format!("{command}\n")));
        assert_eq!(parsed(command), ("error".to_owned(), Vec::new(), text.to_owned()));
        let row = "| error |  | error\\[SR0007\\]\\: \\`a\\%b\\:c\\,d\\|e |\n";
        let section = format!("### sr explain · failed\n\n{}{row}\n", TABLES[DIAGNOSTICS]);
        assert_eq!(fs::read_to_string(&path).unwrap(), section);

        let name = "a%b:c,d\r\ne.toml";
        let diagnostic = Diagnostic::error("SR1003", "unknown key")
            .with_source(name, "ab\ncdef\n")
            .label(4..6, "here");
        let mut stderr = String::new();
        report(&mut stderr, &mut Vec::new(), &diagnostic, Format::Human, environment);
        let properties = "file=a%25b%3Ac%2Cd%0D%0Ae.toml,line=2,col=2,endLine=2,endColumn=4";
        assert!(
            stderr.starts_with(&format!("::error {properties}::error[SR1003]: unknown key%0A")),
            "{stderr}"
        );
        let (level, properties, message) = parsed(stderr.strip_suffix('\n').unwrap());
        let wanted = [
            ("file", name),
            ("line", "2"),
            ("col", "2"),
            ("endLine", "2"),
            ("endColumn", "4"),
        ];
        let wanted: Vec<(String, String)> = wanted.map(|(key, value)| (key.to_owned(), value.to_owned())).into();
        assert_eq!((level.as_str(), properties), ("error", wanted));
        assert_eq!(message, render::human(&diagnostic, Style { color: false }).trim_end());
        // A text with no annotation stops the commands only when a line of it can run one.
        assert_eq!(github.guarded("For more information"), "For more information\n");
        for text in ["  ::warning::x", "a ##[error]b"] {
            assert_eq!(github.guarded(text), format!("{stop}{text}\n{resume}"));
        }
    }

    /// Contract: the runner keeps 4096 UTF-16 units of the message of a workflow command, in its annotation and in its
    /// log, so a longer diagnostic gives its first lines as the message and its other lines after the command. The log
    /// then holds the whole text once. Catches a log that loses the end of a long diagnostic, a count of bytes or of
    /// characters in place of UTF-16 units, and a cut inside a line that fits. Oracle: `AddIssue` of actions/runner, and
    /// a note of 1,600 `𝔞`, which take two UTF-16 units each: one such note fits in 4,000 units, and two do not.
    #[test]
    fn a_long_diagnostic_gives_the_lines_past_the_limit_after_its_command() {
        let scratch = crate::scratch::Scratch::new("github-long").unwrap();
        let environment = environment(&scratch.join("summary.md"));
        let wide = "𝔞".repeat(1600);
        let diagnostic = Diagnostic::error("SR5003", "build failed").note(&wide).note(&wide);
        let mut stderr = String::new();
        report(&mut stderr, &mut Vec::new(), &diagnostic, Format::Human, environment);
        let (command, rest) = stderr.split_once('\n').unwrap();
        let (_, _, message) = parsed(command);
        assert_eq!(message, format!("error[SR5003]: build failed\n  = note: {wide}"));
        assert_eq!(rest, format!("  = note: {wide}\n"));
    }

    /// Contract: the GitHub output of a run with many diagnostics keeps a bounded buffer and drops nothing in
    /// silence. Each diagnostic is a workflow command, whose message the log shows. GitHub shows 10 annotations of each
    /// level for one step, so one notice counts the others. The table of diagnostics of the summary holds at most 16 KiB
    /// of rows, then one line that counts the others. Catches a diagnostic that the log loses, a count that misses one,
    /// and a summary that grows with the run. Oracle: the limits that GitHub documents, and 200 errors and 200 warnings,
    /// whose rows take more than 16 KiB, and whose text stays below the 64 KiB that human output holds.
    #[test]
    fn many_diagnostics_keep_a_bounded_summary_and_count_the_rest() {
        let scratch = crate::scratch::Scratch::new("github-bounded").unwrap();
        let path = scratch.join("summary.md");
        let environment = environment(&path);
        let mut stderr = String::new();
        for at in 0..200 {
            let error = Diagnostic::error("SR5003", format!("build failed · crate {at} had errors"));
            let warning = Diagnostic::warning("SR5005", format!("action {at} built another tree for its key"));
            for diagnostic in [error, warning] {
                report(&mut stderr, &mut Vec::new(), &diagnostic, Format::Human, environment);
            }
        }
        let github = environment.github.unwrap();
        assert_eq!(github.summary("build", 1), None);
        stderr.push_str(&github.notice());
        let level = |start: &str| stderr.lines().filter(|line| line.starts_with(start)).count();
        assert_eq!((level("::error::"), level("::warning::")), (200, 200));
        let notice = "::notice::GitHub shows 10 annotations of each level for one step. It shows no annotation for 190 \
                      errors and 190 warnings. The log holds each diagnostic.";
        assert_eq!((stderr.lines().count(), stderr.lines().last()), (401, Some(notice)));
        let summary = fs::read_to_string(&path).unwrap();
        let rows = summary
            .lines()
            .filter(|line| line.starts_with("| error |") || line.starts_with("| warning |"));
        let left = (summary.lines()).find_map(|line| {
            line.strip_prefix("This summary leaves out ")?
                .strip_suffix(" rows.")?
                .parse()
                .ok()
        });
        assert_eq!(Some(400), left.map(|left: usize| left + rows.count()));
        assert!(summary.len() < 16 * 1024 + 256, "{}", summary.len());
    }
}
