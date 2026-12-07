//! Git sources: the tree of a git revision in `src-v1/git-<revision>` of the store, with its submodules,
//! its package index, and its receipt. The VCS seam fetches and streams each tree, and the contained writer of
//! `archive` writes it. A revision whose tree and receipt the store holds starts no git process.

use std::{
    collections::VecDeque,
    ffi::OsString,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
};

use super::archive::{self, Digests, Refused, Writer};
use crate::{
    diagnostic::Diagnostic,
    format::toml,
    project::GitRef,
    store::{GitReceipt, Store, git_dir},
    sys::{net::client::Net, rt},
    vcs::{self, Format, Origin, Reference, Revision},
};

/// The most bytes of a `Cargo.toml` that the package index reads.
const MANIFEST: usize = 1 << 20;

/// The tree of a git revision in the store, with its receipt.
#[derive(Clone, Debug)]
pub(crate) struct GitTree {
    pub(crate) revision: Revision,
    /// The directory of the tree, relative to the store.
    pub(crate) dir: String,
    pub(crate) receipt: GitReceipt,
    /// The bytes of the objects that this acquisition streamed from git. `None` for a tree that the store held.
    pub(crate) read: Option<u64>,
}

impl GitTree {
    /// The directory of the first package `name` of the index, relative to the tree: `""` for the top.
    pub(crate) fn package(&self, name: &str) -> Option<&str> {
        (self.receipt.packages.iter())
            .find(|(named, ..)| named == name)
            .map(|(_, dir, _)| dir.as_str())
    }
}

/// Git source acquisitions for one operation. Holds machine git, discovered on first use, the network client, and the
/// store.
#[derive(Debug)]
pub(crate) struct Sources {
    net: Arc<Net>,
    store: PathBuf,
    /// The environment of subrosa, which each git process takes but the variables that choose a repository.
    environment: Vec<(OsString, OsString)>,
    git: OnceLock<Result<Arc<vcs::Git>, Diagnostic>>,
}

impl Sources {
    pub(crate) fn new(net: Arc<Net>, store: PathBuf, environment: Vec<(OsString, OsString)>) -> Self {
        Self {
            net,
            store,
            environment,
            git: OnceLock::new(),
        }
    }

    /// The git of the machine, found once. Two acquisitions that start at once can both probe it, which costs a note
    /// read.
    async fn git(&self, runtime: &rt::Context) -> Result<Arc<vcs::Git>, Diagnostic> {
        if let Some(git) = self.git.get() {
            return git.clone();
        }
        let found = vcs::Git::find(runtime, &self.store, self.environment.clone())
            .await
            .map(Arc::new);
        self.git.get_or_init(|| found).clone()
    }

    /// The tree for `want` at `origin`. Reuses a stored revision tree with its receipt without git
    /// processes. Otherwise, resolves references through GitHub's commits API or `ls-remote` for existing caches. New
    /// caches obtain revisions by fetching the reference. Fetching holds the cache lock, which releases on crash. The
    /// tree streams into the store under its tree lock, with submodules from their own caches. Publishes with its
    /// receipt.
    pub(crate) async fn acquire(
        &self,
        runtime: &rt::Context,
        origin: &Origin,
        want: &Reference,
    ) -> Result<GitTree, Diagnostic> {
        let store = Store::new(self.store.clone());
        if let Reference::Revision(revision) = want
            && let Some(held) = held(runtime, &store, revision).await
        {
            return Ok(held);
        }
        self.online(origin, &want.shown())?;
        let git = self.git(runtime).await?;
        let format = match want {
            Reference::Revision(revision) => revision.format(),
            _ => Format::Sha1,
        };
        let cache = store.git_cache(format.name(), origin.canonical());
        let lock = taken(runtime, &cache).await?;
        let (revision, fetched) = match want {
            Reference::Revision(revision) => (*revision, false),
            _ if cache.join("HEAD").is_file() => {
                let resolved = vcs::resolve(runtime, (&git, &self.net), &cache, origin, want).await?;
                (resolved, false)
            }
            _ => (vcs::fetch(runtime, &git, &cache, origin, want).await?, true),
        };
        let tree = match claim(runtime, &store, &revision).await? {
            Ok(tree) => tree,
            Err(held) => return Ok(held),
        };
        if !fetched {
            vcs::fetch(runtime, &git, &cache, origin, &Reference::Revision(revision)).await?;
        }
        let acquired = materialize(runtime, &git, &store, (origin, &cache), (revision, true)).await;
        drop((tree, lock));
        acquired
    }

    /// Expands `origin`'s short revision `short` under the origin cache lock. Uses GitHub's
    /// commits API, or otherwise fetches all branches and tags.
    pub(crate) async fn expand(
        &self,
        runtime: &rt::Context,
        origin: &Origin,
        short: &str,
    ) -> Result<Revision, Diagnostic> {
        self.online(origin, &format!("the revision `{short}`"))?;
        let git = self.git(runtime).await?;
        let cache = Store::new(self.store.clone()).git_cache(Format::Sha1.name(), origin.canonical());
        let lock = taken(runtime, &cache).await?;
        let expanded = vcs::expand(runtime, (&git, &self.net), &cache, origin, short).await;
        drop(lock);
        expanded
    }

    /// SR7007 offline: git starts no process, and the API takes no request. `shown` names what the source lacks.
    fn online(&self, origin: &Origin, shown: &str) -> Result<(), Diagnostic> {
        match self.net.offline() {
            false => Ok(()),
            true => {
                let message = format!(
                    "the git source `{}` at {shown} is not in the store, and subrosa runs offline",
                    origin.url()
                );
                Err(Diagnostic::error("SR7007", message)
                    .help("run the command once with the network, or `sr fetch`, then run it offline"))
            }
        }
    }
}

/// The tree of the commit `revision` of the repository of the worktree at `root`, whose git directory is `dir`, in the
/// store. Its objects stream from that repository with no transport, so no read fetches.
/// A gitlink refuses the tree: no submodule is fetched, and none counts as absent. A held tree of the revision serves
/// with no git process.
///
/// # Errors
///
/// SR8008 for a tree with a submodule, the errors of git, and SR5002 for a store effect that fails.
pub(crate) async fn base_tree(
    runtime: &rt::Context,
    git: &vcs::Git,
    store: &Store,
    (root, dir): (&Path, &Path),
    revision: Revision,
) -> Result<GitTree, Diagnostic> {
    let lock = match claim(runtime, store, &revision).await? {
        Ok(lock) => lock,
        Err(held) => return Ok(held),
    };
    let origin = Origin::worktree(root);
    let made = materialize(runtime, git, store, (&origin, dir), (revision, false)).await;
    drop(lock);
    made
}

/// A manifest git reference. Accepts full revisions, `refs/` names, tags, `branch = "HEAD"` for the
/// default branch, and other branches. A short revision is SR1003: a lock holds the full one.
pub(crate) fn reference(reference: &GitRef) -> Result<Reference, Diagnostic> {
    Ok(match reference {
        GitRef::Rev(rev) if rev.starts_with("refs/") => Reference::Named(rev.clone()),
        GitRef::Rev(rev) => Reference::Revision(Revision::of_hex(rev).ok_or_else(|| {
            Diagnostic::error("SR1003", format!("`rev = \"{rev}\"` names no full revision"))
                .help("write the 40 hex digits of the commit, or a name under `refs/`")
        })?),
        GitRef::Tag(tag) => Reference::Tag(tag.clone()),
        GitRef::Branch(branch) if branch == "HEAD" => Reference::Head,
        GitRef::Branch(branch) => Reference::Branch(branch.clone()),
    })
}

/// The crash-released lock of the cache `cache`, which each process of a store takes for a fetch and the streams of
/// its trees.
async fn taken(runtime: &rt::Context, cache: &Path) -> Result<crate::sys::fs::Lock, Diagnostic> {
    let parent = cache.parent().unwrap_or(cache);
    std::fs::create_dir_all(parent).map_err(|error| io(&parent.display().to_string(), &error))?;
    let lock = archive::exclusive(runtime, cache, |_| false).await;
    match lock {
        Ok(Some(lock)) => Ok(lock),
        Ok(None) => Err(io(&cache.display().to_string(), &std::io::Error::other("no lock"))),
        Err(error) => Err(io(&cache.display().to_string(), &error)),
    }
}

/// The tree of `revision` that the store holds with its receipt.
async fn held(runtime: &rt::Context, store: &Store, revision: &Revision) -> Option<GitTree> {
    let (store, revision) = (store.clone(), *revision);
    runtime
        .blocking(0, move || {
            let dir = git_dir(&revision.hex());
            store.hold(Path::new(&dir));
            let receipt = store.read_git_receipt(&dir).filter(|_| store.path(&dir).is_dir())?;
            Some(GitTree {
                revision,
                dir,
                receipt,
                read: None,
            })
        })
        .await
}

/// The lock of the tree of `revision` in the store, which a process takes to publish the tree, or the tree when the
/// store holds it. A tree that another process publishes while this one waits for the lock is the tree.
async fn claim(
    runtime: &rt::Context,
    store: &Store,
    revision: &Revision,
) -> Result<Result<crate::sys::fs::Lock, GitTree>, Diagnostic> {
    if let Some(held) = held(runtime, store, revision).await {
        return Ok(Err(held));
    }
    let dir = git_dir(&revision.hex());
    let path = store.path(&dir);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| io(&dir, &error))?;
    }
    match archive::exclusive(runtime, &path, Path::is_dir).await {
        Ok(Some(lock)) => Ok(Ok(lock)),
        Ok(None) => held(runtime, store, revision)
            .await
            .map(Err)
            .ok_or_else(|| unreceipted(&dir)),
        Err(error) => Err(io(&dir, &error)),
    }
}

/// SR0012 for exhausted input capacity, or SR5002 for a failed store effect at `path`.
fn io(path: &str, error: &std::io::Error) -> Diagnostic {
    match error.kind() {
        std::io::ErrorKind::OutOfMemory => Diagnostic::error("SR0012", format!("cannot read `{path}`: {error}")),
        _ => Diagnostic::error("SR5002", format!("cannot write `{path}` in the store: {error}")),
    }
}

/// SR5002: another process published the tree `dir` with no receipt.
fn unreceipted(dir: &str) -> Diagnostic {
    Diagnostic::error("SR5002", format!("the store holds the tree `{dir}` with no receipt"))
        .help("remove the tree from the store, and subrosa acquires it again")
}

/// Tree streaming state. Holds the writer, current submodule gitlink path, and top-tree `Cargo.toml` files with
/// directories for the package index.
#[derive(Debug)]
struct Sink {
    writer: Writer,
    /// The path of the gitlink of the submodule in progress with its `/`, or `""` for the top tree.
    prefix: String,
    manifests: Vec<(String, Vec<u8>)>,
    /// Whether the bytes of the file in progress go to the last manifest.
    reading: bool,
    /// Whether a gitlink takes the tree of its submodule. Otherwise a gitlink refuses the tree.
    submodules: bool,
    /// The bytes of each file and link so far.
    read: u64,
}

/// Writes one entry of a tree. A component that names `.git` on some host is refused, as git refuses it in a checkout.
/// A gitlink is a directory, which its submodule fills.
fn write(sink: &mut Sink, entry: vcs::Entry<'_>) -> Result<(), Refused> {
    let full = |prefix: &str, path: &[u8]| -> Result<Vec<u8>, Refused> {
        let shown = String::from_utf8_lossy(path);
        if shown.split('/').any(dotgit) {
            return Err(Refused::Entry {
                path: shown.into_owned(),
                rule: "has a component that names `.git` on some host",
            });
        }
        Ok([prefix.as_bytes(), path].concat())
    };
    match entry {
        vcs::Entry::File { path, executable, size } => {
            let full = full(&sink.prefix, path)?;
            sink.writer.entry(archive::Entry::File {
                path: &full,
                size,
                executable,
            })?;
            sink.reading = false;
            if sink.prefix.is_empty()
                && let Some(dir) = indexed(path, &sink.manifests)
            {
                sink.manifests.push((dir, Vec::new()));
                sink.reading = true;
            }
            Ok(())
        }
        vcs::Entry::Data(bytes) => {
            sink.read += bytes.len() as u64;
            if sink.reading
                && let Some((_, manifest)) = sink.manifests.last_mut()
                && manifest.len() + bytes.len() <= MANIFEST
            {
                manifest.extend_from_slice(bytes);
            }
            sink.writer.data(bytes)
        }
        vcs::Entry::Symlink { path, target } => {
            let full = full(&sink.prefix, path)?;
            sink.read += target.len() as u64;
            sink.reading = false;
            sink.writer.entry(archive::Entry::Symlink { path: &full, target })
        }
        vcs::Entry::Gitlink { path, .. } => {
            let full = full(&sink.prefix, path)?;
            if !sink.submodules {
                return Err(Refused::Entry {
                    path: String::from_utf8_lossy_owned(full),
                    rule: "is a submodule, which this tree does not take",
                });
            }
            sink.reading = false;
            sink.writer.entry(archive::Entry::Directory { path: &full })
        }
    }
}

/// Whether component `name` identifies `.git` on any host. Includes case variants, HFS+-ignored code points, and NTFS
/// short name `git~1`.
fn dotgit(name: &str) -> bool {
    let ignored = |c: &char| matches!(*c, '\u{200c}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{206a}'..='\u{206f}' | '\u{feff}');
    (name.chars().filter(|c| !ignored(c)))
        .map(|c| c.to_ascii_lowercase())
        .eq(".git".chars())
        || name.eq_ignore_ascii_case("git~1")
}

/// The directory of top-tree `Cargo.toml` file `path`, if Cargo's walk reads it. Excludes dot-prefixed subdirectories
/// and `target` beside an earlier manifest in `manifests`. A tree streams in the order of its paths, so a
/// `Cargo.toml` comes before the `target` beside it.
fn indexed(path: &[u8], manifests: &[(String, Vec<u8>)]) -> Option<String> {
    let path = std::str::from_utf8(path).ok()?;
    let dir = match path.rsplit_once('/') {
        Some((dir, "Cargo.toml")) => dir,
        None if path == "Cargo.toml" => "",
        _ => return None,
    };
    let mut above = String::new();
    for component in dir.split('/').filter(|component| !component.is_empty()) {
        let beside_manifest = manifests.iter().any(|(held, _)| *held == above);
        if component.starts_with('.') || (component == "target" && beside_manifest) {
            return None;
        }
        above = match above.is_empty() {
            true => component.to_owned(),
            false => format!("{above}/{component}"),
        };
    }
    Some(dir.to_owned())
}

/// The name of the package of `manifest`, a `Cargo.toml`: its `[package] name`. `None` for a virtual manifest, and for
/// one that does not read.
fn package_name(manifest: &[u8]) -> Option<String> {
    let document = toml::parse(manifest).ok()?;
    let package = document.table(document.root(), "package").ok()??;
    document.string(package, "name").ok()?.map(str::to_owned)
}

/// Streams `origin`'s `revision` tree from `cache` into the store. Then, with `submodules`, streams each submodule from
/// its own cache. Without it, a gitlink refuses the tree. Publishes with its receipt. Each git process holds a token of
/// the pool.
async fn materialize(
    runtime: &rt::Context,
    git: &vcs::Git,
    store: &Store,
    (origin, cache): (&Origin, &Path),
    (revision, submodules): (Revision, bool),
) -> Result<GitTree, Diagnostic> {
    let dir = git_dir(&revision.hex());
    let (parent, name) = dir.rsplit_once('/').unwrap_or(("", dir.as_str()));
    // A git tree has no bound of its own: its bytes are those that the fetch took.
    let writer = Writer::new(
        runtime.buffers().clone(),
        &store.path(parent),
        name,
        String::new(),
        u64::MAX,
    )
    .map_err(|error| io(&dir, &error))?;
    let sink = Sink {
        writer,
        prefix: String::new(),
        manifests: Vec::new(),
        reading: false,
        submodules,
        read: 0,
    };
    let streamed = vcs::tree(runtime, git, cache, origin, &revision, sink, write).await;
    let streamed = streamed.map_err(|failed| refused(failed, origin, &revision, &dir))?;
    let commit = streamed.revision;
    let mut sink = streamed.writer;
    let mut queue: VecDeque<(Origin, String, vcs::Submodule)> = (streamed.submodules.into_iter())
        .map(|module| (origin.clone(), String::new(), module))
        .collect();
    let mut submodules = Vec::new();
    while let Some((parent, prefix, module)) = queue.pop_front() {
        let path = format!("{prefix}{}", module.path);
        let origin = parent.submodule(&module.url)?;
        let cache = store.git_cache(module.revision.format().name(), origin.canonical());
        let lock = taken(runtime, &cache).await?;
        let git_fetched = vcs::fetch(runtime, git, &cache, &origin, &Reference::Revision(module.revision)).await;
        git_fetched?;
        sink.prefix = format!("{path}/");
        let streamed = vcs::tree(runtime, git, &cache, &origin, &module.revision, sink, write).await;
        let streamed = streamed.map_err(|failed| refused(failed, &origin, &module.revision, &dir))?;
        drop(lock);
        sink = streamed.writer;
        for nested in streamed.submodules {
            queue.push_back((origin.clone(), format!("{path}/"), nested));
        }
        submodules.push((path, (origin.canonical().to_owned(), module.revision.to_string())));
    }
    let (store, origin_name, read) = (store.clone(), origin.canonical().to_owned(), sink.read);
    let published = runtime
        .blocking(0, move || {
            let tree = store.path(&git_dir(&commit.hex()));
            let Sink { writer, manifests, .. } = sink;
            let mut written = None;
            let published = writer.publish(&tree, Writer::digests, |digests, mut files| {
                store.grew(crate::store::Class::Sources, digests.bytes);
                let receipt = receipt(&origin_name, &commit, &digests, &manifests, submodules);
                files.extend(store.git_receipt(&git_dir(&commit.hex()), &receipt).ok());
                store.published(files);
                written = Some(receipt);
            });
            published.map(|_| written.or_else(|| store.read_git_receipt(&git_dir(&commit.hex()))))
        })
        .await;
    let dir = git_dir(&commit.hex());
    match published {
        Ok(Some(receipt)) => Ok(GitTree {
            revision: commit,
            dir,
            receipt,
            read: Some(read),
        }),
        Ok(None) => Err(unreceipted(&dir)),
        Err(failed) => Err(refused(vcs::Failed::Write(failed), origin, &commit, &dir)),
    }
}

/// The vendor tree at `from` for `revision` of `origin`. Streams files and links in path order through the git
/// tree writer. Publishes with its receipt. A copy holds the files of each submodule, so its receipt names no
/// submodule. A revision whose tree and receipt the store holds reads no file.
///
/// # Errors
///
/// SR8008 for an entry that the writer refuses, and SR5002 for a read or a write that fails.
pub(crate) async fn copied(
    runtime: &rt::Context,
    store: &Store,
    from: &Path,
    (origin, revision): (&Origin, Revision),
) -> Result<GitTree, Diagnostic> {
    let lock = match claim(runtime, store, &revision).await? {
        Ok(lock) => lock,
        Err(held) => return Ok(held),
    };
    let dir = git_dir(&revision.hex());
    let (owned, from, name) = (store.clone(), from.to_path_buf(), origin.canonical().to_owned());
    let budget = runtime.buffers().clone();
    let copied = runtime
        .blocking(0, move || copy(budget, &owned, &from, &name, revision))
        .await;
    drop(lock);
    match copied {
        Ok(Some(tree)) => Ok(tree),
        Ok(None) => Err(unreceipted(&dir)),
        Err(failed) => Err(refused(vcs::Failed::Write(failed), origin, &revision, &dir)),
    }
}

/// Writes files and links under `from` into `revision`'s store tree in path order. Publishes with `origin`'s receipt.
/// `None` when another process published it with no receipt.
fn copy(
    budget: rt::Budget,
    store: &Store,
    from: &Path,
    origin: &str,
    revision: Revision,
) -> Result<Option<GitTree>, Refused> {
    let dir = git_dir(&revision.hex());
    let (parent, name) = dir.rsplit_once('/').unwrap_or(("", dir.as_str()));
    let writer = Writer::new(budget, &store.path(parent), name, String::new(), u64::MAX).map_err(Refused::Io)?;
    let mut sink = Sink {
        writer,
        prefix: String::new(),
        manifests: Vec::new(),
        reading: false,
        submodules: true,
        read: 0,
    };
    let mut paths = Vec::new();
    listed(from, (Path::new(""), b""), &mut paths).map_err(Refused::Io)?;
    paths.sort();
    for (path, relative) in paths {
        // On Windows a name is UTF-16. For one that is not Unicode, `listed` takes the bytes that `OsStr` holds, which
        // no text names. So the entry shows one `�` for each unit that is no character, as a Unix name shows each such
        // byte.
        #[cfg(windows)]
        if relative.to_str().is_none() {
            let path = relative.to_string_lossy().replace('\\', "/");
            return Err(Refused::Entry {
                path,
                rule: "has a name that is not UTF-8",
            });
        }
        let full = from.join(&relative);
        let metadata = std::fs::symlink_metadata(&full).map_err(Refused::Io)?;
        if metadata.is_symlink() {
            let mut target = std::fs::read_link(&full)
                .map_err(Refused::Io)?
                .into_os_string()
                .into_encoded_bytes();
            (target.iter_mut().filter(|byte| **byte == b'\\')).for_each(|byte| *byte = b'/');
            write(
                &mut sink,
                vcs::Entry::Symlink {
                    path: &path,
                    target: &target,
                },
            )?;
            continue;
        }
        let bytes = std::fs::read(&full).map_err(Refused::Io)?;
        #[cfg(unix)]
        let executable = std::os::unix::fs::PermissionsExt::mode(&metadata.permissions()) & 0o111 != 0;
        #[cfg(not(unix))]
        let executable = false;
        write(
            &mut sink,
            vcs::Entry::File {
                path: &path,
                executable,
                size: bytes.len() as u64,
            },
        )?;
        write(&mut sink, vcs::Entry::Data(&bytes))?;
    }
    let Sink { writer, manifests, .. } = sink;
    let mut written = None;
    writer.publish(&store.path(&dir), Writer::digests, |digests, mut files| {
        store.grew(crate::store::Class::Sources, digests.bytes);
        let receipt = receipt(origin, &revision, &digests, &manifests, Vec::new());
        files.extend(store.git_receipt(&dir, &receipt).ok());
        store.published(files);
        written = Some(receipt);
    })?;
    let receipt = written.or_else(|| store.read_git_receipt(&dir));
    Ok(receipt.map(|receipt| GitTree {
        revision,
        dir,
        receipt,
        read: None,
    }))
}

/// Adds each file and link under the directory `dir` of `root`, whose path in the tree is `at`, to `paths`: its path in
/// the tree, with `/` between the bytes of its names, and its path below `root`. The writer refuses a path whose bytes
/// are not UTF-8 (SR8008), and `copy` refuses a Windows name that is not Unicode.
fn listed(root: &Path, (dir, at): (&Path, &[u8]), paths: &mut Vec<(Vec<u8>, PathBuf)>) -> std::io::Result<()> {
    for entry in std::fs::read_dir(root.join(dir))? {
        let entry = entry?;
        let name = entry.file_name();
        let path = match at {
            [] => name.as_encoded_bytes().to_vec(),
            at => [at, b"/", name.as_encoded_bytes()].concat(),
        };
        let relative = dir.join(name);
        match entry.file_type()?.is_dir() {
            true => listed(root, (&relative, &path), paths)?,
            false => paths.push((path, relative)),
        }
    }
    Ok(())
}

/// Receipt for `origin`'s `commit` tree. Holds tree digests, the package index from `manifests`, and `submodules`
/// with their directory digests.
fn receipt(
    origin: &str,
    commit: &Revision,
    digests: &Digests,
    manifests: &[(String, Vec<u8>)],
    submodules: Vec<(String, (String, String))>,
) -> GitReceipt {
    let of = |dir: &str| match dir {
        "" => digests.root,
        dir => digests.dirs.get(dir).copied().unwrap_or(digests.root),
    };
    let packages = (manifests.iter())
        .filter_map(|(dir, manifest)| Some((package_name(manifest)?, dir.clone(), of(dir))))
        .collect();
    let submodules = (submodules.into_iter())
        .map(|(path, module)| {
            let digest = of(&path);
            (path, module, digest)
        })
        .collect();
    GitReceipt {
        origin: origin.to_owned(),
        revision: commit.to_string(),
        tree: digests.root,
        packages,
        submodules,
    }
}

/// Diagnostic for failure to stream `origin` at `revision` into store directory `dir`. Gives git errors, SR8008 for
/// rejected entries or bounds, and SR5002 for write failures.
fn refused(failed: vcs::Failed<Refused>, origin: &Origin, revision: &Revision, dir: &str) -> Diagnostic {
    match failed {
        vcs::Failed::Git(diagnostic) => diagnostic,
        vcs::Failed::Write(Refused::Io(error)) => io(dir, &error),
        vcs::Failed::Write(refused) => Diagnostic::error(
            "SR8008",
            format!(
                "the tree of `{}` at `{}` is refused: {refused}",
                origin.url(),
                revision.hex()
            ),
        )
        .note("subrosa published no tree of it"),
    }
}

#[cfg(test)]
mod tests;
