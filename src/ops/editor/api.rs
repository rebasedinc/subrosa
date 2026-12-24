//! The public names of the libraries that the members of a saved check link, for completion (task 14a, D2 step 2 and
//! D3). After a saved check, the editor runs one compile for each `.rmeta` of a dependency that the store lacks, and one
//! for the sysroot of each toolchain. Each compile loads the fact collector with `SR_FACTS_API` (`evidence::collector`),
//! which reads the names from the metadata, so no dependency and no standard library is checked again. The store keeps
//! each result beside the collector, by the digest of the `.rmeta`, so each project, worktree and agent shares it.

use std::{
    cell::RefCell,
    ffi::OsString,
    path::{Path, PathBuf},
    time::Duration,
};

use crate::{
    digest::B3,
    evidence::collected::{self, Collected},
    model::hash::FastMap,
    source::archive,
    sys::{
        process::{self, ProcessSpec, Status},
        rt,
    },
};

/// The longest compile of one set of public names.
const DEADLINE: Duration = Duration::from_secs(120);

/// The directory below the toolchain area of the store of the public names of the `.rmeta` with the digest `rmeta`, or of
/// the sysroot for `None`, beside the collector of `collector`. The store keeps or removes them with the collector.
pub(super) fn dir(collector: &B3, rmeta: Option<&B3>) -> String {
    let library = collected::file(collector);
    let dir = library.rsplit_once('/').map_or("", |(dir, _)| dir);
    let name = rmeta.map_or_else(|| "sysroot".to_owned(), |rmeta| rmeta.hex().digits(64).to_string());
    format!("{dir}/api/{name}")
}

/// The public names in `dir`. Their file has the digest of its bytes as its name, so a damaged one gives none.
pub(super) fn open(dir: &Path) -> Option<Collected> {
    let file = Collected::find(dir)?;
    let holds = crate::sys::fs::digest(&file).map(|digest| file.file_name() == Some(name(&digest).as_ref()));
    Collected::open(&file, holds).ok()
}

/// The name of the file of public names with the digest `digest`.
fn name(digest: &B3) -> String {
    format!("{}.{}", digest.hex().digits(64), collected::EXTENSION)
}

/// The `.rmeta` among the `artifacts` of a compile, with its digest.
pub(super) fn rmeta(artifacts: &[(String, B3)]) -> Option<&(String, B3)> {
    (artifacts.iter()).find(|(name, _)| name.ends_with(".rmeta"))
}

/// One compile of public names: the directory of its result, the source of its crate, and its other arguments.
#[derive(Clone, Debug)]
pub(super) struct Job {
    dir: PathBuf,
    source: String,
    args: Vec<OsString>,
    /// The crates whose public names it writes, separated by `,`.
    crates: String,
}

impl Job {
    /// The compile of the public names of the sysroot into `dir`.
    pub(super) fn sysroot(dir: PathBuf) -> Self {
        let source =
            "extern crate alloc;\nextern crate core;\nextern crate proc_macro;\nextern crate std;\n".to_owned();
        Self {
            dir,
            source,
            args: Vec::new(),
            crates: "alloc,core,proc_macro,std".to_owned(),
        }
    }

    /// The compile of the public names of the crate `krate` at `rmeta` into `dir`. The metadata names each crate that it
    /// links, which the compile loads from `dirs`.
    pub(super) fn library(dir: PathBuf, (krate, rmeta): (&str, &Path), dirs: impl Iterator<Item = PathBuf>) -> Self {
        let mut named = OsString::from(format!("{krate}="));
        named.push(rmeta);
        let mut args = vec!["--extern".into(), named];
        for dir in dirs {
            let mut search = OsString::from("dependency=");
            search.push(dir);
            args.extend(["-L".into(), search]);
        }
        Self {
            dir,
            source: format!("extern crate {krate};\n"),
            args,
            crates: krate.to_owned(),
        }
    }

    /// The directory of its result.
    pub(super) fn dir(&self) -> &Path {
        &self.dir
    }
}

/// The record of a failed compile of public names, beside the directory of its result. It holds the end of the output of
/// rustc, and no later save runs the compile again.
pub(super) fn failed(dir: &Path) -> PathBuf {
    dir.with_extension("failed")
}

/// The variables of a compile that the editor starts: `env`, without those that select what the collector writes. Its
/// output depends only on its inputs.
pub(super) fn variables(env: &FastMap<String, String>) -> Vec<(OsString, OsString)> {
    env.iter()
        .filter(|(name, _)| !matches!(name.as_str(), "RUSTC_BOOTSTRAP" | "SR_FACTS_API"))
        .map(|(name, value)| (name.into(), value.into()))
        .collect()
}

/// Runs `jobs`, at most one for each token of the runtime at once, with `rustc`, which loads the collector at `collector`,
/// and the variables `env`. A compile that fails leaves its record ([`failed`]). A compile that does not start or end
/// leaves no file, so a later save tries again.
pub(super) async fn run(runtime: &rt::Context, compiler: (&Path, &Path, &FastMap<String, String>), jobs: Vec<Job>) {
    let jobs = RefCell::new(jobs.into_iter());
    let next = || jobs.borrow_mut().next();
    let worker = async || {
        while let Some(job) = next() {
            one(runtime, compiler, job).await;
        }
    };
    rt::all((0..runtime.tokens().count()).map(|_| worker()).collect()).await;
}

/// Processes that need the same names at the same time run one compile. The others wait until it ends, also when its
/// process stops. At the deadline of a compile, a process that still waits runs its own.
async fn one(runtime: &rt::Context, (rustc, collector, env): (&Path, &Path, &FastMap<String, String>), job: Job) {
    let (dir, source) = (job.dir.clone(), job.source);
    let area = dir.parent().map(Path::to_owned).unwrap_or_default();
    // The lock below gives the first error of an area that this process cannot make.
    (runtime.blocking(0, move || std::fs::create_dir_all(area)).await).unwrap_or_default();
    let made = |dir: &Path| failed(dir).exists() || open(dir).is_some();
    let lock = rt::until(rt::sleep(DEADLINE), archive::exclusive(runtime, &job.dir, made)).await;
    if matches!(lock, Ok(Ok(None) | Err(_))) {
        return;
    }
    let private = runtime
        .blocking(0, move || {
            let private = crate::sys::fs::unique(&dir.with_extension("build"));
            std::fs::create_dir(&private).ok()?;
            std::fs::write(private.join("sr_api.rs"), source).ok()?;
            Some(private)
        })
        .await;
    let Some(private) = private else { return };
    let mut backend = OsString::from("-Zcodegen-backend=");
    backend.push(collector);
    let mut args: Vec<OsString> = [
        "--edition=2021",
        "--crate-name=sr_api",
        "--crate-type=lib",
        "--emit=metadata",
        "--cap-lints=allow",
    ]
    .map(Into::into)
    .into();
    args.extend([backend, "-o".into(), private.join("libsr_api.rmeta").into()]);
    args.extend(job.args);
    args.push(private.join("sr_api.rs").into());
    let mut vars = variables(env);
    // A stable compiler takes the option of the collector only with `RUSTC_BOOTSTRAP`.
    vars.extend([
        ("RUSTC_BOOTSTRAP".into(), "1".into()),
        ("SR_FACTS_API".into(), job.crates.into()),
    ]);
    let spec = ProcessSpec {
        stdout: false,
        deadline: Some(DEADLINE),
        ..ProcessSpec::new(rustc.to_path_buf(), args, vars, private.clone())
    };
    let ran = match runtime.tokens().acquire().await {
        Ok(token) => process::run(runtime, &spec, &token, std::future::pending(), |_| {}).await,
        Err(error) => Err(error),
    };
    let dir = job.dir;
    runtime
        .blocking(0, move || {
            match ran {
                Ok(result) if result.status == Status::Exited(0) => drop(publish(&private, &dir)),
                Ok(result) => {
                    use std::io::Read;
                    let mut record = format!("rustc stopped: {}\n", result.status.ended(Some(DEADLINE))).into_bytes();
                    // An unreadable capture leaves only the first line.
                    drop((result.stderr.reader()).and_then(|errors| errors.take(64 << 10).read_to_end(&mut record)));
                    drop(std::fs::write(failed(&dir), record));
                }
                Err(_) => {}
            }
            drop(std::fs::remove_dir_all(&private));
        })
        .await;
}

/// Moves the public names that a compile wrote in `private` to `dir`, in the place of a damaged file. A peer that waited
/// until the deadline can publish the same names.
fn publish(private: &Path, dir: &Path) -> std::io::Result<()> {
    let written = Collected::find(private).ok_or(std::io::ErrorKind::NotFound)?;
    let name = name(&crate::sys::fs::digest(&written)?);
    // The first error of the removal is that `dir` does not exist.
    std::fs::remove_dir_all(dir).unwrap_or_default();
    std::fs::create_dir_all(dir)?;
    std::fs::rename(written, dir.join(name))
}
