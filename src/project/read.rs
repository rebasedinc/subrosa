//! The shape and value rules of manifest values, for both lowerings: native manifests (`manifest.rs`) and Cargo
//! manifests. Each shape helper reports SR1003 with the span of the value, and returns `None` when the
//! value has the wrong kind.

use std::fmt;

use crate::{
    diagnostic::Diagnostic,
    format::{
        gitignore::Pattern,
        json::{self, Event, Writer},
        semver::{Version, VersionReq},
        toml::{Document, Key, Node, Span, Table, Value},
    },
    model::hash::FastSet,
};

/// Cargo accepts a Rust 1.x release with an optional patch number and no other components.
pub(super) fn rust_release(text: &str) -> Option<Version> {
    let v = crate::resolve::release(text)?;
    (v.major == 1 && v.pre.is_empty() && v.build.is_empty()).then_some(v)
}

/// Keys with their values, in source order.
pub(super) type Entries<'d, 'a> = Vec<(&'d Key<'a>, &'d Node<'a>)>;

/// One manifest being read: its document, its path and text for diagnostics, and the errors found so far.
pub(super) struct Reader<'d, 'a> {
    pub(super) document: &'d Document<'a>,
    pub(super) file: &'d str,
    pub(super) text: &'d str,
    pub(super) errors: Vec<Diagnostic>,
}

impl<'d, 'a> Reader<'d, 'a> {
    /// The entries of `table` whose keys are in `allowed`, then the other entries. The native lowering reports the
    /// others, and the Cargo lowering keeps them as facts.
    pub(super) fn entries(&self, table: &'d Table<'a>, allowed: &[&str]) -> (Entries<'d, 'a>, Entries<'d, 'a>) {
        self.document
            .entries(table)
            .partition(|(key, _)| allowed.contains(&&*key.name))
    }

    pub(super) fn table(&mut self, node: &'d Node<'a>, what: &str) -> Option<&'d Table<'a>> {
        match &node.value {
            Value::Table(table) => Some(table),
            other => self.mismatch(node, what, "a table", other),
        }
    }

    pub(super) fn string(&mut self, node: &'d Node<'a>, what: &str) -> Option<&'d str> {
        match &node.value {
            Value::String(text) => Some(text),
            other => self.mismatch(node, what, "a string", other),
        }
    }

    pub(super) fn boolean(&mut self, node: &'d Node<'a>, what: &str) -> Option<bool> {
        match &node.value {
            Value::Boolean(value) => Some(*value),
            other => self.mismatch(node, what, "`true` or `false`", other),
        }
    }

    pub(super) fn integer(&mut self, node: &'d Node<'a>, what: &str) -> Option<i64> {
        match &node.value {
            Value::Integer(value) => Some(*value),
            other => self.mismatch(node, what, "an integer", other),
        }
    }

    pub(super) fn mismatch<T>(&mut self, node: &Node<'_>, what: &str, expected: &str, found: &Value<'_>) -> Option<T> {
        let message = format!("`{what}` must be {expected}, found {}", found.kind());
        self.push(self.error("SR1003", node.span, message, "wrong type"));
        None
    }

    /// An array of strings, each with its span.
    pub(super) fn strings(&mut self, node: &'d Node<'a>, what: &str) -> Option<Vec<(String, Span)>> {
        let Value::Array(array) = &node.value else {
            return self.mismatch(node, what, "an array of strings", &node.value);
        };
        let mut items = Vec::new();
        for item in self.document.items(array) {
            match &item.value {
                Value::String(text) => items.push((text.to_string(), item.span)),
                other => return self.mismatch(item, what, "a string", other),
            }
        }
        Some(items)
    }

    /// An array of package, crate, dependency, or registry names.
    pub(super) fn names(&mut self, node: &'d Node<'a>, what: &str) -> Vec<(String, Span)> {
        let mut names = Vec::new();
        for (text, span) in self.strings(node, what).unwrap_or_default() {
            if self.name(&text, span) {
                names.push((text, span));
            }
        }
        self.distinct(&names, format_args!("`{what}`"));
        names
    }

    /// Whether `key` is a [`feature_name`], the name of a `what`. SR1005 when it is not.
    pub(super) fn feature_key(&mut self, key: &Key<'_>, what: &str) -> bool {
        let valid = feature_name(&key.name);
        if !valid {
            let message = format!("invalid {what} name `{}`", key.name);
            self.push(self.error("SR1005", key.span, message, "invalid name"));
        }
        valid
    }

    /// An array of feature names, by the rule of Cargo.
    pub(super) fn feature_names(&mut self, node: &'d Node<'a>, what: &str) -> Vec<(String, Span)> {
        self.names_matching(node, what, feature_name)
    }

    /// An array of distinct names that satisfy the rule of the field.
    pub(super) fn names_matching(
        &mut self,
        node: &'d Node<'a>,
        what: &str,
        valid: impl Fn(&str) -> bool,
    ) -> Vec<(String, Span)> {
        let mut names = Vec::new();
        for (text, span) in self.strings(node, what).unwrap_or_default() {
            if valid(&text) {
                names.push((text, span));
            } else {
                let message = format!("invalid name `{text}` in `{what}`");
                self.push(self.error("SR1005", span, message, "invalid name"));
            }
        }
        self.distinct(&names, format_args!("`{what}`"));
        names
    }

    /// Reports each entry of a list that repeats an earlier one. Short lists,
    /// which are nearly all of them, compare in pairs without an allocation.
    /// Long lists hash, so the check stays linear.
    pub(super) fn distinct(&mut self, items: &[(String, Span)], what: fmt::Arguments<'_>) {
        const SHORT: usize = 8;
        let mut seen = FastSet::default();
        for (index, (text, span)) in items.iter().enumerate() {
            let repeated = if items.len() <= SHORT {
                items[..index].iter().any(|(earlier, _)| earlier == text)
            } else {
                !seen.insert(text.as_str())
            };
            if repeated {
                let message = format!("`{text}` is listed twice in {what}");
                self.push(self.error("SR1003", *span, message, "repeated"));
            }
        }
    }

    pub(super) fn choice(&mut self, node: &'d Node<'a>, what: &str, allowed: &[&'static str]) -> Option<&'static str> {
        let text = self.string(node, what)?;
        self.one_of(text, node.span, what, allowed)
    }

    pub(super) fn one_of(
        &mut self,
        text: &str,
        span: Span,
        what: &str,
        allowed: &[&'static str],
    ) -> Option<&'static str> {
        if let Some(&value) = allowed.iter().find(|&&value| value == text) {
            return Some(value);
        }
        let list: Vec<String> = allowed.iter().map(|value| format!("`{value}`")).collect();
        let message = format!("`{what}` must be one of {}, found `{text}`", list.join(", "));
        self.push(self.error("SR1003", span, message, "invalid value"));
        None
    }

    /// The Rust output types of a target. A binary example takes the default of its kind.
    pub(super) fn crate_types(&mut self, node: &'d Node<'a>, example: bool) -> super::CrateTypes {
        let mut types = Vec::new();
        for (name, span) in self.strings(node, "crate-type").unwrap_or_default() {
            if let Some(word) = self.one_of(&name, span, "crate-type", &super::CrateTypes::NAMES)
                && !types.contains(&word)
            {
                types.push(word);
            }
        }
        if example && types == ["bin"] {
            types.clear();
        }
        super::CrateTypes(types)
    }

    /// A package, crate, dependency, or registry name.
    pub(super) fn name(&mut self, text: &str, span: Span) -> bool {
        if is_name(text) {
            return true;
        }
        let message = if text.contains('/') {
            format!("`{text}`: `/` is reserved for registry namespaces")
        } else {
            format!("invalid name `{text}`: use ASCII letters, digits, `-`, and `_`, starting with a letter")
        };
        self.push(self.error("SR1005", span, message, "invalid name"));
        false
    }

    /// A crate name. A `library` starts with a letter or `_`.
    pub(super) fn crate_name(&mut self, text: &str, library: bool, span: Span) -> bool {
        if is_crate_name(text, library) {
            return true;
        }
        let start = if library { ", starting with a letter or `_`" } else { "" };
        let message = format!("invalid crate name `{text}`: use ASCII letters, digits, `-`, and `_`{start}");
        self.push(self.error("SR1005", span, message, "invalid name"));
        false
    }

    pub(super) fn version(&mut self, text: &str, span: Span) -> Option<Version> {
        Version::parse(text)
            .map_err(|error| {
                let message = format!("invalid version `{text}`: {}", error.message());
                self.push(self.error("SR1003", span, message, "invalid version"));
            })
            .ok()
    }

    /// The key `what` with a Rust release, `"1.85"` or `"1.85.0"`, which [`crate::resolve::release`] reads, as Cargo reads
    /// `rust-version`: a part has no leading zero, and fits in 64 bits.
    pub(super) fn release(&mut self, what: &str, text: &str, span: Span) -> bool {
        let valid = rust_release(text).is_some();
        if !valid {
            let message = format!("`{what}` is a Rust release such as \"1.85\", found `{text}`");
            self.push(self.error("SR1003", span, message, "invalid release"));
        }
        valid
    }

    /// `keywords` or `categories`: distinct strings. The rules of a registry apply at `sr package` ([`refused`]).
    pub(super) fn listing(&mut self, node: &'d Node<'a>, what: &str) -> Option<Vec<String>> {
        let items = self.strings(node, what)?;
        self.distinct(&items, format_args!("`{what}`"));
        Some(super::manifest::texts(items))
    }

    /// `include` or `exclude`: patterns of a `.gitignore`, which select the files of `sr package`. A line that Git takes
    /// for no pattern is an error, because a file that it should keep out reaches the registry.
    pub(super) fn patterns(&mut self, node: &'d Node<'a>, what: &str) -> Option<Vec<String>> {
        let items = self.strings(node, what)?;
        for (text, span) in &items {
            let why = match Pattern::parse(text) {
                Ok(Some(_)) => continue,
                Ok(None) => "it is blank or a comment, or has an empty name, `.`, or `..`, so it matches no path",
                Err(why) => why,
            };
            let message = format!("`{text}` in `{what}` is no pattern of a `.gitignore`: {why}");
            self.push(self.error("SR1003", *span, message, "invalid pattern"));
        }
        Some(super::manifest::texts(items))
    }

    pub(super) fn requirement_text(&mut self, text: &str, span: Span) -> Option<VersionReq> {
        VersionReq::parse(text)
            .map_err(|error| {
                let message = format!("invalid version requirement `{text}`: {}", error.message());
                self.push(self.error("SR1003", span, message, "invalid requirement"));
            })
            .ok()
    }

    pub(super) fn error(&self, code: &'static str, span: Span, message: String, label: &str) -> Diagnostic {
        Diagnostic::error(code, message)
            .with_source(self.file, self.text)
            .label(span.range(), label)
    }

    pub(super) fn push(&mut self, error: Diagnostic) {
        self.errors.push(error);
    }
}

/// The rule of a registry for each entry of a list of publication keys, and the text that explains it.
type Rule = (fn(&str) -> bool, &'static str);

/// A keyword: at most 20 ASCII letters, digits, `_`, `-`, and `+`, which starts with a letter, as crates.io takes it.
const KEYWORD: Rule = (
    |text| {
        text.len() <= 20
            && text.bytes().next().is_some_and(|byte| byte.is_ascii_alphabetic())
            && text
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'+'))
    },
    "it has at most 20 ASCII letters, digits, `_`, `-`, and `+`, and starts with a letter",
);

/// A category slug: lower-case ASCII letters, digits, and `-`, with `::` between two parts, as crates.io names it.
const SLUG: Rule = (
    |text| {
        text.split("::").all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-'))
        })
    },
    "a slug has lower-case ASCII letters, digits, and `-`, with `::` between two parts",
);

/// SR1004 for missing publication metadata. SR1003 for each publication key of the package `name` that a registry refuses:
/// more than 5 keywords or categories, an entry of another form, or a `homepage` or `documentation` that is no `http` or
/// `https` URL. `sr package` and `sr publish` apply these rules, as crates.io applies them at publication. The read does
/// not, so each manifest that Cargo builds reads.
pub(crate) fn refused(name: &str, package: &super::Package) -> Vec<Diagnostic> {
    let mut messages = Vec::new();
    for (what, items, (rule, why)) in [
        ("keywords", &package.keywords, KEYWORD),
        ("categories", &package.categories, SLUG),
    ] {
        if items.len() > 5 {
            messages.push(format!(
                "`{what}` of `{name}` holds {} entries, and a registry takes at most 5",
                items.len()
            ));
        }
        let invalid = items.iter().filter(|text| !rule(text));
        messages.extend(invalid.map(|text| format!("`{text}` cannot be in `{what}` of `{name}`: {why}")));
    }
    for (what, url) in [
        ("homepage", &package.homepage),
        ("documentation", &package.documentation),
    ] {
        if let Some(text) = url
            && crate::sys::net::client::Url::parse(text).is_err()
        {
            messages.push(format!(
                "`{what}` of `{name}` must be an `http` or `https` URL, found `{text}`"
            ));
        }
    }
    let missing = [
        ("version", package.version.is_none()),
        (
            "license or license-file",
            package.license.as_deref().is_none_or(|value| value.trim().is_empty())
                && package
                    .license_file
                    .as_deref()
                    .is_none_or(|value| value.trim().is_empty()),
        ),
        (
            "description",
            package
                .description
                .as_deref()
                .is_none_or(|value| value.trim().is_empty()),
        ),
    ];
    missing
        .into_iter()
        .filter(|(_, missing)| *missing)
        .map(|(field, _)| Diagnostic::error("SR1004", format!("publication of `{name}` requires {field}")))
        .chain(
            messages.into_iter().map(|message| {
                Diagnostic::error("SR1003", message).note("a registry refuses the package with this value")
            }),
        )
        .collect()
}

/// ASCII letters, digits, `-`, and `_`, starting with a letter, at most 64
/// bytes.
pub(crate) fn is_name(text: &str) -> bool {
    is_crate_name(text, true) && !text.starts_with('_')
}

/// A crate name, as rustc and Cargo accept: ASCII letters, digits, `-`, and `_`, at most 64 bytes. A `library` starts
/// with a letter or `_`, because other crates use its name in their code. Another crate can start with a digit.
pub(crate) fn is_crate_name(text: &str, library: bool) -> bool {
    (1..=64).contains(&text.len())
        && (!library || text.starts_with(|c: char| c == '_' || c.is_ascii_alphabetic()))
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

/// A target name: ASCII letters, digits, `-`, `_`, and `.`, and not a target file (`.json`).
pub(super) fn target_name(text: &str) -> bool {
    !text.is_empty()
        && !text.ends_with(".json")
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

/// A feature name, by the rule of Cargo: a Unicode identifier that can also start with an ASCII digit and hold `-`, `+`
/// and `.`. A registry takes only the names in ASCII.
pub(super) fn feature_name(text: &str) -> bool {
    text.starts_with(|c: char| c.is_ascii_digit() || rsc_syntax::is_identifier_start(c))
        && text
            .chars()
            .all(|c| matches!(c, '-' | '+' | '.') || rsc_syntax::is_identifier_continue(c))
}

/// The TOML value of `node` as JSON, as `cargo metadata` gives `[package.metadata]`: each table in the order of the
/// manifest, and a datetime in the object form of the `toml` crate of Cargo.
pub(super) fn json(document: &Document<'_>, node: &Node<'_>) -> String {
    let mut w = Writer::new();
    put(&mut w, document, node);
    w.finish()
}

/// The reader of the JSON object `text`, such as a table that [`json()`] writes, at the value of the key path `path`.
/// `None` when the object holds no value there.
pub(super) fn json_at<'t>(text: &'t str, path: &[&str]) -> Option<json::Reader<'t>> {
    let mut reader = json::Reader::new(text.as_bytes()).ok()?;
    for name in path {
        (reader.next_event().ok()? == Some(Event::ObjectStart)).then_some(())?;
        while reader.next_key()?? != *name {
            reader.skip_value().ok()?;
        }
    }
    Some(reader)
}

/// Writes the TOML value of `node` as JSON.
fn put(w: &mut Writer, document: &Document<'_>, node: &Node<'_>) {
    match &node.value {
        Value::String(text) => w.string(text),
        Value::Integer(value) => w.i64(*value),
        Value::Float(value) => {
            if w.f64(*value).is_err() {
                w.null();
            }
        }
        Value::Boolean(value) => w.bool(*value),
        Value::Datetime(datetime) => {
            w.object_start();
            w.key("$__toml_private_datetime");
            w.display(datetime);
            w.object_end();
        }
        Value::Array(array) => {
            w.array_start();
            document.items(array).for_each(|item| put(w, document, item));
            w.array_end();
        }
        Value::Table(table) => {
            w.object_start();
            for (key, value) in document.entries(table) {
                w.key(&key.name);
                put(w, document, value);
            }
            w.object_end();
        }
    }
}
