//! The shared integration test fixtures.

pub(super) mod cargo;
pub(super) mod git;
pub(super) mod json;
pub(super) mod origin;
pub(super) mod pinned;
pub(super) mod reaped;
pub(super) mod scratch;
#[cfg(unix)]
pub(super) mod terminal;

/// `stderr` with no SR5029 warning. The load of the machine decides when a command waits long enough for admission to
/// warn, so a check of the exact text of a command removes the warning first.
pub(super) fn unwaited(stderr: &str) -> String {
    let mut waiting = false;
    let kept = stderr.split_inclusive('\n').filter(|line| {
        waiting = line.starts_with("warning[SR5029]: ") || (waiting && line.starts_with("  = "));
        !waiting
    });
    kept.collect()
}

/// The profile, work counts, and other details of a build result for people. An omitted count is zero.
pub(super) fn build_outcome(line: &str) -> Option<String> {
    let (operation, ended) = line.split_once(" passed ")?;
    let mut profile = match operation.trim_end() {
        "build" | "check" | "doc" | "run" => "dev",
        "test" => "test",
        "bench" => "bench",
        "fuzz" => "fuzz",
        _ => return None,
    };
    let detail = ended.trim_start().split_once("  ").map_or("", |(_, detail)| detail);
    let mut compiled = "0";
    let mut reused = "0";
    let mut other = String::new();
    for part in detail.split(" · ").filter(|part| !part.is_empty()) {
        match part.split_once(' ') {
            Some(("profile", name)) => profile = name,
            Some((n, "unit compiled" | "units compiled")) => compiled = n,
            Some((n, "unit reused" | "units reused")) => reused = n,
            _ => {
                other.push_str(" · ");
                other.push_str(part);
            }
        }
    }
    Some(format!(
        "profile={profile} · {compiled} compiled, {reused} reused{other}"
    ))
}

/// `sr` in `dir`, with no variable but the admission that the tests of a checkout share ([`scratch::admission`]).
pub(super) fn sr(dir: impl AsRef<std::path::Path>) -> std::process::Command {
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_sr"));
    command
        .current_dir(dir)
        .env_clear()
        .envs([scratch::admission().unwrap()]);
    command
}
