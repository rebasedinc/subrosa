//! Match one Clippy proposal to the edit that rsc proves on the same physical source. Never persist permission to write.

use std::{collections::BTreeMap, path::Path, sync::Arc};

use super::{
    krate::{self, CrateLint, Report},
    record::{self, Run},
};
use crate::{
    digest::B3,
    engine::{Reads, Value},
    format::rustc::{Edit, Reported, Span},
    plan::Units,
    project::Root,
    sys::fs::{normal, slashed},
    toolchain::Lowering,
};

/// One entry per affected compilation. An absent proof cannot authorize an edit.
pub(crate) type Checked = BTreeMap<usize, Option<Edits>>;

/// The findings of rsc for the crate of one compilation.
#[derive(Debug)]
pub(crate) struct Edits {
    unit: B3,
    invocation: B3,
    report: Value<Report>,
}

/// One exact proposal or the verified correction of a lost mutable borrow.
#[derive(Clone, Debug)]
pub(crate) enum Verified {
    Exact,
    Mutable(Arc<Correction>),
}

#[derive(Debug)]
pub(crate) struct Correction {
    pub(crate) original: String,
    pub(crate) edit: Edit,
}

/// Use the same selection for the check, replay and review. A driver proposal alone cannot establish safety.
pub(crate) fn required(report: &Reported) -> bool {
    report.code().and_then(risk).is_some() && !report.proposals().is_empty()
}

pub(crate) fn risk(code: &str) -> Option<&'static str> {
    Some(match code {
        "clippy::single_component_path_imports" => "deleting the import can break a qualified path or remove a comment",
        "clippy::get_first" => "the replacement can select another method or remove a comment",
        "clippy::get_last_with_len" => "the replacement can remove a length check, a panic or a receiver evaluation",
        "clippy::iter_next_slice" => {
            "the replacement can skip a bounds check, change mutability or select another method"
        }
        "clippy::iter_nth_zero" => "next can bypass a custom nth implementation or remove a comment",
        "clippy::iter_skip_next" | "clippy::filter_next" => {
            "borrowing the iterator can delay its destructor or change which methods run"
        }
        "clippy::iter_nth" | "clippy::iter_count" => {
            "the replacement can change the collection method, borrow or comments"
        }
        "clippy::bytes_count_to_len" | "clippy::bytes_nth" | "clippy::needless_as_bytes" => {
            "the replacement can change byte access or remove a comment"
        }
        "clippy::sliced_string_as_bytes" => "byte indexing can remove a UTF-8 boundary check",
        "clippy::iter_skip_zero" => "the replacement can skip the first item",
        "clippy::iterator_step_by_zero" => "a different step changes iteration",
        _ => return None,
    })
}

/// The findings for the crate of unit `index` in its compilation `(unit, invocation)`. `None` leaves each proposal for
/// review.
pub(crate) async fn check(
    reader: &mut impl Reads,
    root: &Root,
    plan: (&Units, &Lowering),
    store: &Path,
    (index, unit, invocation): (usize, B3, B3),
    script: impl Fn(u32) -> Option<Run>,
) -> Option<Edits> {
    // A build after the replayed one can replace the plan.
    plan.0.units.get(index).filter(|planned| planned.id == unit)?;
    let records = record::records(reader, root, plan, store, vec![index], &script)
        .await
        .ok()?;
    let inputs = krate::inputs(reader, root, plan, &records, index, &script)
        .await
        .ok()??;
    let report = reader.get::<CrateLint>(&(Arc::clone(&root.dir), inputs)).await.ok()?;
    Some(Edits {
        unit,
        invocation,
        report,
    })
}

impl Edits {
    /// Whether the compilation read each file of the crate as rsc did. A reexport in a file with no proposal can still
    /// change the edit in another file.
    pub(crate) fn matches(&self, unit: B3, invocation: B3, files: &[(String, B3)]) -> bool {
        let read: BTreeMap<&str, B3> = files.iter().map(|(path, digest)| (path.as_str(), *digest)).collect();
        let same = |path: &Path, digest| read.get(slashed(path).as_str()) == Some(digest);
        // The invocation names the output of the build script.
        let mut others = self.report.others.iter().filter(|(path, _)| path.is_relative());
        self.unit == unit
            && self.invocation == invocation
            && self.report.files.iter().all(|file| same(&file.path, &file.digest))
            && others.all(|(path, digest)| same(path, digest))
    }

    pub(crate) fn verify(&self, report: &Reported) -> Option<Verified> {
        let groups = report.proposals();
        let [group] = groups.as_slice() else { return None };
        let [edit] = group.as_slice() else { return None };
        let (code, primary) = (report.code()?, report.primary()?);
        let range = |span: &Span| Some((usize::try_from(span.start).ok()?, usize::try_from(span.end).ok()?));
        let (at, place) = (range(&primary)?, range(&edit.span)?);
        let path = normal(Path::new(&edit.span.file));
        let file = (self.report.files.iter()).find(|file| primary.file == edit.span.file && file.path == path)?;
        let hit = file.findings.iter().find(|hit| hit.rule == code && hit.range == at)?;
        let [(range, _, text)] = &hit.edits[..] else {
            return None;
        };
        let proved = hit.proved.as_ref().filter(|_| *range == place)?;
        if *proved == edit.replacement {
            return Some(Verified::Exact);
        }
        (*text == edit.replacement).then(|| {
            let mut edit = edit.clone();
            let original = std::mem::replace(&mut edit.replacement, proved.clone());
            Verified::Mutable(Arc::new(Correction { original, edit }))
        })
    }
}
