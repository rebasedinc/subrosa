//! `cargo xtask fixtures`: benchmark and test workspaces.
//!
//! - `generate --members N [--fanout F] [--features K] [--out DIR]` writes a
//!   deterministic workspace of `N` library crates. A native `subrosa.toml` is
//!   beside each `Cargo.toml`, so both tools build the same graph. Each crate
//!   depends on up to `F` earlier crates: mostly recent ones, sometimes a few
//!   shared hubs, as in real graphs. Each crate declares `K` features that
//!   enable optional dependencies. Some crates add target-specific
//!   dependencies, a binary, and an integration test. Each dependency is used,
//!   so lean-graph invariants hold.
//! - `cfg [--out DIR]` writes platform-condition differential fixtures.
//!   Records pinned Cargo results for each [`CONDITIONS`] entry on each [`TARGETS`] target, plus target `rustc --print cfg` facts.
//!   `tests/fixtures/cfg/SOURCE.md` describes the files.

use std::{
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use crate::run::{self, named, root, step, write};

pub(crate) fn run(args: &[String]) -> Result<(), String> {
    match args.first().map(String::as_str) {
        Some("generate") => generate_command(&args[1..]),
        Some("cfg") => cfg_command(&args[1..]),
        _ => Err(
            "usage: cargo xtask fixtures generate --members N [--fanout F] [--features K] [--out DIR]\n       \
                  cargo xtask fixtures cfg [--out DIR]"
                .to_owned(),
        ),
    }
}

/// Reads `--name value` pairs.
fn flags<'a>(args: &'a [String], known: &[&str]) -> Result<Vec<(&'a str, &'a str)>, String> {
    let mut out = Vec::new();
    let mut args = args.iter();
    while let Some(flag) = args.next() {
        let name = flag
            .strip_prefix("--")
            .filter(|name| known.contains(name))
            .ok_or_else(|| format!("unknown flag `{flag}`"))?;
        let value = args.next().ok_or_else(|| format!("`{flag}` needs a value"))?;
        out.push((name, value.as_str()));
    }
    Ok(out)
}

/// The last value of the flag `name`.
fn flag<'a>(flags: &[(&str, &'a str)], name: &str) -> Option<&'a str> {
    (flags.iter().rev())
        .find(|(flag, _)| *flag == name)
        .map(|&(_, value)| value)
}

fn number(flags: &[(&str, &str)], name: &str, default: usize) -> Result<usize, String> {
    flag(flags, name).map_or(Ok(default), |value| {
        value
            .parse()
            .map_err(|_| format!("--{name}: `{value}` is not a number"))
    })
}

/// The shape of a generated workspace.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Shape {
    pub(crate) members: usize,
    pub(crate) fanout: usize,
    pub(crate) features: usize,
}

impl Shape {
    /// The directory name, which encodes the shape.
    pub(crate) fn name(self) -> String {
        format!("ws-{}-f{}-k{}", self.members, self.fanout, self.features)
    }
}

fn generate_command(args: &[String]) -> Result<(), String> {
    let flags = flags(args, &["members", "fanout", "features", "out"])?;
    let shape = Shape {
        members: number(&flags, "members", 0)?,
        fanout: number(&flags, "fanout", 4)?,
        features: number(&flags, "features", 3)?,
    };
    if shape.members == 0 {
        return Err("--members is required".to_owned());
    }
    let out = flag(&flags, "out").map_or_else(|| root().join("target/fixtures").join(shape.name()), PathBuf::from);
    generate(shape, &out)?;
    eprintln!("wrote {} ({} members)", out.display(), shape.members);
    Ok(())
}

/// A small deterministic generator (xorshift64*), so fixtures are identical
/// on every machine.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn below(&mut self, bound: usize) -> usize {
        usize::try_from(self.next() % (bound.max(1) as u64)).unwrap_or(0)
    }
}

/// One generated crate. Every dependency index is below the member's own.
struct Member {
    deps: Vec<usize>,
    /// Dependencies enabled only by a feature.
    optional: Vec<usize>,
    /// Dependencies only on Unix.
    unix: Vec<usize>,
    has_bin: bool,
    has_test: bool,
}

pub(crate) fn name(index: usize) -> String {
    format!("m{index:05}")
}

pub(crate) fn generate(shape: Shape, out: &Path) -> Result<(), String> {
    let members = plan(shape);
    if out.exists() {
        fs::remove_dir_all(out).map_err(named(&out))?;
    }
    let mut root_manifest =
        String::from("[workspace]\nresolver = \"3\"\nmembers = [\"crates/*\"]\n\n[workspace.package]\n");
    root_manifest
        .push_str("version = \"0.1.0\"\nedition = \"2024\"\nlicense = \"MIT OR Apache-2.0\"\npublish = false\n");
    write(out.join("Cargo.toml"), &root_manifest)?;
    write(out.join("subrosa.toml"), "[workspace]\nmembers = [\"crates/*\"]\n")?;
    for (index, member) in members.iter().enumerate() {
        write_member(out, index, member, shape.features)?;
    }
    Ok(())
}

/// The members of a workspace of `shape`: a dependency graph seeded by the
/// shape alone, so every machine generates the same one.
fn plan(shape: Shape) -> Vec<Member> {
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15 ^ shape.members as u64);
    let hubs = (shape.members / 50).max(1);
    let mut members = Vec::with_capacity(shape.members);
    for index in 0..shape.members {
        let mut chosen: Vec<usize> = Vec::new();
        let wanted = if index == 0 {
            0
        } else {
            rng.below(shape.fanout.saturating_add(1)).min(index)
        };
        let recent = index.saturating_sub(20);
        // Preserve seeded choices. After repeated draws, visit each eligible dependency once.
        let mut candidates = (0..wanted.saturating_mul(16))
            .map(|_| {
                if rng.below(4) == 0 {
                    rng.below(hubs.min(index))
                } else {
                    index - 1 - rng.below(index.min(20))
                }
            })
            .chain(0..hubs.min(recent))
            .chain(recent..index);
        while chosen.len() < wanted
            && let Some(candidate) = candidates.next()
        {
            if !chosen.contains(&candidate) {
                chosen.push(candidate);
            }
        }
        chosen.sort_unstable();
        let optional_count = if shape.features > 0 { chosen.len() / 3 } else { 0 };
        let optional = chosen.split_off(chosen.len() - optional_count);
        let unix = if chosen.len() > 2 && rng.below(10) == 0 {
            vec![chosen.remove(0)]
        } else {
            Vec::new()
        };
        members.push(Member {
            deps: chosen,
            optional,
            unix,
            has_bin: rng.below(20) == 0,
            has_test: rng.below(5) == 0,
        });
    }
    members
}

fn write_member(out: &Path, index: usize, member: &Member, features: usize) -> Result<(), String> {
    let dir = out.join("crates").join(name(index));
    write(dir.join("Cargo.toml"), member_manifest(index, member, features))?;
    write(dir.join("subrosa.toml"), native_manifest(index, member, features))?;
    write(dir.join("src/lib.rs"), member_lib(index, member, features))?;
    if member.has_bin {
        write(
            dir.join("src/main.rs"),
            format!("fn main() {{\n    println!(\"{{}}\", {}::value());\n}}\n", name(index)),
        )?;
    }
    if member.has_test {
        write(
            dir.join("tests/main.rs"),
            format!(
                "#[test]\nfn test_receives_its_package_name() {{\n    assert_eq!(env!(\"CARGO_PKG_NAME\"), \"{}\");\n}}\n",
                name(index)
            ),
        )?;
    }
    Ok(())
}

/// A member's `Cargo.toml`: its dependencies, Unix-only dependencies, and
/// the features that enable its optional ones.
fn member_manifest(index: usize, member: &Member, features: usize) -> String {
    let mut manifest = format!(
        "[package]\nname = \"{}\"\nversion.workspace = true\nedition.workspace = true\nlicense.workspace = true\npublish.workspace = true\n\n[dependencies]\n",
        name(index)
    );
    for &dep in &member.deps {
        line(
            &mut manifest,
            format_args!("{} = {{ path = \"../{}\" }}", name(dep), name(dep)),
        );
    }
    for &dep in &member.optional {
        line(
            &mut manifest,
            format_args!("{} = {{ path = \"../{}\", optional = true }}", name(dep), name(dep)),
        );
    }
    if !member.unix.is_empty() {
        manifest.push_str("\n[target.'cfg(unix)'.dependencies]\n");
        for &dep in &member.unix {
            line(
                &mut manifest,
                format_args!("{} = {{ path = \"../{}\" }}", name(dep), name(dep)),
            );
        }
    }
    if features > 0 {
        manifest.push_str(&feature_table(member, features));
    }
    manifest
}

/// A member's `subrosa.toml`: the same dependencies and features as its
/// `Cargo.toml`, named rather than located.
fn native_manifest(index: usize, member: &Member, features: usize) -> String {
    let mut manifest = format!("[package]\nname = \"{}\"\n\n[deps]\n", name(index));
    for &dep in &member.deps {
        line(&mut manifest, format_args!("{} = true", name(dep)));
    }
    for &dep in &member.optional {
        line(&mut manifest, format_args!("{} = {{ optional = true }}", name(dep)));
    }
    for &dep in &member.unix {
        line(
            &mut manifest,
            format_args!("{} = {{ when = \"cfg(unix)\" }}", name(dep)),
        );
    }
    if features > 0 {
        manifest.push_str(&feature_table(member, features));
    }
    manifest
}

/// The `[features]` table both manifests share: `f0` is the default, and
/// optional dependency `i` is enabled by feature `i % features`.
fn feature_table(member: &Member, features: usize) -> String {
    let mut table = String::from("\n[features]\ndefault = [\"f0\"]\n");
    for feature in 0..features {
        let enables: Vec<String> = member
            .optional
            .iter()
            .enumerate()
            .filter(|(position, _)| position % features == feature)
            .map(|(_, &dep)| format!("\"dep:{}\"", name(dep)))
            .collect();
        line(&mut table, format_args!("f{feature} = [{}]", enables.join(", ")));
    }
    table
}

/// A member's `src/lib.rs`: uses every dependency the manifest declares,
/// each under the same condition, so lean-graph invariants hold.
fn member_lib(index: usize, member: &Member, features: usize) -> String {
    // Shadowing instead of `mut`, so no feature combination leaves an unused
    // `mut` behind and every fixture compiles without warnings.
    let mut lib = format!(
        "//! Generated fixture crate {}.\n\n/// A value derived from every dependency.\npub fn value() -> u64 {{\n    let total = {index}u64;\n",
        name(index)
    );
    for &dep in &member.deps {
        line(
            &mut lib,
            format_args!("    let total = total.wrapping_add({}::value());", name(dep)),
        );
    }
    for &dep in &member.unix {
        line(
            &mut lib,
            format_args!(
                "    #[cfg(unix)]\n    let total = total.wrapping_add({}::value());",
                name(dep)
            ),
        );
    }
    for (position, &dep) in member.optional.iter().enumerate() {
        let feature = position % features.max(1);
        line(
            &mut lib,
            format_args!(
                "    #[cfg(feature = \"f{feature}\")]\n    let total = total.wrapping_add({}::value());",
                name(dep)
            ),
        );
    }
    lib.push_str("    total\n}\n");
    lib
}

/// Appends one line. Formatting into a `String` cannot fail.
fn line(out: &mut String, args: std::fmt::Arguments<'_>) {
    out.write_fmt(args).unwrap_or_default();
    out.push('\n');
}

/// The targets of the platform condition fixtures: each family, both pointer widths, and a target without an OS.
const TARGETS: &[&str] = &[
    "x86_64-unknown-linux-gnu",
    "x86_64-pc-windows-msvc",
    "aarch64-apple-darwin",
    "wasm32-unknown-unknown",
    "thumbv7em-none-eabihf",
];

/// Conditions for the fixtures: each rule of the grammar, each class of name, and the errors of Cargo.
const CONDITIONS: &[&str] = &[
    "cfg(unix)",
    "cfg( unix )",
    "cfg( all ( unix , windows ) )",
    "cfg(windows)",
    "cfg(not(unix))",
    "cfg(all())",
    "cfg(any())",
    "cfg(all(unix,))",
    "cfg(any(unix, windows,))",
    "cfg(true)",
    "cfg(false)",
    "cfg(r#true)",
    "cfg(not(false))",
    "cfg(r#unix)",
    "cfg(r#all)",
    "cfg(true = \"x\")",
    "cfg(target_os = \"linux\")",
    "cfg(target_os=\"linux\")",
    "cfg(target_os = \"windows\")",
    "cfg(target_os = \"macos\")",
    "cfg(target_os = \"none\")",
    "cfg(target_os = \"unknown\")",
    "cfg(target_os = \"Linux\")",
    "cfg(target_os)",
    "cfg(target_family = \"wasm\")",
    "cfg(target_family = \"unix\")",
    "cfg(target_env = \"msvc\")",
    "cfg(target_env = \"\")",
    "cfg(target_env = \"gnu\")",
    "cfg(target_arch = \"wasm32\")",
    "cfg(target_arch = \"x86_64\")",
    "cfg(target_arch = \"aarch64\")",
    "cfg(target_arch = \"arm\")",
    "cfg(target_pointer_width = \"32\")",
    "cfg(target_pointer_width = \"64\")",
    "cfg(target_vendor = \"apple\")",
    "cfg(target_endian = \"little\")",
    "cfg(target_has_atomic = \"64\")",
    "cfg(target_has_atomic = \"ptr\")",
    "cfg(target_feature = \"sse2\")",
    "cfg(target_feature = \"neon\")",
    "cfg(target_feature = \"crt-static\")",
    "cfg(target_abi = \"eabihf\")",
    "cfg(panic = \"unwind\")",
    "cfg(panic = \"abort\")",
    "cfg(debug_assertions)",
    "cfg(test)",
    "cfg(feature = \"std\")",
    "cfg(proc_macro)",
    "cfg(fast)",
    "cfg(not(fast))",
    "cfg(any(target_os = \"linux\", target_os = \"android\"))",
    "cfg(all(target_arch = \"wasm32\", not(target_os = \"wasi\")))",
    "cfg(all(unix, not(target_os = \"macos\")))",
    "cfg(any(windows, all(unix, target_pointer_width = \"64\")))",
    "cfg(not(any(unix, windows)))",
    "cfg(all(not(debug_assertions), windows))",
    "cfg(target_os = \"a b ( ) ,\")",
    "x86_64-unknown-linux-gnu",
    "x86_64-pc-windows-msvc",
    "aarch64-apple-darwin",
    "wasm32-unknown-unknown",
    "thumbv7em-none-eabihf",
    "x86_64-unknown-linux-musl",
    "i686-pc-windows-gnu",
    "\u{fc}nix",
    "",
    "cfg()",
    "cfg(unix",
    "cfg(unix windows)",
    "cfg(\tunix)",
    "cfg(target_os = linux)",
    "cfg(target_os = \"linux)",
    "cfg(all(unix)",
    "cfg(not())",
    "cfg(not(unix, windows))",
    "cfg(all(,))",
    "cfg(1unix)",
    "cfg(r#)",
    "cfg(r# unix)",
    "cfg(unix,)",
    "cfg(=)",
    "cfg(foo(bar))",
    "unix)",
    "x86 64",
    "any(cfg(unix))",
    "!unix",
    " cfg(unix)",
];

fn cfg_command(args: &[String]) -> Result<(), String> {
    let flags = flags(args, &["out"])?;
    let out = flag(&flags, "out").map_or_else(|| root().join("tests/fixtures/cfg"), PathBuf::from);
    let scratch = std::env::temp_dir().join(format!("sr-cfg-fixtures-{}", std::process::id()));
    let written = cfg_fixtures(&scratch, &out);
    fs::remove_dir_all(&scratch).unwrap_or_default();
    written
}

/// Writes `<target>.cfg` for each target and `conditions.jsonl` into `out`. Each line of `conditions.jsonl` is the
/// condition and the targets where `cargo metadata --filter-platform` keeps its dependency, or `null` when Cargo
/// rejects the condition.
fn cfg_fixtures(scratch: &Path, out: &Path) -> Result<(), String> {
    for target in TARGETS {
        let facts = run::probe("rustc", &["--print", "cfg", "--target", target])?;
        write(out.join(format!("{target}.cfg")), format!("{facts}\n"))?;
    }
    let package = |dir: &Path, name: &str, deps: &str| {
        write(dir.join("src/lib.rs"), "")?;
        write(
            dir.join("Cargo.toml"),
            format!("[package]\nname = \"{name}\"\nversion = \"0.0.0\"\nedition = \"2021\"\n{deps}"),
        )
    };
    let table = |index: usize, condition: &str| {
        let mut key = String::new();
        for c in condition.chars() {
            match c {
                '"' | '\\' => key.extend(['\\', c]),
                '\t' => key.push_str("\\t"),
                c => key.push(c),
            }
        }
        format!("\n[target.\"{key}\".dependencies]\nd{index} = {{ path = \"d{index}\" }}\n")
    };
    let metadata = |dir: &Path, filter: Option<&str>| {
        let mut args = vec!["metadata", "--format-version", "1", "--offline"];
        args.extend(
            filter
                .map_or(["--no-deps", ""], |target| ["--filter-platform", target])
                .iter()
                .filter(|arg| !arg.is_empty()),
        );
        run::cargo_in(dir, &args).output()
    };
    let mut accepted = Vec::new();
    for (index, condition) in CONDITIONS.iter().enumerate() {
        let dir = scratch.join(format!("accept-{index}"));
        package(&dir.join(format!("d{index}")), &format!("d{index}"), "")?;
        package(&dir, "root", &table(index, condition))?;
        let output = metadata(&dir, None).map_err(|error| format!("cargo metadata: {error}"))?;
        accepted.push(output.status.success());
    }
    let dir = scratch.join("evaluate");
    let mut deps = String::new();
    for (index, condition) in CONDITIONS.iter().enumerate().filter(|&(index, _)| accepted[index]) {
        package(&dir.join(format!("d{index}")), &format!("d{index}"), "")?;
        deps.push_str(&table(index, condition));
    }
    package(&dir, "root", &deps)?;
    let mut kept = vec![Vec::new(); CONDITIONS.len()];
    for target in TARGETS {
        let output = metadata(&dir, Some(target)).map_err(|error| format!("cargo metadata: {error}"))?;
        if !output.status.success() {
            return Err(format!(
                "cargo metadata --filter-platform {target}: {}",
                String::from_utf8_lossy(&output.stderr)
            ));
        }
        for name in resolved_deps(&output.stdout)? {
            let index: usize = name
                .strip_prefix('d')
                .and_then(|index| index.parse().ok())
                .ok_or_else(|| format!("unexpected dependency `{name}`"))?;
            kept[index].push(*target);
        }
    }
    let mut lines = String::new();
    let mut w = subrosa::format::json::Writer::new();
    for (index, condition) in CONDITIONS.iter().enumerate() {
        w.clear();
        w.array_start();
        w.string(condition);
        if accepted[index] {
            w.string(&kept[index].join(" "));
        } else {
            w.null();
        }
        w.array_end();
        line(&mut lines, format_args!("{}", w.text()));
    }
    write(out.join("conditions.jsonl"), &lines)?;
    eprintln!(
        "   {} conditions, {} accepted, on {} targets",
        CONDITIONS.len(),
        accepted.iter().filter(|&&ok| ok).count(),
        TARGETS.len()
    );
    Ok(())
}

/// The name of each dependency in the resolve graph of `cargo metadata`.
fn resolved_deps(json: &[u8]) -> Result<Vec<String>, String> {
    use subrosa::format::json::{Event, Reader};
    let invalid = |error: subrosa::format::json::Error| format!("cargo metadata output: {}", error.message());
    let mut reader = Reader::new(json).map_err(invalid)?;
    // The key of each enclosing value, `[]` for an array element.
    let mut path: Vec<String> = Vec::new();
    let mut key = None;
    let mut names = Vec::new();
    while let Some(event) = reader.next_event().map_err(invalid)? {
        match event {
            Event::Key(name) => key = Some(name.decode().into_owned()),
            Event::ObjectStart | Event::ArrayStart => path.push(key.take().unwrap_or_else(|| "[]".to_owned())),
            Event::ObjectEnd | Event::ArrayEnd => drop(path.pop()),
            Event::Str(text) => {
                if key.take().as_deref() == Some("name")
                    && path.ends_with(&["resolve", "nodes", "[]", "deps", "[]"].map(str::to_owned))
                {
                    names.push(text.decode().into_owned());
                }
            }
            _ => key = None,
        }
    }
    Ok(names)
}

/// Copies the committed tree of `project` into `out/project`, which it returns, with a lockfile. `out` starts empty.
pub(crate) fn export(project: &Path, out: &Path) -> Result<PathBuf, String> {
    if out.exists() {
        fs::remove_dir_all(out).map_err(named(&out))?;
    }
    fs::create_dir_all(out).map_err(named(&out))?;
    // Copy the committed tree, not the working directory's build output.
    let archive = out.join("project.tar");
    step(
        "export the project at HEAD",
        run::git(project)
            .args(["archive", "--format=tar", "-o"])
            .arg(&archive)
            .arg("HEAD"),
    )?;
    let project_out = out.join("project");
    fs::create_dir_all(&project_out).map_err(named(&project_out))?;
    step(
        "unpack",
        Command::new("tar").arg("-xf").arg(&archive).arg("-C").arg(&project_out),
    )?;
    fs::remove_file(&archive).map_err(named(&archive))?;
    // A library can keep its corpus lock outside Git. Both sides must consume that exact lock.
    let lock = project_out.join("Cargo.lock");
    if !lock.exists() {
        match fs::copy(project.join("Cargo.lock"), &lock) {
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                step(
                    "resolve a lockfile offline",
                    &mut run::cargo_in(&project_out, &["generate-lockfile", "--offline", "--quiet"]),
                )?;
            }
            Err(error) => return Err(format!("{}: {error}", lock.display())),
        }
    }
    Ok(project_out)
}

/// Copies the registry and Git packages that the lockfile of `project` names into `dir`, each in its own versioned
/// directory. `dir` exists after it, also when the project has no such package. Returns the configuration of Cargo that
/// replaces each of their sources with `dir`.
pub(crate) fn vendor_sources(project: &Path, dir: &Path) -> Result<String, String> {
    eprintln!("── cargo vendor");
    // `--quiet` keeps the configuration off the standard output too.
    let config = run::output(run::cargo_in(project, &["vendor", "--locked", "--versioned-dirs"]).arg(dir))?;
    fs::create_dir_all(dir).map_err(named(&dir))?;
    Ok(config)
}

/// Writes the two disposable packages for the staging.crates.io probe.
pub(crate) fn staging(root: &Path) -> Result<(), String> {
    let channel = run::pinned_toolchain()?.channel;
    let manifest = format!(
        "[workspace]\nmembers = [\"core\", \"cli\"]\nlicense = \"MIT OR Apache-2.0\"\nkeywords = [\"test\"]\ncategories = [\"development-tools\"]\npublish = [\"staging\"]\n\n[toolchain]\nchannel = \"{channel}\"\n\n[registries]\nstaging = {{ index = \"sparse+https://index.staging.crates.io/\" }}\n"
    );
    for (file, text) in [
        ("subrosa.toml", manifest.as_str()),
        (
            "core/subrosa.toml",
            "[package]\nname = \"sr-k7q2-core\"\nversion = \"0.1.1\"\ndescription = \"Test package.\"\n",
        ),
        (
            "cli/subrosa.toml",
            "[package]\nname = \"sr-k7q2\"\nversion = \"0.1.1\"\ndescription = \"Test package.\"\n\n[deps]\ninner = { package = \"sr-k7q2-core\" }\n",
        ),
        ("core/src/lib.rs", "pub fn greeting() -> &'static str { \"ok\" }\n"),
        (
            "cli/src/main.rs",
            "fn main() { println!(\"{}\", inner::greeting()); }\n",
        ),
        ("core/README.md", "Test package.\n"),
        ("cli/README.md", "Test package.\n"),
    ] {
        write(root.join(file), text)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// FNV-1a over every member's `deps`, `optional`, and `unix` (each as a
    /// little-endian `u64` length, then its indices) and `has_bin`,
    /// `has_test` (one byte each).
    fn checksum(members: &[Member]) -> u64 {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        let mut eat = |bytes: &[u8]| {
            for &byte in bytes {
                hash = (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
            }
        };
        for member in members {
            for list in [&member.deps, &member.optional, &member.unix] {
                eat(&(list.len() as u64).to_le_bytes());
                for &index in list {
                    eat(&(index as u64).to_le_bytes());
                }
            }
            eat(&[u8::from(member.has_bin), u8::from(member.has_test)]);
        }
        hash
    }

    /// Contract: the generated corpus workspaces never change without notice.
    /// The Cargo baselines for `bench::GENERATED` stay comparable only while
    /// the graphs are identical. Catches a changed seed, edge mix, optional
    /// split, or any other drift in `plan`.
    ///
    /// The checksums come from an independent implementation of the documented
    /// algorithm: xorshift64*, one hub edge in four, the last third optional. A
    /// change to them must be deliberate: record the generated-workspace
    /// baselines in `benchmarks/raw/` again.
    #[test]
    fn generated_corpus_graphs_are_pinned() {
        let expected = [
            (100, 0x6793_736b_d9da_8261),
            (1_000, 0x3b9d_8bd6_083a_6e84),
            (10_000, 0xb8d9_76a0_893f_d458),
        ];
        let shapes: Vec<(usize, u64)> = crate::bench::GENERATED
            .iter()
            .map(|&shape| (shape.members, checksum(&plan(shape))))
            .collect();
        assert_eq!(shapes, expected);
    }

    /// A custom fanout can exceed the number of distinct hubs and recent crates. Each eligible crate occurs once.
    #[test]
    fn custom_fanout_stops_after_the_last_candidate() {
        for fanout in [32, usize::MAX] {
            let members = plan(Shape {
                members: 100,
                fanout,
                features: 3,
            });
            let member = &members[23];
            let mut chosen: Vec<_> = member
                .deps
                .iter()
                .chain(&member.optional)
                .chain(&member.unix)
                .copied()
                .collect();
            chosen.sort_unstable();
            assert_eq!(chosen, (0..2).chain(3..23).collect::<Vec<_>>());
        }
    }

    /// Contract: the native manifests describe the same graph as the Cargo
    /// ones. `subrosa::project::load` on a generated workspace finds each
    /// member. The dependencies of each member are exactly those of the plan,
    /// with optional and Unix-only ones marked, plus its binary and test
    /// crates. The oracle is the plan. Catches a dependency, flag, or crate
    /// that the native writer drops, and a loader that cannot read the corpus.
    #[test]
    fn native_manifests_load_as_the_planned_graph() {
        use subrosa::project::{CrateKind, Target, load};
        let shape = crate::bench::GENERATED[0];
        let out = std::env::temp_dir().join(format!("sr-fixtures-{}", std::process::id()));
        generate(shape, &out).unwrap();
        let project = subrosa::sys::rt::Runtime::new()
            .unwrap()
            .run(async |runtime| load(runtime, &out).await);
        fs::remove_dir_all(&out).unwrap();
        let project = project.unwrap();
        let members = plan(shape);
        let packages: Vec<_> = project
            .packages
            .iter()
            .map(|package| package.decode().unwrap())
            .collect();
        let names = project.names.read();
        assert_eq!(packages.len(), members.len());
        for (index, (package, member)) in packages.iter().zip(&members).enumerate() {
            assert_eq!(names.text(package.name), name(index));
            let expected: Vec<(String, bool, bool)> = (member.deps.iter().map(|&dep| (dep, false, false)))
                .chain(member.optional.iter().map(|&dep| (dep, true, false)))
                .chain(member.unix.iter().map(|&dep| (dep, false, true)))
                .map(|(dep, optional, unix)| (name(dep), optional, unix))
                .collect();
            let found: Vec<(String, bool, bool)> = (package.deps.iter())
                .map(|dep| {
                    let target = match &dep.target {
                        Target::Member(member) => names.text(*member).to_owned(),
                        other => format!("{other:?}"),
                    };
                    (target, dep.spec().optional, dep.spec().when.is_some())
                })
                .collect();
            assert_eq!(found, expected, "{}", names.text(package.name));
            let kinds: Vec<CrateKind> = package.crates.iter().map(|krate| krate.kind).collect();
            let mut planned = vec![CrateKind::Lib];
            planned.extend(member.has_bin.then_some(CrateKind::Bin));
            planned.extend(member.has_test.then_some(CrateKind::Test));
            assert_eq!(kinds, planned, "{}", names.text(package.name));
        }
    }

    /// Contract: every dependency, optional and Unix-only included, is on an
    /// earlier member, so the graph is acyclic at every size. Catches an
    /// off-by-one in the recent-crate window (`index - 1 - below(..)`), and
    /// still guards it after the pinned checksums are deliberately
    /// re-recorded.
    #[test]
    fn dependencies_point_to_earlier_members() {
        for &shape in crate::bench::GENERATED {
            for (index, member) in plan(shape).iter().enumerate() {
                for &dep in member.deps.iter().chain(&member.optional).chain(&member.unix) {
                    assert!(dep < index, "{}: member {index} depends on {dep}", shape.name());
                }
            }
        }
    }
}
