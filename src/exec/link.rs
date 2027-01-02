//! The tools of Mac links and build scripts, immutable object paths for incremental links, and stable object names in
//! incremental Rust archives.

#[cfg(any(target_os = "macos", windows))]
use std::{env, io::Read, process::ExitCode};
#[cfg(target_os = "macos")]
use std::{
    ffi::OsStr,
    io::{BufWriter, Write},
    os::unix::ffi::{OsStrExt, OsStringExt},
    process::Command,
};
use std::{
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(super) use windows::{MSVC_LINKER, MSVC_MACRO, MSVC_OUT, MSVC_STORE};

use crate::engine::{Cx, Failure, Query};

pub(crate) const MSVC_ROLE: &str = "--sr-msvc-linker";

use super::action::Exec;
#[cfg(target_os = "macos")]
use super::action::Miss;
use crate::toolchain::{DEVELOPER_DIR, lower::Listing};
#[cfg(any(target_os = "macos", windows))]
use crate::{cli, sys::process};
use crate::{diagnostic::Diagnostic, format::archive, model::Interner};
#[cfg(target_os = "macos")]
use crate::{format::response, toolchain};

#[cfg(target_os = "macos")]
pub(super) const MAC_LINKER: &str = "SUBROSA_MAC_LINKER";
#[cfg(target_os = "macos")]
pub(super) const MAC_OUT: &str = "SUBROSA_MAC_OUT";
#[cfg(target_os = "macos")]
pub(super) const MAC_RELATIVE_OUT: &str = "SUBROSA_MAC_RELATIVE_OUT";
#[cfg(target_os = "macos")]
pub(super) const MAC_ARGUMENTS: &str = "SUBROSA_MAC_ARGUMENTS";

/// Whether the host program handles private MSVC links. State verifies this input before it reuses lowering. Each
/// such link names the program in `-C linker=`, and rustc takes no argument that is not UTF-8. So a program whose path
/// is not UTF-8 handles none, and each link takes the lld of the toolchain, as a link that `rustflags` names does.
#[derive(Debug)]
pub(crate) struct LinkerEntry;

impl Query for LinkerEntry {
    const NAME: &'static str = "LinkerEntry";
    const INPUT: bool = true;
    type Key = u32;
    type Value = bool;

    async fn compute(_: &mut Cx<'_>, _: &u32) -> Result<bool, Failure> {
        #[cfg(windows)]
        let available =
            process::program().is_some() && env::current_exe().is_ok_and(|program| program.to_str().is_some());
        #[cfg(not(windows))]
        let available = false;
        Ok(available)
    }
}

/// The empty identifier stops dsymutil's search at the private compiler output.
/// The tool then uses the executable name for the dSYM identifier, as it does outside an application bundle.
#[cfg(target_os = "macos")]
pub(super) const BUNDLE_INFO: &str =
    r#"<plist version="1.0"><dict><key>CFBundleIdentifier</key><string></string></dict></plist>"#;

/// Rustc runs `dsymutil` by name. Use the selected Xcode tool before the system launcher.
/// Keep earlier user tools in their search order. Only native compiler and rustdoc links receive this path.
#[cfg(target_os = "macos")]
pub(super) fn debug_tool_path(tools: Option<&crate::toolchain::Xcode>, env: &mut [(OsString, OsString)]) {
    let Some(bin) = tools.and_then(|tools| tools.clang.parent()) else {
        return;
    };
    for (_, value) in env.iter_mut().filter(|(name, _)| name == "PATH") {
        let mut dirs: Vec<_> = std::env::split_paths(value).collect();
        if let Some(at) = dirs.iter().position(|dir| dir == Path::new("/usr/bin")) {
            dirs.insert(at, bin.to_path_buf());
            // A developer directory with a colon cannot form a PATH entry. Keep the caller's search in that case.
            if let Ok(path) = std::env::join_paths(dirs) {
                *value = path;
            }
        }
    }
}

/// The private argument that starts the tool of a launcher of the developer tools, before the path of the launcher and
/// the arguments of its caller. The tracer gives it ([`crate::sys::tracer`]).
#[cfg(target_os = "macos")]
const LAUNCH: &str = "--sr-launch";

/// The tool that `launcher`, a name of the launcher of the developer tools in `/usr/bin`, starts with the arguments
/// `args`: the tool of its name in the selected developer directory, with the SDK and the search paths of xcrun(1). A
/// launcher loads no tracer, and this start reads the same files, so the trace of the tool is complete. The tool gets no
/// `MANPATH`, which only `man` reads. `None` when the launcher must answer itself: it asks `xcodebuild` for an SDK or a
/// toolchain by name, and searches `PATH` for a tool that the directory does not have.
#[cfg(target_os = "macos")]
fn launched(launcher: &Path, args: &[OsString]) -> Option<Command> {
    let given = |name| env::var_os(name).filter(|value| !value.is_empty());
    let name = launcher.file_name()?.to_str()?;
    if given("TOOLCHAINS").is_some() || ["swift", "sourcekit", "lldb"].iter().any(|tool| name.starts_with(tool)) {
        return None;
    }
    let developer = toolchain::selected()?;
    // The launcher gives the tool its real path, and the SDK the spelling of the selection.
    let real = fs::canonicalize(&developer).ok()?;
    let tools = toolchain::DEVELOPER_TOOLS.map(|dir| real.join(dir).join(name));
    let mut command = Command::new(tools.iter().find(|tool| tool.is_file())?);
    command.args(args);
    if given(DEVELOPER_DIR).is_some() {
        command.env(DEVELOPER_DIR, &developer);
    }
    if matches!(name, "make" | "gnumake") {
        return Some(command);
    }
    if let Some(sdk) = given("SDKROOT") {
        return Path::new(&sdk).join("SDKSettings.plist").is_file().then_some(command);
    }
    command.env("SDKROOT", toolchain::implicit_sdk(&developer)?);
    let (mut headers, mut libraries) = (true, true);
    for arg in args.iter().map(|arg| arg.to_string_lossy()) {
        let root = ["-isysroot", "-syslibroot", "-Wl,-syslibroot", "--sysroot"];
        if arg == "-sdk" || root.iter().any(|option| arg.starts_with(option)) {
            return Some(command);
        }
        headers &= arg != "-nostdinc" && !arg.contains("-nostdsysteminc");
        libraries &= arg != "-Z" && arg != "-Wl,-Z";
    }
    for (searched, name, local) in [
        (headers, "CPATH", "/usr/local/include"),
        (libraries, "LIBRARY_PATH", "/usr/local/lib"),
    ] {
        if searched {
            let paths: Vec<OsString> = env::var_os(name).into_iter().chain([local.into()]).collect();
            command.env(name, paths.join(OsStr::new(":")));
        }
    }
    Some(command)
}

/// Resolve the selected developer tool, or leave a request that needs the launcher to the launcher.
#[cfg(target_os = "macos")]
pub(super) fn launch(launcher: &OsStr, args: &[OsString]) -> Command {
    launched(Path::new(launcher), args).unwrap_or_else(|| {
        let mut own = Command::new(launcher);
        own.args(args);
        own
    })
}

/// Handles a private native link, and the start of a developer tool in place of its launcher. A normal start registers
/// the program for later compiler calls.
#[cfg(any(target_os = "macos", windows))]
pub fn linker_entry(program: &Path, args: &[OsString]) -> Option<ExitCode> {
    #[cfg(windows)]
    if let Some(prepared) = windows::command(args) {
        let error = match prepared {
            Ok(None) => return Some(ExitCode::SUCCESS),
            Ok(Some(command)) => process::replace(command),
            Err(error) => error,
        };
        let failed = Diagnostic::error("SR5016", "cannot prepare the MSVC link").note(error.to_string());
        return Some(cli::error(args, &failed));
    }
    let source = match program.is_absolute() {
        true => program.to_path_buf(),
        false => env::current_exe().ok()?,
    };
    #[cfg(target_os = "macos")]
    if let [role, launcher, given @ ..] = args
        && role == LAUNCH
    {
        // The first argument of the caller is the name that the launcher does not use.
        let given = given.get(1..).unwrap_or_default();
        let command = launch(launcher, given);
        let message = format!("cannot start the developer tool `{}`", launcher.display());
        let failed = Diagnostic::error("SR5016", message).note(process::replace(command).to_string());
        return Some(cli::error(args, &failed));
    }
    #[cfg(target_os = "macos")]
    if let Some(out) = env::var_os(MAC_OUT)
        && source == Path::new(&out).with_extension("link")
    {
        let error = match command(args, Path::new(&out)) {
            Ok(command) => process::replace(command),
            Err(error) => error,
        };
        let failed = Diagnostic::error("SR5016", "cannot prepare the Mac link").note(error.to_string());
        return Some(cli::error(args, &failed));
    }
    process::enter(source);
    None
}

/// Gives the compiler the same output spelling in each workspace: a link in `links`, the directory of the links of the
/// root relative to it ([`crate::project::Root::links`]). The flag says whether this call made the link.
pub(super) fn relative_output(root: &Path, links: &Path, store: &Path, out: &Path) -> io::Result<(PathBuf, bool)> {
    let name = out
        .file_name()
        .ok_or_else(|| io::Error::other("the compiler output link has no name"))?;
    let parent = links.join(crate::store::workspace(store));
    crate::sys::fs::confined(root, root, &parent)?;
    let relative = parent.join(name);
    let absolute = root.join(&relative);
    let existing = || -> io::Result<()> {
        if crate::sys::fs::plain(fs::read_link(&absolute)?) == out {
            Ok(())
        } else {
            Err(io::ErrorKind::AlreadyExists.into())
        }
    };
    match existing() {
        Ok(()) => return Ok((relative, false)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    // The workspace listing is already an input. Create entries only below an existing target directory.
    let mut below = parent.components();
    let target = root.join(
        below
            .next()
            .ok_or_else(|| io::Error::other("the link directory is empty"))?,
    );
    if !target.is_dir() {
        return Err(io::ErrorKind::NotFound.into());
    }
    let mut dir = target;
    for part in below {
        dir.push(part);
        match fs::create_dir(&dir) {
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            made => made?,
        }
    }
    crate::sys::fs::confined(root, root, &parent)?;
    match crate::sys::fs::relink(out, &absolute, true) {
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => existing().map(|()| (relative, false)),
        linked => linked.map(|()| (relative, true)),
    }
}

/// The original clang invocation, with immutable paths for files in this compile's output directory.
#[cfg(target_os = "macos")]
fn command(args: &[OsString], out: &Path) -> io::Result<Command> {
    let linker = env::var_os(MAC_LINKER).ok_or_else(|| io::Error::other("the Mac link has no tool"))?;
    let real = fs::canonicalize(out)?;
    let mut outputs = vec![out.to_path_buf()];
    if let Some(relative) = env::var_os(MAC_RELATIVE_OUT).filter(|relative| !relative.is_empty()) {
        let relative = PathBuf::from(relative);
        if relative.is_absolute() || fs::canonicalize(&relative)? != real {
            return Err(io::Error::other("the Mac output link changed"));
        }
        outputs.extend([
            env::current_dir()?.join(&relative),
            Path::new(".").join(&relative),
            relative,
        ]);
    }
    let mut to = real.as_os_str().as_bytes().to_vec();
    to.push(b'/');
    let mut arguments = Vec::new();
    let mut packed = false;
    for argument in args {
        if let Some(file) = argument.as_bytes().strip_prefix(b"@").filter(|file| !file.is_empty()) {
            let file = Path::new(OsStr::from_bytes(file));
            // rustc owns these response files. Clang reads user response files in their original form.
            if file.starts_with(&real) || outputs.iter().any(|out| file.starts_with(out)) {
                arguments.extend(read_response(file)?);
                packed = true;
                continue;
            }
        }
        arguments.push(argument.clone());
    }
    for output in outputs {
        let mut from = output.as_os_str().as_bytes().to_vec();
        from.push(b'/');
        for argument in &mut arguments {
            *argument = output_path(argument, &from, &to);
        }
    }
    let mut command = Command::new(linker);
    for name in [MAC_LINKER, MAC_OUT, MAC_RELATIVE_OUT, MAC_ARGUMENTS] {
        command.env_remove(name);
    }
    if packed {
        let path = env::var_os(MAC_ARGUMENTS).ok_or_else(|| io::Error::other("the Mac link has no argument file"))?;
        let mut file = BufWriter::new(fs::File::create(&path)?);
        for argument in &arguments {
            response::write(argument.as_bytes(), &mut file)?;
        }
        file.flush()?;
        let mut at = OsString::from("@");
        at.push(path);
        command.arg(at);
    } else {
        command.args(arguments);
    }
    Ok(command)
}

/// Reads the bounded response file of rustc. LLVM removes a UTF-8 byte-order mark before tokenization.
#[cfg(target_os = "macos")]
fn read_response(path: &Path) -> io::Result<Vec<OsString>> {
    let bytes = response_bytes(path)?;
    let input = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
    Ok(response::parse(input).into_iter().map(OsString::from_vec).collect())
}

/// Reads the bounded bytes of a compiler-owned argument file.
#[cfg(any(target_os = "macos", windows))]
fn response_bytes(path: &Path) -> io::Result<Vec<u8>> {
    let limit = crate::format::MAX_BYTES;
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(u64::try_from(limit).map_err(io::Error::other)? + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        let message = if cfg!(target_os = "macos") {
            "the Mac link argument file exceeds 64 MiB"
        } else {
            "the link argument file exceeds 64 MiB"
        };
        return Err(io::Error::other(message));
    }
    Ok(bytes)
}

/// Replaces each output prefix, also inside a clang option, without changing other argument bytes.
#[cfg(target_os = "macos")]
fn output_path(argument: &OsStr, from: &[u8], to: &[u8]) -> OsString {
    let mut rest = argument.as_bytes();
    let Some(first) = rest.windows(from.len()).position(|bytes| bytes == from) else {
        return argument.to_owned();
    };
    let mut replaced = Vec::with_capacity(rest.len() - from.len() + to.len());
    let mut next = Some(first);
    while let Some(at) = next {
        let (prefix, after) = rest.split_at(at);
        replaced.extend_from_slice(prefix);
        replaced.extend_from_slice(to);
        rest = after.split_at(from.len()).1;
        next = rest.windows(from.len()).position(|bytes| bytes == from);
    }
    replaced.extend_from_slice(rest);
    OsString::from_vec(replaced)
}

/// Read the two large inputs of the default Mac link while rustc generates code.
/// The trace determines the actual inputs. Each lookup still checks the file's stat tuple.
pub(super) async fn read_ahead(runtime: &crate::sys::rt::Context, clang: PathBuf, notes: PathBuf) {
    let read = async |path: PathBuf| {
        if let (path, Ok(stat)) = runtime.metadata(path).await
            && stat.kind == crate::sys::fs::EntryKind::File
            && stat.tuple.2 >= crate::engine::inputs::NOTED
        {
            // A failed read supplies no digest. The observation reports any error for an actual input.
            drop(runtime.digest(path, Some(stat.tuple), Some(notes.clone())).await);
        }
    };
    crate::sys::rt::both(read(clang.with_file_name("../lib/libLTO.dylib")), read(clang)).await;
}

impl Exec<'_> {
    /// The job that gives the objects of the incremental Rust archive of action `index` in `out` stable names. The
    /// caller runs it after compiler cleanup and before the seal. A failure is SR5016 and names the package.
    pub(in crate::exec) fn rust_archive(
        &self,
        index: usize,
        names: &Interner,
        out: &Path,
        #[cfg(target_os = "macos")] (miss, budget): (&Miss, &crate::sys::rt::Budget),
    ) -> Option<impl FnOnce() -> Result<(), Diagnostic> + Send + use<>> {
        let path = out.join(self.lowering.rust_archive(self.units, names, index)?);
        #[cfg(target_os = "macos")]
        let compact = miss.slot.as_ref().map(|slot| {
            (
                std::sync::Arc::clone(slot),
                std::sync::Arc::clone(&miss.operation),
                budget.clone(),
            )
        });
        let package = names
            .text(self.units.units[self.lowering.unit(index).0].package)
            .to_owned();
        Some(move || {
            let stable = fs::metadata(&path).and_then(|metadata| {
                if crate::sys::fs::links(&path, &metadata)? != 1 {
                    return Err(io::Error::other("another name shares the file of the archive"));
                }
                let mut file = fs::File::options().read(true).write(true).open(&path)?;
                #[cfg(target_os = "macos")]
                if let Some((slot, operation, budget)) = compact {
                    return slot.stabilize(&operation, &path, &mut file, &budget);
                }
                archive::stabilize(&mut file)
            });
            stable.map_err(|error| {
                let message = format!("cannot give stable object names to the library archive of `{package}`");
                Diagnostic::error("SR5016", message).note(error.to_string())
            })
        })
    }

    /// Configures the linker entry of this slot. The slot lock protects its helper until rustc ends.
    #[cfg(target_os = "macos")]
    pub(super) fn mac_linker(
        &self,
        index: usize,
        miss: &Miss,
        names: &Interner,
        env: &mut Vec<(OsString, OsString)>,
    ) -> Option<(PathBuf, PathBuf)> {
        let slot = miss.slot.as_ref()?;
        let out = slot.out.as_ref()?;
        if !self.lowering.mac_debug_link(self.units, names, index) {
            return None;
        }
        let program = process::program()?;
        let clang = &self.xcode.as_ref()?.clang;
        env.extend([
            (MAC_LINKER.into(), clang.as_os_str().to_owned()),
            (MAC_OUT.into(), out.as_os_str().to_owned()),
            (
                MAC_RELATIVE_OUT.into(),
                miss.relative_out.clone().unwrap_or_default().into_os_string(),
            ),
            (MAC_ARGUMENTS.into(), miss.operation.file("link-args").into_os_string()),
        ]);
        Some((program.to_path_buf(), slot.dir.with_extension("link")))
    }

    /// Gives a default Mac link the Xcode Clang that loads the tracer. Rustc resolves a project-selected linker itself.
    pub(super) fn linker(&self, index: usize, names: &Interner, args: &mut Vec<OsString>) -> Option<&Path> {
        let link = self.lowering.listing(self.units, index) == Some(Listing::Traced);
        let (unit, _) = self.lowering.unit(index);
        if let Some(xcode) = &self.xcode
            && link
            && self.lowering.macos(&self.units.units[unit])
        {
            let codegen = &self.units.codegen[self.units.units[unit].codegen.index()];
            if codegen.linker.is_some() || crate::project::selects_linker(codegen.flags(names)) {
                return None;
            }
            let mut option = OsString::from("linker=");
            option.push(&xcode.clang);
            args.splice(0..0, ["-C".into(), option]);
            return Some(&xcode.clang);
        }
        None
    }

    /// The variables of the tools of Xcode for action `index` on a macOS host, each with the value that
    /// subrosa gives it. A link for macOS gets the SDK in `SDKROOT`. A build script gets the `DEVELOPER_DIR` of the user,
    /// which selects the developer directory of each tool that it starts. For a target of Linux it also gets the
    /// variables that the `cc` crate reads, because the host has no compiler of that target under the name that the crate
    /// takes. A kind of tool that the user names gets no value, so the script keeps the tool of the user. An entry of the
    /// root `[env]` wins.
    pub(super) fn xcode_vars(&self, index: usize) -> Vec<(String, Option<PathBuf>)> {
        let (build, run) = self.lowering.unit(index);
        let unit = if run {
            self.lowering.runs[index - self.lowering.package.len()].1.index()
        } else {
            build
        };
        let target = &self.units.units[unit];
        let macos = self.lowering.macos(target);
        if run {
            let names = self.names.read();
            let triple = names.text(target.triple);
            let code = &self.units.codegen[target.codegen.index()];
            if triple == "aarch64-linux-android"
                && let Some(linker) = code.linker.map(|id| Path::new(names.text(id)))
                && linker.file_stem().is_some_and(|name| name == "clang")
            {
                return ["CC", "CXX", "AR"]
                    .into_iter()
                    .zip([
                        "aarch64-linux-android21-clang",
                        "aarch64-linux-android21-clang++",
                        "llvm-ar",
                    ])
                    .zip(self.named)
                    .map(|((name, driver), given)| {
                        let ext = if cfg!(windows) && name != "AR" {
                            ".cmd"
                        } else {
                            std::env::consts::EXE_SUFFIX
                        };
                        (
                            format!("{name}_{triple}"),
                            (!given).then(|| linker.with_file_name(format!("{driver}{ext}"))),
                        )
                    })
                    .collect();
            }
        }
        let Some(xcode) = &self.xcode else {
            return Vec::new();
        };
        let sdk = ("SDKROOT".to_owned(), Some(xcode.sdk.clone()));
        if !run {
            let link = self.lowering.listing(self.units, index) == Some(Listing::Traced);
            return if link && macos { vec![sdk] } else { Vec::new() };
        }
        let [cc, cxx, _] = self.named;
        let given = |named: bool, path: &PathBuf| (!named).then(|| path.clone());
        let mut vars = Vec::new();
        if let Some(selected) = &xcode.selected
            && self.given(DEVELOPER_DIR).is_none()
        {
            vars.push((DEVELOPER_DIR.to_owned(), Some(selected.clone())));
        }
        let triple = self.names.read().text(target.triple).to_owned();
        if triple.contains("-linux-") && !triple.ends_with("-android") {
            vars.push((format!("CC_{triple}"), given(cc, &xcode.clang)));
            vars.push((format!("CXX_{triple}"), given(cxx, &xcode.clangxx)));
        }
        vars
    }
}

/// The exact value of the Xcode tool variable `name` among `vars`, the [`Exec::xcode_vars`] of an action: `None` when
/// subrosa supplies no such variable, and `Some(None)` when the user names that tool kind.
pub(super) fn xcode_var(vars: &[(String, Option<PathBuf>)], name: &str) -> Option<Option<OsString>> {
    let (_, value) = vars.iter().find(|(known, _)| known == name)?;
    Some(value.as_ref().map(|path| path.as_os_str().to_owned()))
}

/// Preparing a compiler link cannot change the captured workspace listing. An existing cache can hold the link.
/// The fixture supplies an absent target directory and an existing output file for the link to resolve.
#[cfg(all(test, any(target_os = "macos", windows)))]
#[test]
fn the_compiler_output_link_needs_an_existing_target_directory() {
    let scratch = crate::scratch::Scratch::new("relative-output").unwrap();
    let out = scratch.join("store/unit.out");
    fs::create_dir_all(&out).unwrap();
    let root = scratch.join("workspace");
    fs::create_dir(&root).unwrap();
    let store = out.parent().unwrap();
    let links = Path::new("target/.subrosa/links");
    assert_eq!(
        relative_output(&root, links, store, &out).unwrap_err().kind(),
        io::ErrorKind::NotFound
    );
    assert_eq!(
        fs::symlink_metadata(root.join("target")).unwrap_err().kind(),
        io::ErrorKind::NotFound
    );
    fs::create_dir(root.join("target")).unwrap();
    let (link, created) = relative_output(&root, links, store, &out).unwrap();
    assert!(created);
    assert_eq!(
        crate::sys::fs::real(&root.join(&link)).unwrap(),
        crate::sys::fs::real(&out).unwrap()
    );
    assert_eq!(relative_output(&root, links, store, &out).unwrap(), (link, false));
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::{MAC_ARGUMENTS, MAC_LINKER, MAC_OUT, MAC_RELATIVE_OUT};
    use std::{fs, os::unix::fs::symlink, path::Path, process::Command};

    /// Contract: the private Mac entry resolves owned response paths before clang sees them, also each
    /// path inside one option. A response holds at most 64 MiB. A larger or missing response fails with SR5016. The
    /// private variables leave a normal start of subrosa unchanged. Catches response files forwarded with mutable paths, and
    /// an option with only its first path resolved. Catches a bound that refuses 64 MiB or reads a larger response in
    /// part. Also catches a dropped read error and Cargo mistaken for the linker. Oracle: clang's printed link command
    /// names the physical paths. ld64 takes `-filelist file,dirname`. The package version defines normal stdout.
    #[test]
    fn the_mac_linker_resolves_responses_and_reports_missing_files() {
        let root = std::env::temp_dir().join(format!("sr-mac-link-{}", std::process::id()));
        let real = root.join("immutable");
        fs::create_dir_all(real.join("rustc")).unwrap();
        let root = fs::canonicalize(root).unwrap();
        let real = fs::canonicalize(real).unwrap();
        let out = root.join("unit.out");
        symlink(&real, &out).unwrap();
        let relative = Path::new("output");
        symlink(&out, root.join(relative)).unwrap();
        let helper = out.with_extension("link");
        symlink(super::super::tests::program(), &helper).unwrap();
        for name in ["one.o", "two.o"] {
            fs::write(real.join(name), b"").unwrap();
        }
        let response = relative.join("rustc/arguments");
        let text = format!(
            "\"-###\" \"{}/one.o\" \"{}/two.o\" \"-Xlinker\" \"-filelist\" \"-Xlinker\" \"./output/rustc/objects,output/rustc\" \
             \"-o\" \"output/app\"\n",
            out.display(),
            root.join(relative).display(),
        );
        // The response at its bound, with `extra` bytes more. A newline separates two arguments and adds none.
        let bound = |extra: usize| {
            let padding = "\n".repeat((64 << 20) - text.len() + extra);
            fs::write(root.join(&response), format!("{text}{padding}")).unwrap();
        };
        bound(0);
        let found = Command::new("/usr/bin/xcrun")
            .args(["--find", "clang"])
            .output()
            .unwrap();
        assert!(found.status.success(), "{found:?}");
        let clang = String::from_utf8(found.stdout).unwrap();
        let arguments = root.join("arguments");
        let run = || {
            let mut at = std::ffi::OsString::from("@");
            at.push(&response);
            Command::new(&helper)
                .current_dir(&root)
                .arg(at)
                .env(MAC_LINKER, clang.trim())
                .env(MAC_OUT, &out)
                .env(MAC_RELATIVE_OUT, relative)
                .env(MAC_ARGUMENTS, &arguments)
                .output()
                .unwrap()
        };
        let output = run();
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        let shown = String::from_utf8(output.stderr).unwrap();
        assert!(!shown.contains(&out.display().to_string()), "{shown}");
        for name in ["one.o", "two.o", "app"] {
            assert!(shown.contains(&real.join(name).display().to_string()), "{shown}");
        }
        let list = format!("\"{0}/rustc/objects,{0}/rustc\"", real.display());
        assert!(shown.contains(&list), "{shown}");
        bound(1);
        let large = run();
        assert_eq!(large.status.code(), Some(1));
        let shown = String::from_utf8(large.stderr).unwrap();
        assert!(shown.contains("the Mac link argument file exceeds 64 MiB"), "{shown}");
        fs::remove_file(root.join(&response)).unwrap();
        let missing = run();
        assert_eq!(missing.status.code(), Some(1));
        let shown = String::from_utf8(missing.stderr).unwrap();
        assert!(shown.contains("error[SR5016]: cannot prepare the Mac link"), "{shown}");
        let normal = Command::new(super::super::tests::program())
            .arg("--version")
            .env(MAC_OUT, out)
            .output()
            .unwrap();
        assert_eq!(
            (normal.status.code(), normal.stdout, normal.stderr),
            (
                Some(0),
                format!("subrosa {}\n", env!("CARGO_PKG_VERSION")).into_bytes(),
                vec![]
            )
        );
        fs::remove_dir_all(root).unwrap();
    }
}
