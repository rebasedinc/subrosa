//! The views of a project (overview §12.2) as JSON records: the declared view, and the resolved view of the query
//! [`Facts`]. Cargo clients can read workspace declarations without a dependency graph.

pub mod cargo;
pub(crate) mod read;
pub mod skeleton;

use std::{
    borrow::Cow,
    io,
    path::{Path, PathBuf},
};

use cargo::export;

use crate::{
    digest::B3,
    engine::{
        Cx, Failure, Query, Reads, Value,
        inputs::{FileDigest, PathKind},
    },
    format::{
        json::{Writer, line},
        lock::{self, Lock},
        toml,
    },
    model::{Interner, Sym, hash::FastMap},
    project::{
        self, Crate, Dep, DepClass, Dependency, Domain, FeaturePolicy, GitRef, Load, Outline, Package, Requirement,
        Resolve, Root, Source, Target,
    },
    resolve::{Bound, Owner, Replayed, Request, ResolveRequest, Solved, identity_of},
    source::{
        Acquired,
        archive::{self, Entry, Refused},
    },
    store::{self, Look, Node},
    sys::fs::slashed,
    toolchain::{Basis, Origin, Toolchain, Unpublished},
};

/// The schema of each view.
pub const SCHEMA: u32 = 1;

/// What the declared view leaves out: the solution (`--view resolved`), and the facts of the compiler.
pub const MISSING: &[&str] = &["resolution", "compiler-facts"];

/// What the resolved view leaves out when the store lacks the tree of a record of a registry or of git.
const UNSOURCED: &[&str] = &["sources", "compiler-facts"];

/// What the resolved view leaves out when the store holds the tree of each record of a registry.
const SOURCED: &[&str] = &["compiler-facts"];

/// The resolved view for `sr query --view resolved --format json` and `$CARGO`.
/// A native project includes every domain. A trial serves the Cargo workspace at its root.
#[derive(Debug)]
pub struct Facts;

impl Query for Facts {
    const NAME: &'static str = "Facts";
    type Key = Root;
    type Value = String;

    async fn compute(cx: &mut Cx<'_>, root: &Root) -> Result<String, Failure> {
        sourced(cx, root, true).await
    }
}

/// The resolved view of a project with the trees of the store, as [`Facts`] gives it, but with no `toolchain` record.
/// `sr export` renders the export and its lines from it. The export takes the locked release,
/// so it needs no installed toolchain.
#[derive(Debug)]
pub struct Sourced;

impl Query for Sourced {
    const NAME: &'static str = "Sourced";
    type Key = Root;
    type Value = String;

    async fn compute(cx: &mut Cx<'_>, root: &Root) -> Result<String, Failure> {
        sourced(cx, root, false).await
    }
}

/// The resolved view of the project at `root` with the trees of the store, and with the `toolchain` record when
/// `toolchain` holds.
async fn sourced(cx: &mut Cx<'_>, root: &Root, toolchain: bool) -> Result<String, Failure> {
    let mut records = Records::read(cx, root, toolchain).await?;
    let (trees, sourced) = records.trees(cx).await?;
    if !toolchain {
        records.cargo_locks(cx, root, &trees, sourced).await?;
    }
    Ok(records.view(cx, &trees, if sourced { SOURCED } else { UNSOURCED }))
}

/// Fetch the missing locked trees before reading Cargo metadata.
async fn acquire(cx: &mut Cx<'_>, root: &Root, records: &Records, store: &Path) -> Result<(), Failure> {
    let dirs = records.tree_dirs();
    store::Store::new(store.to_path_buf()).hold_each(dirs.iter().map(Path::new));
    let mut missing = Vec::new();
    for dir in dirs {
        let path = store.join(dir).join("Cargo.toml");
        if !cx.available_file(&path).await? {
            missing.push(path);
        }
    }
    if missing.is_empty() {
        return Ok(());
    }
    let mut errors = Vec::new();
    let mut locked = crate::plan::Locked::default();
    for lock in &records.locks {
        locked.extend(lock)?;
    }
    crate::plan::acquire(cx, root, locked, &mut errors).await?;
    if !errors.is_empty() {
        return Err(errors);
    }
    for path in missing {
        cx.renew::<PathKind>(&path).await?;
        cx.renew::<FileDigest>(&path).await?;
    }
    Ok(())
}

/// Cargo declarations for a workspace query. Only an action or a version query needs the toolchain.
pub(crate) struct CargoWorkspace;

impl Query for CargoWorkspace {
    const NAME: &'static str = "CargoWorkspace";
    type Key = (Root, bool);
    type Value = String;

    async fn compute(cx: &mut Cx<'_>, (root, toolchain): &Self::Key) -> Result<String, Failure> {
        let records = Records::declared(cx, root, *toolchain, true).await?;
        Ok(records.view(cx, &[], MISSING))
    }
}

/// The full dependency graph for an external Cargo client.
pub(crate) struct CargoMetadata;

impl Query for CargoMetadata {
    const NAME: &'static str = "CargoMetadata";
    type Key = Root;
    type Value = String;

    async fn compute(cx: &mut Cx<'_>, root: &Root) -> Result<String, Failure> {
        let mut records = Records::read(cx, root, true).await?;
        let (mut trees, mut sourced) = records.trees(cx).await?;
        if records.cargo_locks(cx, root, &trees, sourced).await? {
            if let Some(store) = cx.store().map(Path::to_path_buf) {
                acquire(cx, root, &records, &store).await?;
            }
            (trees, sourced) = records.trees(cx).await?;
        }
        Ok(records.view(cx, &trees, if sourced { SOURCED } else { UNSOURCED }))
    }
}

/// The root `Cargo.lock` that a process of a build reads ([`cargo::lock`]). It needs no index of a registry, so it takes
/// each package that only the lock rule of Cargo needs from the `Cargo.lock` of the project.
pub(crate) struct ServedLock;

impl Query for ServedLock {
    const NAME: &'static str = "ServedLock";
    type Key = Root;
    type Value = String;

    async fn compute(cx: &mut Cx<'_>, root: &Root) -> Result<String, Failure> {
        let facts = cx.get::<Facts>(root).await?;
        let view = read::shared(&facts).ok_or_else(read::unread)?;
        Ok(cargo::lock(&view, &held(cx, root).await?))
    }
}

/// The root `Cargo.lock` that the project holds. A project with no such file holds no package.
async fn held(reads: &mut impl Reads, root: &Root) -> Result<cargo::HeldLock, Failure> {
    let bytes = reads.read(&root.dir.join("Cargo.lock")).await?;
    Ok(bytes.map_or_else(cargo::HeldLock::default, |bytes| cargo::held(&bytes)))
}

/// The path and content digest of each exported file, in path order.
/// Export uses registry metadata when the store lacks a source tree. It needs no compiler.
/// SR3014 means that the project has no Cargo form.
#[derive(Debug)]
pub struct Export;

impl Query for Export {
    const NAME: &'static str = "Export";
    type Key = Root;
    type Value = Vec<(String, B3)>;

    async fn compute(cx: &mut Cx<'_>, root: &Root) -> Result<Vec<(String, B3)>, Failure> {
        let files = exported(cx, root, export::files).await??;
        let digest = |(path, text): (String, String)| (path, export::digest(text.as_bytes()));
        Ok(files.into_iter().map(digest).collect())
    }
}

/// Renders the same resolved Cargo view for an export and for its drift check. Neither operation needs a compiler. The
/// view holds the trees of the store, for the lines of SR3015, and no toolchain: the export takes the locked release. It
/// reads the root `Cargo.lock` that the project holds, for the packages that only the lock rule of Cargo needs.
///
/// # Errors
///
/// The errors of an input that the view reads, and SR9001 when the view does not read.
pub(crate) async fn exported<T>(
    reads: &mut impl Reads,
    root: &Root,
    render: impl FnOnce(&read::View, &export::Inputs<'_>) -> T,
) -> Result<T, Failure> {
    let outline = reads.get::<Load>(root).await?;
    let test = reads.get::<project::TestTable>(root).await?;
    let mut locks = Vec::with_capacity(outline.domains.len());
    for domain in 0..outline.domains.len() {
        locks.push(reads.get::<Replayed>(&(root.clone(), domain)).await?);
    }
    let view = read::read(&reads.get::<Sourced>(root).await?).ok_or_else(read::unread)?;
    let profiles = export::profiles(reads.names(), &outline.settings).map_err(crate::engine::resource)?;
    let held = held(reads, root).await?;
    let locks = locks.iter().map(|lock| &**lock);
    let targets = {
        let names = reads.names().read();
        let inputs = export::Inputs::of(&names, &outline, &test, (&profiles, &held, &[]), locks.clone());
        export::targets(&view, &inputs)
    };
    let build = locks.clone().next().and_then(|lock| lock.build.as_deref());
    let unpublished = unpublished(reads, root, build, targets).await?;
    let mut generators = std::collections::BTreeMap::new();
    if !outline.settings.generators.is_empty() {
        generators.insert(String::new(), outline.settings.generators.clone());
    }
    for dir in outline.packages.iter() {
        let package = reads.get::<Resolve>(&(root.clone(), dir.to_path_buf())).await?;
        if !package.generators.is_empty() {
            generators.insert(slashed(dir), package.generators.clone());
        }
    }
    let names = reads.names().read();
    let mut inputs = export::Inputs::of(&names, &outline, &test, (&profiles, &held, &unpublished), locks);
    inputs.generators = generators;
    Ok(render(&view, &inputs))
}

/// Each target of `targets` with no standard library in the toolchain `build` of the lock. A channel of no dist has no
/// such record, and each target stays.
///
/// An export with no network can lack the channel manifest. That is no error, because an export needs no toolchain. The
/// `rust-toolchain.toml` of the project then keeps the targets that it names and gets no other, so a check with no
/// network accepts the file of an export with one. With no such file, each target stays.
async fn unpublished(
    reads: &mut impl Reads,
    root: &Root,
    build: Option<&lock::Toolchain>,
    targets: Vec<String>,
) -> Result<Vec<String>, Failure> {
    let Some(build) = build.filter(|_| !targets.is_empty()) else {
        return Ok(Vec::new());
    };
    let key = (build.clone(), targets);
    if let Ok(unpublished) = reads.get::<Unpublished>(&key).await {
        return Ok((*unpublished).clone());
    }
    let Some(file) = reads.read(&root.dir.join("rust-toolchain.toml")).await? else {
        return Ok(Vec::new());
    };
    let file = String::from_utf8_lossy(&file);
    let (_, mut targets) = key;
    targets.retain(|target| !file.contains(&toml::quote(target)));
    Ok(targets)
}

/// What the resolved view reads of a project, but the trees of the store: its outline, its toolchain unless the view
/// leaves it out, its real root, the Cargo form of its `members`, each first-party package, the lock and the request of
/// each domain, and each path package of a solution by the directory of its record.
struct Records {
    outline: Value<Outline>,
    /// Selected domains, including those whose declarations need no lock.
    domains: usize,
    toolchain: Option<Value<Toolchain>>,
    real: PathBuf,
    /// The `members` and `exclude` of the root `Cargo.toml`, and each `!` entry with no Cargo form
    /// ([`project::CargoForm`]). None for a lone package.
    form: Option<Value<project::Membership>>,
    /// The root `[workspace.metadata]` as JSON ([`project::WorkspaceMetadata`]).
    metadata: Option<String>,
    packages: Vec<(usize, Value<Package>)>,
    locks: Vec<Value<Lock>>,
    requests: Vec<Value<ResolveRequest>>,
    paths: Vec<(String, Value<Package>)>,
}

impl Records {
    /// Read the workspace declarations without opening a lock or a dependency tree.
    async fn declared(cx: &mut Cx<'_>, root: &Root, toolchain: bool, declarations_only: bool) -> Result<Self, Failure> {
        let outline = cx.get::<Load>(root).await?;
        let toolchain = match toolchain {
            true => Some(project::toolchain(cx, root).await?),
            false => None,
        };
        let real = project::real(cx, root).await?;
        let (form, metadata) = if root.workspace {
            let native = root.native();
            (
                Some(cx.get::<project::CargoForm>(&native).await?),
                (*cx.get::<project::WorkspaceMetadata>(&native).await?).clone(),
            )
        } else {
            (None, None)
        };
        // Only a no-deps query can select a separate trial workspace. Its lock never enters the root graph.
        let domains = if root.trial.is_some() && !declarations_only {
            1
        } else {
            outline.domains.len()
        };
        let mut packages = Vec::with_capacity(outline.packages.len());
        for (dir, &domain) in outline.packages.iter().zip(&outline.package_domains) {
            if domain < domains {
                let package = cx.get::<Resolve>(&(root.clone(), dir.to_path_buf())).await?;
                packages.push((domain, package));
            }
        }
        project::cargo_order(cx, root, &mut packages, |(_, package)| package).await?;
        Ok(Self {
            outline,
            domains,
            toolchain,
            real,
            form,
            metadata,
            packages,
            locks: Vec::new(),
            requests: Vec::new(),
            paths: Vec::new(),
        })
    }

    /// The records of the project at `root`, with its toolchain when `toolchain` holds. Each lock replays through
    /// `Replayed`, as a plan reads it.
    async fn read(cx: &mut Cx<'_>, root: &Root, toolchain: bool) -> Result<Self, Failure> {
        let mut records = Self::declared(cx, root, toolchain, false).await?;
        for domain in 0..records.domains {
            records.locks.push(cx.get::<Replayed>(&(root.clone(), domain)).await?);
            records.requests.push(cx.get::<Request>(&(root.clone(), domain)).await?);
        }
        records.read_paths(cx, root).await?;
        Ok(records)
    }

    /// Reads each path package that the locks name.
    async fn read_paths(&mut self, cx: &mut Cx<'_>, root: &Root) -> Result<(), Failure> {
        let mut dirs: Vec<String> = (self.locks.iter().flat_map(|lock| &lock.packages))
            .filter_map(|record| match identity_of(&record.identity)?.2 {
                Source::Path(dir) => Some(dir),
                _ => None,
            })
            .collect();
        dirs.sort();
        dirs.dedup();
        self.paths = Vec::with_capacity(dirs.len());
        for dir in dirs {
            let key = (
                root.dir.clone(),
                PathBuf::from(project::inside(cx, &root.dir, &dir).await?),
            );
            self.paths.push((dir, cx.get::<Dependency>(&key).await?));
        }
        Ok(())
    }

    /// Replaces the native locks when Cargo needs to resolve the graph and returns whether it did so.
    /// A missing source always requires Cargo resolution.
    async fn cargo_locks(
        &mut self,
        cx: &mut Cx<'_>,
        root: &Root,
        trees: &[Tree],
        sourced: bool,
    ) -> Result<bool, Failure> {
        // A root `[patch]` or a path dependency can select a workspace member. Native locks omit these links.
        // Cargo must resolve them even when the store already contains every source.
        let deps = self.paths.iter().flat_map(|(_, package)| &package.deps);
        let paths = deps.filter_map(|dep| match &dep.target {
            Target::External(written) => Some(&written.source),
            Target::Member(_) | Target::Crate(_) => None,
        });
        let mut named = false;
        for source in (self.outline.settings.patches.iter().map(|patch| &patch.source)).chain(paths) {
            named |= project::names_member(cx, &root.dir, &self.outline.packages, source)
                .await?
                .is_some();
        }
        let needs = {
            let names = cx.names().read();
            !sourced
                || named
                || (trees.iter().map(|(_, package, _)| package))
                    .chain(self.paths.iter().map(|(_, package)| package))
                    .chain(self.packages.iter().map(|(_, package)| package))
                    .any(|package| crate::resolve::cargo::needs(&package.deps, &package.features, &names))
        };
        if needs {
            for (domain, lock) in self.locks.iter_mut().enumerate() {
                // The root Cargo workspace excludes independent members and keeps their Cargo files intact.
                if self.outline.domains[domain].root.is_none() {
                    *lock = cx.get::<crate::resolve::CargoLock>(&(root.clone(), domain)).await?;
                }
            }
            self.read_paths(cx, root).await?;
        }
        Ok(needs)
    }

    /// Store directories for every locked registry or Git package, in order, without duplicates.
    fn tree_dirs(&self) -> Vec<String> {
        let mut trees: Vec<String> = (self.locks.iter().flat_map(|lock| &lock.packages))
            .filter_map(store::locked_source)
            .map(|(_, tree)| tree)
            .collect();
        trees.sort();
        trees.dedup();
        trees
    }

    /// Reads each available registry or Git package once, with its store directory, `[package.metadata]` and the workspace
    /// of a Git package. The flag reports whether the store contains every locked source tree.
    async fn trees(&self, cx: &mut Cx<'_>) -> Result<(Vec<Tree>, bool), Failure> {
        let trees = self.tree_dirs();
        let Some(root) = cx.store() else {
            return Ok((Vec::new(), trees.is_empty()));
        };
        let store = store::Store::new(root.to_path_buf());
        let mut stored = Vec::with_capacity(trees.len());
        let mut sourced = true;
        for batch in trees.chunks(crate::sys::rt::INPUT_BATCH) {
            store.hold_each(batch.iter().map(Path::new));
            let manifest = |dir: &String| store.root().join(dir).join("Cargo.toml");
            let reads = cx.start_ahead(batch.iter().map(manifest), std::iter::empty()).await?;
            cx.finish_ahead(reads).await?;
            for dir in batch {
                if cx.available_file(&manifest(dir)).await? {
                    let workspace = match store::git_tree_of(dir) {
                        Some(top) => project::git_workspace(cx, store.root(), dir, top).await?,
                        None => None,
                    };
                    stored.push((dir.clone(), cx.get::<Acquired>(dir).await?, workspace));
                } else {
                    sourced = false;
                }
            }
        }
        Ok((stored, sourced))
    }

    /// The text of the resolved view of these records, with the packages of `trees`, and `missing` in its `view`
    /// record.
    fn view(&self, cx: &Cx<'_>, trees: &[Tree], missing: &[&str]) -> String {
        let names = cx.names().read();
        let mut form = self.form.as_deref().map(Cow::Borrowed);
        if self.domains < self.outline.domains.len()
            && let Some(form) = &mut form
        {
            let (members, exclude, _) = form.to_mut();
            for domain in &self.outline.domains[self.domains..] {
                if let Some(root) = &domain.root {
                    members.retain(|dir| dir != root);
                    exclude.push(root.clone());
                }
            }
        }
        let resolution = Resolution {
            toolchain: self.toolchain.as_deref(),
            registries: &self.outline.settings.registries,
            form: form.as_deref(),
            default_members: self.outline.settings.default_members.as_deref(),
            metadata: self.metadata.as_deref(),
            packages: &self.packages,
            paths: &self.paths,
            trees,
            store: cx.store(),
            locks: &self.locks,
            requests: &self.requests,
            missing,
        };
        resolved(&names, &self.real, &self.outline.domains[..self.domains], &resolution)
    }
}

/// Publishes view directory `tree` from `facts` and `lock`, its root `Cargo.lock`. Includes facts and generated Cargo
/// files under `cargo/`, using flat names ([`cargo::flat`]). The writer of the trees of the store makes each file
/// read-only, and one rename publishes the directory. When another operation publishes it first, its tree stays, with
/// the same bytes. The writer takes the rules of this host alone, so each member that the host holds publishes. `last`
/// names the last view of the workspace that this build of subrosa published. Its files are this render of its facts and
/// its lock. Equal file bytes use no new blocks. macOS clones the previous view directory in one call. Other hosts use
/// hard links. Gives each file that the publication wrote, for the flush of its operation
/// ([`archive::Writer::publish`]).
///
/// # Errors
///
/// A write fails.
pub(crate) fn publish(
    budget: crate::sys::rt::Budget,
    tree: &Path,
    facts: &str,
    lock: Option<&str>,
    last: &Path,
) -> io::Result<Vec<PathBuf>> {
    let refused = |refused| match refused {
        Refused::Io(error) => error,
        refused => io::Error::other(refused.to_string()),
    };
    let (Some(parent), Some(name)) = (tree.parent(), tree.file_name().and_then(|name| name.to_str())) else {
        return Err(io::Error::other("a view has no directory of its own"));
    };
    let before = store::previous_view(last);
    let kept: FastMap<String, String> = (before.as_ref())
        .and_then(|dir| {
            let lock = std::fs::read_to_string(dir.join("cargo/Cargo.lock")).ok();
            let facts = std::fs::read_to_string(dir.join("facts")).ok()?;
            Some(cargo::served(&read::read(&facts)?, lock).into_iter().collect())
        })
        .unwrap_or_default();
    let files = cargo::served(&read::shared(facts).unwrap_or_default(), lock.map(str::to_owned));
    let mut writer = archive::Writer::new(budget, parent, name, String::new(), u64::MAX)?.local();
    // On macOS one clone takes `cargo/` of the last view, with no file that changed or went.
    #[cfg(target_os = "macos")]
    let cloned = before.as_ref().is_some_and(|dir| {
        let now: FastMap<&str, &str> = files
            .iter()
            .map(|(name, text)| (name.as_str(), text.as_str()))
            .collect();
        let gone: Vec<String> = (kept.iter())
            .filter(|(name, text)| now.get(name.as_str()) != Some(&text.as_str()))
            .filter_map(|(name, _)| cargo::flat(name))
            .collect();
        writer.cloned("cargo", &dir.join("cargo"), &gone).is_ok()
    });
    #[cfg(not(target_os = "macos"))]
    let cloned = false;
    for (name, text) in &files {
        let Some(flat) = cargo::flat(name) else {
            continue;
        };
        let same = kept.get(name) == Some(text);
        if cloned && same {
            continue;
        }
        let path = format!("cargo/{flat}");
        // A file of the last view that cannot be placed is written.
        let source = (before.as_ref()).filter(|_| same);
        let placed = source.is_some_and(|dir| {
            let source = &dir.join(&path);
            (writer.entry(Entry::Placed {
                path: path.as_bytes(),
                source,
                node: Node::File(false, text.len() as u64, B3::of(text.as_bytes())),
            }))
            .is_ok()
        });
        if !placed {
            written(&mut writer, &path, text).map_err(refused)?;
            // The builder of Polkadot copies the lock, and its Cargo then updates the copy.
            if name == "Cargo.lock" {
                writer.writable().map_err(refused)?;
            }
        }
    }
    written(&mut writer, "facts", facts).map_err(refused)?;
    let mut published = Vec::new();
    writer
        .publish(tree, |_| (), |(), files| published = files)
        .map_err(refused)?;
    // A name that cannot be written costs the next view its links.
    let pointer = last
        .file_name()
        .and_then(|pointer| pointer.to_str())
        .unwrap_or_default();
    drop(crate::sys::fs::write_whole(parent, pointer, name.as_bytes()));
    Ok(published)
}

/// Writes the read-only file `path` of the bytes of `text` through `writer`.
fn written(writer: &mut archive::Writer, path: &str, text: &str) -> Result<(), Refused> {
    let file = Entry::File {
        path: path.as_bytes(),
        size: text.len() as u64,
        executable: false,
    };
    writer.entry(file).and_then(|()| writer.data(text.as_bytes()))
}

/// The store directory of the view of `facts` that serves `lock`.
pub(crate) fn directory(facts: &str, lock: Option<&str>) -> String {
    store::view_dir(&[facts.lines().next().unwrap_or_default(), lock.unwrap_or_default()].concat())
}

/// Digest of a build-time subrosa answer, keyed by root, kind, and name. Uses [`cargo::Ask::text`]'s
/// canonical query with [`Look::Answer`], or a served Cargo path with [`Look::Served`]. Digests Cargo query answers
/// with a fixed root replacing the real root. A served file keys its text alone. Only subrosa writes the file, so its
/// other fields tell nothing of the project: a new view links the file, or holds the same text in another directory.
/// `None` when subrosa has no such answer now.
#[derive(Debug)]
pub(crate) struct Answer;

impl Query for Answer {
    const NAME: &'static str = "Answer";
    type Key = (Root, Look, String);
    type Value = Option<B3>;

    async fn compute(cx: &mut Cx<'_>, (root, look, name): &(Root, Look, String)) -> Result<Option<B3>, Failure> {
        if *look == Look::Served && root.trial.is_some() {
            return Ok(None);
        }
        if *look == Look::Answer && name == cargo::VERSION {
            let toolchain = project::toolchain(cx, root).await?;
            return Ok(Some(B3::of(cargo::version(&toolchain.release).as_bytes())));
        }
        if *look == Look::Served && name == "Cargo.lock" {
            return Ok(Some(B3::of(cx.get::<ServedLock>(root).await?.as_bytes())));
        }
        // The observed answer must use the same declarations as the action that read it.
        let workspace = *look == Look::Served || cargo::Ask::workspace_query(name);
        let facts = if workspace {
            cx.get::<CargoWorkspace>(&(root.clone(), false)).await?
        } else {
            cx.get::<Facts>(root).await?
        };
        let Some(view) = read::shared(&facts) else {
            return Ok(None);
        };
        let answer = match look {
            Look::Served => cargo::file(&view, name),
            _ => {
                let Some(ask) = cargo::Ask::of(name, &view) else {
                    return Ok(None);
                };
                match cargo::answer(&view, &ask, Path::new("/")) {
                    Err(error) if error.ends_with(cargo::NEEDS_SOURCES) => {
                        let facts = cx.get::<CargoMetadata>(root).await?;
                        read::shared(&facts).and_then(|view| cargo::answer(&view, &ask, Path::new("/")).ok())
                    }
                    answer => answer.ok(),
                }
            }
        };
        Ok(answer.map(|text| B3::of(text.as_bytes())))
    }
}

/// A tree of the store: its directory there, its package, and the directory of the workspace of a crate of git
/// ([`project::git_workspace`]).
type Tree = (String, Value<Package>, Option<String>);

/// Resolved-view data beside domains.
struct Resolution<'a> {
    toolchain: Option<&'a Toolchain>,
    /// The root `[registries]`.
    registries: &'a [(String, String)],
    /// The Cargo form of the `members` of a workspace ([`project::CargoForm`]).
    form: Option<&'a project::Membership>,
    /// The package names selected at the workspace root.
    default_members: Option<&'a [String]>,
    /// The root `[workspace.metadata]` as JSON.
    metadata: Option<&'a str>,
    packages: &'a [(usize, Value<Package>)],
    /// Each path package of a solution, by the directory of its record.
    paths: &'a [(String, Value<Package>)],
    /// Each tree of the store that a record names.
    trees: &'a [Tree],
    store: Option<&'a Path>,
    locks: &'a [Value<Lock>],
    /// The request of each domain, which binds each edge of a lock with it ([`Solved::bind`]).
    requests: &'a [Value<ResolveRequest>],
    missing: &'a [&'a str],
}

/// Resolved-view text starts with `view`, whose identity digests all following lines. Then lists toolchain,
/// registries, packages, domains, and each lock's member and record entries.
fn resolved(n: &Interner, root: &Path, domains: &[Domain], resolution: &Resolution<'_>) -> String {
    let mut body = Vec::new();
    let mut w = Writer::new();
    // A write into memory does not fail.
    let mut put = |fill: &mut dyn FnMut(&mut Writer)| line(&mut body, &mut w, |w| fill(w)).unwrap_or_default();
    if let Some(held) = resolution.toolchain {
        put(&mut |w| toolchain(w, held));
    }
    for (name, index) in resolution.registries {
        put(&mut |w| {
            w.key("type");
            w.string("registry");
            w.key("name");
            w.string(name);
            w.key("index");
            w.string(index);
        });
    }
    if let Some((members, exclude, unexcluded)) = resolution.form {
        put(&mut |w| {
            w.key("type");
            w.string("workspace");
            w.key("members");
            w.strings(members);
            if let Some(names) = resolution.default_members {
                w.key("default_members");
                w.strings(names);
            }
            w.key("exclude");
            w.strings(exclude);
            w.key("unexcluded");
            w.strings(unexcluded);
            if let Some(metadata) = resolution.metadata {
                w.key("metadata");
                w.raw(metadata);
            }
        });
    }
    for (domain, package) in resolution.packages {
        put(&mut |w| {
            self::package(w, n, (domains, *domain), package, None, &|_| true);
            if domains[*domain].root.is_some() {
                w.key("separate");
                w.bool(true);
            }
        });
    }
    for (_, package) in resolution.paths {
        put(&mut |w| self::package(w, n, (&[], 0), package, None, &|_| true));
    }
    for (_, package, workspace) in resolution.trees {
        put(&mut |w| {
            self::package(w, n, (&[], 0), package, None, &|_| true);
            w.key("tree");
            w.bool(true);
            if let Some(workspace) = workspace {
                w.key("workspace");
                w.string(workspace);
            }
        });
    }
    for domain in domains {
        put(&mut |w| self::domain(w, n, domain));
    }
    let solutions = domains.iter().zip(resolution.locks).zip(resolution.requests);
    for (at, ((domain, lock), request)) in solutions.enumerate() {
        let solved = Solved::new(lock.clone(), request.clone());
        for member in &lock.members {
            let package = (resolution.packages.iter())
                .find(|(of, package)| *of == at && n.text(package.name) == member.name)
                .map(|(_, package)| &**package);
            put(&mut |w| {
                w.key("type");
                w.string("member");
                w.key("domain");
                w.string(&domain.name);
                w.key("name");
                w.string(&member.name);
                w.key("deps");
                w.strings(&member.deps);
                if let Some(package) = package {
                    binds(w, n, &solved, Owner::Member(&member.name), package);
                }
            });
        }
        for record in &lock.packages {
            let Some((name, _, source)) = identity_of(&record.identity) else {
                continue;
            };
            let owner = match &source {
                Source::Path(dir) => (resolution.paths.iter())
                    .find(|(held, _)| held == dir)
                    .map(|(_, package)| package),
                _ => store::locked_source(record)
                    .and_then(|(_, dir)| resolution.trees.iter().find(|(held, ..)| *held == dir))
                    .map(|(_, package, _)| package),
            };
            put(&mut |w| {
                w.key("type");
                w.string("record");
                w.key("domain");
                w.string(&domain.name);
                w.key("id");
                w.string(&record.identity);
                w.key("name");
                w.string(&name);
                w.key("version");
                w.display(&record.version);
                w.key("source");
                source_value(w, &source);
                w.key("checksum");
                optional(w, record.checksum.map(|checksum| checksum.to_string()).as_deref());
                if let Some(revision) = &record.revision {
                    w.key("revision");
                    w.string(revision);
                }
                w.key("deps");
                w.strings(&record.deps);
                if let Some(package) = owner {
                    binds(w, n, &solved, Owner::Record(&record.identity), package);
                }
            });
        }
    }
    let mut text = Vec::with_capacity(body.len() + 256);
    line(&mut text, &mut w, |w| {
        header(w, "resolved", &B3::of(&body), root, None, resolution.missing);
        w.key("store");
        optional(w, resolution.store.map(|store| store.display().to_string()).as_deref());
    })
    .unwrap_or_default();
    text.extend(body);
    String::from_utf8(text).unwrap_or_default()
}

/// The `binds` of `package`, the package of the dependent `owner`: for each of its dependencies, in order, the record or
/// the member that `solved` binds, else `null`. subrosa as `$CARGO` reads each edge there, so it binds no edge itself.
fn binds(w: &mut Writer, n: &Interner, solved: &Solved, owner: Owner<'_>, package: &Package) {
    w.key("binds");
    w.array_start();
    for dep in &package.deps {
        let (key, value) = match (solved.bind(owner, dep, n), &dep.target) {
            (Bound::Record(record, _), _) => ("record", record.identity.as_str()),
            (Bound::Member, Target::External(written)) => ("member", n.text(written.name)),
            _ => {
                w.null();
                continue;
            }
        };
        w.object_start();
        w.key(key);
        w.string(value);
        w.object_end();
    }
    w.array_end();
}

/// The members of the `view` record: the view, its identity, the root, the target of a scope, and what the view
/// leaves out.
pub(crate) fn header(w: &mut Writer, view: &str, identity: &B3, root: &Path, target: Option<&str>, missing: &[&str]) {
    w.key("type");
    w.string("view");
    w.key("schema");
    w.u64(SCHEMA.into());
    w.key("view");
    w.string(view);
    w.key("identity");
    w.b3(identity);
    w.key("root");
    w.display(root.display());
    if let Some(target) = target {
        w.key("target");
        w.string(target);
    }
    w.key("missing");
    w.array_start();
    for missing in missing {
        w.string(missing);
    }
    w.array_end();
}

/// The fields of a package record (`--field`).
pub(crate) const FIELDS: &[&str] = &[
    "dir",
    "domain",
    "version",
    "publish",
    "edition",
    "rust-version",
    "license",
    "description",
    "repository",
    "homepage",
    "documentation",
    "keywords",
    "categories",
    "readme",
    "license-file",
    "include",
    "exclude",
    "metadata",
    "links",
    "default-run",
    "crates",
    "deps",
    "features",
    "feature-groups",
    "cfgs",
    "lints",
    "workspace-lints",
    "feature-policy",
    "test-feature-policy",
    "target-feature-policy",
    "replaced",
];

/// The members of the record of `package`, of the domain `domain` of `domains`: each of [`FIELDS`], or only `field`.
/// Each dependency that `admits` refuses is left out.
pub(crate) fn package(
    w: &mut Writer,
    n: &Interner,
    (domains, domain): (&[Domain], usize),
    package: &Package,
    field: Option<&str>,
    admits: &dyn Fn(&Dep) -> bool,
) {
    w.key("type");
    w.string("package");
    w.key("name");
    w.string(n.text(package.name));
    for &name in FIELDS {
        if field.is_none_or(|wanted| wanted == name) {
            w.key(name);
            field_value(w, n, (domains, domain), package, name, admits);
        }
    }
}

fn policy(w: &mut Writer, policy: Option<&FeaturePolicy>) {
    match policy {
        None => w.null(),
        Some(FeaturePolicy::Mode(mode)) => w.string(mode),
        Some(FeaturePolicy::List(sets)) => {
            w.array_start();
            for set in sets {
                match set.as_slice() {
                    [one] => w.string(one),
                    set => w.strings(set),
                }
            }
            w.array_end();
        }
    }
}

pub(crate) fn krate(w: &mut Writer, n: &Interner, package: &Package, krate: &Crate) {
    w.key("type");
    w.string("crate");
    w.key("package");
    w.string(n.text(package.name));
    crate_members(w, n, krate);
}

pub(crate) fn domain(w: &mut Writer, n: &Interner, domain: &Domain) {
    w.key("type");
    w.string("domain");
    w.key("name");
    w.string(&domain.name);
    if let Some(root) = &domain.root {
        w.key("root");
        w.string(root);
    }
    w.key("requirements");
    w.array_start();
    for requirement in &domain.requirements {
        requirement_value(w, n, requirement);
    }
    w.array_end();
}

/// The members of the record of `toolchain`. Installed toolchains use identities without view paths.
/// Different component sets can replace those views.
pub(crate) fn toolchain(w: &mut Writer, toolchain: &Toolchain) {
    let (origin, name) = origin(toolchain);
    let identity = &toolchain.identity;
    let local = match &identity.basis {
        Basis::Local { binary, manifest, .. } => Some((binary, manifest)),
        Basis::Installed(_) => None,
    };
    w.key("type");
    w.string("toolchain");
    w.key("origin");
    w.string(origin);
    w.key("name");
    optional(w, name);
    for (key, path) in [("rustc", &toolchain.rustc), ("sysroot", &toolchain.sysroot)] {
        w.key(key);
        optional(w, local.map(|_| path.display().to_string()).as_deref());
    }
    w.key("identity");
    w.b3(&identity.digest());
    w.key("release");
    w.display(&toolchain.release);
    for (key, field) in [
        ("commit-hash", "commit-hash"),
        ("commit-date", "commit-date"),
        ("llvm", "LLVM version"),
    ] {
        w.key(key);
        optional(w, identity.field(field));
    }
    w.key("host");
    w.string(&toolchain.host);
    w.key("binary");
    optional(w, local.map(|(binary, _)| binary.to_string()).as_deref());
    w.key("manifest");
    optional(
        w,
        local
            .and_then(|(_, manifest)| manifest.map(|digest| digest.to_string()))
            .as_deref(),
    );
    for (key, has) in [("capabilities", true), ("missing", false)] {
        w.key(key);
        w.array_start();
        capabilities(toolchain, has).for_each(|name| w.string(name));
        w.array_end();
    }
}

/// Where `toolchain` comes from, and its name: that of a local toolchain, or of the toolchain of the lock that subrosa
/// installed.
pub(crate) fn origin(toolchain: &Toolchain) -> (&'static str, Option<&str>) {
    match &toolchain.origin {
        Origin::Local(name) => ("local", Some(name.as_str())),
        Origin::Installed(name) => ("installed", Some(name.as_str())),
    }
}

/// The capabilities of `toolchain` that it has, or with `has` false, those that it lacks.
pub(crate) fn capabilities(toolchain: &Toolchain, has: bool) -> impl Iterator<Item = &'static str> {
    (toolchain.capabilities.each()).filter_map(move |(name, can)| (can == has).then_some(name))
}

/// The kind and value of a git reference: `rev`, `tag`, or `branch`.
pub(crate) fn git_ref(reference: &GitRef) -> (&'static str, &str) {
    match reference {
        GitRef::Rev(value) => ("rev", value),
        GitRef::Tag(value) => ("tag", value),
        GitRef::Branch(value) => ("branch", value),
    }
}

pub(crate) fn optional(w: &mut Writer, value: Option<&str>) {
    match value {
        Some(value) => w.string(value),
        None => w.null(),
    }
}

fn symbols(w: &mut Writer, n: &Interner, values: &[Sym]) {
    w.array_start();
    for &value in values {
        w.string(n.text(value));
    }
    w.array_end();
}

fn class(class: DepClass) -> &'static str {
    match class {
        DepClass::Normal => "normal",
        DepClass::Test => "test",
        DepClass::Build => "build",
    }
}

fn field_value(
    w: &mut Writer,
    n: &Interner,
    (domains, domain): (&[Domain], usize),
    package: &Package,
    field: &str,
    admits: &dyn Fn(&Dep) -> bool,
) {
    match field {
        "dir" => w.string(&slashed(&package.dir)),
        "domain" => optional(w, domains.get(domain).map(|domain| domain.name.as_str())),
        "version" => optional(w, package.version.as_ref().map(ToString::to_string).as_deref()),
        "publish" => match &package.publish {
            Some(publish) => w.strings(publish),
            None => w.null(),
        },
        "edition" => w.string(package.edition.as_str()),
        "rust-version" => optional(w, package.rust_version.as_deref()),
        "license" => optional(w, package.license.as_deref()),
        "description" => optional(w, package.description.as_deref()),
        "repository" => optional(w, package.repository.as_deref()),
        "homepage" => optional(w, package.homepage.as_deref()),
        "documentation" => optional(w, package.documentation.as_deref()),
        "keywords" => w.strings(&package.keywords),
        "categories" => w.strings(&package.categories),
        "readme" => optional(w, package.readme.as_deref()),
        "license-file" => optional(w, package.license_file.as_deref()),
        "include" => w.strings(&package.include),
        "exclude" => w.strings(&package.exclude),
        "metadata" => match &package.metadata {
            Some(metadata) => w.raw(metadata),
            None => w.null(),
        },
        "links" => optional(w, package.links.map(|links| n.text(links))),
        "default-run" => optional(w, package.default_run.map(|bin| n.text(bin))),
        "crates" => {
            w.array_start();
            for krate in &package.crates {
                w.object_start();
                crate_members(w, n, krate);
                w.object_end();
            }
            w.array_end();
        }
        "deps" => {
            w.array_start();
            for dep in package.deps.iter().filter(|dep| admits(dep)) {
                dep_value(w, n, package, dep);
            }
            w.array_end();
        }
        "features" => {
            w.array_start();
            for feature in &package.features {
                w.object_start();
                w.key("name");
                w.string(n.text(feature.name));
                w.key("enables");
                symbols(w, n, &feature.enables);
                w.object_end();
            }
            w.array_end();
        }
        "feature-groups" => {
            w.array_start();
            for (name, features) in &package.feature_groups {
                w.object_start();
                w.key("name");
                w.string(n.text(*name));
                w.key("features");
                symbols(w, n, features);
                w.object_end();
            }
            w.array_end();
        }
        "cfgs" => {
            w.array_start();
            for cfg in &package.cfgs {
                w.object_start();
                w.key("name");
                w.string(n.text(cfg.name));
                w.key("values");
                symbols(w, n, &cfg.values);
                w.object_end();
            }
            w.array_end();
        }
        "lints" => {
            w.array_start();
            for lint in &package.lints {
                w.object_start();
                w.key("tool");
                optional(w, lint.tool);
                w.key("name");
                w.string(&lint.name);
                w.key("level");
                w.string(lint.level);
                w.key("priority");
                w.i64(lint.priority);
                w.object_end();
            }
            w.array_end();
        }
        // Whether the lints of the root cover it: no `[lints] workspace = false`.
        "workspace-lints" => w.bool(!package.apart),
        "feature-policy" => policy(w, package.feature_policy.as_ref()),
        "test-feature-policy" => policy(w, package.test_policy.as_ref()),
        "target-feature-policy" => {
            w.object_start();
            for (target, sets) in &package.target_policy {
                w.key(target);
                policy(w, Some(sets));
            }
            w.object_end();
        }
        // The `ui` crate of each test that one replaces.
        _ => {
            w.array_start();
            package
                .replaced
                .iter()
                .for_each(|replaced| w.string(n.text(replaced.ui)));
            w.array_end();
        }
    }
}

fn crate_members(w: &mut Writer, n: &Interner, krate: &Crate) {
    w.key("name");
    w.string(n.text(krate.name));
    w.key("kind");
    w.string(krate.kind.as_str());
    if !krate.crate_types.0.is_empty() {
        w.key("crate-types");
        w.array_start();
        krate.crate_types.0.iter().for_each(|word| w.string(word));
        w.array_end();
    }
    w.key("path");
    w.string(n.text(krate.path));
    w.key("edition");
    w.string(krate.edition.as_str());
    w.key("discovered");
    w.bool(krate.discovered);
    w.key("harness");
    w.bool(krate.harness);
    w.key("requires");
    symbols(w, n, &krate.requires);
    w.key("test");
    w.bool(krate.test);
    w.key("doctest");
    w.bool(krate.doctest);
    w.key("doc");
    w.bool(krate.doc);
    w.key("set");
    optional(w, krate.set.map(|set| n.text(set)));
}

fn dep_value(w: &mut Writer, n: &Interner, package: &Package, dep: &Dep) {
    w.object_start();
    w.key("name");
    w.string(n.text(dep.name));
    w.key("class");
    w.string(class(dep.class));
    if let Some(req) = &dep.spec().member_version {
        w.key("member-version");
        w.string(req);
    }
    w.key("crate");
    optional(
        w,
        dep.krate
            .and_then(|index| package.crates.get(index as usize))
            .map(|krate| n.text(krate.name)),
    );
    w.key("target");
    w.object_start();
    match &dep.target {
        Target::Crate(index) => {
            w.key("crate");
            optional(w, package.crates.get(*index).map(|krate| n.text(krate.name)));
        }
        Target::Member(name) => {
            w.key("member");
            w.string(n.text(*name));
        }
        Target::External(requirement) => {
            w.key("external");
            requirement_value(w, n, requirement);
        }
    }
    w.object_end();
    w.key("features");
    symbols(w, n, &dep.spec().features);
    w.key("default-features");
    w.bool(dep.spec().default_features);
    w.key("optional");
    w.bool(dep.spec().optional);
    w.key("public");
    w.bool(dep.spec().public);
    w.key("when");
    optional(w, dep.spec().target_key());
    w.key("cfg");
    symbols(w, n, &dep.spec().cfg);
    // The keys of an artifact need are one object, so its `target` is no second key of the dependency.
    if let Some(artifact) = &dep.spec().artifact {
        w.key("artifact");
        w.object_start();
        w.key("kinds");
        w.array_start();
        for &(kind, name) in &artifact.kinds {
            match name {
                Some(name) => w.display(format_args!("{}:{}", kind.as_str(), n.text(name))),
                None => w.string(kind.as_str()),
            }
        }
        w.array_end();
        w.key("target");
        optional(w, artifact.target.map(|target| n.text(target)));
        w.key("lib");
        w.bool(artifact.lib);
        w.object_end();
    }
    w.object_end();
}

fn requirement_value(w: &mut Writer, n: &Interner, requirement: &Requirement) {
    w.object_start();
    w.key("name");
    w.string(n.text(requirement.name));
    w.key("version");
    optional(w, requirement.version.as_ref().map(ToString::to_string).as_deref());
    w.key("source");
    source_value(w, &requirement.source);
    w.object_end();
}

fn source_value(w: &mut Writer, source: &Source) {
    w.object_start();
    match source {
        Source::Registry(name) => {
            w.key("registry");
            w.string(name);
        }
        Source::Git { url, reference } => {
            w.key("git");
            w.string(url);
            let (what, value) = git_ref(reference);
            w.key(what);
            w.string(value);
        }
        Source::Path(path) => {
            w.key("path");
            w.string(path);
        }
    }
    w.object_end();
}
