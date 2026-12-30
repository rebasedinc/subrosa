//! The export of a native project: the Cargo files that `sr export` writes from the native files, and one
//! line for each native item that the export leaves out, or that Cargo reads with another meaning.

use std::{borrow::Cow, collections::BTreeMap, fmt::Write as _, io, path::Path};

pub(crate) mod script;

use super::{
    HeldLock, Lookup, Members, binding, bound, entry, extern_name, lock_text, locked, manifest, members, membership,
    workspace_metadata,
};
use crate::{
    diagnostic::Diagnostic,
    digest::{B3, Domain, Encoder},
    format::{
        lock::Lock,
        semver::{Bucket, Version},
        toml,
    },
    model::{
        Interner, Names,
        hash::{FastMap, FastSet},
    },
    plan::profile::{Codegen, Packages, chain, resolve},
    project::{
        self, BUILTIN_PROFILES, CrateKind, GitRef, Lint, Outline, ProfileSettings, Settings, Source, THIRD_PARTY,
        TargetFlags, TestSettings, between,
    },
    sys::fs::{normal, slashed},
    view::read::{Bind, Dep, Package, Target, View, cargo_fuzz},
};

/// The first line of each `Cargo.toml` and of `rust-toolchain.toml` of the export.
pub(crate) const HEADER: &str =
    "# sr export writes this file from subrosa.toml. Edit subrosa.toml, then run sr export.\n";

/// One profile, by its name, with the built-in profile that it starts from, the effective settings of each class
/// (first-party, dependency, host), and the settings of each package.
pub(crate) type Resolved = (String, &'static str, [Codegen; 3], Packages);

/// What the export reads beside the view.
#[derive(Debug)]
pub(crate) struct Inputs<'i> {
    /// The names of the resolved compiler flags.
    names: &'i Interner,
    pub(crate) settings: &'i Settings,
    /// The native tasks of each manifest, by directory. The Cargo view has no task records.
    pub(crate) generators: BTreeMap<String, Vec<project::Generator>>,
    /// The root `[test]`.
    pub(crate) test: &'i TestSettings,
    /// Each built-in profile, then each custom profile ([`profiles`]).
    pub(crate) profiles: &'i [Resolved],
    /// Each lock domain, the default one first.
    pub(crate) domains: &'i [project::Domain],
    /// Whether a lock holds a solution other than `default`.
    pub(crate) solutions: bool,
    /// The locked release: that of the build toolchain of `subrosa.lock`, else that of a root `[toolchain] channel` that
    /// names a version. `None` for another channel, which gives the forms of a new Cargo. The export reads only declared
    /// inputs, so two machines give one export.
    pub(crate) release: Option<Version>,
    /// The root `Cargo.lock` that the project holds, or an empty one with no such file. The export keeps its text when
    /// it binds the packages of the export, each short git `rev` of it, and with `[toolchain] targets` each of its
    /// packages that only the lock rule of Cargo needs.
    pub(crate) held: &'i HeldLock,
    /// Each target of [`targets`] with no standard library in the dist. rustup refuses a toolchain with such a target, so
    /// `rust-toolchain.toml` leaves it out.
    pub(crate) unpublished: &'i [String],
}

impl<'i> Inputs<'i> {
    /// The inputs of the export of the project of `outline`, with its root `[test]`, the profiles `profiles` of its root
    /// settings, the held `Cargo.lock`, the unpublished targets, and the lock of each of its domains, the default domain
    /// first. It reads no toolchain.
    pub(crate) fn of<'l>(
        names: &'i Interner,
        outline: &'i Outline,
        test: &'i TestSettings,
        (profiles, held, unpublished): (&'i [Resolved], &'i HeldLock, &'i [String]),
        locks: impl IntoIterator<Item = &'l Lock>,
    ) -> Self {
        let locks: Vec<&Lock> = locks.into_iter().collect();
        let channel = (outline.settings.toolchain.as_ref()).and_then(|toolchain| toolchain.channel.as_deref());
        Self {
            names,
            settings: &outline.settings,
            generators: BTreeMap::new(),
            test,
            profiles,
            domains: &outline.domains,
            solutions: locks.iter().any(|lock| !lock.solutions.is_empty()),
            release: (locks.first().and_then(|lock| lock.build.as_ref()))
                .map(|build| build.release.clone())
                .or_else(|| crate::resolve::release(channel?)),
            held,
            unpublished,
        }
    }

    /// The lock domain of the member of `view` that a dependency names.
    fn domain(&self, view: &View, target: &Target) -> Option<&'i project::Domain> {
        let Target::Member(name) = target else {
            return None;
        };
        let member = view.members.iter().find(|member| member.name == *name)?;
        self.domains.iter().find(|domain| domain.name == member.domain)
    }

    /// Whether the locked toolchain is a nightly. Only its Cargo reads `artifact`, and only with `-Z bindeps`.
    fn nightly(&self) -> bool {
        let channel = (self.settings.toolchain.as_ref()).and_then(|toolchain| toolchain.channel.as_deref());
        match &self.release {
            Some(release) => release.pre.as_str().starts_with("nightly"),
            None => channel.is_some_and(|channel| channel.starts_with("nightly")),
        }
    }
}

/// The export of a project: each file by its path from the root, in path order, with its text, and the lines.
#[derive(Debug)]
pub(crate) struct Export {
    pub(crate) files: Vec<(String, String)>,
    pub(crate) lines: Vec<Diagnostic>,
}

/// The path of each file of the export, with `/`, in the order that the export renders them:
/// the `Cargo.toml` of each member of `dirs`, the directory of each member but the root, then the root `Cargo.toml`,
/// `Cargo.lock`, and `rust-toolchain.toml` when the root `[toolchain]` names a channel.
pub(crate) fn paths<'d>(dirs: impl IntoIterator<Item = &'d str>, settings: &Settings) -> Vec<String> {
    let channel = (settings.toolchain.as_ref()).is_some_and(|toolchain| toolchain.channel.is_some());
    let root = ["Cargo.toml", "Cargo.lock"]
        .into_iter()
        .chain(channel.then_some("rust-toolchain.toml"));
    (dirs.into_iter().map(|dir| format!("{dir}/Cargo.toml")))
        .chain(root.map(str::to_owned))
        .collect()
}

/// The lines of `bytes`: its text split at each LF, with one CR at the end of a line gone, and no
/// line after the last LF, as in `str::lines`. So CRLF endings and a last line with no ending hold the lines of LF
/// ones.
fn lines_of(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    (bytes.split_inclusive(|&byte| byte == b'\n')).map(|line| match line.strip_suffix(b"\n") {
        Some(line) => line.strip_suffix(b"\r").unwrap_or(line),
        None => line,
    })
}

/// The digest of the lines of `bytes`: two files have one digest when they hold the same lines ([`lines_of`]).
pub(crate) fn digest(bytes: &[u8]) -> B3 {
    let mut e = Encoder::new(Domain::Fingerprint);
    for line in lines_of(bytes) {
        e.bytes(line);
    }
    e.finish()
}

/// The first line where two texts differ: its number from 1, then that line of each, `None` past its last line.
pub(crate) type Change<'l> = (usize, Option<&'l [u8]>, Option<&'l [u8]>);

/// The first line where the lines of `held` and those of `text` differ, for two texts whose [`digest`] differs. Two texts
/// with the same lines ([`lines_of`]) give the line after the last.
pub(crate) fn first_change<'l>(held: &'l [u8], text: &'l str) -> Change<'l> {
    let (mut held, mut text) = (lines_of(held), lines_of(text.as_bytes()));
    let mut at = 0;
    loop {
        at += 1;
        match (held.next(), text.next()) {
            (one, other) if one != other || one.is_none() => return (at, one, other),
            _ => {}
        }
    }
}

/// Each built-in profile, then each custom profile of `settings`, with its effective settings. Each flag is a symbol of
/// `names`. Cargo has no use of the built-in `coverage` or `fuzz`, because cargo-llvm-cov and cargo-fuzz give their own
/// flags. So each comes only when a declared profile is it or inherits it.
///
/// # Errors
///
/// The names cannot take a flag.
pub(crate) fn profiles(names: &Names, settings: &Settings) -> io::Result<Vec<Resolved>> {
    let declared = &settings.profiles;
    let chains: Vec<_> = (declared.iter())
        .filter_map(|profile| chain(declared, &profile.name))
        .collect();
    let covered = chains.iter().any(|(_, covered, _)| *covered);
    let fuzzed = chains.iter().any(|(base, ..)| *base == "fuzz");
    let custom = (declared.iter())
        .map(|profile| profile.name.as_str())
        .filter(|name| !BUILTIN_PROFILES.contains(name));
    (BUILTIN_PROFILES.iter().copied())
        .filter(|name| match *name {
            "coverage" => covered,
            "fuzz" => fuzzed,
            _ => true,
        })
        .chain(custom)
        .filter_map(|name| {
            let resolved = resolve(names, &settings.profiles, name).transpose()?;
            Some(resolved.map(|(base, classes, packages)| (name.to_owned(), base, classes, packages)))
        })
        .collect()
}

/// The export of `view` with `inputs`. A line of a dependency names its entry in `manifests`, the text of each native
/// manifest by its path.
///
/// # Errors
///
/// SR3014 for each item with no Cargo form: a package with two library crates, two domains that bind two versions of
/// one compatibility line, and two entries of one dependency of a package that differ.
pub(crate) fn export(
    view: &View,
    inputs: &Inputs<'_>,
    manifests: &[(String, String)],
) -> Result<Export, Vec<Diagnostic>> {
    let built = short(built(view, inputs), inputs.held);
    Ok(Export {
        files: files_of(view, &built, inputs)?,
        lines: lines((view, &built), inputs, manifests),
    })
}

/// The view of the files of the export, which gives back the Cargo layout that the import read. The package of
/// cargo-fuzz (`cargo-fuzz = true` in `[package.metadata]`) that was the root of its own workspace is in a domain of its
/// own: it is no Cargo member, so `exclude` names its directory, and its own Cargo files and `Cargo.lock` stay. One of
/// the root workspace stays a member, with each fuzz crate as the `[[bin]]` of cargo-fuzz. Cargo builds no fuzz crate of
/// another package, so it keeps no fuzz crate and no dependency that only a fuzz crate declares, and a member of fuzz
/// crates alone is no Cargo member. An entry whose built files Cargo cannot take ([`omit`]) keeps its library alone,
/// and an entry with no `lib = true` leaves, as each second name of a package ([`renamed`]) does that is not optional. A
/// feature keeps no item of an entry that left. Cargo knows no target of a domain, so the entry of a built file names it.
/// Then each lock binds no record of such a dependency, and each record that no binding reaches goes, so Cargo writes no
/// lock again.
pub(crate) fn built<'v>(view: &'v View, inputs: &Inputs<'_>) -> Cow<'v, View> {
    let lookup = Lookup::of(view);
    let differs = |package: &'v Package| {
        package.member
            && (package.separate
                || package.deps.iter().any(|dep| dep.artifact.is_some())
                || (!cargo_fuzz(package.metadata.as_deref())
                    && package.crates.iter().any(|krate| krate.kind == "fuzz"))
                || renamed((view, &lookup), inputs, package)
                    .iter()
                    .any(|dep| !dep.optional))
    };
    if !view.packages.iter().any(differs) {
        return Cow::Borrowed(view);
    }
    let mut built = view.clone();
    let (mut apart, mut unwritten) = (Vec::new(), Vec::new());
    let declared = built.packages.iter_mut().zip(&view.packages);
    for (package, native) in declared.filter(|(package, _)| package.member) {
        let second = renamed((view, &lookup), inputs, native);
        package.deps.retain(|dep| dep.optional || !second.contains(&dep));
        package.deps.retain_mut(|dep| {
            if omit(inputs, native, dep) {
                return dep.artifact.take().is_some_and(|files| files.lib);
            }
            if let Some(files) = dep.artifact.as_mut().filter(|files| files.target.is_none()) {
                files.target = (inputs.domain(view, &dep.target)).and_then(|domain| domain.target.clone());
            }
            true
        });
        if package.separate {
            apart.push((package.dir.clone(), package.name.clone()));
            continue;
        }
        // A package of cargo-fuzz in the root workspace keeps each fuzz crate as the `[[bin]]` of cargo-fuzz.
        if cargo_fuzz(package.metadata.as_deref()) {
            continue;
        }
        let fuzz: Vec<String> = (package.crates.iter())
            .filter(|krate| krate.kind == "fuzz")
            .map(|krate| krate.name.clone())
            .collect();
        if !fuzz.is_empty() && fuzz.len() == package.crates.len() {
            apart.push((package.dir.clone(), package.name.clone()));
            unwritten.push(package.dir.clone());
        }
        package.crates.retain(|krate| krate.kind != "fuzz");
        package
            .deps
            .retain(|dep| dep.scope.as_ref().is_none_or(|scope| !fuzz.contains(scope)));
    }
    for package in built.packages.iter_mut().filter(|package| package.member) {
        let held = |name: &str| package.deps.iter().any(|dep| dep.name == name);
        for (_, items) in &mut package.features {
            items.retain(|item| project::Entry::dependency(item).is_none_or(held));
        }
    }
    for (dir, name) in &apart {
        built
            .packages
            .retain(|package| !package.member || package.name != *name);
        built.members.retain(|member| member.name != *name);
        built.members_form.retain(|entry| entry != dir);
        if !built.exclude.contains(dir) {
            built.exclude.push(dir.clone());
        }
    }
    // Cargo takes a directory with no `Cargo.toml` as a part of the package around it.
    for dir in unwritten.iter().map(Path::new) {
        let around = (built.packages.iter_mut())
            .filter_map(|package| Some((slashed(dir.strip_prefix(&package.dir).ok()?), package)))
            .filter(|(_, package)| package.member)
            .min_by_key(|(path, _)| path.len());
        if let Some((path, package)) = around {
            package.exclude.push(format!("/{path}"));
        }
    }
    let names: FastMap<&str, &str> = (view.records.iter())
        .map(|record| (record.id.as_str(), record.name.as_str()))
        .chain(
            view.members
                .iter()
                .map(|member| (member.name.as_str(), member.name.as_str())),
        )
        .collect();
    let (packages, members) = (&built.packages, &mut built.members);
    for member in members.iter_mut() {
        let Some(package) = (packages.iter()).find(|package| package.member && package.name == member.name) else {
            continue;
        };
        let wanted = |name: &str| {
            (package.deps.iter()).any(|dep| matches!(&dep.target, Target::External(held, ..) if held == name))
        };
        member
            .deps
            .retain(|id| names.get(id.as_str()).is_none_or(|name| wanted(name)));
    }
    // An identity names a record of one lock, so each domain reaches its own records.
    let edges: FastMap<(&str, &str), &[String]> = (view.records.iter())
        .map(|record| ((record.domain.as_str(), record.id.as_str()), &record.deps[..]))
        .collect();
    let mut reached = FastSet::default();
    let mut pending: Vec<_> = built
        .members
        .iter()
        .flat_map(|member| member.deps.iter().map(|id| (member.domain.as_str(), id.as_str())))
        .collect();
    while let Some((domain, id)) = pending.pop() {
        if reached.insert((domain, id))
            && let Some(deps) = edges.get(&(domain, id))
        {
            pending.extend(deps.iter().map(|dep| (domain, dep.as_str())));
        }
    }
    built
        .records
        .retain(|record| reached.contains(&(record.domain.as_str(), record.id.as_str())));
    Cow::Owned(built)
}

/// Stable Cargo gets a build script. Nightly Cargo reads the key except for the cases in [`refused`].
fn omit(inputs: &Inputs<'_>, package: &Package, dep: &Dep) -> bool {
    dep.artifact.is_some() && (!inputs.nightly() || refused(package, dep).is_some())
}

/// Why nightly Cargo refuses this artifact key and how to correct the entry.
fn refused(package: &Package, dep: &Dep) -> Option<(&'static str, String)> {
    let files = dep.artifact.as_ref()?;
    let name = &package.name;
    Some(if matches!(dep.target, Target::Crate) {
        (
            "Cargo gives a package no built file of its own through a dependency.",
            format!("move that crate of `{name}` into a member package of its own"),
        )
    } else if files.kinds.iter().any(|kind| kind.starts_with("proc-macro")) {
        (
            "Cargo builds no `artifact` of the kind `proc-macro`.",
            format!("build `{name}` with `sr`"),
        )
    } else {
        return None;
    })
}

/// Each entry of the member `package` that gives a package a second name, beside an entry that the export keeps. Cargo
/// refuses a package that names one dependency by two names in Rust code, so the first name stays. An optional second
/// name stays too, because Cargo accepts it in each build that does not activate it. So an optional entry gives way to
/// each other entry, also to a later one.
fn renamed<'v>((view, lookup): (&'v View, &Lookup<'v>), inputs: &Inputs<'_>, package: &'v Package) -> Vec<&'v Dep> {
    // Two names need an entry that does not use the name of its package.
    let renames =
        |dep: &Dep| matches!(&dep.target, Target::Member(name) | Target::External(name, ..) if dep.name != *name);
    if !package.deps.iter().any(renames) {
        return Vec::new();
    }
    let mut named: Vec<(Bind, String)> = Vec::new();
    let second = |dep: &&Dep| {
        let bind = match &dep.target {
            Target::Member(name) => Some(Bind::Member(name.clone())),
            _ => binding(view, lookup, package, dep).map(|(_, bind)| bind.clone()),
        };
        let stays = !omit(inputs, package, dep) || dep.artifact.as_ref().is_some_and(|files| files.lib);
        let Some(bind) = bind.filter(|_| stays) else {
            return false;
        };
        let name = bound(view, lookup, package, dep)
            .map_or_else(|| dep.name.replace('-', "_"), |target| extern_name(target, dep));
        match named.iter().find(|(held, _)| *held == bind) {
            Some((_, held)) => *held != name,
            None => {
                named.push((bind, name));
                false
            }
        }
    };
    let (optional, always): (Vec<&Dep>, Vec<&Dep>) = package.deps.iter().partition(|dep| dep.optional);
    always.into_iter().chain(optional).filter(second).collect()
}

/// `view` with the short `rev` of each git source that the `Cargo.lock` `held` of the project writes short. A native
/// `rev` names a full revision, so the import writes it so. Cargo keeps the `rev` of the manifest in the source of the
/// lock, and refuses a lock of another `rev` with `--locked`. So a `rev` of the URL and the full revision of such a source
/// takes its short form again, in each manifest and in the lock.
fn short<'v>(view: Cow<'v, View>, held: &HeldLock) -> Cow<'v, View> {
    if held.short.is_empty() {
        return view;
    }
    let mut view = view.into_owned();
    let shorten = |source: &mut Source| {
        if let Source::Git {
            url,
            reference: GitRef::Rev(rev),
        } = source
            && let Some(written) = held.short_rev(url, rev)
        {
            *rev = written.to_owned();
        }
    };
    for package in &mut view.packages {
        for dep in &mut package.deps {
            if let Target::External(_, _, source) = &mut dep.target {
                shorten(source);
            }
        }
    }
    for record in &mut view.records {
        shorten(&mut record.source);
    }
    Cow::Owned(view)
}

/// The target of each built file in the native view beside `[toolchain] std`. rustup
/// installs the standard library of each. No dist holds that of a custom toolchain or of a target with its own compiler:
/// rustup would ask for it in each command of Cargo, and fail with no network.
pub(crate) fn targets(view: &View, inputs: &Inputs<'_>) -> Vec<String> {
    let custom = |dep: &&Dep| {
        let domain = inputs.domain(view, &dep.target);
        let named = domain.and_then(|domain| domain.toolchain.as_ref());
        (inputs.settings.toolchains.iter()).any(|(name, _)| Some(name) == named)
    };
    let vendor = |triple: &String| {
        let entry = |entry: &TargetFlags| entry.toolchain.is_some() && entry.condition.to_string() == *triple;
        inputs.settings.targets.iter().any(entry)
    };
    let std = (inputs.settings.toolchain.as_ref()).map_or(&[][..], |toolchain| &toolchain.std);
    let deps = (view.packages.iter())
        .filter(|package| package.member && !package.separate)
        .flat_map(|package| {
            package
                .deps
                .iter()
                .filter(move |dep| !inputs.nightly() || refused(package, dep).is_none())
        })
        .filter(|dep| !custom(dep));
    let target = |dep: &Dep| {
        let files = dep.artifact.as_ref()?;
        files
            .target
            .clone()
            .or_else(|| inputs.domain(view, &dep.target)?.target.clone())
    };
    let mut targets = Vec::new();
    for target in deps.filter_map(target) {
        let named = matches!(target.as_str(), "host" | "target") || std.contains(&target) || targets.contains(&target);
        if !named && !vendor(&target) && !inputs.unpublished.contains(&target) {
            targets.push(target);
        }
    }
    targets
}

/// Each file of the export of `view` with `inputs`, by its path from the root, in path order, with its text. It gives
/// no line of an item that the export leaves out.
///
/// # Errors
///
/// SR3014 for each item with no Cargo form, as [`export`] gives it.
pub(crate) fn files(view: &View, inputs: &Inputs<'_>) -> Result<Vec<(String, String)>, Vec<Diagnostic>> {
    files_of(view, &short(built(view, inputs), inputs.held), inputs)
}

/// Each file of the export of `view`, the view of the files ([`built`]), with `inputs`, as [`files`] gives it.
fn files_of(native: &View, view: &View, inputs: &Inputs<'_>) -> Result<Vec<(String, String)>, Vec<Diagnostic>> {
    let form = Form::of(native, view, inputs);
    let mut errors = no_form(view);
    for (dir, tasks) in &inputs.generators {
        for task in tasks {
            if let Err(error) = script::program(native, task) {
                errors.push(error);
            } else if task.private() && !form.scripts.contains_key(dir.as_str()) {
                errors.push(no_cargo_form(format!(
                    "task `{}` needs a package for its private files",
                    task.name
                )));
            }
        }
    }
    let dirs = (view.packages.iter())
        .filter(|package| package.member && !package.dir.is_empty())
        .map(|package| package.dir.as_str());
    let mut files = Vec::new();
    for path in paths(dirs, inputs.settings) {
        match form.file(view, inputs, &path) {
            Some(Ok(text)) => files.push((path, text)),
            Some(Err(error)) => errors.push(error),
            None => {}
        }
    }
    for (dir, output) in form.scripts {
        match output {
            Ok(text) => files.push((project::display(Path::new(dir), script::NAME), text)),
            Err(error) => errors.push(error),
        }
    }
    if !errors.is_empty() {
        return Err(errors);
    }
    files.sort();
    Ok(files)
}

/// The text of each file of `paths` of the export of `view` with `inputs`, in the order of `paths`. It serves the notes
/// of the files that differ from their export, with one render of the view. A path that is no file of the export, or a file
/// with no Cargo form, gives an empty text.
pub(crate) fn exported(native: &View, inputs: &Inputs<'_>, paths: &[&str]) -> Vec<String> {
    let view = short(built(native, inputs), inputs.held);
    let form = Form::of(native, &view, inputs);
    (paths.iter())
        .map(|path| (form.file(&view, inputs, path).and_then(Result::ok)).unwrap_or_default())
        .collect()
}

/// What each file of the export reads of the view beside the inputs: each member by its name, and each member but the
/// root by its directory. Then whether the oldest Cargo that it serves refuses resolver 3, and the format of the lock
/// that this Cargo writes.
struct Form<'v> {
    native: &'v View,
    members: Members<'v>,
    dirs: Members<'v>,
    /// The build scripts for stable Cargo, by the directory of the consumer.
    scripts: script::Scripts<'v>,
    old: bool,
    lock: u8,
}

impl<'v> Form<'v> {
    /// The form of the export of `view` with `inputs`. The locked release and the oldest `rust-version` of a member give
    /// the oldest Cargo.
    fn of(native: &'v View, view: &'v View, inputs: &Inputs<'_>) -> Self {
        let oldest = (view.packages.iter())
            .filter(|package| package.member)
            .filter_map(|package| crate::resolve::release(package.rust_version.as_deref()?))
            .min();
        let release = inputs.release.as_ref();
        let below = |minor: u64| {
            oldest
                .as_ref()
                .is_some_and(|oldest| *oldest < Version::new(1, minor, 0))
        };
        let older = |minor: u64| release.is_some_and(|release| *release < Version::new(1, minor, 0));
        let dirs = (view.packages.iter())
            .filter(|package| package.member && !package.dir.is_empty())
            .map(|package| (package.dir.as_str(), package))
            .collect();
        Self {
            native,
            members: members(view),
            dirs,
            scripts: script::render(native, inputs),
            // Cargo before 1.84 refuses resolver 3.
            old: below(84) || older(84),
            // The Cargo of the locked toolchain writes format 4 from 1.83, and format 3 below a `rust-version` of 1.78.
            lock: if older(83) || below(78) { 3 } else { 4 },
        }
    }

    /// The text of the file `path` of the export of `view` with `inputs`. `None` for a path that is no file of the
    /// export.
    ///
    /// # Errors
    ///
    /// SR3014 for a manifest with two entries of one dependency of one table that differ.
    fn file(&self, view: &View, inputs: &Inputs<'_>, path: &str) -> Option<Result<String, Diagnostic>> {
        let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
        let script = self.scripts.get(dir);
        if name == script::NAME {
            return script.cloned();
        }
        let build = script.map(|_| script::NAME);
        Some(match path {
            "Cargo.toml" => root(view, &self.members, inputs, self.old, build),
            "Cargo.lock" => Ok(lock_text(&export_lock(view, inputs), inputs.held, self.lock)),
            "rust-toolchain.toml" => {
                let toolchain = inputs.settings.toolchain.as_ref()?;
                let mut text = format!(
                    "{HEADER}[toolchain]\nchannel = {}\n",
                    toml::quote(toolchain.channel.as_ref()?)
                );
                let targets = [&toolchain.std[..], &targets(self.native, inputs)].concat();
                for (key, items) in [("components", &toolchain.components), ("targets", &targets)] {
                    if !items.is_empty() {
                        writeln!(text, "{key} = {}", toml::string_array(items)).unwrap_or_default();
                    }
                }
                Ok(text)
            }
            path => {
                let package = self.dirs.get(path.strip_suffix("/Cargo.toml")?)?;
                member(&self.members, package, inputs.settings, build).map(|text| format!("{HEADER}{text}"))
            }
        })
    }
}

/// SR3014 for each member with two library crates, and for two domains that bind two versions of one compatibility line
/// of a package.
fn no_form(view: &View) -> Vec<Diagnostic> {
    let mut errors = Vec::new();
    for package in view.packages.iter().filter(|package| package.member) {
        let mut libraries: Vec<&str> = (package.crates.iter())
            .filter(|krate| CrateKind::parse(&krate.kind).is_some_and(CrateKind::is_library))
            .map(|krate| krate.name.as_str())
            .collect();
        libraries.sort_unstable();
        libraries.dedup();
        if libraries.len() > 1 {
            let message = format!(
                "`{}`: the package `{}` has the library crates `{}`, and a Cargo package holds one library",
                manifest_of(&package.dir),
                package.name,
                libraries.join("`, `")
            );
            errors.push(no_cargo_form(message).help("make each other library crate a member package"));
        }
    }
    let mut bound: Vec<(&str, Bucket, &str, &str)> = (view.records.iter())
        .filter_map(|record| {
            let version = Version::parse(&record.version).ok()?;
            let line = version.compat_bucket();
            Some((
                record.name.as_str(),
                line,
                record.version.as_str(),
                record.domain.as_str(),
            ))
        })
        .collect();
    bound.sort_unstable();
    bound.dedup();
    /// The name and the compatibility line of a binding.
    fn line<'b>(binding: &(&'b str, Bucket, &str, &str)) -> (&'b str, Bucket) {
        (binding.0, binding.1)
    }
    for pair in bound.windows(2) {
        let [a, b] = pair else {
            continue;
        };
        let ((name, _, one, first), (_, _, two, second)) = (a, b);
        if line(a) == line(b) && one != two && first != second {
            let message = format!(
                "`{}`: the domains `{first}` and `{second}` bind `{name}` {one} and {two}, two versions of one \
                 compatibility line, and one resolve of Cargo holds one",
                crate::MANIFEST
            );
            errors.push(no_cargo_form(message).help(format!("give each domain one version of `{name}`")));
        }
    }
    errors
}

/// SR3014 with `message`.
fn no_cargo_form(message: String) -> Diagnostic {
    Diagnostic::error("SR3014", message).note("the project has no Cargo form, so `sr export` writes nothing")
}

/// The native manifest of the package in `dir`, from the root.
pub(crate) fn manifest_of(dir: &str) -> String {
    match dir {
        "" => crate::MANIFEST.to_owned(),
        dir => format!("{dir}/{}", crate::MANIFEST),
    }
}

/// The `Cargo.toml` of the member `package`, with no header: the served form, with `version = "0.0.0"`
/// for a member with no version, with one entry for each dependency of a table, and with its lints. The served form
/// names the version of each member that a normal or a build edge names.
///
/// # Errors
///
/// SR3014 for two entries of one dependency of one table that differ: the `deps` of two crates of the package. SR3014
/// too for an `exclude` that gives a file back beside `include`.
fn member(
    members: &Members<'_>,
    package: &Package,
    settings: &Settings,
    build: Option<&str>,
) -> Result<String, Diagnostic> {
    let mut kept = package.clone();
    kept.version.get_or_insert_with(|| "0.0.0".to_owned());
    kept.deps.retain(super::cargo_edge);
    // The `deps` of each crate join the table of their class: the first entry of each key stays.
    let first = {
        let mut written: Vec<(Key<'_>, String)> = Vec::new();
        let mut first = Vec::with_capacity(kept.deps.len());
        for dep in &kept.deps {
            let text = entry(members, package, dep);
            match written.iter().find(|(held, _)| *held == key(dep)) {
                Some((_, held)) if *held != text => {
                    let message = format!(
                        "`{}`: two entries of the dependency `{}` differ, and a Cargo package holds one entry of each \
                         name",
                        manifest_of(&package.dir),
                        dep.name
                    );
                    return Err(no_cargo_form(message).help(format!("give each crate one entry of `{}`", dep.name)));
                }
                Some(_) => first.push(false),
                None => {
                    written.push((key(dep), text));
                    first.push(true);
                }
            }
        }
        first
    };
    let mut first = first.into_iter();
    kept.deps.retain(|_| first.next().unwrap_or(false));
    // A package that no registry takes keeps the two keys that it has.
    let private = package.publish.as_deref() == Some(&[]) && package.include.is_empty() && package.exclude.is_empty();
    let lists = match private {
        true => Some(Default::default()),
        false => crate::source::cargo_lists(&package.include, &package.exclude),
    };
    let Some((include, exclude)) = lists else {
        let message = format!(
            "`{}`: `exclude` gives a file back with `!`, and Cargo reads no `exclude` beside `include`",
            manifest_of(&package.dir)
        );
        return Err(no_cargo_form(message).help("write each pattern of the files in `include`"));
    };
    let build = build.or_else(|| super::build_script(&kept));
    let mut text = manifest(&kept, build, (&include, &exclude), |dep| entry(members, package, dep));
    text.push_str(&member_lints(package, &settings.lints));
    Ok(text)
}

/// The root `Cargo.toml`: the header, the package of the root, if any, then `[workspace]` with each other member, each
/// `!` entry of `members` as `exclude`, and the resolver, `[workspace.lints]`, `[patch]`, and `[profile]`. `old` gives
/// resolver 2.
fn root(
    view: &View,
    members: &Members<'_>,
    inputs: &Inputs<'_>,
    old: bool,
    build: Option<&str>,
) -> Result<String, Diagnostic> {
    let mut text = HEADER.to_owned();
    if let Some(package) = (view.packages.iter()).find(|package| package.member && package.dir.is_empty()) {
        text.push_str(&member(members, package, inputs.settings, build)?);
        text.push('\n');
    }
    text.push_str("[workspace]\n");
    text.push_str(&membership(view));
    let resolver = if old { 2 } else { 3 };
    writeln!(text, "resolver = \"{resolver}\"").unwrap_or_default();
    text.push_str(&workspace_metadata(view));
    let lints: Vec<Entry<'_>> = inputs.settings.lints.iter().map(of_root).collect();
    text.push_str(&lint_tables("workspace.lints", &lints, &[]));
    text.push_str(&patches(view, inputs.settings, inputs.held));
    text.push_str(&profile_tables(view, inputs));
    Ok(text)
}

/// The table, the condition, and the name of a dependency entry: one entry of a Cargo package holds each.
type Key<'d> = (&'d str, Option<&'d str>, &'d str);

fn key(dep: &Dep) -> Key<'_> {
    (dep.class.as_str(), dep.target_key(), dep.name.as_str())
}

/// One lint: its tool (`None` for rustc), its name, its level, and its priority.
type Entry<'l> = (Option<&'l str>, &'l str, &'l str, i64);

fn of_root(lint: &Lint) -> Entry<'_> {
    (lint.tool, &lint.name, lint.level, lint.priority)
}

/// The lints of a member: `workspace = true` when it has no lint and no `[cfg]` of its own, else its effective lints:
/// the entries of the root, with each entry of the member over them by tool and name. Cargo joins no table of its own
/// with `workspace = true`. A member that takes no lint of the root (`[lints] workspace = false`) has its own entries
/// alone, and no table with none.
fn member_lints(package: &Package, root: &[Lint]) -> String {
    let root = if package.apart { &[] } else { root };
    if package.lints.is_empty() && package.cfgs.is_empty() {
        return match root.iter().all(Lint::limit) {
            true => String::new(),
            false => "\n[lints]\nworkspace = true\n".to_owned(),
        };
    }
    let mut lints: Vec<Entry<'_>> = root.iter().map(of_root).collect();
    for lint in &package.lints {
        let own: Entry<'_> = (lint.tool.as_deref(), &lint.name, &lint.level, lint.priority);
        match lints
            .iter_mut()
            .find(|(tool, name, ..)| (*tool, *name) == (own.0, own.1))
        {
            Some(held) => *held = own,
            None => lints.push(own),
        }
    }
    lint_tables("lints", &lints, &package.cfgs)
}

/// The tables `[<prefix>.rust]`, `[<prefix>.clippy]`, and `[<prefix>.rustdoc]` of `lints`. Each cfg of `cfgs` joins the
/// `check-cfg` of `unexpected_cfgs`, which takes the level `warn` when no lint names it.
fn lint_tables(prefix: &str, lints: &[Entry<'_>], cfgs: &[(String, Vec<String>)]) -> String {
    let checked: Vec<String> = (cfgs.iter())
        .map(|(name, values)| match values.as_slice() {
            [] => format!("cfg({name})"),
            values => {
                let values: Vec<String> = values.iter().map(|value| format!("\"{value}\"")).collect();
                format!("cfg({name}, values({}))", values.join(", "))
            }
        })
        .collect();
    let mut lints: Vec<_> = lints
        .iter()
        .copied()
        .filter(|(tool, name, level, _)| *level != "force-warn" && !(tool.is_none() && *name == "cap-lints"))
        .collect();
    if !checked.is_empty()
        && !lints
            .iter()
            .any(|(tool, name, ..)| tool.is_none() && *name == "unexpected_cfgs")
    {
        lints.push((None, "unexpected_cfgs", "warn", 0));
    }
    let mut text = String::new();
    for tool in [None, Some("clippy"), Some("rustdoc")] {
        let entries: Vec<String> = (lints.iter().filter(|(of, ..)| *of == tool))
            .map(|&(_, name, level, priority)| {
                let checks = tool.is_none() && name == "unexpected_cfgs" && !checked.is_empty();
                let value = match (priority, checks) {
                    (0, false) => toml::quote(level),
                    _ => {
                        let mut parts = vec![format!("level = {}", toml::quote(level))];
                        if priority != 0 {
                            parts.push(format!("priority = {priority}"));
                        }
                        if checks {
                            parts.push(format!("check-cfg = {}", toml::string_array(&checked)));
                        }
                        format!("{{ {} }}", parts.join(", "))
                    }
                };
                format!("{} = {value}\n", toml::key(name))
            })
            .collect();
        if !entries.is_empty() {
            write!(text, "\n[{prefix}.{}]\n{}", tool.unwrap_or("rust"), entries.concat()).unwrap_or_default();
        }
    }
    text
}

/// The root Cargo workspace takes the patches of the default domain. Independent workspaces keep their manifests.
fn patches(view: &View, settings: &Settings, held: &HeldLock) -> String {
    let mut tables: Vec<(&str, String)> = vec![("crates-io", String::new())];
    tables.extend(
        settings
            .registries
            .iter()
            .map(|(name, _)| (name.as_str(), String::new())),
    );
    for patch in settings.patches.iter().filter(|patch| patch.covers("default")) {
        // Cargo checks the version of a path or a git patch against the package of its source.
        let version = (patch.version.as_ref()).map_or_else(String::new, |version| {
            format!("version = {}, ", toml::quote(&version.to_string()))
        });
        let alias = patch
            .alias
            .as_ref()
            .map_or_else(String::new, |_| format!("package = {}, ", toml::quote(&patch.name)));
        let value = match &patch.source {
            Source::Path(dir) => format!(
                "{{ {alias}{version}path = {} }}",
                toml::quote(&between("", &normal(Path::new(dir))))
            ),
            Source::Git { url, reference } => {
                // The short `rev` of the `Cargo.lock` of the project stays, as in a dependency (`short`).
                let short = match reference {
                    GitRef::Rev(rev) => held.short_rev(url, rev).map(|rev| GitRef::Rev(rev.to_owned())),
                    GitRef::Tag(_) | GitRef::Branch(_) => None,
                };
                let reference = super::cargo_ref(short.as_ref().unwrap_or(reference))
                    .map_or_else(String::new, |(kind, value)| {
                        format!(", {kind} = {}", toml::quote(value))
                    });
                format!("{{ {alias}{version}git = {}{reference} }}", toml::quote(url))
            }
            Source::Registry(registry) => {
                let version = patch
                    .version
                    .as_ref()
                    .map(ToString::to_string)
                    .unwrap_or_else(|| "*".to_owned());
                format!(
                    "{{ {alias}version = {}, registry = {} }}",
                    toml::quote(&version),
                    toml::quote(registry)
                )
            }
        };
        let names = |registry: &str| {
            (view
                .packages
                .iter()
                .filter(|package| package.member)
                .flat_map(|package| &package.deps))
            .any(|dep| {
                matches!(&dep.target, Target::External(name, _, Source::Registry(source))
                    if *name == patch.name && &**source == registry)
            })
        };
        for (registry, text) in &mut tables {
            if patch
                .from
                .as_deref()
                .map_or_else(|| *registry == "crates-io" || names(registry), |from| from == *registry)
            {
                writeln!(text, "{} = {value}", toml::key(patch.key())).unwrap_or_default();
            }
        }
    }
    (tables.into_iter())
        .filter(|(_, text)| !text.is_empty())
        .map(|(registry, text)| format!("\n[patch.{}]\n{text}", toml::key(registry)))
        .collect()
}

/// The TOML value of Cargo of the `opt-level` `level`: a number, or `"s"` or `"z"`.
fn opt_level(level: &str) -> String {
    match level.bytes().all(|byte| byte.is_ascii_digit()) {
        true => level.to_owned(),
        false => toml::quote(level),
    }
}

/// The TOML value of Cargo of the native `debug` value `debug`.
fn debug(debug: &str) -> String {
    match debug {
        "none" => "false".to_owned(),
        "line-directives" => toml::quote("line-directives-only"),
        "line-tables" => toml::quote("line-tables-only"),
        "limited" => toml::quote("limited"),
        _ => "true".to_owned(),
    }
}

/// The keys of Cargo of `codegen`, each with its TOML value. Automatic codegen units give no key.
fn keys(names: &Interner, codegen: &Codegen) -> Vec<(&'static str, String)> {
    let lto = match codegen.lto {
        "off" => "false".to_owned(),
        "disabled" => toml::quote("off"),
        lto => toml::quote(lto),
    };
    let mut keys = vec![
        ("opt-level", opt_level(codegen.opt_level)),
        ("debug", debug(codegen.debug)),
        ("lto", lto),
    ];
    if let Some(layout) = crate::project::split_debug(codegen.flags(names))
        .0
        .or(codegen.split_debuginfo)
    {
        keys.push(("split-debuginfo", toml::quote(layout)));
    }
    if codegen.codegen_units != 0 {
        keys.push(("codegen-units", codegen.codegen_units.to_string()));
    }
    if let Some(panic) = codegen.panic {
        keys.push(("panic", toml::quote(panic)));
    }
    keys.extend([
        ("strip", codegen.strip.to_string()),
        ("overflow-checks", codegen.overflow_checks.to_string()),
        ("debug-assertions", codegen.debug_assertions.to_string()),
    ]);
    keys
}

/// The keys of Cargo that the layers of one package set, the last layer over the first. A package table takes no `lto`
/// and no `panic`.
fn package_keys(layers: &[ProfileSettings]) -> Vec<(&'static str, String)> {
    let last = |key: fn(&ProfileSettings) -> Option<String>| layers.iter().rev().find_map(key);
    let keys: [(&'static str, Option<String>); 7] = [
        ("opt-level", last(|layer| layer.opt_level.map(opt_level))),
        ("debug", last(|layer| layer.debug.map(debug))),
        (
            "split-debuginfo",
            last(|layer| {
                crate::project::split_debug(layer.rustflags.iter().map(String::as_str))
                    .0
                    .map(toml::quote)
            })
            .or_else(|| last(|layer| layer.split_debuginfo.map(toml::quote))),
        ),
        (
            "codegen-units",
            last(|layer| {
                layer
                    .codegen_units
                    .filter(|units| *units != 0)
                    .map(|units| units.to_string())
            }),
        ),
        ("strip", last(|layer| layer.strip.map(|strip| strip.to_string()))),
        (
            "overflow-checks",
            last(|layer| layer.overflow_checks.map(|checks| checks.to_string())),
        ),
        (
            "debug-assertions",
            last(|layer| layer.debug_assertions.map(|checks| checks.to_string())),
        ),
    ];
    (keys.into_iter())
        .filter_map(|(key, value)| Some((key, value?)))
        .collect()
}

/// The keys of `class` that differ from `base`, with no `lto` and no `panic`, which a class table of Cargo does not take.
fn differ(names: &Interner, class: &Codegen, base: &Codegen) -> Vec<(&'static str, String)> {
    let base = keys(names, base);
    (keys(names, class).into_iter())
        .filter(|(key, _)| !matches!(*key, "lto" | "panic"))
        .filter(|key| !base.contains(key))
        .collect()
}

/// The `inherits` of the profile `name` in the export: the declared one, else `release` for `dist`, `profiling`, and
/// `fuzz`, and `test` for `coverage`, because Cargo has no such built-in profile.
fn inherits<'i>(inputs: &Inputs<'i>, name: &str) -> Option<&'i str> {
    let declared = (inputs.settings.profiles.iter()).find(|declared| declared.name == name);
    (declared.and_then(|declared| declared.inherits.as_deref())).or(match name {
        "dist" | "profiling" | "fuzz" => Some("release"),
        "coverage" => Some("test"),
        _ => None,
    })
}

/// The profile whose class and package tables Cargo merges into the profile `name`: `dev` for `test`, `release` for
/// `bench`, else the `inherits` of the export.
fn parent<'i>(inputs: &Inputs<'i>, name: &str) -> Option<&'i str> {
    match name {
        "test" => Some("dev"),
        "bench" => Some("release"),
        name => inherits(inputs, name),
    }
}

/// A class or package table of a Cargo profile.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Table<'p> {
    /// `package."*"`: each dependency.
    Dependencies,
    /// `build-override`: each host unit.
    Host,
    /// `package.<name>`: each unit of one package.
    Package(&'p str),
}

/// The keys of a class or package table, in the order that the export writes them. Such a table takes no `lto` and no
/// `panic`.
const TABLE_KEYS: [&str; 7] = [
    "opt-level",
    "debug",
    "split-debuginfo",
    "codegen-units",
    "strip",
    "overflow-checks",
    "debug-assertions",
];

/// The tables of the profile `resolved`, each with the keys that it writes on its own: the dependency settings that
/// differ from the first-party ones, with the keys of the table of each third-party package, the host settings that
/// differ from what Cargo gives with no key, and the keys that each table of a package sets.
fn own_tables<'p>(names: &Interner, resolved: &'p Resolved) -> Vec<(Table<'p>, Vec<&'static str>)> {
    let (_, _, [first, dependency, host], packages) = resolved;
    let fresh = Codegen {
        opt_level: "0",
        debug: "none",
        codegen_units: 0,
        ..first.clone()
    };
    let named =
        |keys: Vec<(&'static str, String)>| -> Vec<&'static str> { keys.into_iter().map(|(key, _)| key).collect() };
    let mut tables = vec![
        (Table::Dependencies, named(differ(names, dependency, first))),
        (Table::Host, named(differ(names, host, &fresh))),
    ];
    for (package, layers) in packages {
        match package.as_str() {
            // Cargo has one table for both: `package."*"`.
            THIRD_PARTY => tables[0].1.extend(named(package_keys(layers))),
            package => tables.push((Table::Package(package), named(package_keys(layers)))),
        }
    }
    tables
}

/// The class and package tables of the profile `resolved` below `[profile.<name>]`, each with its keys of `tables`.
fn class_tables(
    view: &View,
    names: &Interner,
    (name, _, [first, dependency, host], packages): &Resolved,
    tables: &[(Table<'_>, Vec<&'static str>)],
) -> String {
    // The value of the profile for `key` in `table`. A third-party package takes the table of each third-party
    // package before the dependency settings.
    let value = |table: Table<'_>, key: &str| {
        let class = |codegen: &Codegen| keys(names, codegen).into_iter().find(|(held, _)| *held == key);
        let set = |package: &str| {
            let layers = (packages.iter()).find(|(held, _)| held == package);
            let set = package_keys(layers.map_or(&[][..], |(_, layers)| layers.as_slice()));
            set.into_iter().find(|(held, _)| *held == key)
        };
        let member = |package: &str| (view.packages.iter()).any(|held| held.member && held.name == package);
        match table {
            Table::Dependencies => set(THIRD_PARTY).or_else(|| class(dependency)),
            Table::Host => class(host),
            Table::Package(package) if member(package) => set(package).or_else(|| class(first)),
            Table::Package(package) => (set(package).or_else(|| set(THIRD_PARTY))).or_else(|| class(dependency)),
        }
    };
    let (profile, mut text) = (toml::key(name), String::new());
    for (table, written) in tables {
        let lines: Vec<String> = (TABLE_KEYS.iter())
            .filter(|key| written.contains(key))
            .filter_map(|key| value(*table, key))
            .map(|(key, value)| format!("{key} = {value}\n"))
            .collect();
        let header = match table {
            Table::Dependencies => "package.\"*\"".to_owned(),
            Table::Host => "build-override".to_owned(),
            Table::Package(package) => format!("package.{}", toml::key(package)),
        };
        if !lines.is_empty() {
            write!(text, "\n[profile.{profile}.{header}]\n{}", lines.concat()).unwrap_or_default();
        }
    }
    text
}

/// The `[profile.release]` that a published program needs, because `cargo install` reads no other profile: the settings of
/// `release` in the project that differ from those of Cargo, then its tables. `locked` names each package of the
/// `Cargo.lock` of the program, itself first. Each other member there is a dependency for Cargo, so its table keeps the
/// settings of the project where those of a dependency differ.
///
/// # Errors
///
/// The names cannot take a flag.
pub(crate) fn program_profile(
    (view, names, settings): (&View, &Names, &Settings),
    locked: &[&str],
) -> io::Result<String> {
    let release = |profiles| resolve(names, profiles, "release");
    let (Some((base, classes, packages)), Some((_, [cargo, ..], _))) = (release(&settings.profiles)?, release(&[])?)
    else {
        return Ok(String::new());
    };
    let resolved = ("release".to_owned(), base, classes, packages);
    let names = &names.read();
    let mut tables = own_tables(names, &resolved);
    tables.retain(|(table, _)| !matches!(table, Table::Package(package) if !locked.contains(package)));
    let dependency = tables[0].1.clone();
    for member in (locked.iter().skip(1)).filter(|name| view.member(name).is_some()) {
        match (tables.iter_mut()).find(|(table, _)| *table == Table::Package(member)) {
            Some((_, keys)) => keys.extend(&dependency),
            None => tables.push((Table::Package(member), dependency.clone())),
        }
    }
    let cargo = keys(names, &cargo);
    let own: Vec<String> = (keys(names, &resolved.2[0]).into_iter())
        .filter(|key| !cargo.contains(key))
        .map(|(key, value)| format!("{key} = {value}\n"))
        .collect();
    let header = if own.is_empty() { "" } else { "\n[profile.release]\n" };
    Ok(format!(
        "{header}{}{}",
        own.concat(),
        class_tables(view, names, &resolved, &tables)
    ))
}

/// The `[profile.<name>]` tables of each profile: the effective first-party settings, then each class and package table.
/// Cargo merges the class and package tables of a profile into each profile that inherits it ([`parent`]). So a table
/// also writes each key that a table of a parent writes, with the value of its own profile.
fn profile_tables(view: &View, inputs: &Inputs<'_>) -> String {
    let own: Vec<_> = inputs
        .profiles
        .iter()
        .map(|profile| own_tables(inputs.names, profile))
        .collect();
    let mut text = String::new();
    for (at, resolved) in inputs.profiles.iter().enumerate() {
        let (name, _, [first, ..], _) = resolved;
        writeln!(text, "\n[profile.{}]", toml::key(name)).unwrap_or_default();
        if let Some(inherits) = inherits(inputs, name) {
            writeln!(text, "inherits = {}", toml::quote(inherits)).unwrap_or_default();
        }
        // Cargo ignores `panic` in `test` and `bench`, with a warning at each run.
        let tested = matches!(name.as_str(), "test" | "bench");
        for (key, value) in keys(inputs.names, first)
            .into_iter()
            .filter(|(key, _)| !(tested && *key == "panic"))
        {
            writeln!(text, "{key} = {value}").unwrap_or_default();
        }
        let mut tables = own[at].clone();
        let mut next = parent(inputs, name);
        while let Some(at) = next.and_then(|up| inputs.profiles.iter().position(|(held, ..)| held == up)) {
            for (table, keys) in &own[at] {
                match tables.iter().position(|(held, _)| held == table) {
                    Some(held) => tables[held].1.extend(keys),
                    None => tables.push((*table, keys.clone())),
                }
            }
            next = parent(inputs, &inputs.profiles[at].0);
        }
        text.push_str(&class_tables(view, inputs.names, resolved, &tables));
    }
    text
}

/// SR3012 for the item `item` of the native file `file` that the export leaves out, with what Cargo does.
pub(crate) fn left_out(file: &str, item: &str, cargo: &str) -> Diagnostic {
    Diagnostic::warning("SR3012", format!("`{file}`: the export leaves out {item}")).note(cargo.to_owned())
}

/// SR3004 for the item `item` of the native file `file`, which Cargo reads with another meaning.
fn changed(file: &str, item: &str, cargo: &str) -> Diagnostic {
    Diagnostic::warning("SR3004", format!("`{file}`: Cargo reads {item} with another meaning")).note(cargo.to_owned())
}

/// The note of the SR3004 line of the feature unification of a workspace with more than one member.
pub(crate) const UNIFIED: &str = "Cargo unifies the features of a dependency over the packages that one command selects. \
                                  subrosa unifies them over each member of the domain.";

/// The note of the SR3004 line of the artifact dependencies that the export writes.
pub(crate) const BINDEPS: &str =
    "Cargo reads `artifact` only with `-Z bindeps`, also in each project that depends on this one.";

/// The note of a table that Cargo reads from `.cargo/config.toml`.
const CONFIG: &str = "Cargo reads it from `.cargo/config.toml`, which the export does not write";

/// One line for each native item that the export leaves out, or that Cargo reads with another meaning: the items of the
/// root, then those of each member, then each package that Cargo needs and `subrosa.lock` lacks.
fn lines((view, built): (&View, &View), inputs: &Inputs<'_>, manifests: &[(String, String)]) -> Vec<Diagnostic> {
    let (settings, root) = (inputs.settings, crate::MANIFEST);
    let mut lines = Vec::new();
    let members: Vec<&Package> = view.packages.iter().filter(|package| package.member).collect();
    let lookup = Lookup::of(view);
    let exported = built.packages.iter().filter(|package| package.member).count();
    for (dir, tasks) in &inputs.generators {
        for task in tasks.iter().filter(|task| !task.private()) {
            if let Ok(tool) = script::program(view, task) {
                let command = format!("cargo run --locked -p {} --bin {} --", tool.name, task.run[0]);
                let note = format!(
                    "Run `{command}` with arguments {:?} from the manifest directory. Set `OUT_DIR` to an empty directory.",
                    &task.run[1..]
                );
                lines.push(left_out(&manifest_of(dir), &format!("task `{}`", task.name), &note));
            }
        }
    }
    for lint in settings.lints.iter().filter(|lint| lint.limit()) {
        lines.push(left_out(
            root,
            &format!("the compiler limit for `{}`", lint.name),
            CONFIG,
        ));
    }
    if exported > 1 {
        lines.push(changed(root, "the features of each dependency", UNIFIED));
    }
    let mut deps = built
        .packages
        .iter()
        .filter(|package| package.member)
        .flat_map(|package| &package.deps);
    if deps.any(|dep| dep.artifact.is_some()) {
        let help = "set `bindeps = true` below `[unstable]` in `.cargo/config.toml`";
        lines.push(changed(root, "each artifact dependency", BINDEPS).help(help));
    }
    for (name, base, [first, dependency, host], _) in inputs.profiles {
        // A built-in default is no native item, so each line names a key that a declared table of the chain sets.
        let declared = chain(&settings.profiles, name)
            .map(|(.., declared)| declared)
            .unwrap_or_default();
        let layers: Vec<&ProfileSettings> = (declared.iter())
            .flat_map(|table| [&table.own, &table.deps, &table.host])
            .collect();
        // A table of a package sets frame pointers and flags too.
        let tables = || {
            (layers.iter().copied())
                .chain((declared.iter()).flat_map(|table| table.packages.iter().map(|(_, layer)| layer)))
        };
        let profile = format!("`[profile.{name}]`");
        if tables().any(|layer| layer.frame_pointers == Some(true)) {
            lines.push(left_out(
                root,
                &format!("`frame-pointers` of {profile}"),
                "Cargo has no key for frame pointers.",
            ));
        }
        if first.coverage {
            lines.push(left_out(
                root,
                &format!("the coverage instrumentation of {profile}"),
                "Cargo has no key for coverage instrumentation.",
            ));
        }
        if declared.iter().any(|table| !table.cfg.is_empty()) {
            let cargo = "Cargo has no key for the cfgs of a profile: pass each one with `--cfg` in `RUSTFLAGS`.";
            lines.push(left_out(root, &format!("`cfg` of {profile}"), cargo));
        }
        // cargo-fuzz gives the flags of the profile `fuzz` through `RUSTFLAGS`.
        if *base == "fuzz" {
            lines.push(left_out(
                root,
                &format!("the flags of libFuzzer of {profile}"),
                "Cargo has no key for the flags of libFuzzer.",
            ));
        }
        if tables().any(|layer| crate::project::split_debug(layer.rustflags.iter().map(String::as_str)).1) {
            let cargo = "Cargo reads the flags of a profile only with `-Z profile-rustflags`.";
            lines.push(left_out(root, &format!("`rustflags` of {profile}"), cargo));
        }
        let set: Vec<&str> = (layers.iter())
            .flat_map(|layer| package_keys(std::slice::from_ref(*layer)))
            .map(|(key, _)| key)
            .collect();
        // A key of the table of each third-party package reaches the host units of a dependency in both tools.
        let third_party: Vec<&str> = (declared.iter())
            .flat_map(|table| table.packages.iter().filter(|(package, _)| package == THIRD_PARTY))
            .flat_map(|(_, layer)| package_keys(std::slice::from_ref(layer)))
            .map(|(key, _)| key)
            .collect();
        for (key, value) in differ(inputs.names, dependency, first)
            .into_iter()
            .filter(|(key, _)| set.contains(key) && !third_party.contains(key))
        {
            if keys(inputs.names, host)
                .iter()
                .any(|(held, other)| *held == key && *other != value)
            {
                let cargo = "Cargo gives a host unit of a dependency the settings of `package.\"*\"` before those of \
                             `build-override`.";
                lines.push(changed(root, &format!("`{key}` of `[profile.{name}.host]`"), cargo));
            }
        }
    }
    let policy = "Cargo runs no check of the policy. `sr ci` runs it.";
    for (key, set) in [
        ("duplicates", settings.duplicates.is_some()),
        ("required", !settings.required.is_empty()),
        ("min-publish-age", settings.min_publish_age.is_some()),
        ("allow", !settings.allow.is_empty()),
    ] {
        if set {
            lines.push(left_out(root, &format!("`[policy] {key}`"), policy));
        }
    }
    if settings.supply.as_ref().is_some_and(|rules| !rules.cargo_defaults()) {
        lines.push(left_out(
            root,
            "`[policy] supply-chain`",
            "Cargo does not run `sr audit`. Keep your dependency checks in CI.",
        ));
    }
    if settings.domain_features() {
        for exempt in &settings.unify_exempt {
            let cargo =
                format!("Cargo unifies the features of `{exempt}`. subrosa gives it the features of each request.");
            lines.push(changed(root, &format!("`{exempt}` of `[policy] unify-exempt`"), &cargo));
        }
    }
    if *inputs.test != TestSettings::default() {
        lines.push(left_out(
            root,
            "`[test]`",
            if inputs.test.groups.iter().any(|group| !group.fixtures.is_empty()) {
                "Cargo ignores these test settings. It supplies no fixture variables."
            } else if inputs.test.select.is_some() {
                "Cargo ignores these test settings, so `cargo test` also runs the tests that `select` leaves out."
            } else if inputs.test.unset_env.is_empty() {
                "Cargo has no timeout, slow test, retry, or test group."
            } else {
                "Cargo ignores these test settings and inherits the variables in `unset-env`."
            },
        ));
    }
    if let Some(toolchain) = &settings.toolchain {
        if toolchain.nightly.is_some() {
            let cargo = "Cargo builds each unit with one toolchain, so it has no toolchain of the `nightly` role.";
            lines.push(left_out(root, "`[toolchain] nightly`", cargo));
        }
        // The export writes `rust-toolchain.toml` only for a channel, so rustup installs nothing else for Cargo.
        let unwritten = toolchain.channel.is_none();
        for (key, items, what) in [
            ("components", &toolchain.components, "no component"),
            ("std", &toolchain.std, "no standard library of a target"),
        ] {
            if unwritten && !items.is_empty() {
                let cargo = format!(
                    "With no `channel`, the export writes no `rust-toolchain.toml`, so rustup installs \
                                     {what} for Cargo."
                );
                lines.push(left_out(root, &format!("`[toolchain] {key}`"), &cargo));
            }
        }
    }
    for (table, set) in [
        ("default-target", settings.default_target.is_some()),
        ("[env]", !settings.env.is_empty()),
        ("[target]", !settings.targets.is_empty()),
        ("[registries]", !settings.registries.is_empty()),
        ("[vendor]", settings.vendor.is_some()),
    ] {
        if set {
            lines.push(left_out(root, &format!("`{table}`"), CONFIG));
        }
    }
    for bang in &view.unexcluded {
        let cargo = "Cargo never excludes a path below a member that `members` names by its path.";
        lines.push(left_out(root, &format!("the `!` entry `{bang}`"), cargo));
    }
    // A domain whose members the export leaves out each is no part of the Cargo workspace.
    let kept: FastSet<&str> = (built.members.iter()).map(|member| member.domain.as_str()).collect();
    let gone: FastSet<&str> = (view.members.iter())
        .map(|member| member.domain.as_str())
        .filter(|domain| !kept.contains(domain))
        .collect();
    if inputs.domains.len().saturating_sub(gone.len()) > 1 {
        let cargo = "Cargo builds each member in one workspace, with one lock, one compiler and one profile.";
        lines.push(left_out(root, "`[domains]`", cargo));
    }
    if inputs.solutions {
        let cargo = "`Cargo.lock` holds the `default` solution of each domain.";
        lines.push(left_out(crate::LOCK, "each solution but `default`", cargo));
    }
    for package in &members {
        let file = manifest_of(&package.dir);
        for lint in &package.lints {
            if lint.level == "force-warn" || lint.tool.is_none() && lint.name == "cap-lints" {
                lines.push(left_out(
                    &file,
                    &format!("the compiler limit for `{}`", lint.name),
                    CONFIG,
                ));
            }
        }
        // A `ui` crate that replaces a test needs no line: `cargo test` runs the test.
        let mut sets: Vec<&str> = (package.crates.iter())
            .filter_map(|krate| krate.set.as_deref())
            .filter(|set| !package.replaced.iter().any(|replaced| replaced == set))
            .collect();
        sets.sort_unstable();
        sets.dedup();
        for set in sets {
            let cargo = "Cargo runs none of its cases. `sr test` runs each one.";
            lines.push(left_out(&file, &format!("the `ui` crate `{set}`"), cargo));
        }
        // A fuzz crate that the export leaves out: each one of a package that the Cargo workspace does not hold, and
        // each one but the `[[bin]]` of a package of cargo-fuzz of the root workspace ([`built`]).
        let kept = (built.packages.iter()).find(|kept| kept.member && kept.name == package.name);
        let fuzz = (package.crates.iter()).filter(|krate| {
            krate.kind == "fuzz"
                && kept.is_none_or(|kept| {
                    !kept
                        .crates
                        .iter()
                        .any(|held| held.name == krate.name && held.kind == "fuzz")
                })
        });
        let named: Vec<String> = fuzz.clone().map(|krate| format!("`{}`", krate.name)).collect();
        if !named.is_empty() {
            let cargo = "Cargo builds no fuzz crate of a package. cargo-fuzz takes its own package.";
            let crates = if named.len() == 1 { "crate" } else { "crates" };
            let item = format!("the fuzz {crates} {}", crate::diagnostic::and(&named));
            lines.push(left_out(&file, &item, cargo));
        }
        for group in &package.groups {
            let cargo = "Cargo can enable two features of one group.";
            lines.push(left_out(&file, &format!("the feature group `{group}`"), cargo));
        }
        for key in &package.policy {
            lines.push(left_out(&file, &format!("`[policy] {key}`"), policy));
        }
        // The `deps` of a fuzz crate go with it.
        let mut scopes: Vec<&str> = (package.deps.iter())
            .filter_map(|dep| dep.scope.as_deref())
            .filter(|scope| !fuzz.clone().any(|krate| krate.name == *scope))
            .collect();
        scopes.sort_unstable();
        scopes.dedup();
        for scope in scopes {
            let cargo = "Cargo gives each dependency of a package to each crate of the package.";
            lines.push(changed(&file, &format!("the `deps` of the crate `{scope}`"), cargo));
        }
        let second = renamed((view, &lookup), inputs, package);
        let placed = |line: Diagnostic, dep: &Dep| match manifests.iter().find(|(held, _)| *held == file) {
            Some((file, text)) => super::placed(line, (file, text), dep),
            None => line,
        };
        for dep in &package.deps {
            if second.contains(&dep) {
                let item = format!("the dependency `{}`", dep.name);
                let line = if dep.optional {
                    let cargo = "Cargo refuses a build that activates two names of one dependency.";
                    changed(&file, &item, cargo)
                } else {
                    let cargo = "Cargo refuses a package that names one dependency by two names.";
                    left_out(&file, &item, cargo)
                };
                let help = format!("give the package of `{}` one name in `{file}`", dep.name);
                lines.push(placed(line.help(help), dep));
                if !dep.optional {
                    continue;
                }
            }
            if let Some(files) = &dep.artifact {
                let line = match refused(package, dep) {
                    _ if !inputs.nightly() => Some(changed(
                        &file,
                        &format!("the artifact dependency `{}`", dep.name),
                        "The exported build script runs Cargo for the program and sets its file variables.",
                    )),
                    Some((cargo, help)) => {
                        let item = match files.lib {
                            true => format!("`artifact` of the dependency `{}`, and keeps its library", dep.name),
                            false => format!("the artifact dependency `{}`", dep.name),
                        };
                        Some(left_out(&file, &item, cargo).help(help))
                    }
                    None if files.target.as_deref() == Some("host") && dep.class != "build" => {
                        let cargo =
                            "Cargo has no name for the host, so it builds the files for the target of the package.";
                        Some(changed(
                            &file,
                            &format!("`target` of the dependency `{}`", dep.name),
                            cargo,
                        ))
                    }
                    None => None,
                };
                lines.extend(line.map(|line| placed(line, dep)));
            }
            if dep.public {
                let cargo = "Cargo stable checks no public dependency, and warns of `public` at each run.";
                lines.push(left_out(
                    &file,
                    &format!("`public` of the dependency `{}`", dep.name),
                    cargo,
                ));
            }
            if !dep.cfg.is_empty() {
                let cargo = "Cargo passes no `--cfg` to one dependency.";
                lines.push(left_out(
                    &file,
                    &format!("`cfg` of the dependency `{}`", dep.name),
                    cargo,
                ));
            }
        }
    }
    lines.extend(missing(built, inputs));
    lines
}

/// Keep existing Cargo bindings for platforms outside the configured native targets.
fn export_lock<'a>(view: &'a View, inputs: &Inputs<'a>) -> Vec<super::Locked<'a>> {
    let restricted = inputs
        .settings
        .toolchain
        .as_ref()
        .is_some_and(|toolchain| !toolchain.targets.is_empty());
    locked(view, if restricted { &inputs.held.packages } else { &[] })
}

/// SR3015 for each edge that Cargo resolves and that the `Cargo.lock` of the export does not bind: an edge of a member,
/// and a normal or build edge of the tree of a record that is not optional. A record of a `default` solution binds an
/// edge, and so does a package that the export keeps from the `Cargo.lock` of the project.
fn missing(view: &View, inputs: &Inputs<'_>) -> Vec<Diagnostic> {
    let packages = export_lock(view, inputs);
    // Whether the lock of the export binds `dep` for `package` at `version`, at each version with `None`.
    let kept = |package: &str, version: Option<&str>, dep: &str| {
        (packages.iter()).any(|locked| {
            locked.name == package
                && version.is_none_or(|version| locked.version == version)
                && locked.deps.iter().any(|&at| packages[at].name == dep)
        })
    };
    let help = match (inputs.settings)
        .toolchain
        .as_ref()
        .is_some_and(|toolchain| !toolchain.targets.is_empty())
    {
        true => "remove `[toolchain] targets`, so that `subrosa.lock` covers each platform",
        false => "run `sr lock`, so that `subrosa.lock` binds each edge",
    };
    let named = |ids: &[String], name: &str| {
        (ids.iter()).any(|id| (view.records.iter()).any(|record| record.id == *id && record.name == name))
    };
    let mut lines = Vec::new();
    let mut lacks = |package: &str, dep: &str| {
        let message = format!("`Cargo.lock`: Cargo needs `{dep}` for `{package}`, which `subrosa.lock` lacks");
        lines.push(
            Diagnostic::warning("SR3015", message)
                .note("so `cargo metadata --locked` fails on the export")
                .help(help),
        );
    };
    for package in view.packages.iter().filter(|package| package.member) {
        let bound = (view.members.iter()).find(|member| member.name == package.name);
        let ids = bound.map_or(&[][..], |member| &member.deps);
        for dep in &package.deps {
            if let Target::External(name, _, _) = &dep.target
                && !named(ids, name)
                && !kept(&package.name, None, name)
            {
                lacks(&package.name, name);
            }
        }
    }
    for tree in view.packages.iter().filter(|package| package.tree) {
        let record = (view.records.iter())
            .find(|record| record.name == tree.name && Some(&record.version) == tree.version.as_ref());
        let Some(record) = record else {
            continue;
        };
        // CargoLock resolves weak optional edges before this check of required edges.
        for dep in (tree.deps.iter()).filter(|dep| dep.class != "test" && !dep.optional) {
            if let Target::External(name, _, _) = &dep.target
                && !named(&record.deps, name)
                && !kept(&tree.name, tree.version.as_deref(), name)
            {
                lacks(&tree.name, name);
            }
        }
    }
    lines
}

#[cfg(test)]
mod tests;
