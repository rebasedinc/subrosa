//! subrosa: a Rust build and package manager.
//!
//! The library holds every capability. `src/main.rs` only gives the command
//! line to [`cli`]. `ARCHITECTURE.md` tells where each concept lives.

pub mod cli;
pub mod diagnostic;
pub mod digest;
pub mod engine;
pub mod evidence;
pub mod exec;
pub mod format;
pub mod model;
pub mod ops;
pub mod plan;
pub mod project;
pub mod resolve;
pub mod source;
pub mod store;
pub mod sys;
pub mod toolchain;
pub mod vcs;
pub mod view;

/// The library name used by shared test support.
#[cfg(test)]
extern crate self as subrosa;

#[cfg(test)]
#[path = "../tests/support/pinned.rs"]
mod pinned;

#[cfg(test)]
#[path = "../tests/support/code.rs"]
mod code;

#[cfg(test)]
#[path = "../tests/support/scratch.rs"]
mod scratch;

#[cfg(test)]
#[cfg(unix)]
#[path = "../tests/support/alone.rs"]
mod alone;

#[cfg(test)]
#[path = "../tests/support/refusing.rs"]
mod refusing;

#[cfg(test)]
#[path = "../tests/support/origin.rs"]
mod test_origin;

/// The graph budget for unit tests that run without an engine.
#[cfg(test)]
fn graph() -> sys::rt::Budget {
    sys::rt::Runtime::new()
        .unwrap()
        .run(async |runtime| runtime.graph().clone())
}

/// Version of this build of subrosa.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The commit of `HEAD` of the checkout that built this subrosa, from the entry `SR_REVISION` of the root `[env]`.
/// `None` for a build of Cargo, which reads no such entry, and for a checkout with no commit.
#[cfg(not(debug_assertions))]
pub const REVISION: Option<&str> = option_env!("SR_REVISION");

/// A build with debug assertions reads no revision. Else each commit compiles this crate again, and runs each test
/// again.
#[cfg(debug_assertions)]
pub const REVISION: Option<&str> = None;

/// The name of the product, in prose and in the version line.
pub const NAME: &str = "subrosa";

/// The repository of subrosa, which serves its releases.
pub const REPOSITORY: &str = "https://github.com/rebasedinc/subrosa";

/// The name of the program. The `[[bin]]` table of `Cargo.toml` gives the binary this name.
pub const PROGRAM: &str = "sr";

/// The file name of each manifest of a project.
pub const MANIFEST: &str = "subrosa.toml";

/// The file name of the lock of the default domain. [`resolve::file`] names the lock of each domain.
pub const LOCK: &str = "subrosa.lock";
