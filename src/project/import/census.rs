//! The census of the tools of a repository that the import reports.

use super::table;
use super::{IGNORED, Line, Trybuild, line, row_line};
use crate::{
    diagnostic::Diagnostic,
    engine::{
        Failure,
        inputs::{DirEntries, PathKind},
    },
    format::toml::{
        self, Value,
        edit::{self, Comments},
    },
    project::{
        DepClass, Package,
        cargo::{self},
        discover::display,
    },
};
use std::path::Path;

/// The comments of the TOML file `bytes`: none for a file with no `#`, and for a file that does
/// not read.
pub(super) fn comments_of(bytes: &[u8]) -> Comments {
    if !bytes.contains(&b'#') {
        return Comments::default();
    }
    let text = std::str::from_utf8(bytes).unwrap_or_default();
    toml::parse(text.as_bytes()).map_or_else(|_| Comments::default(), |document| edit::comments(text, &document))
}

/// Where the census of tools finds a tool.
#[derive(Clone, Copy)]
enum Found {
    /// A file at its path from the root, or in a member when the path is one name.
    File(&'static str),
    /// A file whose text names the tool, by the check of its text.
    Named(&'static str, fn(&str) -> bool),
    /// A file of the root that gives one line for each of its tables.
    Tables(&'static str),
    /// A table of `[package.metadata]` or `[workspace.metadata]`.
    Metadata(&'static str),
}

/// What subrosa does for a tool that builds through Cargo.
const BUILDS: &str = "tools that use `$CARGO` can read native metadata and Cargo JSON build messages";
/// What subrosa does for a tool of WebAssembly that runs `wasm-bindgen`.
const WASM: &str = "subrosa does not run `wasm-bindgen` after a build";
/// What subrosa does for a tool that makes bindings.
const BINDINGS: &str = "subrosa answers `cargo metadata` for build scripts and external tools that use `$CARGO`";
/// What subrosa does for a supply-chain gate.
const POLICY: &str =
    "`sr audit` reads the original Cargo Vet history and locked imports. Keep Cargo Vet to update them";
const DEPENDABOT: &[&str] = &["Dependabot alerts can use the submitted native locks"];
const REPLACE_CARGO: &str = "use `sr import --apply-fixes` with a release for a plain root Cargo schedule. For other Cargo entries, follow the CI guide";
/// A scheduled update writes the native locks.
const UPDATES: &str = "the scheduled subrosa job updates the native locks";
const SCHEDULE: &str = "use the dependency-updates.yml workflow in the subrosa CI guide";
/// What the team does with a tool that reads Cargo files.
const KEEP: &str = "keep the Cargo files that it reads while the project uses it";

/// Each tool of a project that builds through Cargo or reads its files: where the census finds it, the tool, what subrosa
/// does, and what the team does.
const TOOLS: &[(Found, &str, &[&str], &str)] = &[
    (Found::Named("pyproject.toml", maturin), "maturin", &[BUILDS], KEEP),
    (Found::File("tauri.conf.json"), "the Tauri CLI", &[BUILDS], KEEP),
    (Found::File("tauri.conf.json5"), "the Tauri CLI", &[BUILDS], KEEP),
    (Found::File("Tauri.toml"), "the Tauri CLI", &[BUILDS], KEEP),
    (Found::File("Trunk.toml"), "trunk", &[BUILDS, WASM], KEEP),
    (Found::File("Dioxus.toml"), "dioxus-cli", &[BUILDS, WASM], KEEP),
    (Found::Metadata("leptos"), "cargo-leptos", &[BUILDS, WASM], KEEP),
    (Found::Metadata("wasm-pack"), "wasm-pack", &[BUILDS, WASM], KEEP),
    (
        Found::Metadata("component"),
        "cargo-component",
        &[BUILDS, "subrosa builds no WebAssembly component"],
        KEEP,
    ),
    (
        Found::Metadata("lambda"),
        "cargo-lambda",
        &[BUILDS, "subrosa installs no target of cargo-lambda"],
        KEEP,
    ),
    (Found::File("cbindgen.toml"), "cbindgen", &[BINDINGS], KEEP),
    (Found::File("uniffi.toml"), "uniffi-bindgen", &[BINDINGS], KEEP),
    (
        Found::Named(".github/dependabot.yml", updates_cargo),
        "Dependabot",
        DEPENDABOT,
        REPLACE_CARGO,
    ),
    (
        Found::Named(".github/dependabot.yaml", updates_cargo),
        "Dependabot",
        DEPENDABOT,
        REPLACE_CARGO,
    ),
    (Found::File("renovate.json"), "Renovate", &[UPDATES], SCHEDULE),
    (Found::File("renovate.json5"), "Renovate", &[UPDATES], SCHEDULE),
    (Found::File(".github/renovate.json"), "Renovate", &[UPDATES], SCHEDULE),
    (Found::File(".renovaterc"), "Renovate", &[UPDATES], SCHEDULE),
    (Found::File(".renovaterc.json"), "Renovate", &[UPDATES], SCHEDULE),
    (Found::File("supply-chain/config.toml"), "cargo-vet", &[POLICY], KEEP),
    (
        Found::File(".config/nextest.toml"),
        "nextest",
        &[
            "`sr import` writes its default profile into the root `[test]`",
            "nextest keeps reading the file and the Cargo files",
        ],
        KEEP,
    ),
    (
        Found::Named("Makefile", make_uses_cargo),
        "Make",
        &["the import leaves Make recipes unchanged. They can build programs outside the Cargo graph"],
        "keep the Makefile and its Cargo inputs until you verify each program with its consumers",
    ),
    (
        Found::File("Makefile.toml"),
        "cargo-make",
        &["its tasks run commands of Cargo"],
        "run `sr import --apply-fixes` to replace supported Cargo commands in its tasks",
    ),
    (
        Found::File("justfile"),
        "just",
        &["its recipes can run commands of Cargo"],
        "run `sr import --apply-fixes` to replace supported Cargo commands in its recipes",
    ),
    (
        Found::File("Cross.toml"),
        "cross",
        &["subrosa builds each target with the toolchain of the host, in no container"],
        KEEP,
    ),
    (
        Found::File("dist-workspace.toml"),
        "cargo-dist",
        &["it reads Cargo files and runs Cargo"],
        KEEP,
    ),
    (
        Found::Metadata("dist"),
        "cargo-dist",
        &["it reads Cargo files and runs Cargo"],
        KEEP,
    ),
    (
        Found::File("release-plz.toml"),
        "release-plz",
        &["it reads Cargo files and runs Cargo"],
        KEEP,
    ),
    (
        Found::File("release.toml"),
        "cargo-release",
        &["it reads Cargo files and runs Cargo"],
        KEEP,
    ),
    (Found::Tables("rail.toml"), "Cargo-Rail", &[], KEEP),
    (Found::Tables(".rail.toml"), "Cargo-Rail", &[], KEEP),
    (Found::Tables(".cargo/rail.toml"), "Cargo-Rail", &[], KEEP),
    (Found::Tables(".config/rail.toml"), "Cargo-Rail", &[], KEEP),
];

/// What subrosa does for a test that runs Cargo.
const NO_CARGO: &str = "subrosa gives a test the `cargo` of the locked toolchain as `CARGO` and first in `PATH`, \
                        which reads the Cargo files";
/// What the team does with a test of UI or compile-fail cases.
const CASES: &str = "keep the Cargo files that it reads until subrosa runs UI and compile-fail cases as run units";

/// Each package that a test runs Cargo through, which the census finds in the test dependencies of a member: what it
/// does, and what the team does.
const DRIVERS: &[(&str, &str, &str)] = &[
    (
        TRYBUILD,
        "it builds each case with `cargo --offline`, so each dependency comes from the cache of Cargo",
        "`sr test` runs each test that calls trybuild as `cargo test` does. Run `cargo fetch` once to fill the cache of \
         Cargo, and keep the Cargo files that trybuild reads. A crate of kind `ui` takes the place of such a test only \
         with `replaces`",
    ),
    ("macrotest", "it expands each case with `cargo expand`", CASES),
    (
        "escargot",
        "it builds and runs a crate with Cargo",
        "run the binary that `CARGO_BIN_EXE_<name>` names, which subrosa builds for each test crate of its package",
    ),
    (
        "cargo_metadata",
        "it runs `cargo metadata`",
        "read the facts of the workspace from `sr query --view resolved --format json`",
    ),
];

/// A recipe that names Cargo directly can build a program that the manifests do not declare.
fn make_uses_cargo(text: &str) -> bool {
    text.lines().filter_map(|line| line.strip_prefix('\t')).any(|recipe| {
        let command = recipe.trim_start_matches([' ', '\t', '@', '-', '+']);
        // Skip plain assignments only. A quoted value or a comment can contain the word `cargo`.
        let program = command.split_ascii_whitespace().find(|word| {
            !word.split_once('=').is_some_and(|(key, value)| {
                !key.is_empty()
                    && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                    && !value.contains(['"', '\'', '\\', '`'])
            })
        });
        matches!(program, Some("cargo" | "$(CARGO)" | "${CARGO}"))
    })
}

/// Whether the text of a `pyproject.toml` builds through maturin: its `build-backend` names it.
fn maturin(text: &str) -> bool {
    let Ok(document) = crate::format::toml::parse(text.as_bytes()) else {
        return false;
    };
    match document.get(document.root(), "build-system").map(|node| &node.value) {
        Some(Value::Table(system)) => {
            (document.string(system, "build-backend").ok().flatten()).is_some_and(|backend| backend.contains("maturin"))
        }
        _ => false,
    }
}

/// Whether the text of a `dependabot.yml` updates the dependencies of Cargo: an update names the `package-ecosystem`
/// `cargo`.
fn updates_cargo(text: &str) -> bool {
    text.lines().any(|line| {
        let line = line
            .split('#')
            .next()
            .unwrap_or_default()
            .trim_start()
            .trim_start_matches("- ");
        (line.strip_prefix("package-ecosystem:")).is_some_and(|value| value.trim().trim_matches(['"', '\'']) == "cargo")
    })
}

/// The caller workflow installed by a release with a known source revision.
pub(crate) const UPDATE_JOB: &str = ".github/workflows/subrosa-dependency-updates.yml";

pub(crate) fn dependabot(file: &str) -> bool {
    matches!(file, ".github/dependabot.yml" | ".github/dependabot.yaml")
}

/// Replaces one plain root Cargo schedule. Other ecosystems keep their original bytes.
/// An unknown policy or a second Cargo schedule needs a decision from the repository owner.
pub(crate) fn schedule(bytes: &[u8], revision: &str) -> Option<(String, Option<String>)> {
    crate::vcs::Revision::of_hex(revision)?;
    let text = std::str::from_utf8(bytes).ok()?;
    let mut starts = text.match_indices("\n  - ").map(|(at, _)| at + 1).peekable();
    let first = *starts.peek()?;
    let (header, entries) = text.split_at_checked(first)?;
    if !header
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .eq(["version: 2", "updates:"])
        || entries.lines().any(|line| !line.is_empty() && !line.starts_with("  "))
    {
        return None;
    }
    let mut selected = None;
    let mut others = false;
    while let Some(start) = starts.next() {
        let end = starts.peek().copied().unwrap_or(text.len());
        let block = text.get(start..end)?;
        let mut lines = block.lines().filter(|line| !line.is_empty());
        let ecosystem = scalar(lines.next()?, "  - package-ecosystem:")?;
        if ecosystem != "cargo" {
            if ecosystem.is_empty() || !ecosystem.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
                return None;
            }
            others = true;
            continue;
        }
        if selected.is_some()
            || scalar(lines.next()?, "    directory:") != Some("/")
            || lines.next()? != "    schedule:"
        {
            return None;
        }
        let cron = match scalar(lines.next()?, "      interval:")? {
            "daily" => "17 5 * * 1-5",
            "weekly" => "17 5 * * 1",
            "monthly" => "17 5 1 * *",
            "quarterly" => "17 5 1 1,4,7,10 *",
            "semiannually" => "17 5 1 1,7 *",
            "yearly" => "17 5 1 1 *",
            _ => return None,
        };
        if lines.next().is_some() {
            return None;
        }
        selected = Some((text.get(..start)?, text.get(end..)?, cron));
    }
    let (before, after, cron) = selected?;
    let remaining = others.then(|| format!("{before}{after}"));
    let job = format!(
        "name: Update Rust dependencies
on:
  schedule:
    - cron: '{cron}'
  workflow_dispatch:
jobs:
  updates:
    permissions:
      actions: read
      contents: write
      pull-requests: write
    uses: rebasedinc/subrosa-action/.github/workflows/dependency-updates.yml@f0e5fdc2479449a82ad43b9ba23770af3e0c933f # v0.1.0
"
    );
    Some((job, remaining))
}

/// A plain or quoted value after an exact YAML key. The caller accepts only known literal values.
fn scalar<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let value = line.strip_prefix(key)?.strip_prefix(' ')?.trim();
    match value.as_bytes().first()? {
        b'\'' => value.strip_prefix('\'')?.strip_suffix('\''),
        b'"' => value.strip_prefix('"')?.strip_suffix('"'),
        _ => Some(value),
    }
}

/// What subrosa does for the table `table` of the configuration of Cargo-Rail, and what the team does.
fn rail(table: &str) -> (&'static str, &'static str) {
    match table {
        "targets" => (
            "its native home is `[toolchain] targets`, which closes the target set of resolution, so the import does \
             not write it",
            "add the targets to the root `[toolchain]` when the project builds for them alone",
        ),
        _ => ("subrosa has no native home for it", KEEP),
    }
}

/// The SR3011 line of `file`, or of its key `key`, which configures `tool`: each note says what subrosa does, and `help` what
/// the team does.
fn tool_line((file, key): (&str, Option<&str>), tool: &str, (notes, help): (&[&str], &str)) -> Line {
    let what = match key {
        Some(key) => format!("{file}: `{key}`"),
        None => format!("`{file}`"),
    };
    let diagnostic = Diagnostic::warning("SR3011", format!("{what} configures {tool}, a tool outside subrosa"));
    Line {
        file: file.to_owned(),
        key: key.unwrap_or_default().to_owned(),
        diagnostic: notes.iter().fold(diagnostic, |line, note| line.note(*note)).help(help),
    }
}

/// The line of the fact `fact` of the manifest `file`: SR3011 for a table of `metadata` of a tool of [`TOOLS`], else the
/// line of its row, else SR3002. `None` for a table of `[package.metadata]` or of `[workspace.metadata]` of no such tool,
/// which the import writes.
pub(super) fn fact_line(file: &str, fact: &str) -> Option<Line> {
    if fact.starts_with("replace.") {
        return Some(line(
            "SR3002",
            file,
            format!("`{fact}`"),
            "write this replacement as a native `[patch]` by hand. Use one native package name and a full version. Do not set features.",
        ));
    }
    // The import keeps the ignore list of the table of such a tool for each member.
    let workspace = fact.strip_prefix("workspace.metadata.");
    if (IGNORED.iter()).any(|(tool, _, each)| *each && Some(*tool) == workspace) {
        let why = "its `ignored` list becomes an entry of `[[policy.allow.unused-dependencies]]` for each member with \
                   such a dependency entry. subrosa reads the facts of the compiler, so it needs no other key";
        return Some(line("SR3004", file, format!("`{fact}`"), why));
    }
    let table = (fact.strip_prefix("package.metadata.")).or(workspace);
    let tool = (TOOLS.iter()).find(|(found, ..)| matches!(found, Found::Metadata(name) if Some(*name) == table));
    match tool {
        Some((_, tool, notes, help)) => Some(tool_line((file, Some(fact)), tool, (notes, help))),
        None => match table::manifest(&fact.split('.').collect::<Vec<_>>()) {
            Some(row) if row.disposition.code().is_none() => None,
            Some(row) => Some(row_line(row, file, format!("`{fact}`"))),
            None => Some(line("SR3002", file, format!("`{fact}`"), "Cargo has no such key")),
        },
    }
}

/// Whether the project at `root` runs Clippy: it holds the configuration of Clippy, or a workflow, a task file or a script
/// of its root names it. `cargo clippy` needs no lint of a manifest, and native Clippy checks only a crate that names one.
pub(super) async fn runs_clippy(r: &mut impl crate::engine::Reads, root: &Path) -> Result<bool, Failure> {
    for dir in [root.to_path_buf(), root.join(".github/workflows")] {
        let entries = r.get::<DirEntries>(&dir).await?;
        for entry in entries.iter().flatten() {
            let name = entry.name.to_string_lossy().to_ascii_lowercase();
            let text = matches!(&*name, "justfile" | ".justfile" | "makefile" | "makefile.toml")
                || [".yml", ".yaml", ".sh", ".ps1"].iter().any(|end| name.ends_with(end));
            if matches!(&*name, "clippy.toml" | ".clippy.toml")
                || text
                    && (r.read(&dir.join(entry.name)).await?)
                        .is_some_and(|bytes| String::from_utf8_lossy(&bytes).contains("clippy"))
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// The census of the tools of the Cargo workspace at `root` with `members` and their `packages`.
/// Gives a SR3011 line for each file of [`TOOLS`]: at the root by one stat of each file, and in a
/// member by its listing. Gives a SR3011 line for each test dependency on a package of [`DRIVERS`]. A member whose
/// `uses` is [`Trybuild::Converted`] gets no line for trybuild. Also gives SR1020 for each file above the root that
/// configures rustfmt or Clippy.
pub(super) async fn census(
    r: &mut impl crate::engine::Reads,
    root: &Path,
    (members, packages): (&[cargo::Member], &[crate::engine::Value<Package>]),
    uses: &[Trybuild],
) -> Result<Vec<Line>, Failure> {
    let path_of = |place: Found| match place {
        Found::File(path) | Found::Named(path, _) | Found::Tables(path) => Some(path),
        Found::Metadata(_) => None,
    };
    let mut found: Vec<(String, usize)> = Vec::new();
    for (index, &(place, ..)) in TOOLS.iter().enumerate() {
        if let Some(path) = path_of(place)
            && r.get::<PathKind>(&root.join(path)).await?.is_some()
        {
            found.push((path.to_owned(), index));
        }
    }
    for cargo::Member { dir, .. } in members.iter().filter(|member| !member.dir.is_empty()) {
        let entries = r.get::<DirEntries>(&root.join(dir)).await?;
        for entry in entries.iter().flatten() {
            let index = (TOOLS.iter()).position(|&(place, ..)| path_of(place).is_some_and(|path| entry.name == path));
            found.extend(index.map(|index| (format!("{dir}/{}", entry.name.to_string_lossy()), index)));
        }
    }
    let mut report = Vec::new();
    for (path, index) in found {
        let (place, tool, notes, help) = TOOLS[index];
        let text = match place {
            Found::Named(..) | Found::Tables(_) => r.read(&root.join(&path)).await?,
            Found::File(_) | Found::Metadata(_) => None,
        };
        let text = text.as_deref().map(|bytes| String::from_utf8_lossy(bytes).into_owned());
        match place {
            Found::Named(_, names) if !text.as_deref().is_some_and(names) => {}
            Found::Tables(_) => {
                let parsed = (text.as_deref()).and_then(|text| crate::format::toml::parse(text.as_bytes()).ok());
                for (table, _) in parsed.iter().flat_map(|document| document.entries(document.root())) {
                    let (note, help) = rail(&table.name);
                    report.push(tool_line((&path, Some(&table.name)), tool, (&[note], help)));
                }
            }
            _ => report.push(tool_line((&path, None), tool, (notes, help))),
        }
    }
    for tool in [&crate::project::RUSTFMT, &crate::project::CLIPPY] {
        report.extend(tool.above(root).into_iter().map(|(file, diagnostic)| Line {
            file,
            key: String::new(),
            diagnostic,
        }));
    }
    // A test dependency can rename its package, so the census reads the package of each one.
    let names = r.names().read();
    for ((cargo::Member { dir, .. }, package), uses) in members.iter().zip(packages).zip(uses) {
        for dep in package.deps.iter().filter(|dep| dep.class == DepClass::Test) {
            let crate::project::Target::External(requirement) = &dep.target else {
                continue;
            };
            let driver = (DRIVERS.iter()).find(|(name, ..)| *name == names.text(requirement.name));
            let trybuild = driver.is_some_and(|(name, ..)| *name == TRYBUILD);
            if let Some((_, does, help)) = driver.filter(|_| !(trybuild && *uses == Trybuild::Converted)) {
                let file = display(Path::new(dir), "Cargo.toml");
                let key = format!("dev-dependencies.{}", names.text(dep.name));
                let mut diagnostic =
                    Diagnostic::warning("SR3011", format!("{file}: a test runs Cargo through `{key}`"));
                if trybuild && let Trybuild::Found(place) = uses {
                    diagnostic = diagnostic.note(match place {
                        Some(place) => format!("`{place}` names trybuild"),
                        None => "no source of the member names trybuild, so only a macro of another crate can run \
                                 trybuild"
                            .to_owned(),
                    });
                }
                let diagnostic = diagnostic.note(*does).note(NO_CARGO).help(*help);
                report.push(Line { file, key, diagnostic });
            }
        }
    }
    Ok(report)
}

/// The package of the test driver that `sr import` converts into `ui` crates.
pub(super) const TRYBUILD: &str = "trybuild";
