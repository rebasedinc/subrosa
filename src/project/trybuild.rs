//! The conversion of a test that runs trybuild into the set of a `ui` crate. `sr import` writes a
//! `ui` crate from each set, and `sr test` compares the set of each test that a `ui` crate replaces with the set of that
//! crate.

use super::CaseSet;
use crate::format::{
    cfg::{Condition, Predicate},
    rustc::{TestFn, TrybuildCall},
};

/// The set of the trybuild test `test`: one `TestCases`, with no entry yet. Its `requires` holds
/// `requires`, the features of its crate, and each feature that a gate of the test or of its modules tests alone. Its
/// `when` holds each other gate, and the `#![cfg]` of `inner`, the inner attributes of the root file. Its `ignore` holds
/// each `ignore` of the test. As in rustc, an `ignore` of a module ignores nothing.
pub(super) fn set(inner: &[String], requires: &[String], test: &TestFn) -> CaseSet {
    // The `#![cfg]` of the crate holds for each case of it.
    let mut when: Vec<Predicate> = (inner.iter())
        .filter_map(|attribute| match gate(attribute) {
            Some(Gate::When(predicate)) => Some(predicate),
            _ => None,
        })
        .collect();
    for attribute in &test.modules {
        if let Some(Gate::When(predicate)) = gate(attribute) {
            when.push(predicate);
        }
    }
    let mut ignore = Vec::new();
    for attribute in &test.attributes {
        match gate(attribute) {
            Some(Gate::When(predicate)) => when.push(predicate),
            Some(Gate::Ignore(predicate)) => ignore.push(predicate),
            _ => {}
        }
    }
    // A gate of features alone is the `requires` of the set, so a request without them gives SR5033.
    let (mut requires, mut others) = (requires.to_vec(), Vec::new());
    for predicate in when {
        match features(&predicate) {
            Some(features) => requires.extend(features),
            None => others.push(predicate),
        }
    }
    requires.sort();
    requires.dedup();
    CaseSet {
        fail: Vec::new(),
        pass: Vec::new(),
        requires,
        when: all(others),
        ignore: match ignore.len() {
            0 | 1 => ignore.pop(),
            _ => Some(Predicate::Any(ignore)),
        },
    }
}

/// The entry of the call `call` in its set: its pattern, with the `cfg` of its statement. Else the cause that keeps it
/// out: the last attribute that a case of a `ui` crate cannot hold, else a pattern that is not one of a `ui` crate.
pub(super) fn entry(call: &TrybuildCall) -> Result<(String, Option<Predicate>), String> {
    let (mut when, mut cause) = (Vec::new(), None);
    for attribute in &call.attributes {
        match gate(attribute) {
            Some(Gate::When(predicate)) => when.push(predicate),
            Some(Gate::Lint) => {}
            _ => {
                cause = Some(format!(
                    "it has `{attribute}`, which a case of a crate of kind `ui` cannot hold"
                ))
            }
        }
    }
    if !super::case_pattern(&call.path) {
        cause = cause.or_else(|| {
            Some(
                "a pattern of a crate of kind `ui` names files below the package, with `*` in a name and `**` for \
                 each directory below"
                    .to_owned(),
            )
        });
    }
    match cause {
        Some(cause) => Err(cause),
        None => Ok((call.path.clone(), all(when))),
    }
}

/// Why the test `test` of the root file `file` does not convert to a set. `inner` holds the inner
/// attributes of the file. The cause is a `#![cfg]` that subrosa does not read ([`unread`]), a statement of another
/// form, or an attribute that a `ui` crate cannot hold ([`refused`]). `None` when the import reads each part of it.
pub(super) fn unconverted(inner: &[String], test: &TestFn, file: &str) -> Option<String> {
    unread(inner).or_else(|| refused(test, file))
}

/// The `#![cfg]` of `inner`, the inner attributes of a root file, that holds a condition that subrosa does not read.
fn unread(inner: &[String]) -> Option<String> {
    let cfg = |attribute: &&String| attribute.split_whitespace().collect::<String>().starts_with("#![cfg(");
    (inner.iter().filter(cfg))
        .find(|attribute| gate(attribute).is_none())
        .map(|attribute| format!("`{attribute}` holds a condition that subrosa does not read"))
}

/// Why the test `test` of the root file `file` does not convert to a set, after its file and line: a statement that the
/// import does not read, or an attribute of the test or of a module of it that a `ui` crate cannot hold ([`gate`]).
/// `None` when each of its statements and attributes converts.
fn refused(test: &TestFn, file: &str) -> Option<String> {
    let (name, line) = (&test.name, test.line);
    if let Err(line) = test.calls {
        return Some(format!(
            "{file}:{line}: the test `{name}` holds a statement other than a call of `compile_fail` or `pass` with a \
             string"
        ));
    }
    if let Some(attribute) = test.modules.iter().find(|attribute| gate(attribute).is_none()) {
        return Some(format!(
            "{file}:{line}: a module of the test `{name}` has `{attribute}`, which a crate of kind `ui` cannot hold"
        ));
    }
    (test.attributes.iter())
        .find(|attribute| gate(attribute).is_none())
        .map(|attribute| {
            format!("{file}:{line}: the test `{name}` has `{attribute}`, which a crate of kind `ui` cannot hold")
        })
}

/// Why `declared`, the set of a `ui` crate, cannot replace `test`, the test of the root file `file` that it names.
/// `inner` holds the inner attributes of the file, and `requires` the features of the crate
/// of the test. The cause is first why the test does not convert ([`unconverted`], [`entry`]). Else it is the first
/// difference of its set from `declared`, after its file and line where it has one. `None` when `declared` covers it.
pub(super) fn difference(
    declared: &CaseSet,
    (inner, requires): (&[String], &[String]),
    test: &TestFn,
    file: &str,
) -> Option<String> {
    if let Some(cause) = unconverted(inner, test, file) {
        return Some(cause);
    }
    let mut found = set(inner, requires, test);
    for call in test.calls.iter().flatten() {
        let (method, key, declares, calls) = match call.pass {
            true => ("pass", "pass", &declared.pass, &mut found.pass),
            false => ("compile_fail", "fail", &declared.fail, &mut found.fail),
        };
        let at = format!("{file}:{}: the call `{method}(\"{}\")`", call.line, call.path);
        let entry = match entry(call) {
            Ok(entry) => entry,
            Err(cause) => return Some(format!("{at}: {cause}")),
        };
        if !declares.contains(&entry) {
            return Some(format!("{at}{} has no entry in `{key}`", within(entry.1.as_ref())));
        }
        calls.push(entry);
    }
    for (key, declares, calls) in [
        ("fail", &declared.fail, &found.fail),
        ("pass", &declared.pass, &found.pass),
    ] {
        if let Some((pattern, when)) = declares.iter().find(|entry| !calls.contains(entry)) {
            let name = &test.name;
            return Some(format!(
                "the entry `{pattern}`{} of `{key}` has no call in the test `{name}`",
                within(when.as_ref())
            ));
        }
    }
    let list = |features: &[String]| match features {
        [] => "no `requires`".to_owned(),
        features => {
            let quoted: Vec<String> = features.iter().map(|feature| format!("\"{feature}\"")).collect();
            format!("`requires = [{}]`", quoted.join(", "))
        }
    };
    if found.requires != declared.requires {
        let (test, set) = (list(&found.requires), list(&declared.requires));
        return Some(format!("the test gives {test}, and the set gives {set}"));
    }
    for (key, test, set) in [
        ("when", &found.when, &declared.when),
        ("ignore", &found.ignore, &declared.ignore),
    ] {
        let shown = |predicate: &Option<Predicate>| match predicate {
            Some(predicate) => format!("`{key} = \"cfg({predicate})\"`"),
            None => format!("no `{key}`"),
        };
        if test != set {
            return Some(format!(
                "the test gives {}, and the set gives {}",
                shown(test),
                shown(set)
            ));
        }
    }
    None
}

/// The words that name the `when` of an entry, ` where `cfg(…)` holds`, or none.
fn within(when: Option<&Predicate>) -> String {
    when.map_or_else(String::new, |when| format!(" where `cfg({when})` holds"))
}

/// What an attribute of a trybuild test, of its crate, or of a call gives its cases.
enum Gate {
    /// A `cfg`, or a gate of rustversion: the cases exist where it holds.
    When(Predicate),
    /// An `ignore`, also under a `cfg_attr` or an `attr` of rustversion: the cases are ignored where it holds.
    Ignore(Predicate),
    /// A lint level, which gives the cases nothing.
    Lint,
}

/// What the attribute `attribute` gives the cases of a trybuild test: a `cfg` of any condition, a
/// gate of rustversion, an `ignore` with an optional reason, under a `cfg_attr` or an `attr` of rustversion too, or a
/// lint level. A predicate of rustversion is `rustversion = "<predicate>"` ([`rustversion`]). `None` for another
/// attribute, and for a predicate that subrosa does not read.
fn gate(attribute: &str) -> Option<Gate> {
    let text: String = attribute.split_whitespace().collect();
    let inner = text.strip_prefix("#!").or_else(|| text.strip_prefix('#'));
    let inner = inner.and_then(|inner| inner.strip_prefix('[')?.strip_suffix(']'))?;
    let call = |name: &str| inner.strip_prefix(name)?.strip_prefix('(')?.strip_suffix(')');
    let cfg = |text: &str| match Condition::parse(&format!("cfg({text})")) {
        Ok(Condition::Cfg(predicate)) => Some(predicate),
        _ => None,
    };
    // An attribute that a condition applies: an `ignore`, or a lint level.
    let applied = |attribute: &str, predicate: Predicate| match attribute.split(['=', '(']).next() {
        Some("ignore") if attribute == "ignore" || attribute.starts_with("ignore=") => Some(Gate::Ignore(predicate)),
        Some("allow" | "expect" | "warn" | "deny" | "forbid") => Some(Gate::Lint),
        _ => None,
    };
    if let Some(predicate) = call("cfg") {
        return cfg(predicate).map(Gate::When);
    }
    if let Some(rest) = call("cfg_attr") {
        let (predicate, attribute) = commas(rest)
            .filter(|list| list.len() == 2)
            .map(|list| (list[0], list[1]))?;
        return applied(attribute, cfg(predicate)?);
    }
    if let Some(rest) = call("rustversion::attr") {
        let (predicate, attribute) = commas(rest)
            .filter(|list| list.len() == 2)
            .map(|list| (list[0], list[1]))?;
        return applied(attribute, rustversion(predicate)?);
    }
    if let Some(predicate) = inner.strip_prefix("rustversion::") {
        return rustversion(predicate).map(Gate::When);
    }
    applied(inner, Predicate::Literal(true))
}

/// The predicate of the expression `text` of rustversion, with no white space, where each predicate of rustversion is
/// `rustversion = "<predicate>"`, also with a date of a nightly. `None` for a form that subrosa does not
/// read.
fn rustversion(text: &str) -> Option<Predicate> {
    let call = |name: &str| text.strip_prefix(name)?.strip_prefix('(')?.strip_suffix(')');
    if let Some(inner) = call("not") {
        return rustversion(inner).map(|inner| Predicate::Not(Box::new(inner)));
    }
    if let Some(inner) = call("all") {
        return commas(inner)?
            .into_iter()
            .map(rustversion)
            .collect::<Option<_>>()
            .map(Predicate::All);
    }
    if let Some(inner) = call("any") {
        return commas(inner)?
            .into_iter()
            .map(rustversion)
            .collect::<Option<_>>()
            .map(Predicate::Any);
    }
    let any = crate::format::semver::Version::new(1, 0, 0);
    crate::toolchain::rustversion(text, &any, None)?;
    Some(Predicate::Option("rustversion".to_owned(), Some(text.to_owned())))
}

/// The items of the list `text`, split at each comma outside parentheses and strings. A comma may end it. `None` for a
/// parenthesis that does not close.
fn commas(text: &str) -> Option<Vec<&str>> {
    let (mut items, mut depth, mut quoted, mut start) = (Vec::new(), 0_usize, false, 0);
    for (at, char) in text.char_indices() {
        match char {
            '"' => quoted = !quoted,
            '(' if !quoted => depth += 1,
            ')' if !quoted => depth = depth.checked_sub(1)?,
            ',' if !quoted && depth == 0 => {
                items.push(text.get(start..at)?);
                start = at + 1;
            }
            _ => {}
        }
    }
    items.push(text.get(start..)?);
    if items.last() == Some(&"") {
        items.pop();
    }
    (depth == 0 && !quoted).then_some(items)
}

/// The features of `predicate` when it holds only by them: `feature = "<f>"`, or an `all` of such options.
fn features(predicate: &Predicate) -> Option<Vec<String>> {
    match predicate {
        Predicate::Option(name, Some(feature)) if name == "feature" => Some(vec![feature.clone()]),
        Predicate::All(list) => list
            .iter()
            .map(features)
            .collect::<Option<Vec<_>>>()
            .map(|list| list.concat()),
        _ => None,
    }
}

/// The predicate that holds where each of `list` holds: `None` for an empty list, or one of it.
fn all(mut list: Vec<Predicate>) -> Option<Predicate> {
    match list.len() {
        0 | 1 => list.pop(),
        _ => Some(Predicate::All(list)),
    }
}
