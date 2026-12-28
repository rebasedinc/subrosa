//! Required feature contexts from the loaded project.

use super::{Cause, Listed, Request, Units};
use crate::{
    diagnostic::Diagnostic,
    engine::{Cx, Failure, Query, Value},
    model::{
        Interner, Names,
        hash::{FastMap, FastSet},
    },
    project::{CrateKind, Dep, Entry, FeaturePolicy, Package, Project, Target},
    toolchain::Toolchain,
};

/// The toolchain that a context selects ([`Request::toolchain`]): the build toolchain for a policy context, and that of
/// its `rust-version` for an MSRV context. Its channel and capabilities decide what each compile of the
/// context collects. Its key is that of the plan of the context.
#[derive(Debug)]
pub(crate) struct Compiler;

impl Query for Compiler {
    const NAME: &'static str = "Compiler";
    type Key = <super::Plan as Query>::Key;
    type Value = Toolchain;

    async fn compute(cx: &mut Cx<'_>, (root, request, _): &Self::Key) -> Result<Toolchain, Failure> {
        Ok((*request.toolchain(cx, root).await?).clone())
    }
}

/// Each root crate kind but `fuzz`, which only a profile of its own checks. A required context takes each one, because
/// an invariant merges each consumer.
pub(crate) const KINDS: [CrateKind; 7] = [
    CrateKind::Lib,
    CrateKind::Bin,
    CrateKind::Test,
    CrateKind::Bench,
    CrateKind::Example,
    CrateKind::Cdylib,
    CrateKind::Staticlib,
];

/// One policy context. Planning supplies its units and their feature causes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Context {
    /// `none`, `default`, `all`, or `feature:` and the name of each feature of the set, with a comma between two.
    pub name: String,
    /// The existing planner request. Policy contexts run in check mode.
    pub request: Request,
    /// Whether it turns on what the default features turn on. The `test` check of `sr ci` then runs its tests.
    pub default: bool,
    /// Whether `sr ci` also runs the tests of the package in it, as `test-features` names it.
    pub tested: bool,
}

impl Context {
    /// The context for people: its package and its policy label, then the target that it names, and `(isolated)` for an
    /// isolated request, or the `rust-version` of an MSRV context.
    #[must_use]
    pub fn label(&self) -> String {
        let target = (self.request.target.as_ref()).map_or_else(String::new, |target| format!(" on {target}"));
        let kind = match (&self.request.msrv, self.request.isolated) {
            (Some(bound), _) => format!(" (msrv {bound})"),
            (None, true) => " (isolated)".to_owned(),
            (None, false) => String::new(),
        };
        format!("{}: {}{target}{kind}", self.request.packages[0], self.name)
    }

    /// Each feature that the request of the context names. [`contexts`] makes each context, so its request holds the
    /// names: no context comes from a key of the state.
    #[must_use]
    pub fn features(&self) -> &[String] {
        self.request.features.items.as_deref().unwrap_or_default()
    }
}

/// Derives the declared feature contexts without resolution, toolchain probes, or compiler work: those of `[policy]
/// features`, then each other one of `test-features`.
/// Publishable packages also get isolated requests. Ordinary edit requests remain separate.
///
/// # Errors
///
/// An invalid retained package or feature policy.
pub fn contexts(project: &Project, target: Option<&str>) -> Result<Vec<Context>, Failure> {
    let base = Request {
        target: target.map(str::to_owned),
        kinds: KINDS.to_vec(),
        once: true,
        ..Request::default()
    };
    let mut contexts = Vec::new();
    for package in &project.packages {
        let package = package.decode()?;
        let names = project.names.read();
        let mut selected = declared((&package, &names), &FeaturePolicy::Mode("default"), &base)?;
        let default = enabled((&package, &names), &base);
        for context in &mut selected {
            context.default = enabled((&package, &names), &context.request) == default;
        }
        if publishable(&package) {
            let isolated = selected.iter().map(|context| {
                let mut context = context.clone();
                context.request.isolated = true;
                context
            });
            contexts.extend(isolated);
        }
        contexts.append(&mut selected);
    }
    Ok(contexts)
}

/// Each context that the `[policy]` of `package` names once: those of `features`, or of `absent` with no such key, then
/// each other one of `test-features`. Each request is `base` with the features of its context.
///
/// # Errors
///
/// An invalid feature policy.
pub(crate) fn declared(
    (package, names): (&Package, &Interner),
    absent: &FeaturePolicy,
    base: &Request,
) -> Result<Vec<Context>, Failure> {
    let policy = package.feature_policy.as_ref().unwrap_or(absent);
    let mut selected = expand((package, names), policy, base)?;
    if let Some(policy) = &package.test_policy {
        for mut context in expand((package, names), policy, base)? {
            context.tested = true;
            match selected.iter_mut().find(|known| known.name == context.name) {
                Some(known) => *known = context,
                None => selected.push(context),
            }
        }
    }
    Ok(selected)
}

/// What the features of `request` turn on in `package`. The name `default` itself turns on nothing.
pub(crate) fn enabled<'n>((package, names): (&Package, &'n Interner), request: &'n Request) -> FastSet<Entry<&'n str>> {
    let all = package.features.iter().filter(|_| request.all_features);
    let listed = request.features.items.as_deref().unwrap_or_default();
    let start = (all.map(|feature| names.text(feature.name)))
        .chain(listed.iter().map(String::as_str))
        .chain(request.default_features.then_some("default"));
    let mut enabled = package.enabled(names, start);
    enabled.remove(&Entry::Feature("default"));
    enabled
}

/// Each context of `policy` once: the request `base` for `package` with the features of the context.
fn expand(
    (package, names): (&Package, &Interner),
    policy: &FeaturePolicy,
    base: &Request,
) -> Result<Vec<Context>, Failure> {
    let context = |label: &str, features: Vec<String>, all_features, default_features| Context {
        name: label.to_owned(),
        request: Request {
            packages: vec![names.text(package.name).to_owned()],
            features: Listed::new(features),
            all_features,
            default_features,
            ..base.clone()
        },
        default: false,
        tested: false,
    };
    let set = |names: Vec<String>| context(&format!("feature:{}", names.join(",")), names, false, false);
    let mode = |mode: &str| -> Result<Vec<Context>, Failure> {
        Ok(match mode {
            "none" => vec![context("none", Vec::new(), false, false)],
            "default" => vec![context("default", Vec::new(), false, true)],
            "all" if !package.feature_groups.is_empty() => {
                vec![context("all", all(package, names), false, false)]
            }
            "all" => vec![context("all", Vec::new(), true, false)],
            "each" => {
                let mut selected = vec![context("none", Vec::new(), false, false)];
                if package
                    .features
                    .iter()
                    .any(|feature| names.text(feature.name) == "default")
                {
                    selected.push(context("default", Vec::new(), false, true));
                }
                selected.extend(package.features.iter().filter_map(|feature| {
                    let name = names.text(feature.name);
                    (name != "default").then(|| set(vec![name.to_owned()]))
                }));
                selected
            }
            _ => {
                return Err(vec![Diagnostic::error(
                    "SR1003",
                    format!("unknown feature policy `{mode}`"),
                )]);
            }
        })
    };
    let entries = match policy {
        FeaturePolicy::Mode(name) => return mode(name),
        FeaturePolicy::List(entries) => entries,
    };
    let (mut selected, mut seen) = (Vec::new(), FastSet::default());
    for entry in entries {
        match entry.first().and_then(|name| name.strip_prefix("mode:")) {
            Some(name) => selected.extend(mode(name)?),
            None => {
                // One set has one label, in each order of its features.
                let mut names = entry.clone();
                names.sort_unstable();
                selected.push(set(names));
            }
        }
    }
    selected.retain(|context| seen.insert(context.name.clone()));
    Ok(selected)
}

/// Each feature of `package`, and of each exclusive group only the first one.
fn all(package: &Package, names: &Interner) -> Vec<String> {
    let others: FastSet<_> = (package.feature_groups.iter())
        .flat_map(|(_, members)| members.iter().skip(1))
        .collect();
    (package.features.iter())
        .filter(|feature| !others.contains(&feature.name))
        .map(|feature| names.text(feature.name).to_owned())
        .collect()
}

/// The contexts of the check `targets` of `sr ci`: on each target of `[toolchain] targets`, the crates that users build
/// of each package, with the feature sets of its `[policy.targets]`, else with its default features.
///
/// # Errors
///
/// An invalid retained package or feature policy. SR1003 for an entry of `[policy.targets]` that names no target of the
/// project.
pub fn targets(project: &Project, _: Option<&str>) -> Result<Vec<Context>, Failure> {
    let listed = (project.settings.toolchain.as_ref()).map_or(&[][..], |toolchain| &toolchain.targets);
    let (mut contexts, mut errors) = (Vec::new(), Vec::new());
    for package in &project.packages {
        let package = package.decode()?;
        let names = project.names.read();
        for (target, _) in &package.target_policy {
            if target != "*" && !listed.contains(target) {
                let name = names.text(package.name);
                let message = format!(
                    "`[policy.targets]` of package `{name}` names `{target}`, which is no target of the project"
                );
                errors.push(
                    Diagnostic::error("SR1003", message).help("add it to `[toolchain] targets`, or remove the entry"),
                );
            }
        }
        let base = Request {
            kinds: KINDS.into_iter().filter(|kind| !kind.dev()).collect(),
            once: true,
            ..Request::default()
        };
        if !package.crates.iter().any(|krate| base.kinds.contains(&krate.kind)) {
            continue;
        }
        for target in listed {
            let stated = |name: &str| (package.target_policy.iter()).find(|(target, _)| target == name);
            let policy = stated(target).or_else(|| stated("*"));
            let base = Request {
                target: Some(target.clone()),
                ..base.clone()
            };
            let policy = policy.map_or(&FeaturePolicy::Mode("default"), |(_, policy)| policy);
            contexts.extend(expand((&package, &names), policy, &base)?);
        }
    }
    match errors.is_empty() {
        true => Ok(contexts),
        false => Err(errors),
    }
}

/// `request`, a doc request that names no feature, with the features that docs.rs gives the page of each root package
/// ([`Package::page`]). So a local page shows the items of the public page. With no such table in a root package, the
/// request stays, and it shares its plan with `sr check`.
///
/// # Errors
///
/// An invalid retained package.
pub(crate) fn paged(project: &Project, request: Request) -> Result<Request, Failure> {
    let (mut named, mut stated) = (Vec::new(), false);
    for package in &project.packages {
        let package = package.decode()?;
        let names = project.names.read();
        let name = names.text(package.name);
        if !request.packages.is_empty() && !request.packages.iter().any(|root| root == name) {
            continue;
        }
        let page = package.page();
        stated |= page.is_some();
        let page = page.unwrap_or_default();
        let mut features = page.features;
        if page.all_features {
            features.extend(all(&package, &names));
        } else if !page.no_default_features && package.features.iter().any(|one| names.text(one.name) == "default") {
            features.push("default".to_owned());
        }
        // `x/f` names a feature of a dependency, as it does on the command line.
        named.extend(features.into_iter().map(|feature| match feature.contains('/') {
            true => feature,
            false => format!("{name}/{feature}"),
        }));
    }
    Ok(match stated {
        true => Request {
            features: Listed::new(named),
            default_features: false,
            ..request
        },
        false => request,
    })
}

/// The MSRV context of each policy context of each package that states `rust-version`: its request with
/// the exact stable compiler of that release, in check mode, over the crates that users build. It takes only what it
/// enables, so no feature that another member enables hides a missing one. It derives no resolution and runs no
/// compiler.
///
/// # Errors
///
/// An invalid retained package or feature policy. SR4021 for each package whose edition needs a newer rustc than its
/// `rust-version`, which no compile of that rustc reads, as Cargo refuses such a manifest at load.
pub fn minimums(project: &Project, target: Option<&str>) -> Result<Vec<Context>, Failure> {
    let (mut minimums, mut errors) = (Vec::new(), Vec::new());
    for (_, promise) in promises(project, target)? {
        match promise {
            Ok(mut contexts) => minimums.append(&mut contexts),
            Err(error) => errors.push(error),
        }
    }
    match errors.is_empty() {
        true => Ok(minimums),
        false => Err(errors),
    }
}

/// The MSRV contexts of one package, or the SR4021 that refuses each of them.
pub type Promise = Result<Vec<Context>, Diagnostic>;

/// Each package that states `rust-version`, by name in the order of the packages, with its MSRV contexts of
/// [`minimums`], or with its SR4021 when its edition needs a newer rustc than its `rust-version`.
///
/// # Errors
///
/// An invalid retained package or feature policy.
pub fn promises(project: &Project, target: Option<&str>) -> Result<Vec<(String, Promise)>, Failure> {
    let mut promises = Vec::new();
    for package in &project.packages {
        let package = package.decode()?;
        let Some(bound) = package.rust_version.as_deref().and_then(crate::resolve::release) else {
            continue;
        };
        let name = project.names.read().text(package.name).to_owned();
        let promise = unread_edition(&name, &package).map_or(Ok(Vec::new()), Err);
        promises.push((name, bound, promise));
    }
    let contexts = contexts(project, target)?
        .into_iter()
        .filter(|context| !context.request.isolated);
    for mut context in contexts {
        let Some((_, bound, Ok(minimums))) =
            (promises.iter_mut()).find(|(name, ..)| *name == context.request.packages[0])
        else {
            continue;
        };
        context.request.msrv = Some(bound.clone());
        context.request.isolated = true;
        context.request.kinds = KINDS.into_iter().filter(|kind| !kind.dev()).collect();
        minimums.push(context);
    }
    Ok(promises.into_iter().map(|(name, _, promise)| (name, promise)).collect())
}

/// SR4021 when the edition of the package `name` needs a newer rustc than its `rust-version`: the first release of
/// the edition comes after it ([`crate::project::Edition::first`]). Cargo refuses such a manifest at load. `None` for
/// a package that states no `rust-version`, and for edition 2015, which has no first release. Also `None` for a
/// `rust-version` at or after the first release of its edition. The read refuses a `rust-version` that this rule cannot
/// read (SR1003).
pub(crate) fn unread_edition(name: &str, package: &Package) -> Option<Diagnostic> {
    let text = package.rust_version.as_deref()?;
    let bound = crate::resolve::release(text)?;
    let edition = package.edition;
    let first = (edition.first()).filter(|first| crate::resolve::release(first).is_some_and(|first| bound < first))?;
    let message = format!(
        "edition `{}` of package `{name}` needs rustc {first}, and its `rust-version` is {text}",
        edition.as_str()
    );
    let help = format!("raise `rust-version` to {first}, or set an older `edition`");
    Some(Diagnostic::error("SR4021", message).help(help))
}

/// Whether the users of a registry can select the features of `package`: it names a registry, or it names none.
fn publishable(package: &Package) -> bool {
    package.publish.as_ref().is_none_or(|registries| !registries.is_empty())
}

/// The most contexts that one merged request of [`feature_requests`] takes. Its key holds the package name of each
/// one, and the digest of the features of them all (SR0013).
const MERGED: usize = 256;

/// The requests whose plans show each feature that a required context enables in a selected private member.
/// Only the contexts of the members that can reach such a member take part, because no other edge can enable its
/// features. An isolated context enables the same member features as its unified context, so it takes no part. Up to
/// `MERGED` contexts with equal default and all-feature settings merge into one request, which names the features of
/// each context with its package. A merged plan enables each feature of each of its contexts, so a feature that it
/// leaves off is off in each of them. Each merged request comes with the request of each of its contexts: two contexts
/// can enable two features of one exclusive group, so a merged request can fail to plan where each context plans.
///
/// # Errors
///
/// An invalid retained package.
pub fn feature_requests(
    project: &Project,
    contexts: &[Context],
    selected: &[String],
) -> Result<Vec<(Request, Vec<Request>)>, Failure> {
    let packages: Vec<_> = (project.packages.iter())
        .map(|package| package.decode())
        .collect::<Result<_, _>>()?;
    let names = project.names.read();
    let mut dependents: FastMap<&str, Vec<&str>> = FastMap::default();
    for package in &packages {
        for dep in &package.deps {
            if let Target::Member(member) = dep.target {
                let name = names.text(package.name);
                dependents.entry(names.text(member)).or_default().push(name);
            }
        }
    }
    let mut queue: Vec<&str> = (packages.iter())
        .filter(|package| !publishable(package))
        .map(|package| names.text(package.name))
        .filter(|name| selected.iter().any(|selected| selected == name))
        .collect();
    let mut reaching = FastSet::default();
    while let Some(name) = queue.pop() {
        if reaching.insert(name) {
            queue.extend(dependents.get(name).into_iter().flatten());
        }
    }
    // Each merged request, with the features that it names and the request of each of its contexts.
    let mut merged: Vec<(Request, Vec<String>, Vec<Request>)> = Vec::new();
    for context in contexts {
        let (package, request) = (&context.request.packages[0], &context.request);
        if request.isolated || !reaching.contains(package.as_str()) {
            continue;
        }
        let kind = (request.default_features, request.all_features);
        let open = (merged.iter()).rposition(|(merged, _, alone)| {
            alone.len() < MERGED && (merged.default_features, merged.all_features) == kind
        });
        let at = open.unwrap_or_else(|| {
            let empty = Request {
                packages: Vec::new(),
                ..request.clone()
            };
            merged.push((empty, Vec::new(), Vec::new()));
            merged.len() - 1
        });
        let (into, named, alone) = &mut merged[at];
        alone.push(request.clone());
        // The contexts of one package come one after another.
        if into.packages.last() != Some(package) {
            into.packages.push(package.clone());
        }
        named.extend(context.features().iter().map(|feature| format!("{package}/{feature}")));
    }
    let named = |(request, named, alone)| {
        let features = Listed::new(named);
        (Request { features, ..request }, alone)
    };
    Ok(merged.into_iter().map(named).collect())
}

/// What the required contexts show of the features of the selected private members.
#[derive(Debug)]
pub struct Features {
    /// Each feature that no required context enables, with its member: each is SR4019 ([`unused_feature`]).
    pub unused: Vec<(String, String)>,
    /// Each feature that only a build outside the required contexts can enable, with its member and the reason. The
    /// plans cannot show it, so it stays unverified and gets no SR4019.
    pub unverified: Vec<(String, String, &'static str)>,
}

/// The features of the private members that `selected` names, as the required contexts show them ([`Features`]).
/// `planned` holds the units of each required context of each member, so a dependency edge, a default, and a policy
/// context each count. A feature that a crate of the member requires counts too. A publishable member keeps each
/// feature, because its users can select one. A feature that the plans cannot show is unverified: one that the command
/// line enables in a member that no member depends on or in a member with a binary, or one that an entry under a
/// condition can enable on another target.
///
/// # Errors
///
/// An invalid retained package.
pub fn features(
    project: &Project,
    (planned, names): (&[&Units], &Names),
    selected: &[String],
) -> Result<Features, Failure> {
    // Decoding a package interns its names, so it comes before the read of those names.
    let packages: Vec<_> = (project.packages.iter())
        .map(|package| package.decode())
        .collect::<Result<_, _>>()?;
    let names = names.read();
    let enabled: FastSet<(&str, &str)> = (planned.iter().flat_map(|units| &units.units))
        .flat_map(|unit| (unit.features.iter()).map(|&(feature, _)| (unit.package, feature)))
        .map(|(package, feature)| (names.text(package), names.text(feature)))
        .collect();
    let unknown = unplanned(&packages, &names);
    let (mut unused, mut unverified) = (Vec::new(), Vec::new());
    for package in packages.iter().filter(|package| !publishable(package)) {
        let name = names.text(package.name);
        if !selected.iter().any(|selected| selected == name) {
            continue;
        }
        for feature in package.features.iter().map(|feature| names.text(feature.name)) {
            let required = (package.crates.iter())
                .any(|krate| krate.requires.iter().any(|required| names.text(*required) == feature));
            if feature == "default" || required || enabled.contains(&(name, feature)) {
                continue;
            }
            match unknown.get(&(name, feature)) {
                Some(&reason) => unverified.push((name.to_owned(), feature.to_owned(), reason)),
                None => unused.push((name.to_owned(), feature.to_owned())),
            }
        }
    }
    Ok(Features { unused, unverified })
}

/// SR4019, an error of the required check: the feature `feature` of the private member `package` is unused in each
/// required context ([`features`]).
#[must_use]
pub fn unused_feature((package, feature): &(String, String)) -> Diagnostic {
    let message = format!("feature `{feature}` of private package `{package}` is unused in every required context");
    Diagnostic::error("SR4019", message)
        .note("no dependency edge, default, or policy context enables it, and no crate requires it")
        .help("remove the feature, or add it to the feature policy of the package")
}

/// Each feature, with its member, that a build can enable where the plans of the required contexts do not show it, and
/// the reason: directly, or through the features and the entries that it enables in turn. The command line can enable
/// each feature of a member that no member depends on, such as a test suite or a benchmark, because no edge can. It can
/// enable each feature of a member with a binary too. An entry under a condition (`when`) can enable it on another
/// target. A feature that both can enable takes the reason of the command line.
fn unplanned<'a>(packages: &'a [Value<Package>], names: &'a Interner) -> FastMap<(&'a str, &'a str), &'static str> {
    let members: FastMap<&str, &Package> = (packages.iter())
        .map(|package| (names.text(package.name), &**package))
        .collect();
    // The features that `dep` asks of its member: each one that it names, and `default` unless it turns that off.
    let asks = |dep: &'a Dep, queue: &mut Vec<(&'a str, &'a str)>| {
        if let Target::Member(member) = dep.target {
            let spec = dep.spec();
            let default = spec.default_features.then_some("default");
            let features = spec.features.iter().map(|&feature| names.text(feature)).chain(default);
            queue.extend(features.map(|feature| (names.text(member), feature)));
        }
    };
    // `x/f` asks the feature `f` of the member of each entry `x`.
    let weak = |package: &'a Package, alias: &str, feature: &'a str, queue: &mut Vec<(&'a str, &'a str)>| {
        for dep in package.deps.iter().filter(|dep| names.text(dep.name) == alias) {
            asks(dep, queue);
            if let Target::Member(member) = dep.target {
                queue.push((names.text(member), feature));
            }
        }
    };
    let depended: FastSet<&str> = (packages.iter().flat_map(|package| &package.deps))
        .filter_map(|dep| match dep.target {
            Target::Member(member) => Some(names.text(member)),
            _ => None,
        })
        .collect();
    let (mut line, mut conditional) = (Vec::new(), Vec::new());
    for package in packages {
        let name = names.text(package.name);
        let binary = (package.crates.iter()).any(|krate| krate.kind == CrateKind::Bin);
        if binary || !depended.contains(name) {
            line.extend((package.features.iter()).map(|feature| (name, names.text(feature.name))));
        }
        let when = |dep: &Dep| dep.spec().when.is_some();
        for dep in package.deps.iter().filter(|dep| when(dep)) {
            asks(dep, &mut conditional);
        }
        for entry in package.features.iter().flat_map(|feature| feature.entries(names)) {
            if let Entry::Weak(alias, feature) = entry {
                let alias = alias.trim_end_matches('?');
                if (package.deps.iter()).any(|dep| names.text(dep.name) == alias && when(dep)) {
                    weak(package, alias, feature, &mut conditional);
                }
            }
        }
    }
    let mut unknown = FastMap::default();
    let reasons = [
        (line, "only the command line enables it"),
        (
            conditional,
            "only an entry under a condition enables it, on another target",
        ),
    ];
    for (mut queue, reason) in reasons {
        while let Some((member, feature)) = queue.pop() {
            let std::collections::hash_map::Entry::Vacant(vacant) = unknown.entry((member, feature)) else {
                continue;
            };
            vacant.insert(reason);
            let Some(&package) = members.get(member) else {
                continue;
            };
            let defined = (package.features.iter()).find(|defined| names.text(defined.name) == feature);
            for entry in defined.into_iter().flat_map(|feature| feature.entries(names)) {
                match entry {
                    Entry::Feature(next) | Entry::Implied(next) => queue.push((member, next)),
                    Entry::Dep(alias) => {
                        for dep in package.deps.iter().filter(|dep| names.text(dep.name) == alias) {
                            asks(dep, &mut queue);
                        }
                    }
                    Entry::Weak(alias, next) => weak(package, alias.trim_end_matches('?'), next, &mut queue),
                }
            }
        }
    }
    unknown
}

/// Each feature that `units` take from a dependency edge of a member outside the request: the domain context gives it
/// (`Cause::Domain`). An isolated request of the same context does not get it. `label` names the unified context.
#[must_use]
pub fn borrowed(units: &Units, names: &Interner, label: &str) -> Vec<String> {
    let mut borrowed = Vec::new();
    for unit in &units.units {
        for &(feature, cause) in &unit.features {
            if let Cause::Domain { from, dep } = cause {
                let note = format!(
                    "`{}` takes feature `{}` from entry `{}` of `{}` only in the unified context `{label}`",
                    names.text(unit.package),
                    names.text(feature),
                    names.text(dep),
                    names.text(from)
                );
                if !borrowed.contains(&note) {
                    borrowed.push(note);
                }
            }
        }
    }
    borrowed
}
