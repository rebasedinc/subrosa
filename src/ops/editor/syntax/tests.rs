//! Use the same byte account as file reads. A reservation consumes credits without allocating a large buffer.

use std::{
    path::Path,
    time::{Duration, Instant},
};

use super::{Action, B3, Edition, Error, Session, Snapshot, rt};

/// One shared draft must fit one input charge. A parser without workspace must refuse before parsing.
/// A stale reply must retain no source, table or output bytes after both documents close.
#[test]
fn last_reader_returns_syntax_and_answer_bytes() {
    crate::scratch::admission().unwrap();
    rt::Runtime::new().unwrap().run(async |runtime| {
        let session = Session::new(runtime);
        let path = Path::new("src/lib.rs");
        let mut first = session.open(path).unwrap();
        let mut second = session.open(path).unwrap();
        let draft = Snapshot {
            version: 1,
            bytes: b"fn f(){}",
            edition: Edition::E2024,
            expression: false,
            project: B3::of(b"crate"),
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        let account = runtime.buffers();
        let held = account.reserve(512 * 1024 * 1024 - draft.bytes.len()).unwrap();
        first.update(draft).unwrap();
        second.update(draft).unwrap();
        assert_eq!(
            first.request(Action::Syntax, deadline).await.unwrap_err(),
            Error::Limit("parser workspace")
        );
        drop((held, first));
        second.update(draft).unwrap();
        let format = Action::Format(rsc_fmt::Options::new(rsc_fmt::StyleEdition::E2024));
        let reply = second.request(format, deadline).await.unwrap();
        let mut engine = crate::engine::Engine::new(runtime, crate::engine::inputs::Variables::of_process());
        let mut inputs = super::Inputs::new(&mut engine, draft.project);
        let result = second.read(&reply, &mut inputs, draft, format, None).await.unwrap();
        assert!(
            matches!(result.result, super::ResultKind::Format(b"fn f() {}\n")),
            "{result:?}"
        );
        drop(second);
        let _all = account.reserve(512 * 1024 * 1024).unwrap();
        let mut reopened = session.open(path).unwrap();
        assert_eq!(reopened.update(draft), Err(Error::Limit("draft bytes")));
        assert_eq!(
            reopened
                .read(&reply, &mut inputs, draft, format, None)
                .await
                .unwrap_err(),
            Error::Stale
        );
    });
}
