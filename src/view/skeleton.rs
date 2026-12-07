//! The skeleton of a project: the files that `sr build --deps` reads, which `sr query --view skeleton` writes. A
//! container build copies them into the layer of its third-party units. So the layer stays while only first-party
//! sources and the keys that no third-party unit reads change.

use std::fmt::Write as _;

use crate::format::toml::{self, Document, Node, Value};

/// The keys of a manifest that no third-party unit reads, by their path: the facts of a registry page, the files of a
/// package, the edition of the first-party crates, their lints, and the settings of `sr test`.
const DROPPED: &[&[&str]] = &[
    &["lints"],
    &["test"],
    &["package", "version"],
    &["package", "publish"],
    &["package", "edition"],
    &["package", "default-run"],
    &["package", "license"],
    &["package", "license-file"],
    &["package", "description"],
    &["package", "repository"],
    &["package", "homepage"],
    &["package", "documentation"],
    &["package", "keywords"],
    &["package", "categories"],
    &["package", "include"],
    &["package", "exclude"],
    &["package", "readme"],
    &["package", "metadata"],
    &["workspace", "version"],
    &["workspace", "publish"],
    &["workspace", "edition"],
    &["workspace", "license"],
    &["workspace", "description"],
    &["workspace", "repository"],
    &["workspace", "homepage"],
    &["workspace", "documentation"],
    &["workspace", "keywords"],
    &["workspace", "categories"],
    &["workspace", "include"],
    &["workspace", "exclude"],
    &["workspace", "metadata"],
];

/// The manifest `text` with each key of `DROPPED` left out, in one form: each key in byte order, the values of the
/// root first, and then one `[header]` for each table of the root, with each value of it inline. Comments and layout
/// go. So two manifests that differ only in what a third-party unit does not read give equal bytes.
///
/// # Errors
///
/// The error of a text that is no TOML.
pub fn manifest(text: &str) -> Result<String, toml::Error> {
    let document = toml::parse(text.as_bytes())?;
    let mut out = String::new();
    let entries = sorted(&document, document.root(), &[]);
    for (name, node) in &entries {
        if !matches!(node.value, Value::Table(_)) {
            let _infallible = writeln!(out, "{} = {}", toml::key(name), inline(&document, text, node));
        }
    }
    for (name, node) in &entries {
        let Value::Table(table) = &node.value else {
            continue;
        };
        if !out.is_empty() {
            out.push('\n');
        }
        let _infallible = writeln!(out, "[{}]", toml::key(name));
        for (key, node) in sorted(&document, table, &[name]) {
            let _infallible = writeln!(out, "{} = {}", toml::key(key), inline(&document, text, node));
        }
    }
    Ok(out)
}

/// The entries of `table` at the path `path` that [`DROPPED`] keeps, in byte order of their keys.
fn sorted<'d>(document: &'d Document<'_>, table: &'d toml::Table<'_>, path: &[&str]) -> Vec<(&'d str, &'d Node<'d>)> {
    let mut entries: Vec<(&str, &Node<'_>)> = (document.entries(table))
        .map(|(key, node)| (&*key.name, node))
        .filter(|(name, _)| !DROPPED.iter().any(|dropped| dropped.split_last() == Some((name, path))))
        .collect();
    entries.sort_unstable_by_key(|&(name, _)| name);
    entries
}

/// The value of `node` in the source `text` as one inline TOML value. A float and a date keep the text of their source.
fn inline(document: &Document<'_>, text: &str, node: &Node<'_>) -> String {
    match &node.value {
        Value::String(value) => toml::quote(value),
        Value::Integer(value) => value.to_string(),
        Value::Boolean(value) => value.to_string(),
        Value::Float(_) | Value::Datetime(_) => text.get(node.span.range()).unwrap_or_default().to_owned(),
        Value::Array(array) => {
            let items: Vec<String> = (document.items(array))
                .map(|item| inline(document, text, item))
                .collect();
            format!("[{}]", items.join(", "))
        }
        Value::Table(table) => {
            let entries: Vec<String> = (sorted(document, table, &["*"]).into_iter())
                .map(|(key, node)| format!("{} = {}", toml::key(key), inline(document, text, node)))
                .collect();
            match entries.is_empty() {
                true => "{}".to_owned(),
                false => format!("{{ {} }}", entries.join(", ")),
            }
        }
    }
}
