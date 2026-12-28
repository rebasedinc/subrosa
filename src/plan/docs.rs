//! The documented crates of a doc request: the root crates and each library that they link. The docs
//! hold one crate of each crate name, as Cargo chooses it. Each step has a class and the steps that it waits for.

use std::borrow::Cow;

use super::units::{Docs, Input, Place, Role, Unit, Units};
use crate::{
    diagnostic::Diagnostic,
    model::{BitSet, Id, Interner, Sym, hash::FastMap},
    project::CrateKind,
    toolchain::lower::{Lowering, Step, crate_name},
};

/// Each crate that the docs leave out for another crate, beside the crate that stays (SR4027).
type Left = Vec<(Id<Unit>, Id<Unit>)>;

/// The steps of the doc request `docs` of the plan `units`, in plan order, and the crates that rule 4 leaves out. The
/// rules take each crate of the context, so `-p` and `--no-deps` change no choice.
pub(crate) fn steps(units: &Units, lowering: &Lowering, names: &Interner, docs: &Docs) -> (Vec<Step>, Left) {
    let count = units.units.len();
    let crates: Vec<Cow<'_, str>> = (units.units.iter()).map(|u| crate_name(names.text(u.krate))).collect();
    let mut removed = undocumented(units, lowering);
    let mut roots = roots(units, lowering, names, (&crates, &removed));
    let named = |unit: Id<Unit>| docs.names(names.text(units.units[unit.index()].package));
    // One rustdoc writes the pages of a request: that of the project, or that of the first root crate when no root crate
    // takes the compiler of the project.
    let of = |unit: Id<Unit>| &units.units[unit.index()];
    let stays = roots
        .iter()
        .filter(|&root| named(root))
        .min_by_key(|&root| of(root).compiler);
    let mut apart = Left::new();
    if let Some(stays) = stays {
        let other = |&unit: &Id<Unit>| !lowering.one_compiler(of(unit), of(stays));
        apart.extend(
            roots
                .iter()
                .filter(|&root| named(root))
                .filter(other)
                .map(|root| (root, stays)),
        );
        for unit in Id::range(count).filter(other) {
            roots.remove(unit);
            removed.insert(unit);
        }
    }
    let mut documented = walk(units, roots.iter(), &removed);
    let mut left = one_for_each_name(units, lowering, &crates, &roots, &documented, &mut removed);
    left.extend(apart);
    if !documented.is_disjoint(&removed) {
        documented = walk(units, roots.iter(), &removed);
    }
    // The crates that the request documents: those that its root crates reach, or with `--no-deps` its root crates and
    // the library of the package of each, which a binary takes for its links (Cargo, `compute_deps_doc`).
    let starts = roots.iter().filter(|&root| named(root));
    let requested = match docs.deps {
        true if docs.packages.is_empty() => Cow::Borrowed(&documented),
        true => Cow::Owned(walk(units, starts, &removed)),
        false => {
            let mut requested = BitSet::new(count);
            for root in starts {
                requested.insert(root);
                for input in &units.units[root.index()].inputs {
                    if let Input::Link { unit: library, .. } = *input
                        && lowering.package[library.index()] == lowering.package[root.index()]
                        && documented.contains(library)
                    {
                        requested.insert(library);
                    }
                }
            }
            Cow::Owned(requested)
        }
    };
    // A crate of the store whose each input is of the store too gives a shared step. Units follow their inputs.
    let mut stored = vec![false; count];
    for (at, u) in units.units.iter().enumerate() {
        stored[at] = matches!(u.place, Place::Store { .. } | Place::Git { .. })
            && u.inputs.iter().all(|input| stored[input.unit().index()]);
    }
    let order: Vec<_> = documented.iter().collect();
    let step_of: FastMap<&str, usize> = (order.iter().enumerate())
        .map(|(at, &unit)| (&*crates[unit.index()], at))
        .collect();
    // Name order: when the closure of one step holds the crate name of another step, the later of the two in plan order
    // waits for the earlier. Units follow their inputs, so each wait goes to an earlier step, and no wait closes a
    // cycle. A shared step waits for no local step.
    let mut after: Vec<Vec<u32>> = vec![Vec::new(); order.len()];
    for (at, &unit) in order.iter().enumerate() {
        for library in &units.libraries(unit.index()) {
            if let Some(&other) = step_of.get(&*crates[library.index()])
                && other != at
            {
                let (early, late) = (at.min(other), at.max(other));
                if (!stored[order[late].index()] || stored[order[early].index()])
                    && let Ok(early) = u32::try_from(early)
                {
                    after[late].push(early);
                }
            }
        }
    }
    let steps = (order.iter().zip(after))
        .map(|(&unit, mut after)| {
            after.sort_unstable();
            after.dedup();
            let shared = stored[unit.index()];
            let root = roots.contains(unit) && named(unit);
            Step {
                unit,
                shared,
                requested: if shared { docs.deps } else { requested.contains(unit) },
                private: root && (docs.private || units.units[unit.index()].kind == CrateKind::Bin),
                after,
            }
        })
        .collect();
    (steps, left)
}

fn undocumented(units: &Units, lowering: &Lowering) -> BitSet<Unit> {
    let mut undocumented = BitSet::new(units.units.len());
    for unit in Id::range(units.units.len()) {
        let u = &units.units[unit.index()];
        let package = &lowering.abi[lowering.package[unit.index()] as usize];
        if u.role == Role::Lint || package.undocumented.contains(&(u.kind, u.krate)) {
            undocumented.insert(unit);
        }
    }
    undocumented
}

/// The root crates that `sr doc` documents: each root crate of the plan, which holds the library and the binaries of
/// each root package (`Request::documented`). A crate with `doc = false` is no root crate. The docs leave out a binary
/// with the crate name of a library of its package, as Cargo does (`filter_default_targets`).
fn roots(
    units: &Units,
    lowering: &Lowering,
    names: &Interner,
    (crates, undocumented): (&[Cow<'_, str>], &BitSet<Unit>),
) -> BitSet<Unit> {
    let mut roots = BitSet::new(units.units.len());
    for &root in units.roots.iter().filter(|&&root| !undocumented.contains(root)) {
        let declared = &lowering.abi[lowering.package[root.index()] as usize].crates;
        let library = |&(kind, name): &(CrateKind, Sym)| {
            kind.is_library() && crate_name(names.text(name)) == crates[root.index()]
        };
        if !(units.units[root.index()].kind == CrateKind::Bin && declared.iter().any(library)) {
            roots.insert(root);
        }
    }
    roots
}

/// Each library that `starts` reaches through the libraries that it links, with `starts`, and none of `removed`.
fn walk(units: &Units, starts: impl IntoIterator<Item = Id<Unit>>, removed: &BitSet<Unit>) -> BitSet<Unit> {
    let mut seen = BitSet::new(units.units.len());
    let mut stack: Vec<Id<Unit>> = starts.into_iter().collect();
    while let Some(unit) = stack.pop() {
        if removed.contains(unit) || !seen.insert(unit) {
            continue;
        }
        for input in &units.units[unit.index()].inputs {
            if let Input::Link { unit: library, .. } = *input {
                stack.push(library);
            }
        }
    }
    seen
}

/// Remove competing crates with the same name. Apply Cargo's `remove_duplicate_doc` rules, then rule 4.
/// Return the pairs that need a warning under rule 4.
fn one_for_each_name(
    units: &Units,
    lowering: &Lowering,
    crates: &[Cow<'_, str>],
    roots: &BitSet<Unit>,
    all: &BitSet<Unit>,
    removed: &mut BitSet<Unit>,
) -> Left {
    let mut groups: FastMap<&str, Vec<Id<Unit>>> = FastMap::default();
    for unit in all {
        groups.entry(&crates[unit.index()]).or_default().push(unit);
    }
    let version = |unit: Id<Unit>| lowering.abi[lowering.package[unit.index()] as usize].version.as_deref();
    let source = |unit: Id<Unit>| {
        let u = &units.units[unit.index()];
        let source = match u.place {
            Place::Member | Place::Path => u.dir,
            Place::Store { identity, .. } => identity,
            Place::Git { cargo, .. } => cargo,
        };
        (u.package, source, u.role == Role::Host)
    };
    let mut left = Vec::new();
    for group in groups.into_values().filter(|group| group.len() > 1) {
        // Rules 1 to 3 keep roots and drop host units and older versions from the same source and role.
        for &unit in &group {
            if !roots.contains(unit)
                && (units.units[unit.index()].role == Role::Host
                    || group
                        .iter()
                        .any(|&other| source(other) == source(unit) && version(other) > version(unit)))
            {
                removed.insert(unit);
            }
        }
        // Rule 4 keeps the first member, or the first remaining crate in plan order.
        let stays = group.iter().copied().filter(|&unit| !removed.contains(unit));
        if let Some(kept) = stays.min_by_key(|unit| !units.units[unit.index()].member()) {
            for unit in group {
                if unit != kept && removed.insert(unit) {
                    left.push((unit, kept));
                }
            }
        }
    }
    left.sort_unstable_by_key(|&(unit, _)| unit.index());
    left
}

/// The warning SR4027 for each crate that the docs leave out for another crate: one of its name, or one of another
/// compiler. Cargo warns of the same collision of names, and documents both crates into one directory. Rule 4 leaves out
/// the crate of a member only for another member, so only then can the user rename one of the two.
pub(crate) fn collisions(units: &Units, lowering: &Lowering, names: &Interner) -> Vec<Diagnostic> {
    let label = |unit: Id<Unit>| {
        let u = &units.units[unit.index()];
        let version = lowering.version(unit.index());
        format!("`{}` of `{} {version}`", names.text(u.krate), names.text(u.package))
    };
    (lowering.left.iter())
        .map(|&(gone, kept)| {
            let warning = Diagnostic::warning("SR4027", format!("the docs leave out the crate {}", label(gone)));
            let (own, other) = (&units.units[gone.index()], &units.units[kept.index()]);
            if !lowering.one_compiler(own, other) {
                return warning
                    .note(format!(
                        "another compiler builds the crate {}, and the doc directory holds the pages of one `rustdoc`",
                        label(kept)
                    ))
                    .help(format!("run `sr doc -p {}` to write its docs", names.text(own.package)));
            }
            let warning = warning.note(format!(
                "the crate {} has the same crate name, and the doc directory holds one crate of each name",
                label(kept)
            ));
            match units.units[gone.index()].member() {
                true => warning.help("rename one of the two crates, or give one of them `doc = false`"),
                false => warning,
            }
        })
        .collect()
}
