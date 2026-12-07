use std::path::Path;

/// Whether the report line `message` comes from a file outside `fixture`, the scratch root of a test. Report lines
/// start with `<file>: …` or `` `<file>` is not imported``. Files outside the import root use absolute paths. The
/// root can be the real path of `fixture`, as the working directory gives it.
pub(crate) fn foreign(message: &str, fixture: &Path) -> bool {
    let file = match message.strip_prefix('`') {
        Some(rest) => rest.split('`').next(),
        None => message.split(": ").next(),
    };
    let file = Path::new(file.unwrap_or_default());
    let inside = file.starts_with(fixture) || fixture.canonicalize().is_ok_and(|real| file.starts_with(real));
    file.is_absolute() && !inside
}
