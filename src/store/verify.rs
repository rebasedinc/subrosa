//! `sr store verify`: each record of each area of this build of subrosa, and each tree and file that
//! a record names, in the order of the areas and of the names. It stops at the first mismatch, and changes nothing.

use std::{
    fs,
    path::{Path, PathBuf},
};

use super::{Store, decode_result, drift};
use crate::model::hash::FastMap;
use crate::{
    digest::{self, B3, B3Stream, Sha256, Sha256Stream},
    format::record,
};

/// What a verify of the store read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Verified {
    /// The records and notes that validate.
    pub records: u64,
    /// The trees whose digest the record of each names.
    pub trees: u64,
    /// The files whose name is the digest of their bytes.
    pub files: u64,
}

/// The first file of the store that does not verify.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mismatch {
    /// Its path in the store, with `/`.
    pub file: String,
    /// The record that names it, when it is not the record itself.
    pub record: Option<String>,
    /// The digest that it has now, and the digest that its record or its name gives. None for a record that does not
    /// open or decode.
    pub digests: Option<(String, String)>,
}

struct Check<'s> {
    store: &'s Store,
    verified: Verified,
}

impl Store {
    /// A result record whose output directory is gone is no mismatch, because a reader takes it as a miss. On Windows
    /// a file has no mode, so the tree of a receipt, which holds the modes of its archive, is not computed again.
    pub(crate) fn verify(&self) -> Result<Verified, Mismatch> {
        let mut check = Check {
            store: self,
            verified: Verified::default(),
        };
        check.results()?;
        let kinds = [
            ("invocations", super::INVOCATION),
            ("formats", super::FORMAT),
            ("index", super::INDEX),
        ];
        for (area, kind) in kinds {
            check.records(
                &self.area(area, kind),
                |_| true,
                |path, bytes| match area {
                    "formats" => drift(path).is_some(),
                    _ => record::open(bytes, kind).is_some(),
                },
            )?;
        }
        check.records(
            &self.toolchains("components"),
            |path| !lock(path),
            |_, bytes| record::open(bytes, super::COMPONENT).is_some(),
        )?;
        let notes = [
            crate::sys::fs::DIGEST_NOTES,
            crate::sys::fs::MATERIALIZED_NOTES,
            crate::sys::fs::PROBE_NOTES,
            crate::sys::fs::TYPE_NOTES,
            super::FETCH_NOTES,
            super::LOG_NOTES,
        ];
        for dir in (notes.map(|area| self.root.join(area)).into_iter()).chain([self.toolchains("rates")]) {
            check.records(&dir, |_| true, |_, bytes| crate::sys::fs::checked(bytes).is_some())?;
        }
        let archives = check.receipts()?;
        for directory in check.entries(&self.root.join("out"))?.into_iter().filter(|path| {
            path.file_name()
                .is_some_and(|name| name.to_string_lossy().ends_with(super::METADATA))
        }) {
            let given = directory.file_name().unwrap_or_default().to_string_lossy();
            for path in check.entries(&directory)? {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                let found = super::claim::metadata_name(&check.blake3(&path)?, &name);
                check.content(&path, &given, found)?;
            }
        }
        // A file named by the digest of its bytes: a blob by its first 32 hex digits, a channel manifest by its SHA-256,
        // and a file of a toolchain by all 64, in a directory of the first two, with `-x` for an executable.
        for path in check.entries(&self.root.join(super::BLOBS))? {
            let found = match archives.get(&path) {
                Some(&(digest, _)) => digest,
                None => check.blake3(&path)?,
            };
            check.named(&path, found.hex().digits(super::NAME).to_owned())?;
        }
        for path in check.entries(&self.toolchains("manifests"))? {
            let mut sha256 = Sha256Stream::default();
            check.chunks(&path, |bytes| sha256.update(bytes))?;
            check.named(&path, sha256.digest().hex().digits(super::NAME).to_owned())?;
        }
        for dir in check.entries(&self.toolchains("files"))? {
            let prefix = dir.file_name().unwrap_or_default().to_string_lossy().into_owned();
            for path in check.entries(&dir)? {
                let found = check.blake3(&path)?.hex();
                let found = found.digits(64);
                let executable = if path.to_string_lossy().ends_with("-x") {
                    "-x"
                } else {
                    ""
                };
                check.named(
                    &path,
                    format!("{}{executable}", found.strip_prefix(&prefix).unwrap_or(found)),
                )?;
            }
        }
        let build = super::build();
        let state = format!("state-{}", B3::of(build.as_bytes()).hex().digits(16));
        for workspace in check.entries(&self.root.join("state"))? {
            let mine = |path: &Path| path.file_name().is_some_and(|name| *name == *state);
            check.records(&workspace, mine, |_, bytes| {
                crate::format::state::open(bytes, &build).is_ok()
            })?;
            // Only a log is a record here, not a mark or a log that a build writes.
            let log = |path: &Path| path.file_name().and_then(crate::format::events::number).is_some();
            check.records(&workspace.join("events"), log, |_, bytes| {
                crate::format::events::read(bytes).is_some()
            })?;
        }
        for workspace in check.entries(&self.root.join(super::slot::AREA))? {
            for path in check.entries(&workspace)?.into_iter().filter(|path| lock(path)) {
                let file = match crate::sys::fs::Lock::shared(&path) {
                    Ok(file) => file,
                    // A writer owns a tentative tree. A sweep can remove the whole worktree.
                    Err(error)
                        if matches!(
                            error.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::NotFound
                        ) =>
                    {
                        continue;
                    }
                    Err(_) => return Err(check.broken(&path)),
                };
                let mut frame = [0; crate::format::slot::MAX + 1];
                let bytes = super::read_frame(&file, &mut frame).map_err(|_| check.broken(&path))?;
                if !bytes.is_empty() {
                    let seal = crate::format::slot::Snapshot::read(bytes).ok_or_else(|| check.broken(&path))?;
                    let dir = path.with_extension("");
                    if dir.try_exists().map_err(|_| check.broken(&dir))? {
                        let name = dir.file_name().ok_or_else(|| check.broken(&dir))?;
                        let found = super::slot::contents(&dir, name, seal.bytes, None, None, Default::default())
                            .ok()
                            .filter(|(_, bytes, _)| *bytes == seal.bytes)
                            .map(|(digest, ..)| digest);
                        check.tree((&check.name(&dir), &path), found, seal.digest)?;
                    }
                }
                check.verified.records += 1;
            }
        }
        let sweep = self.gc("sweep");
        if sweep.exists() {
            if self.swept().is_none() {
                return Err(check.broken(&sweep));
            }
            check.verified.records += 1;
        }
        Ok(check.verified)
    }

    /// The tree digest that `bytes`, the receipt of the tree `name` of `src-v1/`, gives.
    pub(super) fn receipt_tree(name: &str, bytes: &[u8]) -> Option<B3> {
        match name.starts_with("git-") {
            true => super::git_receipt(bytes).map(|receipt| receipt.tree),
            // A receipt of a registry tree ends with the version of its normalization, then the tree digest.
            false => (record::open(bytes, super::RECEIPT))
                .and_then(|body| body.split_last_chunk::<33>())
                .and_then(|(_, tail)| tail.split_first())
                .filter(|&(&normalization, _)| normalization == super::NORMALIZATION)
                .and_then(|(_, digest)| Some(B3::from_bytes(digest.try_into().ok()?))),
        }
    }
}

impl Check<'_> {
    /// The path of `path` in the store, with `/`.
    fn name(&self, path: &Path) -> String {
        crate::sys::fs::slashed(path.strip_prefix(&self.store.root).unwrap_or(path))
    }

    fn broken(&self, path: &Path) -> Mismatch {
        Mismatch {
            file: self.name(path),
            record: None,
            digests: None,
        }
    }

    fn read(&self, path: &Path) -> Result<Vec<u8>, Mismatch> {
        fs::read(path).map_err(|_| self.broken(path))
    }

    /// Lists a store area by name. An area that was never used can be absent.
    fn entries(&self, dir: &Path) -> Result<Vec<PathBuf>, Mismatch> {
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(_) => return Err(self.broken(dir)),
        };
        let mut paths = entries
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<std::io::Result<Vec<_>>>()
            .map_err(|_| self.broken(dir))?;
        paths.sort_unstable();
        Ok(paths)
    }

    fn chunks(&self, path: &Path, mut update: impl FnMut(&[u8])) -> Result<(), Mismatch> {
        let mut file = fs::File::open(path).map_err(|_| self.broken(path))?;
        digest::absorb(&mut file, |bytes| {
            update(bytes);
            Ok(())
        })
        .map_err(|_| self.broken(path))
    }

    fn blake3(&self, path: &Path) -> Result<B3, Mismatch> {
        let mut file = fs::File::open(path).map_err(|_| self.broken(path))?;
        B3::read(&mut file).map_err(|_| self.broken(path))
    }

    /// Checks each file of `dir` that `take` takes with `sound`, which gets its path and its bytes. The temporary file
    /// of a writer that a kill stopped is no record.
    fn records(
        &mut self,
        dir: &Path,
        take: impl Fn(&Path) -> bool,
        sound: impl Fn(&Path, &[u8]) -> bool,
    ) -> Result<(), Mismatch> {
        let written =
            |path: &Path| (path.file_name().and_then(|name| name.to_str())).is_some_and(crate::sys::fs::temporary);
        for path in self
            .entries(dir)?
            .into_iter()
            .filter(|path| !path.is_dir() && !written(path) && take(path))
        {
            if !sound(&path, &self.read(&path)?) {
                return Err(self.broken(&path));
            }
            self.verified.records += 1;
        }
        Ok(())
    }

    fn named(&mut self, path: &Path, found: String) -> Result<(), Mismatch> {
        let given = path.file_name().unwrap_or_default().to_string_lossy();
        self.content(path, &given, found)
    }

    fn content(&mut self, path: &Path, given: &str, found: String) -> Result<(), Mismatch> {
        if found != given {
            return Err(Mismatch {
                file: self.name(path),
                record: None,
                digests: Some((found, given.to_owned())),
            });
        }
        self.verified.files += 1;
        Ok(())
    }

    fn tree(&mut self, (dir, record): (&str, &Path), found: Option<B3>, tree: B3) -> Result<(), Mismatch> {
        if found != Some(tree) {
            return Err(Mismatch {
                file: dir.to_owned(),
                record: Some(self.name(record)),
                digests: Some((
                    found.map_or_else(|| "none".to_owned(), |found| found.to_string()),
                    tree.to_string(),
                )),
            });
        }
        self.verified.trees += 1;
        Ok(())
    }

    fn results(&mut self) -> Result<(), Mismatch> {
        for path in self.entries(&self.store.area("results", super::RESULT))? {
            let bytes = self.read(&path)?;
            let (_, invocation, recorded) = decode_result(&bytes).ok_or_else(|| self.broken(&path))?;
            self.verified.records += 1;
            if !recorded.dir.is_empty() && self.store.path(&recorded.dir).is_dir() {
                let found = self.store.sealed(&recorded, &invocation).ok();
                self.tree((&recorded.dir, &path), found, recorded.tree)?;
            }
        }
        Ok(())
    }

    /// Gives the digests of each archive, so the check of the name of its blob does not read it again.
    fn receipts(&mut self) -> Result<FastMap<PathBuf, (B3, Sha256)>, Mismatch> {
        let mut archives = FastMap::default();
        let receipts = self.store.area("receipts", super::RECEIPT);
        self.records(
            &receipts.join("path"),
            |_| true,
            |_, bytes| record::open(bytes, super::RECEIPT).is_some(),
        )?;
        self.records(
            &receipts.join("reviews"),
            |_| true,
            |path, bytes| {
                crate::format::log::review::Review::receipt(bytes)
                    && path.file_name().and_then(|s| s.to_str()) == Some(Sha256::of(bytes).hex().digits(64))
            },
        )?;
        for path in self.entries(&receipts.join("package"))? {
            let receipt = super::package_receipt(&self.read(&path)?).ok_or_else(|| self.broken(&path))?;
            self.verified.records += 1;
            // A sweep removes a blob that no root holds, and the receipt stays.
            let blob = self.store.blob_path(&receipt.blob);
            if !blob.is_file() {
                continue;
            }
            let found = match archives.get(&blob) {
                Some(&(_, sha256)) => sha256,
                None => {
                    let (mut b3, mut sha256) = (B3Stream::default(), Sha256Stream::default());
                    self.chunks(&blob, |bytes| {
                        b3.update(bytes);
                        sha256.update(bytes);
                    })?;
                    let found = sha256.digest();
                    archives.insert(blob.clone(), (b3.digest(), found));
                    found
                }
            };
            if found != receipt.sha256 {
                return Err(Mismatch {
                    file: self.name(&blob),
                    record: Some(self.name(&path)),
                    digests: Some((found.to_string(), receipt.sha256.to_string())),
                });
            }
        }
        for path in self.entries(&receipts)?.into_iter().filter(|path| !path.is_dir()) {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            let bytes = self.read(&path)?;
            let tree = Store::receipt_tree(&name, &bytes).ok_or_else(|| self.broken(&path))?;
            self.verified.records += 1;
            let dir = format!("src-v1/{name}");
            if !cfg!(windows) && self.store.path(&dir).is_dir() {
                self.tree((&dir, &path), self.store.tree(&dir).ok(), tree)?;
            }
        }
        Ok(archives)
    }
}

fn lock(path: &Path) -> bool {
    path.extension().is_some_and(|extension| extension == "lock")
}
