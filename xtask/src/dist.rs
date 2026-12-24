//! Build the native release with the pinned toolchain and the embedded tracer.
//! Each archive contains the host executable, its license, and the entry `RELEASE` with its version and its revision:
//! a zip on Windows, and a gzip tar elsewhere.

use std::{fs, path::Path, process::Command};

use subrosa::{
    digest::Sha256,
    format::{gzip, tar, zip},
    ops::release,
    project::supply,
};

use crate::{
    manifest,
    run::{Sr, commit, named, probe, read, root, step, write},
};

const USAGE: &str = "usage: cargo xtask dist build [target]";

/// Build the archive of one release target.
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
        _ => Err(USAGE.to_owned()),
    }
}

fn build(target: &str, out: &Path) -> Result<(), String> {
    let revision = commit()?.ok_or("a release requires a clean checkout")?;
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
