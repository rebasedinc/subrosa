//! Target links with the selected Rust distribution and local SDKs. A glibc version restricts the symbols that the
//! linker can resolve. It never enters the triple that selects Rust components or dependencies.

use super::{Toolchain, probe};
use crate::{
    diagnostic::Diagnostic,
    digest::{B3, B3Stream},
    engine::{
        Cx, Failure,
        inputs::{Digest, DirEntries, EnvOs, PathKind, RealPath, kind_value},
    },
    format::log::elf,
    model::Names,
    plan::{Codegen, Unit},
    project,
    sys::{fs as files, rt},
};
use std::{
    collections::BTreeSet,
    ffi::OsString,
    fmt::Write as _,
    fs, io,
    path::{Path, PathBuf},
};

pub(crate) const SELF_CONTAINED: &str = "-Clink-self-contained=yes";
const ARM: &str = "aarch64-unknown-linux-gnu";
const X86: &str = "x86_64-unknown-linux-gnu";

/// Rust publishes the MinGW libraries separately from the startup objects in rust-std.
pub(crate) fn mingw(triple: &str) -> bool {
    matches!(
        triple,
        "x86_64-pc-windows-gnu" | "aarch64-pc-windows-gnullvm" | "x86_64-pc-windows-gnullvm"
    )
}

/// The Rust target and the minor glibc version of an explicit deployment request.
pub(crate) fn split(name: &str) -> Result<(&str, Option<u8>), Failure> {
    let Some((triple, version)) = name
        .split_once('.')
        .filter(|(triple, _)| triple.ends_with("-linux-gnu"))
    else {
        return Ok((name, None));
    };
    if matches!(triple, ARM | X86)
        && let Some(minor) = version.strip_prefix("2.").filter(|v| v.len() == 2)
        && let Ok(minor @ 17..=44) = minor.parse::<u8>()
    {
        return Ok((triple, Some(minor)));
    }
    Err(vec![
        Diagnostic::error("SR4031", format!("unsupported glibc baseline in `{name}`"))
            .help("use aarch64-unknown-linux-gnu or x86_64-unknown-linux-gnu with a suffix from .2.17 through .2.44"),
    ])
}

fn loader(arm: bool) -> &'static str {
    if arm {
        "/lib/ld-linux-aarch64.so.1"
    } else {
        "/lib64/ld-linux-x86-64.so.2"
    }
}

fn fail(reason: impl std::fmt::Display) -> Failure {
    vec![Diagnostic::error(
        "SR4031",
        format!("cannot prepare the target libraries: {reason}"),
    )]
}

fn linker(toolchain: &Toolchain) -> PathBuf {
    toolchain
        .sysroot
        .join("lib/rustlib")
        .join(&toolchain.host)
        .join("bin")
        .join(format!("rust-lld{}", std::env::consts::EXE_SUFFIX))
}

async fn directory(cx: &mut Cx<'_>, toolchain: &Toolchain, name: &str) -> Result<PathBuf, Failure> {
    let mut id = B3Stream::default();
    for input in [
        include_bytes!("portable.rs").as_slice(),
        include_bytes!("portable/symbols.in"),
        include_bytes!("portable/start.in"),
        include_bytes!("portable/aarch64.s"),
        include_bytes!("portable/x86_64.s"),
    ] {
        id.update(B3::of(input).as_bytes());
    }
    id.update(toolchain.identity.digest().as_bytes());
    let lld = linker(toolchain);
    let binary = (*cx.get::<Digest>(&lld).await?).ok_or_else(|| fail(format!("missing `{}`", lld.display())))?;
    id.update(binary.as_bytes());
    let store = cx.store().ok_or_else(|| fail("no store"))?;
    Ok(store.join("linux").join(name).join(id.digest().to_string()))
}

async fn location(cx: &mut Cx<'_>, name: &str) -> Result<Option<PathBuf>, Failure> {
    Ok(cx
        .get::<EnvOs>(&name.to_owned())
        .await?
        .as_ref()
        .as_ref()
        .map(PathBuf::from))
}

async fn exists(cx: &mut Cx<'_>, path: &Path) -> Result<bool, Failure> {
    Ok(*cx.get::<PathKind>(&path.to_owned()).await? == Some(kind_value(files::EntryKind::File)))
}

/// Use an explicitly configured SDK. A check without a final link still works without the SDK.
async fn sdk(cx: &mut Cx<'_>, toolchain: &Toolchain, triple: &str) -> Result<Option<(PathBuf, Vec<String>)>, Failure> {
    if triple == "aarch64-linux-android" {
        let Some(ndk) = location(cx, "ANDROID_NDK_HOME")
            .await?
            .filter(|path| path.is_absolute())
        else {
            return Ok(None);
        };
        let host = if cfg!(windows) {
            "windows-x86_64"
        } else if cfg!(target_os = "macos") {
            "darwin-x86_64"
        } else {
            "linux-x86_64"
        };
        let dir = ndk.join("toolchains/llvm/prebuilt").join(host);
        let clang = dir.join("bin").join(format!("clang{}", std::env::consts::EXE_SUFFIX));
        // NDK installations can alias both the root and clang. Track the alias and execute the physical file.
        if let Some(driver) = cx.get::<RealPath>(&clang).await?.as_ref()
            && exists(cx, driver).await?
            && exists(cx, &dir.join("sysroot/usr/lib/aarch64-linux-android/21/libc.so")).await?
        {
            return Ok(Some((
                driver.clone(),
                vec!["-Clink-arg=--target=aarch64-linux-android21".to_owned()],
            )));
        }
    } else if !cfg!(windows) && matches!(triple, "x86_64-pc-windows-msvc" | "aarch64-pc-windows-msvc") {
        let (Some(vc), Some(sdk), Some(version)) = (
            location(cx, "VCToolsInstallDir").await?,
            location(cx, "WindowsSdkDir").await?,
            location(cx, "WindowsSDKVersion").await?,
        ) else {
            return Ok(None);
        };
        if !vc.is_absolute() || !sdk.is_absolute() || version.components().count() != 1 || version.file_name().is_none()
        {
            return Ok(None);
        }
        let arch = if triple.starts_with("x86_64") { "x64" } else { "arm64" };
        let libs = sdk.join("Lib").join(version);
        let mut flags = vec!["-Clinker-flavor=lld-link".to_owned()];
        for (dir, name) in [
            (vc.join("lib"), "libcmt.lib"),
            (libs.join("um"), "kernel32.lib"),
            (libs.join("ucrt"), "libucrt.lib"),
        ] {
            let path = dir.join(arch);
            if !exists(cx, &path.join(name)).await? {
                return Ok(None);
            }
            flags.push(format!(
                "-Lnative={}",
                path.to_str().ok_or_else(|| fail("the SDK path is not UTF-8"))?
            ));
        }
        return Ok(Some((linker(toolchain), flags)));
    }
    Ok(None)
}

/// A library that needs no native linker must remain buildable on a machine without an SDK.
pub(crate) fn prerequisite(triple: &str, host: &str) -> Result<(), Failure> {
    if triple == host {
        return Ok(());
    }
    let missing = match triple {
        "aarch64-linux-android" => "set ANDROID_NDK_HOME to an installed NDK with API 21",
        "x86_64-pc-windows-msvc" | "aarch64-pc-windows-msvc" if !cfg!(windows) => {
            "set VCToolsInstallDir, WindowsSdkDir and WindowsSDKVersion for a licensed local MSVC and Windows SDK"
        }
        "x86_64-unknown-freebsd" | "aarch64-unknown-freebsd" | "x86_64-unknown-netbsd" | "aarch64-unknown-netbsd" => {
            "provide a target linker with the matching BSD sysroot"
        }
        _ => return Ok(()),
    };
    Err(vec![
        Diagnostic::error("SR4031", format!("no target linker for `{triple}`"))
            .help(format!("{missing}, or set linker in [target.{triple}]")),
    ])
}

/// Only the target classes take the link settings. The host can have the same triple and a different libc.
pub(crate) async fn configure(
    cx: &mut Cx<'_>,
    toolchain: &Toolchain,
    name: &str,
    classes: &mut [Codegen; 3],
) -> Result<(), Failure> {
    let (triple, floor) = split(name)?;
    let musl = matches!(triple, "x86_64-unknown-linux-musl" | "aarch64-unknown-linux-musl");
    if floor.is_none() && triple == toolchain.host {
        return Ok(());
    }
    let overridden = {
        let names = cx.names().read();
        classes[..2]
            .iter()
            .any(|c| c.linker.is_some() || project::selects_linker(c.flags(&names)))
    };
    if overridden {
        if floor.is_some() {
            return Err(vec![
                Diagnostic::error(
                    "SR4031",
                    format!("an explicit linker overrides the glibc baseline of `{name}`"),
                )
                .help("remove the linker override or supply the matching sysroot with the plain Rust triple"),
            ]);
        }
        return Ok(());
    }
    // A supplied library brings `rust-mingw` ([`super::declared`]). A sysroot of rustup with the library has none.
    let bundled = musl || mingw(triple) && super::facts::supplied(cx, toolchain, triple).await?;
    if floor.is_none() && !bundled {
        if let Some((path, flags)) = sdk(cx, toolchain, triple).await? {
            let program = cx.intern(path.to_str().ok_or_else(|| fail("the linker path is not UTF-8"))?)?;
            for class in &mut classes[..2] {
                class.linker = Some(program);
                for flag in &flags {
                    class.rustflags.push(cx.intern(flag)?);
                }
            }
        }
        return Ok(());
    }
    let lld = linker(toolchain);
    let program = cx.intern(lld.to_str().ok_or_else(|| fail("the linker path is not UTF-8"))?)?;
    let mut flags = vec![cx.intern("-Clinker-flavor=ld.lld")?];
    if bundled {
        flags.push(cx.intern(SELF_CONTAINED)?);
    } else {
        let dir = directory(cx, toolchain, name).await?.join("lib");
        let path = dir.to_str().ok_or_else(|| fail("the store path is not UTF-8"))?;
        flags.push(cx.intern(&format!("-Lnative={path}"))?);
        flags.push(cx.intern(&format!("-Clink-arg={path}/start.o"))?);
        flags.push(cx.intern(&format!("-Clink-arg=--dynamic-linker={}", loader(triple == ARM)))?);
    }
    for class in &mut classes[..2] {
        class.linker = Some(program);
        class.rustflags.extend_from_slice(&flags);
    }
    Ok(())
}

// The generated table groups symbols by architecture, library, first minor version, ABI name and object size.
// The first definition for a symbol gives its default version. Older versions serve explicit references.
type Group = (bool, &'static str, u8, &'static str, u32, &'static str);
const GROUPS: &[Group] = include!("portable/symbols.in");
const LIBS: &[(&str, u8)] = &[
    ("c", 6),
    ("m", 6),
    ("resolv", 2),
    ("pthread", 0),
    ("dl", 2),
    ("rt", 1),
    ("util", 1),
    ("gcc_s", 1),
];

fn library(arm: bool, minor: u8, lib: &str) -> (String, String) {
    let mut asm = String::from("#![no_std]\ncore::arch::global_asm!(r#\"\n");
    let mut versions = String::new();
    let mut symbols = BTreeSet::new();
    let mut serial = 0u32;
    for &(architecture, library, since, version, size, group) in GROUPS {
        if architecture != arm || lib != library || since > minor {
            continue;
        }
        if !versions
            .lines()
            .any(|line| line.split_once(' ').is_some_and(|(name, _)| name == version))
        {
            writeln!(versions, "{version} {{ }};").unwrap_or_default();
        }
        for name in group.split_ascii_whitespace() {
            let at = if symbols.insert(name) { "@@" } else { "@" };
            let (section, kind) = if size == 0 {
                (".text", "function")
            } else {
                (".data", "object")
            };
            writeln!(
                asm,
                "{section}\n.balign 8\n.globl s{serial}\n.type s{serial},%{kind}\n.symver s{serial},{name}{at}{version},remove"
            )
            .unwrap_or_default();
            if size == 0 {
                writeln!(asm, "s{serial}: .quad 0").unwrap_or_default();
            } else {
                writeln!(asm, ".size s{serial},{size}\ns{serial}: .zero {size}").unwrap_or_default();
            }
            serial += 1;
        }
    }
    asm.push_str("\"#, options(raw));\n");
    (asm, versions)
}

fn entry(arm: bool, minor: u8) -> String {
    let (asm, init) = match (arm, minor < 34) {
        (true, true) => (
            include_str!("portable/aarch64.s"),
            "adrp x3, __libc_csu_init\n    add x3, x3, :lo12:__libc_csu_init",
        ),
        (true, false) => (include_str!("portable/aarch64.s"), "mov x3, #0"),
        (false, true) => (include_str!("portable/x86_64.s"), "lea __libc_csu_init(%rip), %rcx"),
        (false, false) => (include_str!("portable/x86_64.s"), "xor %ecx, %ecx"),
    };
    include_str!("portable/start.in").replace("START", &asm.replace("INIT_LOAD", init))
}

fn merged(lib: &str, minor: u8) -> bool {
    minor >= 34 && matches!(lib, "pthread" | "dl" | "rt" | "util")
}

fn outputs(minor: u8) -> impl Iterator<Item = String> {
    std::iter::once(String::from("start.o")).chain(LIBS.iter().map(move |(lib, _)| {
        let ext = if merged(lib, minor) { "a" } else { "so" };
        format!("lib{lib}.{ext}")
    }))
}

/// A byte receipt for the complete set. No other file from the directory may participate in linker search.
fn receipt(path: &Path, minor: u8) -> io::Result<Vec<u8>> {
    let mut value = Vec::new();
    for file in outputs(minor) {
        let (mut file, _) =
            files::open_regular(&path.join(file))?.ok_or_else(|| io::Error::other("missing target library"))?;
        value.extend_from_slice(B3::read(&mut file)?.as_bytes());
    }
    Ok(value)
}

async fn generate(
    runtime: &rt::Context,
    toolchain: &Toolchain,
    (rustc, path): (&Path, &Path),
    (triple, minor): (&str, u8),
) -> Result<(), Failure> {
    let arm = triple == ARM;
    let src = path.join("stub.rs");
    let map = path.join("symbols.map");
    let object = path.join("stub.o");
    for &(lib, major) in LIBS.iter().chain(&[("start", 0)]) {
        let output = path.join(format!("lib{lib}.so"));
        if merged(lib, minor) {
            let archive = output.with_extension("a");
            runtime
                .blocking(0, move || fs::write(archive, b"!<arch>\n"))
                .await
                .map_err(fail)?;
            continue;
        }
        let (source, script) = (src.clone(), map.clone());
        runtime
            .blocking(0, move || {
                if lib == "start" {
                    return fs::write(source, entry(arm, minor));
                }
                let (asm, versions) = library(arm, minor, lib);
                fs::write(source, asm)?;
                fs::write(script, versions)
            })
            .await
            .map_err(fail)?;
        let out = if lib == "start" {
            path.join("start.o")
        } else {
            object.clone()
        };
        let flags = [
            "--crate-type=lib",
            "--edition=2021",
            "--emit=obj",
            "-Cpanic=abort",
            "-Copt-level=2",
            "-Ccodegen-units=1",
            "-Crelocation-model=pic",
            "--target",
            triple,
            "-o",
        ];
        let mut args: Vec<OsString> = flags.into_iter().map(Into::into).collect();
        args.extend([out.into_os_string(), src.clone().into_os_string()]);
        if lib == "start" && minor < 33 {
            args.push("--cfg=old_stat".into());
        }
        probe(runtime, rustc, &args, None).await?;
        if lib != "start" {
            let args = [
                "-flavor".into(),
                "gnu".into(),
                "-shared".into(),
                "-z".into(),
                "noexecstack".into(),
                "--version-script".into(),
                map.clone().into_os_string(),
                "-soname".into(),
                format!("lib{lib}.so.{major}").into(),
                "-o".into(),
                output.into_os_string(),
                object.clone().into_os_string(),
            ];
            probe(runtime, &linker(toolchain), &args, None).await?;
        }
    }
    runtime
        .blocking(0, move || {
            for file in [object, map, src] {
                fs::remove_file(file)?;
            }
            Ok::<_, io::Error>(())
        })
        .await
        .map_err(fail)
}

/// A plan does no assembly. A real link builds its inputs once, under the lock of this compiler and baseline.
pub(crate) async fn prepare(cx: &mut Cx<'_>, toolchain: &Toolchain, rustc: &Path, name: &str) -> Result<(), Failure> {
    let (triple, Some(minor)) = split(name)? else {
        return Ok(());
    };
    let root = directory(cx, toolchain, name).await?;
    let work = root.join("work");
    let lib = root.join("lib");
    let runtime = cx.runtime();
    let (dir, next, target) = (root.clone(), work.clone(), lib.clone());
    let held = runtime
        .blocking(0, move || {
            let lock = files::workspace_lock(&dir, files::wait_workspace)?;
            if target.try_exists()? {
                return Ok::<_, io::Error>(None);
            }
            if next.try_exists()? {
                files::remove_protected(&next)?;
            }
            fs::create_dir(&next)?;
            Ok(Some(lock))
        })
        .await
        .map_err(fail)?;
    if held.is_some() {
        generate(runtime, toolchain, (rustc, &work), (triple, minor)).await?;
        let target = lib.clone();
        runtime
            .blocking(0, move || {
                fs::write(work.join("receipt"), receipt(&work, minor)?)?;
                fs::rename(work, target)
            })
            .await
            .map_err(fail)?;
    }
    let entries = cx.get::<DirEntries>(&lib).await?;
    if !matches!(entries.as_ref(), Some(list) if list.len() == LIBS.len() + 2) {
        return Err(fail(format!("unexpected link inputs at `{}`", lib.display())));
    }
    let expected = cx
        .read(&lib.join("receipt"))
        .await?
        .ok_or_else(|| fail("missing link receipt"))?;
    let mut found = Vec::new();
    for file in outputs(minor) {
        let hash = (*cx.get::<Digest>(&lib.join(&file)).await?).ok_or_else(|| fail(format!("missing `{file}`")))?;
        found.extend_from_slice(hash.as_bytes());
    }
    if &expected[..] != found.as_slice() {
        return Err(fail(format!("modified link inputs at `{}`", lib.display())));
    }
    Ok(())
}

/// Reject a wrong machine, loader or ABI before a stored program can replace the user's executable.
pub(crate) async fn verify(runtime: &rt::Context, name: &str, path: PathBuf) -> Result<(), Failure> {
    let (triple, floor) = split(name)?;
    let machine = match triple {
        ARM if floor.is_some() => "aarch64-unknown-linux",
        X86 if floor.is_some() => "x86_64-unknown-linux",
        "aarch64-unknown-linux-musl" => "aarch64-unknown-linux",
        "x86_64-unknown-linux-musl" => "x86_64-unknown-linux",
        _ => return Ok(()),
    };
    let glibc = floor.map(|minor| (loader(triple == ARM), minor));
    runtime
        .blocking(0, move || {
            let mut file = fs::File::open(path)?;
            let len = file.metadata()?.len();
            elf::linux(&mut file, len, machine, glibc).map_err(|error| io::Error::other(error.0))
        })
        .await
        .map_err(|error| {
            vec![Diagnostic::error(
                "SR4031",
                format!("cannot deploy this program to `{name}`: {error}"),
            )]
        })
}

/// Refuse a program of `unit` among `files` that has nothing to load, which Cargo passes. An empty shared library can be
/// what the project wants.
pub(crate) async fn loads(runtime: &rt::Context, names: &Names, unit: &Unit, files: &[PathBuf]) -> Result<(), Failure> {
    if !unit.harness && !unit.crate_types.has(unit.kind, "bin") {
        return Ok(());
    }
    let files = files.to_vec();
    // The seal reports a file that does not read. A program of Windows is no ELF file. Defender scans a new one at its
    // first open, which takes 0.3 s for ripgrep.
    let loads = |path: &PathBuf| {
        path.extension().is_some_and(|extension| extension == "exe")
            || fs::File::open(path).map_or(true, |mut file| elf::loads(&mut file))
    };
    if runtime.blocking(0, move || files.iter().all(loads)).await {
        return Ok(());
    }
    let names = names.read();
    let (krate, triple) = (names.text(unit.krate), names.text(unit.triple));
    let help = "add the linker script of the chip to the `rustflags` of the target, such as `-Clink-arg=-Tlink.x` for \
                `cortex-m-rt`, or export the entry point";
    Err(vec![
        Diagnostic::error(
            "SR4031",
            format!("the program `{krate}` has nothing to load on `{triple}`"),
        )
        .note("the linker found no entry point and kept no code")
        .help(help),
    ])
}
