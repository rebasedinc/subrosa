//! The channel manifest of a dist (`channel-rust-<name>.toml`): where it is, and what it says.

use std::{io, sync::Arc};

use crate::{
    diagnostic::Diagnostic,
    digest::{self, Sha256},
    engine::{Cx, Failure, inputs::PathKind},
    format::{
        lock,
        semver::Version,
        state::{Decoder, Persist, Writer, persist},
        toml,
    },
    source::{Location, Origins},
    store::{Notes, Store},
    sys::net::client::{Class, Method},
};

/// One archive of a component in a channel manifest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Archive {
    /// The URL, as the manifest gives it.
    pub url: String,
    /// The SHA-256 of the archive.
    pub hash: Sha256,
}

/// The archives of a component for one target: the gzip archive, and the xz archive where the manifest gives one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Archives {
    /// The archive at `url`, with `hash`.
    pub gzip: Archive,
    /// The archive at `xz_url`, with `xz_hash`.
    pub xz: Option<Archive>,
}

/// One component of a toolchain in a channel manifest: its package, its target, and its archives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Component {
    /// Its package, after `renames`: `rustc`, `rust-std`, or `clippy-preview`.
    pub name: String,
    /// Its target, `*` for a component of no target, such as `rust-src`.
    pub target: String,
    /// Its archives.
    pub archives: Archives,
}

impl Component {
    /// Record ID: `<name>-<target>-<the first 32 hex digits of the SHA-256 of its gzip archive>`. Omits target for
    /// target-free components. The gzip archive names it also where subrosa takes the xz archive, so the choice of format
    /// changes no ID.
    #[must_use]
    pub fn id(&self) -> String {
        let hash = self.archives.gzip.hash.hex();
        match self.target.as_str() {
            "*" => format!("{}-{}", self.name, hash.digits(32)),
            target => format!("{}-{target}-{}", self.name, hash.digits(32)),
        }
    }
}

/// The component `component` for `target` in the channel manifest `document`: the table `pkg.<name>.target.<target>`.
/// The name is `renames.<component>.to` for a renamed component, such as `clippy`, else `component`. `None` for a
/// component or a target that the manifest does not hold, or does not mark available.
///
/// # Errors
///
/// The key of a malformed value. Rejects non-boolean `available`, non-string URLs or hashes, hashes outside 64
/// lowercase hex digits, and URLs without hashes. Each available target has a gzip archive.
pub fn component(document: &toml::Document<'_>, component: &str, target: &str) -> Result<Option<Component>, String> {
    let root = document.root();
    let renamed =
        nested(document, root, &["renames", component]).and_then(|rename| document.string(rename, "to").ok()?);
    let name = renamed.unwrap_or(component);
    let Some(entry) = nested(document, root, &["pkg", name, "target", target]) else {
        return Ok(None);
    };
    let key = |key: &str| format!("`pkg.{name}.target.{target}.{key}`");
    match document.get(entry, "available").map(|node| &node.value) {
        Some(toml::Value::Boolean(true)) => {}
        Some(toml::Value::Boolean(false)) => return Ok(None),
        _ => return Err(format!("{} is not a boolean", key("available"))),
    }
    let string = |name: &str| (document.string(entry, name)).map_err(|_| format!("{} is not a string", key(name)));
    let archive = |url: &str, hash: &str| match (string(url)?, string(hash)?) {
        (None, None) => Ok(None),
        (Some(address), Some(digest)) => match format!("sha256:{digest}").parse() {
            Ok(digest) => Ok(Some(Archive {
                url: address.to_owned(),
                hash: digest,
            })),
            Err(_) => Err(format!("{} is not 64 lowercase hex digits", key(hash))),
        },
        (Some(_), None) => Err(format!("{} has no `{hash}`", key(url))),
        (None, Some(_)) => Err(format!("{} has no `{url}`", key(hash))),
    };
    let gzip = archive("url", "hash")?.ok_or_else(|| format!("{} is missing", key("url")))?;
    Ok(Some(Component {
        name: name.to_owned(),
        target: target.to_owned(),
        archives: Archives {
            gzip,
            xz: archive("xz_url", "xz_hash")?,
        },
    }))
}

/// The table at the path `keys` under `table`, when each key holds a table.
fn nested<'d, 'a>(
    document: &'d toml::Document<'a>,
    mut table: &'d toml::Table<'a>,
    keys: &[&str],
) -> Option<&'d toml::Table<'a>> {
    for key in keys {
        table = document.table(table, key).ok()??;
    }
    Some(table)
}

/// Rustup-style dist path for toolchain `name`'s channel manifest. Uses `channel-rust-<name>.toml` for
/// `stable`, `beta`, `nightly`, or releases such as `1.94` and `1.94.1`. Dated channels use paths such as
/// `2026-10-15/channel-rust-nightly.toml` for `nightly-2026-10-15`. `None` for another name.
#[must_use]
pub fn manifest(name: &str) -> Option<String> {
    let dated = |channel: &str| {
        (name.strip_prefix(channel).and_then(|date| date.strip_prefix('-')))
            .map(|date| format!("{date}/channel-rust-{channel}.toml"))
    };
    match name {
        "stable" | "beta" | "nightly" => Some(format!("channel-rust-{name}.toml")),
        _ if name.starts_with(|first: char| first.is_ascii_digit()) => Some(format!("channel-rust-{name}.toml")),
        _ => dated("nightly").or_else(|| dated("beta")),
    }
}

/// The Cargo release and commit date in an installed rustup manifest.
/// Cargo's library version 0.N corresponds to command version 1.(N - 1).
pub(super) fn cargo_release(bytes: &[u8]) -> Option<(Version, String)> {
    let document = toml::parse(bytes).ok()?;
    let cargo = nested(&document, document.root(), &["pkg", "cargo"])?;
    let text = document.string(cargo, "version").ok()??;
    let (release, commit) = text.split_once(" (")?;
    let (_, date) = commit.strip_suffix(')')?.split_once(' ')?;
    let mut release = Version::parse(release).ok()?;
    if release.major == 0 {
        release.major = 1;
        release.minor = release.minor.checked_sub(1)?;
    }
    lock::is_date(date).then(|| (release, date.to_owned()))
}

/// What a published channel manifest says of its `rustc`: the release and the commit, and the
/// date of the manifest. `None` for a text that is no channel manifest.
pub(crate) fn published(bytes: &[u8]) -> Option<(Version, String, String)> {
    let document = toml::parse(bytes).ok()?;
    let root = document.root();
    let date = document.string(root, "date").ok()??;
    let packages = document.table(root, "pkg").ok()??;
    let rustc = document.table(packages, "rustc").ok()??;
    let release = document.string(rustc, "version").ok()??.split(' ').next()?;
    let commit = document.string(rustc, "git_commit_hash").ok()??;
    if !(lock::is_date(date) && lock::is_commit(commit)) {
        return None;
    }
    Some((Version::parse(release).ok()?, date.to_owned(), commit.to_owned()))
}

/// Channel manifest `path` in `dist`, as a fresh lock reads it. Gives bytes and SHA-256 from the adjacent `.sha256`
/// file, which static.rust-lang.org publishes for each manifest. The store keeps each manifest by its SHA-256, so the
/// dist gives only the `.sha256` file while the store holds the manifest. The manifest of a date or of a complete version,
/// such as `1.101.0`, does not change. So the store also keeps its `.sha256` file, and the next lock sends no request.
///
/// # Errors
///
/// SR6006 means the checksum file is absent, unreadable, or lacks SHA-256. SR2004 means manifest bytes differ.
/// Request failures use SR7001 to SR7004.
pub(crate) async fn current(cx: &mut Cx<'_>, dist: &Location, path: &str) -> Result<(Sha256, Vec<u8>), Failure> {
    let file = format!("{path}.sha256");
    // Only the path of a date has a directory. `1.101` is no complete version, because it moves to each patch release.
    let version = path.trim_start_matches("channel-rust-").trim_end_matches(".toml");
    let fixed = path.contains('/') || Version::parse(version).is_ok_and(|version| version.pre.is_empty());
    let note = match (dist, cx.store()) {
        (Location::Url(base), Some(store)) if fixed => {
            Some((Store::new(store.to_path_buf()), format!("{base}/{file}")))
        }
        _ => None,
    };
    let noted = note.clone();
    let kept = move || noted.and_then(|(store, url)| store.note(Notes::Fetch, &url));
    let (text, new) = match cx.runtime().blocking(0, kept).await {
        Some(text) => (text, None),
        None => (read(cx, dist, &file).await?, note),
    };
    // `sha256sum` writes the digest, then the name of the file: `<64 hex>  channel-rust-stable.toml`.
    let word = std::str::from_utf8(&text)
        .ok()
        .and_then(|text| text.split_ascii_whitespace().next());
    let digest = word.and_then(|word| format!("sha256:{word}").parse().ok());
    let digest = digest.ok_or_else(|| {
        vec![Diagnostic::error(
            "SR6006",
            format!("`{file}` of the dist names no SHA-256"),
        )]
    })?;
    let bytes = match held(cx, digest).await {
        Some(bytes) => bytes,
        None => verified(cx, dist, path, (digest, &format!("`{file}` names"))).await?,
    };
    if let Some((store, url)) = new {
        let keep = move || store.write_note(Notes::Fetch, &url, &text);
        cx.runtime().blocking(0, keep).await;
    }
    Ok((digest, bytes))
}

/// The channel manifest whose SHA-256 is `digest`, which the store keeps. `None` when the store lacks it.
/// Its kind is an input, so the state of each lock that pins it holds it against a sweep.
pub(crate) async fn held(cx: &mut Cx<'_>, digest: Sha256) -> Option<Vec<u8>> {
    let store = cx.store().map(|store| Store::new(store.to_path_buf()))?;
    cx.get::<PathKind>(&store.manifest_path(&digest)).await.ok()?;
    cx.runtime().blocking(0, move || store.manifest(&digest)).await
}

/// The channel manifest at `path` in the dist `dist`, whose bytes must have the SHA-256 `digest`. `named` says where the
/// digest comes from, such as "`subrosa.lock` records". The store keeps it by its SHA-256, so a later read of it sends no
/// request.
///
/// # Errors
///
/// SR2004 for a manifest of other bytes, and each error of the read of the dist.
pub(crate) async fn verified(
    cx: &mut Cx<'_>,
    dist: &Location,
    path: &str,
    (digest, named): (Sha256, &str),
) -> Result<Vec<u8>, Failure> {
    let bytes = read(cx, dist, path).await?;
    let actual = Sha256::of(&bytes);
    if actual != digest {
        let message =
            format!("the channel manifest `{path}` of the dist has the SHA-256 {actual}, and {named} {digest}");
        return Err(vec![Diagnostic::error("SR2004", message)]);
    }
    if let Some(store) = cx.store().map(|store| Store::new(store.to_path_buf())) {
        return Ok(cx
            .runtime()
            .blocking(bytes.len(), move || {
                store.keep_manifest(actual, &bytes);
                bytes
            })
            .await);
    }
    Ok(bytes)
}

/// The bytes of the file at `path` in the dist `dist`: a file of a directory, or a GET of a URL.
///
/// # Errors
///
/// SR6006 for a dist with no such file, or one that cannot be read, and SR7001 to SR7004 for a failed request.
async fn read(cx: &mut Cx<'_>, dist: &Location, path: &str) -> Result<Vec<u8>, Failure> {
    let unavailable = |message: String| vec![Diagnostic::error("SR6006", message)];
    match dist {
        Location::Dir(dir) => {
            let file = dir.join(path);
            let missing = || unavailable(format!("the dist `{}` has no `{path}`", dir.display()));
            let runtime = cx.runtime();
            let (owned, budget) = (file.clone(), runtime.buffers().clone());
            match runtime.blocking(0, move || crate::sys::fs::read(&owned, &budget)).await {
                Ok((_, Some(bytes))) => Ok(bytes.to_vec()),
                Ok((_, None)) => Err(missing()),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Err(missing()),
                Err(error) => Err(unavailable(format!("cannot read `{}`: {error}", file.display()))),
            }
        }
        Location::Url(base) => {
            let url = format!("{base}/{path}");
            let Some(net) = cx.lent::<Origins>().map(|origins| Arc::clone(&origins.net)) else {
                return Err(unavailable(format!("`{url}` needs the network")));
            };
            match crate::source::send(&net, (Method::Get, &url, None), Class::Wait, Vec::new()).await {
                Ok((200, _, body)) => Ok(body),
                Ok((404 | 410, ..)) => Err(unavailable(format!("the dist `{base}` has no `{path}`"))),
                Ok((status, ..)) => Err(vec![crate::source::answered(&url, status)]),
                Err(error) => Err(vec![error]),
            }
        }
    }
}

persist!(Archive { url, hash });

impl Persist for Component {
    fn encode(&self, e: &mut Writer<'_, impl digest::Sink>) {
        self.name.encode(e);
        self.target.encode(e);
        self.archives.gzip.encode(e);
        self.archives.xz.encode(e);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        Some(Self {
            name: String::decode(d)?,
            target: String::decode(d)?,
            archives: Archives {
                gzip: Archive::decode(d)?,
                xz: Persist::decode(d)?,
            },
        })
    }
}
