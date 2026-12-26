//! Source trees: the unpacked archive of a registry version in `src-v1/` of the store, which a plan
//! reads. [`Trees`] downloads each tree that a plan needs and the store lacks. A tree that the store does not hold
//! and that no download gives is SR4001.

use std::{
    future::Future,
    io::ErrorKind,
    path::{Path, PathBuf},
    pin::Pin,
    sync::Arc,
    task::Poll,
};

use super::{Credentials, Location, Origins, archive, git, sparse, vendor};
use crate::{
    diagnostic::Diagnostic,
    digest::Sha256,
    engine::{
        Cx, Failure, Query,
        inputs::{self, Variables},
    },
    format::{index, semver::Version},
    model::hash::FastMap,
    project::{Load, Package, Root, stored},
    store::Store,
    sys::{net::client::Net, rt},
    vcs::{self, Reference, Revision},
};
use tokio::sync::OnceCell;

/// The package of a tree in the store, keyed by its directory there, which [`crate::store::source_dir`] names.
/// SR4001 when the store holds no tree there.
#[derive(Debug)]
pub(crate) struct Acquired;

impl Query for Acquired {
    const NAME: &'static str = "Acquired";
    type Key = String;
    type Value = Package;

    async fn compute(cx: &mut Cx<'_>, dir: &String) -> Result<Package, Failure> {
        let package = match cx.store().map(Path::to_path_buf) {
            Some(store) => stored(cx, &store, Path::new(dir)).await?,
            None => None,
        };
        package.ok_or_else(|| {
            if let Some(tree) = crate::store::git_tree_of(dir) {
                let message = format!("the tree of the git revision of `{dir}` is not in the store");
                let note = format!("subrosa reads it from `{tree}` of the store, and acquires it through git");
                return vec![Diagnostic::error("SR4001", message).note(note)];
            }
            // The name of a tree is `<name>-<version>-<checksum>`, and the name of a package holds no `.`.
            let tree = dir.rsplit_once('/').map_or(dir.as_str(), |(_, tree)| tree);
            let package = tree.rsplit_once('-').map_or(tree, |(package, _)| package);
            let dot = package.find('.').unwrap_or(package.len());
            let split = (package.get(..dot).and_then(|head| head.rfind('-')))
                .and_then(|at| Some((package.get(..at)?, package.get(at + 1..)?)));
            let package = split.map_or_else(|| package.to_owned(), |(name, version)| format!("{name} {version}"));
            let message = format!("the source of `{package}` is not in the store");
            let note = format!(
                "subrosa reads it from `{dir}` of the store, and acquires it only from an index that names its archive"
            );
            vec![Diagnostic::error("SR4001", message).note(note)]
        })
    }
}

/// A tree that a plan needs and the store lacks: its directory in the store, and the version with the checksum of its
/// archive.
#[derive(Clone, Debug)]
pub(crate) struct Tree {
    pub(crate) registry: String,
    pub(crate) dir: String,
    pub(crate) name: String,
    pub(crate) version: Version,
    pub(crate) checksum: Sha256,
}

/// The most source acquisitions that hold files at once.
const ACQUISITIONS: usize = 64;

/// A download of one tree.
type Download<'e> = Pin<Box<dyn Future<Output = Result<(), Diagnostic>> + 'e>>;

/// The outcome of the `config.json` of an index: it, with the token of its registry when it asks for one.
type Configured = Result<(index::Config, sparse::Token), Diagnostic>;

/// The `config.json` of the index of a registry, which names where each archive is.
enum Config {
    /// A sparse index reads its configuration once, when a tree needs a download.
    Remote {
        base: String,
        config: OnceCell<Configured>,
        cargo_cache: Option<PathBuf>,
    },
    /// A relative download URL names a file under this directory.
    Local(index::Config, PathBuf),
    /// The archive of a staged package.
    File(PathBuf),
    Refused(Diagnostic),
}

impl Config {
    /// Selects the archive and its credential. An offline operation can read a file.
    async fn source(
        &self,
        runtime: &rt::Context,
        net: &Net,
        credentials: &Credentials,
        tree: &Tree,
    ) -> Result<((archive::Source, String), sparse::Token), Diagnostic> {
        let offline = || {
            super::offline(format!(
                "the source of `{} {}` is not in the store, and subrosa runs offline",
                tree.name, tree.version
            ))
        };
        match self {
            Self::Remote { .. } if net.offline() => Err(offline()),
            Self::Remote { base, config, .. } => {
                let read = || sparse::configured(runtime, net, credentials, (&tree.registry, base));
                let (config, token) = config.get_or_init(read).await.as_ref().map_err(Clone::clone)?;
                Ok((located(config, None, tree), token.clone()))
            }
            Self::Local(config, dir) => {
                let source = located(config, Some(dir), tree);
                if net.offline() && matches!(source.0, archive::Source::Url(_)) {
                    return Err(offline());
                }
                Ok((source, None))
            }
            Self::File(path) => Ok(((archive::Source::File(path.clone()), path.display().to_string()), None)),
            Self::Refused(error) => Err(error.clone()),
        }
    }
}

/// Downloads trees needed by one plan's walks and missing from the store. Reads each registry's `config.json`
/// once. Downloads archives concurrently through [`archive::acquire`] into their trees.
pub(crate) struct Trees<'e> {
    runtime: &'e rt::Context,
    /// The root `[registries]`, which gives the identity of each registry but crates.io.
    declared: Vec<(String, String)>,
    net: Arc<Net>,
    credentials: Arc<Credentials>,
    store: PathBuf,
    /// Each registry whose index names its archives: its name, and the `config.json` of its index.
    registries: Vec<(String, Arc<Config>)>,
    running: Vec<(String, Download<'e>)>,
    /// The error of each tree whose download failed, so that each later walk asks for it once.
    failed: FastMap<String, Diagnostic>,
    /// The outcomes that [`Trees::next`] gives with no wait.
    ready: Vec<(String, Result<(), Diagnostic>)>,
    /// The acquisitions of git trees.
    git: Arc<git::Sources>,
    /// The vendor directory of the project, which gives each tree.
    vendor: Option<PathBuf>,
    /// Each version that the operation stages, whose tree comes from its blob.
    staged: Vec<super::Staged>,
}

impl<'e> Trees<'e> {
    /// The reads of the trees of a plan. With `[vendor] dir`, each tree comes from the layout of its registry in that
    /// directory, never from the network. Else `crates-io` comes from the index that the machine key `index` names, and
    /// each registry of the root `[registries]` from its index. An index in a directory with no `config.json` that
    /// reads names no archive, so each of its trees that the store lacks stays SR4001.
    pub(crate) async fn new(cx: &mut Cx<'e>, root: &Root) -> Option<Self> {
        let outline = cx.get::<Load>(root).await.ok()?;
        // The vendor directory is below the real path of the root, as the working directory of each action is. A path on
        // Windows can hold a short name.
        let vendor = match outline.settings.vendor.as_deref() {
            Some(dir) => Some(crate::project::real(cx, root).await.ok()?.join(dir)),
            None => None,
        };
        let (runtime, store) = (cx.runtime(), cx.store()?.to_path_buf());
        let declared = outline.settings.registries.clone();
        let mut cargo = cx.lent::<CargoHome>().map(|home| home.archives());
        let origins = cx.lent::<Origins>()?;
        let (net, credentials) = (Arc::clone(&origins.net), Arc::clone(&origins.credentials));
        let staged = origins.staged.clone();
        let mut configs = Vec::with_capacity(declared.len() + 1);
        let names = std::iter::once(super::CRATES_IO).chain(declared.iter().map(|(name, _)| name.as_str()));
        if let Some(vendor) = &vendor {
            for name in names {
                let dir = vendor::layout(vendor, name);
                let config = match local(runtime, &dir).await {
                    Some(config) => Config::Local(config, dir),
                    None => Config::Refused(
                        Diagnostic::error(
                            "SR4001",
                            format!(
                                "the vendor directory `{}` holds no source of `{name}`",
                                vendor.display()
                            ),
                        )
                        .help(vendor::HELP),
                    ),
                };
                configs.push((name.to_owned(), Arc::new(config)));
            }
        } else {
            // A mirror takes the place of the index of its registry, with its archives.
            for name in names {
                match origins.location(&declared, name) {
                    Some(Location::Url(base)) => {
                        let cargo_cache = if name == super::CRATES_IO && base == super::CRATES_IO_SPARSE {
                            cargo.take()
                        } else {
                            None
                        };
                        let config = Config::Remote {
                            base,
                            config: OnceCell::new(),
                            cargo_cache,
                        };
                        configs.push((name.to_owned(), Arc::new(config)));
                    }
                    Some(Location::Dir(dir)) => {
                        if let Some(config) = local(runtime, &dir).await {
                            configs.push((name.to_owned(), Arc::new(Config::Local(config, dir))));
                        }
                    }
                    None => {}
                }
            }
        }
        let git = Arc::new(git::Sources::new(
            Arc::clone(&net),
            store.clone(),
            std::env::vars_os().collect(),
        ));
        Some(Self {
            runtime,
            declared,
            net,
            credentials,
            store,
            registries: configs,
            running: Vec::new(),
            failed: FastMap::default(),
            ready: Vec::new(),
            git,
            vendor,
            staged,
        })
    }

    /// Acquires the tree of the git revision `revision` from `url` into `dir` of the store, unless an
    /// acquisition of it runs or failed. With a vendor directory, the tree comes from its copy in `git/<revision>/` of
    /// it, never through git.
    pub(crate) fn want_git(&mut self, dir: String, url: &str, revision: Revision) {
        if let Some(error) = self.failed.get(&dir) {
            self.ready.push((dir, Err(error.clone())));
            return;
        }
        if self.running.iter().any(|(other, _)| *other == dir) {
            return;
        }
        let origin = match vcs::Origin::parse(url, vcs::Author::User) {
            Ok(origin) => origin,
            Err(error) => {
                self.failed.insert(dir.clone(), error.clone());
                self.ready.push((dir, Err(error)));
                return;
            }
        };
        let (runtime, git) = (self.runtime, Arc::clone(&self.git));
        if let Some(vendor) = &self.vendor {
            let (from, store) = (vendor::git_tree(vendor, &revision), Store::new(self.store.clone()));
            let copied = async move {
                if !from.is_dir() {
                    let message = format!(
                        "the vendor directory holds no tree of `{}` at {}",
                        origin.url(),
                        revision.hex()
                    );
                    let note = format!("subrosa reads it from `{}`, which does not exist", from.display());
                    return Err(Diagnostic::error("SR4001", message).note(note).help(vendor::HELP));
                }
                git::copied(runtime, &store, &from, (&origin, revision)).await.map(drop)
            };
            self.running.push((dir, Box::pin(copied)));
            return;
        }
        let acquire = async move {
            git.acquire(runtime, &origin, &Reference::Revision(revision))
                .await
                .map(drop)
        };
        self.running.push((dir, Box::pin(acquire)));
    }

    /// Reads the archive of `tree` into the store, unless a read of it runs or failed. Offline, a tree whose archive is
    /// at a URL fails with SR7007.
    pub(crate) fn want(&mut self, tree: Tree) {
        let dir = &tree.dir;
        if let Some(error) = self.failed.get(dir) {
            self.ready.push((dir.clone(), Err(error.clone())));
            return;
        }
        if self.running.iter().any(|(other, _)| other == dir) {
            return;
        }
        let staged = self.staged.iter().find(|staged| {
            staged.registry == tree.registry && staged.name == tree.name && staged.checksum == tree.checksum
        });
        let config = match staged {
            Some(staged) => Arc::new(Config::File(staged.archive.clone())),
            None => {
                let Some((_, config)) = self.registries.iter().find(|(name, _)| *name == tree.registry) else {
                    return;
                };
                Arc::clone(config)
            }
        };
        let dir = tree.dir.clone();
        let download = self.download(config, tree);
        self.running.push((dir, download));
    }

    /// The name of each registry whose trees the plan downloads.
    pub(crate) fn names(&self) -> Vec<String> {
        self.registries.iter().map(|(name, _)| name.clone()).collect()
    }

    /// Whether a download runs or waits, or an outcome waits for [`Trees::next`].
    fn busy(&self) -> bool {
        !(self.ready.is_empty() && self.running.is_empty())
    }

    /// The next tree whose download ended, with its outcome. `None` when no download runs or waits.
    pub(crate) async fn next(&mut self) -> Option<(String, Result<(), Diagnostic>)> {
        std::future::poll_fn(|context| {
            self.poll(context);
            match self.ready.pop() {
                Some(ended) => Poll::Ready(Some(ended)),
                None if !self.busy() => Poll::Ready(None),
                None => Poll::Pending,
            }
        })
        .await
    }

    /// Runs `work` while the downloads go on, and keeps the outcome of each one that ends for [`Trees::next`]. A
    /// download that no one polls holds the file worker of its last write, which `work` can need.
    pub(crate) async fn beside<T>(&mut self, work: impl Future<Output = T>) -> T {
        let mut work = std::pin::pin!(work);
        std::future::poll_fn(|context| {
            self.poll(context);
            work.as_mut().poll(context)
        })
        .await
    }

    /// Advances the admitted downloads. Each registry shares its first configuration read.
    fn poll(&mut self, context: &mut std::task::Context<'_>) {
        let mut at = 0;
        while at < self.running.len().min(ACQUISITIONS) {
            match self.running[at].1.as_mut().poll(context) {
                Poll::Ready(outcome) => {
                    let (dir, _) = self.running.swap_remove(at);
                    if let Err(error) = &outcome {
                        self.failed.insert(dir.clone(), error.clone());
                    }
                    self.ready.push((dir, outcome));
                }
                Poll::Pending => at += 1,
            }
        }
    }

    /// Reads the archive through the configuration of its registry and verifies it against the lock.
    fn download(&self, config: Arc<Config>, tree: Tree) -> Download<'e> {
        let (runtime, net, store) = (self.runtime, Arc::clone(&self.net), self.store.clone());
        let credentials = Arc::clone(&self.credentials);
        let registry = crate::project::registry(&self.declared, &tree.registry).to_owned();
        let vendored = self.vendor.is_some();
        Box::pin(async move {
            let acquire = async |source: &archive::Source, token: Option<&str>| {
                archive::acquire(
                    runtime,
                    &net,
                    &store,
                    (&registry, &tree.name, &tree.version),
                    tree.checksum,
                    (source, token),
                )
                .await
            };
            let (name, version) = (&tree.name, &tree.version);
            let diagnose = |failed: archive::Failed, shown: &str, file: bool| {
                let refused = |reason: &dyn std::fmt::Display| {
                    let read = if file { "read" } else { "downloaded" };
                    Diagnostic::error(
                        "SR4008",
                        format!("the archive of `{name} {version}` is refused: {reason}"),
                    )
                    .note(format!("subrosa {read} it from `{shown}`, and published no tree of it"))
                };
                match failed {
                    archive::Failed::Length(length) if file => refused(&format_args!(
                        "the compressed archive holds {length} bytes, more than its opening length or 512 MiB"
                    )),
                    failed => failed.diagnostic(shown, |why| refused(&why)),
                }
            };
            if let Config::Remote {
                cargo_cache: Some(cache),
                ..
            } = &*config
            {
                let path = cache.join(format!("{name}-{version}.crate"));
                let read = path.clone();
                let cached = match runtime.blocking(0, move || archive::Source::cached(&read)).await {
                    Ok(Some(source)) => acquire(&source, None).await.map(|_| true),
                    Ok(None) => Ok(false),
                    Err(archive::Failed::Refused(archive::Refused::Io(error)))
                        if !net.offline()
                            && matches!(error.kind(), ErrorKind::PermissionDenied | ErrorKind::NotADirectory) =>
                    {
                        Ok(false)
                    }
                    Err(failed) => Err(failed),
                };
                match cached {
                    Ok(true) => return Ok(()),
                    Ok(false) => {}
                    // Invalid cache bytes can be replaced online. Store and resource errors remain visible.
                    Err(archive::Failed::Length(_)) if !net.offline() => {}
                    Err(archive::Failed::Refused(refused))
                        if !net.offline() && !matches!(refused, archive::Refused::Io(_)) => {}
                    Err(failed) => return Err(diagnose(failed, &path.display().to_string(), true)),
                }
            }
            let ((source, shown), token) = config.source(runtime, &net, &credentials, &tree).await?;
            let file = matches!(source, archive::Source::File(_));
            acquire(&source, token.as_deref())
                .await
                .map(drop)
                .map_err(|failed| match failed {
                    archive::Failed::Refused(archive::Refused::Io(error))
                        if file && error.kind() == ErrorKind::NotFound =>
                    {
                        let message = format!("the source of `{name} {version}` is not in the store");
                        let note = format!("subrosa reads it from `{shown}`, which does not exist");
                        let error = Diagnostic::error("SR4001", message).note(note);
                        if vendored { error.help(vendor::HELP) } else { error }
                    }
                    failed => diagnose(failed, &shown, file),
                })
        })
    }
}

/// The caller's Cargo home, which holds the archives and the index files of crates.io that Cargo fetched.
#[derive(Clone, Debug)]
pub(crate) struct CargoHome(PathBuf);

impl CargoHome {
    pub(crate) fn of(env: &Variables) -> Option<Self> {
        let values = (env.exact("CARGO_HOME"), env.exact(inputs::USER_HOME));
        inputs::home(values, ".cargo").map(Self)
    }

    fn archives(&self) -> PathBuf {
        self.0.join("registry/cache/index.crates.io-1949cf8c6b5b557f")
    }

    /// The ETag and the lines of the index file of crates.io at `url`. `None` while a Cargo changes these files: it
    /// writes each one in place, under this lock.
    pub(super) fn index(&self, url: &str, budget: &rt::Budget) -> Option<(String, Vec<u8>)> {
        let path = url.strip_prefix(super::CRATES_IO_SPARSE)?.strip_prefix('/')?;
        let lock = std::fs::File::open(self.0.join(".package-cache")).ok()?;
        lock.try_lock_shared().ok()?;
        let dir = self.0.join("registry/index/index.crates.io-1949cf8c6b5b557f/.cache");
        let bytes = crate::sys::fs::read(&dir.join(path), budget).ok()?.1?;
        index::kept(&bytes).map(|(etag, lines)| (etag.to_owned(), lines))
    }
}

/// Archive location for `tree` from `config`'s `dl`, and its diagnostic name. Uses a URL or, for
/// relative `dl`, a file under local index directory `local`.
pub(super) fn located(config: &index::Config, local: Option<&Path>, tree: &Tree) -> (archive::Source, String) {
    let at = config.download(&tree.name, &tree.version, tree.checksum.hex().digits(64));
    match (local, Location::parse(&at)) {
        (Some(dir), Location::Dir(relative)) => {
            // Each component on its own, so the path takes the separator of the host.
            let path = (relative.components()).fold(dir.to_path_buf(), |path, part| path.join(part));
            let shown = path.display().to_string();
            (archive::Source::File(path), shown)
        }
        _ => (archive::Source::Url(at.clone()), at),
    }
}

/// The `config.json` of the index in the directory `dir`. `None` when it has none that reads, so the index names no
/// archive.
pub(super) async fn local(runtime: &rt::Context, dir: &Path) -> Option<index::Config> {
    let (path, budget) = (dir.join("config.json"), runtime.buffers().clone());
    let (_, bytes) = runtime
        .blocking(0, move || crate::sys::fs::read(&path, &budget))
        .await
        .ok()?;
    index::config(&bytes?)
}
