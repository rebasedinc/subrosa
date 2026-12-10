//! The signed-note body of a portable build. File names follow the portable archive rules.

use std::{fmt::Write as _, io};

use crate::{
    digest::{B3, Sha256},
    format::{json, trace::OBSERVATION},
};

/// The maximum signed note, output entries, and total bytes of one transferable library.
pub(crate) const NOTE: usize = 256 * 1024;
pub(crate) const FILES: usize = 512;
pub(crate) const BYTES: u64 = 2 << 30;

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Output {
    pub(crate) name: String,
    pub(crate) digest: B3,
    pub(crate) length: u64,
    pub(crate) modified_ns: u64,
    pub(crate) executable: bool,
    pub(crate) artifact: bool,
}

#[derive(Debug, PartialEq, Eq)]
/// The immutable output closure of one team build.
pub struct Manifest {
    pub(crate) action: B3,
    pub(crate) tree: B3,
    pub(crate) files: Vec<Output>,
}

pub(crate) fn namespace_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && crate::format::tar::differs(name, true).is_none()
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b))
}

pub(crate) fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid team build record")
}

impl Manifest {
    /// Names are flat compiler outputs. They must also name ordinary files on Windows.
    fn valid(&self) -> bool {
        let mut total = 0_u64;
        let mut names = std::collections::BTreeSet::new();
        !self.files.is_empty()
            && self.files.len() <= FILES
            && self.files.windows(2).all(|pair| pair[0].name < pair[1].name)
            && self.files.iter().any(|file| file.artifact)
            && self.files.iter().all(|file| {
                total = total.saturating_add(file.length);
                !file.name.is_empty()
                    && file.name.len() <= 255
                    && crate::format::tar::differs(&file.name, true).is_none()
                    && file
                        .name
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
                    && names.insert(file.name.to_ascii_lowercase())
                    && total <= BYTES
            })
            && crate::store::directory(
                &self
                    .files
                    .iter()
                    .map(|file| {
                        (
                            file.name.as_bytes(),
                            crate::store::Node::File(file.executable, file.length, file.digest),
                        )
                    })
                    .collect::<Vec<_>>(),
            ) == self.tree
    }

    /// Encodes this output closure for its trust namespace.
    ///
    /// # Errors
    ///
    /// The closure has an invalid name, size, or tree digest.
    pub fn text(&self, namespace: &str) -> io::Result<String> {
        if !namespace_name(namespace) || !self.valid() {
            return Err(invalid());
        }
        let mut text = format!(
            "subrosa-team-v1 {OBSERVATION} {namespace}\n{} {}\n",
            self.action, self.tree
        );
        for file in &self.files {
            let flags = u8::from(file.executable) | u8::from(file.artifact) << 1;
            writeln!(
                text,
                "{} {} {} {flags} {}",
                file.digest, file.length, file.modified_ns, file.name
            )
            .expect("writing a String succeeds");
        }
        Ok(text)
    }

    /// Decodes a verified note body and checks its namespace, action, names, sizes, and tree.
    ///
    /// # Errors
    ///
    /// An input violates the portable team record format or identifies another action.
    pub fn parse(text: &str, namespace: &str, expected: &B3) -> io::Result<Self> {
        if text.len() > NOTE || !namespace_name(namespace) {
            return Err(invalid());
        }
        let mut lines = text.strip_suffix('\n').ok_or_else(invalid)?.split('\n');
        if lines.next() != Some(&format!("subrosa-team-v1 {OBSERVATION} {namespace}")) {
            return Err(invalid());
        }
        let (action, tree) = lines.next().and_then(|line| line.split_once(' ')).ok_or_else(invalid)?;
        let action = action.parse().map_err(|_| invalid())?;
        let tree = tree.parse().map_err(|_| invalid())?;
        if &action != expected {
            return Err(invalid());
        }
        let mut files = Vec::new();
        for line in lines {
            let mut fields = line.split(' ');
            let digest = fields.next().and_then(|s| s.parse().ok()).ok_or_else(invalid)?;
            let length = fields.next().and_then(crate::format::decimal).ok_or_else(invalid)?;
            let modified_ns = fields.next().and_then(crate::format::decimal).ok_or_else(invalid)?;
            let (executable, artifact) = match fields.next() {
                Some("0") => (false, false),
                Some("1") => (true, false),
                Some("2") => (false, true),
                Some("3") => (true, true),
                _ => return Err(invalid()),
            };
            let name = fields.next().ok_or_else(invalid)?;
            if files.len() == FILES || fields.next().is_some() || name.len() > 255 {
                return Err(invalid());
            }
            files.push(Output {
                name: name.to_owned(),
                digest,
                length,
                modified_ns,
                executable,
                artifact,
            });
        }
        let record = Self { action, tree, files };
        if !record.valid() {
            return Err(invalid());
        }
        Ok(record)
    }
}

/// Reads the single layer digest of an OCI manifest for a signed output of `length` bytes.
#[must_use]
pub fn oci_layer(bytes: &[u8], length: u64) -> Option<Sha256> {
    if bytes.len() > NOTE {
        return None;
    }
    let mut doc = json::object(bytes)?;
    let (mut schema, mut sha) = (None, None);
    while let Some(key) = doc.next_key()? {
        match key.as_ref() {
            "schemaVersion" if schema.is_none() => schema = Some(doc.next_u64()?),
            "layers" if sha.is_none() => {
                if doc.next_event().ok()?? != json::Event::ArrayStart
                    || doc.next_event().ok()?? != json::Event::ObjectStart
                {
                    return None;
                }
                let mut size = None;
                while let Some(field) = doc.next_key()? {
                    match field.as_ref() {
                        "size" if size.is_none() => size = Some(doc.next_u64()?),
                        "digest" if sha.is_none() => sha = Some(doc.next_parsed()?),
                        "size" | "digest" => return None,
                        _ => doc.skip_value().ok()?,
                    }
                }
                if size != Some(length) || sha.is_none() || doc.next_event().ok()?? != json::Event::ArrayEnd {
                    return None;
                }
            }
            "schemaVersion" | "layers" => return None,
            _ => doc.skip_value().ok()?,
        }
    }
    if schema != Some(2) || doc.next_event().ok()?.is_some() {
        return None;
    }
    sha
}
