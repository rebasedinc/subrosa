//! Stable managed MSVC links. The compiler's parent owns each private file through confirmed cleanup.

use std::{
    env,
    ffi::{OsStr, OsString},
    fs,
    io::{self, BufWriter, Write},
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    process::Command,
};

use super::{Exec, MSVC_ROLE, response_bytes};
use crate::{
    format::{archive, coff, response},
    model::Interner,
    project::CrateKind,
    sys::fs as native,
};

pub(in crate::exec) const MSVC_LINKER: &str = "SUBROSA_MSVC_LINKER";
pub(in crate::exec) const MSVC_OUT: &str = "SUBROSA_MSVC_OUT";
pub(in crate::exec) const MSVC_STORE: &str = "SUBROSA_MSVC_STORE";
/// Set for the link of a macro library.
pub(in crate::exec) const MSVC_MACRO: &str = "SUBROSA_MSVC_MACRO";
const ARGUMENTS: &str = ".sr-link.rsp";
const INPUTS: &str = ".sr-link-input";
const OBJECTS: &str = ".sr-link-objects";
const LIBRARIES: &str = ".sr-link-libraries";

/// The two functions of the module of the environment that the start and the end of a static C runtime call. The start
/// copies the whole environment, and no hook sees a read of that copy.
const ENVIRONMENT: [&str; 2] = [
    "_initialize_narrow_environment",
    "__dcrt_uninitialize_environments_nolock",
];

/// The private files of one compiler invocation.
pub(in crate::exec) struct Prepared {
    out: PathBuf,
}

impl Prepared {
    /// Removes private files only after the compiler's whole process tree ends.
    pub(in crate::exec) fn remove(self) -> io::Result<()> {
        for result in [
            fs::remove_file(self.out.join(ARGUMENTS)),
            fs::remove_dir(self.out.join(INPUTS)),
            fs::remove_dir_all(self.out.join(OBJECTS)),
            fs::remove_dir_all(self.out.join(LIBRARIES)),
        ] {
            match result {
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                other => other?,
            }
        }
        Ok(())
    }
}

impl Exec<'_> {
    /// Supplies managed link paths without exposing operational paths to invocation keys.
    pub(in crate::exec) fn msvc_linker(
        &self,
        index: usize,
        names: &Interner,
        out: &Path,
        alias: Option<&Path>,
        env: &mut Vec<(OsString, OsString)>,
    ) -> Option<Prepared> {
        if !self.lowering.msvc_link(self.units, names, index, |run| self.found(run)) {
            return None;
        }
        let unit = self.lowering.unit(index).0;
        let triple = names.text(self.units.units[unit].triple);
        let linker = self
            .compiler(unit)
            .sysroot
            .join("lib/rustlib")
            .join(triple)
            .join("bin/rust-lld.exe");
        env.extend([
            (MSVC_LINKER.into(), linker.into_os_string()),
            (MSVC_OUT.into(), alias.unwrap_or(out).as_os_str().to_owned()),
            (MSVC_STORE.into(), self.store.root().as_os_str().to_owned()),
        ]);
        if self.units.units[unit].kind == CrateKind::ProcMacro {
            env.push((MSVC_MACRO.into(), "1".into()));
        }
        Some(Prepared { out: out.to_owned() })
    }
}

/// Selects only a private role or a compiler-owned response. Other nested starts keep the CLI entry. `None` in the result
/// says that the link succeeded.
pub(super) fn command(args: &[OsString]) -> Option<io::Result<Option<Command>>> {
    let out = PathBuf::from(env::var_os(MSVC_OUT)?);
    let real = native::real(&out);
    let owned = |argument: &OsString| {
        response_path(argument)
            .is_some_and(|path| path.starts_with(&out) || real.as_ref().is_ok_and(|real| path.starts_with(real)))
    };
    if !args.iter().any(|arg| arg == MSVC_ROLE) && !args.iter().any(owned) {
        return None;
    }
    Some(prepare(args, &out))
}

fn response_path(argument: &OsStr) -> Option<PathBuf> {
    let name = argument
        .as_encoded_bytes()
        .strip_prefix(b"@")
        .filter(|name| !name.is_empty())?;
    let path = match std::str::from_utf8(name) {
        Ok(text) => std::path::absolute(text),
        Err(_) => std::path::absolute(OsString::from_wide(&argument.encode_wide().skip(1).collect::<Vec<_>>())),
    };
    path.ok().map(native::plain)
}

fn prepare(args: &[OsString], out: &Path) -> io::Result<Option<Command>> {
    let real = native::real(out)?;
    let cwd = env::current_dir()?;
    let store = PathBuf::from(env::var_os(MSVC_STORE).ok_or_else(|| io::Error::other("the MSVC link has no store"))?);
    let store_real = native::real(&store)?;
    let depth = real
        .strip_prefix(&store_real)
        .map_err(io::Error::other)?
        .components()
        .count();
    let parent: PathBuf = std::iter::repeat_n("..", depth).collect();
    let mut arguments = Vec::new();
    for argument in args {
        if let Some(path) = response_path(argument)
            && (path.starts_with(out) || path.starts_with(&real))
        {
            arguments.extend(read_response(&path)?);
        } else {
            arguments.push(argument.clone());
        }
    }
    let role = arguments
        .iter()
        .position(|arg| arg == MSVC_ROLE)
        .ok_or_else(|| io::Error::other("the MSVC link has no private role"))?;
    arguments.remove(role);
    if arguments.first().is_some_and(|arg| arg == "-flavor") {
        if arguments.get(1).is_none_or(|arg| arg != "link") {
            return Err(io::Error::other("the MSVC link has an invalid linker flavor"));
        }
        arguments.drain(..2);
    }
    let mut input = None;
    for argument in &mut arguments {
        *argument = output_path(argument, (&cwd, out, &real), (&store, &store_real, &parent), &mut input)?;
    }
    arguments.extend([OsString::from("/Brepro"), {
        let mut value = OsString::from("/pdbsourcepath:");
        value.push(&cwd);
        value
    }]);
    let path = real.join(ARGUMENTS);
    let mut file = BufWriter::new(fs::File::create(&path)?);
    file.write_all(b"\xff\xfe")?;
    for argument in &arguments {
        for unit in response::quote_windows(argument.encode_wide()).into_iter().chain([10]) {
            file.write_all(&unit.to_le_bytes())?;
        }
    }
    file.flush()?;
    let linker = env::var_os(MSVC_LINKER).ok_or_else(|| io::Error::other("the MSVC link has no tool"))?;
    let mut at = OsString::from("@");
    at.push(path);
    let link = || {
        let mut command = Command::new(&linker);
        command.current_dir(&real).args(["-flavor", "link"]).arg(&at);
        for name in [MSVC_LINKER, MSVC_OUT, MSVC_STORE, MSVC_MACRO] {
            command.env_remove(name);
        }
        command
    };
    // An object with two idle functions takes the place of the module of the environment, so the library copies nothing. A
    // library with code that reads the copy needs that module too. Its link then fails, and runs again without the object.
    if env::var_os(MSVC_MACRO).is_some() && arguments.iter().any(|argument| argument == "/defaultlib:libcmt") {
        let object = Path::new(OBJECTS).join("environment.o");
        fs::create_dir_all(real.join(OBJECTS))?;
        fs::write(real.join(&object), coff::idle(ENVIRONMENT))?;
        let linked = link().arg(object).output()?;
        if linked.status.success() {
            io::stdout().write_all(&linked.stdout)?;
            io::stderr().write_all(&linked.stderr)?;
            return Ok(None);
        }
    }
    Ok(Some(link()))
}

/// Reads the UTF-16 response of rustc. LLVM also accepts UTF-8 and either UTF-16 byte order.
fn read_response(path: &Path) -> io::Result<Vec<OsString>> {
    let bytes = response_bytes(path)?;
    let units: Vec<u16> = if let Some((big, bytes)) = bytes
        .strip_prefix(b"\xff\xfe")
        .map(|bytes| (false, bytes))
        .or_else(|| bytes.strip_prefix(b"\xfe\xff").map(|bytes| (true, bytes)))
    {
        let (pairs, rest) = bytes.as_chunks::<2>();
        if !rest.is_empty() {
            return Err(io::Error::other("the MSVC response has an incomplete UTF-16 unit"));
        }
        pairs
            .iter()
            .map(|&value| {
                if big {
                    u16::from_be_bytes(value)
                } else {
                    u16::from_le_bytes(value)
                }
            })
            .collect()
    } else {
        let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
        std::str::from_utf8(bytes)
            .map_err(io::Error::other)?
            .encode_utf16()
            .collect()
    };
    Ok(response::parse_windows(&units)
        .into_iter()
        .map(|units| OsString::from_wide(&units))
        .collect())
}

/// Resolves one MSVC file argument. Other options and library search names keep their original meaning.
fn output_path(
    argument: &OsStr,
    (cwd, out, real): (&Path, &Path, &Path),
    (store, store_real, parent): (&Path, &Path, &Path),
    input: &mut Option<PathBuf>,
) -> io::Result<OsString> {
    let units: Vec<_> = argument.encode_wide().collect();
    let options: &[&[u8]] = &[
        b"/OUT:",
        b"/PDB:",
        b"/IMPLIB:",
        b"/LIBPATH:",
        b"/NATVIS:",
        b"/DEF:",
        b"/WHOLEARCHIVE:",
    ];
    let at = options
        .iter()
        .find(|option| {
            units.len() >= option.len()
                && units
                    .iter()
                    .zip(option.iter())
                    .all(|(&unit, &byte)| u8::try_from(unit).is_ok_and(|unit| unit.eq_ignore_ascii_case(&byte)))
        })
        .map_or(0, |option| option.len());
    let mut path = PathBuf::from(OsString::from_wide(&units[at..]));
    if at == 0 && matches!(units.first(), Some(45 | 47)) {
        return Ok(argument.to_owned());
    }
    if !path.is_absolute() {
        if at == 0 && !cwd.join(&path).is_file() {
            return Ok(argument.to_owned());
        }
        path = cwd.join(path);
    }
    path = native::plain(path);
    for base in [out, real] {
        if let Ok(relative) = path.strip_prefix(base) {
            let mut components = relative.components();
            if relative.parent() == Some(Path::new(""))
                && let Some(name) = relative.to_str()
                && let Some(suffix) = archive::invocation_suffix(name.as_bytes())
            {
                let mut bytes = fs::read(&path)?;
                coff::stabilize(&mut bytes).map_err(io::Error::other)?;
                let mut name = name.to_owned();
                name.replace_range(suffix, "0000000");
                let private = out.join(OBJECTS);
                fs::create_dir_all(&private)?;
                path = private.join(name);
                fs::write(&path, bytes)?;
                break;
            }
            // rustc writes the inputs of a link into a temporary directory of the output directory, which it names with
            // the prefix `rustc`. A file of the output directory, also the output of a crate whose name starts with
            // `rustc`, keeps its path.
            if let Some(first) = components.next()
                && first.as_os_str().to_str().is_some_and(|name| name.starts_with("rustc"))
                && relative.parent() != Some(Path::new(""))
            {
                let target = native::real(&base.join(first))?;
                match input {
                    Some(previous) if previous != &target => {
                        return Err(io::Error::other(
                            "the MSVC link has multiple temporary input directories",
                        ));
                    }
                    Some(_) => {}
                    None => {
                        native::relink(&target, &out.join(INPUTS), true)?;
                        *input = Some(target);
                    }
                }
                path = out.join(INPUTS).join(components.as_path());
                break;
            }
        }
    }
    if at == 0
        && (path.starts_with(store) || path.starts_with(store_real))
        && path.extension() == Some(OsStr::new("rlib"))
        && path.is_file()
    {
        path = library_path(&path, out)?;
    }
    if let Ok(relative) = path.strip_prefix(out).or_else(|_| path.strip_prefix(real)) {
        path = relative.to_owned();
    } else if let Ok(relative) = path.strip_prefix(store).or_else(|_| path.strip_prefix(store_real)) {
        path = parent.join(relative);
    }
    let mut result = OsString::from_wide(&units[..at]);
    result.push(path);
    Ok(result)
}

/// Gives an owned archive a stable path without copying or changing its bytes.
fn library_path(path: &Path, out: &Path) -> io::Result<PathBuf> {
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::other("the MSVC library has no name"))?;
    let directory = out.join(LIBRARIES);
    fs::create_dir_all(&directory)?;
    let alias = directory.join(name);
    let target = native::real(
        path.parent()
            .ok_or_else(|| io::Error::other("the MSVC library has no parent"))?,
    )?;
    if alias.exists() {
        if native::real(&alias)? != target {
            return Err(io::Error::other("the MSVC link has two libraries with one name"));
        }
    } else {
        native::relink(&target, &alias, true)?;
    }
    Ok(alias.join(name))
}
