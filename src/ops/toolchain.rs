//! Rust installations on this machine. Listing uses a fresh read-only engine without a distribution source.

use super::{
    query::{Answer, Request, Session, machine_of},
    store::{compiler_users, failed},
};
use crate::{
    diagnostic::Diagnostic,
    digest::B3,
    engine::{Engine, Failure},
    format::{lock, toml},
    project::{self, config},
    store::Store,
    sys::{fs::Edit, rt},
    toolchain::{
        self, Selection,
        inventory::{self, Borrowed, Installation},
    },
};
use std::{
    path::{Path, PathBuf},
    process::Command,
};

pub(crate) async fn list(runtime: &rt::Context, request: &Request<'_>) -> Answer<Vec<Installation>> {
    Answer::done(inspect(runtime, request, true).await)
}

async fn inspect(runtime: &rt::Context, request: &Request<'_>, measure: bool) -> Result<Vec<Installation>, Failure> {
    let mut machine = machine_of(runtime, request).await?;
    let mut engine = Engine::new(runtime, request.env.without_tokens());
    let store = machine.store.map(Store::new);
    machine.settings.retain(|setting| setting.key != "dist");
    let mut installs = inventory::inventory(runtime, &mut engine, &machine.settings, store.as_ref()).await?;
    engine.lend(config::Settings(machine.settings.clone()));
    if let Some(store) = store {
        compiler_users(runtime, &store, request.env, &mut installs).await;
        let default = store.toolchains(inventory::default_area(&store).map_err(store_error)?);
        for entry in &mut installs {
            if entry.manifest.is_some() && default.join(entry.path.file_name().unwrap_or_default()).is_file() {
                entry.selected = Some("user default".to_owned());
                entry.retained = true;
            }
        }
        if measure {
            let views = installs
                .iter()
                .filter(|entry| entry.manifest.is_some())
                .map(|entry| entry.path.clone())
                .collect::<Vec<_>>();
            let sizes = runtime
                .blocking(0, move || {
                    let sets = inventory::paths(&store, &views)?;
                    Store::reclaimable(&sets)
                })
                .await
                .map_err(|error| vec![failed(&error)])?;
            for (install, size) in installs
                .iter_mut()
                .filter(|install| install.manifest.is_some())
                .zip(sizes)
            {
                if !install.retained {
                    install.reclaimable = size;
                }
            }
        }
    }
    let here = std::path::absolute(request.start).map_err(|error| vec![failed(&error)])?;
    if !here
        .ancestors()
        .any(|dir| dir.join(crate::MANIFEST).is_file() || dir.join("Cargo.toml").is_file())
    {
        return Ok(installs);
    }
    let root = project::find(runtime, &mut engine, &here).await?;
    let selection = workspace_selection(runtime, &mut engine, &root).await?;
    let borrowed = engine.get::<Borrowed>(runtime, &selection).await?;
    if let Some(path) = borrowed.as_ref() {
        if let Some(entry) = installs.iter_mut().find(|entry| entry.path == *path) {
            let origin = if machine
                .settings
                .iter()
                .any(|setting| setting.key.starts_with("toolchains.") && Path::new(&setting.value) == path)
            {
                "machine configuration"
            } else if selection.rustup.is_some() {
                "Cargo trial"
            } else {
                "rustup matches the lock"
            };
            entry.selected = Some(origin.to_owned());
        }
    } else if let Some(pin) = &selection.pin {
        let matches = installs.iter_mut().filter(|entry| {
            entry.manifest == Some(pin.manifest)
                && selection.std.iter().all(|target| entry.targets.contains(target))
                && selection.components.iter().all(|name| entry.components.contains(name))
        });
        if let Some(entry) = matches.min_by_key(|entry| entry.targets.len() + entry.components.len()) {
            entry.selected = Some(format!("subrosa.lock pins {} to {}", pin.channel, pin.release));
        }
    }
    Ok(installs)
}

/// Select the workspace compiler without writing a Cargo trial or installing a tool.
pub(super) async fn workspace_selection(
    runtime: &rt::Context,
    engine: &mut Engine,
    root: &project::Root,
) -> Result<crate::engine::Value<Selection>, Failure> {
    if root.trial.is_some() {
        engine.get::<project::TrialSelection>(runtime, root).await
    } else {
        engine.get::<project::Selected>(runtime, root).await
    }
}

pub(crate) enum Action<'a> {
    Install(Option<&'a str>),
    User(Option<&'a str>),
    Update,
    Pin(&'a str),
}

pub(crate) struct Change {
    pub(crate) previous: Option<String>,
    pub(crate) release: String,
    pub(crate) channel: String,
    pub(crate) path: PathBuf,
}

/// Resolve explicitly requested releases in a fresh engine. Never cache the head of a moving channel.
async fn distribution(
    runtime: &rt::Context,
    request: &Request<'_>,
    selection: &mut Selection,
    refresh: bool,
) -> Result<Vec<toolchain::Component>, Failure> {
    let mut machine = machine_of(runtime, request).await?;
    let mut engine = Engine::new(runtime, request.env.without_tokens());
    if let Some(dir) = machine.store.clone() {
        engine.share(dir);
    }
    machine.lend(&mut engine, request.env);
    if refresh || selection.pin.is_none() {
        let channel = selection.channel.clone().unwrap_or_else(|| "stable".to_owned());
        if !project::valid_channel(&channel) {
            return Err(vec![Diagnostic::error(
                "SR0004",
                format!("invalid Rust channel `{channel}`"),
            )]);
        }
        selection.pin = Some((*engine.get::<toolchain::Release>(runtime, &channel).await?).clone());
    }
    Ok((*engine.get::<toolchain::Requested>(runtime, selection).await?).clone())
}

pub(crate) async fn change(
    runtime: &rt::Context,
    request: &Request<'_>,
    action: Action<'_>,
    extra: Selection,
    plan: bool,
) -> Answer<Change> {
    let (mut session, start) = match Session::start(runtime, request).await {
        Ok(open) => open,
        Err(errors) => return Answer::failed(errors),
    };
    let mut root = None;
    let result = async {
        let store = Store::new(session.store("install Rust")?);
        let mut selection = if let Action::User(channel) = action {
            let pin = (*session
                .engine
                .get::<inventory::User>(runtime, &store.toolchains("default"))
                .await?)
                .clone();
            let channel = channel
                .map(str::to_owned)
                .or_else(|| pin.as_ref().map(|old| old.channel.clone()))
                .ok_or_else(|| {
                    vec![
                        Diagnostic::error("SR2001", "no user compiler selected")
                            .help("run `sr toolchain default stable`"),
                    ]
                })?;
            Selection {
                channel: Some(channel),
                pin,
                ..Selection::default()
            }
        } else if let Action::Install(Some(channel)) = action {
            Selection {
                channel: Some(channel.to_owned()),
                ..Selection::default()
            }
        } else {
            let found = project::find(runtime, &mut session.engine, &start).await?;
            let found = session.lower(runtime, (&start, request.locked), found).await?;
            root = Some(found.clone());
            (*session.engine.get::<project::Selected>(runtime, &found).await?).clone()
        };
        let old = selection.pin.clone();
        let previous = old.as_ref().map(|pin| pin.release.to_string());
        if let Action::Pin(channel) = action {
            selection.channel = Some(channel.to_owned());
        }
        let updating = matches!(action, Action::Update | Action::User(None));
        if updating && !matches!(selection.channel.as_deref(), None | Some("stable" | "beta")) {
            if matches!(action, Action::User(_)) {
                return Err(vec![
                    Diagnostic::error("SR2001", "the user default pins a Rust release")
                        .help("run `sr toolchain default <channel>` to change the release"),
                ]);
            }
            return Err(vec![
                Diagnostic::error("SR2001", "the project pins a Rust release")
                    .help("run `sr toolchain pin <channel>` to change the release"),
            ]);
        }
        selection.std.extend(extra.std);
        selection.components.extend(extra.components);
        let change = !matches!(action, Action::Install(_));
        let components = distribution(runtime, request, &mut selection, change)
            .await
            .map_err(|mut errors| {
                if change
                    && let (Some(old), Some(new), Some(error)) = (&old, &selection.pin, errors.first_mut())
                    && new != old
                {
                    error.notes.push(format!(
                        "{} keeps {} ({}) after the request for {} ({})",
                        if matches!(action, Action::User(_)) {
                            "the user default"
                        } else {
                            "the project"
                        },
                        old.channel,
                        old.release,
                        new.channel,
                        new.release
                    ));
                }
                errors
            })?;
        let pin = selection
            .pin
            .as_ref()
            .ok_or_else(|| vec![Diagnostic::error("SR2001", "missing Rust release")])?;
        if updating
            && let Some(old) = &old
            && pin.release < old.release
        {
            return Err(vec![Diagnostic::error(
                "SR2004",
                format!(
                    "the distribution offers {} before the locked release {}",
                    pin.release, old.release
                ),
            )]);
        }
        let path = if plan {
            toolchain::held(&store, (None, pin.manifest, &components))
        } else {
            let view = session
                .engine
                .get::<toolchain::Sysroot>(runtime, &(None, pin.manifest, components))
                .await?;
            if matches!(action, Action::User(_)) {
                let (view, pin) = ((*view).clone(), pin.clone());
                runtime
                    .blocking(0, move || inventory::select(&store, &view, &pin, old.as_ref()))
                    .await
                    .map_err(store_error)?;
            } else if change && let Some(root) = &root {
                publish(runtime, &mut session, root, pin, matches!(action, Action::Pin(_))).await?;
            }
            (*view).clone()
        };
        Ok(Change {
            previous,
            channel: pin.channel.clone(),
            release: pin.release.to_string(),
            path,
        })
    }
    .await;
    session
        .answer(runtime, root.as_deref(), request.explain, (result, Vec::new()))
        .await
}

/// Keep all dependency records. The edit journal covers the manifest and compiler record together.
async fn publish(
    runtime: &rt::Context,
    session: &mut Session,
    root: &project::Root,
    pin: &lock::Toolchain,
    change_channel: bool,
) -> Result<(), Failure> {
    let path = root.dir.join(crate::LOCK);
    let invalid = || {
        vec![Diagnostic::error("SR6007", "a compiler change needs a complete project lock").help("run `sr lock` first")]
    };
    let old = session.engine.read(runtime, &path).await?.ok_or_else(invalid)?;
    let Ok(lock::Read::One(mut lock)) = lock::read(&old) else {
        return Err(invalid());
    };
    let mut edits = Vec::new();
    let mut backs = Vec::new();
    let mut add = |path, before: &[u8], after: String| {
        if after.as_bytes() != before {
            let edit = Edit {
                path,
                base: Some(B3::of(before)),
                bytes: Some(after.into_bytes()),
            };
            backs.push(edit.back(Some(before.to_vec())));
            edits.push(edit);
        }
    };
    if change_channel {
        let path = root.dir.join(crate::MANIFEST);
        let before = session.engine.read(runtime, &path).await?.ok_or_else(invalid)?;
        let text = std::str::from_utf8(&before).map_err(|_| invalid())?;
        let after = toml::edit::set(text, &["toolchain"], "channel", &toml::quote(&pin.channel)).map_err(|_| {
            vec![Diagnostic::error(
                "SR1025",
                "cannot edit the Rust channel in `subrosa.toml`",
            )]
        })?;
        add(path, &before, after);
    }
    lock.build = Some(Box::new(pin.clone()));
    let after = lock::write(&lock);
    if lock::read(after.as_bytes()) != Ok(lock::Read::One(lock)) {
        return Err(invalid());
    }
    add(path, &old, after);
    session
        .publish(runtime, root, (edits, "the Rust selection"), Some(backs))
        .await
}

/// Use the same compiler selection as a build. Leave the shell and borrowed installations untouched.
pub(crate) async fn run(
    runtime: &rt::Context,
    request: &Request<'_>,
    tool: &str,
) -> Answer<(Command, Option<crate::sys::fs::Lock>)> {
    let (mut session, start) = match Session::start(runtime, request).await {
        Ok(open) => open,
        Err(errors) => return Answer::failed(errors),
    };
    let mut root = None;
    let result = async {
        let mut selection = match project::find(runtime, &mut session.engine, &start).await {
            Ok(found) => {
                let found = session.lower(runtime, (&start, request.locked), found).await?;
                root = Some(found.clone());
                (*session.engine.get::<project::Selected>(runtime, &found).await?).clone()
            }
            Err(errors) if errors.iter().all(|error| error.code == "SR1001") => {
                let store = Store::new(session.store("run a Rust tool")?);
                let pin = (*session
                    .engine
                    .get::<inventory::User>(runtime, &store.toolchains("default"))
                    .await?)
                    .clone();
                Selection {
                    channel: pin.as_ref().map(|pin| pin.channel.clone()),
                    pin,
                    ..Selection::default()
                }
            }
            Err(errors) => return Err(errors),
        };
        let borrowed = session
            .engine
            .get::<toolchain::inventory::Borrowed>(runtime, &selection)
            .await?;
        let executable = Path::new("bin").join(format!("{tool}{}", std::env::consts::EXE_SUFFIX));
        let mut guard = None;
        let path = if let Some(dir) = borrowed.as_deref().filter(|dir| dir.join(&executable).is_file()) {
            dir.to_path_buf()
        } else {
            let component = if tool == "clippy-driver" || tool == "cargo-clippy" {
                "clippy"
            } else {
                tool
            };
            let local = if borrowed.is_some() && selection.pin.is_none() {
                let compiler = session.engine.get::<toolchain::Find>(runtime, &selection).await?;
                if compiler.release.pre.is_empty() {
                    selection.channel = Some(compiler.release.to_string());
                }
                Some(compiler)
            } else {
                None
            };
            selection.components.push(component.to_owned());
            let components = distribution(runtime, request, &mut selection, false).await?;
            let pin = selection
                .pin
                .ok_or_else(|| vec![Diagnostic::error("SR2001", "missing Rust release")])?;
            if let Some(compiler) = local
                && (compiler.release != pin.release
                    || compiler.identity.field("commit-hash") != Some(pin.commit.as_str()))
            {
                return Err(vec![
                    Diagnostic::error("SR2005", format!("no matching `{component}` for the local compiler"))
                        .help("select a distribution with `sr toolchain pin <channel>`"),
                ]);
            }
            let path = session
                .engine
                .get::<toolchain::Sysroot>(runtime, &(None, pin.manifest, components))
                .await?;
            let store = Store::new(session.store("run a Rust tool")?);
            guard = Some(inventory::running(&store, &path).map_err(store_error)?);
            (*path).clone()
        };
        let bin = path.join("bin");
        let mut command = Command::new(path.join(executable));
        let current = std::env::var_os("PATH").unwrap_or_default();
        let paths = std::env::join_paths(std::iter::once(bin.clone()).chain(std::env::split_paths(&current))).map_err(
            |error| {
                vec![Diagnostic::error(
                    "SR5004",
                    format!("cannot set the tool search path: {error}"),
                )]
            },
        )?;
        command
            .env("PATH", paths)
            .env("RUSTC", bin.join(toolchain::RUSTC))
            .env("RUSTUP_TOOLCHAIN", path);
        Ok((command, guard))
    }
    .await;
    session
        .answer(runtime, root.as_deref(), request.explain, (result, Vec::new()))
        .await
}

pub(crate) enum Cleanup<'a> {
    Keep(&'a str, bool),
    Remove(Option<&'a str>, &'a Selection),
}

#[derive(Default)]
pub(crate) struct Removal {
    pub(crate) items: Vec<Decision>,
    pub(crate) components: Vec<String>,
    pub(crate) targets: Vec<String>,
    pub(crate) bytes: u64,
    pub(crate) shared: usize,
    pub(crate) replacement: Option<PathBuf>,
}

pub(crate) struct Decision {
    pub(crate) path: PathBuf,
    pub(crate) workspaces: Vec<PathBuf>,
    pub(crate) reason: Option<&'static str>,
}

pub(crate) async fn cleanup(
    runtime: &rt::Context,
    request: &Request<'_>,
    action: Cleanup<'_>,
    plan: bool,
) -> Answer<Removal> {
    Answer::done(clean(runtime, request, action, plan).await)
}

fn store_error(error: std::io::Error) -> Failure {
    vec![failed(&error)]
}

/// Hold the same lock as a store sweep. Only paths from the inventory can enter a removal batch.
async fn clean(
    runtime: &rt::Context,
    request: &Request<'_>,
    action: Cleanup<'_>,
    plan: bool,
) -> Result<Removal, Failure> {
    let mut machine = machine_of(runtime, request).await?;
    let dir = machine
        .store
        .clone()
        .ok_or_else(|| vec![Diagnostic::error("SR5001", "no store is configured")])?;
    let store = Store::new(dir.clone());
    let _run = store.try_run_lock().map_err(store_error)?;
    let installs = inspect(runtime, request, false).await?;
    let invalid = |message| vec![Diagnostic::error("SR0004", message)];
    let id = match &action {
        Cleanup::Keep(id, _) => Some(*id),
        Cleanup::Remove(id, _) => *id,
    };
    let requested = |entry: &Installation| {
        entry.manifest.is_some() && id.is_some_and(|id| entry.path.file_name().is_some_and(|name| name == id))
    };
    let mut result = Removal::default();
    let mut extra = Vec::new();
    let busy = store.busy().map_err(store_error)?;
    let retained = |entry: &Installation| {
        if entry.manifest.is_none() {
            Some("borrowed installation")
        } else if entry.retained {
            Some("kept for offline use")
        } else if inventory::in_use(&store, &entry.path) {
            Some("active Rust tool")
        } else if busy {
            Some("active store operation")
        } else if id.is_none() && (entry.selected.is_some() || !entry.workspaces.is_empty()) {
            Some("workspace selection")
        } else {
            None
        }
    };
    if id.is_some() {
        let entry = installs
            .iter()
            .find(|entry| requested(entry))
            .ok_or_else(|| invalid("use the ID of a managed installation from `sr toolchain list`"))?;
        match action {
            Cleanup::Keep(id, keep) => {
                let marker = store.toolchains("retained").join(id);
                if keep {
                    std::fs::create_dir_all(marker).map_err(store_error)?;
                } else if marker.try_exists().map_err(store_error)? {
                    std::fs::remove_dir(marker).map_err(store_error)?;
                }
                let text = if keep {
                    "keep for offline use"
                } else {
                    "release offline retention"
                };
                result.items.push(Decision {
                    path: entry.path.clone(),
                    reason: Some(text),
                    workspaces: entry.workspaces.clone(),
                });
                return Ok(result);
            }
            Cleanup::Remove(_, remove) if !remove.components.is_empty() || !remove.std.is_empty() => {
                if remove
                    .components
                    .iter()
                    .any(|name| name == "rustc" || !entry.components.contains(name))
                    || remove
                        .std
                        .iter()
                        .any(|target| *target == entry.host || !entry.targets.contains(target))
                {
                    return Err(invalid(
                        "select an installed optional component or a target other than the host",
                    ));
                }
                if let Some(reason) = retained(entry) {
                    result.items.push(Decision {
                        path: entry.path.clone(),
                        reason: Some(reason),
                        workspaces: entry.workspaces.clone(),
                    });
                    return Ok(result);
                }
                result.components.clone_from(&remove.components);
                result.targets.clone_from(&remove.std);
                {
                    let digest = entry.manifest.ok_or_else(|| invalid("the installation is borrowed"))?;
                    let (components, files) = inventory::subset(&store, entry, remove).map_err(store_error)?;
                    extra = files;
                    let path = toolchain::held(&store, (None, digest, &components));
                    if !plan {
                        let mut engine = Engine::new(runtime, request.env.without_tokens());
                        engine.share(dir);
                        machine.net.offline = true;
                        machine.lend(&mut engine, request.env);
                        let set = (None, digest, components);
                        engine.get::<toolchain::Sysroot>(runtime, &set).await?;
                    }
                    result.replacement = Some(path);
                }
            }
            Cleanup::Remove(_, _) => {}
        }
    }
    let mut views = Vec::new();
    let mut removing = Vec::new();
    for entry in installs {
        let selected = id.is_none() || requested(&entry);
        let reason = retained(&entry);
        if entry.manifest.is_some() {
            views.push(entry.path.clone());
            removing.push(selected && reason.is_none());
        }
        if selected {
            result.items.push(Decision {
                path: entry.path,
                workspaces: entry.workspaces,
                reason,
            });
        }
    }
    if !removing.contains(&true) {
        return Ok(result);
    }
    runtime
        .blocking(0, move || {
            result.reclaim(&store, views, removing, extra, plan)?;
            Ok(result)
        })
        .await
        .map_err(store_error)
}

impl Removal {
    /// Count a shared file only after its last installation goes.
    fn reclaim(
        &mut self,
        store: &Store,
        mut views: Vec<PathBuf>,
        removing: Vec<bool>,
        mut keep: Vec<PathBuf>,
        plan: bool,
    ) -> std::io::Result<()> {
        let mut take = Vec::new();
        // A view of a toolchain of rustup is no installation, and it keeps its components.
        let borrowed = std::fs::read_dir(store.toolchains("borrowed"));
        let borrowed = borrowed.into_iter().flatten().flatten().map(|entry| entry.path());
        let borrowed: Vec<PathBuf> = borrowed.filter(|path| path.is_dir()).collect();
        keep.extend(toolchain::held_by(store, &borrowed));
        for (set, remove) in inventory::paths(store, &views)?.into_iter().zip(removing) {
            if remove {
                take.extend(set);
            } else {
                keep.extend(set);
            }
        }
        if let Some(path) = &self.replacement {
            views.push(path.clone());
        }
        take.sort_unstable();
        take.dedup();
        keep.sort_unstable();
        keep.dedup();
        let count = take.len();
        take.retain(|path| keep.binary_search(path).is_err());
        self.shared = count - take.len();
        self.bytes = if plan {
            Store::reclaimable(&[take, keep])?[0]
        } else {
            take.sort_by_key(|path| !views.contains(path));
            store.remove_rust(&views, &take)?
        };
        Ok(())
    }
}
