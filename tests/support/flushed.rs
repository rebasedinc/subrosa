use std::path::Path;

/// Requires each operation to remove its flush mark before the test inspects the store.
pub(crate) fn flushed(store: &Path) {
    crate::scratch::wait_for_flushes(store, true).unwrap();
    match store.join("tmp").read_dir() {
        Ok(mut marks) => assert!(marks.next().is_none(), "the flush of an operation left its mark"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => panic!("cannot inspect the flush marks: {error}"),
    }
}
