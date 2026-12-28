//! The import of the configuration of Nextest: the profile `default` of
//! `.config/nextest.toml` gives the root `[test]`, its overrides and test groups give groups,
//! and each key that `[test]` does not keep exactly gives a line. The reference is cargo-nextest 0.9.150: nextest-runner
//! 0.127.0 (`default-config.toml`, `src/config/`), nextest-filtering 0.23.0, and humantime 2.4.0.

use std::fmt::Write as _;

use super::{Line, glob, line};
use crate::{
    diagnostic::and,
    format::{
        response::quote_shell,
        toml::{self, Document, Node, Value, quote},
    },
    project::{CrateKind, Selector},
};

/// The file, from the root.
pub(super) const FILE: &str = ".config/nextest.toml";
/// The most selectors that one filter gives.
const MOST: usize = 64;
/// The keys of the profile `default` of Nextest that a profile of the file changes (`default-config.toml`). A key of
/// `junit` counts only where the file sets it, so it is not here.
const DEFAULTS: &str = "retries = 0\nflaky-result = \"pass\"\ntest-threads = \"num-cpus\"\nthreads-required = 1\n\
                        run-extra-args = []\nstatus-level = \"pass\"\nfinal-status-level = \"flaky\"\n\
                        failure-output = \"immediate\"\nsuccess-output = \"never\"\nfail-fast = true\n\
                        slow-timeout = { period = \"60s\", on-timeout = \"fail\" }\nleak-timeout = \"200ms\"\n\
                        global-timeout = \"30y\"\ndefault-filter = \"all()\"\n";
/// Each default of Nextest that differs from `sr test`, with what the team does when the profile `default` leaves it
/// unset.
const UNSET: [(&str, &str); 2] = [
    (
        "fail-fast",
        "nextest stops at the first failure: run `sr test --fail-fast`",
    ),
    (
        "slow-timeout",
        "nextest warns of each test that runs for 60 s: set `slow = 60` in `[test]`",
    ),
];
/// What subrosa does in place of the keys of the output of Nextest.
const OUTPUT: &str = "subrosa prints a line for each test, and the output of each failed test";
/// What subrosa does in place of a key with no native home.
const NO_HOME: &str = "subrosa has no such setting";
/// What subrosa does in place of a backoff of retries.
const AT_ONCE: &str = "subrosa runs a failed test again at once";
/// What subrosa does in place of `leak-timeout`.
const LEAK: &str = "SR5039 names a process that a test leaves running 100 ms after it ends";
/// What subrosa does in place of `leak-timeout.result = "fail"`.
const LEAK_FAIL: &str = "SR5039 warns, and the test keeps its outcome";
/// What subrosa does in place of `flaky-result = "fail"` with retries.
const FLAKY_FAIL: &str = "a test that fails once fails the run, as under Nextest, and the report names no flaky test";
/// What subrosa does in place of `junit.store-failure-output = false`.
const FAILURE_OUTPUT: &str = "the report of subrosa holds the output of each failed test";
/// What subrosa does in place of another value of a key of `junit`.
const REPORT: &str = "the report of subrosa has another form";
/// What subrosa does in place of a value of `junit.report-skipped` other than `"ignored"`.
const SKIPPED: &str = "the report of subrosa holds `<skipped/>` for each ignored case";
/// What subrosa does in place of a value of `slow-timeout` with no timeout, when a later group or `[test]` sets one.
const LATER: &str = "the test takes the `timeout` of a later group or of `[test]`";

/// A Cargo target of the workspace, as `binary()` and `binary_id()` take it.
#[derive(Debug)]
pub(super) struct Target {
    pub(super) package: String,
    pub(super) kind: CrateKind,
    /// Its name in Cargo, which is the name of its binary in Nextest. A library has its crate name, with `_`.
    pub(super) cargo: String,
    /// Its native crate name.
    pub(super) native: String,
}

/// A value of the file, which owns its text.
#[derive(Clone, Debug, PartialEq)]
enum Val {
    Str(String),
    Int(i64),
    Bool(bool),
    List(Vec<Val>),
    Table(Vec<(String, Val)>),
    /// A float or a date.
    Other,
}

impl Val {
    fn root(document: &Document<'_>) -> Self {
        Self::Table(Self::entries_of(document, document.root()))
    }

    fn entries_of(document: &Document<'_>, table: &toml::Table<'_>) -> Vec<(String, Self)> {
        (document.entries(table))
            .map(|(key, node)| (key.name.to_string(), Self::of(document, node)))
            .collect()
    }

    fn of(document: &Document<'_>, node: &Node<'_>) -> Self {
        match &node.value {
            Value::String(text) => Self::Str(text.to_string()),
            Value::Integer(value) => Self::Int(*value),
            Value::Boolean(value) => Self::Bool(*value),
            Value::Array(array) => Self::List(document.items(array).map(|item| Self::of(document, item)).collect()),
            Value::Table(table) => Self::Table(Self::entries_of(document, table)),
            Value::Float(_) | Value::Datetime(_) => Self::Other,
        }
    }

    /// The value of `key` of a table.
    fn get(&self, key: &str) -> Option<&Self> {
        self.entries()
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value)
    }

    /// The entries of a table, in source order. None for another value.
    fn entries(&self) -> &[(String, Self)] {
        match self {
            Self::Table(entries) => entries,
            _ => &[],
        }
    }

    fn str(&self) -> Option<&str> {
        match self {
            Self::Str(text) => Some(text),
            _ => None,
        }
    }
}

/// Why Nextest refuses the file.
type Refused = String;

/// The keys of `[test]` or of one group that a part of the file gives.
#[derive(Default)]
struct Keys {
    threads: Option<u32>,
    /// `cores`: a count, or `None` inside for `"all"`.
    cores: Option<Option<u32>>,
    timeout: Option<u32>,
    slow: Option<u32>,
    retries: Option<u32>,
    /// `select`, of `[test]` alone.
    select: Option<String>,
}

impl Keys {
    /// Its lines, in the order of the keys of a group.
    fn text(&self) -> String {
        let mut text = String::new();
        let cores = self
            .cores
            .map(|cores| cores.map_or_else(|| quote("all"), |cores| cores.to_string()));
        for (name, value) in [
            ("threads", self.threads.map(|threads| threads.to_string())),
            ("cores", cores),
            ("timeout", self.timeout.map(|seconds| seconds.to_string())),
            ("slow", self.slow.map(|seconds| seconds.to_string())),
            ("retries", self.retries.map(|count| count.to_string())),
            (
                "select",
                (self.select.as_ref()).map(|words| toml::string_array(words.split(' '))),
            ),
        ] {
            if let Some(value) = value {
                writeln!(text, "{name} = {value}").unwrap_or_default();
            }
        }
        text
    }
}

/// The lines of the file.
struct Report(Vec<Line>);

impl Report {
    /// Adds the line of the key at `path` of the file.
    fn push(&mut self, code: &'static str, path: &str, why: &str) {
        self.0.push(line(code, FILE, format!("`{path}`"), why));
    }
}

/// The text of the root `[test]` that `bytes`, the file, gives, and the line of each key that it does not keep exactly.
/// The text is empty when no key gives one. `targets` are the Cargo targets of the workspace. A file that does not read
/// as TOML, or a value that Nextest refuses, is one SR3003 line, and nothing of the file is written.
pub(super) fn convert(bytes: &[u8], targets: &[Target]) -> (String, Vec<Line>) {
    let mut report = Report(Vec::new());
    let converted = (toml::parse(bytes).map_err(|error| error.to_string()))
        .and_then(|document| converted(&Val::root(&document), targets, &mut report));
    match converted {
        Ok(text) => (text, report.0),
        Err(why) => {
            let why = format!("nextest refuses the file, so the import writes none of it: {why}");
            (String::new(), vec![line("SR3003", FILE, "each key".to_owned(), &why)])
        }
    }
}

/// The `[test]` text of `file`, with its lines in `report`.
fn converted(file: &Val, targets: &[Target], report: &mut Report) -> Result<String, Refused> {
    let mut store = "target/nextest".to_owned();
    let mut test_groups: Vec<(String, Option<u32>)> = Vec::new();
    for (name, value) in file.entries() {
        match &**name {
            "nextest-version" => report.push(
                "SR3008",
                name,
                "subrosa needs no release of Nextest, and keeps its results in its store",
            ),
            "store" => {
                for (key, value) in value.entries() {
                    let path = format!("store.{key}");
                    match (&**key, value) {
                        ("dir", Val::Str(dir)) => {
                            store.clone_from(dir);
                            report.push("SR3008", &path, "subrosa keeps its results in its store");
                        }
                        _ => report.push("SR3002", &path, NO_HOME),
                    }
                }
            }
            "test-groups" => {
                for (group, value) in value.entries() {
                    let threads = match value.get("max-threads") {
                        Some(Val::Int(threads)) => Some(count(*threads, "max-threads", 1)?),
                        Some(Val::Str(text)) if text == "num-cpus" => None,
                        _ => return Err(format!("the test group `{group}` needs a count of `max-threads`")),
                    };
                    test_groups.push((group.clone(), threads));
                }
            }
            "profile" => {}
            _ => report.push("SR3002", name, NO_HOME),
        }
    }
    let profiles = file.get("profile").map_or(&[][..], Val::entries);
    let own = |name: &str| {
        (profiles.iter())
            .find(|(profile, _)| profile == name)
            .map(|(_, value)| value)
    };
    let empty = Val::Table(Vec::new());
    let default = own("default").unwrap_or(&empty);
    if default.get("inherits").is_some() {
        return Err("the profile `default` inherits no profile".to_owned());
    }
    let (mut root, flaky) = profile_default(default, (store.as_str(), targets), report)?;
    let unset: Vec<&str> = (UNSET.iter())
        .filter(|(key, _)| default.get(key).is_none())
        .map(|(_, why)| *why)
        .collect();
    if let Some((first, rest)) = unset.split_first() {
        report.push("SR3009", "profile.default", first);
        if let Some(line) = report.0.last_mut() {
            line.diagnostic.notes.extend(rest.iter().map(|why| (*why).to_owned()));
        }
    }
    let (threads, cores) = (root.threads.take(), root.cores.take());
    let (of_threads, of_entries) = overrides(
        default,
        (store.as_str(), targets),
        &test_groups,
        (flaky, root.timeout.is_some()),
        report,
    )?;
    // A case of a group of `threads` takes no place of another group, and a case of `cores = <k>` takes one place. In
    // Nextest, both count against `test-threads`. So only the thread bound of `sr test` gives it then.
    let wide = |cores: Option<Option<u32>>| cores.is_some_and(|cores| cores != Some(1));
    let apart = !of_threads.is_empty() || wide(cores) || of_entries.iter().any(|(.., keys)| wide(keys.cores));
    let threads = match threads {
        Some(count) if apart => {
            let why = format!(
                "a group of `threads` counts no case of an earlier group, and counts a case of `threads-required` once: \
                 run `sr test -- --test-threads={count}`"
            );
            report.push("SR3003", "profile.default.test-threads", &why);
            None
        }
        threads => threads,
    };
    // The groups of the test groups, `test-threads`, the overrides, then `threads-required`, which comes last because
    // the `threads-required` of an override comes before it in Nextest. A name that an earlier group holds takes the
    // next free name.
    let each = || vec!["test:*".to_owned()];
    let mut wanted = of_threads;
    wanted.extend(threads.map(|threads| {
        let keys = Keys {
            threads: Some(threads),
            ..Keys::default()
        };
        ("test-threads".to_owned(), each(), keys)
    }));
    wanted.extend(of_entries);
    wanted.extend(cores.map(|cores| {
        let keys = Keys {
            cores: Some(cores),
            ..Keys::default()
        };
        ("threads-required".to_owned(), each(), keys)
    }));
    let mut groups: Vec<(String, Vec<String>, Keys)> = Vec::new();
    for (name, tests, keys) in wanted {
        let name = crate::project::free_name(&name, groups.iter().map(|(known, ..)| known.as_str()));
        groups.push((name, tests, keys));
    }
    let mut text = String::new();
    let root = root.text();
    if !root.is_empty() {
        write!(text, "\n[test]\n{root}").unwrap_or_default();
    }
    for (name, tests, keys) in &groups {
        let (name, tests, keys) = (toml::key(name), toml::string_array(tests), keys.text());
        write!(text, "\n[test.groups.{name}]\ntests = {tests}\n{keys}").unwrap_or_default();
    }
    // Each other profile is one line: the `sr test` that gives it, or the keys that no flag of `sr test` gives.
    let defaults = toml::parse(DEFAULTS.as_bytes()).map_err(|error| error.to_string())?;
    let defaults = Val::root(&defaults);
    let base = resolved(&[default, &defaults]);
    for (name, value) in profiles.iter().filter(|(name, _)| name != "default") {
        let mut chain = vec![value];
        while let Some(parent) = chain[chain.len() - 1].get("inherits") {
            let parent = parent.str().ok_or("`inherits` must name a profile")?;
            if parent == "default" {
                break;
            }
            let found =
                own(parent).ok_or_else(|| format!("the profile `{name}` inherits `{parent}`, which is no profile"))?;
            if chain.len() > profiles.len() {
                return Err(format!("the profile `{name}` inherits itself"));
            }
            chain.push(found);
        }
        let own_overrides = chain.iter().any(|part| part.get("overrides").is_some());
        chain.extend([default, &defaults]);
        let keys = resolved(&chain);
        profile_line(name, &keys, &base, (store.as_str(), targets), own_overrides, report);
    }
    Ok(text)
}

/// The value of each key of the profile whose chain is `chain`, the profile first: that of the first part that sets it.
/// A key of `junit` is `junit.<key>`. Neither `inherits` nor `overrides` counts.
fn resolved(chain: &[&Val]) -> Vec<(String, Val)> {
    let mut keys: Vec<(String, Val)> = Vec::new();
    for part in chain {
        for (name, value) in part.entries() {
            let flat: Vec<(String, &Val)> = match &**name {
                "inherits" | "overrides" => continue,
                "junit" => (value.entries().iter())
                    .map(|(key, value)| (format!("junit.{key}"), value))
                    .collect(),
                _ => vec![(name.clone(), value)],
            };
            for (key, value) in flat {
                if !keys.iter().any(|(known, _)| *known == key) {
                    keys.push((key, value.clone()));
                }
            }
        }
    }
    keys
}

/// The line of the profile `name` with its keys `keys`, against the keys `base` of the profile `default`: SR3009 with
/// the `sr test` that gives it, when each key that it changes has a flag, else SR3003 with each key that has none.
/// `overridden` says whether it has overrides of its own.
fn profile_line(
    name: &str,
    keys: &[(String, Val)],
    base: &[(String, Val)],
    (store, targets): (&str, &[Target]),
    overridden: bool,
    report: &mut Report,
) {
    let value = |key: &str| keys.iter().find(|(known, _)| known == key).map(|(_, value)| value);
    let (mut words, mut args, mut missing, mut because) = (Vec::new(), Vec::new(), Vec::new(), None);
    if value("fail-fast").and_then(fail_fast) == Some(true) {
        words.push("--fail-fast".to_owned());
    }
    if value("success-output")
        .and_then(Val::str)
        .is_some_and(|output| output != "never")
    {
        words.push("--no-capture".to_owned());
    }
    let report_path = value("junit.path");
    if let Some(Ok(Some(flag))) = report_path.map(|path| junit("path", path, (store, name))) {
        words.push(flag);
    }
    // `[test] select` holds the filter of the profile `default`, and words replace it.
    let filter = value("default-filter")
        .filter(|filter| !(base.iter()).any(|(key, old)| key == "default-filter" && old == *filter))
        .and_then(Val::str)
        .map(|filter| one(filter, targets));
    if let Some(Ok(selector)) = &filter {
        words.extend(selector.split(' ').map(quote_shell));
    }
    if let Some(Val::List(extra)) = value("run-extra-args") {
        args.extend(extra.iter().filter_map(Val::str).map(quote_shell));
    }
    if let Some(Val::Int(threads)) = value("test-threads")
        && *threads > 0
    {
        args.push(format!("--test-threads={threads}"));
    }
    for (key, value) in keys {
        // A key of `junit` that the file sets gives the form of the report of the profile, whatever the profile
        // `default` holds.
        let flagged = if let Some(junit_key) = key.strip_prefix("junit.") {
            report_path.is_none() || junit(junit_key, value, (store, name)).is_ok()
        } else if base.iter().any(|(known, old)| known == key && old == value) {
            continue;
        } else {
            match (&**key, value) {
                ("fail-fast", value) => fail_fast(value).is_some(),
                ("success-output" | "failure-output" | "status-level" | "final-status-level", _) => true,
                ("leak-timeout", value) => value.get("result").and_then(Val::str) != Some("fail"),
                ("run-extra-args", Val::List(_)) => true,
                ("test-threads", Val::Int(threads)) => *threads > 0,
                ("test-threads", Val::Str(_)) => true,
                ("default-filter", _) => match &filter {
                    Some(Err(why)) => {
                        because = Some(why.clone());
                        false
                    }
                    _ => true,
                },
                _ => false,
            }
        };
        if !flagged {
            missing.push(format!("`{key}`"));
        }
    }
    if overridden {
        missing.push("`overrides`".to_owned());
    }
    let path = format!("profile.{name}");
    if missing.is_empty() {
        let mut command = ["sr test".to_owned()]
            .into_iter()
            .chain(words)
            .collect::<Vec<_>>()
            .join(" ");
        if !args.is_empty() {
            write!(command, " -- {}", args.join(" ")).unwrap_or_default();
        }
        report.push(
            "SR3009",
            &path,
            &format!("the profile `{name}` of nextest is `{command}`"),
        );
    } else {
        let mut why = format!("`sr test` has no flag for its {}", and(&missing));
        if let Some(because) = because {
            write!(why, ": the filter {because}").unwrap_or_default();
        }
        report.push("SR3003", &path, &why);
    }
}

/// Whether the value of `fail-fast` stops at the first failure: `Some(true)` for `--fail-fast`, `Some(false)` for a run
/// of each test, and `None` for a form that `sr test` has not.
fn fail_fast(value: &Val) -> Option<bool> {
    match value {
        Val::Bool(stops) => Some(*stops),
        Val::Table(_) => {
            let waits = value
                .get("terminate")
                .and_then(Val::str)
                .is_none_or(|terminate| terminate == "wait");
            match value.get("max-fail") {
                Some(Val::Str(all)) if all == "all" => Some(false),
                Some(Val::Int(1)) | None if waits => Some(true),
                _ => None,
            }
        }
        _ => None,
    }
}

/// The one selector of the filter `filter`, as the words of `sr test` take it, or the reason that it has none.
fn one(filter: &str, targets: &[Target]) -> Result<String, String> {
    let selectors = selectors(filter, targets)?;
    match &selectors[..] {
        [selector] => Ok(selector.clone()),
        [] => Err("takes no test".to_owned()),
        more => Err(format!(
            "gives {} selectors, and the words of `sr test` are one",
            more.len()
        )),
    }
}

/// The root keys of the profile `default`, and whether its `flaky-result` is `"fail"`. Each other key gives its line.
fn profile_default(default: &Val, context: (&str, &[Target]), report: &mut Report) -> Result<(Keys, bool), Refused> {
    let mut keys = Keys::default();
    let flaky = default
        .get("flaky-result")
        .map(flaky_fails)
        .transpose()?
        .unwrap_or(false);
    for (name, value) in default.entries() {
        let path = format!("profile.default.{name}");
        match &**name {
            "retries" => keys.retries = retries(value, &path, flaky, report)?.filter(|&count| count > 0),
            "slow-timeout" => {
                let (slow, timeout, passes) = slow_timeout(value, &path, report)?;
                (keys.slow, keys.timeout) = (slow, timeout);
                if passes == Some(true) {
                    report.push("SR3003", &format!("{path}.on-timeout"), "the test runs to its end");
                }
            }
            "test-threads" => match value {
                Val::Int(threads) if *threads < 0 => report.push("SR3003", &path, "the count rests on the host"),
                Val::Int(threads) => keys.threads = Some(count(*threads, "test-threads", 1)?),
                Val::Str(text) if text == "num-cpus" => {}
                _ => return Err("`test-threads` must be a count or `\"num-cpus\"`".to_owned()),
            },
            // One core is the default of each case.
            "threads-required" => keys.cores = Some(cores(value)?).filter(|&cores| cores != Some(1)),
            "flaky-result" | "overrides" => {}
            "default-filter" if let Some(Ok(words)) = value.str().map(|filter| one(filter, context.1)) => {
                keys.select = Some(words).filter(|words| words != "test:*");
            }
            _ => other(name, value, &path, context, report)?,
        }
    }
    Ok((keys, flaky))
}

/// Whether the value of `flaky-result` fails a flaky test.
fn flaky_fails(value: &Val) -> Result<bool, Refused> {
    match value.str() {
        Some("fail") => Ok(true),
        Some("pass") => Ok(false),
        _ => Err("`flaky-result` must be `\"fail\"` or `\"pass\"`".to_owned()),
    }
}

/// What the key `junit.<key>` of the profile `profile` with the value `value` gives `sr test`, with `store`, the
/// `store.dir` of the file: the flag of `path`, none for a value of the report of subrosa, else why the report of
/// subrosa differs.
fn junit(key: &str, value: &Val, (store, profile): (&str, &str)) -> Result<Option<String>, &'static str> {
    match (key, value) {
        ("path", Val::Str(file)) => Ok(Some(format!(
            "--junit {}",
            quote_shell(&format!("{store}/{profile}/{file}"))
        ))),
        ("store-failure-output", Val::Bool(false)) => Err(FAILURE_OUTPUT),
        ("store-failure-output", Val::Bool(true)) | ("store-success-output", Val::Bool(false)) => Ok(None),
        ("flaky-fail-status", Val::Str(status)) if status == "failure" => Ok(None),
        ("report-skipped", Val::Str(skipped)) if skipped == "ignored" => Ok(None),
        ("report-skipped", _) => Err(SKIPPED),
        _ => Err(REPORT),
    }
}

/// The line of the key `name` of the profile `default` or of an override with the value `value`, at `path`: each key
/// that gives no key of `[test]`. `context` holds the `store.dir` of the file and
/// the Cargo targets of the workspace.
fn other(name: &str, value: &Val, path: &str, context: (&str, &[Target]), report: &mut Report) -> Result<(), Refused> {
    let (store, targets) = context;
    match name {
        "fail-fast" => match fail_fast(value) {
            Some(true) => report.push("SR3009", path, "run `sr test --fail-fast`"),
            Some(false) => {}
            None => match value.get("max-fail") {
                Some(Val::Int(most)) if *most > 1 => {
                    report.push("SR3003", path, "`--fail-fast` stops after the first failure")
                }
                _ if matches!(value, Val::Table(_)) => {
                    report.push("SR3003", path, "`--fail-fast` lets each running test end")
                }
                _ => return Err("`fail-fast` must be a boolean or a table".to_owned()),
            },
        },
        "success-output" if value.str() == Some("never") => {}
        "success-output" => report.push("SR3009", path, "run `sr test --no-capture`"),
        "failure-output" | "status-level" | "final-status-level" => report.push("SR3008", path, OUTPUT),
        "leak-timeout" if value.get("result").and_then(Val::str) == Some("fail") => {
            report.push("SR3003", path, LEAK_FAIL)
        }
        "leak-timeout" => report.push("SR3008", path, LEAK),
        "run-extra-args" => {
            let args: Vec<String> = match value {
                Val::List(args) => args.iter().filter_map(Val::str).map(quote_shell).collect(),
                _ => return Err("`run-extra-args` must be an array of strings".to_owned()),
            };
            if !args.is_empty() {
                report.push("SR3009", path, &format!("run `sr test -- {}`", args.join(" ")));
            }
        }
        "default-filter" => match value.str().map(|filter| one(filter, targets)) {
            Some(Ok(selector)) if selector == "test:*" => {}
            Some(Ok(selector)) => {
                let words: Vec<String> = selector.split(' ').map(quote_shell).collect();
                report.push("SR3009", path, &format!("run `sr test {}`", words.join(" ")));
            }
            Some(Err(why)) => report.push("SR3003", path, &format!("the filter {why}")),
            None => return Err("`default-filter` must be a string".to_owned()),
        },
        "junit" => {
            for (key, value) in value.entries() {
                let path = format!("{path}.{key}");
                match junit(key, value, (store, "default")) {
                    Ok(Some(flag)) => report.push("SR3009", &path, &format!("run `sr test {flag}`")),
                    Ok(None) => {}
                    Err(why) => report.push("SR3003", &path, why),
                }
            }
        }
        "scripts" => report.push(
            "SR3002",
            path,
            "check each setup script and its callers. For a workspace binary, set `fixtures = [\"NAME=PACKAGE/BIN\"]` \
             in the root `[test.groups.NAME]` with `tests` selectors for each consuming test binary",
        ),
        "global-timeout" | "archive" | "bench" => report.push("SR3002", path, NO_HOME),
        "priority" => report.push("SR3008", path, "subrosa orders the tests by their recorded runs"),
        "platform" => report.push("SR3003", path, "the group applies on each platform"),
        _ => report.push("SR3002", path, "nextest reads no such key"),
    }
    Ok(())
}

/// The count of `retries` at `path`, a count or a table with `count`. A key of the table that delays a retry gives
/// its line. `flaky` says that a flaky test fails, so the first failure fails it: a count above 0 gives 0 and a line.
fn retries(value: &Val, path: &str, flaky: bool, report: &mut Report) -> Result<Option<u32>, Refused> {
    let retries = match value {
        Val::Int(retries) => count(*retries, "retries", 0)?,
        Val::Table(entries) => {
            for (key, _) in entries.iter().filter(|(key, _)| key != "count") {
                report.push("SR3003", &format!("{path}.{key}"), AT_ONCE);
            }
            match value.get("count") {
                Some(Val::Int(retries)) => count(*retries, "retries.count", 0)?,
                _ => return Err("`retries` needs a `count`".to_owned()),
            }
        }
        _ => return Err("`retries` must be a count or a table".to_owned()),
    };
    if flaky && retries > 0 {
        report.push("SR3003", path, FLAKY_FAIL);
        return Ok(Some(0));
    }
    Ok(Some(retries))
}

/// The `slow` and `timeout` of a value of `slow-timeout`, and what Nextest does at a timeout that the value does not
/// give: `Some(false)` with no `terminate-after`, because Nextest never stops the test, and `Some(true)` for
/// `on-timeout = "pass"`, because Nextest stops it and passes it.
type SlowTimeout = (Option<u32>, Option<u32>, Option<bool>);

/// The [`SlowTimeout`] of the value `value` of `slow-timeout` at `path`.
fn slow_timeout(value: &Val, path: &str, report: &mut Report) -> Result<SlowTimeout, Refused> {
    let (period, after, pass) = match value {
        Val::Str(period) => (period.as_str(), None, false),
        Val::Table(entries) => {
            let period = value
                .get("period")
                .and_then(Val::str)
                .ok_or("`slow-timeout` needs a `period`")?;
            let after = match value.get("terminate-after") {
                Some(Val::Int(after)) => Some(u128::from(count(*after, "terminate-after", 1)?)),
                Some(_) => return Err("`terminate-after` must be a count".to_owned()),
                None => None,
            };
            let pass = match value.get("on-timeout").map(Val::str) {
                None | Some(Some("fail")) => false,
                Some(Some("pass")) => true,
                Some(_) => return Err("`on-timeout` must be `\"fail\"` or `\"pass\"`".to_owned()),
            };
            if entries.iter().any(|(key, _)| key == "grace-period") {
                report.push(
                    "SR3003",
                    &format!("{path}.grace-period"),
                    "subrosa stops the process at once",
                );
            }
            (period, after, pass)
        }
        _ => return Err("`slow-timeout` must be a duration or a table".to_owned()),
    };
    let nanos = duration(period).map_err(|why| format!("the duration `{period}`: {why}"))?;
    let slow = seconds(nanos, period, path, report);
    Ok(match (after, pass) {
        (Some(after), false) => (slow, seconds(nanos.saturating_mul(after), period, path, report), None),
        (Some(_), true) => (slow, None, Some(true)),
        (None, _) => (slow, None, Some(false)),
    })
}

/// The whole seconds of `nanos`, the duration `text` at `path`, rounded up. A duration that is not whole seconds, or
/// that a key of `[test]` cannot hold, gives its line.
fn seconds(nanos: u128, text: &str, path: &str, report: &mut Report) -> Option<u32> {
    const NANOS: u128 = 1_000_000_000;
    let whole = nanos.div_ceil(NANOS);
    let seconds = u32::try_from(whole).ok().filter(|&seconds| seconds > 0);
    match seconds {
        None => report.push(
            "SR3003",
            path,
            &format!(
                "`[test]` holds whole seconds from 1 to {}, and `{text}` is not",
                u32::MAX
            ),
        ),
        Some(seconds) if !nanos.is_multiple_of(NANOS) => report.push(
            "SR3003",
            path,
            &format!("subrosa counts whole seconds, so `{text}` is {seconds} s"),
        ),
        Some(_) => {}
    }
    seconds
}

/// The nanoseconds of the duration `text`, as humantime 2.4.0 reads it: spans of a number, with an optional fraction,
/// then a unit of `src/duration.rs`. White space between spans is free, and so are spans with none between them.
fn duration(text: &str) -> Result<u128, String> {
    const UNITS: [(&[&str], u128); 10] = [
        (&["nanos", "nsec", "ns"], 1),
        (&["usec", "us", "µs"], 1_000),
        (&["millis", "msec", "ms"], 1_000_000),
        (&["seconds", "second", "secs", "sec", "s"], 1_000_000_000),
        (&["minutes", "minute", "min", "mins", "m"], 60_000_000_000),
        (&["hours", "hour", "hr", "hrs", "h"], 3_600_000_000_000),
        (&["days", "day", "d"], 86_400_000_000_000),
        (&["weeks", "week", "wk", "wks", "w"], 604_800_000_000_000),
        (&["months", "month", "M"], 2_630_016_000_000_000),
        (&["years", "year", "yr", "yrs", "y"], 31_557_600_000_000_000),
    ];
    let mut chars = text.chars().filter(|c| !c.is_whitespace()).peekable();
    if chars.peek().is_none() {
        return Err("it is empty".to_owned());
    }
    let mut total: u128 = 0;
    while chars.peek().is_some() {
        let (mut whole, mut fraction, mut scale) = (0u128, 0u128, 1u128);
        let mut digits = 0;
        while let Some(digit) = chars.peek().and_then(|c| c.to_digit(10)) {
            whole = whole
                .checked_mul(10)
                .and_then(|n| n.checked_add(digit.into()))
                .ok_or("it is too long")?;
            digits += 1;
            chars.next();
        }
        if digits == 0 {
            return Err("a number must start each span".to_owned());
        }
        if chars.next_if_eq(&'.').is_some() {
            while let Some(digit) = chars.peek().and_then(|c| c.to_digit(10)) {
                fraction = fraction
                    .checked_mul(10)
                    .and_then(|n| n.checked_add(digit.into()))
                    .ok_or("it is too long")?;
                scale = scale.checked_mul(10).ok_or("it is too long")?;
                chars.next();
            }
            if scale == 1 {
                return Err("a fraction needs a digit".to_owned());
            }
        }
        let mut unit = String::new();
        while let Some(c) = chars.next_if(|c| c.is_ascii_alphabetic() || *c == 'µ') {
            unit.push(c);
        }
        let nanos = (UNITS.iter())
            .find(|(names, _)| names.contains(&unit.as_str()))
            .map(|(_, nanos)| *nanos)
            .ok_or_else(|| match unit.is_empty() {
                true => "each number needs a unit, such as `s` or `ms`".to_owned(),
                false => format!("`{unit}` is no unit"),
            })?;
        let span = (whole.checked_mul(nanos))
            .and_then(|span| span.checked_add(fraction.checked_mul(nanos)? / scale))
            .ok_or("it is too long")?;
        total = total.checked_add(span).ok_or("it is too long")?;
        if chars.peek().is_some_and(|c| !c.is_ascii_digit()) {
            return Err(format!("`{}` is no part of a duration", chars.collect::<String>()));
        }
    }
    Ok(total)
}

/// The count `value` of the key `name`, at least `least`.
fn count(value: i64, name: &str, least: i64) -> Result<u32, Refused> {
    (u32::try_from(value).ok())
        .filter(|_| value >= least)
        .ok_or_else(|| format!("`{name}` must be a count of {least} or more, found {value}"))
}

/// The `cores` of `threads-required`: a count, or `None` for each token.
fn cores(value: &Val) -> Result<Option<u32>, Refused> {
    match value {
        Val::Int(cores) => Ok(Some(count(*cores, "threads-required", 1)?)),
        Val::Str(all) if all == "num-cpus" || all == "num-test-threads" => Ok(None),
        _ => Err("`threads-required` must be a count, `\"num-cpus\"`, or `\"num-test-threads\"`".to_owned()),
    }
}

/// Groups, each with its name, its selectors, and its keys.
type Groups = Vec<(String, Vec<String>, Keys)>;

/// The groups of the overrides of the profile `default`: each test group of `test_groups` with
/// `threads`, in the order of the first entry that names it, and `override-<i>` for each entry with a key of a group.
/// `context` holds the `store.dir` of the file and the Cargo targets. `flaky` and `timeout` are the
/// `flaky-result = "fail"` of the profile and its root `timeout`.
fn overrides(
    default: &Val,
    context: (&str, &[Target]),
    test_groups: &[(String, Option<u32>)],
    (flaky, timeout): (bool, bool),
    report: &mut Report,
) -> Result<(Groups, Groups), Refused> {
    let entries = match default.get("overrides") {
        None => &[][..],
        Some(Val::List(entries)) => entries,
        Some(_) => return Err("`overrides` must be an array of tables".to_owned()),
    };
    // Each group of `threads` with its tests, in the order of the first entry that names it.
    let mut threads: Vec<(String, u32, Vec<String>)> = Vec::new();
    // Whether an earlier entry puts tests in a test group that writes no group: `@global`, or one with no count.
    let mut unbounded = false;
    let mut own: Groups = Vec::new();
    // Each group of `own` with no `timeout`, with the path of its line, and whether Nextest passes a test that it stops.
    let mut open: Vec<(usize, String, bool)> = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        let at = format!("profile.default.overrides.{}", index + 1);
        let Val::Table(keys) = entry else {
            return Err("each entry of `overrides` must be a table".to_owned());
        };
        if entry.get("filter").is_none() && entry.get("platform").is_none() {
            return Err(format!("the override {} needs `filter` or `platform`", index + 1));
        }
        let filter = match entry.get("filter") {
            None => Ok(vec!["test:*".to_owned()]),
            Some(Val::Str(filter)) => selectors(filter, context.1),
            Some(_) => return Err("`filter` must be a string".to_owned()),
        };
        let fails = entry.get("flaky-result").map(flaky_fails).transpose()?.unwrap_or(flaky);
        let (mut group, mut joined, mut passes) = (Keys::default(), None, None);
        for (name, value) in keys {
            let path = format!("{at}.{name}");
            match &**name {
                "filter" => {}
                "retries" => group.retries = retries(value, &path, fails, report)?,
                "flaky-result" if entry.get("retries").is_none() => report.push(
                    "SR3003",
                    &path,
                    "subrosa reads it only beside `retries` in the same entry",
                ),
                "flaky-result" => {}
                "slow-timeout" => (group.slow, group.timeout, passes) = slow_timeout(value, &path, report)?,
                "threads-required" => group.cores = Some(cores(value)?),
                "test-group" => match value.str() {
                    Some("@global") => joined = Some(None),
                    Some(name) => match test_groups.iter().find(|(group, _)| group == name) {
                        Some((_, threads)) => joined = Some(threads.map(|threads| (name.to_owned(), threads))),
                        None => return Err(format!("the test group `{name}` is not in `[test-groups]`")),
                    },
                    None => return Err("`test-group` must name a test group".to_owned()),
                },
                _ => other(name, value, &path, context, report)?,
            }
        }
        let tests = match filter {
            // A filter that takes no test, such as `none()`, sets nothing in Nextest.
            Ok(tests) if tests.is_empty() => continue,
            Ok(tests) => tests,
            Err(why) => {
                report.push(
                    "SR3003",
                    &format!("{at}.filter"),
                    &format!("the filter {why}, so the entry writes nothing"),
                );
                continue;
            }
        };
        match joined {
            Some(Some((name, count))) => {
                let place = threads.iter().position(|(known, ..)| *known == name);
                // In Nextest, the test group of the first entry that sets one holds. Here, a group of `threads` that
                // comes after this group, or a test group that writes no group, does not keep a test out of it.
                if unbounded || place.is_some_and(|place| place + 1 < threads.len()) {
                    let why = "a test that an earlier entry puts in another test group takes this group, and nextest \
                               gives it the group of the earlier entry";
                    report.push("SR3003", &format!("{at}.test-group"), why);
                }
                match place {
                    Some(place) => threads[place].2.extend(tests.iter().cloned()),
                    None => threads.push((name, count, tests.clone())),
                }
            }
            Some(None) => unbounded = true,
            None => {}
        }
        if group.text().is_empty() {
            continue;
        }
        if let Some(passes) = passes {
            let path = format!("{at}.slow-timeout{}", if passes { ".on-timeout" } else { "" });
            open.push((own.len(), path, passes));
        }
        own.push((format!("override-{}", index + 1), tests, group));
    }
    // A case takes the `timeout` of the first group that sets one, else that of `[test]`. In Nextest, the
    // `slow-timeout` of the first entry that sets it holds whole.
    for (place, path, passes) in open {
        let later = timeout || own[place + 1..].iter().any(|(.., keys)| keys.timeout.is_some());
        let why = match (later, passes) {
            (true, false) => format!("{LATER}, and nextest never stops it"),
            (true, true) => format!("{LATER}, and nextest passes each test that it stops"),
            (false, true) => "the test runs to its end".to_owned(),
            (false, false) => continue,
        };
        report.push("SR3003", &path, &why);
    }
    let threads = (threads.into_iter())
        .map(|(name, threads, tests)| {
            let keys = Keys {
                threads: Some(threads),
                ..Keys::default()
            };
            (name, tests, keys)
        })
        .collect();
    Ok((threads, own))
}

/// The names of the sets of a filterset (nextest-filtering 0.23.0).
const NAMES: [&str; 12] = [
    "all",
    "none",
    "default",
    "test",
    "package",
    "deps",
    "rdeps",
    "kind",
    "binary",
    "binary_id",
    "platform",
    "group",
];

/// A leaf of a filterset of Nextest (nextest-filtering 0.23.0): its name and its matcher.
#[derive(Debug)]
struct Leaf {
    name: String,
    matcher: Matcher,
}

/// How a leaf takes a name.
#[derive(Debug)]
enum Matcher {
    Equal(String),
    Contains(String),
    Glob(String),
    Regex(String),
}

/// A filterset.
#[derive(Debug)]
enum Expr {
    Leaf(Leaf),
    Not(Box<Expr>),
    And(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
}

/// The selectors of the filter `filter`, one for each conjunction of its disjunctive normal form,
/// or the reason that it does not convert, which follows "the filter".
fn selectors(filter: &str, targets: &[Target]) -> Result<Vec<String>, String> {
    let mut parser = Parser { text: filter, at: 0 };
    let expr = parser.or().map_err(|why| format!("`{filter}` does not read: {why}"))?;
    parser.space();
    if parser.at < filter.len() {
        return Err(format!("`{filter}` does not read: it holds more after its end"));
    }
    let mut selectors: Vec<String> = Vec::new();
    for conjunction in dnf(&expr, false)? {
        for selector in conjunction_selectors(&conjunction, targets)? {
            let parsed = Selector::parse(&selector).map_err(|why| format!("gives no selector: {why}"))?;
            if parsed.text != selector {
                return Err(format!("gives no selector: `{selector}` is no one word for each term"));
            }
            // A selector that another one holds adds no test.
            if !selectors.iter().any(|known| holds(known, &selector, targets)) {
                selectors.retain(|known| !holds(&selector, known, targets));
                selectors.push(selector);
            }
        }
    }
    if selectors.len() > MOST {
        return Err(format!("gives more than {MOST} selectors"));
    }
    Ok(selectors)
}

/// Whether `wide` takes each test of `narrow`: a word of `narrow` gives each word of `wide`. A crate is in one package, so
/// `!package:P` gives `!crate:C` for each crate `C` of `P`.
fn holds(wide: &str, narrow: &str, targets: &[Target]) -> bool {
    let gives = |word: &str, term: &str| {
        word == term
            || targets.iter().any(|target| {
                word == format!("!package:{}", target.package) && term == format!("!crate:{}", target.native)
            })
    };
    (wide.split(' ')).all(|term| narrow.split(' ').any(|word| gives(word, term)))
}

/// The conjunctions of a filter, each of its leaves with whether it holds with no `not`.
type Conjunctions<'e> = Vec<Vec<(bool, &'e Leaf)>>;

/// The conjunctions of `expr`, with `not` before it when `negated`. More than [`MOST`] conjunctions do not convert.
fn dnf(expr: &Expr, negated: bool) -> Result<Conjunctions<'_>, String> {
    let many = || format!("gives more than {MOST} selectors");
    Ok(match (expr, negated) {
        (Expr::Leaf(leaf), _) => vec![vec![(!negated, leaf)]],
        (Expr::Not(inner), _) => dnf(inner, !negated)?,
        (Expr::And(left, right), false) | (Expr::Or(left, right), true) => {
            let (left, right) = (dnf(left, negated)?, dnf(right, negated)?);
            if left.len().saturating_mul(right.len()) > MOST {
                return Err(many());
            }
            (left.iter())
                .flat_map(|left| right.iter().map(move |right| [&left[..], &right[..]].concat()))
                .collect()
        }
        (Expr::Or(left, right), false) | (Expr::And(left, right), true) => {
            let mut left = dnf(left, negated)?;
            left.extend(dnf(right, negated)?);
            if left.len() > MOST {
                return Err(many());
            }
            left
        }
    })
}

/// The selectors of one conjunction: one, or one for each Cargo target that its `binary()` takes. None when it takes
/// nothing.
fn conjunction_selectors(leaves: &[(bool, &Leaf)], targets: &[Target]) -> Result<Vec<String>, String> {
    // The terms of `package`, `kind`, and `test` with no `!`, then each term with `!`.
    let mut taken: [Option<Vec<String>>; 3] = Default::default();
    let mut binaries: Option<Vec<&Target>> = None;
    let mut excluded: Vec<String> = Vec::new();
    for &(positive, leaf) in leaves {
        let key = match &*leaf.name {
            "package" => 0,
            "kind" => 1,
            "test" => 2,
            "all" if positive => continue,
            "none" if !positive => continue,
            "all" | "none" => return Ok(Vec::new()),
            "binary" | "binary_id" => {
                let matched = matched(leaf, targets)?;
                if positive {
                    if binaries.is_some() || taken[0].is_some() || taken[1].is_some() {
                        return Err("holds two leaves of one key in one conjunction".to_owned());
                    }
                    if matched.is_empty() {
                        return Err(format!("takes no Cargo target of the workspace with `{}()`", leaf.name));
                    }
                    binaries = Some(matched);
                    continue;
                }
                for target in matched {
                    if targets.iter().filter(|other| other.native == target.native).count() > 1 {
                        return Err(format!(
                            "gives `!crate:{}`, which takes more than one crate of the workspace",
                            target.native
                        ));
                    }
                    excluded.push(format!("!crate:{}", target.native));
                }
                continue;
            }
            name => return Err(format!("holds `{name}()`, which has no selector")),
        };
        let terms = terms(&leaf.matcher)?;
        if positive {
            if taken[key].is_some() || (key != 2 && binaries.is_some()) {
                return Err("holds two leaves of one key in one conjunction".to_owned());
            }
            taken[key] = Some(terms);
        } else {
            excluded.extend(terms.iter().map(|term| format!("!{}:{term}", leaf.name)));
        }
    }
    let each: Vec<Option<&Target>> = match binaries {
        Some(binaries) => binaries.into_iter().map(Some).collect(),
        None => vec![None],
    };
    Ok(each
        .into_iter()
        .map(|target| {
            let mut words: Vec<String> = Vec::new();
            match target {
                Some(target) => words.extend([
                    format!("package:{}", target.package),
                    format!("crate:{}", target.native),
                    format!("kind:{}", target.kind.as_str()),
                ]),
                None => {
                    for (key, name) in [(0, "package"), (1, "kind")] {
                        let terms = taken[key].iter().flatten();
                        words.extend(terms.map(|term| format!("{name}:{term}")));
                    }
                }
            }
            words.extend(taken[2].iter().flatten().map(|term| format!("test:{term}")));
            if words.is_empty() && excluded.is_empty() {
                words.push("test:*".to_owned());
            }
            words.extend(excluded.iter().cloned());
            words.join(" ")
        })
        .collect())
}

/// The Cargo targets that the leaf `binary()` or `binary_id()` takes. A library of each crate type has the name of its
/// crate, and the ID of its package. A test has the ID `<package>::<name>`, and each other kind
/// `<package>::<kind>/<name>` (nextest-metadata 0.15.0, `RustBinaryId::from_parts`).
fn matched<'t>(leaf: &Leaf, targets: &'t [Target]) -> Result<Vec<&'t Target>, String> {
    let patterns = terms(&leaf.matcher)?;
    let name = |target: &Target| match (&*leaf.name, target.kind) {
        ("binary", _) => target.cargo.clone(),
        (_, kind) if kind.is_library() => target.package.clone(),
        (_, CrateKind::Test) => format!("{}::{}", target.package, target.cargo),
        (_, kind) => format!("{}::{}/{}", target.package, kind.as_str(), target.cargo),
    };
    Ok((targets.iter())
        .filter(|target| patterns.iter().any(|pattern| glob(pattern, &name(target))))
        .collect())
}

/// The patterns of `matcher`, where `*` stands for any text: any of them takes a name that the matcher takes.
fn terms(matcher: &Matcher) -> Result<Vec<String>, String> {
    let plain = |text: &str| match text.contains(['*', '?']) || text.chars().any(char::is_whitespace) || text.is_empty()
    {
        true => Err(format!("names `{text}`, which no pattern takes alone")),
        false => Ok(text.to_owned()),
    };
    let terms = match matcher {
        Matcher::Equal(text) => vec![plain(text)?],
        Matcher::Contains(text) => vec![format!("*{}*", plain(text)?)],
        Matcher::Glob(glob) => globs(glob)?,
        Matcher::Regex(regex) => regexes(regex)?,
    };
    match terms.iter().find(|term| term.starts_with(':')) {
        Some(term) => Err(format!("names `{term}`, which starts with `:`")),
        None => Ok(terms),
    }
}

/// The patterns of the glob `glob`: `*` is its one special character, and `{a,b}` gives one pattern for each branch.
fn globs(glob: &str) -> Result<Vec<String>, String> {
    let fault = || format!("holds the glob `{glob}`, which has no pattern");
    if glob.contains(['?', '[', ']', '\\']) || glob.contains("**") || glob.chars().any(char::is_whitespace) {
        return Err(fault());
    }
    let mut patterns = vec![String::new()];
    let mut rest = glob;
    while let Some((head, tail)) = rest.split_once('{') {
        let (inner, after) = tail.split_once('}').ok_or_else(fault)?;
        let branches: Vec<&str> = inner.split(',').collect();
        if patterns.len().saturating_mul(branches.len()) > MOST {
            return Err(fault());
        }
        patterns = (patterns.iter())
            .flat_map(|done| branches.iter().map(move |branch| format!("{done}{head}{branch}")))
            .collect();
        rest = after;
    }
    if rest.contains('}') {
        return Err(fault());
    }
    Ok(patterns.into_iter().map(|done| format!("{done}{rest}")).collect())
}

/// The patterns of the regular expression `regex`: literal characters, `\` before a punctuation
/// character, `.*`, `^` at its start, `$` at its end, and groups `(a|b|…)` of such text. With no `^`, each pattern starts
/// with `*`, and with no `$`, it ends with `*`. A `|` outside each group binds less tightly than `^` and `$`, so it does
/// not convert beside them.
fn regexes(regex: &str) -> Result<Vec<String>, String> {
    let fault = |what: &str| format!("holds the regular expression `{regex}`, whose {what} has no pattern");
    let (start, body) = match regex.strip_prefix('^') {
        Some(body) => (true, body),
        None => (false, regex),
    };
    let (end, body) = match body.strip_suffix('$').filter(|body| !body.ends_with('\\')) {
        Some(body) => (true, body),
        None => (false, body),
    };
    let chars: Vec<char> = body.chars().collect();
    let mut at = 0;
    let branches = alternatives(&chars, &mut at, start || end, &fault)?;
    if at < chars.len() {
        return Err(fault("`)`"));
    }
    Ok(branches
        .into_iter()
        .map(|branch| {
            let text = format!("{}{branch}{}", if start { "" } else { "*" }, if end { "" } else { "*" });
            let mut collapsed = String::with_capacity(text.len());
            for c in text.chars() {
                if !(c == '*' && collapsed.ends_with('*')) {
                    collapsed.push(c);
                }
            }
            collapsed
        })
        .collect())
}

/// The branches of the text of `chars` from `at` up to a `)` or its end, each as a pattern. `anchored` refuses a `|` of
/// this text, which holds an anchor outside each group.
fn alternatives(
    chars: &[char],
    at: &mut usize,
    anchored: bool,
    fault: &dyn Fn(&str) -> String,
) -> Result<Vec<String>, String> {
    let mut branches = Vec::new();
    let mut current = vec![String::new()];
    while let Some(&c) = chars.get(*at) {
        *at += 1;
        let parts: Vec<String> = match c {
            '|' if anchored => return Err(fault("`|` beside `^` or `$`")),
            '|' => {
                branches.append(&mut current);
                current = vec![String::new()];
                continue;
            }
            ')' => {
                *at -= 1;
                break;
            }
            '(' => {
                let inner = alternatives(chars, at, false, fault)?;
                if chars.get(*at) != Some(&')') {
                    return Err(fault("`(`"));
                }
                *at += 1;
                inner
            }
            '.' if chars.get(*at) == Some(&'*') => {
                *at += 1;
                vec!["*".to_owned()]
            }
            '\\' => match chars.get(*at) {
                Some(&next) if next.is_ascii_punctuation() && next != '*' => {
                    *at += 1;
                    vec![next.to_string()]
                }
                _ => return Err(fault("`\\`")),
            },
            '.' | '*' | '+' | '?' | '[' | ']' | '{' | '}' | '^' | '$' => return Err(fault(&format!("`{c}`"))),
            c if c.is_whitespace() => return Err(fault("white space")),
            c => vec![c.to_string()],
        };
        if current.len().saturating_mul(parts.len()) > MOST {
            return Err(format!("gives more than {MOST} selectors"));
        }
        current = (current.iter())
            .flat_map(|head| parts.iter().map(move |part| format!("{head}{part}")))
            .collect();
    }
    branches.append(&mut current);
    if branches.len() > MOST {
        return Err(format!("gives more than {MOST} selectors"));
    }
    Ok(branches)
}

/// A reader of a filterset (nextest-filtering 0.23.0, `parsing.rs`): `or`, `|`, and `+` join sets, `and`, `&`, and `-`
/// meet them, and `not` and `!` take the rest.
struct Parser<'t> {
    text: &'t str,
    at: usize,
}

impl<'t> Parser<'t> {
    fn rest(&self) -> &'t str {
        self.text.get(self.at..).unwrap_or_default()
    }

    fn space(&mut self) {
        let rest = self.rest();
        self.at += rest.len() - rest.trim_start().len();
    }

    /// Takes the operator `word` when it comes next: a word ends at a character that no name holds.
    fn take(&mut self, word: &str) -> bool {
        self.space();
        let Some(after) = self.rest().strip_prefix(word) else {
            return false;
        };
        let named = |c: char| c.is_ascii_alphanumeric() || c == '_';
        if word.starts_with(|c: char| c.is_ascii_alphabetic()) && after.starts_with(named) {
            return false;
        }
        self.at += word.len();
        true
    }

    fn or(&mut self) -> Result<Expr, String> {
        let mut expr = self.and()?;
        loop {
            self.space();
            if self.rest().starts_with("||") || self.take("OR") {
                return Err("`||` and `OR` are no operators: write `|` or `or`".to_owned());
            }
            if self.take("|") || self.take("+") || self.take("or") {
                expr = Expr::Or(Box::new(expr), Box::new(self.and()?));
            } else {
                return Ok(expr);
            }
        }
    }

    fn and(&mut self) -> Result<Expr, String> {
        let mut expr = self.unary()?;
        loop {
            self.space();
            if self.rest().starts_with("&&") || self.take("AND") {
                return Err("`&&` and `AND` are no operators: write `&` or `and`".to_owned());
            }
            if self.take("&") || self.take("and") {
                expr = Expr::And(Box::new(expr), Box::new(self.unary()?));
            } else if self.take("-") {
                expr = Expr::And(Box::new(expr), Box::new(Expr::Not(Box::new(self.unary()?))));
            } else {
                return Ok(expr);
            }
        }
    }

    fn unary(&mut self) -> Result<Expr, String> {
        if self.take("not") || self.take("!") {
            return Ok(Expr::Not(Box::new(self.unary()?)));
        }
        if self.take("(") {
            let expr = self.or()?;
            if !self.take(")") {
                return Err("a `(` does not close".to_owned());
            }
            return Ok(expr);
        }
        self.space();
        let rest = self.rest();
        let length = rest
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(rest.len());
        let name = rest.get(..length).unwrap_or_default().to_owned();
        if !NAMES.contains(&name.as_str()) {
            return Err(format!(
                "`{}` is no set",
                rest.split_whitespace().next().unwrap_or_default()
            ));
        }
        self.at += length;
        if !self.take("(") {
            return Err(format!("`{name}` needs `(`"));
        }
        let matcher = self.matcher(&name)?;
        Ok(Expr::Leaf(Leaf { name, matcher }))
    }

    /// The matcher of the leaf `name`, up to its `)`: `=`, `~`, `#`, or `/…/` first, else the default of the name.
    fn matcher(&mut self, name: &str) -> Result<Matcher, String> {
        self.space();
        let rest = self.rest();
        if let Some(regex) = rest.strip_prefix('/') {
            let (regex, _) = regex
                .split_once("/)")
                .ok_or("a regular expression does not close with `/)`")?;
            self.at += regex.len() + 3;
            return Ok(Matcher::Regex(regex.to_owned()));
        }
        let mut text = String::new();
        let mut chars = rest.char_indices();
        let end = loop {
            match chars.next() {
                Some((at, ')')) => break at,
                Some((_, '\\')) => match chars.next() {
                    Some((_, c)) => text.push(c),
                    None => return Err("a `\\` ends the filter".to_owned()),
                },
                Some((_, c)) => text.push(c),
                None => return Err(format!("`{name}(` does not close")),
            }
        };
        self.at += end + 1;
        let text = text.trim();
        let empty = matches!(name, "all" | "none" | "default");
        if empty != text.is_empty() {
            return Err(format!(
                "`{name}()` takes {}",
                if empty { "no argument" } else { "an argument" }
            ));
        }
        let marked = |mark: char| text.strip_prefix(mark).map(str::to_owned);
        Ok(match (marked('='), marked('~'), marked('#')) {
            (Some(text), ..) => Matcher::Equal(text),
            (_, Some(text), _) => Matcher::Contains(text),
            (.., Some(text)) => Matcher::Glob(text),
            _ if name == "test" => Matcher::Contains(text.to_owned()),
            _ if name == "kind" || name == "platform" => Matcher::Equal(text.to_owned()),
            _ => Matcher::Glob(text.to_owned()),
        })
    }
}

#[cfg(test)]
mod tests;
