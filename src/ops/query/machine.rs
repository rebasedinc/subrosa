//! The machine keys of a request: the store, its budgets, and the client of the network.

use super::{Request, config};
use crate::{
    diagnostic::Diagnostic,
    engine::{
        Engine,
        inputs::{self, Variables},
    },
    project::config::Setting,
    sys::rt,
};
use std::{
    io,
    path::{Path, PathBuf},
    sync::Arc,
};

/// The machine settings read before an engine exists: the store, maximum build tokens, and `crates-io` index.
/// Includes each effective setting, which the engine reads through `config::Machine`.
pub(in crate::ops) struct Machine {
    pub(in crate::ops) settings: Vec<Setting>,
    pub(in crate::ops) store: Option<PathBuf>,
    pub(in crate::ops) budget: crate::store::Budgets,
    pub(in crate::ops) jobs: Option<usize>,
    pub(super) index: Option<crate::source::Location>,
    /// The trust, the driver, the proxies, and the offline mode of the client of the network.
    pub(in crate::ops) net: crate::sys::net::client::Config,
    /// The mirror of each registry that names one.
    pub(super) mirrors: Vec<(String, String)>,
    /// The credential provider of each registry that names one: its words.
    pub(super) providers: Vec<(String, Vec<String>)>,
    /// The checksum log of each registry that names one.
    pub(super) logs: Vec<(String, Arc<crate::source::Log>)>,
}

impl Machine {
    /// The workspace lock and state directory in this store.
    pub(in crate::ops) fn state(&self, root: &Path) -> Option<PathBuf> {
        self.store
            .as_ref()
            .map(|store| store.join("state").join(crate::store::workspace(root)))
    }

    /// Gives the engine the settings and source origins of this request.
    pub(in crate::ops) fn lend(&mut self, engine: &mut Engine, env: &Variables) -> Arc<crate::sys::net::client::Net> {
        let client = Arc::new(crate::sys::net::client::Net::new(self.net.clone()));
        if let Some(home) = crate::source::CargoHome::of(env) {
            engine.lend(home);
        }
        engine.lend(crate::source::Origins {
            index: self.index.take(),
            net: Arc::clone(&client),
            mirrors: std::mem::take(&mut self.mirrors),
            logs: std::mem::take(&mut self.logs),
            credentials: Arc::new(crate::source::Credentials::new(
                std::mem::take(&mut self.providers),
                env.tokens.clone(),
            )),
            staged: Vec::new(),
            lowest: Vec::new(),
        });
        engine.lend(config::Settings(std::mem::take(&mut self.settings)));
        client
    }
}

/// The machine keys of `request` (see [`machine`]), read on a worker.
pub(in crate::ops) async fn machine_of(
    runtime: &rt::Context,
    request: &Request<'_>,
) -> Result<Machine, Vec<Diagnostic>> {
    let (env, set, buffers) = (request.env.clone(), request.set.to_vec(), runtime.buffers().clone());
    runtime.blocking(0, move || machine(&env, &set, &buffers)).await
}

/// The configured machine settings. SR1016 means `jobs` is outside the whole numbers 1 to 4096, `offline` is neither
/// `true` nor `false`, or Linux `net-driver` is not `epoll`. It also covers a proxy variable with no proxy URL.
/// SR0016 means a configuration variable is not valid UTF-8.
pub(super) fn machine(
    env: &Variables,
    set: &[(String, String)],
    buffers: &rt::Budget,
) -> Result<Machine, Vec<Diagnostic>> {
    if let Some(name) = config::variables().find(|name| env.unreadable.iter().any(|(other, _)| other == name)) {
        return Err(inputs::not_utf8(name));
    }
    let env = &env.vars;
    let file = config::file(env);
    let bytes = match &file {
        Some(path) => match crate::sys::fs::read(path, buffers) {
            Ok((_, contents)) => contents,
            Err(error) if error.kind() == io::ErrorKind::OutOfMemory => return Err(inputs::unreadable(path, &error)),
            Err(_) => None,
        },
        None => None,
    };
    let text = match (&file, &bytes) {
        (Some(path), Some(bytes)) => Some((path.as_path(), config::text(path, bytes)?)),
        _ => None,
    };
    let settings = config::settings(text, env, set)?;
    // An empty value keeps no state. As a path it would name the working directory. A relative path is below the
    // directory of the config file that gives it, else below the working directory, so each process of the command,
    // which runs in another directory, names one store.
    let store = config::setting(&settings, "store")
        .filter(|setting| !setting.value.is_empty())
        .map(|setting| match &setting.origin {
            config::Origin::File(file) => std::path::absolute(file.with_file_name(&setting.value)),
            _ => std::path::absolute(&setting.value),
        })
        .transpose()
        .map_err(|error| inputs::unreadable(Path::new("."), &error))?;
    if let Some(root) = &store {
        admit(root)?;
    }
    let jobs = match config::value(&settings, "jobs") {
        None => None,
        Some(jobs) => match jobs.parse::<usize>() {
            Ok(jobs) if (1..=rt::MOST_TOKENS).contains(&jobs) => Some(jobs),
            _ => {
                let message = format!(
                    "`jobs` takes a whole number from 1 to {}, not `{jobs}`",
                    rt::MOST_TOKENS
                );
                return Err(vec![Diagnostic::error("SR1016", message)]);
            }
        },
    };
    let directory = |key: &str| {
        config::value(&settings, key)
            .filter(|dir| !dir.is_empty())
            .map(PathBuf::from)
    };
    let offline = match config::value(&settings, "offline") {
        None | Some("" | "false") => false,
        Some("true") => true,
        Some(other) => {
            let message = format!("`offline` takes `true` or `false`, not `{other}`");
            return Err(vec![Diagnostic::error("SR1016", message)]);
        }
    };
    let readiness = match config::value(&settings, "net-driver") {
        None | Some("") => false,
        Some("epoll") if cfg!(target_os = "linux") => true,
        Some(driver) => {
            let message = format!("`net-driver` takes `epoll`, and only on Linux, not `{driver}`");
            return Err(vec![Diagnostic::error("SR1016", message)]);
        }
    };
    // A proxy URL can hold a password, so the error names only the variable.
    let proxies = crate::sys::net::client::Proxies::read(|name| env.get(name).cloned()).map_err(|name| {
        let message = format!("`{name}` names no proxy that subrosa takes");
        let help = "write `http://`, `socks5://`, or `socks5h://`, then an optional `user:password@`, a host, and an \
                    optional port";
        vec![Diagnostic::error("SR1016", message).help(help)]
    })?;
    let (mut mirrors, mut providers, mut logs) = (Vec::new(), Vec::new(), Vec::new());
    for registry in config::registries(&settings) {
        if let Some(log) = config::registry(&settings, registry, "log").filter(|log| !log.is_empty()) {
            let log = crate::source::Log::parse(log).map_err(|why| {
                vec![Diagnostic::error(
                    "SR1016",
                    format!("`registries.{registry}.log`: {why}"),
                )]
            })?;
            logs.push((registry.to_owned(), Arc::new(log)));
        }
        if let Some(mirror) = config::registry(&settings, registry, "mirror").filter(|mirror| !mirror.is_empty()) {
            match (registry, crate::source::Location::parse(mirror)) {
                (crate::source::CRATES_IO, _) => {
                    let message = "`registries.crates-io.mirror`: the machine key `index` names the index of crates-io";
                    return Err(vec![Diagnostic::error("SR1016", message)]);
                }
                (_, crate::source::Location::Url(url)) => mirrors.push((registry.to_owned(), url)),
                (_, crate::source::Location::Dir(_)) => {
                    let message =
                        format!("`registries.{registry}.mirror` takes the URL of a sparse index, not `{mirror}`");
                    return Err(vec![Diagnostic::error("SR1016", message)]);
                }
            }
        }
        if let Some(provider) = config::registry(&settings, registry, "credential-provider") {
            let words: Vec<String> = provider.split_ascii_whitespace().map(str::to_owned).collect();
            if !words.is_empty() {
                providers.push((registry.to_owned(), words));
            }
        }
    }
    let budget = crate::store::Budgets {
        size: budget(&settings, "store-size")?,
        free: budget(&settings, "store-free")?,
    };
    Ok(Machine {
        store,
        budget,
        jobs,
        index: config::value(&settings, "index")
            .filter(|index| !index.is_empty())
            .map(crate::source::Location::parse),
        net: crate::sys::net::client::Config {
            bundle: directory("tls-roots"),
            readiness,
            proxies,
            offline,
        },
        mirrors,
        providers,
        logs,
        settings,
    })
}

/// Admits the store root `root` for this user, before each other effect in the store.
/// SR5051 when the root belongs to another user that is not user 0, and SR5002 when it does not open.
#[cfg(unix)]
fn admit(root: &Path) -> Result<(), Vec<Diagnostic>> {
    use crate::sys::fs::At;
    match rt::private_root(root).at(root) {
        Ok(None) => Ok(()),
        Ok(Some((owner, user))) => {
            let message = format!("the store `{}` belongs to another user", root.display());
            let note = format!("its owner has the user ID {owner}, and this command runs with the user ID {user}");
            let help = "set the `store` key to a directory of your own on a local filesystem";
            Err(vec![Diagnostic::error("SR5051", message).note(note).help(help)])
        }
        Err(error) => Err(vec![crate::exec::store_error(&error)]),
    }
}

/// Admits the store root `root`, before each other effect in the store: the root denies each write to each process of
/// the write rule ([`crate::sys::fs::keep`]). SR5002 when the root does not open or does not take the rule.
#[cfg(windows)]
fn admit(root: &Path) -> Result<(), Vec<Diagnostic>> {
    use crate::sys::fs::At;
    let kept = std::fs::create_dir_all(root).and_then(|()| crate::sys::fs::keep(root));
    kept.at(root).map_err(|error| vec![crate::exec::store_error(&error)])
}

/// The bytes that the machine key `key` names: a whole number and one of the units `KiB`, `MiB`,
/// `GiB`, and `TiB`, or `0`. `None` when it is unset or empty. SR1016 for each other value.
fn budget(settings: &[Setting], key: &str) -> Result<Option<u64>, Vec<Diagnostic>> {
    let Some(value) = config::value(settings, key).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    let units = [("KiB", 10), ("MiB", 20), ("GiB", 30), ("TiB", 40)];
    let read = match value {
        "0" => Some(0),
        _ => units.iter().find_map(|&(unit, shift)| {
            let number = value.strip_suffix(unit)?;
            let number = number
                .parse::<u64>()
                .ok()
                .filter(|_| number.bytes().all(|byte| byte.is_ascii_digit()))?;
            number.checked_mul(1 << shift)
        }),
    };
    read.map(Some).ok_or_else(|| {
        let message = format!("`{key}` takes a whole number and `KiB`, `MiB`, `GiB`, or `TiB`, or `0`, not `{value}`");
        vec![Diagnostic::error("SR1016", message)]
    })
}
