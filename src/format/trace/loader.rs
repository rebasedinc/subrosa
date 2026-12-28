//! Native loader searches during a compile. Retain file candidates, including absent candidates before the selected file.

use std::{
    collections::BTreeSet,
    io::{BufReader, Read},
    path::{Path, PathBuf},
};

/// Only a complete search of the compiler process can qualify its result. Each limit also bounds malformed output.
const BYTES: usize = 8 << 20;
const PATHS: usize = 4096;

/// The paths that dyld searched and the images it mapped for `backend`. Another output format leaves the run unverified.
#[must_use]
pub fn dyld(stderr: &[u8], backend: &Path, process: u32) -> Option<BTreeSet<PathBuf>> {
    if stderr.len() > BYTES || !stderr.ends_with(b"\n") {
        return None;
    }
    let output = std::str::from_utf8(stderr).ok()?;
    let pid = process.to_string();
    let mut mapped = false;
    let mut paths = BTreeSet::new();
    let mut searched = false;
    let mut selected = false;
    for (_, event) in output.lines().filter_map(event).filter(|(process, _)| *process == pid) {
        let path = if let Some(path) = image(event) {
            mapped |= path == backend;
            path
        } else if let Some(name) = event.strip_prefix("find path ") {
            quoted(name)?;
            continue;
        } else if event.starts_with("possible path(") {
            let path = Path::new(quoted(event.split_once("): ")?.1)?);
            searched |= path == backend;
            path
        } else if let Some(found) = event.strip_prefix("found: ") {
            if found.starts_with("prebuilt-loader-dylib matching path")
                || found.starts_with("prebuilt-dylib-from-cache:")
            {
                continue;
            }
            let (_, name) = found.split_once(": ")?;
            let path = Path::new(quoted(name)?);
            selected |= path == backend;
            path
        } else if event.starts_with("LC_RPATH ")
            || event.starts_with("move loaded to delayed: ")
            || event.starts_with("has interposing tuples so cannot be delayed: ")
            || event.starts_with("not found: ")
            || event.starts_with("not loaded: ")
        {
            continue;
        } else {
            return None;
        };
        if !absolute(path) {
            return None;
        }
        // These paths belong to the macOS sealed system volume and its shared cache. The boot keys that cache.
        if ![
            "/System/Library",
            "/usr/lib",
            "/System/Volumes/Preboot/Cryptexes/OS/System/Library",
            "/System/Volumes/Preboot/Cryptexes/OS/usr/lib",
        ]
        .iter()
        .any(|dir| path.starts_with(dir))
        {
            paths.insert(path.to_owned());
            if paths.len() > PATHS {
                return None;
            }
        }
    }
    (mapped && searched && selected).then_some(paths)
}

/// Whether a line belongs to the active host loader's diagnostic stream.
pub(crate) fn diagnostic(line: &[u8]) -> bool {
    if cfg!(target_os = "macos") {
        return line.starts_with(b"dyld[");
    }
    let line = line.trim_ascii_start();
    line.iter()
        .position(|&b| b == b':')
        .is_some_and(|i| i != 0 && line[..i].iter().all(u8::is_ascii_digit))
}

// Both diagnostic formats use Unix paths, including when another host reads a trace.
fn absolute(path: &Path) -> bool {
    path.as_os_str().as_encoded_bytes().starts_with(b"/")
}

fn event(line: &str) -> Option<(&str, &str)> {
    let (pid, event) = line.strip_prefix("dyld[")?.split_once("]: ")?;
    (!pid.is_empty() && pid.bytes().all(|b| b.is_ascii_digit())).then(|| (pid, event.trim_start()))
}

fn image(event: &str) -> Option<&Path> {
    let (uuid, path) = event.strip_prefix('<')?.split_once("> ")?;
    (uuid.len() == 36 && uuid.bytes().all(|c| c.is_ascii_hexdigit() || c == b'-')).then(|| Path::new(path))
}

fn quoted(text: &str) -> Option<&str> {
    let name = text.strip_prefix('"')?.strip_suffix('"')?;
    (!name.contains(['"', '\0', '\r'])).then_some(name)
}

/// The search of glibc's dynamic loader. Its cache and preload configuration select candidates before it opens a library.
#[must_use]
pub fn glibc(stderr: &[u8], backend: &Path, process: u32) -> Option<BTreeSet<PathBuf>> {
    if stderr.len() > BYTES || !stderr.ends_with(b"\n") {
        return None;
    }
    let output = std::str::from_utf8(stderr).ok()?;
    fn event(line: &str) -> Option<(&str, &str)> {
        line.trim_start().split_once(':').and_then(|(pid, event)| {
            (!pid.is_empty() && pid.bytes().all(|b| b.is_ascii_digit())).then(|| (pid, event.trim()))
        })
    }
    let pid = process.to_string();
    let mut paths: BTreeSet<_> = ["/etc/ld.so.cache", "/etc/ld.so.preload"].map(PathBuf::from).into();
    let mut start = false;
    let mut loaded = false;
    let mut initialized = false;
    let mut ended = false;
    for (_, event) in output.lines().filter_map(event).filter(|(process, _)| *process == pid) {
        let path = if let Some(path) = event.strip_prefix("calling init: ") {
            initialized |= Path::new(path) == backend;
            path
        } else if let Some(path) = event.strip_prefix("calling fini: ") {
            let path = path.split_once(" [").map_or(path, |(p, _)| p);
            ended |= Path::new(path) == backend;
            continue;
        } else if let Some(path) = event.strip_prefix("trying file=") {
            path
        } else if let Some(file) = event.strip_prefix("file=") {
            let (file, action) = file.split_once(" [")?;
            if action.contains("dynamically loaded by") {
                loaded |= Path::new(file) == backend;
            }
            if !file.contains('/') {
                continue;
            }
            file
        } else if let Some(program) = event.strip_prefix("initialize program: ") {
            start = true;
            program
        } else if event.is_empty()
            || [
                "find library=",
                "search path=",
                "search cache=",
                "system search path=",
                "transferring control:",
                "opening file=",
                "closing file=",
                "dynamic:",
                "base:",
                "entry:",
                "activating NODELETE for ",
                // glibc 2.43 names why it left the last candidate.
                "(no such file)",
                "(incompatible ELF class)",
            ]
            .iter()
            .any(|prefix| event.starts_with(prefix))
        {
            continue;
        } else {
            return None;
        };
        let path = Path::new(path);
        if !absolute(path) {
            return None;
        }
        paths.insert(path.to_owned());
        if paths.len() > PATHS {
            return None;
        }
    }
    (start && loaded && initialized && ended).then_some(paths)
}

/// Reads the bounded diagnostics from a native loader. Incomplete evidence leaves the result local to this execution.
pub(crate) fn paths(reader: impl Read, backend: &Path, process: u32) -> Option<BTreeSet<PathBuf>> {
    let mut bytes = Vec::new();
    BufReader::new(reader)
        .take(BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if cfg!(target_os = "macos") {
        dyld(&bytes, backend, process)
    } else if cfg!(all(target_os = "linux", target_env = "gnu")) {
        glibc(&bytes, backend, process)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A new library in an earlier search directory must invalidate the result. A child's load cannot qualify its parent.
    #[test]
    fn dyld_keeps_the_failed_search_and_the_image_of_the_compiler() {
        let log =
            b"dyld[1]: find path \"/backend\"\ndyld[1]: possible path(original path on disk): \"/backend\"\ndyld[1]: found: dylib-from-disk: \"/backend\"\ndyld[1]: <12345678-1234-1234-1234-123456789abc> /backend\ndyld[1]: possible path(rpath expansion): \"/first/helper\"\ndyld[1]: possible path(rpath expansion): \"/second/helper\"\ndyld[1]: found: dylib-from-disk: \"/second/helper\"\ndyld[2]: possible path(original path on disk): \"/unrelated\"\n";
        let backend = Path::new("/backend");
        assert_eq!(
            dyld(log, backend, 1),
            Some(
                ["/backend", "/first/helper", "/second/helper"]
                    .map(PathBuf::from)
                    .into()
            )
        );
        assert_eq!(dyld(log, backend, 2), None);
        assert_eq!(
            dyld(&[&log[..], b"dyld[1]: unknown lookup\n"].concat(), backend, 1),
            None
        );
    }

    /// A truncated glibc search cannot qualify a compile. The complete search observes the loader cache and each candidate.
    #[test]
    fn glibc_requires_the_complete_load_of_the_selected_library() {
        let log =
            b" 1: initialize program: /rustc\n 1: file=/backend [0]; dynamically loaded by /rustc [0]\n 1:   dynamic: 0x1  base: 0x2   size: 0x3\n 1:     entry: 0x2  phdr: 0x4  phnum: 11\n 1: trying file=/first/helper\n 1:     (no such file)\n 1: trying file=/second/helper\n 1:     (incompatible ELF class)\n 1: calling init: /backend\n";
        let backend = Path::new("/backend");
        assert_eq!(glibc(log, backend, 1), None);
        let complete = [&log[..], b" 1: calling fini: /backend [0]\n"].concat();
        assert_eq!(
            glibc(&complete, backend, 1),
            Some(
                [
                    "/etc/ld.so.cache",
                    "/etc/ld.so.preload",
                    "/backend",
                    "/first/helper",
                    "/second/helper",
                    "/rustc"
                ]
                .map(PathBuf::from)
                .into()
            )
        );
    }
}
