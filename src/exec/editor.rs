//! The project file of rust-analyzer for a request of an editor.

use std::path::{Path, PathBuf};

use super::{Exec, action::Compiled, execute, executor, report, weights};
use crate::{
    engine::{
        Cx, Failure, Query,
        inputs::{Drift, PathKind},
    },
    format::json::Writer,
    model::{Interner, Sym, hash::FastMap},
    plan::{Input, Lowered, Plan, Request, Role, Unit, Units},
    project::{CrateKind, Rebase, Root},
    toolchain::{self, Mode, Tool, lower::Compiler},
};

/// The crates of `rust-src` that rust-analyzer stitches when it runs no cargo (`crates/project-model/src/sysroot.rs`),
/// each with the crates that it names. The root of each is `<library>/<name>/src/lib.rs`.
const SYSROOT: &[(&str, &[&str])] = &[
    ("alloc", &["core"]),
    ("backtrace", &[]),
    ("core", &[]),
    ("panic_abort", &[]),
    ("panic_unwind", &[]),
    ("proc_macro", &["std", "core"]),
    ("profiler_builtins", &[]),
    (
        "std",
        &[
            "alloc",
            "panic_unwind",
            "panic_abort",
            "core",
            "profiler_builtins",
            "unwind",
            "std_detect",
            "test",
        ],
    ),
    ("std_detect", &[]),
    ("test", &[]),
    ("unwind", &[]),
];

/// A crate of `rust-src`: its name, the crates that it names, and its root.
type Library = (&'static str, &'static [&'static str], PathBuf);

/// The source roots of each package, by its directory: the directories that it includes, then those that it excludes.
type Roots = FastMap<PathBuf, (Vec<PathBuf>, Vec<PathBuf>)>;

/// The project file of rust-analyzer for `request` of the project at `root`, with the store at `store`:
/// the text of its JSON object, whose `flycheck` runnable checks the request of the member manifest `manifest`. The file
/// names one sysroot, so it holds the crates of one compiler, that of the package of `manifest`. It runs each
/// build-script run and each proc-macro compile of that compiler in check mode, and each action that they need, and no
/// other action. An action that fails leaves its crate without its output. Its coded errors go to the `Report`, and the
/// value reads `Drift`, so the next run runs it again.
#[derive(Debug)]
pub(crate) struct Editor;

impl Query for Editor {
    const NAME: &'static str = "Editor";
    type Key = (Root, Request, (PathBuf, PathBuf));
    type Value = String;

    async fn compute(cx: &mut Cx<'_>, (root, request, (store, manifest)): &Self::Key) -> Result<String, Failure> {
        let units = cx.get::<Plan>(&Plan::key(root, request, Mode::Check)).await?;
        let lowering = cx.get::<Lowered>(&(root.clone(), request.clone(), Mode::Check)).await?;
        let compiler = {
            let names = cx.names().read();
            let mut roots = units.roots.iter().map(|root| &units.units[root.index()]);
            let own = roots.find(|unit| root.dir.join(names.text(unit.dir)).join(crate::MANIFEST) == *manifest);
            own.map_or(&lowering.compilers[0], |unit| lowering.compiler(unit))
        };
        let sysroot = sysroot(cx, compiler).await?;
        let mut library = Vec::new();
        for &(name, deps) in SYSROOT {
            let path = sysroot
                .join(toolchain::library_dir())
                .join(name)
                .join("src")
                .join("lib.rs");
            if cx.get::<PathKind>(&path).await?.is_some() {
                library.push((name, deps, path));
            }
        }
        let mut exec = executor(cx, (root, request, store), (&units, &lowering)).await?;
        let wanted = wanted(&exec, compiler.name);
        let weights = weights(cx.runtime(), &exec, None).await;
        let weights = (&weights.0[..], &weights.1[..], &weights.2[..]);
        let errors = execute(cx, &mut exec, weights, (false, Some(&wanted))).await?;
        if (wanted.iter().zip(&exec.done)).any(|(wanted, done)| *wanted && done.is_none()) {
            cx.get::<Drift>(&root.dir.to_path_buf()).await?;
        }
        report(cx, |report| report.failures.extend(errors));
        Ok(project(&exec, root, (&sysroot, &library), (manifest, compiler.name)))
    }
}

/// The sysroot of the project file for the crates of `compiler`: a local sysroot, or the view of the toolchain with
/// `rust-src`, which subrosa installs. SR2005 for a toolchain with no `rust-src`.
async fn sysroot(cx: &mut Cx<'_>, compiler: &Compiler) -> Result<PathBuf, Failure> {
    let toolchain = cx.get::<toolchain::Find>(&compiler.selection).await?;
    let source = ("rust-src", "*", &*toolchain::library_dir());
    match toolchain::tool(cx, (&compiler.selection, &toolchain), source).await? {
        Tool::Local(_) => Ok(toolchain.sysroot.clone()),
        Tool::Installed(component) => {
            let targets = compiler.facts.iter().map(|(_, facts)| facts);
            Ok(toolchain::paths(cx, &toolchain, targets, &[component]).await?.1)
        }
    }
}

/// Each action that the project file of the crates of `compiler` reads, and each action that it needs: each run of a
/// build script and each compile of a proc macro that is no test harness.
fn wanted(exec: &Exec<'_>, compiler: usize) -> Vec<bool> {
    let (units, lowering) = (exec.units, exec.lowering);
    let starts = (0..lowering.len()).filter(|&index| {
        let (unit, run) = lowering.unit(index);
        let unit = &units.units[unit];
        unit.compiler == compiler && (run || dylib(unit))
    });
    exec.dependencies.wanted(starts)
}

/// Whether `unit` is the compile of a proc macro into its dynamic library.
fn dylib(unit: &Unit) -> bool {
    unit.crate_types.has(unit.kind, "proc-macro") && !unit.harness && unit.role == Role::Host
}

/// The crates of the project file for `compiler`: the unit whose facts each crate takes, and the crate of each unit. Each
/// crate of a member is one crate, whose facts are those of its test harness where the plan has one, else of its first
/// unit. Each other unit that a crate links is a crate of its own.
fn crates(units: &Units, compiler: usize) -> (Vec<usize>, Vec<Option<usize>>) {
    let (mut taken, mut crate_of) = (Vec::new(), vec![None; units.units.len()]);
    let mut members: FastMap<(Sym, Sym, CrateKind), usize> = FastMap::default();
    let member = |unit: &Unit| unit.member() && unit.compiler == compiler;
    for (index, unit) in units.units.iter().enumerate().filter(|(_, unit)| member(unit)) {
        let at = *members.entry((unit.package, unit.krate, unit.kind)).or_insert_with(|| {
            taken.push(index);
            taken.len() - 1
        });
        if unit.harness && !units.units[taken[at]].harness {
            taken[at] = index;
        }
        crate_of[index] = Some(at);
    }
    let mut stack = taken.clone();
    while let Some(index) = stack.pop() {
        for input in &units.units[index].inputs {
            if let Input::Link { unit, .. } = *input
                && crate_of[unit.index()].is_none()
            {
                crate_of[unit.index()] = Some(taken.len());
                taken.push(unit.index());
                stack.push(unit.index());
            }
        }
    }
    (taken, crate_of)
}

/// The text of the project file (see [`Editor`]).
fn project(
    exec: &Exec<'_>,
    root: &Root,
    (sysroot, library): (&Path, &[Library]),
    (manifest, compiler): (&Path, usize),
) -> String {
    let names = exec.names.read();
    // Each path below the real root takes the root as the request names it.
    let rebase = Rebase {
        from: &exec.root,
        to: &root.dir,
    };
    let (taken, crate_of) = crates(exec.units, compiler);
    let compiled: Vec<Compiled> = taken.iter().map(|&unit| exec.compile(&names, unit)).collect();
    let roots = source_roots(exec, (&names, &rebase), (&taken, &compiled));
    let mut w = Writer::new();
    w.object_start();
    w.key("sysroot");
    w.string(&sysroot.to_string_lossy());
    w.key("sysroot_src");
    w.string(&sysroot.join(toolchain::library_dir()).to_string_lossy());
    w.key("sysroot_project");
    w.object_start();
    w.key("crates");
    w.array_start();
    for (name, deps, path) in library {
        w.object_start();
        w.key("display_name");
        w.string(name);
        w.key("root_module");
        w.string(&path.to_string_lossy());
        w.key("edition");
        w.string("2024");
        w.key("deps");
        w.array_start();
        for dep in deps
            .iter()
            .filter_map(|dep| library.iter().position(|(known, _, _)| known == dep))
        {
            dependency(&mut w, dep, library[dep].0);
        }
        w.array_end();
        w.object_end();
    }
    w.array_end();
    w.object_end();
    w.key("crates");
    w.array_start();
    for (at, (&unit, compiled)) in taken.iter().zip(&compiled).enumerate() {
        krate(
            &mut w,
            (exec, &names, &rebase),
            (at, unit, compiled),
            (&crate_of, &roots),
        );
    }
    w.array_end();
    runnables(&mut w, exec, &root.dir, manifest);
    w.object_end();
    w.finish()
}

/// The source roots of each package, by its directory, which each of its crates shares: the package directory, each
/// `OUT_DIR` of its runs, and the directory of each root outside the package directory, then the directories that it
/// excludes. This is the rule of rust-analyzer for a Cargo package (`crates/project-model/src/workspace.rs`).
fn source_roots(
    exec: &Exec<'_>,
    (names, rebase): (&Interner, &Rebase<'_>),
    (taken, compiled): (&[usize], &[Compiled]),
) -> Roots {
    let mut roots = Roots::default();
    for (&unit, compiled) in taken.iter().zip(compiled) {
        let u = &exec.units.units[unit];
        let dir = rebase.path(&exec.package_dir(unit, names));
        let (include, _) = roots.entry(dir.clone()).or_insert_with(|| {
            let mut exclude = vec![dir.join(".git")];
            match u.member() {
                true => exclude.push(dir.join("target")),
                false => exclude.extend(["tests", "examples", "benches"].map(|name| dir.join(name))),
            }
            (vec![dir.clone()], exclude)
        });
        let out = (compiled.env.iter()).filter(|(name, _)| name == "OUT_DIR");
        include.extend(out.map(|(_, value)| rebase.path(Path::new(value))));
        if let Some(parent) = rebase.path(&exec.source(unit)).parent()
            && !parent.starts_with(&dir)
        {
            include.push(parent.to_path_buf());
        }
    }
    for (include, _) in roots.values_mut() {
        include.sort();
        include.dedup();
    }
    roots
}

fn dependency(w: &mut Writer, at: usize, name: &str) {
    w.object_start();
    w.key("crate");
    w.u64(u64::try_from(at).unwrap_or(u64::MAX));
    w.key("name");
    w.string(name);
    w.object_end();
}

/// Writes the crate `at`, which takes the facts of `unit`. A crate of a proc macro names the library of its unit that
/// is no test harness.
fn krate(
    w: &mut Writer,
    (exec, names, rebase): (&Exec<'_>, &Interner, &Rebase<'_>),
    (at, unit, compiled): (usize, usize, &Compiled),
    (crate_of, roots): (&[Option<usize>], &Roots),
) {
    let u = &exec.units.units[unit];
    let dir = rebase.path(&exec.package_dir(unit, names));
    w.object_start();
    w.key("display_name");
    w.string(&toolchain::lower::crate_name(names.text(u.krate)));
    w.key("root_module");
    w.string(&rebase.text(exec.source(unit)));
    w.key("edition");
    w.string(u.edition.as_str());
    w.key("version");
    w.string(&exec.lowering.version(unit));
    w.key("deps");
    w.array_start();
    for input in &u.inputs {
        if let Input::Link { name, unit } = *input
            && let Some(at) = crate_of[unit.index()]
        {
            dependency(w, at, &toolchain::lower::crate_name(names.text(name)));
        }
    }
    w.array_end();
    w.key("cfg");
    w.array_start();
    for cfg in &compiled.cfg {
        w.string(&cfg.to_string_lossy());
    }
    if u.harness {
        w.string("test");
    }
    w.array_end();
    w.key("target");
    w.string(names.text(u.triple));
    w.key("env");
    w.object_start();
    for (name, value) in &compiled.env {
        w.key(&name.to_string_lossy());
        w.string(&rebase.text(value));
    }
    w.object_end();
    w.key("is_workspace_member");
    w.bool(u.member());
    if let Some((include, exclude)) = roots.get(&dir) {
        w.key("source");
        w.object_start();
        for (key, dirs) in [("include_dirs", include), ("exclude_dirs", exclude)] {
            w.key(key);
            w.array_start();
            for dir in dirs {
                w.string(&dir.to_string_lossy());
            }
            w.array_end();
        }
        w.object_end();
    }
    w.key("is_proc_macro");
    w.bool(u.crate_types.has(u.kind, "proc-macro"));
    let library = (0..crate_of.len()).find(|&other| crate_of[other] == Some(at) && dylib(&exec.units.units[other]));
    if let Some(done) = library.and_then(|library| exec.done[library].as_ref())
        && let Some((name, _)) = (done.artifacts.iter()).find(|(name, _)| {
            Path::new(name)
                .extension()
                .is_some_and(|ext| ext == std::env::consts::DLL_EXTENSION)
        })
    {
        w.key("proc_macro_dylib_path");
        w.string(&exec.store.path(&done.dir).join(name).to_string_lossy());
    }
    w.key("proc_macro_cwd");
    w.string(&rebase.text(&compiled.dir));
    if u.member() {
        w.key("build");
        w.object_start();
        w.key("label");
        w.string(names.text(u.package));
        w.key("build_file");
        w.string(&dir.join(crate::MANIFEST).to_string_lossy());
        w.key("target_kind");
        w.string(match u.kind {
            CrateKind::Bin | CrateKind::Example | CrateKind::Build if u.crate_types.0.is_empty() => "bin",
            CrateKind::Test | CrateKind::Bench => "test",
            _ => "lib",
        });
        w.object_end();
    }
    w.object_end();
}

/// Writes the runnables: each command of the subrosa of `exec`, in the root `dir`. The check on save checks the request of
/// the member manifest `manifest`.
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "rust-analyzer replaces `{label}` and each other placeholder"
)]
fn runnables(w: &mut Writer, exec: &Exec<'_>, dir: &Path, manifest: &Path) {
    let manifest = manifest.to_string_lossy();
    let label = "{label}";
    w.key("runnables");
    w.array_start();
    for (kind, args) in [
        ("flycheck", &["editor", "check", &*manifest][..]),
        ("run", &["run", "-p", label]),
        (
            "testOne",
            &["test", "-p", label, "--", "{test_id}", "--exact", "--include-ignored"],
        ),
        ("testMod", &["test", "-p", label, "--", "{test_pattern}"]),
        ("docTestOne", &["test", "-p", label, "--", "{test_id}"]),
        ("benchOne", &["bench", "-p", label, "--", "{bench_id}", "--exact"]),
    ] {
        w.object_start();
        w.key("program");
        w.string(&exec.sr.to_string_lossy());
        w.key("args");
        w.array_start();
        for arg in args {
            w.string(arg);
        }
        w.array_end();
        w.key("cwd");
        w.string(&dir.to_string_lossy());
        w.key("kind");
        w.string(kind);
        w.object_end();
    }
    w.array_end();
}
