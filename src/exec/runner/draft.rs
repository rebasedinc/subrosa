//! The native test processes of a draft: the write rule that each one takes, and the watch that reads each write that
//! the host refused it.

use crate::{
    diagnostic::Diagnostic,
    engine::inputs::Candidate,
    exec::{
        action::{self, Exec},
        trace,
    },
    store::Operation,
    sys::{process::ProcessSpec, rt},
};
use std::{cell::RefCell, io, path::PathBuf, sync::Arc};

/// The watch of the native test processes of one run unit of a draft.
///
/// The kernel keeps the saved workspace read-only to a test, which writes below it only the private copy and the store
/// ([`ProcessSpec::keeps`]). A test can handle a refused write and pass. So each process runs under the tracer, and a
/// refused write below the saved workspace gives SR5038 in place of a verdict.
///
/// The tracer does not enter a protected program of the host, such as `/bin/sh` on macOS. The kernel refuses its write
/// too, but no record shows it.
pub(super) struct Draft {
    /// The tracer of the build, and the operation whose directory holds the records of each process. `None` when the
    /// build has none. Then no process starts.
    traced: Option<(Arc<trace::Tracer>, Arc<Operation>)>,
    /// The run unit in a sentence.
    unit: String,
    /// SR5038 of the first process that the host refused such a write.
    refused: RefCell<Option<Diagnostic>>,
}

impl Draft {
    /// The watch of the run unit `unit`. `spec` takes the write rule, and each process of the run unit starts from a
    /// copy of it.
    pub(super) fn new((exec, view): (&Exec<'_>, &Candidate), spec: &mut ProcessSpec, unit: String) -> Self {
        spec.keeps = vec![view.saved.clone()];
        spec.writes = vec![exec.root.clone(), exec.store.root().to_path_buf()];
        let traced = match (&exec.tracer, &exec.operation) {
            (trace::Tracing::Ready(Some(tracer)), Some(operation)) => Some((Arc::clone(tracer), Arc::clone(operation))),
            _ => None,
        };
        Self {
            traced,
            unit,
            refused: RefCell::default(),
        }
    }

    /// `spec` as the watch runs it, with the prefix of its records. A process with a trace of its own keeps that
    /// trace. Each other process gets the tracer, and keeps its temporary directory. Its records take a new
    /// directory, so their read lists no record of another process.
    ///
    /// # Errors
    ///
    /// The build has no tracer, or the directory cannot be made. The process then does not start.
    pub(super) async fn traced(&self, runtime: &rt::Context, spec: &ProcessSpec) -> io::Result<(ProcessSpec, PathBuf)> {
        let Some((tracer, operation)) = &self.traced else {
            return Err(io::Error::other("the build has no tracer for the tests of a draft"));
        };
        let mut run = spec.clone();
        if let Some(observation) = &spec.observation {
            return Ok((run, observation.prefix.clone()));
        }
        let dir = operation.report("draft");
        let made = dir.clone();
        runtime.blocking(0, move || std::fs::create_dir(made)).await?;
        let prefix = dir.join("r");
        run.observe(tracer.library(), &prefix);
        let env = tracer.env(&dir, (None, None), None);
        run.env.extend(
            env.into_iter()
                .filter(|(name, _)| name.to_str().is_none_or(|name| !trace::temporary(name))),
        );
        Ok((run, prefix))
    }

    /// Reads the records at `prefix` of the process `spec`, which ended. The watch keeps SR5038 for a write that the
    /// rule of `spec` refused. The read classifies at most [`trace::REFUSED`] paths. With that count, another refused
    /// write can exist, so the watch keeps SR5038 then too.
    pub(super) async fn read(&self, runtime: &rt::Context, spec: &ProcessSpec, prefix: PathBuf) {
        let (budget, writes, keeps) = (runtime.buffers().clone(), spec.writes.clone(), spec.keeps.clone());
        let read = move || {
            let paths = trace::refused(&prefix, &budget, |_| {});
            let ruled = action::refused(&paths, &writes, &keeps);
            (ruled.into_iter().next(), paths.len() == trace::REFUSED)
        };
        let message = match runtime.blocking(0, read).await {
            (Some(path), _) => format!("a run of {} could not write `{}`", self.unit, path.display()),
            (None, true) => format!(
                "the draft cannot check each write that the host refused a run of {}",
                self.unit
            ),
            (None, false) => return,
        };
        self.refused.borrow_mut().get_or_insert_with(|| {
            Diagnostic::error("SR5038", message)
                .note("a test of a draft writes no file of the saved workspace")
                .help("apply the edits in a separate worktree and run `sr test` there")
        });
    }

    /// SR5038 of the first process that the host refused such a write, when one exists.
    pub(super) fn refused(self) -> Option<Diagnostic> {
        self.refused.into_inner()
    }
}
