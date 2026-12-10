//! The toolchain and tool contract.
//!
//! `cargo xtask tools-check` proves that the qualification environment selects
//! the pinned toolchain with each required component and the exact pinned
//! tools. It installs nothing, and it reports what it ignored. `cargo xtask
//! tools` installs or repairs the pinned tools and the old compiler.

use std::process::Command;

use crate::run::{
    RustcVersion, Toolchain, cargo, output, overrides, pinned_toolchain, probe, qualified, read, root, step,
};

/// The native gate tools: the installed crate, the Cargo
/// subcommand, and the exact version. The only authority for these pins.
pub(crate) const TOOLS: &[(&str, &str, &str)] = &[
    ("cargo-deny", "deny", "0.22.3"),
    ("cargo-nextest", "nextest", "0.9.152"),
];

/// The old stable compiler of the tests, which rustup installs with its
/// minimal profile. It is older than 1.79, which first records unused
/// externs, and it is a minimum compiler. The only
/// authority for this pin.
pub(crate) const OLD_RUSTC: &str = "1.78.0";

/// `cargo xtask tools`: installs every pinned tool that is missing or at
/// another version, from source with the pinned nightly and `--locked`. Then
/// it installs the old compiler through rustup when rustup does not have it.
/// The mutation audit needs only Nextest and cargo-mutants.
pub(crate) fn install(args: &[String]) -> Result<(), String> {
    let mutation = match args {
        [] => false,
        [mode] if mode == "mutation" => true,
        _ => return Err("usage: cargo xtask tools [mutation]".to_owned()),
    };
    let extra = mutation.then_some(("cargo-mutants", "mutants", crate::mutants::VERSION));
    for (krate, subcommand, version) in TOOLS
        .iter()
        .copied()
        .filter(|tool| !mutation || tool.1 == "nextest")
        .chain(extra)
    {
        if installed_version(subcommand).as_deref() == Some(version) {
            eprintln!("── {krate} {version}: installed");
            continue;
        }
        let exact = format!("={version}");
        // A cached binary can have no Cargo installation record. Replace it after the version check fails.
        step(
            &format!("install {krate} {version}"),
            &mut cargo(&[
                "install",
                krate,
                "--version",
                &exact,
                "--locked",
                "--force",
                "--profile",
                "release",
                "--quiet",
            ]),
        )?;
        if installed_version(subcommand).as_deref() != Some(version) {
            return Err(format!("{krate} did not report {version} after installation"));
        }
    }
    if mutation {
        return Ok(());
    }
    if old_rustc().as_deref() != Some(OLD_RUSTC) {
        step(
            &format!("install rustc {OLD_RUSTC}"),
            qualified(&mut crate::bench::installer(OLD_RUSTC)),
        )?;
    }
    check()
}

/// The version `cargo <subcommand> --version` reports, if it runs.
fn installed_version(subcommand: &str) -> Option<String> {
    version(&output(&mut cargo(&[subcommand, "--version"])).ok()?)
}

/// The version that the old compiler reports, if rustup has it.
fn old_rustc() -> Option<String> {
    version(&probe("rustup", &["run", OLD_RUSTC, "rustc", "--version"]).ok()?)
}

/// The second word of the first line of a version report.
fn version(text: &str) -> Option<String> {
    text.lines().next()?.split_whitespace().nth(1).map(str::to_owned)
}

pub(crate) fn run(args: &[String]) -> Result<(), String> {
    if let Some(unknown) = args.first() {
        return Err(format!("`tools-check` takes no arguments; got `{unknown}`"));
    }
    check()
}

pub(crate) fn check() -> Result<(), String> {
    eprintln!("── toolchain");
    let Toolchain {
        channel, components, ..
    } = pinned_toolchain()?;

    // What rust-toolchain.toml alone selects here: every other probe and
    // command runs with RUSTUP_TOOLCHAIN set to the same pin.
    let mut resolve = Command::new("rustup");
    resolve.args(["show", "active-toolchain"]).current_dir(root());
    let active = output(qualified(&mut resolve).env_remove("RUSTUP_TOOLCHAIN"))?;
    if !active.starts_with(&channel) || !active.contains("rust-toolchain.toml") {
        return Err(format!(
            "the active toolchain is `{active}`, not {channel} from rust-toolchain.toml"
        ));
    }
    let installed = probe("rustup", &["component", "list", "--installed", "--toolchain", &channel])?;
    let missing: Vec<&str> = components
        .iter()
        .map(String::as_str)
        // Host-specific components show as `name-<triple>`. `rust-src` shows as
        // `rust-src`.
        .filter(|component| {
            !installed.lines().any(|line| {
                (line.strip_prefix(*component)).is_some_and(|rest| rest.is_empty() || rest.starts_with('-'))
            })
        })
        .collect();
    if !missing.is_empty() {
        return Err(format!("{channel} is missing components: {}", missing.join(", ")));
    }

    let rustc = RustcVersion::query()?;
    let field = |name: &str| rustc.field(name).unwrap_or("?");
    eprintln!(
        "   {channel}: rustc {} ({}), host {}",
        field("release"),
        field("commit-hash").get(..9).unwrap_or("?"),
        field("host")
    );
    eprintln!("   {}", probe("cargo", &["-V"])?);
    eprintln!("   {}", probe("rustdoc", &["-V"])?);
    check_tools()?;
    report_ignored(&channel);
    Ok(())
}

/// Every tool is its pinned version, and `.config/nextest.toml` requires the
/// pinned cargo-nextest.
fn check_tools() -> Result<(), String> {
    let mut wrong = Vec::new();
    for &(krate, subcommand, version) in TOOLS {
        match installed_version(subcommand) {
            Some(found) if found == version => eprintln!("   {krate} {found}"),
            Some(found) => wrong.push(format!("{krate} is {found}, not {version}")),
            None => wrong.push(format!("{krate} {version} is not installed")),
        }
    }
    match old_rustc().as_deref() == Some(OLD_RUSTC) {
        true => eprintln!("   rustc {OLD_RUSTC} (the old compiler)"),
        false => wrong.push(format!("the old compiler rustc {OLD_RUSTC} is not installed")),
    }
    if !wrong.is_empty() {
        return Err(format!("{}; run `cargo xtask tools`", wrong.join("; ")));
    }
    let nextest = read(root().join(".config/nextest.toml"))?;
    let pinned = TOOLS
        .iter()
        .find(|(krate, ..)| *krate == "cargo-nextest")
        .map_or("", |tool| tool.2);
    if !nextest.contains(&format!("required = \"{pinned}\", recommended = \"{pinned}\"")) {
        return Err(format!(
            ".config/nextest.toml's nextest-version does not match cargo-nextest {pinned}"
        ));
    }
    Ok(())
}

/// Reports what qualification ignores from the environment and Cargo
/// configuration. Never fails: qualification overrides all of it.
fn report_ignored(channel: &str) {
    let mut overridden: Vec<String> = overrides()
        .filter(|name| std::env::var_os(name).is_some())
        .map(|name| name.to_string_lossy().into_owned())
        .collect();
    overridden.sort();
    // The rustup proxy sets RUSTUP_TOOLCHAIN to the pin itself. Report only a
    // value that would select something else.
    if let Some(value) = std::env::var_os("RUSTUP_TOOLCHAIN")
        && !value.to_string_lossy().starts_with(channel)
    {
        overridden.push(format!("RUSTUP_TOOLCHAIN={}", value.to_string_lossy()));
    }
    if !overridden.is_empty() {
        eprintln!("   ignoring from the environment: {}", overridden.join(", "));
    }
    let wrapper = probe(
        "cargo",
        &[
            "-Zunstable-options",
            "config",
            "get",
            "--format",
            "json-value",
            "build.rustc-wrapper",
        ],
    );
    if let Ok(wrapper) = wrapper.as_deref()
        && !wrapper.is_empty()
    {
        eprintln!("   ignoring build.rustc-wrapper = {wrapper} from Cargo configuration");
    }
}
