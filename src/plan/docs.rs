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

/// Each crate that the docs leave out for another crate of its name, beside the crate that stays (SR4027).
type Left = Vec<(Id<Unit>, Id<Unit>)>;

/// The steps of the doc request `docs` of the plan `units`, in plan order, and the crates that rule 4 leaves out. The
/// rules take each crate of the context, so `-p` and `--no-deps` change no choice.
pub(crate) fn steps(units: &Units, lowering: &Lowering, names: &Interner, docs: &Docs) -> (Vec<Step>, Left) {
    let count = units.units.len();
    let crates: Vec<Cow<'_, str>> = (units.units.iter()).map(|u| crate_name(names.text(u.krate))).collect();
    let undocumented = undocumented(units, lowering);
    let roots = roots(units, lowering, names, (&crates, &undocumented));
    let (removed, left) = one_for_each_name(units, lowering, &crates, (&roots, undocumented));
    let documented = walk(units, roots.iter(), &removed);
    // The crates that the request documents: those that its root crates reach, or with `--no-deps` its root crates and
    // the library of the package of each, which a binary takes for its links (Cargo, `compute_deps_doc`).
    let named = |unit: Id<Unit>| docs.names(names.text(units.units[unit.index()].package));
    let starts: Vec<Id<Unit>> = roots.iter().filter(|&root| named(root)).collect();
    let requested = match docs.deps {
        true => walk(units, starts.iter().copied(), &removed),
        false => {
            let mut requested = BitSet::new(count);
            for &root in &starts {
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
            requested
        }
    };
    // A crate of the store whose each input is of the store too gives a shared step. Units follow their inputs.
    let mut stored = vec![false; count];
    for (at, u) in units.units.iter().enumerate() {
        stored[at] = matches!(u.place, Place::Store { .. } | Place::Git { .. })
            && u.inputs.iter().all(|input| match *input {
                Input::Link { unit, .. } | Input::File { unit, .. } | Input::Run(unit) | Input::Exe(unit) => {
                    stored[unit.index()]
                }
            });
    }
    let order: Vec<Id<Unit>> = Id::range(count).filter(|&unit| documented.contains(unit)).collect();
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
        if (lowering.abi[lowering.package[unit.index()] as usize].undocumented).contains(&(u.kind, u.krate)) {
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

/// The crates that the doc directory cannot hold: each crate of `undocumented`, and each crate for which another crate
/// of its name stays. The rules port `remove_duplicate_doc` of Cargo 0.100.0 (`src/ops/cargo_compile/mod.rs`), then
/// rule 4.
fn one_for_each_name(
    units: &Units,
    lowering: &Lowering,
    crates: &[Cow<'_, str>],
    (roots, undocumented): (&BitSet<Unit>, BitSet<Unit>),
) -> (BitSet<Unit>, Left) {
    let count = units.units.len();
    let all = walk(units, roots.iter(), &undocumented);
    let mut groups: FastMap<&str, Vec<Id<Unit>>> = FastMap::default();
    for unit in Id::range(count).filter(|&unit| all.contains(unit)) {
        groups.entry(&crates[unit.index()]).or_default().push(unit);
    }
    let version = |unit: Id<Unit>| lowering.abi[lowering.package[unit.index()] as usize].version.as_deref();
    let mut removed = undocumented;
    let mut left = Vec::new();
    for group in groups.into_values().filter(|group| group.len() > 1) {
        // Rule 1: a root crate never goes. Rule 2: each unit of the host role goes.
        let removable = |unit: &Id<Unit>| !roots.contains(*unit);
        let mut stays: Vec<Id<Unit>> = (group.iter().copied())
            .filter(|unit| !(removable(unit) && units.units[unit.index()].role == Role::Host))
            .collect();
        // Rule 3: of the crates of one package name, one source, and one role, each older version goes.
        if stays.len() > 1 {
            let source = |unit: Id<Unit>| {
                let u = &units.units[unit.index()];
                let source = match u.place {
                    Place::Member | Place::Path => u.dir,
                    Place::Store { identity, .. } => identity,
                    Place::Git { cargo, .. } => cargo,
                };
                (u.package, source, u.role == Role::Host)
            };
            let newest: Vec<_> = (stays.iter())
                .map(|&unit| {
                    (stays.iter().filter(|&&other| source(other) == source(unit)))
                        .map(|&other| version(other))
                        .max()
                        .flatten()
                })
                .collect();
            stays = (stays.iter().zip(newest))
                .filter(|&(unit, newest)| !removable(unit) || version(*unit) >= newest)
                .map(|(&unit, _)| unit)
                .collect();
        }
        // Rule 4: the crate of a member stays, then the first crate in plan order.
        if stays.len() > 1 {
            let member = (stays.iter().copied()).find(|unit| units.units[unit.index()].member());
            let kept = member.unwrap_or(stays[0]);
            left.extend(
                (stays.iter().copied())
                    .filter(|&unit| unit != kept)
                    .map(|unit| (unit, kept)),
            );
            stays = vec![kept];
        }
        for unit in group.into_iter().filter(|unit| !stays.contains(unit)) {
            removed.insert(unit);
        }
    }
    left.sort_unstable_by_key(|&(unit, _)| unit.index());
    (removed, left)
}

/// The warning SR4027 for each crate that the docs leave out for another crate of its name.
/// Cargo warns of the same collision, and documents both crates into one directory. Rule 4 leaves out the
/// crate of a member only for another member, so only then can the user rename one of the two.
pub(crate) fn collisions(units: &Units, lowering: &Lowering, names: &Interner) -> Vec<Diagnostic> {
    let label = |unit: Id<Unit>| {
        let u = &units.units[unit.index()];
        let version = lowering.version(unit.index());
        format!("`{}` of `{} {version}`", names.text(u.krate), names.text(u.package))
    };
    (lowering.left.iter())
        .map(|&(gone, kept)| {
            let warning =
                Diagnostic::warning("SR4027", format!("the docs leave out the crate {}", label(gone))).note(format!(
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
