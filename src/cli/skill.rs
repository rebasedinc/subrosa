//! Project installation of the migration skill bundled with this executable.

use std::{
    fs,
    io::{self, Read as _},
    path::{Path, PathBuf},
};

use super::{EXIT_FAILED, Failed, Format, args::Parsed, fail, records};
use crate::{
    diagnostic::Diagnostic,
    digest::B3,
    sys::fs::{At as _, Edit, apply, checkout, confined, open_regular, real, unique},
};

/// Keep the installed names and the compiler's input paths together.
macro_rules! bundle {
    ($($name:literal),+ $(,)?) => {
        &[$(($name, include_str!(concat!("../../skills/subrosa-migrate/", $name)))),+]
    };
}

const FILES: &[(&str, &str)] = bundle![
    "SKILL.md",
    "agents/openai.yaml",
    "assets/agents-section.md",
    "references/ci.md",
    "references/differences.md",
    "references/improve.md",
    "references/tools.md",
];

const SHARED: &str = ".agents/skills/subrosa-migrate";
const CLAUDE: &str = ".claude/skills/subrosa-migrate";
const INSTRUCTION: &str =
    "For Cargo migrations to Subrosa, follow `subrosa-migrate/SKILL.md` in `.agents/skills/` or `.claude/skills/`.";
/// A root instruction file, including its registration, can hold at most 4 MiB.
const MAX_INSTRUCTIONS: usize = 4 * 1024 * 1024;

/// Installs at the checkout root, or in the current directory outside Git.
pub(super) fn install(parsed: &Parsed, format: Format) -> Result<String, Failed> {
    let (directory, preferred) = if parsed.value("agent") == Some("claude-code") {
        (CLAUDE, "CLAUDE.md")
    } else {
        (SHARED, "AGENTS.md")
    };
    let (changed, names) = real(Path::new("."))
        .and_then(|cwd| install_in(checkout(&cwd).unwrap_or(&cwd), directory, preferred))
        .map_err(|error| {
            fail(
                Diagnostic::error("SR0020", format!("cannot install `{directory}`: {error}")),
                EXIT_FAILED,
            )
        })?;
    Ok(match format {
        Format::Json => records::skill(directory, &names, if changed { "installed" } else { "unchanged" }),
        Format::Human => {
            let status = if changed { "Installed" } else { "Already installed" };
            format!("{status} `{directory}`\nRegistered in {}\n", names.join(" and "))
        }
    })
}

/// Publish the complete bundle before any instruction can point to it. A retry completes an interrupted registration.
fn install_in(root: &Path, directory: &str, preferred: &'static str) -> io::Result<(bool, Vec<&'static str>)> {
    let (names, edits) = registration(root, preferred)?;
    let installed = publish(root, Path::new(directory))?;
    if edits.is_empty() {
        return Ok((installed, names));
    }
    match apply(&edits, None) {
        Ok(()) => Ok((true, names)),
        Err((_, error)) if error.kind() == io::ErrorKind::AlreadyExists => {
            let (names, pending) = registration(root, preferred)?;
            if pending.is_empty() {
                Ok((installed, names))
            } else {
                Err(error)
            }
        }
        Err((index, error)) => Err(error).at(&edits[index].path),
    }
}

/// Resolve instruction links into this checkout. Several public names can share the same editable file.
fn registration(root: &Path, preferred: &'static str) -> io::Result<(Vec<&'static str>, Vec<Edit>)> {
    let mut names = Vec::new();
    let mut paths = Vec::<PathBuf>::new();
    for name in ["AGENTS.md", "CLAUDE.md"] {
        let path = root.join(name);
        match fs::symlink_metadata(&path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            result => result.at(&path)?,
        };
        let relative = confined(root, root, &real(&path).at(&path)?)?;
        if relative
            .components()
            .any(|part| part.as_os_str().eq_ignore_ascii_case(".git"))
            || relative.starts_with(SHARED)
            || relative.starts_with(CLAUDE)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "instructions point into Git or the installed skill",
            ))
            .at(&path);
        }
        names.push(name);
        let target = root.join(relative);
        if !paths.contains(&target) {
            paths.push(target);
        }
    }
    if names.is_empty() {
        names.push(preferred);
        paths.push(root.join(preferred));
    }
    let mut edits = Vec::new();
    for path in paths {
        if let Some(edit) = instruction_edit(&path).at(&path)? {
            edits.push(edit);
        }
    }
    Ok((names, edits))
}

/// Append one UTF-8 instruction. The edit checks the observed bytes again at publication and preserves line endings.
fn instruction_edit(path: &Path) -> io::Result<Option<Edit>> {
    let too_large = || io::Error::new(io::ErrorKind::InvalidData, "agent instructions exceed 4 MiB");
    let mut bytes = Vec::new();
    let base = match open_regular(path) {
        Ok(Some((file, metadata))) => {
            if metadata.len() > MAX_INSTRUCTIONS as u64 {
                return Err(too_large());
            }
            file.take(MAX_INSTRUCTIONS as u64 + 1).read_to_end(&mut bytes)?;
            if bytes.len() > MAX_INSTRUCTIONS {
                return Err(too_large());
            }
            Some(B3::of(&bytes))
        }
        Ok(None) => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "agent instructions must be a regular file",
            ));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    let text = std::str::from_utf8(&bytes).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    if text
        .trim_start_matches('\u{feff}')
        .lines()
        .any(|line| line == INSTRUCTION)
    {
        return Ok(None);
    }
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    if !bytes.is_empty() && !bytes.ends_with(b"\n") {
        bytes.extend_from_slice(newline.as_bytes());
    }
    bytes.extend_from_slice(INSTRUCTION.as_bytes());
    bytes.extend_from_slice(newline.as_bytes());
    if bytes.len() > MAX_INSTRUCTIONS {
        return Err(too_large());
    }
    Ok(Some(Edit {
        path: path.to_owned(),
        base,
        bytes: Some(bytes),
    }))
}

/// Publishes all files in one rename. A concurrent installer can publish the same directory first.
fn publish(root: &Path, relative: &Path) -> io::Result<bool> {
    let named = root.join(relative);
    match fs::symlink_metadata(&named) {
        Ok(_) => {
            let actual = real(&named).at(&named)?;
            let within = root.join(confined(root, root, &actual)?);
            return verify(&within).map(|()| false);
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).at(&named),
    }
    let target = root.join(confined(root, root, relative)?);
    let parent = target.parent().unwrap_or(root);
    fs::create_dir_all(parent).at(parent)?;
    let staged = unique(&parent.join(".subrosa-migrate"));
    fs::create_dir(&staged).at(&staged)?;
    let install = || {
        for &(name, text) in FILES {
            crate::sys::fs::write_below(&staged, Path::new(name), text.as_bytes())?;
        }
        match fs::rename(&staged, &target) {
            Ok(()) => Ok(true),
            Err(_) if fs::symlink_metadata(&target).is_ok_and(|entry| entry.is_dir()) => {
                verify(&target).map(|()| false)
            }
            Err(error) => Err(error),
        }
    };
    let result = install();
    if !matches!(result, Ok(true)) {
        fs::remove_dir_all(&staged).at(&staged)?;
    }
    result
}

/// Checks the fixed file set without following project links or reading more than one extra byte per file.
fn verify(target: &Path) -> io::Result<()> {
    for &(name, expected) in FILES {
        let path = target.join(confined(target, target, Path::new(name))?);
        let metadata = fs::symlink_metadata(&path).at(&path)?;
        let size = expected.len() as u64;
        if metadata.is_file() && metadata.len() == size {
            let mut bytes = Vec::with_capacity(expected.len());
            fs::File::open(&path)
                .at(&path)?
                .take(size + 1)
                .read_to_end(&mut bytes)
                .at(&path)?;
            if bytes == expected.as_bytes() {
                continue;
            }
        }
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("`{}` differs from the bundled file", path.display()),
        ));
    }
    Ok(())
}
