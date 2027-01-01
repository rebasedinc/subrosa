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
    toolchain::{Found, Part, Symbol},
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
    pub(crate) files: Box<[Output]>,
    pub(crate) dirs: Box<[String]>,
    pub(crate) effects: Option<Box<Effects>>,
    /// Only a successful check without outputs has a duration in microseconds.
    pub(crate) pass: Option<u64>,
    /// A locked compiler's version or target facts. Only the corresponding query can take this answer.
    pub(crate) probe: Option<Box<str>>,
}

/// The names and ignore flags of the cases that ran in one process. A single isolated case keys its own name.
pub(crate) type Cases = Vec<(String, bool)>;

/// A traced action supplies its inputs. Only the run of a build script can issue directives.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Effects {
    pub(crate) inputs: Observed,
    pub(crate) script: Option<Script>,
    pub(crate) cases: Option<Cases>,
}

state::persist!(Effects { inputs, script, cases });

/// The package link has a path and the digest of its relative target. Only the consumer's plan supplies the target.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Script {
    pub(crate) found: Found,
    pub(crate) link: Option<(String, B3)>,
}

state::persist!(Script { found, link });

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
                    .all(|byte| byte.is_ascii_alphanumeric() || b"._-+".contains(&byte))
        })
}

pub(crate) fn empty_tree() -> B3 {
    directory(&[] as &[(&str, Node)])
}

/// An input can name a sibling of its package. An output cannot. Preserve the exact path for revalidation.
fn input(name: &str) -> bool {
    if !name.contains("../") {
        return path(name);
    }
    let mut depth = 0_usize;
    name.len() <= 1024
        && name.split('/').count() <= 32
        && name.split('/').all(|part| {
            if part == ".." {
                let Some(parent) = depth.checked_sub(1) else {
                    return false;
                };
                depth = parent;
                true
            } else {
                depth += 1;
                path(part)
            }
        })
}

/// A compiler can probe a sibling of its bin directory. Check containment without changing the spelling of the lookup.
fn tool_input(name: &str) -> bool {
    if !cfg!(unix) || name.len() > 1024 || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b"/_+.-".contains(&b)) {
        return false;
    }
    let tool = |path: &std::path::Path| {
        crate::toolchain::DEVELOPERS
            .into_iter()
            .chain([
                "/usr/bin",
                "/usr/sbin",
                "/usr/include",
                "/usr/lib",
                "/usr/libexec",
                "/usr/local/bin",
                "/usr/local/sbin",
                "/usr/local/include",
                "/usr/x86_64-linux-gnu",
                "/usr/aarch64-linux-gnu",
                "/bin",
                "/lib",
                "/lib64",
                "/Library/Frameworks",
                "/Library/Preferences/Logging",
                "/System/Library/CoreServices/SystemVersion.plist",
                "/usr/share/terminfo",
                "/etc/terminfo",
                "/etc/_rjem_malloc.conf",
                "/System/Library/Frameworks",
                "/System/Library/SubFrameworks",
            ])
            .any(|root| path.starts_with(root))
    };
    let path = std::path::Path::new(name);
    tool(path) && tool(&crate::sys::fs::normal(path))
}

/// A search below this run's own output cannot select a library from the producer's machine.
pub(crate) fn native_dir(part: &Part) -> Option<&str> {
    let suffix = part.text.strip_prefix("native=/")?;
    matches!(part.at, Some((at, Symbol::Out)) if at as usize == "native=".len() && path(suffix)).then_some(suffix)
}

/// A static link needs a named archive from the script. The signed manifest must contain that archive.
pub(crate) fn native_links(found: &Found) -> bool {
    found.args.is_empty()
        && found.search.iter().all(|part| native_dir(part).is_some())
        && found.libs.iter().all(|part| {
            part.at.is_none()
                && !found.search.is_empty()
                && part.text.strip_prefix("static=").is_some_and(namespace_name)
        })
}

// The runtime can probe these files at startup. A note must never name the producer's home.
pub(crate) const PREFERENCES: [&str; 2] = ["~/.CFUserTextEncoding", "~/.terminfo"];

/// System tools retain their original names. The consumer must verify every observation before fetching outputs.
pub(crate) fn portable(inputs: &Observed) -> bool {
    inputs.env.iter().all(|(name, _)| !name.is_empty()) && portable_inputs(inputs)
}

fn portable_inputs(inputs: &Observed) -> bool {
    let files = crate::sys::process::compatibility_files();
    let compatibility = |name: &str| files.iter().flatten().any(|file| file == std::path::Path::new(name));
    let plain = |s: &str| !s.chars().any(char::is_control);
    inputs.paths.iter().all(|(name, look, _)| {
        let Some(name) = name.to_str() else { return false };
        match look {
            // Windows records these files even on a cache hit. The consumer checks each digest again.
            Look::Content if compatibility(name) => true,
            Look::Kind if matches!(name, "." | "/etc/malloc.conf") => true,
            Look::Metadata(_) if name == "/usr" => true,
            Look::Metadata(crate::format::trace::Call::Link) if matches!(name, "/tmp" | "/var") => true,
            Look::Kind | Look::Metadata(_) if PREFERENCES.contains(&name) => true,
            Look::Content | Look::Entries | Look::Kind | Look::Metadata(_) | Look::Loader => {
                input(name) || tool_input(name)
            }
            Look::Tree => input(name),
            Look::Sdk => name == crate::toolchain::MACOSX,
            Look::Search => path(name) && !name.contains('/'),
            Look::Rights | Look::Answer | Look::Served => false,
        }
    }) && inputs.env.iter().all(|(name, _)| plain(name))
}

/// Only the first entry of a test can name the digest of its whole environment.
pub(crate) fn portable_pass(inputs: &Observed) -> bool {
    inputs
        .env
        .iter()
        .enumerate()
        .all(|(at, (name, value))| !name.is_empty() || at == 0 && value.is_some())
        && portable_inputs(inputs)
}

fn directives(found: &Found) -> bool {
    let plain = |s: &str| !s.chars().any(char::is_control);
    !found.private
        && native_links(found)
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
    pub(crate) fn script(&self) -> Option<&Script> {
        self.effects.as_ref()?.script.as_ref()
    }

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
        if let Some((name, digest)) = self.script().and_then(|script| script.link.as_ref()) {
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
        if let Some(answer) = &self.probe {
            return self.pass.is_none()
                && self.effects.is_none()
                && self.files.is_empty()
                && self.dirs.is_empty()
                && self.tree == empty_tree()
                && !answer.is_empty()
                && answer.len() <= 64 * 1024
                && !answer.contains('\0');
        }
        if self.pass.is_some() {
            return self.files.is_empty()
                && self.dirs.is_empty()
                && self.tree == empty_tree()
                && self.effects.as_ref().is_some_and(|effects| {
                    effects.script.is_none()
                        && portable_pass(&effects.inputs)
                        && effects.cases.as_ref().is_none_or(|cases| {
                            cases
                                .iter()
                                .all(|(name, _)| !name.is_empty() && !name.chars().any(char::is_control))
                        })
                });
        }
        self.files.len() + self.dirs.len() <= FILES
            && self.files.windows(2).all(|pair| pair[0].name < pair[1].name)
            && self.dirs.windows(2).all(|pair| pair[0] < pair[1])
            && self
                .effects
                .as_ref()
                .is_none_or(|effects| effects.cases.is_none() && portable(&effects.inputs))
            && match self.script() {
                Some(script) => {
                    !self.files.iter().any(|file| file.artifact)
                        && directives(&script.found)
                        && script.found.search.iter().all(|part| {
                            native_dir(part)
                                .is_some_and(|dir| self.dirs.binary_search_by(|s| s.as_str().cmp(dir)).is_ok())
                        })
                        && script.found.libs.iter().all(|part| {
                            let Some(name) = part.text.strip_prefix("static=") else {
                                return false;
                            };
                            script.found.search.iter().filter_map(native_dir).any(|dir| {
                                let file = format!("{dir}/lib{name}.a");
                                self.files.binary_search_by(|f| f.name.cmp(&file)).is_ok()
                            })
                        })
                }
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
            "subrosa-team-v3 {OBSERVATION} {namespace}\n{} {}\n",
            self.action, self.tree
        );
        if let Some(answer) = &self.probe {
            writeln!(text, "probe {}", base64::encode(answer.as_bytes())).expect("writing a String succeeds");
        }
        if let Some(micros) = self.pass {
            writeln!(text, "pass {micros}").expect("writing a String succeeds");
        }
        if let Some(effects) = &self.effects {
            let bytes = state::bounded(Vec::new(), NOTE, |w| effects.encode(w)).ok_or_else(invalid)?;
            writeln!(text, "effects {}", base64::encode(&bytes)).expect("writing a String succeeds");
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
        if lines.next() != Some(&format!("subrosa-team-v3 {OBSERVATION} {namespace}")) {
            return Err(invalid());
        }
        let (action, tree) = lines.next().and_then(|line| line.split_once(' ')).ok_or_else(invalid)?;
        let action = action.parse().map_err(|_| invalid())?;
        let tree = tree.parse().map_err(|_| invalid())?;
        if &action != expected {
            return Err(invalid());
        }
        let mut lines = lines.peekable();
        let probe = lines
            .next_if(|line| line.starts_with("probe "))
            .map(|line| {
                let data = base64::decode(line.strip_prefix("probe ").ok_or_else(invalid)?).ok_or_else(invalid)?;
                String::from_utf8(data).map_err(|_| invalid())
            })
            .transpose()?;
        let pass = lines
            .next_if(|line| line.starts_with("pass "))
            .map(|line| {
                line.strip_prefix("pass ")
                    .ok_or_else(invalid)?
                    .parse()
                    .map_err(|_| invalid())
            })
            .transpose()?;
        let effects = if let Some(line) = lines.next_if(|line| line.starts_with("effects ")) {
            let data = base64::decode(line.strip_prefix("effects ").ok_or_else(invalid)?).ok_or_else(invalid)?;
            let mut d = Decoder::new(&data);
            let value = Effects::decode(&mut d).ok_or_else(invalid)?;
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
            files: files.into(),
            dirs: dirs.into(),
            effects,
            pass,
            probe: probe.map(String::into_boxed_str),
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
