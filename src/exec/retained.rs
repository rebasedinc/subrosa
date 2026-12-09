//! Read-only evidence lookup through the action input and result owners.

use std::path::PathBuf;

use super::{action::Access, scope};
use crate::{
    diagnostic::Diagnostic,
    digest::{Domain, Encoder},
    engine::{Cx, Failure, Query},
    evidence::{Known, Producer, Record},
    format::rustc,
    plan::{Lowered, Plan, Request},
    project::Root,
    store::Store,
    toolchain::{Basis, Mode},
};

/// Current producer bindings for the units of a request. This query schedules no action.
#[derive(Debug)]
pub(crate) struct Retained;

impl Query for Retained {
    const NAME: &'static str = "Evidence";
    type Key = (Root, Request, (Mode, PathBuf));
    type Value = Vec<Record>;

    async fn compute(cx: &mut Cx<'_>, (root, request, (mode, store)): &Self::Key) -> Result<Self::Value, Failure> {
        let units = cx.get::<Plan>(&Plan::key(root, request)).await?;
        let lowering = cx.get::<Lowered>(&(root.clone(), request.clone(), *mode)).await?;
        let toolchain = request.toolchain(cx, root).await?;
        let paths = (
            toolchain.rustc.clone(),
            toolchain.sysroot.clone(),
            toolchain.nightly(),
            toolchain.host.clone(),
        );
        let mut exec = scope(cx, (root, request, store), (&units, &lowering), paths).await?;
        let mut records: Vec<Record> = {
            let names = exec.names.read();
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
                })
                .collect()
        };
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
            if !run {
                if matches!(&toolchain.identity.basis, Basis::Local { manifest: None, .. }) {
                    records[unit].missing = Some("toolchain".to_owned());
                } else {
                    let mut components = Encoder::new(Domain::Toolchain);
                    components.digest(&lowering.toolchain);
                    if let Some((_, facts)) =
                        (lowering.facts.iter()).find(|(triple, _)| *triple == units.units[unit].triple)
                        && let Some(library) = &facts.library
                    {
                        components.bytes(library.archives.gzip.hash.as_bytes());
                    }
                    let collector = lowering.clippy.as_ref().filter(|_| lowering.runs_clippy(unit));
                    let names = exec.names.read();
                    records[unit].producer = Some(Producer {
                        toolchain: components.finish(),
                        compiler: "rustc".to_owned(),
                        compiler_identity: lowering.toolchain,
                        backend: lowering
                            .backend(&units, &names, unit)
                            .unwrap_or("toolchain-default")
                            .to_owned(),
                        backend_identity: lowering
                            .backend_library(&units, &names, unit)
                            .map_or(lowering.toolchain, |backend| backend.identity),
                        collector: collector.map(|clippy| clippy.driver),
                        action: reused.key,
                        inputs: reused.done.observed,
                        output: reused.tree,
                    });
                    records[unit].missing = None;
                }
            }
            exec.done[index] = Some(reused.done);
        }
        Ok(records)
    }
}

impl Retained {
    /// The facts of each record, from the result of its producer. A result that is gone or holds another output tree
    /// makes its producer missing work.
    pub(crate) fn facts(store: &Store, records: Vec<Record>) -> Vec<Known> {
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
                Known {
                    record,
                    facts: result.map_or_else(Vec::new, |result| rustc::facts(&result.diagnostics)),
                }
            })
            .collect()
    }
}
