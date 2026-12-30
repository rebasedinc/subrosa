//! Final artifacts: the files of a build that the user gets in `target/`. Each one is a store file with no new blocks
//! where the volume allows, else a copy.

use std::{
    env,
    ffi::{OsStr, OsString},
    io,
    path::{Path, PathBuf},
};

use super::{Built, executor, runner, target_dir};
use crate::{
    diagnostic::Diagnostic,
    digest::B3,
    engine::{
        Cx, Failure, Query,
        inputs::{Digest, Written},
    },
    format::state::persist,
    model::{
        Id,
        hash::{FastMap, FastSet},
    },
    plan::{Lowered, Plan, Request, Role, Unit, Units},
    project::{self, CrateKind, Root},
    store::Store,
    sys::{
        self,
        fs::{Holder, Stat},
    },
    toolchain::{Mode, lower},
};

/// The final files of a build, each placed from the store unless `target/` holds it already. It reads `Built` first,
/// so after a build that ran, the check of its inputs stops there and reads no final file before its write.
#[derive(Debug)]
pub struct Materialized;

/// The final files that one crate places: its main file first, unless another crate places it, then each file that its
/// link wrote beside it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Placed {
    /// The crate, by its name as declared.
    pub krate: String,
    /// What the crate builds.
    pub kind: CrateKind,
    /// The triple of its role.
    pub triple: String,
    /// The profile that names the directory of its files.
    pub(crate) profile: String,
    pub(crate) package: String,
    /// Its files.
    pub files: Vec<Final>,
    /// Each final file that another crate placed in the place of a file of this crate: its path, and the index of that
    /// crate in the value. The store keeps the file of this crate.
    shared: Vec<(PathBuf, usize)>,
}

/// One final file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Final {
    /// Its path in `target/`.
    pub path: PathBuf,
    /// Its file in the store, relative to the store.
    source: String,
    /// The run that made that file ([`Placement::made`]).
    made: Option<Stat>,
    /// The value of `Written` once subrosa wrote it.
    pub(crate) written: Option<B3>,
}

/// Files may share their sealed storage. A packed debug bundle publishes one complete directory.
#[derive(Clone, Copy)]
enum Placement {
    File(Option<(Stat, Holder)>),
    /// With the stat of its program at the seal.
    Directory(Option<Stat>),
}

impl Placement {
    /// The stat at the seal, which shows the run that made the file. An action that runs again after a sweep writes its
    /// files at the same paths of the store. Its program names other files of debug information than the program before.
    fn made(self) -> Option<Stat> {
        match self {
            Self::File(held) => held.map(|(sealed, _)| sealed),
            Self::Directory(made) => made,
        }
    }

    async fn written(self, cx: &mut Cx<'_>, path: &PathBuf, refresh: bool) -> Result<Option<B3>, Failure> {
        let value = match (self, refresh) {
            (Self::Directory(_), true) => cx.renew::<Written<true>>(path).await?,
            (Self::Directory(_), false) => cx.get::<Written<true>>(path).await?,
            (Self::File(_), true) => cx.renew::<Written>(path).await?,
            (Self::File(_), false) => cx.get::<Written>(path).await?,
        };
        Ok(*value)
    }
}

impl Query for Materialized {
    const NAME: &'static str = "Materialized";
    // The final files of a build hold paths of their outputs (debug maps), so its outputs stay roots.
    const KEPT: bool = true;
    type Key = (Root, Request, (Mode, PathBuf));
    type Value = Vec<Placed>;

    async fn compute(cx: &mut Cx<'_>, key: &Self::Key) -> Result<Vec<Placed>, Failure> {
        let (root, request, (mode, store)) = key;
        let outcome = cx.get::<Built>(key).await?;
        let units = cx.get::<Plan>(&Plan::key(root, request, *mode)).await?;
        if request.tool.is_some() {
            let Some(unit) = units.roots.first().map(|unit| unit.index()) else {
                return Ok(Vec::new());
            };
            let u = &units.units[unit];
            let (name, (file, digest)) = outcome.actions[unit]
                .as_ref()
                .and_then(|done| Some((&done.dir, done.artifacts.first()?)))
                .ok_or_else(|| vec![Diagnostic::error("SR4006", "the selected tool produced no executable")])?;
            let source = format!("{name}/{file}");
            let path = store.join(&source);
            if !verified_tool(cx, &path, *digest).await? {
                return Err(vec![Diagnostic::error(
                    "SR7007",
                    format!("the store lacks tool executable `{}`", path.display()),
                )]);
            }
            let names = cx.names().read();
            return Ok(vec![Placed {
                krate: names.text(u.krate).to_owned(),
                kind: u.kind,
                triple: names.text(u.triple).to_owned(),
                profile: names.text(units.profile).to_owned(),
                package: names.text(u.package).to_owned(),
                shared: Vec::new(),
                files: vec![Final {
                    path,
                    source,
                    made: None,
                    written: Some(*digest),
                }],
            }]);
        }
        let real = project::real(cx, root).await?;
        let previous = cx.previous::<Self>().await;
        let kept: FastMap<&PathBuf, &Final> = (previous.iter())
            .flat_map(|placed| placed.iter().flat_map(|placed| &placed.files))
            .map(|file| (&file.path, file))
            .collect();
        let store = Store::new(store.clone());
        // A custom musl linker can deliberately select a dynamic runtime.
        let deployment = request.target.as_deref().filter(|name| {
            !name.ends_with("-linux-musl") || {
                let names = cx.names().read();
                units.codegen.iter().any(|code| {
                    code.flags(&names)
                        .any(|flag| flag == crate::toolchain::portable::SELF_CONTAINED)
                })
            }
        });
        let outline = cx.get::<project::Load>(root).await?;
        let toolchain = request.toolchain(cx, root).await?;
        let requested = request.triple()?.unwrap_or(&toolchain.host);
        let mut crates = Vec::new();
        let scratch;
        {
            let names = cx.names().read();
            let profile = names.text(units.profile);
            // Cargo creates the scratch directory of a test or a bench crate (`CARGO_TARGET_TMPDIR`) when it builds one,
            // so a test binary that runs outside `sr test` finds it.
            let tested = (units.roots.iter())
                .any(|root| matches!(units.units[root.index()].kind, CrateKind::Test | CrateKind::Bench));
            let out = root.out_of(&real);
            scratch = tested.then(|| self::scratch(&target_dir(&out, request.target.as_deref(), profile)));
            for unit in shown(&units, request.tests) {
                let (u, Some(done)) = (&units.units[unit], &outcome.actions[unit]) else {
                    continue;
                };
                if done.artifacts.is_empty() {
                    continue;
                }
                // A lock domain or a `[target]` entry can name the target and the profile of its crates.
                let target = match names.text(u.triple) {
                    _ if u.role == Role::Host => None,
                    triple if triple == requested => request.target.as_deref(),
                    triple => Some(triple),
                };
                let profile = outline.named(u.compiler).1.map_or(profile, String::as_str);
                let mut dir = target_dir(&out, target, profile);
                if u.kind == CrateKind::Example {
                    dir.push("examples");
                }
                // subrosa reads again a library, a proc macro, and a test binary, so the link of each one is read-only.
                // Only the user reads the file of another link, which takes a writable link.
                let holder = match matches!(u.kind, CrateKind::Lib | CrateKind::ProcMacro) || u.test_binary() {
                    true => Holder::Subrosa,
                    false => Holder::User,
                };
                let mut files = Vec::new();
                for (main, _) in &done.artifacts {
                    if u.kind == CrateKind::Lib && main.ends_with(".rmeta") {
                        continue;
                    }
                    for (name, primary) in beside(main) {
                        let path = dir.join(lower::final_name(&names, u, &name, primary));
                        let held = held(done, &name, holder);
                        files.push((path, format!("{}/{name}", done.dir), primary, Placement::File(held)));
                    }
                    if lower::linked(u) {
                        let binary = dir.join(lower::final_name(&names, u, main, true));
                        files.push((
                            binary.with_added_extension("dSYM"),
                            format!("{}/{main}.dSYM", done.dir),
                            false,
                            Placement::Directory(held(done, main, holder).map(|(sealed, _)| sealed)),
                        ));
                    }
                }
                let placed = Placed {
                    krate: names.text(u.krate).to_owned(),
                    kind: u.kind,
                    triple: names.text(u.triple).to_owned(),
                    profile: profile.to_owned(),
                    package: names.text(u.package).to_owned(),
                    files: Vec::new(),
                    shared: Vec::new(),
                };
                crates.push((placed, files));
            }
        }
        let mut products = Vec::new();
        if units
            .generators
            .iter()
            .any(|(_, _, task)| task.outputs.iter().any(|file| file.starts_with("target/")))
        {
            let lowering = cx.get::<Lowered>(&(root.clone(), request.clone(), *mode)).await?;
            let out = root.out_of(&real);
            let names = cx.names().read();
            for (run, (_, package, task)) in units.generators.iter().enumerate() {
                // A dependency can supply private Rust without publishing its other products.
                if package.is_some_and(|name| !units.roots.iter().any(|id| units.units[id.index()].package == name)) {
                    continue;
                }
                let action = units.units.len() + run;
                let Some(done) = &outcome.actions[action] else {
                    continue;
                };
                let mut dir = store.path(&done.dir);
                lowering.out_dir(&units, &names, u32::try_from(action).unwrap_or(u32::MAX), |parts| {
                    dir.push(parts.concat().trim_start_matches('/'));
                });
                for file in &task.outputs {
                    let Some(name) = file.strip_prefix("target/") else {
                        continue;
                    };
                    let path = out.join(name);
                    let fold = sys::fs::folded(&path);
                    let conflicts = |other: &Path| {
                        let bytes = sys::fs::folded(other);
                        bytes == fold || path.starts_with(other) || other.starts_with(&path)
                    };
                    if crates
                        .iter()
                        .flat_map(|(_, files)| files)
                        .any(|(other, ..)| conflicts(other))
                    {
                        return Err(vec![Diagnostic::error(
                            "SR1003",
                            format!("task `{}` conflicts with a build output at `{file}`", task.name),
                        )]);
                    }
                    products.push(Product {
                        path,
                        source: dir.join(file),
                        owner: B3::of(
                            format!("{}\0{}", package.map_or("", |name| names.text(name)), task.name).as_bytes(),
                        ),
                    });
                }
            }
        }
        if let Some(scratch) = scratch {
            let made = scratch.clone();
            (cx.runtime().blocking(0, move || std::fs::create_dir_all(made)).await)
                .map_err(|error| vec![unwritten(&scratch, &error)])?;
        }
        // One crate places each final file that two crates give: the first in this order.
        // The sort is stable, so the plan orders two crates of one kind and one package.
        let mut order: Vec<usize> = (0..crates.len()).collect();
        order.sort_by_key(|&at| (rank(crates[at].0.kind), crates[at].0.package.as_str()));
        // A slot for each file of each crate, so the files of a crate keep their order, and each file by its crate and
        // its slot, in the order above.
        let mut slots: Vec<Vec<Option<Final>>> = (crates.iter()).map(|(_, files)| vec![None; files.len()]).collect();
        let mut pending = Vec::new();
        for at in order {
            let files = std::mem::take(&mut crates[at].1).into_iter().enumerate();
            pending.extend(files.map(|(slot, (path, source, main, held))| (at, slot, path, source, (main, held))));
        }
        // The crate of each placed path, and the first placed path of each fold (`sys::fs::folded`).
        let mut owners: FastMap<PathBuf, usize> = FastMap::default();
        let mut firsts: FastMap<Vec<u8>, PathBuf> = FastMap::default();
        let mut untagged = Some(root.out_of(&real));
        // On a volume that ignores case, two paths of one fold name one file, so two copies of them at once would
        // share one temporary file. Each round thus copies at most one new path of each fold. A later path of a fold
        // names the file of the first path, or on a volume that keeps case, a file of its own, as under Cargo.
        while !pending.is_empty() {
            let (mut copies, mut later, mut copying) = (Vec::new(), Vec::new(), FastSet::default());
            for (at, slot, path, source, (main, held)) in pending {
                let fold = sys::fs::folded(&path);
                // The placed file that this file would replace: by its path, or by the first path of its fold.
                let mut owner = owners.get(&path).map(|&owner| (path.clone(), owner));
                if owner.is_none() && copying.contains(&fold) {
                    later.push((at, slot, path, source, (main, held)));
                    continue;
                }
                if owner.is_none()
                    && let Some(first) = firsts.get(&fold)
                {
                    let (one, two) = (first.clone(), path.clone());
                    if cx.runtime().blocking(0, move || sys::fs::same(&one, &two)).await {
                        owner = Some((first.clone(), owners[first]));
                    }
                }
                if owner.is_none()
                    && let Some(old) = (kept.get(&path)).filter(|old| old.source == source && old.made == held.made())
                    && held.written(cx, &path, false).await? == old.written
                {
                    owners.insert(path.clone(), at);
                    firsts.entry(fold).or_insert(path);
                    slots[at][slot] = Some((*old).clone());
                    continue;
                }
                if !main {
                    match cx.runtime().metadata(store.path(&source)).await.1 {
                        Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                        Err(error) => return Err(vec![unwritten(&path, &error)]),
                        Ok(entry)
                            if matches!(held, Placement::Directory(_)) && entry.kind != sys::fs::EntryKind::Dir =>
                        {
                            return Err(vec![unwritten(
                                &path,
                                &io::Error::other("the debug bundle is not a directory"),
                            )]);
                        }
                        Ok(_) => {}
                    }
                }
                if let Some(owner) = owner {
                    crates[at].0.shared.push(owner);
                    continue;
                }
                if main
                    && matches!(
                        crates[at].0.kind,
                        CrateKind::Bin | CrateKind::Test | CrateKind::Example | CrateKind::Bench
                    )
                    && let Some(name) = deployment
                {
                    crate::toolchain::portable::verify(cx.runtime(), name, store.path(&source)).await?;
                }
                owners.insert(path.clone(), at);
                firsts.entry(fold.clone()).or_insert_with(|| path.clone());
                copying.insert(fold);
                copies.push((at, slot, path, source, held));
            }
            // The first copy can make the output directory, which is a write of the build. It puts the cache
            // directory tag there.
            if !copies.is_empty() {
                cx.wrote(&root.out_of(&real))?;
                cx.wrote(&root.out())?;
            }
            // A copy moves each byte of its file, so it never runs on the root. The copies of a round run at once on
            // the file workers.
            let jobs = (copies.iter()).map(|(.., path, source, held)| {
                let (from, to, target, store) = (source.clone(), path.clone(), untagged.take(), store.clone());
                let held = *held;
                cx.runtime().blocking(usize::MAX, move || {
                    let placed = match held {
                        Placement::File(Some(held)) => store.share(&from, &to, held)?,
                        Placement::File(None) => store.materialize(&from, &to).map(|()| true)?,
                        Placement::Directory(_) => store.materialize_directory(&from, &to).map(|()| true)?,
                    };
                    target.map_or(Ok(()), |target| sys::fs::tag(&target))?;
                    Ok(placed)
                })
            });
            let copied = crate::sys::rt::all(jobs.collect()).await;
            for ((at, slot, path, source, placement), copied) in copies.into_iter().zip(copied) {
                if !copied.map_err(|error: io::Error| vec![unwritten(&path, &error)])? {
                    return Err(vec![changed(&path)]);
                }
                // The check above, or the verification of this query, read the stat of the file that the copy
                // replaced. The next build compares with the stat of the copy.
                let written = placement.written(cx, &path, true).await?;
                let made = placement.made();
                slots[at][slot] = Some(Final {
                    path,
                    source,
                    made,
                    written,
                });
            }
            pending = later;
        }
        if !products.is_empty() {
            cx.wrote(&root.out())?;
            let out = root.out_of(&real);
            cx.wrote(&out)?;
            let receipts = store
                .root()
                .join("state")
                .join(crate::store::workspace(&real))
                .join("products");
            publish(cx, out, receipts, products).await?;
        }
        let placed = (crates.into_iter().zip(slots))
            .map(|((mut each, _), slots)| {
                each.files = slots.into_iter().flatten().collect();
                each
            })
            .collect();
        Ok(placed)
    }
}

struct Product {
    path: PathBuf,
    source: PathBuf,
    owner: B3,
}

/// The receipt holds two 32-byte digests, first the package and task, then the published bytes.
/// Only the same owner can replace a file. Even equal bytes without a receipt can belong to the user.
fn receipt(product: &Product, dir: &Path, bytes: &[u8]) -> io::Result<(Option<B3>, sys::fs::Edit)> {
    let key = B3::of(product.path.as_os_str().as_encoded_bytes());
    let path = dir.join(key.hex().digits(64));
    let invalid = || io::Error::new(io::ErrorKind::AlreadyExists, "invalid output receipt");
    let previous = match std::fs::symlink_metadata(&path) {
        Ok(meta) if meta.is_file() => {
            let raw = crate::store::read_document(&path, 64, invalid)?;
            Some(<[u8; 64]>::try_from(raw).map_err(|_| invalid())?)
        }
        Ok(_) => return Err(invalid()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    let base = match std::fs::symlink_metadata(&product.path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
        Ok(meta) if meta.is_file() => {
            let raw = previous.as_ref().ok_or_else(invalid)?;
            let content = raw.strip_prefix(product.owner.as_bytes()).ok_or_else(invalid)?;
            Some(B3::from_bytes(content.try_into().map_err(|_| invalid())?))
        }
        Ok(_) => return Err(invalid()),
    };
    let mut record = product.owner.as_bytes().to_vec();
    record.extend_from_slice(B3::of(bytes).as_bytes());
    Ok((
        base,
        sys::fs::Edit {
            path,
            base: previous.as_ref().map(|raw| B3::of(raw)),
            bytes: Some(record),
        },
    ))
}

/// A peer can finish before its graph reaches disk. Check the receipts and publish both files under one workspace lock.
async fn publish(cx: &mut Cx<'_>, out: PathBuf, receipts: PathBuf, products: Vec<Product>) -> Result<(), Failure> {
    let refused = |path: &Path, error: &io::Error| {
        if error.kind() == io::ErrorKind::AlreadyExists {
            return vec![
                Diagnostic::error(
                    "SR5013",
                    format!("cannot replace `{}` with a task output", path.display()),
                )
                .help("move the existing file or choose a different output path"),
            ];
        }
        vec![unwritten(path, error)]
    };
    let paths = cx
        .runtime()
        .blocking(0, move || {
            let mut remaining = crate::format::MAX_BYTES;
            let mut ready = Vec::with_capacity(products.len());
            for product in products {
                let bytes = crate::store::read_document(&product.source, remaining, || {
                    io::Error::other("invalid or oversized task output")
                })
                .map_err(|error| refused(&product.path, &error))?;
                remaining -= bytes.len();
                ready.push((product, bytes));
            }
            let _guard = sys::fs::workspace_lock(&receipts, sys::fs::wait_workspace)
                .map_err(|error| vec![unwritten(&receipts, &error)])?;
            let mut changes = Vec::with_capacity(2 * ready.len());
            for (product, bytes) in ready {
                let parent = out.parent().unwrap_or(&out);
                sys::fs::confined(parent, parent, &product.path).map_err(|error| refused(&product.path, &error))?;
                let (base, record) =
                    receipt(&product, &receipts, &bytes).map_err(|error| refused(&product.path, &error))?;
                changes.push(sys::fs::Edit {
                    path: product.path,
                    base,
                    bytes: Some(bytes),
                });
                changes.push(record);
            }
            for change in &changes {
                let parent = change.path.parent().unwrap_or(&out);
                std::fs::create_dir_all(parent).map_err(|error| vec![unwritten(parent, &error)])?;
            }
            sys::fs::tag(&out).map_err(|error| vec![unwritten(&out, &error)])?;
            sys::fs::apply(&changes, None).map_err(|(at, error)| refused(&changes[at].path, &error))?;
            Ok::<_, Failure>(changes.into_iter().map(|edit| edit.path).collect::<Vec<_>>())
        })
        .await?;
    for path in paths {
        cx.renew::<Written>(&path).await?;
    }
    Ok(())
}

/// Checks the stored bytes before repair or execution. A missing file can be acquired again.
pub(super) async fn verified_tool(cx: &mut Cx<'_>, path: &PathBuf, expected: B3) -> Result<bool, Failure> {
    match *cx.get::<Digest>(path).await? {
        None => Ok(false),
        Some(actual) if actual == expected => Ok(true),
        Some(_) => Err(vec![Diagnostic::error(
            "SR5081",
            format!("the stored tool executable `{}` fails its digest check", path.display()),
        )]),
    }
}

impl Materialized {
    /// SR5053 for each final file that two crates give. It names the crate
    /// that placed the file, and the crate whose file stays in the store.
    pub(crate) fn warnings(placed: &[Placed]) -> Vec<Diagnostic> {
        let named = |each: &Placed| {
            format!(
                "crate `{}` ({}) of package `{}`",
                each.krate,
                each.kind.as_str(),
                each.package
            )
        };
        let mut warnings = Vec::new();
        for kept in placed {
            for (path, owner) in &kept.shared {
                let warning =
                    Diagnostic::warning("SR5053", format!("two crates give the final file `{}`", path.display()))
                        .note(format!("{} places it", named(&placed[*owner])))
                        .note(format!("{} keeps its file in the store", named(kept)))
                        .help("give the crates names that differ in more than case, or build them in two runs");
                warnings.push(warning);
            }
        }
        warnings
    }
}

/// The order in which crates of one final file take it: a binary, an
/// example, a fuzz crate, a `cdylib`, then a `staticlib`. A user runs and debugs the binary, and it finds its PDB by
/// its file name.
fn rank(kind: CrateKind) -> u8 {
    match kind {
        CrateKind::Bin => 0,
        CrateKind::Example => 1,
        CrateKind::Fuzz => 2,
        CrateKind::Cdylib => 3,
        _ => 4,
    }
}

/// The archive of a package in `target/package/`: a copy of its blob, by a clone where the
/// volume clones and one rename. It writes only when its blob or the `Written` stat of its file changed, so a warm
/// `sr package` writes nothing. The key is the file and the blob.
#[derive(Debug)]
pub(crate) struct Packed;

impl Query for Packed {
    const NAME: &'static str = "Packed";
    type Key = (PathBuf, PathBuf);
    type Value = Option<B3>;

    async fn compute(cx: &mut Cx<'_>, (path, blob): &Self::Key) -> Result<Option<B3>, Failure> {
        let (from, to) = (blob.clone(), path.clone());
        // `target/package/<file>`: the first write puts the cache directory tag in `target/`.
        let target = path.parent().and_then(Path::parent).map(Path::to_path_buf);
        // The write can make `target/` in the root, which is a write of the run.
        if let Some(target) = &target {
            cx.wrote(target)?;
        }
        cx.runtime()
            .blocking(usize::MAX, move || {
                sys::fs::materialize(&from, &to, None)?;
                target.map_or(Ok(()), |target| sys::fs::tag(&target))
            })
            .await
            .map_err(|error| vec![unwritten(path, &error)])?;
        Ok(*cx.renew::<Written>(path).await?)
    }
}

/// What `sr run` runs: the binary that the request names, once `Materialized` placed it.
/// `None` when the plan has no root: its package does not enable each feature that its `requires` names.
#[derive(Debug)]
pub struct Program;

/// A program to run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Run {
    /// Its final file.
    pub path: PathBuf,
    /// Each variable that it takes beside those of subrosa.
    pub env: Vec<(OsString, OsString)>,
    /// The directories of dynamic libraries that come before those of the user.
    pub libraries: Vec<PathBuf>,
    /// The tools of the toolchain, which `search` puts into `PATH`, on a host that holds the toolchain.
    pub tools: Option<PathBuf>,
    /// The runner of its target: its program, absolute or a name that a start finds in `PATH`, and its arguments, which
    /// come before the program to run.
    pub runner: Option<(PathBuf, Vec<String>)>,
}

impl Query for Program {
    const NAME: &'static str = "Program";
    type Key = (Root, Request, (Mode, PathBuf));
    type Value = Option<Run>;

    async fn compute(cx: &mut Cx<'_>, key: &Self::Key) -> Result<Option<Run>, Failure> {
        let (root, request, (mode, store)) = key;
        let outcome = cx.get::<Built>(key).await?;
        let placed = cx.get::<Materialized>(key).await?;
        let units = cx.get::<Plan>(&Plan::key(root, request, *mode)).await?;
        let (Some(file), Some(unit)) = (
            placed.first().and_then(|placed| placed.files.first()),
            units.roots.first().map(|root| root.index()),
        ) else {
            return Ok(None);
        };
        let lowering = cx.get::<Lowered>(&(root.clone(), request.clone(), *mode)).await?;
        let mut exec = executor(cx, (root, request, store), (&units, &lowering)).await?;
        exec.done.clone_from(&outcome.actions);
        let (env, libraries) = exec.program(unit, None);
        let triple = units.units[unit].triple;
        let runner = (exec.runners.iter())
            .find(|runner| request.tool.is_none() && runner.triple == triple)
            .map(|runner| (runner::program(&root.dir, &runner.program), runner.args.clone()));
        Ok(Some(Run {
            path: file.path.clone(),
            env,
            libraries,
            tools: Some(exec.compiler(unit).tools()),
            runner,
        }))
    }
}

impl Run {
    /// Each variable of the program after those of the user, which `user` reads: its own, `PATH` with the tools
    /// of the toolchain (`search`), and the search variable of dynamic libraries. Windows also searches `PATH` for
    /// dynamic libraries, so there the directories of the program come first.
    #[must_use]
    pub fn vars(&self, user: impl Fn(&str) -> Option<OsString>) -> Vec<(OsString, OsString)> {
        let mut vars = self.env.clone();
        let path = (self.tools.clone()).map(|tools| search(tools, &user("PATH").unwrap_or_default()));
        vars.extend(path.clone().map(|path| ("PATH".into(), path)));
        let user = |name: &str| path.clone().filter(|_| name == "PATH").or_else(|| user(name));
        let (name, libraries) = libraries(self.libraries.clone(), user);
        if let Ok(libraries) = env::join_paths(libraries) {
            vars.push((name.into(), libraries));
        }
        vars
    }
}

/// `path`, the `PATH` of the user, with the directory `tools` of the toolchain. The tools come first, so a program runs
/// them and not a `rustc` of the user. They come last when that `rustc` is a proxy of rustup, the same file as the
/// `rustup` beside it. A proxy runs the toolchain that `RUSTUP_TOOLCHAIN` names, and it runs another one by name, as
/// `cargo +nightly` asks. Oracle: the order that rustup gives to Cargo (`Toolchain::set_ldpath`).
pub(super) fn search(tools: PathBuf, path: &OsStr) -> OsString {
    let program = |dir: &Path, name: &str| dir.join(format!("{name}{}", env::consts::EXE_SUFFIX));
    let mut dirs: Vec<PathBuf> = env::split_paths(path).collect();
    let user = dirs.iter().find(|dir| program(dir, "rustc").is_file());
    let proxy = user.is_some_and(|dir| sys::fs::same(&program(dir, "rustc"), &program(dir, "rustup")));
    dirs.insert(if proxy { dirs.len() } else { 0 }, tools);
    env::join_paths(dirs).unwrap_or_else(|_| path.to_owned())
}

/// The scratch directory of the tests of the output directory `target` of a profile: `tmp` beside each profile, as
/// Cargo names it (`Layout::tmp`, `target/tmp` or `target/<triple>/tmp`).
pub(super) fn scratch(target: &Path) -> PathBuf {
    target.parent().unwrap_or(target).join("tmp")
}

/// The search variable of dynamic libraries of the host and its value. Prepends `own` unless the value of the user,
/// which `user` reads, already starts with it. Oracle: Cargo's `fill_env`. On macOS with no value, the defaults of the
/// dynamic linker follow, because a set value replaces them.
#[must_use]
pub fn libraries(own: Vec<PathBuf>, user: impl Fn(&str) -> Option<OsString>) -> (&'static str, Vec<PathBuf>) {
    let name = match () {
        () if cfg!(windows) => "PATH",
        () if cfg!(target_os = "macos") => "DYLD_FALLBACK_LIBRARY_PATH",
        () => "LD_LIBRARY_PATH",
    };
    let set: Vec<PathBuf> = user(name)
        .map(|value| env::split_paths(&value).collect())
        .unwrap_or_default();
    if set.starts_with(&own) {
        return (name, set);
    }
    let mut paths = own;
    if cfg!(target_os = "macos") && set.is_empty() {
        paths.extend(user("HOME").map(|home| PathBuf::from(home).join("lib")));
        paths.extend(["/usr/local/lib", "/usr/lib"].map(PathBuf::from));
    }
    paths.extend(set);
    (name, paths)
}

/// The public products that the request selects and the binaries that tests or benches run, in plan order.
/// A library with explicit output types publishes those products. A test request runs fuzz targets from `deps/` and only checks that examples link.
fn shown(units: &Units, tests: bool) -> Vec<usize> {
    let roots = (units.roots.iter().map(|root| root.index())).filter(|&unit| {
        let u = &units.units[unit];
        let consumed = match u.kind {
            // Test fixtures have private paths in `deps/`. A package binary can have the same public name.
            CrateKind::Bin => !tests,
            CrateKind::Cdylib | CrateKind::Staticlib => true,
            CrateKind::Lib => !tests && !u.crate_types.0.is_empty(),
            CrateKind::Example | CrateKind::Fuzz | CrateKind::ProcMacro => !tests,
            _ => false,
        };
        !u.harness && consumed
    });
    let run = (units.units.iter().flat_map(Unit::exes)).map(Id::index);
    let mut shown: Vec<usize> = roots.chain(run).collect();
    shown.sort_unstable();
    shown.dedup();
    shown
}

/// The name of the PDB that an MSVC link writes beside its file `main`, which the binary holds.
pub(super) fn pdb(main: &str) -> String {
    let stem = main.split_once('.').map_or(main, |(stem, _)| stem);
    format!("{stem}.pdb")
}

/// Returns the linked artifact and its optional files. MSVC can produce a PDB and an import library.
/// A packed ELF link can produce a DWARF package. The boolean identifies the primary artifact.
pub(super) fn beside(main: &str) -> [(String, bool); 4] {
    [
        (main.to_owned(), true),
        (pdb(main), false),
        (format!("{main}.lib"), false),
        (format!("{main}.dwp"), false),
    ]
}

/// How a path in `target/` shares the file `name` of the output directory of `done` for `holder` ([`Store::share`]):
/// with its stat at the seal, when its record holds one.
pub(super) fn held(done: &super::Done, name: &str, holder: Holder) -> Option<(Stat, Holder)> {
    let sealed = done.shared.iter().find(|(shared, _)| shared == name)?.1;
    Some((sealed, holder))
}

/// SR5073: a write through the hard link `path` changed its file in the store.
pub(super) fn changed(path: &std::path::Path) -> Diagnostic {
    Diagnostic::error(
        "SR5073",
        format!("`{}` changed through its link to the store", path.display()),
    )
    .note("the store dropped the file, so the next build makes it again")
}

/// SR5013: the final file at `path` cannot be written.
fn unwritten(path: &std::path::Path, error: &io::Error) -> Diagnostic {
    super::bundle::unwritten(path, error).note("the store keeps the file, and the next build writes it again")
}

persist!(Placed {
    krate,
    kind,
    triple,
    profile,
    package,
    files,
    shared
});

persist!(Run {
    path,
    env,
    libraries,
    tools,
    runner
});

persist!(Final {
    path,
    source,
    made,
    written
});

pub(crate) const UNIVERSAL: &str = "universal2-apple-darwin";
pub(crate) const SLICES: [&str; 2] = ["x86_64-apple-darwin", "aarch64-apple-darwin"];

/// Only combine matching final products. Keep each thin binary and its own deployment load commands intact.
pub(crate) fn universal(slices: Vec<Vec<Placed>>) -> io::Result<Vec<(Placed, PathBuf)>> {
    let [intel, arm]: [_; 2] = slices.try_into().map_err(|_| io::ErrorKind::InvalidInput)?;
    let mut combined = Vec::new();
    for mut item in intel {
        if !matches!(item.kind, CrateKind::Bin | CrateKind::Example | CrateKind::Cdylib) {
            continue;
        }
        let other = arm
            .iter()
            .find(|p| p.package == item.package && p.kind == item.kind && p.krate == item.krate)
            .ok_or_else(|| io::Error::other("the Mac builds have different products"))?;
        let path = |p: &Placed| {
            p.files
                .first()
                .map(|f| f.path.clone())
                .ok_or(io::ErrorKind::InvalidData)
        };
        let files = [path(&item)?, path(other)?];
        let base = files[0]
            .ancestors()
            .find(|part| part.file_name().is_some_and(|name| name == SLICES[0]))
            .ok_or(io::ErrorKind::InvalidData)?;
        let relative = files[0].strip_prefix(base).map_err(io::Error::other)?;
        if files[1] != base.with_file_name(SLICES[1]).join(relative) {
            return Err(io::Error::other("the Mac builds have different output paths"));
        }
        let target = base.with_file_name(UNIVERSAL).join(relative);
        std::fs::create_dir_all(target.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
        let next = sys::fs::unique(&target);
        let output = std::fs::File::options()
            .create_new(true)
            .read(true)
            .write(true)
            .open(&next)?;
        if let Err(error) = write_mach(output, &files).and_then(|()| sys::fs::rename_over(&next, &target)) {
            // Preserve the publication error if the temporary file also disappeared.
            drop(std::fs::remove_file(next));
            return Err(error);
        }
        item.triple = UNIVERSAL.to_owned();
        combined.push((item, target));
    }
    if combined.is_empty() {
        return Err(io::Error::other("universal2 needs a Mac executable or dynamic library"));
    }
    Ok(combined)
}

/// The 32-bit fat header stores both offsets in big endian. Align both slices on 16 KiB pages.
fn write_mach(mut out: std::fs::File, files: &[PathBuf; 2]) -> io::Result<()> {
    use crate::format::log::elf::architectures;
    use io::{Read as _, Seek as _, SeekFrom, Write as _};
    let invalid = io::ErrorKind::InvalidData;
    out.write_all(&[0xca, 0xfe, 0xba, 0xbe, 0, 0, 0, 2])?;
    let mut end = 48u32;
    for (i, (path, arch)) in files.iter().zip(SLICES).enumerate() {
        let (mut source, meta) = sys::fs::open_regular(path)?.ok_or(invalid)?;
        if architectures(&mut source, meta.len()).map_err(|_| invalid)? != (arch, None) {
            return Err(invalid.into());
        }
        source.seek(SeekFrom::Start(4))?;
        let mut fields = [0; 8];
        source.read_exact(&mut fields)?;
        let at = end.checked_next_multiple_of(16384).ok_or(invalid)?;
        let len = u32::try_from(meta.len()).map_err(|_| invalid)?;
        end = at.checked_add(len).ok_or(invalid)?;
        out.seek(SeekFrom::Start(8 + 20 * i as u64))?;
        for field in fields.as_chunks::<4>().0 {
            out.write_all(&u32::from_le_bytes(*field).to_be_bytes())?;
        }
        for value in [at, len, 14] {
            out.write_all(&value.to_be_bytes())?;
        }
        out.seek(SeekFrom::Start(u64::from(at)))?;
        source.rewind()?;
        if io::copy(&mut source.take(meta.len()), &mut out)? != meta.len() {
            return Err(invalid.into());
        }
        out.set_permissions(meta.permissions())?;
    }
    if architectures(&mut out, u64::from(end)).map_err(|_| invalid)? != (SLICES[0], Some(SLICES[1])) {
        return Err(invalid.into());
    }
    Ok(())
}
