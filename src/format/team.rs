//! The signed-note body of a portable build. File names follow the portable archive rules.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
    io,
};

use crate::{
    digest::{B3, Sha256},
    format::{
        base64, json,
        state::{self, Decoder, Persist},
        trace::OBSERVATION,
    },
    store::{Look, Node, Observed, directory},
    toolchain::Found,
};

/// The maximum signed note, output entries, and total bytes of one transferable result.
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
    pub(crate) dirs: Vec<String>,
    pub(crate) script: Option<Box<Script>>,
}

/// The package link has a path and the digest of its relative target. Only the consumer's plan supplies the target.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Script {
    pub(crate) inputs: Observed,
    pub(crate) found: Found,
    pub(crate) link: (String, B3),
}

state::persist!(Script { inputs, found, link });

pub(crate) fn namespace_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && crate::format::tar::differs(name, true).is_none()
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b))
}

pub(crate) fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid team build record")
}

/// One portable relative path. Each parent must also occur as a directory in the manifest.
pub(crate) fn path(name: &str) -> bool {
    name.len() <= 1024
        && name.split('/').count() <= 32
        && name.split('/').all(|part| {
            part.len() <= 255
                && crate::format::tar::differs(part, true).is_none()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
        })
}

/// Only tracked workspace reads and literal directives can travel. Reject a reference to a producer path.
pub(crate) fn portable(inputs: &Observed, found: &Found) -> bool {
    let plain = |s: &str| !s.chars().any(char::is_control);
    inputs.paths.iter().all(|(name, look, _)| {
        name.to_str().is_some_and(path)
            && matches!(
                look,
                Look::Content | Look::Tree | Look::Entries | Look::Kind | Look::Metadata(_)
            )
    }) && inputs.env.iter().all(|(name, _)| !name.is_empty() && plain(name))
        && !found.private
        && found.libs.is_empty()
        && found.search.is_empty()
        && found.args.is_empty()
        && found
            .env
            .iter()
            .chain(&found.metadata)
            .all(|(key, _)| !key.is_empty() && plain(key) && !key.contains('=') && key != "RUSTC_BOOTSTRAP")
        && found
            .cfgs
            .iter()
            .chain(&found.checks)
            .chain(found.env.iter().chain(&found.metadata).map(|(_, value)| value))
            .all(|part| part.at.is_none() && plain(&part.text))
}

impl Manifest {
    /// Fold each directory into its parent in reverse path order. An empty directory has its own digest.
    fn output_tree(&self) -> Option<B3> {
        let mut children = BTreeMap::from([("", Vec::new())]);
        let mut names = BTreeSet::new();
        for name in &self.dirs {
            if !path(name) || !names.insert(name.to_ascii_lowercase()) {
                return None;
            }
            children.insert(name.as_str(), Vec::new());
        }
        if let Some(script) = &self.script {
            let (name, digest) = &script.link;
            if !name.starts_with("source/") || !path(name) || !names.insert(name.to_ascii_lowercase()) {
                return None;
            }
            let (parent, name) = name.rsplit_once('/')?;
            children.get_mut(parent)?.push((name, Node::Symlink(*digest)));
        }
        let mut remaining = BYTES;
        for file in &self.files {
            remaining = remaining.checked_sub(file.length)?;
            if !path(&file.name) || !names.insert(file.name.to_ascii_lowercase()) {
                return None;
            }
            let (parent, name) = file.name.rsplit_once('/').unwrap_or(("", &file.name));
            children
                .get_mut(parent)?
                .push((name, Node::File(file.executable, file.length, file.digest)));
        }
        while let Some((dir, mut nodes)) = children.pop_last() {
            nodes.sort_unstable_by_key(|&(name, _)| name);
            let tree = directory(&nodes);
            if dir.is_empty() {
                return Some(tree);
            }
            let (parent, name) = dir.rsplit_once('/').unwrap_or(("", dir));
            children.get_mut(parent)?.push((name, Node::Directory(tree)));
        }
        None
    }

    fn valid(&self) -> bool {
        self.files.len() + self.dirs.len() <= FILES
            && self.files.windows(2).all(|pair| pair[0].name < pair[1].name)
            && self.dirs.windows(2).all(|pair| pair[0] < pair[1])
            && match self.script.as_deref() {
                Some(script) => !self.files.iter().any(|file| file.artifact) && portable(&script.inputs, &script.found),
                None => self.dirs.is_empty() && self.files.iter().any(|file| file.artifact),
            }
            && self.output_tree() == Some(self.tree)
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
            "subrosa-team-v2 {OBSERVATION} {namespace}\n{} {}\n",
            self.action, self.tree
        );
        if let Some(script) = &self.script {
            let bytes = state::bounded(Vec::new(), NOTE, |w| script.encode(w)).ok_or_else(invalid)?;
            writeln!(text, "script {}", base64::encode(&bytes)).expect("writing a String succeeds");
        }
        for dir in &self.dirs {
            writeln!(text, "dir {dir}").expect("writing a String succeeds");
        }
        for file in &self.files {
            let flags = u8::from(file.executable) | u8::from(file.artifact) << 1;
            writeln!(
                text,
                "{} {} {} {flags} {}",
                file.digest, file.length, file.modified_ns, file.name
            )
            .expect("writing a String succeeds");
        }
        (text.len() <= NOTE).then_some(text).ok_or_else(invalid)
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
        if lines.next() != Some(&format!("subrosa-team-v2 {OBSERVATION} {namespace}")) {
            return Err(invalid());
        }
        let (action, tree) = lines.next().and_then(|line| line.split_once(' ')).ok_or_else(invalid)?;
        let action = action.parse().map_err(|_| invalid())?;
        let tree = tree.parse().map_err(|_| invalid())?;
        if &action != expected {
            return Err(invalid());
        }
        let mut lines = lines.peekable();
        let script = if let Some(line) = lines.next_if(|line| line.starts_with("script ")) {
            let data = base64::decode(line.strip_prefix("script ").ok_or_else(invalid)?).ok_or_else(invalid)?;
            let mut d = Decoder::new(&data);
            let value = Script::decode(&mut d).ok_or_else(invalid)?;
            if !d.rest().is_empty() {
                return Err(invalid());
            }
            Some(Box::new(value))
        } else {
            None
        };
        let mut dirs = Vec::new();
        let mut files = Vec::new();
        for line in lines {
            if dirs.len() + files.len() == FILES {
                return Err(invalid());
            }
            if let Some(dir) = line.strip_prefix("dir ") {
                if !files.is_empty() || !path(dir) {
                    return Err(invalid());
                }
                dirs.push(dir.to_owned());
                continue;
            }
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
            if fields.next().is_some() || name.len() > 1024 {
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
        let record = Self {
            action,
            tree,
            files,
            dirs,
            script,
        };
        if record.text(namespace)? != text {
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
