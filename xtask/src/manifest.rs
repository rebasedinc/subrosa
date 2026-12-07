//! Lookups in TOML files (manifests, the toolchain pin, tool configuration)
//! with subrosa's own reader.

use std::{fs, path::Path};

use subrosa::format::toml::{self, Document, Table, TypeMismatch, Value};

use crate::run::{named, root};

/// Each member of the main workspace but the root takes the lints of the root, so its `subrosa.toml` holds no
/// `[lints]`.
pub(crate) fn inherited_lints() -> Result<(), String> {
    eprintln!("── member lints");
    let members = read(&root().join("Cargo.toml"), |document| {
        let workspace = keyed(document.table(document.root(), "workspace"), "workspace")?;
        let members = workspace.map(|workspace| strings(document, workspace, "members"));
        (members.transpose()?.flatten()).ok_or_else(|| "no `members` in [workspace]".to_owned())
    })?;
    members.iter().filter(|member| *member != ".").try_for_each(|member| {
        read(&root().join(member).join("subrosa.toml"), |document| {
            match document.get(document.root(), "lints") {
                Some(_) => Err("remove [lints], so that the member takes the lints of the root".to_owned()),
                None => Ok(()),
            }
        })
    })
}

/// Parses the TOML file at `path` and reads what `read` needs from it.
/// Errors name the file.
pub(crate) fn read<T>(path: &Path, read: impl FnOnce(&Document<'_>) -> Result<T, String>) -> Result<T, String> {
    let text = fs::read(path).map_err(named(path))?;
    let document = toml::parse(&text).map_err(named(path))?;
    read(&document).map_err(named(path))
}

/// A typed lookup's result with a type error naming `key` (`read` adds the
/// file).
pub(crate) fn keyed<T>(result: Result<T, TypeMismatch>, key: &str) -> Result<T, String> {
    result.map_err(|error| format!("`{key}`: {error}"))
}

pub(crate) fn strings(document: &Document<'_>, table: &Table<'_>, key: &str) -> Result<Option<Vec<String>>, String> {
    let Some(array) = keyed(document.array(table, key), key)? else {
        return Ok(None);
    };
    document
        .items(array)
        .map(|item| match &item.value {
            Value::String(text) => Ok(text.to_string()),
            other => Err(format!("`{key}`: expected strings, found {}", other.kind())),
        })
        .collect::<Result<_, _>>()
        .map(Some)
}
