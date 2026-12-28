//! A home of its own for the build script of a dependency.
//!
//! The write rule lets such a script write only below its own directories ([`Exec::writes`]). A script can also keep a cache
//! below the home of the user: `ort-sys` unpacks ONNX Runtime into `~/.cache` and names that directory to the linker. So a
//! run whose write there the rule refused starts again. The variable that names the directory, such as `HOME`, then names
//! one in its output, which holds a link to each entry of the real one. What the script writes there stays with its
//! result, so each checkout can share it, and a later link finds it.
//!
//! A read through a link is an input, as each other read. An entry that the real directory gains later is none.
//!
//! Rejected: the script writes the home of the user, as with Cargo. Its result then serves one checkout, and a later link
//! fails after the user clears the cache. Rejected: each script that asks for `HOME` gets a home of its own at its first
//! start. Most of them write nothing there.

use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
};

use super::{
    action::{Exec, Miss},
    shell, trace,
};
use crate::sys::fs::{At, real, real_name, relink};

/// The directory of the output directory of a run that holds its homes, each by its variable. No profile has this name.
const HOMES: &str = "home.own";

/// The most starts of a run for refused writes. A script that names a new directory at each start ends there.
const STARTS: usize = 4;

/// The paths that the run of a build script writes below directories of the shell, by the variable that names the
/// directory, and the starts that found one.
#[derive(Debug, Default)]
pub(super) struct Homes {
    starts: usize,
    own: BTreeMap<String, BTreeSet<PathBuf>>,
}

/// A directory of the shell, and the one in the output of a run that stands for it.
#[derive(Debug)]
pub(super) struct Home {
    from: PathBuf,
    to: PathBuf,
    /// Each path below the directory that the run writes.
    own: Vec<PathBuf>,
}

impl Home {
    /// Makes the directory: a link to each entry that holds no path of the run, and a copy of each file that it writes.
    pub(super) fn make(&self) -> io::Result<()> {
        let own: Vec<PathBuf> = self.own.iter().map(|own| self.from.join(own)).collect();
        for entry in beside(&self.from, &own) {
            let link = self.to.join(entry.strip_prefix(&self.from).map_err(io::Error::other)?);
            fs::create_dir_all(link.parent().unwrap_or(&self.to)).at(&link)?;
            relink(&entry, &link, true).at(&link)?;
        }
        for (own, below) in own.iter().zip(&self.own) {
            let to = self.to.join(below);
            fs::create_dir_all(to.parent().unwrap_or(&self.to)).at(&to)?;
            if own.is_file() {
                fs::copy(own, &to).at(&to)?;
            }
        }
        Ok(())
    }
}

impl Exec<'_> {
    /// Each variable of the shell that names a directory to the run in `miss`. The run has a temporary directory of its own.
    fn directories<'m>(&'m self, miss: &'m Miss) -> impl Iterator<Item = (&'m str, &'m Path)> {
        let host = self
            .host
            .iter()
            .filter_map(|(name, value)| Some((name.to_str()?, value)));
        let declared = miss.declared.iter().map(|(name, value)| (name.as_str(), value));
        (host.chain(declared).map(|(name, value)| (name, Path::new(value))))
            .filter(|(name, dir)| dir.is_absolute() && !shell::session(name) && !trace::temporary(name))
    }

    /// Whether the run `index` of a build script in `miss` starts again with a home of its own, because the write rule
    /// refused it one of the paths `refused` below a directory that a variable of the shell names. The outermost such
    /// directory counts. A script reaches the store and the workspace below its home by no such variable.
    pub(super) fn homeless(&self, index: usize, miss: &Miss, refused: &[PathBuf]) -> bool {
        if refused.is_empty() {
            return false;
        }
        let made = self.store.path(&miss.dir).join(HOMES);
        let resolved = |path: &Path| real(path).unwrap_or_else(|_| path.to_path_buf());
        let closed = [self.store.root(), &self.root].map(resolved);
        let mut homes = self.homes.borrow_mut();
        let homes = homes.entry(index).or_default();
        let mut found = false;
        for path in refused {
            let place = real_name(path);
            let below = |(name, dir): (&str, &Path)| {
                let spelled = [made.join(name), dir.to_path_buf(), resolved(dir)];
                let below = spelled.iter().find_map(|dir| path.strip_prefix(dir).ok())?;
                let between = |closed: &PathBuf| {
                    closed.starts_with(&spelled[2]) && place.as_ref().is_some_and(|place| place.starts_with(closed))
                };
                let own = below != Path::new("") && !closed.iter().any(between);
                own.then(|| (below.to_path_buf(), name.to_owned()))
            };
            let outermost =
                (self.directories(miss).filter_map(below)).min_by_key(|(below, _)| Reverse(below.components().count()));
            if let Some((below, name)) = outermost {
                found |= homes.own.entry(name).or_default().insert(below);
            }
        }
        homes.starts += usize::from(found);
        found && homes.starts <= STARTS
    }

    /// The homes that the run `index` in `miss` needs ([`Exec::homeless`]). Each variable of `env` that names a directory of
    /// the shell with a path of the run below it then names the one that stands for it.
    pub(super) fn homes(&self, index: usize, miss: &Miss, env: &mut [(OsString, OsString)]) -> Vec<Home> {
        let homes = self.homes.borrow();
        let own = homes.get(&index).map(|homes| &homes.own);
        let made = self.store.path(&miss.dir).join(HOMES);
        let home = |(name, own): (&String, &BTreeSet<PathBuf>)| {
            let (_, from) = self.directories(miss).find(|(known, _)| known == name)?;
            let (from, to) = (from.to_path_buf(), made.join(name));
            for (known, value) in env.iter_mut() {
                if let Ok(below) = Path::new(value).strip_prefix(&from)
                    && own.iter().any(|own| own.starts_with(below))
                    && self.directories(miss).any(|(name, _)| *known == *name)
                {
                    *value = to
                        .components()
                        .chain(below.components())
                        .collect::<PathBuf>()
                        .into_os_string();
                }
            }
            let own = own.iter().cloned().collect();
            Some(Home { from, to, own })
        };
        own.into_iter().flatten().filter_map(home).collect()
    }
}

/// The entries at or below `root` that hold no path of `own`: `root` itself when none is below it, else each such entry
/// of each directory from `root` down to one. An entry that a directory gains later is in none of them, and a directory
/// that does not list gives none.
pub(super) fn beside(root: &Path, own: &[PathBuf]) -> Vec<PathBuf> {
    if own.iter().any(|own| own == root) {
        return Vec::new();
    }
    if !own.iter().any(|own| own.starts_with(root)) {
        return vec![root.to_path_buf()];
    }
    let listed = fs::read_dir(root).into_iter().flatten().flatten();
    listed.flat_map(|entry| beside(&entry.path(), own)).collect()
}
