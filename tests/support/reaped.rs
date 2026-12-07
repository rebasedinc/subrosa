/// A child of a test that is killed and reaped when the test fails first, so no `sr` outlives its test.
pub(crate) struct Reaped(pub(crate) Option<std::process::Child>);

impl Drop for Reaped {
    fn drop(&mut self) {
        if let Some(child) = &mut self.0 {
            drop(child.kill());
            drop(child.wait());
        }
    }
}
