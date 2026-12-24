//! Native structural checks use project discovery and the workspace state without a build plan.

use std::{collections::BTreeSet, path::Path, sync::Arc};

use super::query::{Answer, Build, Request, Session};
use crate::{
    diagnostic::Diagnostic,
    engine::{At, Value},
    project::lint::{
        Check, DEFINITIONS, Example, Report,
        catalog::{Packages, Settings},
        compare::{self, Comparison},
        krate,
    },
    sys::{fs::normal, rt},
};

pub(crate) async fn check(
    runtime: &rt::Context,
    request: &Request<'_>,
    file: Option<&str>,
    example: Option<Example>,
) -> Answer<Value<Vec<Report>>> {
    Session::found(runtime, request, async move |session, root| {
        let start = session.start_dir().to_path_buf();
        let selected = file
            .map(|file| {
                let path = normal(&start.join(file));
                path.strip_prefix(&root.dir).map(Path::to_owned).map_err(|_| {
                    vec![Diagnostic::error(
                        "SR8102",
                        format!("`{file}` is outside this workspace"),
                    )]
                })
            })
            .transpose()?;
        session
            .engine
            .get::<Check>(runtime, &((**root).clone(), selected, example))
            .await
    })
    .await
}

pub(crate) async fn catalog(
    runtime: &rt::Context,
    request: &Request<'_>,
) -> Answer<(Value<Packages>, Option<Arc<rt::Bytes>>)> {
    Session::found(runtime, request, async move |session, root| {
        let packages = session.engine.get::<Settings>(runtime, root).await?;
        let definitions = session.engine.read(runtime, &root.dir.join(DEFINITIONS)).await?;
        Ok((packages, definitions))
    })
    .await
}

pub(crate) async fn compare(
    runtime: &rt::Context,
    request: &Request<'_>,
    rules: &BTreeSet<&str>,
) -> Answer<(Vec<Comparison>, Vec<Diagnostic>)> {
    Session::found(runtime, request, async move |session, root| {
        compare::workspace(
            &mut At {
                engine: &mut session.engine,
                runtime,
            },
            root,
            rules,
        )
        .await
    })
    .await
}

/// What rsc finds in each crate of the last check. It starts no compiler. With `build`, the finished check, each crate
/// also has its comparison with the compile of that crate, when the compile reached its lints.
pub(crate) async fn crates(
    runtime: &rt::Context,
    request: &Request<'_>,
    build: Option<&Build>,
) -> Answer<Vec<(krate::Found, Option<krate::Compared>)>> {
    Session::found(runtime, request, async move |session, root| {
        let found = krate::reports(runtime, &mut session.engine, root).await?;
        let compared = |found: &krate::Found| {
            let build = build?;
            (found.report).compare(found.unit, &build.report, build.outcome.is_ok())
        };
        Ok((found.into_iter())
            .map(|found| {
                let compared = compared(&found);
                (found, compared)
            })
            .collect())
    })
    .await
}
