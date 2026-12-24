//! The lines of the report of an import: what each translated or unread key became, and why.

use super::table;
use super::table::{Disposition, Row};
use crate::{
    cli::surface::Legacy,
    diagnostic::Diagnostic,
    format::toml::{Document, Node, Value, quote},
};

/// The class of a line of the import report, in the order of the report.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Class {
    /// The item has no native home, subrosa does not take it yet, or a command of subrosa fails on it: the team acts on it before
    /// it migrates.
    Unsupported,
    /// The item stays outside the project: machine policy, a flag of each run, or a tool outside subrosa.
    Boundary,
    /// subrosa gives the item in its own way.
    Facility,
    /// The import is wrong: a bug of subrosa.
    Defect,
}

impl Class {
    /// The class of the lines of the code `code`. `None` for a code of no class, such as an error of the lock.
    pub(crate) fn of(code: &str) -> Option<Self> {
        match code {
            "SR1020" | "SR3002" | "SR3003" | "SR3014" | "SR5011" => Some(Self::Unsupported),
            "SR3006" | "SR3009" | "SR3010" | "SR3011" | "SR3012" | "SR3015" => Some(Self::Boundary),
            "SR3004" | "SR3008" | "SR4018" => Some(Self::Facility),
            "SR3005" => Some(Self::Defect),
            _ => None,
        }
    }
}

/// One line of the import report: its diagnostic, and the file and the key that it names,
/// by which the report orders it in its class.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Line {
    /// The file that the line names, as the report shows it, or the package of a question of build-time code.
    pub(crate) file: String,
    /// The key or the item of the file that the line names, or the question.
    pub(crate) key: String,
    pub(crate) diagnostic: Diagnostic,
}

impl crate::format::state::Persist for Line {
    fn encode(&self, e: &mut crate::format::state::Writer<'_, impl crate::digest::Sink>) {
        self.file.encode(e);
        self.key.encode(e);
        self.diagnostic.encode(e);
    }

    fn decode(d: &mut crate::format::state::Decoder<'_>) -> Option<Self> {
        Some(Self {
            file: String::decode(d)?,
            key: String::decode(d)?,
            diagnostic: Diagnostic::decode(d)?,
        })
    }
}

impl From<Diagnostic> for Line {
    /// A line that names no file and no key.
    fn from(diagnostic: Diagnostic) -> Self {
        Self {
            file: String::new(),
            key: String::new(),
            diagnostic,
        }
    }
}

/// The diagnostics of `lines` by class: unsupported, at a boundary, native facilities, then
/// defects. In a class, the lines go by file, then by key. A line of no class keeps its place after them.
pub(crate) fn ordered(mut lines: Vec<Line>) -> Vec<Diagnostic> {
    fn order(line: &Line) -> (bool, Option<Class>, &str, &str) {
        match Class::of(line.diagnostic.code) {
            Some(class) => (false, Some(class), &line.file, &line.key),
            None => (true, None, "", ""),
        }
    }
    lines.sort_by(|a, b| order(a).cmp(&order(b)));
    lines.into_iter().map(|line| line.diagnostic).collect()
}

/// The note of the line `line` of an item of `file` when the export writes over that file:
/// the export holds no form of the item, so the item leaves the project. rustup installs the
/// `default` profile with no `profile`. `None` for a line of a whole file, for an item that the import carries, and for
/// the `bench` of a library or a binary, which the export writes as `bench = false`.
pub(crate) fn left(file: &str, line: &Line) -> Option<String> {
    let item = line.key.trim_matches('`');
    let consequence = match item {
        "" | "lib.bench" | "bin.bench" => return None,
        "toolchain.profile" => "rustup installs the `default` profile for a Cargo tool",
        _ if matches!(line.diagnostic.code, "SR3002" | "SR3003") => "the item leaves the project",
        _ => return None,
    };
    Some(format!("the export of `{file}` holds no `{item}`, so {consequence}"))
}

/// Whether the line `export` of the export states a fact that a line of `report` of the import states for the same
/// item, so the report leaves it out: one fact gets one line. The line of the
/// resolver of Cargo states its feature unification, and the line of `bindeps` that the project sets it already.
pub(crate) fn restated(export: &Diagnostic, report: &[Line]) -> bool {
    use crate::view::cargo::export::{BINDEPS, UNIFIED};
    let row = match export.notes.first().map(String::as_str) {
        Some(UNIFIED) => table::manifest(&["workspace", "resolver"]),
        Some(BINDEPS) => table::config(&["unstable", "bindeps"]),
        _ => None,
    };
    let fact = row.map(|row| row.sr);
    fact.is_some_and(|fact| (report.iter()).any(|line| line.diagnostic.notes.first().is_some_and(|note| note == fact)))
}

/// One line of the report: `what` of `file` is not imported as written, for the reason `why`.
pub(super) fn line(code: &'static str, file: &str, what: String, why: &str) -> Line {
    let diagnostic =
        Diagnostic::warning(code, format!("{file}: {what} is not imported as written")).note(why.to_owned());
    Line {
        file: file.to_owned(),
        key: what,
        diagnostic,
    }
}

/// The SR3010 line of `what` of `file`, which the import writes in the legacy form `form` for `name`:
/// the way of subrosa and its gain, and the release that removes the form.
pub(super) fn legacy(form: &Legacy, file: &str, what: String, name: &str) -> Line {
    let mut line = line("SR3010", file, what, &form.way.replace("<name>", name));
    line.diagnostic = line.diagnostic.note(form.removal());
    line
}

/// The line of `what` of `file` from its row `row`: the code of its disposition, and its note. A SR3003
/// line also gives the step that the team does. A row of no line gives SR3002: the import meets a form of the item that
/// subrosa does not take.
pub(super) fn row_line(row: &Row, file: &str, what: String) -> Line {
    let mut line = line(row.disposition.code().unwrap_or("SR3002"), file, what, row.sr);
    if let Disposition::Later(step) = row.disposition {
        line.diagnostic = line.diagnostic.help(step);
    }
    line
}

/// The report lines of one configuration file of Cargo or rustup, each for the setting at a path of keys.
pub(super) struct Lines<'l> {
    /// The file, as the report shows it.
    pub(super) file: &'l str,
    /// Whether the file is in the root, so the import writes its project policy into `subrosa.toml`.
    pub(super) project: bool,
    /// Whether a source of higher precedence sets the setting at a path. Then the line of that source names it.
    pub(super) shadowed: &'l dyn Fn(&[&str]) -> bool,
    /// The words of the alias of a name, as Cargo takes it.
    pub(super) aliases: &'l dyn Fn(&str) -> Option<Vec<String>>,
    pub(super) report: &'l mut Vec<Line>,
}

impl Lines<'_> {
    /// Adds the line of the setting at `path`, unless a source of higher precedence sets it.
    pub(super) fn push(&mut self, code: &'static str, path: &[&str], why: &str) {
        if !(self.shadowed)(path) {
            let what = format!("`{}`", path.join("."));
            self.report.push(line(code, self.file, what, why));
        }
    }

    /// Adds SR3006 for the setting at `path`: it is machine policy, and `step` is the step of the machine, with its
    /// exact line.
    pub(super) fn machine(&mut self, path: &[&str], step: &str) {
        self.push(
            "SR3006",
            path,
            &format!("it is machine policy, which no project sets: {step}"),
        );
    }

    /// Adds the line of the setting at `path` from its row `row`. The line of a machine key holds its
    /// value `value`, as TOML. A machine key with no such value is SR3002.
    pub(super) fn row(&mut self, path: &[&str], row: &Row, value: Option<&str>) {
        match (row.disposition, value) {
            (Disposition::Machine, Some(value)) => self.machine(path, &row.line(path, value)),
            (Disposition::Machine, None) => self.push("SR3002", path, "Cargo reads no such value"),
            // The import writes the native home of such an item only from the configuration file of the root.
            (Disposition::Changed, _) if !self.project => {
                self.push(
                    "SR3002",
                    path,
                    "subrosa takes it only from the `.cargo/config.toml` of the root",
                );
            }
            _ if (self.shadowed)(path) => {}
            _ => self
                .report
                .push(row_line(row, self.file, format!("`{}`", path.join(".")))),
        }
    }

    /// Adds the line of the alias at `path` with its row `row` and the words `words`: SR3009 with
    /// the `sr` command that takes its place. A word with no form gives the line its code and its note. A value that is
    /// no string and no array of strings is SR3002.
    pub(super) fn alias(&mut self, path: &[&str], row: &Row, words: Option<Vec<String>>) {
        if (self.shadowed)(path) {
            return;
        }
        let what = format!("`{}`", path.join("."));
        let line = match words.map(|words| command(words, self.aliases)) {
            Some(Ok(command)) => line(
                row.disposition.code().unwrap_or("SR3002"),
                self.file,
                what,
                &row.line(path, &command),
            ),
            Some(Err((code, why, step))) => {
                let mut line = line(code, self.file, what, &why);
                if let Some(step) = step {
                    line.diagnostic = line.diagnostic.help(step);
                }
                line
            }
            None => line("SR3002", self.file, what, "Cargo reads no such value"),
        };
        self.report.push(line);
    }
}

/// The words of an alias of Cargo with the text `text`: it splits at white space.
pub(super) fn split(text: &str) -> Vec<String> {
    text.split_whitespace().map(str::to_owned).collect()
}

/// The words of an alias of Cargo with the value `value`: a string, or an array of strings. `None` for each other value.
pub(super) fn words(document: &Document<'_>, value: &Value<'_>) -> Option<Vec<String>> {
    match value {
        Value::String(text) => Some(split(text)),
        Value::Array(array) => (document.items(array))
            .map(|node| match &node.value {
                Value::String(word) => Some(word.to_string()),
                _ => None,
            })
            .collect(),
        _ => None,
    }
}

/// The `sr` command of an alias of Cargo with the words `words`. A first word that names an alias
/// of `aliases` or of Cargo takes its words, once for each alias. The first word then takes the command of its row, and
/// each later word the row of its flag for that command: a kept spelling stays, and a form of subrosa takes its place. A word
/// that only sets the output of Cargo goes ([`table::OUTPUT`]). The words after a kept `--` stay as they are. Else the code, the note, and the step of the team of the first word with
/// no form: SR3002, or SR3003 for a command that subrosa does not give yet. A cycle of aliases is SR3002.
fn command(
    mut words: Vec<String>,
    aliases: &dyn Fn(&str) -> Option<Vec<String>>,
) -> Result<String, (&'static str, String, Option<&'static str>)> {
    let mut taken: Vec<String> = Vec::new();
    let row = loop {
        let Some(first) = words.first() else {
            return Err(("SR3002", "it names no command".to_owned(), None));
        };
        if let Some(row) = table::command(first) {
            break row;
        }
        let short =
            (table::SHORT.iter()).find_map(|(name, command)| (name == first).then(|| vec![(*command).to_owned()]));
        let Some(expanded) = aliases(first).or(short) else {
            return Err(("SR3002", format!("`{first}`: subrosa has no command for it"), None));
        };
        let cycle = taken.contains(first);
        taken.push(first.clone());
        if cycle {
            let chain: Vec<String> = taken.iter().map(|name| format!("`{name}`")).collect();
            return Err((
                "SR3002",
                format!("the aliases form a cycle: {}", chain.join(", ")),
                None,
            ));
        }
        words.splice(..1, expanded);
    };
    let unsupported = |word: &str, row: &Row| match row.disposition {
        Disposition::Later(step) => ("SR3003", format!("`{word}`: {}", row.sr), Some(step)),
        _ => ("SR3002", format!("`{word}`: {}", row.sr), None),
    };
    let cargo = &words[0];
    let mut sr = match row.disposition {
        Disposition::Lowered | Disposition::Facility => vec![row.sr.to_owned()],
        _ => return Err(unsupported(cargo, row)),
    };
    let mut rest = words[1..].iter();
    while let Some(word) = rest.next() {
        if !word.starts_with('-') {
            sr.push(word.clone());
            continue;
        }
        let name = word.split('=').next().unwrap_or(word);
        if table::OUTPUT.contains(&name) {
            // `--color <when>` takes its value with it.
            if word == "--color" {
                rest.next();
            }
            continue;
        }
        let Some(row) = table::flag(cargo, name) else {
            return Err((
                "SR3002",
                format!("`{word}`: the import has no form of subrosa for it"),
                None,
            ));
        };
        match row.disposition {
            Disposition::Lowered if word == "--" => {
                sr.extend([word].into_iter().chain(rest).cloned());
                break;
            }
            Disposition::Lowered => sr.push(word.clone()),
            Disposition::Invocation => sr.push(row.sr.to_owned()),
            _ if word == "--" => return Err(unsupported(rest.next().unwrap_or(word), row)),
            _ => return Err(unsupported(word, row)),
        }
    }
    Ok(format!("{} {}", crate::PROGRAM, sr.join(" ")))
}

/// The value of a key of the configuration of Cargo as text: a string, a boolean, a number, or the words of an array of
/// strings, as Cargo reads a program and its arguments. `None` for each other value.
fn text_of(document: &Document<'_>, value: &Value<'_>) -> Option<String> {
    match value {
        Value::String(text) => Some(text.to_string()),
        Value::Boolean(flag) => Some(flag.to_string()),
        Value::Integer(number) => Some(number.to_string()),
        Value::Array(array) => {
            let words: Vec<&str> = (document.items(array))
                .filter_map(|node| match &node.value {
                    Value::String(word) => Some(&**word),
                    _ => None,
                })
                .collect();
            Some(words.join(" "))
        }
        _ => None,
    }
}

/// Adds the line of the setting at `path` of `document` with the value `node`: from its row, and from the
/// row of each key of a table that holds the keys of longer rows. A key of no row is SR3002.
pub(super) fn setting(document: &Document<'_>, path: &[&str], node: &Node<'_>, lines: &mut Lines<'_>) {
    match (&node.value, table::config(path)) {
        (Value::Table(keys), None) if table::below(path) => {
            for (key, node) in document.entries(keys) {
                setting(document, &[path, &[&*key.name]].concat(), node, lines);
            }
        }
        (value, Some(row)) => lines.row(
            path,
            row,
            text_of(document, value).map(|value| quote(&value)).as_deref(),
        ),
        (_, None) => lines.push("SR3002", path, "Cargo has no such key"),
    }
}
