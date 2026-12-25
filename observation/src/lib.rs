//! The version of observation of `sr`. This package has its own build script, so an edit of a source that observes a
//! run compiles no tracer.

/// The version of observation: a digest of the code of the tracer, of the format of its records, and of the code that
/// reads them into observed sets. It enters the key of each result, so a result of another version never answers.
pub const OBSERVATION: u64 = match u64::from_str_radix(env!("SUBROSA_OBSERVATION"), 10) {
    Ok(version) => version,
    Err(_) => panic!("`build.rs` gives a decimal number"),
};
