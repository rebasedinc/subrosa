//! `cargo xtask lab stale`: the stale-reuse corpus. Each case is a small generated Cargo project whose build reads an
//! input that it does not declare to Cargo. Each tool runs the project, the input changes, and the tool runs it again.
//! A run of stock Cargo with an empty target directory gives the expected output before and after the change. A tool
//! whose output after the change differs from it returns a wrong result. subrosa runs as a trial, with no import, as a
//! new user meets it first.
//!
//! The tools are Cargo, Cargo with sccache, Kache, Mitts, and subrosa, and each of Mr. Boxington, Forge, and Flint that
//! is on the `PATH`. Each run appends one record to `benchmarks/raw/<host>/stale.jsonl` with each output of each tool
//! in each case, and prints the count of wrong results of each tool. A wrong result of subrosa fails the run. A
//! case that a tool cannot build counts as failed, not wrong.

use std::{
    fs,
    io::Write as _,
    path::{Path, PathBuf},
    process::Command,
};

use subrosa::{format::json::Writer, sys::process};

use super::{
    BUILD, Base, Sccache, Summary, bench, cargo_binary, cargo_command, named, ran, revision, scratch, sr_command,
    sr_toolchain, toolchain_of, write,
};
use crate::run;

/// One case: its name, its files, and its undeclared input, which is a file, a variable, or the commit of its
/// repository. `#` in a file is the text of the input.
struct Case {
    name: &'static str,
    files: &'static [(&'static str, &'static str)],
    input: Input,
}

#[derive(Clone, Copy)]
enum Input {
    /// A file of the case, which holds `one`, then `two`.
    File(&'static str),
    /// The variable `LAB_STALE_INPUT` of the environment of the tool, `one`, then `two`.
    Variable,
    /// The commit of the repository of the case. The change is one more empty commit.
    Commit,
}

const PACKAGE: &str = "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n";
const MAIN: &str = "fn main() {\n    println!(\"{}\", include!(concat!(env!(\"OUT_DIR\"), \"/value.rs\")));\n}\n";
const MACRO_MAIN: &str = "fn main() {\n    println!(\"{}\", mac::value!());\n}\n";
const MACRO_WORKSPACE: &str = "[workspace]\nmembers = [\"app\", \"mac\"]\nresolver = \"2\"\n";
const MACRO_APP: &str = "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\nmac = { path = \"../mac\" }\n";
const MACRO_PACKAGE: &str =
    "[package]\nname = \"mac\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[lib]\nproc-macro = true\n";

/// The corpus. Each build script names only itself (`rerun-if-changed=build.rs`) or nothing, and no proc macro names
/// what it reads, so Cargo decides from the declared inputs alone.
const CASES: &[Case] = &[
    Case {
        name: "build script reads a file that it does not name",
        files: &[
            ("Cargo.toml", PACKAGE),
            ("src/main.rs", MAIN),
            (
                "build.rs",
                "fn main() {\n    println!(\"cargo:rerun-if-changed=build.rs\");\n    let value = \
                 std::fs::read_to_string(\"input.txt\").unwrap();\n    let out = std::env::var(\"OUT_DIR\").unwrap();\n    \
                 std::fs::write(format!(\"{out}/value.rs\"), format!(\"{:?}\", value.trim())).unwrap();\n}\n",
            ),
        ],
        input: Input::File("input.txt"),
    },
    Case {
        name: "build script reads a variable that it does not name",
        files: &[
            ("Cargo.toml", PACKAGE),
            ("src/main.rs", MAIN),
            (
                "build.rs",
                "fn main() {\n    println!(\"cargo:rerun-if-changed=build.rs\");\n    let value = \
                 std::env::var(\"LAB_STALE_INPUT\").unwrap();\n    let out = std::env::var(\"OUT_DIR\").unwrap();\n    \
                 std::fs::write(format!(\"{out}/value.rs\"), format!(\"{value:?}\")).unwrap();\n}\n",
            ),
        ],
        input: Input::Variable,
    },
    Case {
        name: "build script reads a file outside its package",
        files: &[
            ("Cargo.toml", "[workspace]\nmembers = [\"app\"]\nresolver = \"2\"\n"),
            (
                "app/Cargo.toml",
                "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            ),
            ("app/src/main.rs", MAIN),
            (
                "app/build.rs",
                "fn main() {\n    let value = std::fs::read_to_string(\"../input.txt\").unwrap();\n    let out = \
                 std::env::var(\"OUT_DIR\").unwrap();\n    std::fs::write(format!(\"{out}/value.rs\"), format!(\"{:?}\", \
                 value.trim())).unwrap();\n}\n",
            ),
        ],
        input: Input::File("input.txt"),
    },
    Case {
        name: "proc macro reads a file",
        files: &[
            ("Cargo.toml", MACRO_WORKSPACE),
            ("app/Cargo.toml", MACRO_APP),
            ("app/src/main.rs", MACRO_MAIN),
            ("mac/Cargo.toml", MACRO_PACKAGE),
            (
                "mac/src/lib.rs",
                "#[proc_macro]\npub fn value(_: proc_macro::TokenStream) -> proc_macro::TokenStream {\n    let text = \
                 std::fs::read_to_string(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/../input.txt\")).unwrap();\n    \
                 format!(\"{:?}\", text.trim()).parse().unwrap()\n}\n",
            ),
        ],
        input: Input::File("input.txt"),
    },
    Case {
        name: "proc macro reads a variable",
        files: &[
            ("Cargo.toml", MACRO_WORKSPACE),
            ("app/Cargo.toml", MACRO_APP),
            ("app/src/main.rs", MACRO_MAIN),
            ("mac/Cargo.toml", MACRO_PACKAGE),
            (
                "mac/src/lib.rs",
                "#[proc_macro]\npub fn value(_: proc_macro::TokenStream) -> proc_macro::TokenStream {\n    let text = \
                 std::env::var(\"LAB_STALE_INPUT\").unwrap();\n    format!(\"{text:?}\").parse().unwrap()\n}\n",
            ),
        ],
        input: Input::Variable,
    },
    Case {
        name: "build script reads the commit of its repository",
        files: &[
            ("Cargo.toml", PACKAGE),
            ("src/main.rs", MAIN),
            (
                "build.rs",
                "fn main() {\n    println!(\"cargo:rerun-if-changed=build.rs\");\n    let head = \
                 std::process::Command::new(\"git\").args([\"rev-parse\", \"HEAD\"]).output().unwrap();\n    let value = \
                 String::from_utf8(head.stdout).unwrap();\n    let out = std::env::var(\"OUT_DIR\").unwrap();\n    \
                 std::fs::write(format!(\"{out}/value.rs\"), format!(\"{:?}\", value.trim())).unwrap();\n}\n",
            ),
        ],
        input: Input::Commit,
    },
];

/// A tool of the corpus and how it runs a case.
enum Tool {
    Cargo,
    Sccache(PathBuf),
    Kache(PathBuf),
    Subrosa(PathBuf),
    /// Mitts, Mr. Boxington, Forge, or Flint: a base tool of the lab, with its arguments of Cargo and its toolchain.
    Base(Base, String),
}

impl Tool {
    fn name(&self) -> &'static str {
        match self {
            Self::Cargo => "cargo",
            Self::Sccache(_) => "sccache",
            Self::Kache(_) => "kache",
            Self::Subrosa(_) => "subrosa",
            Self::Base(base, _) => base.name(),
        }
    }
}

/// What one tool gave over the corpus: its wrong results, and the builds that failed.
#[derive(Clone, Copy, Debug)]
pub(super) struct Count {
    pub(super) tool: &'static str,
    pub(super) wrong: usize,
    pub(super) failed: usize,
}

/// Runs the corpus, and gives the count of its cases, then the count of each tool.
pub(super) fn run(summary: &mut Summary) -> Result<(usize, Vec<Count>), String> {
    let toolchain = run::pinned_toolchain()?.channel;
    let cargo = cargo_binary(&toolchain)?;
    summary.version("cargo", &cargo)?;
    let compiler = sr_toolchain(&cargo, &toolchain);
    let mut tools = vec![Tool::Cargo];
    let mut found = |role: &'static str, required: bool| -> Result<Option<PathBuf>, String> {
        match process::found(role) {
            Some(path) => summary.version(role, &path).map(|_| Some(path)),
            None if required => Err(format!("lab stale needs {role} on the PATH")),
            None => Ok(None),
        }
    };
    tools.push(Tool::Sccache(found("sccache", true)?.unwrap_or_default()));
    tools.push(Tool::Kache(found("kache", true)?.unwrap_or_default()));
    let mitts = found("mitts", true)?.unwrap_or_default();
    tools.push(Tool::Base(Base::Mitts { mitts, own: false }, toolchain.clone()));
    if let Some(mbx) = found("mbx", false)? {
        tools.push(Tool::Base(Base::Mbx(mbx), toolchain.clone()));
    }
    for name in ["forge", "flint"] {
        if let Some(path) = process::found(name) {
            let base = Base::of(&path, summary)?;
            if let Some(line) = summary.versions.remove("against") {
                summary.versions.insert(name, line);
            }
            let own = toolchain_of(&base, &toolchain)?;
            tools.push(Tool::Base(base, own));
        }
    }
    tools.push(Tool::Subrosa(super::sr(summary)?));
    let mut work = scratch("stale")?;
    let mut w = Writer::new();
    w.object_start();
    w.key("revision");
    w.string(&revision()?);
    w.key("host");
    w.string(&bench::baseline_dir()?.file_name().unwrap_or_default().to_string_lossy());
    w.key("versions");
    w.object_start();
    for (role, line) in &summary.versions {
        w.key(role);
        w.string(line);
    }
    w.object_end();
    w.key("results");
    w.array_start();
    let mut wrong = vec![0usize; tools.len()];
    let mut failed = vec![0usize; tools.len()];
    for (number, case) in CASES.iter().enumerate() {
        // The expected outputs: stock Cargo with an empty target directory, before and after the change.
        let expected_dir = make(&work.join(format!("{number}-expected")), case)?;
        let clean = |dir: &Path, value: &str, target: &str| {
            let mut command = cargo_command(
                &cargo,
                &toolchain,
                dir,
                &work.join("home"),
                &["run", "--offline", "--quiet"],
            );
            command
                .env("CARGO_TARGET_DIR", work.join(target))
                .env("LAB_STALE_INPUT", value);
            ran(&command, BUILD, true).map(|(_, out, _)| out.trim().to_owned())
        };
        // Each repository has its own commits, so the commit case expects the head of the repository of each tool.
        let head = |dir: &Path| run::output(run::git(dir).args(["rev-parse", "HEAD"])).map(|out| out.trim().to_owned());
        let commit = matches!(case.input, Input::Commit);
        let expect = |dir: &Path, clean: &str| if commit { head(dir) } else { Ok(clean.to_owned()) };
        let before = clean(&expected_dir, "one", &format!("{number}-target-before"))?;
        let first_head = expect(&expected_dir, &before)?;
        change(&expected_dir, case.input)?;
        let after = clean(&expected_dir, "two", &format!("{number}-target-after"))?;
        if before == after || first_head != before || expect(&expected_dir, &after)? != after {
            return Err(format!(
                "{}: a clean build does not show the change of the input",
                case.name
            ));
        }
        for (index, tool) in tools.iter().enumerate() {
            let trial = work.join(format!("{number}-{}", tool.name()));
            write(trial.join("kache.toml"), "")?;
            let dir = make(&trial.join("case"), case)?;
            let server = match tool {
                Tool::Sccache(sccache) => Some(Sccache::start(sccache, &trial)?),
                _ => None,
            };
            let output = |value: &str| {
                let mut command = tool_command(tool, (&cargo, &toolchain, &compiler), (&trial, &dir), server.as_ref());
                command.env("LAB_STALE_INPUT", value);
                ran(&command, BUILD, true).map(|(_, out, _)| out.trim().to_owned())
            };
            let want_before = expect(&dir, &before)?;
            let first = output("one");
            change(&dir, case.input)?;
            let want_after = expect(&dir, &after)?;
            let second = output("two");
            if let Some(server) = server {
                server.stop()?;
            }
            if let Tool::Kache(kache) = tool {
                let mut stop = Command::new(kache);
                stop.args(["daemon", "stop"])
                    .env("KACHE_CACHE_DIR", trial.join("kache"))
                    .env("KACHE_RUNTIME_DIR", trial.join("kache-run"))
                    .env("KACHE_CONFIG", trial.join("kache.toml"));
                // A trial whose commands started no daemon has none to stop, which is no fault.
                drop(stop.output());
            }
            // A tool can print more lines than the program, so the program's line is one of them.
            let shows = |out: &str, want: &str| out.lines().any(|line| line.trim() == want);
            let verdict = match (&first, &second) {
                (Ok(first), Ok(second)) if shows(first, &want_before) && shows(second, &want_after) => "correct",
                (Ok(first), Ok(_)) if !shows(first, &want_before) => "wrong before the change",
                (Ok(_), Ok(_)) => "wrong",
                _ => "failed",
            };
            match verdict {
                "failed" => failed[index] += 1,
                "correct" => {}
                _ => wrong[index] += 1,
            }
            println!("{}: {}: {verdict}", case.name, tool.name());
            w.object_start();
            for (key, value) in [
                ("case", case.name),
                ("tool", tool.name()),
                ("verdict", verdict),
                ("expected_before", want_before.as_str()),
                ("expected_after", want_after.as_str()),
            ] {
                w.key(key);
                w.string(value);
            }
            for (key, value) in [("before", &first), ("after", &second)] {
                w.key(key);
                match value {
                    Ok(text) => w.string(text),
                    Err(error) => w.string(&format!("error: {}", run::tail(error))),
                }
            }
            w.object_end();
        }
    }
    w.array_end();
    w.key("counts");
    w.object_start();
    for (index, tool) in tools.iter().enumerate() {
        w.key(tool.name());
        w.object_start();
        for (key, count) in [
            ("cases", CASES.len()),
            ("wrong", wrong[index]),
            ("failed", failed[index]),
        ] {
            w.key(key);
            w.u64(count as u64);
        }
        w.object_end();
        println!(
            "summary: {}: {} wrong and {} failed of {} cases",
            tool.name(),
            wrong[index],
            failed[index],
            CASES.len()
        );
    }
    w.object_end();
    w.object_end();
    let path = bench::baseline_dir()?.join("stale.jsonl");
    let mut file = (fs::OpenOptions::new().create(true).append(true))
        .open(&path)
        .map_err(named(&path))?;
    writeln!(file, "{}", w.finish()).map_err(named(&path))?;
    println!("records: {}", path.display());
    // A failed case of subrosa reports a build that stopped, and the record keeps it. Only a wrong result fails the run.
    let ours = tools.len() - 1;
    if wrong[ours] > 0 {
        return Err(format!("subrosa: {} wrong results", wrong[ours]));
    }
    work.keep = false;
    let counts = (tools.iter().enumerate())
        .map(|(index, tool)| Count {
            tool: tool.name(),
            wrong: wrong[index],
            failed: failed[index],
        })
        .collect();
    Ok((CASES.len(), counts))
}

/// Writes the files of `case` into `dir` with the input `one`, and commits them with a lock in a new repository.
fn make(dir: &Path, case: &Case) -> Result<PathBuf, String> {
    for (path, text) in case.files {
        write(dir.join(path), text)?;
    }
    if let Input::File(file) = case.input {
        write(dir.join(file), "one\n")?;
    }
    bench::git(dir, &["init", "-q", "--object-format=sha1", "--initial-branch=main"])?;
    let mut lock = Command::new("cargo");
    lock.current_dir(dir).args(["generate-lockfile", "--offline"]);
    bench::plain_cargo(&mut lock, &run::pinned_toolchain()?.channel);
    run::output(&mut lock)?;
    bench::git(dir, &["add", "--all"])?;
    bench::git(
        dir,
        &[
            "-c",
            "user.name=lab",
            "-c",
            "user.email=lab@localhost",
            "commit",
            "-q",
            "-m",
            "case",
        ],
    )?;
    Ok(dir.to_owned())
}

/// Changes the undeclared input of a case in `dir`. A variable changes in the environment of the next run.
fn change(dir: &Path, input: Input) -> Result<(), String> {
    match input {
        Input::File(file) => write(dir.join(file), "two\n"),
        Input::Variable => Ok(()),
        Input::Commit => bench::git(
            dir,
            &[
                "-c",
                "user.name=lab",
                "-c",
                "user.email=lab@localhost",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "change",
            ],
        ),
    }
}

/// The command of `tool` that runs the case in `dir` with the state of `trial`.
fn tool_command(
    tool: &Tool,
    (cargo, toolchain, compiler): (&Path, &str, &[String]),
    (trial, dir): (&Path, &Path),
    server: Option<&Sccache>,
) -> Command {
    let args = ["run", "--offline", "--quiet"];
    match tool {
        Tool::Subrosa(sr) => sr_command(sr, dir, (&trial.join("store"), compiler), &["--offline", "run"]),
        Tool::Base(base, own) => base.command((cargo, own, compiler), (dir, trial), (&args, &args)).0,
        _ => {
            let mut command = cargo_command(cargo, toolchain, dir, &trial.join("home"), &args);
            if let Some(server) = server {
                server.wrap(&mut command);
            }
            if let Tool::Kache(kache) = tool {
                command
                    .env("RUSTC_WRAPPER", kache)
                    .env("KACHE_CACHE_DIR", trial.join("kache"))
                    .env("KACHE_RUNTIME_DIR", trial.join("kache-run"))
                    .env("KACHE_CONFIG", trial.join("kache.toml"))
                    .env("KACHE_CACHE_EXECUTABLES", "1");
            }
            command
        }
    }
}
