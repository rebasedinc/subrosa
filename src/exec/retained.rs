//! Read-only evidence lookup through the action input and result owners.

use std::{path::PathBuf, sync::Arc};

use super::{
    action::{Access, Compiler},
    scope,
};
use crate::{
    diagnostic::Diagnostic,
    digest::{B3, Domain, Encoder},
    engine::{Cx, Failure, Query},
    evidence::{
        Coverage, Data, Fact, Kind, Known, Producer, Record,
        collected::{Collected, Damage},
    },
    format::rustc,
    model::Interner,
    plan::{Lowered, Plan, Request, Units},
    project::Root,
    store::{self, Recorded, Store},
    toolchain::{Basis, Lowering, Mode, Toolchain},
};

/// Current producer bindings for the units of a request. This query schedules no action. With `failed` in its key, a
/// check that failed and kept its facts is the producer of its unit: the editor reads those facts (task 14a, V4.2).
/// Without it, a failed check leaves its unit with no producer, so evidence names the failure.
#[derive(Debug)]
pub(crate) struct Retained;

impl Query for Retained {
    const NAME: &'static str = "Evidence";
    type Key = (Root, Request, (Mode, PathBuf, bool));
    type Value = Vec<Record>;

    async fn compute(
        cx: &mut Cx<'_>,
        (root, request, (mode, store, failed)): &Self::Key,
    ) -> Result<Self::Value, Failure> {
        let units = cx.get::<Plan>(&Plan::key(root, request, *mode)).await?;
        let lowering = cx.get::<Lowered>(&(root.clone(), request.clone(), *mode)).await?;
        let mut toolchains = Vec::with_capacity(lowering.compilers.len());
        for compiler in &lowering.compilers {
            toolchains.push(cx.get::<crate::toolchain::Find>(&compiler.selection).await?);
        }
        let compilers = (toolchains.iter())
            .map(|toolchain| Compiler::of(toolchain, (toolchain.rustc.clone(), toolchain.sysroot.clone())))
            .collect();
        let mut exec = scope(cx, (root, request, store), (&units, &lowering), compilers).await?;
        let mut records = records(&units, &exec.names.read());
        // Each producer comes before its consumers, and each build-script run after its compile.
        let inputs: Vec<_> = (0..lowering.len()).map(|index| lowering.needs(&units, index)).collect();
        let order = crate::plan::dependency_order(&inputs, |need| need.action as usize).map_err(|cycle| {
            let names = exec.names.read();
            let crates: Vec<_> = (cycle.into_iter())
                .map(|index| names.text(units.units[lowering.unit(index).0].krate))
                .collect();
            vec![Diagnostic::error(
                "SR4002",
                format!("the actions of {} form a cycle", crates.join(" → ")),
            )]
        })?;
        for index in order {
            let (unit, run) = lowering.unit(index);
            if exec.opaque_backend(index) {
                records[unit].missing = Some("backend".to_owned());
                continue;
            }
            let needs: Vec<_> = (inputs[index].iter())
                .filter(|need| exec.done[need.action as usize].is_none())
                .map(|need| {
                    let (producer, run) = lowering.unit(need.action as usize);
                    (units.units[producer].id, run)
                })
                .collect();
            if !needs.is_empty() {
                if !run {
                    records[unit].missing = Some("dependency".to_owned());
                    records[unit].needs = needs;
                }
                continue;
            }
            let Ok(reused) = exec.lookup(cx, (index, exec.invocation(index)), Access::Read).await? else {
                continue;
            };
            if reused.done.rejected && !failed {
                continue;
            }
            if run {
                records[unit].run = reused.done.found.as_deref().cloned().zip(Some(reused.done.dir.clone()));
            } else {
                bind(
                    &mut records[unit],
                    (&units, &exec.names.read(), unit),
                    (&toolchains[lowering.compiler_at(&units.units[unit])], &lowering),
                    (reused.key, reused.done.observed, reused.tree),
                );
            }
            // A failed check keeps its facts, and no consumer has a result of it.
            if reused.done.rejected {
                records[unit].missing.get_or_insert_with(|| "errors".to_owned());
            } else {
                exec.done[index] = Some(reused.done);
            }
        }
        Ok(records)
    }
}

/// Each unit starts without evidence until its compiler result validates.
fn records(units: &Units, names: &Interner) -> Vec<Record> {
    units
        .units
        .iter()
        .map(|unit| Record {
            unit: unit.id,
            package: names.text(unit.package).to_owned(),
            krate: names.text(unit.krate).to_owned(),
            target: names.text(unit.triple).to_owned(),
            producer: None,
            missing: Some("producer".to_owned()),
            needs: Vec::new(),
            run: None,
        })
        .collect()
}

/// Bind the compiler, backend and collector to the exact inputs and output of this unit.
fn bind(
    record: &mut Record,
    (units, names, unit): (&Units, &Interner, usize),
    (toolchain, lowering): (&Toolchain, &Lowering),
    (action, inputs, output): (B3, B3, B3),
) {
    if matches!(&toolchain.identity.basis, Basis::Local { manifest: None, .. }) {
        record.missing = Some("toolchain".to_owned());
    } else {
        let mut components = Encoder::new(Domain::Toolchain);
        let compiler = lowering.compiler(&units.units[unit]);
        components.digest(&compiler.identity);
        if let Some((_, facts)) = (compiler.facts.iter()).find(|(triple, _)| *triple == units.units[unit].triple)
            && let Some(library) = &facts.library
        {
            components.digest(&library.digest);
        }
        record.producer = Some(Producer {
            toolchain: components.finish(),
            compiler: "rustc".to_owned(),
            compiler_identity: compiler.identity,
            backend: lowering
                .backend(units, names, unit)
                .unwrap_or("toolchain-default")
                .to_owned(),
            backend_identity: lowering
                .backend_library(units, names, unit)
                .map_or(compiler.identity, |backend| backend.identity),
            collector: compiler.clippy.filter(|_| lowering.runs_clippy(unit)),
            action,
            inputs,
            output,
        });
        record.missing = None;
    }
}

/// The result that the check actually consumed. A replacement under the same key cannot supply its facts.
fn checked_result(store: &Store, workspace: &str, done: &super::Done) -> Option<(B3, Recorded)> {
    if done.run || done.rejected || done.impure.is_some() || done.dir.is_empty() {
        return None;
    }
    let key = store::key(&done.invocation, &done.observed);
    // A result that serves this workspace alone has no record under the plain key, whose read then fails.
    let (action, (owner, result)) = match store.read_with_owner(&key).ok().flatten() {
        Some(result) => (key, result),
        None => {
            let local = store::local(&key, workspace);
            (local, store.read_with_owner(&local).ok()??)
        }
    };
    if owner != done.invocation
        || result.publication_key(&owner, workspace) != Some(action)
        || result.dir != done.dir
        || result.artifacts != done.artifacts
        || result.diagnostics.iter().any(rustc::Reported::is_error)
    {
        return None;
    }
    Some((action, result))
}

impl Retained {
    /// A completed check already validated its compilers. Read each member result directly.
    /// An untracked prerequisite has no record of its own. Its actual output entered the compiler invocation.
    /// Keep this evidence out of the query graph. Another command must validate the whole chain.
    pub(crate) fn checked(
        store: &Store,
        workspace: &str,
        outcome: &super::Outcome,
        (units, names): (&Units, &Interner),
        compiler: (&Toolchain, &Lowering),
    ) -> Vec<Known> {
        records(units, names)
            .into_iter()
            .enumerate()
            .map(|(unit, mut record)| {
                let mut facts = Vec::new();
                if units.units[unit].member()
                    && let Some(Some(done)) = outcome.actions.get(unit)
                    && done.unit == record.unit
                    && let Some((action, result)) = checked_result(store, workspace, done)
                {
                    bind(
                        &mut record,
                        (units, names, unit),
                        compiler,
                        (action, done.observed, result.tree),
                    );
                    if record.producer.is_some() {
                        facts = rustc::facts(&result.diagnostics);
                    }
                }
                Known { record, facts }
            })
            .collect()
    }

    /// The facts of each record, from the result of its producer. A result that is gone or holds another output tree
    /// makes its producer missing work. So does a damaged facts file. A result of `held` with the same output tree gives
    /// its open facts again. The items of a failed check are partial. A check with a source error has no output tree, so
    /// its record names the blob of its facts. With no `held`, the request needs no item and no reference, so nothing
    /// reads a facts file.
    pub(crate) fn facts(store: &Store, records: Vec<Record>, held: Option<&[Known]>) -> Vec<Known> {
        records
            .into_iter()
            .map(|mut record| {
                let result = record.producer.as_ref().and_then(|producer| {
                    store
                        .read_result(&producer.action)
                        .ok()
                        .flatten()
                        .filter(|result| result.tree == producer.output)
                });
                if record.producer.is_some() && result.is_none() {
                    record.producer = None;
                    record.missing = Some("result".to_owned());
                }
                let output = |known: &Known| known.record.producer.as_ref().map(|producer| producer.output);
                // Each check with a source error has the same empty output tree, so a failed check reads its own facts.
                let failed = record.missing.is_some();
                let opened = (held.into_iter().flatten())
                    .find(|known| {
                        !failed
                            && output(known).is_some()
                            && output(known) == record.producer.as_ref().map(|p| p.output)
                    })
                    .and_then(Known::collected)
                    .cloned();
                let facts = result.map_or_else(Vec::new, |result| {
                    let action = record.producer.as_ref().map(|producer| producer.action);
                    let read = || held.and(action).and_then(|action| collected(store, &action, &result));
                    let collected = match opened.map(Ok).or_else(read) {
                        Some(Err(damage)) => {
                            record.producer = None;
                            record.missing = Some(format!("result: {damage}"));
                            return Vec::new();
                        }
                        collected => collected.and_then(Result::ok),
                    };
                    // A failed compile proves no lint coverage.
                    let mut facts = if failed {
                        Vec::new()
                    } else {
                        rustc::facts(&result.diagnostics)
                    };
                    if let Some(collected) = collected {
                        let items = if failed { Coverage::Partial } else { Coverage::Complete };
                        facts.extend([(Kind::Items, items), (Kind::References, Coverage::Partial)].map(
                            |(kind, coverage)| Fact {
                                kind,
                                coverage,
                                data: Data::Collected(Arc::clone(&collected)),
                            },
                        ));
                    }
                    facts
                });
                Known { record, facts }
            })
            .collect()
    }
}

/// The facts file of `result`, the result of `action`, when its check wrote one. The blob of a failed check has the
/// digest of its bytes as its name, and another file is in the output tree of the result.
fn collected(store: &Store, action: &B3, result: &Recorded) -> Option<Result<Arc<Collected>, Damage>> {
    let (file, holds) = if result.dir.is_empty() {
        let (_, blob) = result.artifacts.first()?;
        let file = store.blob_path(blob);
        let digest = crate::sys::fs::digest(&file);
        (file, digest.map(|digest| digest == *blob))
    } else {
        (Collected::find(&store.path(&result.dir))?, store.holds(result))
    };
    let opened = Collected::open(&file, holds);
    // A check reuses a result while its record and the list of its output stay. So a changed file goes with the record,
    // and the next check writes both again. It corrects no other damage: a failed read can end, and a wrong row comes
    // again. A file that does not go keeps its damage, which the next query names.
    if matches!(opened, Err(Damage::Changed)) {
        store.forget(action);
        crate::sys::fs::remove_protected(&file).unwrap_or_default();
    }
    Some(opened.map(Arc::new))
}
