//! Configuration (overview §12.5). Project intent is in `subrosa.toml`. Machine policy is in one config file for each
//! user, at one documented path for each OS. Each key is a row of the surface table that names its environment
//! variable. Each key is a machine key. A value comes from these sources, from lowest to highest precedence:
//! - the default
//! - the machine config file
//! - the environment variable of the key
//! - `--set <key>=<value>`
//!
//! `--set` also takes each key of the root `subrosa.toml`, with a value of TOML ([`Overrides`]). It changes the project of
//! one run, and no file.
//!
//! Nothing walks directories to find more files.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use crate::{
    cli::surface::SURFACE,
    diagnostic::{Diagnostic, closest},
    digest::Sink,
    engine::{Cx, Failure, Query, inputs::Env},
    format::{
        credential,
        state::{Decoder, Persist, Writer, persist},
        toml::{self, TableKind, Value},
    },
    model::hash::FastMap,
};

/// Where an effective value came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Origin {
    /// The built-in default.
    Default,
    /// The machine config file.
    File(PathBuf),
    /// An environment variable.
    Env(String),
    /// `--set` on the command line.
    Set,
    /// The default of the host in place of its first choice, which the host refused for this reason.
    Fallback(String),
}

/// One key's effective value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Setting {
    /// The key.
    pub key: String,
    /// Its value.
    pub value: String,
    /// Where the value came from.
    pub origin: Origin,
}

impl Setting {
    /// The value as TOML. That of a key of the root manifest is TOML already.
    #[must_use]
    pub fn toml(&self) -> String {
        match known(&self.key) {
            Some(_) => format!("{:?}", self.value),
            None => self.value.clone(),
        }
    }

    /// Whether the setting gives a credential to the code of a build: an entry of `[env]` with the name of one.
    #[must_use]
    pub fn credential(&self) -> bool {
        declared(&self.key, &self.value)
            .is_ok_and(|(path, _)| matches!(&*path, [table, name] if table == "env" && credential::named(name)))
    }
}

/// Each variable that configuration reads: that of each key, and those of the user directories.
pub(crate) fn variables() -> impl Iterator<Item = &'static str> {
    (SURFACE.keys.iter().filter_map(|key| key.env))
        .chain(["HOME", "XDG_CONFIG_HOME", "XDG_CACHE_HOME", "APPDATA", "LOCALAPPDATA"])
        .chain(crate::sys::net::client::Proxies::VARIABLES)
}

/// The path of the machine config file on this OS, from the user directories in
/// `env`. `None` when they are not set.
#[must_use]
pub fn file(env: &FastMap<String, String>) -> Option<PathBuf> {
    user_dir(env, Dir::Config).map(|dir| dir.join(crate::NAME).join("config.toml"))
}

enum Dir {
    Config,
    Cache,
}

/// The config or cache directory of the user:
/// - macOS: `~/Library/Application Support` and `~/Library/Caches`
/// - Windows: `%APPDATA%` and `%LOCALAPPDATA%`
/// - other systems: `$XDG_CONFIG_HOME` (`~/.config`) and `$XDG_CACHE_HOME`
///   (`~/.cache`)
fn user_dir(env: &FastMap<String, String>, dir: Dir) -> Option<PathBuf> {
    let var = |name: &str| env.get(name).filter(|value| !value.is_empty()).map(PathBuf::from);
    if cfg!(windows) {
        return var(match dir {
            Dir::Config => "APPDATA",
            Dir::Cache => "LOCALAPPDATA",
        });
    }
    let home = var("HOME");
    if cfg!(target_os = "macos") {
        let sub = match dir {
            Dir::Config => "Library/Application Support",
            Dir::Cache => "Library/Caches",
        };
        return home.map(|home| home.join(sub));
    }
    match dir {
        Dir::Config => var("XDG_CONFIG_HOME").or_else(|| home.map(|home| home.join(".config"))),
        Dir::Cache => var("XDG_CACHE_HOME").or_else(|| home.map(|home| home.join(".cache"))),
    }
}

/// The source names for generated files when the machine has no preference.
pub(crate) const GENERATED_PATHS: &str = "versioned";

/// The default of `key`, if it has one here.
fn default(key: &str, env: &FastMap<String, String>) -> Option<String> {
    match key {
        "store" => user_dir(env, Dir::Cache).map(|dir| dir.join(crate::NAME).display().to_string()),
        "generated-paths" => Some(GENERATED_PATHS.to_owned()),
        "index" => Some("https://index.crates.io/".to_owned()),
        "dist" => Some("https://static.rust-lang.org/dist".to_owned()),
        "releases" => Some(format!("{}/releases", crate::REPOSITORY)),
        _ => None,
    }
}

/// The effective value of each key: defaults, then `file` (its path and text),
/// then environment variables, then `set`.
///
/// # Errors
///
/// SR1016 for an unknown key or a value that is not a string. SR1001 when the
/// file is not valid TOML.
pub fn settings(
    file: Option<(&Path, &str)>,
    env: &FastMap<String, String>,
    set: &[(String, String)],
) -> Result<Vec<Setting>, Vec<Diagnostic>> {
    let mut settings: Vec<Setting> = (SURFACE.keys.iter())
        .filter_map(|key| {
            Some(Setting {
                key: key.name.to_owned(),
                value: default(key.name, env)?,
                origin: Origin::Default,
            })
        })
        .collect();
    let mut errors = Vec::new();
    if let Some((path, text)) = file {
        let name = path.display().to_string();
        let document = super::discover::parse(&name, text).map_err(|error| vec![error])?;
        // Each key of a table `[registries.<name>]`, as its key `registries.<name>.<field>`, and each key of the table
        // `[toolchains]`, as its key `toolchains.<name>`.
        let mut entries = Vec::new();
        for (key, node) in document.entries(document.root()) {
            match (&*key.name, &node.value) {
                ("registries", Value::Table(registries)) => {
                    for (registry, node) in document.entries(registries) {
                        match &node.value {
                            Value::Table(table) => entries.extend((document.entries(table)).map(|(field, node)| {
                                (format!("registries.{}.{}", registry.name, field.name), field.span, node)
                            })),
                            _ => entries.push((format!("registries.{}", registry.name), registry.span, node)),
                        }
                    }
                }
                ("toolchains", Value::Table(toolchains)) => entries.extend(
                    (document.entries(toolchains))
                        .map(|(name, node)| (format!("toolchains.{}", name.name), name.span, node)),
                ),
                _ => entries.push((key.name.to_string(), key.span, node)),
            }
        }
        for (key, span, node) in entries {
            let error = |message: String, label: &str| {
                Diagnostic::error("SR1016", message)
                    .with_source(&name, text)
                    .label(span.range(), label)
            };
            match (known(&key), &node.value) {
                (Some(_), Value::String(value)) => {
                    set_value(&mut settings, &key, value.to_string(), Origin::File(path.to_path_buf()));
                }
                (Some(_), _) => errors.push(error(format!("`{key}` takes a string"), "not a string")),
                (None, _) => {
                    let machine = SURFACE.keys.iter().map(|key| key.name);
                    errors.push(error(format!("unknown key `{key}`"), "unknown").help(suggest(&key, machine)));
                }
            }
        }
    }
    for key in SURFACE.keys {
        if let Some((var, value)) = key.env.and_then(|var| Some((var, env.get(var)?))) {
            set_value(&mut settings, key.name, value.clone(), Origin::Env(var.to_owned()));
        }
    }
    if let Err(mut found) = apply(&mut settings, set) {
        errors.append(&mut found);
    }
    if errors.is_empty() { Ok(settings) } else { Err(errors) }
}

/// Applies `--set` overrides to `settings`. A key of the root manifest keeps the TOML text of its value.
///
/// # Errors
///
/// SR1016 for each unknown key, and for a key of the manifest whose value is no value of TOML.
pub fn apply(settings: &mut Vec<Setting>, set: &[(String, String)]) -> Result<(), Vec<Diagnostic>> {
    let mut errors = Vec::new();
    for (name, value) in set {
        match known(name) {
            Some(_) => set_value(settings, name, value.clone(), Origin::Set),
            None => match declared(name, value) {
                Ok((path, value)) => {
                    let path: Vec<String> = path.iter().map(|name| toml::key(name)).collect();
                    set_value(settings, &path.join("."), value, Origin::Set);
                }
                Err(error) => errors.push(error),
            },
        }
    }
    if errors.is_empty() { Ok(()) } else { Err(errors) }
}

/// The key of the root manifest that `--set <name>=<value>` gives: each name on its path, and the TOML text of its
/// value.
///
/// # Errors
///
/// SR1016 for a key that no root manifest has, and for a text that is no key and value of TOML.
fn declared(name: &str, value: &str) -> Result<(Vec<String>, String), Diagnostic> {
    // The option splits at its first `=`, which can be in a quoted name, such as `target."cfg(target_os=\"linux\")"`.
    let text = format!("{name}={value}");
    let invalid = || {
        let error = Diagnostic::error("SR1016", format!("`--set {text}` is not one key and one value of TOML"));
        match value.chars().all(|c| c.is_alphanumeric() || "-_./+".contains(c)) {
            true => error.help(format!(
                "write a text in quotes: `--set '{name}={}'`",
                toml::quote(value)
            )),
            false => error,
        }
    };
    let document = toml::parse(text.as_bytes()).map_err(|_| invalid())?;
    let (mut path, mut table) = (Vec::new(), document.root());
    let value = loop {
        let mut entries = document.entries(table);
        let (Some((key, node)), None) = (entries.next(), entries.next()) else {
            return Err(invalid());
        };
        path.push(key.name.to_string());
        match &node.value {
            Value::Table(held) if held.kind == TableKind::Dotted => table = held,
            Value::Table(held) if held.kind != TableKind::Inline => return Err(invalid()),
            _ => break text.get(node.span.range()).unwrap_or_default().to_owned(),
        }
    };
    let top = super::manifest::TOP.iter().map(|key| key.name);
    if !top.clone().any(|top| top == path[0]) {
        let names = SURFACE.keys.iter().map(|key| key.name).chain(top);
        return Err(Diagnostic::error("SR1016", format!("`--set {name}`: no such key")).help(suggest(name, names)));
    }
    Ok((path, value))
}

/// The options of `set` that give a key of the machine.
pub(crate) fn machine_keys(set: &[(String, String)]) -> Vec<(String, String)> {
    (set.iter())
        .filter(|(name, _)| known(name).is_some())
        .cloned()
        .collect()
}

/// The name of each option of `set` that gives a key of the root manifest.
pub(crate) fn manifest_keys(set: &[(String, String)]) -> impl Iterator<Item = &str> {
    (set.iter())
        .filter(|(name, _)| known(name).is_none())
        .map(|(name, _)| name.as_str())
}

/// Refuses each key of the root manifest among `set`, for the reason `why`.
///
/// # Errors
///
/// SR1016 for each such key.
pub(crate) fn no_manifest_keys(set: &[(String, String)], why: &str) -> Result<(), Vec<Diagnostic>> {
    let errors: Vec<Diagnostic> = manifest_keys(set)
        .map(|name| Diagnostic::error("SR1016", format!("`--set {name}`: {why}")))
        .collect();
    if errors.is_empty() { Ok(()) } else { Err(errors) }
}

/// The setting of `key` among `settings`, with its origin.
#[must_use]
pub fn setting<'s>(settings: &'s [Setting], key: &str) -> Option<&'s Setting> {
    settings.iter().find(|setting| setting.key == key)
}

/// The value of `key` among `settings`.
#[must_use]
pub fn value<'s>(settings: &'s [Setting], key: &str) -> Option<&'s str> {
    setting(settings, key).map(|setting| setting.value.as_str())
}

/// The place in the surface of the key that `name` writes. Accepts a named key, `registries.<name>.<field>`, or
/// `toolchains.<name>`. Names use ASCII letters, digits, `-`, `_`, and `.`.
fn known(name: &str) -> Option<usize> {
    let toolchain = |text: &str| {
        !text.is_empty() && (text.bytes()).all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
    };
    SURFACE.keys.iter().position(|key| match key.name.split_once("<name>") {
        None => key.name == name,
        Some(("registries.", field)) => (name.strip_prefix("registries."))
            .and_then(|rest| rest.strip_suffix(field))
            .is_some_and(super::read::is_name),
        Some((prefix, _)) => name.strip_prefix(prefix).is_some_and(toolchain),
    })
}

/// The value of the key `registries.<registry>.<field>` among `settings`.
#[must_use]
pub fn registry<'s>(settings: &'s [Setting], registry: &str, field: &str) -> Option<&'s str> {
    value(settings, &format!("registries.{registry}.{field}"))
}

/// The name of each registry that a key `registries.<name>.<field>` of `settings` names, in their order.
#[must_use]
pub fn registries(settings: &[Setting]) -> Vec<&str> {
    let mut names: Vec<&str> = (settings.iter())
        .filter_map(|setting| setting.key.strip_prefix("registries.")?.split_once('.'))
        .map(|(name, _)| name)
        .collect();
    names.dedup();
    names
}

fn suggest(name: &str, names: impl Iterator<Item = &'static str> + Clone) -> String {
    match closest(name, names.clone()) {
        Some(close) => format!("did you mean `{close}`?"),
        None => format!("the keys are: {}", names.collect::<Vec<_>>().join(", ")),
    }
}

/// Sets the key `name` to `value`, in the order of the surface. The keys of the root manifest come last.
pub(crate) fn set_value(settings: &mut Vec<Setting>, name: &str, value: String, origin: Origin) {
    settings.retain(|setting| setting.key != name);
    settings.push(Setting {
        key: name.to_owned(),
        value,
        origin,
    });
    settings.sort_by_cached_key(|setting| (known(&setting.key).unwrap_or(usize::MAX), setting.key.clone()));
}

/// The effective value of each machine key in one operation, which the operation lends to the engine for [`Machine`].
#[derive(Clone, Debug)]
pub struct Settings(pub Vec<Setting>);

/// The value of one machine key, by its name, in the [`Settings`] that the operation lent: the default, the config
/// file, the environment, then `--set`. It has no stamp, so each run reads it again, and a new value reaches each fact
/// that reads the key. `None` for a key with no value, and in a run that lent no settings.
#[derive(Debug)]
pub struct Machine;

impl Query for Machine {
    const NAME: &'static str = "Machine";
    const INPUT: bool = true;
    type Key = String;
    type Value = Option<String>;

    async fn compute(cx: &mut Cx<'_>, key: &String) -> Result<Option<String>, Failure> {
        let settings = cx.lent::<Settings>();
        Ok(settings.and_then(|settings| value(&settings.0, key)).map(str::to_owned))
    }
}

/// Each key that `--set` gives to the manifest of a workspace root in the [`Settings`] that the operation lent, in their
/// order: the names on its path, and the TOML text of its value. It has no stamp, as [`Machine`] has none.
#[derive(Debug)]
pub struct Overrides;

impl Query for Overrides {
    const NAME: &'static str = "Overrides";
    const INPUT: bool = true;
    type Key = Arc<Path>;
    type Value = Vec<(Vec<String>, String)>;

    async fn compute(cx: &mut Cx<'_>, _root: &Arc<Path>) -> Result<Self::Value, Failure> {
        let settings = cx.lent::<Settings>();
        Ok((settings.iter().flat_map(|settings| &settings.0))
            .filter(|setting| known(&setting.key).is_none())
            .filter_map(|setting| declared(&setting.key, &setting.value).ok())
            .collect())
    }
}

/// The text of the root manifest `text` with each key of `overrides`. A text that does not parse comes back as it is,
/// because its parse gives the error.
///
/// # Errors
///
/// SR1016 for a key that holds tables, which one value cannot replace.
pub(super) fn overridden(text: &str, overrides: &[(Vec<String>, String)]) -> Result<String, Vec<Diagnostic>> {
    let mut text = text.to_owned();
    for (path, value) in overrides {
        let path: Vec<&str> = path.iter().map(String::as_str).collect();
        let Some((name, table)) = path.split_last() else {
            continue;
        };
        match toml::edit::set(&text, table, name, value) {
            Ok(edited) => text = edited,
            Err(toml::edit::Refused::Invalid) => return Ok(text),
            Err(_) => {
                let message = format!("`--set {}`: the manifest gives it as a table", path.join("."));
                return Err(vec![
                    Diagnostic::error("SR1016", message).help("set each key of the table"),
                ]);
            }
        }
    }
    Ok(text)
}

/// The machine configuration as the engine sees it: the config file at the
/// key's path, and the environment variables that set keys or locate
/// defaults. `--set` is applied by the caller, since it lasts one run.
#[derive(Debug)]
pub struct Config;

impl Query for Config {
    const NAME: &'static str = "Config";
    type Key = Option<PathBuf>;
    type Value = Vec<Setting>;

    async fn compute(cx: &mut Cx<'_>, path: &Option<PathBuf>) -> Result<Vec<Setting>, Failure> {
        let mut env = FastMap::default();
        for name in variables() {
            if let Some(value) = &*cx.get::<Env>(&name.to_owned()).await? {
                env.insert(name.to_owned(), value.clone());
            }
        }
        let Some(path) = path else {
            return settings(None, &env, &[]);
        };
        let bytes = cx.read(path).await?;
        let path = path.clone();
        cx.compute(bytes.as_ref().map_or(0, |bytes| bytes.len()), move || {
            let text = match &bytes {
                Some(bytes) => Some(text(&path, bytes)?),
                None => None,
            };
            settings(text.map(|text| (path.as_path(), text)), &env, &[])
        })
        .await
    }
}

/// The bytes of a config file as text.
///
/// # Errors
///
/// SR1001, naming the file, when they are not UTF-8.
pub fn text<'b>(path: &Path, bytes: &'b [u8]) -> Result<&'b str, Vec<Diagnostic>> {
    std::str::from_utf8(bytes).map_err(|error| {
        vec![Diagnostic::error(
            "SR1001",
            format!("cannot read `{}`: {error}", path.display()),
        )]
    })
}

impl Persist for Origin {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        match self {
            Self::Default => e.tag(0),
            Self::File(path) => {
                e.tag(1);
                path.encode(e);
            }
            Self::Env(name) => {
                e.tag(2);
                name.encode(e);
            }
            Self::Set => e.tag(3),
            Self::Fallback(reason) => {
                e.tag(4);
                reason.encode(e);
            }
        }
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        match d.u8()? {
            0 => Some(Self::Default),
            1 => Some(Self::File(PathBuf::decode(d)?)),
            2 => Some(Self::Env(String::decode(d)?)),
            3 => Some(Self::Set),
            4 => Some(Self::Fallback(String::decode(d)?)),
            _ => None,
        }
    }
}

persist!(Setting { key, value, origin });
