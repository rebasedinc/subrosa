//! Build the native release with the pinned toolchain and the embedded tracer.
//! Each archive contains the host executable, its license, and the entry `RELEASE` with its version and its revision:
//! a zip on Windows, and a gzip tar elsewhere.

use std::{fs, io::Write, path::Path, process::Command};

use subrosa::{
    digest::Sha256,
    format::{gzip, tar, zip},
    ops::release,
    project::supply,
};

use crate::{
    manifest,
    run::{Sr, named, probe, read, root, step, write},
};

const USAGE: &str =
    "usage: cargo xtask dist build [target] | cargo xtask dist check <old-dir> <dir> | cargo xtask dist publish <tag>";

/// Build, check or publish a release.
pub(crate) fn run(args: &[std::ffi::OsString]) -> Result<(), String> {
    let host = release::HOST.ok_or("this host has no release")?;
    let out = root().join("target/dist/release");
    match args {
        [verb] if verb == "build" => build(host, &out),
        [verb, target] if verb == "build" => {
            let target = target.to_str().ok_or(USAGE)?;
            let musl = target.strip_suffix("-linux-musl");
            if target != host && (musl.is_none() || musl != host.strip_suffix("-linux-gnu")) {
                return Err(format!("the release runner for {host} cannot build {target}"));
            }
            build(target, &out)
        }
        [verb, old, next] if verb == "check" => check(host, Path::new(old), Path::new(next)),
        [verb, tag] if verb == "publish" => publish(tag.to_str().ok_or("a release tag must be Unicode")?),
        _ => Err(USAGE.to_owned()),
    }
}

fn build(target: &str, out: &Path) -> Result<(), String> {
    let git = |args: &[&str]| crate::run::output(Command::new("git").args(args).current_dir(root()));
    let revision = git(&["rev-parse", "HEAD"])?;
    if !git(&["status", "--porcelain", "--untracked-files=normal"])?.is_empty() {
        return Err("a release requires a clean checkout".into());
    }
    let dir = root().join("target/dist");
    let sr = Sr::build("dist: cargo builds subrosa", &dir.join("stage0"), &dir.join("store"))?;
    let words = [
        "build",
        "--locked",
        "--profile",
        "dist",
        "--target",
        target,
        "--package",
        "subrosa",
        "--kind",
        "bin",
        // The editor preview ships in each archive (owner, 2026-12-20). The native linter has its own release.
        "--features",
        "subrosa/editor",
    ];
    let mut command = sr.command(&words);
    // A revision has its own reports, so a result from the store never meets the reports of another build.
    let links = dir.join("links").join(&revision).join(target);
    fs::create_dir_all(&links).map_err(named(&links))?;
    command.env("SUBROSA_LINKS", &links);
    if target.ends_with("-linux-gnu") {
        let bin = crate::run::output(Command::new("bash").arg(root().join(".github/gnu-release")).arg(target))?;
        let path = std::env::var_os("PATH").unwrap_or_default();
        let dirs = std::iter::once(std::path::PathBuf::from(bin)).chain(std::env::split_paths(&path));
        command.env("PATH", std::env::join_paths(dirs).map_err(|error| error.to_string())?);
    }
    step(&format!("dist: subrosa builds sr for {target}"), &mut command)?;
    let executable = release::program(target);
    let built = root().join("target").join(target).join("dist").join(&executable);
    if target.ends_with("-linux-musl") {
        let elf = crate::run::output(Command::new("readelf").args(["-lW", "-dW"]).arg(&built))?;
        if elf.contains("INTERP") || elf.contains("(NEEDED)") {
            return Err(format!(
                "the {target} release requires a dynamic loader or a shared library"
            ));
        }
    }
    if target.ends_with("-linux-gnu") {
        let versions = crate::run::output(Command::new("readelf").arg("--version-info").arg(&built))?;
        let required: Vec<_> = versions
            .lines()
            .filter_map(|line| line.split_once("Name: GLIBC_")?.1.split_whitespace().next())
            .collect();
        if required.is_empty()
            || required.iter().any(|v| {
                let mut fields = v.split('.');
                fields.next() != Some("2")
                    || fields
                        .next()
                        .and_then(|v| v.parse::<u32>().ok())
                        .is_none_or(|minor| minor > 17)
            })
        {
            return Err(format!("the GNU release requires glibc 2.17: found {required:?}"));
        }
    }
    let version = crate::run::output(Command::new(&built).arg("--version"))?;
    if version != format!("{} {} ({revision})", subrosa::NAME, subrosa::VERSION) {
        return Err(format!("`{version}` does not state the revision {revision}"));
    }
    let program = fs::read(&built).map_err(named(&built))?;
    linked(target, &links, &program)?;
    let license = read(root().join("LICENSE"))?.into_bytes();
    let top = format!("{}-{target}", subrosa::NAME);
    let stated = release::stated(subrosa::VERSION, &revision);
    let archive = if release::windows(target) {
        let files: [(&str, &[u8]); 3] = [
            ("LICENSE", &license),
            (release::STATED, stated.as_bytes()),
            (&executable, &program),
        ];
        zip::write(&top, &files).map_err(|error| format!("{}: {}", built.display(), error.rule))?
    } else {
        let mut writer = tar::Writer::new(&top);
        let refused = |error: tar::Error| format!("{}: {}", built.display(), error.rule);
        writer.file("LICENSE", false, &license).map_err(refused)?;
        writer
            .file(release::STATED, false, stated.as_bytes())
            .map_err(refused)?;
        writer.file(&executable, true, &program).map_err(refused)?;
        gzip::compress(&writer.finish())
    };
    let name = release::archive(target);
    let digest = Sha256::of(&archive);
    write(out.join(&name), &archive)?;
    write(
        out.join(format!("{name}.sha256")),
        release::checksum(&name, &digest).as_bytes(),
    )?;
    write(out.join(format!("{name}.revision")), format!("{revision}\n").as_bytes())?;
    println!("{revision} {}  {}", digest.hex().digits(64), out.join(&name).display());
    Ok(())
}

/// Stops a release that links a file from an unknown source, or whose program does not hold the checked tracers.
/// `build.rs` makes each linker report the files that it reads in `links`.
fn linked(target: &str, links: &Path, program: &[u8]) -> Result<(), String> {
    // rustc deletes its temporary objects, so a missing file has the place of its nearest directory.
    let real = |path: &str| {
        let path = root().join(path);
        let found = path.ancestors().find_map(|at| fs::canonicalize(at).ok());
        found.unwrap_or(path).to_string_lossy().replace('\\', "/")
    };
    let rust = format!("{}/lib/rustlib/", real(&probe("rustc", &["--print", "sysroot"])?));
    let own = format!("{}/", real("target"));
    // Each approved source, and the license of its files. The gate checks the licenses of the packages in this build.
    let sources = [
        (&*rust, "MIT AND Apache-2.0 WITH LLVM-exception AND (MIT OR Apache-2.0)"),
        (
            &*format!("{own}dist/sysroot_linux-"),
            "LGPL-2.1-or-later AND LGPL-2.1-or-later WITH GCC-exception-2.0 AND LGPL-2.1-or-later WITH GCC-exception-2.0-note",
        ),
        (&*own, "Apache-2.0"),
        ("/usr/lib/gcc/", "GPL-3.0-or-later WITH GCC-exception-3.1"),
        ("/SDKs/MacOSX", "LicenseRef-Apple-Xcode-SDK"),
        ("/VC/Tools/MSVC/", "LicenseRef-Microsoft-Visual-Studio"),
        ("/Windows Kits/10/", "LicenseRef-Microsoft-Windows-SDK"),
    ];
    let allowed = manifest::read(&root().join("subrosa.toml"), |document| {
        let mut table = document.root();
        for key in ["policy", "supply-chain"] {
            table = manifest::keyed(document.table(table, key), key)?.ok_or("no supply-chain policy")?;
        }
        manifest::strings(document, table, "licenses")?.ok_or_else(|| "the policy allows no license".to_owned())
    })?;
    let musl = target.contains("-linux-").then_some("tracer-musl");
    for name in ["sr", "tracer"].into_iter().chain(musl) {
        let files = inputs(target, links, name)?;
        if !files.iter().any(|file| real(file).starts_with(&rust)) {
            return Err(format!("the linker report of `{name}` names no Rust library"));
        }
        for file in &files {
            let path = real(file);
            let (_, license) = (sources.iter())
                .find(|(source, _)| path.contains(source))
                .ok_or_else(|| format!("the link of `{name}` read `{file}` from the unapproved source `{path}`"))?;
            if !supply::licensed(license, |id| allowed.iter().any(|allowed| allowed == id)) {
                return Err(format!("the policy does not allow `{license}` of `{file}`"));
            }
        }
        eprintln!("   {name}: {} linked files, each from an approved source", files.len());
        if name != "sr" {
            let copy = links.join(name);
            let tracer = fs::read(&copy).map_err(named(&copy))?;
            if tracer.is_empty() || !program.windows(tracer.len()).any(|bytes| bytes == tracer) {
                return Err(format!("the program does not hold {}", copy.display()));
            }
        }
    }
    Ok(())
}

/// The files that the linker of `name` read, from its report in `links`.
fn inputs(target: &str, links: &Path, name: &str) -> Result<Vec<String>, String> {
    let report = format!("{name}.files");
    if release::windows(target) {
        // The report is a tar of the inputs, which names `C:\file` as `<name>/C/file`. The tar of Git takes the `C:` of a
        // path for a host, so it gets the name of the report alone.
        let mut list = Command::new("tar");
        let list = crate::run::output(list.args(["-tf", &report]).current_dir(links))?;
        let input = |line: &str| {
            let (drive, path) = line.split_once('/')?.1.split_once('/')?;
            Some(format!("{drive}:/{path}"))
        };
        return Ok(list.lines().filter_map(input).collect());
    }
    let path = links.join(report);
    let list = fs::read(&path).map_err(named(&path))?;
    let list = String::from_utf8_lossy(&list);
    let files: Vec<_> = if target.contains("-apple-") {
        // Each record is a kind, a path and a NUL. The kind of an input is 0x10.
        list.split('\0')
            .filter_map(|record| record.strip_prefix('\x10'))
            .collect()
    } else {
        // The report is a makefile, in which each input has a rule of its own: `<path>:`.
        list.lines().filter_map(|line| line.strip_suffix(':')).collect()
    };
    Ok(files.into_iter().map(str::to_owned).collect())
}

/// Rehearses the installation, the update, the rollback, and the removal outside the checkout. The directories `old`
/// and `next` each hold the signed archive of one release, and the two archives differ.
fn check(host: &str, old: &Path, next: &Path) -> Result<(), String> {
    let absolute = |dir: &Path| std::path::absolute(dir).map_err(named(&dir));
    let (old_dir, next_dir) = (absolute(old)?, absolute(next)?);
    let dir = crate::scratch::Scratch::new("dist-check").map_err(|error| error.to_string())?;
    let (home, project) = (dir.join("home"), dir.join("hello"));
    for path in [
        &home,
        &project,
        &home.join("AppData/Local"),
        &home.join("AppData/Roaming"),
    ] {
        fs::create_dir_all(path).map_err(named(&path))?;
    }
    let bin = home.join(".local/bin");
    let mut install = if cfg!(windows) {
        let mut command = clean("powershell", &home, &bin);
        command
            .args(["-NoProfile", "-NonInteractive", "-File"])
            .arg(root().join("installer/install.ps1"));
        command
    } else {
        let mut command = clean("sh", &home, &bin);
        command.arg(root().join("installer/install.sh"));
        command
    };
    install.env("SUBROSA_RELEASES", &old_dir).current_dir(&project);
    step("install the previous signed release", &mut install)?;
    let sr = bin.join(release::program(host));
    let previous = bin.join(format!("sr-previous{}", std::env::consts::EXE_SUFFIX));
    let installed = |path: &Path| fs::read(path).map(|bytes| Sha256::of(&bytes)).map_err(named(path));
    let first = installed(&sr)?;
    let run = |words: &[&str]| {
        let mut command = clean(&sr, &home, &bin);
        command
            .args(words)
            .env("SUBROSA_RELEASES", &next_dir)
            .current_dir(&project);
        command
    };
    // The installer gives the update to the new `sr`, as for a user who installs again.
    step(
        "update to the signed candidate",
        install.env("SUBROSA_RELEASES", &next_dir),
    )?;
    let candidate = installed(&sr)?;
    if candidate == first || installed(&previous)? != first {
        return Err("the update must install different bytes and retain the previous executable".into());
    }
    step("run the candidate", &mut run(&["--version"]))?;
    step("show the editor preview", &mut run(&["lsp", "--help"]))?;
    if run(&["lint"])
        .output()
        .map_err(|error| error.to_string())?
        .status
        .success()
    {
        return Err("a release archive must not hold `sr lint`".into());
    }
    step("initialize a new project", &mut run(&["init"]))?;
    let pin = crate::run::pinned_toolchain()?.channel;
    let sysroot = probe("rustc", &["--print", "sysroot"])?;
    let manifest = project.join(subrosa::MANIFEST);
    fs::File::options()
        .append(true)
        .open(&manifest)
        .and_then(|mut file| writeln!(file, "\n[toolchain]\nchannel = \"{pin}\""))
        .map_err(named(&manifest))?;
    step(
        "check the new project with the installed compiler",
        &mut run(&[
            "--set",
            &format!("toolchains.{pin}={sysroot}"),
            "--set",
            "dist=",
            "check",
        ]),
    )?;
    step("restore the previous release", &mut run(&["self", "rollback"]))?;
    if installed(&sr)? != first || installed(&previous)? != candidate {
        return Err("rollback did not restore the two executable digests".into());
    }
    step("run the restored release", &mut run(&["--version"]))?;
    for file in [&sr, &previous, &bin.join(".sr-install.lock")] {
        fs::remove_file(file).map_err(named(&file))?;
    }
    if fs::read_dir(&bin).map_err(named(&bin))?.next().is_some() {
        return Err(format!("{} still contains installation files", bin.display()));
    }
    println!("dist check passed on {host}. Previous {first}. Candidate {candidate}.");
    Ok(())
}

/// Verify each archive before asking the local SSH agent to sign its checksum. Publish only a complete draft.
fn publish(tag: &str) -> Result<(), String> {
    if tag != format!("subrosa-v{}", subrosa::VERSION) {
        return Err(format!("the product version does not match {tag}"));
    }
    let revision = probe("git", &["rev-parse", "HEAD"])?;
    let remote = probe(
        "gh",
        &[
            "api",
            &format!("repos/rebasedinc/subrosa/git/ref/tags/{tag}"),
            "--jq",
            ".object.sha",
        ],
    )?;
    if revision != remote || !probe("git", &["status", "--porcelain"])?.is_empty() {
        return Err("publication requires a clean checkout of the tagged commit".into());
    }
    step(
        "check the tagged commit's CI results",
        Command::new("python3")
            .arg(root().join(".github/verified-run"))
            .arg(&revision),
    )?;
    let dir = crate::scratch::Scratch::new("dist-publish").map_err(|error| error.to_string())?;
    let gh = |verb: &str| {
        let mut command = Command::new("gh");
        command.args(["release", verb, tag, "--repo", subrosa::REPOSITORY]);
        command
    };
    if crate::run::output(gh("view").args([
        "--json",
        "isDraft,isPrerelease",
        "--jq",
        ".isDraft and (.isPrerelease | not)",
    ]))? != "true"
    {
        return Err(format!("{tag} must be a draft of a stable release"));
    }
    step("download the draft release", gh("download").arg("--dir").arg(&*dir))?;
    let file = |name: &str| fs::read(dir.join(name)).map_err(named(dir.join(name)));
    for name in ["install.sh", "install.ps1"] {
        let source = root().join("installer").join(name);
        if file(name)? != fs::read(&source).map_err(named(&source))? {
            return Err(format!("the draft installer {name} differs from the tagged source"));
        }
    }
    let mut checksums = Vec::new();
    for target in release::TARGETS {
        let name = release::archive(target);
        let checksum = release::checksum(&name, &Sha256::of(&file(&name)?));
        if file(&format!("{name}.sha256"))? != checksum.as_bytes() {
            return Err(format!("the checksum of `{name}` differs from its archive"));
        }
        step(
            "verify the archive provenance",
            Command::new("gh")
                .args(["attestation", "verify"])
                .arg(dir.join(&name))
                .args([
                    "--repo",
                    "rebasedinc/subrosa",
                    "--signer-workflow",
                    "rebasedinc/subrosa/.github/workflows/release.yml",
                    "--source-ref",
                    &format!("refs/tags/{tag}"),
                    "--source-digest",
                    &revision,
                ]),
        )?;
        checksums.push((name, checksum));
    }
    checksums.sort_unstable();
    let aggregate: String = checksums.iter().map(|(_, checksum)| checksum.as_str()).collect();
    if file("sha256.sum")? != aggregate.as_bytes() {
        return Err("sha256.sum differs from the signed archive checksums".into());
    }
    let mut unsigned = Vec::new();
    for (name, _) in &checksums {
        let path = dir.join(format!("{name}.sha256"));
        if !path.with_added_extension("sig").try_exists().map_err(named(&path))? {
            unsigned.push(path);
        }
    }
    if !unsigned.is_empty() {
        let key = probe("git", &["config", "--path", "user.signingkey"])?;
        step(
            "sign the verified checksums",
            Command::new("ssh-keygen")
                .args([
                    "-Y",
                    "sign",
                    "-f",
                    &key,
                    "-n",
                    release::NAMESPACE,
                    "-O",
                    "hashalg=sha256",
                ])
                .args(&unsigned),
        )?;
    }
    for (name, checksum) in checksums {
        if !release::verified(&file(&format!("{name}.sha256.sig"))?, &checksum) {
            return Err(format!("the receipt of `{name}` does not authenticate it"));
        }
    }
    if fs::read_dir(&*dir).map_err(named(&*dir))?.count() != 3 + 3 * release::TARGETS.len() {
        return Err("the release draft contains unexpected assets".into());
    }
    if !unsigned.is_empty() {
        let signatures = unsigned.iter().map(|path| path.with_added_extension("sig"));
        step("upload the verified signatures", gh("upload").args(signatures))?;
    }
    step("publish the release", gh("edit").args(["--draft=false", "--latest"]))
}

/// The command `program` with only the variables that a new user of this host has: the home `home`, and a `PATH` of the
/// directory `bin` of `sr` and of the system. A Windows user also has the directories of the system and of the user.
fn clean(program: impl AsRef<std::ffi::OsStr>, home: &Path, bin: &Path) -> Command {
    let mut command = Command::new(program);
    command.env_clear();
    if cfg!(windows) {
        let system = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_owned());
        let path = format!(
            r"{};{system}\System32;{system}\System32\OpenSSH;{system};{system}\System32\WindowsPowerShell\v1.0",
            bin.display()
        );
        let local = home.join("AppData").join("Local");
        command
            .env("Path", path)
            .env("SystemRoot", &system)
            .env("USERPROFILE", home)
            .env("LOCALAPPDATA", &local)
            .env("APPDATA", home.join("AppData").join("Roaming"))
            .env("TEMP", &local)
            .env("TMP", &local);
        for name in SYSTEM {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
    } else {
        command
            .env("HOME", home)
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .env("TMPDIR", std::env::temp_dir());
    }
    command
}

/// The variables of the system that each session of a Windows user has, which a check takes from this session.
const SYSTEM: [&str; 18] = [
    "ALLUSERSPROFILE",
    "COMPUTERNAME",
    "ComSpec",
    "CommonProgramFiles",
    "CommonProgramFiles(x86)",
    "NUMBER_OF_PROCESSORS",
    "OS",
    "PATHEXT",
    "PROCESSOR_ARCHITECTURE",
    "PROCESSOR_IDENTIFIER",
    "ProgramData",
    "ProgramFiles",
    "ProgramFiles(x86)",
    "ProgramW6432",
    "PUBLIC",
    "SystemDrive",
    "USERNAME",
    "windir",
];
