//! Edits for task runners that invoke a Cargo command with a native equivalent.

use std::{ops::Range, path::Path};

use crate::format::toml::{self, Value};

/// Whether the census entry names a task file with editable commands.
pub(crate) fn recipe(path: &str) -> bool {
    matches!(
        Path::new(path).file_name().and_then(|name| name.to_str()),
        Some("justfile" | "Makefile.toml")
    )
}

/// Replaces only literal command names. A script, an argument, and an unsupported option keep their bytes.
pub(crate) fn fix_recipe(path: &str, bytes: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(bytes).ok()?;
    let mut replacements = Vec::new();
    if Path::new(path).ends_with("justfile") {
        just(text, &mut replacements);
    } else {
        let document = toml::parse(bytes).ok()?;
        let tasks = document.table(document.root(), "tasks").ok()??;
        for (_, task) in document.entries(tasks) {
            let Value::Table(task) = &task.value else { continue };
            let Some(command) = document.get(task, "command") else {
                continue;
            };
            let Some(args) = document.array(task, "args").ok().flatten() else {
                continue;
            };
            if document.string(task, "command").ok().flatten() == Some("cargo")
                && equivalent(document.items(args).map(|node| match &node.value {
                    Value::String(arg) => arg.as_ref(),
                    _ => "",
                }))
            {
                replacements.push(command.span.range());
            }
        }
    }
    if replacements.is_empty() {
        return None;
    }
    replacements.sort_unstable_by_key(|range| range.start);
    let mut result = text.to_owned();
    for range in replacements.into_iter().rev() {
        let name = match text.as_bytes()[range.start] {
            b'\'' => "'sr'",
            b'"' => "\"sr\"",
            _ => "sr",
        };
        result.replace_range(range, name);
    }
    Some(result)
}

/// A plain shell recipe can run Cargo. A script or a continuation can contain the same text as data.
fn just(text: &str, edits: &mut Vec<Range<usize>>) {
    if ["'''", "\"\"\"", "```"]
        .iter()
        .any(|delimiter| text.contains(delimiter))
        || text.lines().any(|line| {
            !line.starts_with([' ', '\t', '#'])
                && (line.contains(['\'', '"', '`'])
                    || line.starts_with("set shell")
                    || line.starts_with("set windows-shell")
                    || line.starts_with("[script"))
        })
    {
        return;
    }
    let mut offset = 0;
    let mut recipe = false;
    let mut begin = 0;
    for line in text.split_inclusive('\n') {
        let body = line.trim_end_matches(['\r', '\n']);
        let at = offset;
        offset += line.len();
        if body.is_empty() {
            continue;
        }
        let command = body.trim_start_matches([' ', '\t']);
        if body.len() == command.len() {
            recipe = body.split_once(':').is_some_and(|(name, rest)| {
                !rest.starts_with('=')
                    && !name.is_empty()
                    && name
                        .trim_start_matches('@')
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
            });
            begin = edits.len();
            continue;
        }
        if !recipe || command.starts_with('#') && !command.starts_with("#!") {
            continue;
        }
        if command.starts_with("#!") || command.contains("<<") || command.contains(['\\', '\'', '"', '`']) {
            edits.truncate(begin);
            recipe = false;
            continue;
        }
        let command = command.trim_start_matches(['@', '-']);
        let mut words = command.split_ascii_whitespace();
        if words.next() == Some("cargo") && equivalent(words) {
            let first = at + body.len() - command.len();
            edits.push(first..first + "cargo".len());
        }
    }
}

/// Only these literal Cargo options have the same meaning for the native command.
fn equivalent<'a>(mut words: impl Iterator<Item = &'a str>) -> bool {
    let Some(verb @ ("build" | "check" | "test" | "run" | "doc" | "fmt")) = words.next() else {
        return false;
    };
    if verb == "fmt" {
        return words.all(|word| word == "--check");
    }
    while let Some(word) = words.next() {
        match word {
            "--locked" | "--offline" | "--release" | "-r" | "--all-features" | "--no-default-features" => {}
            "--workspace" if verb != "run" => {}
            "-p" | "--package" | "--target" | "--profile" | "-F" | "--features" => {
                if !words.next().is_some_and(|value| {
                    !value.is_empty()
                        && !value.starts_with('-')
                        && value
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"_-.,/".contains(&b))
                }) {
                    return false;
                }
            }
            _ => return false,
        }
    }
    true
}
