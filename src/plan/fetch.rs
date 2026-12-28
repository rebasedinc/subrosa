//! `sr fetch` stores every source and toolchain component that a root build can need. Later runs need no network.

use crate::{
    diagnostic::Diagnostic,
    engine::{Cx, Failure, Query},
    project::{self, Load, Root, Selected, Source},
    resolve,
    source::{Acquired, Tree, Trees},
    toolchain,
    vcs::Revision,
};

/// Counts sources and toolchain components that a root build can need, keyed by root, once the store holds each.
/// Each tree that the store lacks downloads or acquires at once. The errors of each tree and component that no
/// download gives.
#[derive(Debug)]
pub(crate) struct Fetched;

impl Query for Fetched {
    const NAME: &'static str = "Fetched";
    type Key = Root;
    type Value = (usize, usize);

    async fn compute(cx: &mut Cx<'_>, root: &Root) -> Result<(usize, usize), Failure> {
        let outline = cx.get::<Load>(root).await?;
        let mut errors = Vec::new();
        let locked = locked(cx, root, &outline).await?;
        let sources = acquire(cx, root, locked, &mut errors).await?;
        let components = match components(cx, root, &outline).await {
            Ok(components) => components,
            Err(mut failed) => {
                errors.append(&mut failed);
                0
            }
        };
        // `$CARGO metadata` of a script can need the index of a registry, and a package that no native lock holds. Where
        // the native versions permit no lock of Cargo, only such a script fails.
        if errors.is_empty()
            && let Err(failed) = cx.get::<crate::view::CargoMetadata>(root).await
        {
            errors.extend(failed.into_iter().filter(|error| !error.code.starts_with("SR6")));
        }
        match errors.is_empty() {
            true => Ok((sources, components)),
            false => Err(errors),
        }
    }
}

/// Acquires one set of immutable registry and Git sources.
pub(crate) async fn acquire(
    cx: &mut Cx<'_>,
    root: &Root,
    Locked {
        trees: wanted,
        revisions,
    }: Locked,
    errors: &mut Vec<Diagnostic>,
) -> Result<usize, Failure> {
    let sources = wanted.len() + revisions.len();
    let mut missing: Vec<(Tree, Failure)> = Vec::new();
    for tree in wanted {
        match cx.get::<Acquired>(&tree.dir).await {
            Ok(_) => {}
            Err(failed) if failed.iter().all(|error| error.code == "SR4001") => missing.push((tree, failed)),
            Err(mut failed) => errors.append(&mut failed),
        }
    }
    let mut lacked = Vec::new();
    for (dir, url, revision) in revisions {
        // A Cargo lock names the revision but omits the package directory. Only the receipt can locate it.
        let failed = if let Some(path) = &dir {
            match cx.get::<Acquired>(path).await {
                Ok(_) => continue,
                Err(failed) if failed.iter().all(|error| error.code == "SR4001") => failed,
                Err(mut failed) => {
                    errors.append(&mut failed);
                    continue;
                }
            }
        } else {
            Vec::new()
        };
        lacked.push((dir, url, revision, failed));
    }
    if missing.is_empty() && lacked.is_empty() {
        return Ok(sources);
    }
    // A tree of a registry whose index names no archive keeps its SR4001.
    let mut manifests = std::collections::BTreeMap::<String, Vec<String>>::new();
    let store = cx.store().map(std::path::Path::to_path_buf);
    let mut trees = Trees::new(cx, root).await;
    let served = trees.as_ref().map(Trees::names).unwrap_or_default();
    for (tree, mut failed) in missing {
        match (&mut trees, served.contains(&tree.registry)) {
            (Some(trees), true) => {
                manifests.entry(tree.dir.clone()).or_default().push(tree.dir.clone());
                trees.want(tree);
            }
            _ => errors.append(&mut failed),
        }
    }
    for (dir, url, revision, mut failed) in lacked {
        match &mut trees {
            Some(trees) => {
                let tree = crate::store::git_dir(&revision.hex());
                if let Some(dir) = dir {
                    manifests.entry(tree.clone()).or_default().push(dir);
                }
                trees.want_git(tree, &url, revision);
            }
            None if failed.is_empty() => errors.push(Diagnostic::error(
                "SR4001",
                format!("cannot acquire the Git tree of `{url}` at {revision}"),
            )),
            None => errors.append(&mut failed),
        }
    }
    if let Some(trees) = &mut trees {
        while let Some((tree, outcome)) = trees.next().await {
            if let Err(error) = outcome {
                errors.push(error);
                manifests.remove(&tree);
            }
        }
    }
    // Drain the downloads before borrowing a file worker to refresh the negative manifest reads.
    if let Some(store) = store {
        for dir in manifests.into_values().flatten() {
            cx.renew::<crate::engine::inputs::FileDigest>(&store.join(dir).join("Cargo.toml"))
                .await?;
        }
    }
    Ok(sources)
}

/// The sources of the locks of a root, as a plan reads each lock (`resolve::Replayed`).
#[derive(Debug, Default)]
pub(crate) struct Locked {
    /// The tree of each registry package, once for each registry that serves it. Two registries that serve one archive
    /// share its tree, and each vendors it.
    pub(crate) trees: Vec<Tree>,
    /// Each Git revision once, with the package directory when the lock specifies it.
    pub(crate) revisions: Vec<(Option<String>, String, Revision)>,
}

pub(crate) async fn locked(cx: &mut Cx<'_>, root: &Root, outline: &project::Outline) -> Result<Locked, Failure> {
    let mut locked = Locked::default();
    for domain in 0..outline.domains.len() {
        let lock = cx.get::<resolve::Replayed>(&(root.clone(), domain)).await?;
        locked.extend(&lock)?;
    }
    Ok(locked)
}

impl Locked {
    /// Adds the registry trees and Git revisions in `lock` that earlier locks did not name.
    pub(crate) fn extend(&mut self, lock: &crate::format::lock::Lock) -> Result<(), Failure> {
        for package in lock
            .packages
            .iter()
            .chain(lock.tools.iter().flat_map(|tool| &tool.packages))
        {
            let invalid = |field: &str| {
                vec![Diagnostic::error(
                    "SR6007",
                    format!("`{}` has no valid {field}", package.identity),
                )]
            };
            match (resolve::identity_of(&package.identity), package.checksum) {
                (Some((name, _, Source::Registry(registry))), Some(checksum)) => {
                    let dir = crate::store::source_dir(&name, &package.version, &checksum);
                    if self
                        .trees
                        .iter()
                        .any(|tree| tree.dir == dir && *tree.registry == *registry)
                    {
                        continue;
                    }
                    self.trees.push(Tree {
                        registry: registry.to_string(),
                        dir,
                        name,
                        version: package.version.clone(),
                        checksum,
                    });
                }
                (Some((_, _, Source::Git { url, .. })), _) => {
                    let revision = package.revision.as_deref().ok_or_else(|| invalid("`revision`"))?;
                    let parsed = Revision::parse(revision).ok_or_else(|| invalid("`revision`"))?;
                    if self.revisions.iter().any(|(.., other)| *other == parsed) {
                        continue;
                    }
                    let tree = crate::store::git_dir(revision);
                    let dir = match &package.dir {
                        Some(dir) => format!("{tree}/{dir}"),
                        None => tree,
                    };
                    self.revisions.push((Some(dir), url, parsed));
                }
                (Some((_, _, Source::Registry(_))), None) => return Err(invalid("`sha256`")),
                (None, _) => return Err(invalid("source identity")),
                _ => {}
            }
        }
        Ok(())
    }
}

/// Counts installed components of `root`'s build toolchain for host builds, and for the declared targets, standard
/// libraries, and components in `outline`, and those of each compiler that a lock domain or a `[target]` entry names.
/// Each compiler also takes the target of each domain that it builds. Gives zero for a toolchain that subrosa does not
/// install.
async fn components(cx: &mut Cx<'_>, root: &Root, outline: &project::Outline) -> Result<usize, Failure> {
    let settings = outline.settings.toolchain.as_ref();
    let mut targets: Vec<&str> = (settings.into_iter().flat_map(|settings| &settings.targets))
        .chain(&outline.settings.default_target)
        .map(String::as_str)
        .collect();
    let declared = targets.len();
    let own = |context: usize| outline.domains[context % outline.domains.len()].target.as_deref();
    let contexts = outline.contexts();
    let shared = contexts.iter().filter(|&&context| outline.named(context).0.is_none());
    targets.extend(shared.filter_map(|&context| own(context)));
    let selection = cx.get::<Selected>(root).await?;
    let toolchain = project::toolchain(cx, root).await?;
    let mut count = toolchain::acquire(cx, (&selection, &toolchain), settings, &targets).await?;
    for context in contexts {
        if let Some(selection) = &*cx.get::<project::NamedCompiler>(&(root.clone(), context)).await? {
            let toolchain = cx.get::<toolchain::Find>(selection).await?;
            targets.truncate(declared);
            targets.extend(own(context));
            // The archive of a custom toolchain holds each library that it has.
            let targets = if selection.custom.is_some() { &[][..] } else { &targets };
            count += toolchain::acquire(cx, (selection, &toolchain), None, targets).await?;
        }
    }
    Ok(count)
}
